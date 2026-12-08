//! Windows 11 collapsed-state host. The eframe window keeps ownership of its HWND and renderer;
//! this module creates a small, non-activating layered child of Shell_TrayWnd and feeds it the
//! current eframe screenshot. Any uncertain taskbar/DPI/layout result leaves the ordinary island
//! visible instead.

use eframe::egui;
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::core::{w, Interface, PCWSTR, VARIANT};
use windows::Win32::Foundation::{
    GetLastError, COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, EndPaint, GdiFlush,
    MapWindowPoints, SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    BLENDFUNCTION, DIB_RGB_COLORS, PAINTSTRUCT,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation8, IUIAutomation, IUIAutomation2, SetWinEventHook, TreeScope_Descendants,
    UIA_ButtonControlTypeId, UIA_CheckBoxControlTypeId, UIA_ComboBoxControlTypeId,
    UIA_ControlTypePropertyId, UIA_CustomControlTypeId, UIA_DataItemControlTypeId,
    UIA_EditControlTypeId, UIA_HyperlinkControlTypeId, UIA_ImageControlTypeId,
    UIA_ListItemControlTypeId, UIA_MenuItemControlTypeId, UIA_TabItemControlTypeId, UnhookWinEvent,
    HWINEVENTHOOK,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SetCapture, TrackMouseEvent, TRACKMOUSEEVENT, TME_LEAVE, VK_LBUTTON, VK_RETURN, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::*;

#[path = "taskbar_transition.rs"]
mod transition;
pub use transition::FrameToken as TransitionToken;
pub use transition::FrameGeometry;

use daozai::taskbar_layout::TaskbarEdge;

const CLASS_NAME: PCWSTR = w!("DaozaiTaskbarPreview");
const PROBE_INTERVAL: Duration = Duration::from_millis(450);
const MAX_PROBE_AGE: Duration = Duration::from_millis(1400);
const CAPTURE_INTERVAL: Duration = Duration::from_millis(250);
const EDGE_GAP: i32 = 5;
const MIN_TASKBAR_HEIGHT: i32 = 24;
const MAX_TASKBAR_HEIGHT: i32 = 120;

thread_local! {
    static ROOT_CONTEXT: RefCell<Option<egui::Context>> = const { RefCell::new(None) };
}

static OPEN_REQUESTED: AtomicBool = AtomicBool::new(false);
static LAYOUT_CHANGED: AtomicBool = AtomicBool::new(false);
static WATCHED_PARENT: AtomicIsize = AtomicIsize::new(0);
static HIT_MASK: OnceLock<Mutex<Option<(usize, usize, Vec<u8>)>>> = OnceLock::new();
static CLASS_REGISTERED: OnceLock<bool> = OnceLock::new();
static IS_WINDOWS_11: OnceLock<bool> = OnceLock::new();
static NOTICE_HITS: OnceLock<Mutex<Vec<daozai::taskbar_layout::Hit>>> = OnceLock::new();
static NOTICE_ACTIONS: OnceLock<Mutex<std::collections::VecDeque<daozai::taskbar_layout::Action>>> = OnceLock::new();
thread_local! {
    static PRESSED_ACTION: RefCell<Option<daozai::taskbar_layout::Action>> = const {RefCell::new(None)};
    static PRESSED_BODY: Cell<bool> = const {Cell::new(false)};
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureToken(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Placement {
    screen: RECT,
    client_x: i32,
    client_y: i32,
}

#[derive(Clone, Debug)]
struct Bitmap {
    size: (i32, i32),
    bgra: Vec<u8>,
    alpha: Vec<u8>,
    hash: u64,
}

struct PendingCapture {
    token: CaptureToken,
    surface: [usize; 2],
    bounds: egui::Rect,
    scale: f32,
    polygons: Vec<Vec<(f32, f32)>>,
    expected_size:[u32;2],
    hits:Vec<daozai::taskbar_layout::Hit>,
    at:Instant,
}

struct ProbeSnapshot {
    edge:TaskbarEdge,
    parent: isize,
    pid: u32,
    dpi: u32,
    client: RECT,
    blocked: Vec<RECT>,
    start_verified: bool,
    at: Instant,
}

enum ProbeOutcome {
    Layout(ProbeSnapshot),
    AutoHidden,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Connection {
    Off,
    Checking,
    Ready,
    AutoHidden,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presentation {
    Floating,
    Taskbar,
    Suppressed,
}

fn presentation(
    connection: Connection,
    claimed: bool,
    ready: bool,
    expanded: bool,
    hidden: bool,
) -> Presentation {
    if hidden {
        return Presentation::Suppressed;
    }
    if expanded {
        return Presentation::Floating;
    }
    match connection {
        Connection::Off | Connection::Failed => Presentation::Floating,
        Connection::Checking if !claimed => Presentation::Floating,
        Connection::Ready if ready => Presentation::Taskbar,
        _ => Presentation::Suppressed,
    }
}

/// UI Automation runs on a dedicated MTA thread. Explorer cannot block the eframe UI loop.
/// Only geometry crosses this channel; device/plugin state stays in App.
struct ProbeWorker {
    requests: mpsc::SyncSender<(u64, daozai::display_layout::Display)>,
    results: mpsc::Receiver<(u64, Result<ProbeOutcome, String>)>,
}

impl ProbeWorker {
    fn start(ctx: egui::Context) -> Option<Self> {
        let (requests, receive) = mpsc::sync_channel::<(u64, daozai::display_layout::Display)>(1);
        let (send, results) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("daozai-taskbar-layout".into())
            .spawn(move || unsafe {
                let initialized = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
                let automation = initialized
                    .then(|| {
                        CoCreateInstance::<_, IUIAutomation>(
                            &CUIAutomation8,
                            None,
                            CLSCTX_INPROC_SERVER,
                        )
                        .ok()
                    })
                    .flatten();
                if let Some(timed) = automation
                    .as_ref()
                    .and_then(|ui| ui.cast::<IUIAutomation2>().ok())
                {
                    let _ = timed.SetConnectionTimeout(250);
                    let _ = timed.SetTransactionTimeout(250);
                }
                while let Ok((epoch, display)) = receive.recv() {
                    let result = (|| {
                        let _dpi = DpiContext::enter()
                            .ok_or_else(|| "DPI 坐标模式不可确认，已回退到普通岛仔".to_string())?;
                        let shell = taskbar_shell(&display)
                            .ok_or_else(|| "未找到主屏任务栏，已回退到普通岛仔".to_string())?;
                        if shell.auto_hidden {
                            return Ok(ProbeOutcome::AutoHidden);
                        }
                        let (parent, pid, dpi) = (shell.hwnd, shell.pid, shell.dpi);
                        let inspected = inspect_taskbar(parent, &display, automation.as_ref());
                        if taskbar_shell(&display).is_some_and(|shell| shell.auto_hidden) {
                            return Ok(ProbeOutcome::AutoHidden);
                        }
                        let (client, blocked, checked_dpi, start_verified) = inspected?;
                        if checked_dpi != dpi {
                            return Err("任务栏 DPI 正在变化，已回退到普通岛仔".into());
                        }
                        Ok(ProbeOutcome::Layout(ProbeSnapshot {
                            edge:shell.edge,
                            parent: parent.0 as isize,
                            pid,
                            dpi,
                            client,
                            blocked,
                            start_verified,
                            at: Instant::now(),
                        }))
                    })();
                    if send.send((epoch, result)).is_err() {
                        break;
                    }
                    ctx.request_repaint_of(egui::ViewportId::ROOT);
                }
                drop(automation);
                if initialized {
                    CoUninitialize();
                }
            })
            .ok()?;
        Some(Self { requests, results })
    }
}

pub struct TaskbarPreview {
    hwnd: HWND,
    parent: HWND,
    parent_pid: u32,
    parent_dpi: u32,
    worker: Option<ProbeWorker>,
    snapshot: Option<ProbeSnapshot>,
    hook: HWINEVENTHOOK,
    bitmap: Option<Bitmap>,
    applied_hash: Option<u64>,
    placement: Option<Placement>,
    last_probe: Option<Instant>,
    last_capture: Option<Instant>,
    capture_seq: u64,
    pending_capture: Option<PendingCapture>,
    status: Option<String>,
    shown: Cell<bool>,
    connection: Connection,
    claimed: bool,
    layout_epoch: u64,
    position_offset: f32,
    probe_error_since: Option<Instant>,
    transition: transition::Transition,
    last_anchor: Option<RECT>,
    frame_items: (usize,usize),
    hover_state: Cell<(bool,bool)>,
    hover_until: Cell<Option<Instant>>,
}

impl TaskbarPreview {
    pub fn new(ctx: egui::Context) -> Self {
        ROOT_CONTEXT.with(|slot| *slot.borrow_mut() = Some(ctx));
        Self {
            hwnd: HWND::default(),
            parent: HWND::default(),
            parent_pid: 0,
            parent_dpi: 0,
            worker: None,
            snapshot: None,
            hook: HWINEVENTHOOK::default(),
            bitmap: None,
            applied_hash: None,
            placement: None,
            last_probe: None,
            last_capture: None,
            capture_seq: 0,
            pending_capture: None,
            status: None,
            shown: Cell::new(false),
            connection: Connection::Off,
            claimed: false,
            layout_epoch: 0,
            position_offset: 0.0,
            probe_error_since: None,
            transition: transition::Transition::default(),
            last_anchor: None,
            frame_items:(0,0),
            hover_state:Cell::new((false,false)),
            hover_until:Cell::new(None),
        }
    }

    pub fn take_open_request() -> bool {
        OPEN_REQUESTED.swap(false, Ordering::AcqRel)
    }
    pub fn take_actions()->Vec<daozai::taskbar_layout::Action> {
        NOTICE_ACTIONS.get_or_init(Default::default).lock().unwrap_or_else(|e|e.into_inner()).drain(..).collect()
    }

    pub fn reconcile(
        &mut self,
        enabled: bool,
        primary: Option<&daozai::display_layout::Display>,
        _scale: f32,
        position_offset: f32,
    ) -> Option<String> {
        self.position_offset = if position_offset.is_finite() {
            position_offset.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        if !enabled {
            self.destroy_child();
            self.worker = None;
            self.snapshot = None;
            self.bitmap = None;
            self.pending_capture = None;
            self.last_probe = None;
            self.connection = Connection::Off;
            self.claimed = false;
            self.probe_error_since = None;
            self.transition.cancel();
            self.last_anchor = None;
            self.set_status(None);
            return None;
        }
        let Some(display) = primary.filter(|display| display.primary) else {
            self.fail("请将岛仔移到主显示器；当前仅支持主屏任务栏，已回退普通岛仔");
            return self.status.clone();
        };
        if !windows_11_or_later() {
            self.fail("仅支持 Windows 11；当前已回退到普通岛仔");
            return self.status.clone();
        }
        let _dpi = match DpiContext::enter() {
            Some(context) => context,
            None => {
                self.fail("DPI 坐标模式不可确认，已回退到普通岛仔");
                return self.status.clone();
            }
        };
        let Some(shell) = (unsafe { taskbar_shell(display) }) else {
            self.destroy_child();
            self.invalidate_layout();
            self.fail("未找到有效主屏任务栏，已回退普通岛仔");
            return self.status.clone();
        };
        let layout_changed = LAYOUT_CHANGED.swap(false, Ordering::AcqRel);
        if layout_changed {
            self.invalidate_layout();
        }
        if shell.auto_hidden {
            if self.connection != Connection::AutoHidden {
                self.invalidate_layout();
            }
            self.hide_child();
            self.connection = Connection::AutoHidden;
            self.claimed = true;
            self.probe_error_since = None;
            self.set_status(Some(
                "任务栏已自动隐藏；收起岛仔随任务栏隐藏，位置已保留".into(),
            ));
            return self.status.clone();
        }
        if self.connection == Connection::AutoHidden {
            self.invalidate_layout();
        }
        if !self.parent.0.is_null()
            && (self.parent != shell.hwnd
                || self.parent_pid != shell.pid
                || self.parent_dpi != shell.dpi
                || !unsafe { IsWindow(self.hwnd).as_bool() })
        {
            self.destroy_child();
            self.invalidate_layout();
        }
        if self.snapshot.as_ref().is_some_and(|old|old.edge!=shell.edge || old.client!=unsafe{taskbar_client_rect(shell.hwnd)}.unwrap_or_default()) {
            self.invalidate_layout();
        }
        if self.worker.is_none() {
            self.worker = ROOT_CONTEXT
                .with(|slot| slot.borrow().clone())
                .and_then(ProbeWorker::start);
        }
        let Some(worker) = self.worker.as_ref() else {
            self.fail("任务栏位置检测线程不可用，已回退普通岛仔");
            return self.status.clone();
        };
        let mut result = None;
        while let Ok((epoch, received)) = worker.results.try_recv() {
            if epoch == self.layout_epoch {
                result = Some(received);
            }
        }
        if self
            .last_probe
            .is_none_or(|at| at.elapsed() >= PROBE_INTERVAL)
            && worker
                .requests
                .try_send((self.layout_epoch, display.clone()))
                .is_ok()
        {
            self.last_probe = Some(Instant::now());
        }
        match result {
            Some(Ok(ProbeOutcome::Layout(snapshot))) => {
                self.snapshot = Some(snapshot);
                self.probe_error_since = None;
            }
            Some(Ok(ProbeOutcome::AutoHidden)) => {
                self.invalidate_layout();
                self.wait_for_layout();
                return self.status.clone();
            }
            Some(Err(reason)) => {
                self.snapshot = None;
                // Providers can disappear briefly during the shell's reveal animation. Hide
                // both surfaces during a short retry, then use the ordinary safety fallback.
                let since = *self.probe_error_since.get_or_insert_with(Instant::now);
                if self.claimed && since.elapsed() < Duration::from_millis(1500) {
                    self.wait_for_layout();
                } else {
                    self.fail(&reason);
                }
                return self.status.clone();
            }
            None => {}
        }
        let Some(snapshot) = self
            .snapshot
            .as_ref()
            .filter(|snapshot| snapshot.at.elapsed() <= MAX_PROBE_AGE)
        else {
            self.wait_for_layout();
            return self.status.clone();
        };
        let parent = HWND(snapshot.parent as *mut _);
        if snapshot.edge!=shell.edge || (parent, snapshot.pid, snapshot.dpi) != (shell.hwnd, shell.pid, shell.dpi)
            || unsafe { taskbar_client_rect(parent) } != Some(snapshot.client)
        {
            self.invalidate_layout();
            self.wait_for_layout();
            return self.status.clone();
        }
        let (pid, dpi, client, blocked, start_verified) = (
            snapshot.pid,
            snapshot.dpi,
            snapshot.client,
            snapshot.blocked.clone(),
            snapshot.start_verified,
        );
        if self.parent != parent || self.parent_pid != pid || self.parent_dpi != dpi {
            self.destroy_child();
            self.parent = parent;
            self.parent_pid = pid;
            self.parent_dpi = dpi;
        }
        if self.hook.0.is_null() && !self.install_layout_hook() {
            self.fail("无法监听任务栏布局变化，已回退普通岛仔");
            return self.status.clone();
        }
        if self.hwnd.0.is_null() {
            if let Err(error) = self.create_child() {
                self.fail(&format!("任务栏子窗口创建失败：{error}；已回退普通岛仔"));
                return self.status.clone();
            }
        }
        let native_height=daozai::taskbar_layout::native_height(bar_thickness(client),dpi).unwrap_or(0) as i32;
        if self.bitmap.as_ref().is_some_and(|bitmap|(if shell.edge.vertical(){bitmap.size.0}else{bitmap.size.1})!=native_height) {
            self.hide_child();
            self.bitmap = None;
            self.pending_capture = None;
            self.last_capture = None;
            self.applied_hash = None;
        }
        let max_width=safe_gaps(client,&blocked,(EDGE_GAP as f32*dpi as f32/96.0).ceil() as i32)
            .into_iter().map(|(left,right)|right-left).max().unwrap_or(0);
        let minimum=(28.0*dpi as f32/96.0).ceil() as i32;
        if self.bitmap.as_ref().is_some_and(|bitmap|(if shell.edge.vertical(){bitmap.size.1}else{bitmap.size.0})>max_width) {
            self.hide_child();self.bitmap=None;self.applied_hash=None;self.last_capture=None;
        }
        let dimensions = self
            .bitmap
            .as_ref()
            .map(|bitmap| bitmap.size)
            .unwrap_or_else(|| {
                if shell.edge.vertical(){(native_height,minimum)}else{(minimum,native_height)}
            });
        let result = if !start_verified {
            Err("无法确认开始菜单边界，已回退普通岛仔".into())
        } else {
            unsafe { self.find_and_place(client, &blocked, dimensions) }
        };
        match result {
            Ok(placement) => {
                let moved = self.placement != Some(placement);
                self.placement = Some(placement);
                self.last_anchor = Some(placement.screen);
                if !self.apply_bitmap() {
                    self.fail("任务栏预览画面提交失败，已回退普通岛仔");
                } else {
                    self.connection = Connection::Ready;
                    self.claimed = true;
                    self.set_status(Some(
                        if self.bitmap.is_some() {
                            "已连接主屏任务栏预览；位置自动避让任务栏按钮"
                        } else {
                            "已确认任务栏安全空位，正在等待收起态画面"
                        }
                        .into(),
                    ));
                }
                if moved {
                    self.record_window();
                }
            }
            Err(reason) => self.fail(&reason),
        }
        self.status.clone()
    }

    fn invalidate_layout(&mut self) {
        self.hide_child();
        self.pending_capture=None;
        self.bitmap=None;self.applied_hash=None;self.last_capture=None;
        self.transition.cancel();self.last_anchor=None;
        NOTICE_HITS.get_or_init(Default::default).lock().unwrap_or_else(|e|e.into_inner()).clear();
        self.snapshot = None;
        self.placement = None;
        self.last_probe = None;
        self.layout_epoch = self.layout_epoch.wrapping_add(1);
    }

    fn wait_for_layout(&mut self) {
        // A pending retry must not erase the last completed probe's failure.
        // Only a new successful snapshot may leave the ordinary-island fallback.
        if self.connection == Connection::Failed {return;}
        self.hide_child();
        self.connection = Connection::Checking;
        self.set_status(Some(
            if self.claimed {
                "正在重新确认任务栏空位；收起岛仔暂时隐藏"
            } else {
                "正在确认任务栏安全空位，暂用普通岛仔"
            }
            .into(),
        ));
    }

    pub fn presentation(&self, expanded: bool, hidden: bool) -> Presentation {
        presentation(
            self.connection,
            self.claimed,
            self.is_ready(),
            expanded,
            hidden,
        )
    }

    pub fn owns_collapsed(&self) -> bool {
        !matches!(self.connection, Connection::Off | Connection::Failed)
            && (self.claimed || self.connection == Connection::AutoHidden)
    }

    pub fn take_transition_toggle() -> bool {
        transition::Transition::take_toggle()
    }
    pub fn transitioning(&self) -> bool {
        self.transition.active()
    }
    pub fn dock_bounds(&self,display:&daozai::display_layout::Display,avoid_top:bool)->daozai::display_layout::Bounds {
        let Some(edge)=self.edge() else{return display.dock_bounds(daozai::model::Dock::Bottom,avoid_top);};
        let mut bounds=display.bounds;
        let client=self.snapshot.as_ref().map(|s|s.client);
        if let Some(rect)=client {
            match edge {
                TaskbarEdge::Top=>bounds.top=rect.bottom,
                TaskbarEdge::Bottom=>bounds.bottom=rect.top,
                TaskbarEdge::Left=>bounds.left=rect.right,
                TaskbarEdge::Right=>bounds.right=rect.left,
            }
        }
        bounds
    }
    pub fn edge(&self)->Option<TaskbarEdge> {self.owns_collapsed().then(||self.snapshot.as_ref().map(|s|s.edge)).flatten()}
    pub fn floating_offset(&self,bounds:daozai::display_layout::Bounds,scale:f32,width:f32,height:f32)->Option<f32> {
        if !self.owns_collapsed(){return None;}
        let anchor=self.last_anchor?;
        if self.edge()?.vertical() {
            daozai::taskbar_layout::side_floating_offset(bounds,scale,height,(anchor.top+anchor.bottom) as f32*0.5)
        }else{daozai::taskbar_layout::floating_offset(bounds,scale,width,(anchor.left+anchor.right) as f32*0.5)}
    }
    pub fn collapsed_size(&self,ppp:f32)->Option<egui::Vec2> {
        if !self.owns_collapsed() || !ppp.is_finite() || ppp<=0.0{return None;}
        let size=self.bitmap.as_ref()?.size;
        Some(egui::vec2(size.0 as f32/ppp,size.1 as f32/ppp))
    }
    pub fn transition_blur_active(&self)->bool {self.transition.blur_active()}
    pub fn needs_main_backdrop(&self)->bool {self.transition.needs_main_backdrop()}
    pub fn adopt_backdrop(&mut self,backdrop:daozai::composition::Backdrop){self.transition.adopt_backdrop(backdrop);}
    pub fn take_open_backdrop(&mut self)->Option<daozai::composition::Backdrop>{self.transition.take_open_backdrop()}
    pub fn hide_for_exit(&mut self) {
        self.transition.cancel();
        self.show(false);
    }

    pub fn update_transition(
        &mut self,
        owner: HWND,
        expanded: bool,
        hidden: bool,
        excluded: bool,
        blur: bool,
    ) -> Option<bool> {
        self.transition.set_edge(self.edge().unwrap_or_default());
        self.transition.set_blur(blur && self.owns_collapsed());
        self.transition.update(
            owner,
            self.owns_collapsed(),
            expanded,
            self.last_anchor,
            self.bitmap.as_ref(),
            hidden,
            excluded,
        )
    }
    pub fn finish_transition_frame(&mut self, owns: Option<bool>) {
        self.transition.finish_frame(owns);
    }
    pub fn present_transition(&mut self, token: TransitionToken, size: [usize; 2], rgba: &[u8]) -> bool {
        self.transition.present(token, size, rgba)
    }
    pub fn confirm_transition_main_frame(&mut self,token:TransitionToken) {
        self.transition.confirm_main_frame(token);
    }
    pub fn request_transition(
        &mut self,
        surface: [usize; 2],
        bounds: egui::Rect,
        scale: f32,
        polygons: Vec<Vec<(f32, f32)>>,
        screen: RECT,
        expanded: bool,
        stable: bool,
        geometry: FrameGeometry,
    ) -> Option<egui::UserData> {
        self.transition
            .request_frame(surface, bounds, scale, polygons, screen, expanded, stable, transition::FrameSource::Floating,geometry)
    }
    pub fn request_taskbar_transition(
        &mut self,
        surface: [usize;2],
        bounds: egui::Rect,
        scale: f32,
        polygons: Vec<Vec<(f32,f32)>>,
    ) -> Option<egui::UserData> {
        let anchor=self.last_anchor?;
        let width=(bounds.width()*scale).round() as i32;
        let height=(bounds.height()*scale).round() as i32;
        if !self.is_ready() || (width,height)!=(anchor.right-anchor.left,anchor.bottom-anchor.top){return None;}
        self.transition.request_frame(surface,bounds,scale,polygons,anchor,false,true,transition::FrameSource::Taskbar,
            FrameGeometry::whole(width,height,0.0))
    }

    pub fn is_attached(&self) -> bool {
        !self.hwnd.0.is_null()
            && !self.parent.0.is_null()
            && unsafe { IsWindow(self.hwnd).as_bool() && IsWindow(self.parent).as_bool() }
    }

    pub fn is_ready(&self) -> bool {
        self.is_attached()
            && self.bitmap.is_some()
            && self.placement.is_some()
            && self
                .bitmap
                .as_ref()
                .is_some_and(|bitmap| self.applied_hash == Some(bitmap.hash))
    }

    pub fn can_capture(&self) -> bool {
        self.is_attached() && self.placement.is_some()
    }

    pub fn render_spec(&self,theme:daozai::taskbar_layout::Theme)->Option<daozai::taskbar_layout::Spec> {
        let snapshot=self.snapshot.as_ref().filter(|snapshot|snapshot.at.elapsed()<=MAX_PROBE_AGE)?;
        if self.connection!=Connection::Ready {return None;}
        let scale=snapshot.dpi as f32/96.0;
        let height=daozai::taskbar_layout::native_height(bar_thickness(snapshot.client),snapshot.dpi)?;
        let margin=(EDGE_GAP as f32*scale).ceil() as i32;
        let width=safe_gaps(snapshot.client,&snapshot.blocked,margin).into_iter().map(|(left,right)|right-left).max()?;
        if width<(28.0*scale).ceil() as i32 {return None;}
        let mut cursor=POINT::default();
        let hovered=self.shown.get() && unsafe {windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut cursor).is_ok()}
            && window_rect(self.hwnd).is_some_and(|rect|cursor.x>=rect.left&&cursor.x<rect.right&&cursor.y>=rect.top&&cursor.y<rect.bottom);
        let pressed=hovered && unsafe {GetAsyncKeyState(VK_LBUTTON.0 as i32)<0};
        if self.hover_state.replace((hovered,pressed))!=(hovered,pressed) {self.hover_until.set(Some(Instant::now()+Duration::from_millis(160)));}
        Some(daozai::taskbar_layout::Spec {edge:snapshot.edge, dpi_scale:scale,height_px:height,max_width_px:width as u32,theme,hovered,pressed})
    }

    pub fn show(&self, visible: bool) {
        if !self.is_attached() {
            return;
        }
        unsafe {
            let _ = ShowWindow(self.hwnd, if visible { SW_SHOWNOACTIVATE } else { SW_HIDE });
        }
        let shown = unsafe { IsWindowVisible(self.hwnd).as_bool() };
        if self.shown.replace(shown) != shown {
            self.record_window();
        }
    }

    fn record_window(&self) {
        let data = serde_json::json!({
            "pid":std::process::id(),
            "connection":format!("{:?}",self.connection),
            "ownsCollapsed":self.owns_collapsed(),
            "visible":self.is_attached() && unsafe {IsWindowVisible(self.hwnd).as_bool()},
            "child":self.hwnd.0 as usize,
            "parent":self.parent.0 as usize,
            "parentDpi":self.parent_dpi,
            "edge":format!("{:?}",self.edge()),"layoutEpoch":self.layout_epoch,
            "screenRect":window_rect(self.hwnd).map(|rect|[rect.left,rect.top,rect.right,rect.bottom]),
            "bitmapSize":self.bitmap.as_ref().map(|bitmap|bitmap.size),
            "positionOffset":self.position_offset,
            "visibleItems":self.frame_items.0,"totalItems":self.frame_items.1,
        });
        let _ = std::fs::write(
            daozai::model::config_dir().join("taskbar-preview-window.json"),
            data.to_string(),
        );
    }

    pub fn request_capture(
        &mut self,
        eligible: bool,
        surface: [usize; 2],
        bounds: egui::Rect,
        scale: f32,
        polygons: Vec<Vec<(f32, f32)>>,
        expected_size:[u32;2],
        items:(usize,usize),
        hits:Vec<daozai::taskbar_layout::Hit>,
        animated:bool,
    ) -> Option<egui::UserData> {
        if !eligible
            || !self.is_attached()
            || self.pending_capture.as_ref().is_some_and(|pending|pending.at.elapsed()<Duration::from_millis(500))
            || self
                .last_capture
                .is_some_and(|at| at.elapsed() < if animated || self.transition.active() || self.hover_until.get().is_some_and(|until|until>Instant::now()){Duration::from_millis(16)}else{CAPTURE_INTERVAL})
        {
            return None;
        }
        self.capture_seq = self.capture_seq.wrapping_add(1).max(1);
        self.pending_capture = Some(PendingCapture {
            token: CaptureToken(self.capture_seq),
            surface,
            bounds,
            scale,
            polygons,
            expected_size,
            hits,
            at:Instant::now(),
        });
        self.frame_items=items;
        self.last_capture = Some(Instant::now());
        Some(egui::UserData::new(eframe::TaggedFrameCapture {
            deadline: Instant::now() + Duration::from_secs_f64(1.0 / 60.0),
            user_data: egui::UserData::new(CaptureToken(self.capture_seq)),
        }))
    }

    pub fn present_screenshot(
        &mut self,
        token: CaptureToken,
        size: [usize; 2],
        rgba: &[u8],
    ) -> bool {
        if self.pending_capture.as_ref().is_none_or(|pending|pending.token!=token){return false;}
        let Some(pending) = self.pending_capture.take().filter(|pending| {
            pending.token == token
                && pending.surface == size
                && pending.scale.is_finite()
                && pending.scale > 0.0
                && rgba.len() == size[0].saturating_mul(size[1]).saturating_mul(4)
        }) else {
            return false;
        };
        let Some(mut bitmap) =
            crop_bitmap(size, rgba, pending.bounds, pending.scale, &pending.polygons)
        else {
            return false;
        };
        let Some(snapshot) = self.snapshot.as_ref() else {
            return false;
        };
        let native_height=daozai::taskbar_layout::native_height(bar_thickness(snapshot.client),snapshot.dpi);
        if native_height!=Some(pending.expected_size[if snapshot.edge.vertical(){0}else{1}]) || (bitmap.size.0-pending.expected_size[0] as i32).abs()>1
            || (bitmap.size.1-pending.expected_size[1] as i32).abs()>1 {return false;}
        // Revalidate safety for the new notification width, then move + replace pixels in
        // one layered-window submission. Do not hide the strip for a complete probe cycle.
        let (client,blocked,dpi)=(snapshot.client,snapshot.blocked.clone(),snapshot.dpi);
        let Some(placement)=choose_placement_with_gap(client,&blocked,bitmap.size.0,bitmap.size.1,self.position_offset,
            (EDGE_GAP as f32*dpi as f32/96.0).ceil() as i32) else {
            self.fail("通知卡片没有安全摆放空间，已回退普通岛仔");return false;
        };
        if !unsafe{IsWindow(self.parent).as_bool()&&IsWindow(self.hwnd).as_bool()}
            || unsafe{taskbar_client_rect(self.parent)}!=Some(client) {return false;}
        retain_taskbar_input(&mut bitmap, &pending.polygons);
        let moved=self.placement!=Some(placement);
        self.bitmap=Some(bitmap);self.applied_hash=None;self.placement=Some(placement);
        self.last_anchor=Some(placement.screen);
        if self.apply_bitmap(){
            *NOTICE_HITS.get_or_init(Default::default).lock().unwrap_or_else(|e|e.into_inner())=pending.hits;
            if moved{self.record_window();}
            true
        }else{false}
    }

    fn fail(&mut self, message: &str) {
        self.connection = Connection::Failed;
        self.transition.cancel();
        self.hide_child();
        self.pending_capture=None;
        self.placement = None;
        self.applied_hash = None;
        self.set_status(Some(message.into()));
    }

    fn set_status(&mut self, status: Option<String>) {
        if self.status != status {
            if let Some(message) = &status {
                let dir = daozai::model::config_dir();
                let _ = std::fs::create_dir_all(&dir);
                let _ = std::fs::write(dir.join("taskbar-preview-status.txt"), message);
            }
            self.status = status;
            self.record_window();
        }
    }

    fn create_child(&mut self) -> Result<(), String> {
        if !register_class() {
            return Err(format!("RegisterClassExW: {:?}", unsafe { GetLastError() }));
        }
        let _dpi = DpiContext::enter().ok_or_else(|| "无法设置子窗口 DPI 模式".to_string())?;
        let instance = unsafe { GetModuleHandleW(None) }
            .map_err(|error| format!("GetModuleHandleW: {error}"))?;
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                CLASS_NAME,
                w!(""),
                WS_CHILD | WS_CLIPSIBLINGS,
                0,
                0,
                1,
                1,
                self.parent,
                None,
                windows::Win32::Foundation::HINSTANCE(instance.0),
                None,
            )
        };
        let hwnd = hwnd.map_err(|error| format!("CreateWindowExW: {error}"))?;
        let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) };
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        let parent = unsafe { GetParent(hwnd).ok() };
        if style & WS_CHILD.0 as isize == 0
            || parent != Some(self.parent)
            || dpi == 0
            || dpi != self.parent_dpi
        {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return Err(format!(
                "创建后校验 style={style:#x}, parent={parent:?}, expected={:?}, dpi={dpi}/{:?}",
                self.parent, self.parent_dpi
            ));
        }
        self.hwnd = hwnd;
        Ok(())
    }

    unsafe fn find_and_place(
        &mut self,
        client: RECT,
        blocked: &[RECT],
        dimensions: (i32, i32),
    ) -> Result<Placement, String> {
        if !IsWindow(self.parent).as_bool() || !IsWindow(self.hwnd).as_bool() {
            return Err("Explorer 正在重启或任务栏句柄已失效，已回退到普通岛仔".into());
        }
        let (width, height) = dimensions;
        let placement = choose_placement_with_gap(client, blocked, width, height, self.position_offset,
            (EDGE_GAP as f32*self.parent_dpi as f32/96.0).ceil() as i32)
            .ok_or_else(|| {
            "任务栏没有足够的安全空位（或收起条过大），已回退到普通岛仔".to_string()
        })?;
        let flags = SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOSENDCHANGING;
        SetWindowPos(
            self.hwnd,
            HWND_TOP,
            placement.client_x,
            placement.client_y,
            width,
            height,
            flags,
        )
        .map_err(|_| "任务栏子窗口定位失败，已回退到普通岛仔".to_string())?;
        if !child_position_matches(self.hwnd, self.parent, placement.screen) {
            return Err("任务栏客户区坐标校验失败，已回退到普通岛仔".into());
        }
        if !rect_contains(client, placement.screen)
            || blocked
                .iter()
                .any(|blocked| rect_intersects(expand_rect(*blocked, EDGE_GAP), placement.screen))
        {
            return Err("任务栏位置或按钮边界变化，无法确认安全空位".into());
        }
        Ok(placement)
    }

    fn apply_bitmap(&mut self) -> bool {
        let (Some(bitmap), Some(placement)) = (&self.bitmap, self.placement) else {
            return true;
        };
        if self.applied_hash == Some(bitmap.hash) {
            return true;
        }
        let _dpi = match DpiContext::enter() {
            Some(context) => context,
            None => return false,
        };
        let result = unsafe { draw_layered(self.hwnd, placement, bitmap) };
        if result && child_position_matches(self.hwnd, self.parent, placement.screen) {
            self.applied_hash = Some(bitmap.hash);
            set_hit_mask(bitmap.size, &bitmap.alpha);
            true
        } else {
            false
        }
    }

    fn hide_child(&self) {
        self.show(false);
    }

    fn destroy_child(&mut self) {
        self.hide_child();
        NOTICE_HITS.get_or_init(Default::default).lock().unwrap_or_else(|e|e.into_inner()).clear();
        PRESSED_ACTION.with(|slot|slot.borrow_mut().take());
        PRESSED_BODY.with(|slot|slot.set(false));
        if !self.hwnd.0.is_null() && unsafe { IsWindow(self.hwnd).as_bool() } {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
        self.hwnd = HWND::default();
        self.parent = HWND::default();
        self.parent_pid = 0;
        self.parent_dpi = 0;
        self.placement = None;
        self.applied_hash = None;
        if !self.hook.0.is_null() {
            unsafe {
                let _ = UnhookWinEvent(self.hook);
            }
            self.hook = HWINEVENTHOOK::default();
        }
        WATCHED_PARENT.store(0, Ordering::Release);
        set_hit_mask((0, 0), &[]);
    }
}

impl Drop for TaskbarPreview {
    fn drop(&mut self) {
        self.destroy_child();
        if !self.hook.0.is_null() {
            unsafe {
                let _ = UnhookWinEvent(self.hook);
            }
        }
        WATCHED_PARENT.store(0, Ordering::Release);
        self.worker = None;
        ROOT_CONTEXT.with(|slot| *slot.borrow_mut() = None);
    }
}

impl TaskbarPreview {
    fn install_layout_hook(&mut self) -> bool {
        if !self.hook.0.is_null() {
            unsafe {
                let _ = UnhookWinEvent(self.hook);
            }
        }
        WATCHED_PARENT.store(self.parent.0 as isize, Ordering::Release);
        self.hook = unsafe {
            SetWinEventHook(
                EVENT_OBJECT_CREATE,
                EVENT_OBJECT_LOCATIONCHANGE,
                None,
                Some(taskbar_layout_event),
                self.parent_pid,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        };
        !self.hook.0.is_null()
    }
}

unsafe extern "system" fn taskbar_layout_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    object_id: i32,
    _child_id: i32,
    _event_thread: u32,
    _event_time: u32,
) {
    if !matches!(
        event,
        EVENT_OBJECT_CREATE | EVENT_OBJECT_DESTROY | EVENT_OBJECT_LOCATIONCHANGE
    ) || hwnd.0.is_null()
        || object_id != OBJID_WINDOW.0 && object_id != OBJID_CLIENT.0
    {
        return;
    }
    let watched = HWND(WATCHED_PARENT.load(Ordering::Acquire) as *mut _);
    if hwnd != watched && GetAncestor(hwnd, GA_ROOT) != watched {
        return;
    }
    LAYOUT_CHANGED.store(true, Ordering::Release);
    ROOT_CONTEXT.with(|slot| {
        if let Some(ctx) = slot.borrow().as_ref() {
            ctx.request_repaint_of(egui::ViewportId::ROOT);
        }
    });
}

struct DpiContext(DPI_AWARENESS_CONTEXT);
impl DpiContext {
    fn enter() -> Option<Self> {
        let old =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        (!old.0.is_null()).then_some(Self(old))
    }
}
impl Drop for DpiContext {
    fn drop(&mut self) {
        unsafe {
            let _ = SetThreadDpiAwarenessContext(self.0);
        }
    }
}

fn register_class() -> bool {
    *CLASS_REGISTERED.get_or_init(|| unsafe {
        let Ok(instance) = GetModuleHandleW(None) else {
            return false;
        };
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(preview_proc),
            hInstance: windows::Win32::Foundation::HINSTANCE(instance.0),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        RegisterClassExW(&class) != 0
            || GetLastError() == windows::Win32::Foundation::ERROR_CLASS_ALREADY_EXISTS
    })
}

unsafe extern "system" fn preview_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_NCHITTEST => {
            let sx = (lparam.0 as u32 as u16 as i16) as i32;
            let sy = ((lparam.0 as u32 >> 16) as u16 as i16) as i32;
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect).is_ok() && alpha_at(sx - rect.left, sy - rect.top) {
                LRESULT(HTCLIENT as isize)
            } else {
                LRESULT(HTTRANSPARENT as isize)
            }
        }
        WM_MOUSEMOVE => {
            let mut track=TRACKMOUSEEVENT{cbSize:std::mem::size_of::<TRACKMOUSEEVENT>() as u32,dwFlags:TME_LEAVE,hwndTrack:hwnd,..Default::default()};
            let _=TrackMouseEvent(&mut track);
            if preview_has_capture(hwnd) {
                let point=mouse_point(lparam);
                let pressed=PRESSED_ACTION.with(|slot|slot.borrow().clone());
                if let Some(action)=pressed.as_ref().and_then(|pressed|notice_drag_action(point,pressed)){queue_notice_action(action);}
            }
            ROOT_CONTEXT.with(|slot|if let Some(ctx)=slot.borrow().as_ref(){ctx.request_repaint_of(egui::ViewportId::ROOT);});
            LRESULT(0)
        }
        0x02A3 => { // WM_MOUSELEAVE (declared under Controls in windows-rs)
            ROOT_CONTEXT.with(|slot|if let Some(ctx)=slot.borrow().as_ref(){ctx.request_repaint_of(egui::ViewportId::ROOT);});
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let _ = SetCapture(hwnd);
            let action=notice_action_at(mouse_point(lparam));
            if let Some(action)=action.as_ref().filter(|a|matches!(a.op,daozai::taskbar_layout::NoticeOp::Volume(_))) {queue_notice_action(action.clone());}
            PRESSED_BODY.with(|slot|slot.set(action.is_none()));
            PRESSED_ACTION.with(|slot|*slot.borrow_mut()=action);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let pressed=PRESSED_ACTION.with(|slot|slot.borrow_mut().take());
            let body=PRESSED_BODY.with(|slot|slot.replace(false));
            let _ = ReleaseCapture();
            let x = (lparam.0 as u32 as u16 as i16) as i32;
            let y = ((lparam.0 as u32 >> 16) as u16 as i16) as i32;
            if alpha_at(x, y) {
                let released=notice_action_at(egui::pos2(x as f32,y as f32));
                if let (Some(pressed),Some(released))=(pressed,released.as_ref()) {
                    if pressed.key==released.key&&std::mem::discriminant(&pressed.op)==std::mem::discriminant(&released.op){queue_notice_action(released.clone());}
                }else if body&&released.is_none(){request_open();}
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED|WM_CANCELMODE=>{
            PRESSED_ACTION.with(|slot|slot.borrow_mut().take());PRESSED_BODY.with(|slot|slot.set(false));LRESULT(0)
        }
        WM_MOUSEWHEEL=>{
            let mut point=POINT{x:mouse_point(lparam).x as i32,y:mouse_point(lparam).y as i32};
            let _=windows::Win32::Graphics::Gdi::ScreenToClient(hwnd,&mut point);
            if let Some(mut action)=notice_action_at(egui::pos2(point.x as f32,point.y as f32))
                .filter(|action|matches!(action.op,daozai::taskbar_layout::NoticeOp::Volume(_))) {
                let delta=(wparam.0 as u32>>16) as u16 as i16 as i32;
                action.op=daozai::taskbar_layout::NoticeOp::VolumeStep(delta*4/120);queue_notice_action(action);
            }
            LRESULT(0)
        }
        WM_KEYDOWN
            if wparam.0 as u32 == VK_RETURN.0 as u32 || wparam.0 as u32 == VK_SPACE.0 as u32 =>
        {
            request_open();
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn mouse_point(param:LPARAM)->egui::Pos2 {egui::pos2(param.0 as u32 as u16 as i16 as f32,(param.0 as u32>>16) as u16 as i16 as f32)}
unsafe fn preview_has_capture(hwnd:HWND)->bool {windows::Win32::UI::Input::KeyboardAndMouse::GetCapture()==hwnd}
fn notice_action_at(point:egui::Pos2)->Option<daozai::taskbar_layout::Action> {
    let hits=NOTICE_HITS.get_or_init(Default::default).lock().unwrap_or_else(|e|e.into_inner());
    let hit=hits.iter().rev().find(|hit|hit.rect.contains(point))?;
    let mut action=hit.action.clone();
    if matches!(action.op,daozai::taskbar_layout::NoticeOp::Volume(_)) {
        action.op=daozai::taskbar_layout::NoticeOp::Volume(((point.x-hit.rect.left())/hit.rect.width()*100.0).clamp(0.0,100.0).round() as u32);
    }
    Some(action)
}
fn notice_drag_action(point:egui::Pos2,pressed:&daozai::taskbar_layout::Action)->Option<daozai::taskbar_layout::Action> {
    use daozai::taskbar_layout::NoticeOp;
    if !matches!(pressed.op,NoticeOp::Volume(_)){return None;}
    let hits=NOTICE_HITS.get_or_init(Default::default).lock().unwrap_or_else(|e|e.into_inner());
    let hit=hits.iter().find(|hit|hit.action.key==pressed.key&&matches!(hit.action.op,NoticeOp::Volume(_)))?;
    Some(daozai::taskbar_layout::Action{key:pressed.key.clone(),op:NoticeOp::Volume(
        ((point.x-hit.rect.left())/hit.rect.width()*100.0).clamp(0.0,100.0).round() as u32)})
}
fn queue_notice_action(action:daozai::taskbar_layout::Action) {
    let mut queue=NOTICE_ACTIONS.get_or_init(Default::default).lock().unwrap_or_else(|e|e.into_inner());
    if matches!(action.op,daozai::taskbar_layout::NoticeOp::Volume(_)) {
        queue.retain(|old|old.key!=action.key||!matches!(old.op,daozai::taskbar_layout::NoticeOp::Volume(_)));
    }
    if queue.len()<32 {queue.push_back(action);}
    drop(queue);
    ROOT_CONTEXT.with(|slot|if let Some(ctx)=slot.borrow().as_ref(){ctx.request_repaint_of(egui::ViewportId::ROOT);});
}

fn request_open() {
    OPEN_REQUESTED.store(true, Ordering::Release);
    ROOT_CONTEXT.with(|slot| {
        if let Some(ctx) = slot.borrow().as_ref() {
            ctx.request_repaint_of(egui::ViewportId::ROOT);
        }
    });
}

fn set_hit_mask(width: (i32, i32), alpha: &[u8]) {
    let slot = HIT_MASK.get_or_init(|| Mutex::new(None));
    *slot.lock().unwrap_or_else(|error| error.into_inner()) =
        (width.0 > 0 && width.1 > 0 && alpha.len() == width.0 as usize * width.1 as usize)
            .then(|| (width.0 as usize, width.1 as usize, alpha.to_vec()));
}

fn alpha_at(x: i32, y: i32) -> bool {
    if x < 0 || y < 0 {
        return false;
    }
    HIT_MASK
        .get()
        .and_then(|slot| slot.lock().ok())
        .and_then(|mask| {
            mask.as_ref().and_then(|(width, height, alpha)| {
                ((x as usize) < *width && (y as usize) < *height)
                    .then(|| alpha[y as usize * width + x as usize] >= 8)
            })
        })
        .unwrap_or(false)
}

fn crop_bitmap(
    size: [usize; 2],
    rgba: &[u8],
    bounds: egui::Rect,
    scale: f32,
    polygons: &[Vec<(f32, f32)>],
) -> Option<Bitmap> {
    crop_bitmap_impl(size,rgba,bounds,scale,polygons,true)
}

fn crop_transition_bitmap(size:[usize;2],rgba:&[u8],bounds:egui::Rect,scale:f32,polygons:&[Vec<(f32,f32)>])->Option<Bitmap> {
    // Authentic alpha includes the shadow outside the body. The body outline is
    // only a fallback for opaque readbacks, not the clipping boundary of a shadow.
    crop_bitmap_impl(size,rgba,bounds,scale,polygons,false)
}

fn crop_bitmap_impl(size:[usize;2],rgba:&[u8],bounds:egui::Rect,scale:f32,polygons:&[Vec<(f32,f32)>],clip_real_alpha:bool)->Option<Bitmap> {
    if !scale.is_finite() || scale <= 0.0 || !bounds.is_positive() {
        return None;
    }
    let x0 = (bounds.left() * scale).floor().max(0.0) as usize;
    let y0 = (bounds.top() * scale).floor().max(0.0) as usize;
    let x1 = (bounds.right() * scale).ceil().max(0.0) as usize;
    let y1 = (bounds.bottom() * scale).ceil().max(0.0) as usize;
    let (x0, y0, x1, y1) = (
        x0.min(size[0]),
        y0.min(size[1]),
        x1.min(size[0]),
        y1.min(size[1]),
    );
    if rgba.len() != size[0].saturating_mul(size[1]).saturating_mul(4)
        || x1 <= x0
        || y1 <= y0
        || x1 - x0 > 4096
        || y1 - y0 > 2400
        || (x1 - x0).saturating_mul(y1 - y0) > 8_000_000
    {
        return None;
    }
    let (width, height) = (x1 - x0, y1 - y0);
    let mut bgra = vec![0; width * height * 4];
    let mut alpha = vec![0; width * height];
    for y in 0..height {
        for x in 0..width {
            let src = ((y0 + y) * size[0] + x0 + x) * 4;
            let dst = (y * width + x) * 4;
            // Egui's readback and the existing layered renderer use premultiplied RGBA.
            bgra[dst..dst + 4].copy_from_slice(&[
                rgba[src + 2],
                rgba[src + 1],
                rgba[src],
                rgba[src + 3],
            ]);
            alpha[y * width + x] = rgba[src + 3];
        }
    }
    let has_alpha = [
        alpha[0],
        alpha[width - 1],
        alpha[(height - 1) * width],
        alpha[height * width - 1],
    ]
    .iter()
    .any(|value| *value < 255);
    if !has_alpha {
        if polygons.is_empty() {
            return None;
        }
        let mask = daozai::layered::coverage_mask([width, height], polygons);
        for (pixel, &coverage) in bgra.chunks_exact_mut(4).zip(&mask) {
            // GDI consumes premultiplied BGRA; GL readback can be opaque, so clip it to the island outline.
            pixel[0] = pixel[0].min(coverage);
            pixel[1] = pixel[1].min(coverage);
            pixel[2] = pixel[2].min(coverage);
            pixel[3] = coverage;
        }
        alpha = mask;
    } else if clip_real_alpha && !polygons.is_empty() {
        let mask = daozai::layered::coverage_mask([width, height], polygons);
        for (pixel, &coverage) in bgra.chunks_exact_mut(4).zip(&mask) {
            let a = pixel[3].min(coverage);
            pixel[0] = pixel[0].min(a);
            pixel[1] = pixel[1].min(a);
            pixel[2] = pixel[2].min(a);
            pixel[3] = a;
        }
        for (alpha, &coverage) in alpha.iter_mut().zip(mask.iter()) {
            *alpha = (*alpha).min(coverage);
        }
    }
    let mut hash = 0xcbf29ce484222325u64;
    for byte in bgra.iter() {
        hash = (hash ^ *byte as u64).wrapping_mul(0x100000001b3);
    }
    Some(Bitmap {
        size: (width as i32, height as i32),
        bgra,
        alpha,
        hash,
    })
}

/// Alpha-zero layered pixels never receive mouse messages, including WM_NCHITTEST.
/// Keep a 1/255 input carrier only inside the already validated rounded strip. The
/// hit mask uses geometry so blank gaps remain clickable; neighboring buttons and
/// rounded corners stay transparent. Transition screenshots keep their exact alpha.
fn retain_taskbar_input(bitmap: &mut Bitmap, polygons: &[Vec<(f32, f32)>]) {
    if polygons.is_empty() { return; }
    let mask = daozai::layered::coverage_mask([bitmap.size.0 as usize, bitmap.size.1 as usize], polygons);
    for (pixel, &coverage) in bitmap.bgra.chunks_exact_mut(4).zip(&mask) {
        if coverage >= 8 && pixel[3] == 0 {
            pixel.copy_from_slice(&[0, 0, 0, 1]);
        }
    }
    bitmap.alpha = mask;
    bitmap.hash = bitmap.bgra.iter().fold(0xcbf29ce484222325u64, |hash, byte|
        (hash ^ *byte as u64).wrapping_mul(0x100000001b3));
}

unsafe fn draw_layered(hwnd: HWND, placement: Placement, bitmap: &Bitmap) -> bool {
    let rect = placement.screen;
    if bitmap.size.0 <= 0
        || bitmap.size.1 <= 0
        || rect.right - rect.left != bitmap.size.0
        || rect.bottom - rect.top != bitmap.size.1
    {
        return false;
    }
    let dc = CreateCompatibleDC(None);
    if dc.is_invalid() {
        return false;
    }
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: bitmap.size.0,
            biHeight: -bitmap.size.1,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
    let Ok(dib) = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
        let _ = DeleteDC(dc);
        return false;
    };
    if bits.is_null() {
        let _ = DeleteObject(dib);
        let _ = DeleteDC(dc);
        return false;
    }
    std::ptr::copy_nonoverlapping(bitmap.bgra.as_ptr(), bits.cast::<u8>(), bitmap.bgra.len());
    let old = SelectObject(dc, dib);
    let _ = GdiFlush();
    let destination = POINT {
        // UpdateLayeredWindow interprets WS_CHILD destinations in the parent client area.
        x: placement.client_x,
        y: placement.client_y,
    };
    let source = POINT { x: 0, y: 0 };
    let size = SIZE {
        cx: bitmap.size.0,
        cy: bitmap.size.1,
    };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let ok = UpdateLayeredWindow(
        hwnd,
        None,
        Some(&destination),
        Some(&size),
        dc,
        Some(&source),
        COLORREF(0),
        Some(&blend),
        ULW_ALPHA,
    )
    .is_ok();
    if !old.is_invalid() {
        let _ = SelectObject(dc, old);
    }
    let _ = DeleteObject(dib);
    let _ = DeleteDC(dc);
    ok
}

fn windows_11_or_later() -> bool {
    *IS_WINDOWS_11.get_or_init(|| unsafe {
        let mut buffer = [0u16; 32];
        let mut bytes = (buffer.len() * std::mem::size_of::<u16>()) as u32;
        let status = RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"),
            w!("CurrentBuildNumber"),
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut bytes),
        );
        status == windows::Win32::Foundation::ERROR_SUCCESS
            && String::from_utf16_lossy(
                &buffer[..buffer
                    .iter()
                    .position(|value| *value == 0)
                    .unwrap_or(buffer.len())],
            )
            .parse::<u32>()
            .is_ok_and(|build| build >= 22_000)
    })
}

#[derive(Clone, Copy)]
struct TaskbarShell {
    edge:TaskbarEdge,
    hwnd: HWND,
    pid: u32,
    dpi: u32,
    auto_hidden: bool,
}

fn taskbar_visibility(monitor:RECT,rect:RECT,auto_hide:bool,visible:bool)->Option<(TaskbarEdge,bool)> {
    let w=rect.right-rect.left;let h=rect.bottom-rect.top;
    let vertical=h>w;
    let (m,r)=if vertical {(transpose(monitor),transpose(rect))}else{(monitor,rect)};
    let thickness=r.bottom-r.top;
    if r.right-r.left<(m.right-m.left)*4/5 || !(MIN_TASKBAR_HEIGHT..=MAX_TASKBAR_HEIGHT).contains(&thickness)
        || (r.left-m.left).abs()>2 || (r.right-m.right).abs()>2 {return None;}
    let near_top=(r.top-m.top).abs()<=2;
    let near_bottom=(r.bottom-m.bottom).abs()<=2;
    let top_slide=auto_hide && r.top>=m.top-thickness-2 && r.top<=m.top+2 && r.bottom>=m.top-2 && r.bottom<=m.top+thickness+2;
    let bottom_slide=auto_hide && r.top>=m.bottom-thickness-2 && r.top<=m.bottom+2 && r.bottom>=m.bottom-2 && r.bottom<=m.bottom+thickness+2;
    let (top,hidden)=if near_top {(true,!visible)}else if near_bottom {(false,!visible)}else if top_slide {(true,true)}else if bottom_slide {(false,true)}else{return None;};
    if !visible&&!auto_hide{return None;}
    let edge=match (vertical,top){(false,true)=>TaskbarEdge::Top,(false,false)=>TaskbarEdge::Bottom,(true,true)=>TaskbarEdge::Left,(true,false)=>TaskbarEdge::Right};
    Some((edge,hidden))
}
#[cfg(test)]
fn bottom_taskbar_visibility(monitor:RECT,rect:RECT,auto_hide:bool,visible:bool)->Option<bool> {
    taskbar_visibility(monitor,rect,auto_hide,visible).filter(|(edge,_)|*edge==TaskbarEdge::Bottom).map(|(_,hidden)|hidden)
}
fn transpose(r:RECT)->RECT {RECT{left:r.top,top:r.left,right:r.bottom,bottom:r.right}}
fn axis_rect(r:RECT,vertical:bool)->RECT {if vertical{transpose(r)}else{r}}
fn bar_vertical(r:RECT)->bool {r.bottom-r.top>r.right-r.left}
fn bar_thickness(r:RECT)->i32 {if bar_vertical(r){r.right-r.left}else{r.bottom-r.top}}

unsafe fn taskbar_shell(display: &daozai::display_layout::Display) -> Option<TaskbarShell> {
    use windows::Win32::UI::Shell::{
        SHAppBarMessage, ABE_BOTTOM, ABE_TOP, ABE_LEFT, ABE_RIGHT, ABM_GETAUTOHIDEBAREX, APPBARDATA,
    };
    let hwnd = FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()).ok()?;
    let mut pid = 0;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if !is_explorer_process(pid) {
        return None;
    }
    let rect = window_rect(hwnd)?;
    let dpi = GetDpiForWindow(hwnd);
    if pid == 0 || dpi == 0 || dpi != display.dpi {
        return None;
    }
    let monitor = RECT {
        left: display.bounds.left,
        top: display.bounds.top,
        right: display.bounds.right,
        bottom: display.bounds.bottom,
    };
    let (edge,_)=taskbar_visibility(monitor,rect,true,true)?;
    let mut data = APPBARDATA {
        cbSize: std::mem::size_of::<APPBARDATA>() as u32,
        uEdge: match edge {TaskbarEdge::Top=>ABE_TOP,TaskbarEdge::Bottom=>ABE_BOTTOM,TaskbarEdge::Left=>ABE_LEFT,TaskbarEdge::Right=>ABE_RIGHT},
        rc: monitor,
        ..Default::default()
    };
    let auto_hide = SHAppBarMessage(ABM_GETAUTOHIDEBAREX, &mut data) == hwnd.0 as usize;
    let mut auto_hidden =
        taskbar_visibility(monitor, rect, auto_hide, IsWindowVisible(hwnd).as_bool())?.1;
    if auto_hide && !auto_hidden {
        // Some Explorer builds retain the resting rectangle. Sample the shell surface without
        // moving it or changing its task-list width. Our child has the same GA_ROOT as the bar.
        let axis=axis_rect(rect,edge.vertical());
        let inset=(axis.right-axis.left).min(16).max(2)/2;
        let y=axis.top+(axis.bottom-axis.top)/2;
        auto_hidden = ![
            axis.left + inset,
            (axis.left + axis.right) / 2,
            axis.right - inset,
        ]
        .into_iter()
        .any(|x| GetAncestor(WindowFromPoint(if edge.vertical(){POINT{x:y,y:x}}else{POINT{x,y}}), GA_ROOT) == hwnd);
    }
    Some(TaskbarShell {
        edge,
        hwnd,
        pid,
        dpi,
        auto_hidden,
    })
}

unsafe fn taskbar_window(display: &daozai::display_layout::Display) -> Option<(HWND, u32, u32)> {
    let shell = taskbar_shell(display)?;
    (!shell.auto_hidden).then_some((shell.hwnd, shell.pid, shell.dpi))
}

unsafe fn taskbar_client_rect(hwnd: HWND) -> Option<RECT> {
    let mut client = RECT::default();
    GetClientRect(hwnd, &mut client).ok()?;
    let mut corners = [
        POINT {
            x: client.left,
            y: client.top,
        },
        POINT {
            x: client.right,
            y: client.bottom,
        },
    ];
    MapWindowPoints(hwnd, HWND::default(), &mut corners);
    let client = RECT {
        left: corners[0].x,
        top: corners[0].y,
        right: corners[1].x,
        bottom: corners[1].y,
    };
    (client.right > client.left && client.bottom > client.top).then_some(client)
}

unsafe fn is_explorer_process(pid: u32) -> bool {
    let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
        return false;
    };
    let mut name = [0u16; 32768];
    let mut length = name.len() as u32;
    let ok = QueryFullProcessImageNameW(
        process,
        PROCESS_NAME_FORMAT(0),
        windows::core::PWSTR(name.as_mut_ptr()),
        &mut length,
    )
    .is_ok();
    let _ = windows::Win32::Foundation::CloseHandle(process);
    ok && String::from_utf16_lossy(&name[..length as usize])
        .rsplit(['\\', '/'])
        .next()
        .is_some_and(|name| name.eq_ignore_ascii_case("explorer.exe"))
}

unsafe fn inspect_taskbar(
    taskbar: HWND,
    display: &daozai::display_layout::Display,
    automation: Option<&IUIAutomation>,
) -> Result<(RECT, Vec<RECT>, u32, bool), String> {
    let Some(ui) = automation else {
        return Err("无法读取任务栏按钮位置，已回退到普通岛仔".into());
    };
    let (current, pid, dpi) = taskbar_window(display)
        .ok_or_else(|| "任务栏窗口句柄或 DPI 校验失败，已回退到普通岛仔".to_string())?;
    let mut expected_pid = 0;
    GetWindowThreadProcessId(taskbar, Some(&mut expected_pid));
    if current != taskbar || pid != expected_pid {
        return Err("Explorer 任务栏已重建，正在重新连接".into());
    }
    let mut client = RECT::default();
    GetClientRect(taskbar, &mut client).map_err(|_| "无法读取任务栏客户区".to_string())?;
    let mut corners = [
        POINT {
            x: client.left,
            y: client.top,
        },
        POINT {
            x: client.right,
            y: client.bottom,
        },
    ];
    if MapWindowPoints(taskbar, HWND::default(), &mut corners) == 0
        && (corners[0].x, corners[0].y, corners[1].x, corners[1].y) == (0, 0, 0, 0)
    {
        return Err("任务栏客户区坐标校验失败".into());
    }
    let client = RECT {
        left: corners[0].x,
        top: corners[0].y,
        right: corners[1].x,
        bottom: corners[1].y,
    };
    if client.right <= client.left || client.bottom <= client.top {
        return Err("任务栏客户区尺寸无效".into());
    }

    // Prefer the full native tray rectangle. Recent WinUI shells can leave this
    // legacy child empty; in that case verify its complete span through UIA below.
    let tray_rect = FindWindowExW(taskbar, None, w!("TrayNotifyWnd"), PCWSTR::null())
        .ok().and_then(window_rect);
    if tray_rect.is_some_and(|tray_rect|tray_rect.left < client.left
        || tray_rect.right > client.right
        || tray_rect.top < client.top
        || tray_rect.bottom > client.bottom
        || tray_rect.right - tray_rect.left <= 0)
    {
        return Err("通知区位置超出任务栏客户区".into());
    }

    let root = ui
        .ElementFromHandle(taskbar)
        .map_err(|_| "UI Automation 暂不可用".to_string())?;
    let mut conditions = Vec::new();
    for control_type in [
        UIA_ButtonControlTypeId,
        UIA_ListItemControlTypeId,
        UIA_EditControlTypeId,
        UIA_MenuItemControlTypeId,
        UIA_TabItemControlTypeId,
        UIA_CheckBoxControlTypeId,
        UIA_ComboBoxControlTypeId,
        UIA_HyperlinkControlTypeId,
        UIA_CustomControlTypeId,
        UIA_DataItemControlTypeId,
        UIA_ImageControlTypeId,
    ] {
        conditions.push(Some(
            ui.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(control_type.0))
                .map_err(|_| "无法筛选任务栏按钮".to_string())?,
        ));
    }
    let condition = ui
        .CreateOrConditionFromNativeArray(&conditions)
        .map_err(|_| "无法筛选任务栏按钮".to_string())?;
    let buttons = root
        .FindAll(TreeScope_Descendants, &condition)
        .map_err(|_| "任务栏按钮边界读取超时".to_string())?;
    let length = buttons
        .Length()
        .map_err(|_| "任务栏按钮边界读取超时".to_string())?;
    if !(1..=512).contains(&length) {
        return Err("任务栏按钮清单为空或异常".into());
    }
    let margin=(EDGE_GAP as f32*dpi as f32/96.0).ceil() as i32;
    let mut blocked:Vec<RECT> = tray_rect.into_iter().map(|rect|expand_rect(rect,margin)).collect();
    let mut tray_buttons=Vec::new();
    let mut tray_right_edge=false;
    let mut has_start = false;
    for index in 0..length {
        let Ok(button) = buttons.GetElement(index) else {
            return Err("任务栏按钮位置读取不完整".into());
        };
        if button
            .CurrentProcessId()
            .is_ok_and(|pid| pid as u32 == windows::Win32::System::Threading::GetCurrentProcessId())
        {
            continue;
        }
        if button
            .CurrentIsOffscreen()
            .is_ok_and(|offscreen| offscreen.as_bool())
        {
            continue;
        }
        let Ok(rect) = button.CurrentBoundingRectangle() else {
            return Err("任务栏按钮坐标读取不完整".into());
        };
        if rect.right <= rect.left || rect.bottom <= rect.top {
            continue;
        }
        // UIA reports physical screen coordinates. Oversized container-like buttons are rejected
        // as a whole rather than mistaken for a free region.
        if rect.right - rect.left > client.right - client.left
            || rect.bottom - rect.top > client.bottom - client.top
        {
            return Err("任务栏按钮边界无法确认".into());
        }
        let mut button_rect = RECT {
            left: rect.left,
            top: rect.top,
            right: rect.right,
            bottom: rect.bottom,
        };
        if !rect_intersects(button_rect, client) {
            continue;
        }
        button_rect.left = button_rect.left.max(client.left);
        button_rect.top = button_rect.top.max(client.top);
        button_rect.right = button_rect.right.min(client.right);
        button_rect.bottom = button_rect.bottom.min(client.bottom);
        // New WinUI taskbars retain a zero-sized TrayNotifyWnd. Verify the real
        // tray through Explorer-owned SystemTray peers; never infer it from empty space.
        let class=button.CurrentClassName().map(|value|value.to_string()).unwrap_or_default();
        let id=button.CurrentAutomationId().map(|value|value.to_string()).unwrap_or_default();
        if class.starts_with("SystemTray.") && matches!(id.as_str(),"SystemTrayIcon"|"NotifyItemIcon")
            && button.CurrentProcessId().is_ok_and(|owner|owner as u32==pid)
        {
            tray_right_edge|=class=="SystemTray.ShowDesktopButton" && (if bar_vertical(client){rect.bottom-client.bottom}else{rect.right-client.right}).abs()<=2;
            tray_buttons.push(button_rect);
        }
        let name = button
            .CurrentName()
            .map(|name| name.to_string())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let normalized = name.trim();
        has_start |= matches!(normalized, "开始" | "開始" | "start" | "start button")
            || normalized.starts_with("开始 ")
            || normalized.starts_with("start ");
        blocked.push(expand_rect(button_rect, margin));
    }
    if !has_start {
        return Err("无法从无障碍树确认开始按钮边界".into());
    }
    if tray_rect.is_none() {
        let tray=verified_uia_tray(client,&tray_buttons,tray_right_edge)
            .ok_or_else(||"无法确认 WinUI 通知区完整边界，已回退普通岛仔".to_string())?;
        blocked.push(expand_rect(tray,margin));
    }
    let monitor = display.bounds;
    let monitor = RECT {
        left: monitor.left,
        top: monitor.top,
        right: monitor.right,
        bottom: monitor.bottom,
    };
    if !rect_contains(monitor, client) {
        return Err("任务栏客户区未落在主显示器内".into());
    }
    Ok((client, blocked, dpi, has_start))
}

fn verified_uia_tray(client:RECT,buttons:&[RECT],right_edge:bool)->Option<RECT> {
    if !right_edge || buttons.len()<2 || buttons.iter().any(|rect|!rect_contains(client,*rect)
        || rect.right<=rect.left || rect.bottom<=rect.top) {return None;}
    let vertical=bar_vertical(client);
    let axis=axis_rect(client,vertical);
    let left=buttons.iter().map(|rect|axis_rect(*rect,vertical).left).min()?;
    Some(axis_rect(RECT{left,top:axis.top,right:axis.right,bottom:axis.bottom},vertical))
}

#[cfg(test)]
fn choose_placement(client: RECT, blocked: &[RECT], width: i32, height: i32) -> Option<Placement> {
    choose_placement_at(client, blocked, width, height, 0.0)
}

fn safe_gaps(client:RECT,blocked:&[RECT],margin:i32)->Vec<(i32,i32)> {
    let vertical=bar_vertical(client);
    let client=axis_rect(client,vertical);
    let blocked:Vec<_>=blocked.iter().map(|r|axis_rect(*r,vertical)).collect();
    let mut spans=blocked.iter().filter_map(|rect| {
        if rect.bottom<=client.top || rect.top>=client.bottom{return None;}
        let (left,right)=(rect.left.max(client.left),rect.right.min(client.right));
        (left<right).then_some((left,right))
    }).collect::<Vec<_>>();
    spans.sort_unstable();
    let mut gaps=Vec::new();let mut cursor=client.left+margin;
    for (left,right) in spans {
        if left-margin>cursor {gaps.push((cursor,left-margin));}
        cursor=cursor.max(right+margin);
    }
    if client.right-margin>cursor {gaps.push((cursor,client.right-margin));}
    gaps
}

#[cfg(test)]
fn choose_placement_at(client:RECT,blocked:&[RECT],width:i32,height:i32,offset:f32)->Option<Placement> {
    choose_placement_with_gap(client,blocked,width,height,offset,EDGE_GAP)
}

fn choose_placement_with_gap(client:RECT,blocked:&[RECT],width:i32,height:i32,offset:f32,margin:i32)->Option<Placement> {
    let vertical=bar_vertical(client);
    let original=client;
    let gaps=safe_gaps(client,blocked,margin);
    let client=axis_rect(client,vertical);
    let (width,height)=if vertical{(height,width)}else{(width,height)};
    let client_height=client.bottom-client.top;
    if width<=0 || height<=0 || height>client_height {return None;}
    let gaps=gaps.into_iter().filter(|(left,right)|right-left>=width);
    let offset = if offset.is_finite() {
        offset.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    let desired = client.left
        + ((client.right - client.left - width) as f32 * (offset + 1.0) * 0.5).round() as i32;
    let x = gaps
        .map(|(left, right)| {
            let x = desired.clamp(left, right - width);
            (x, (x - desired).abs(), right - left - width)
        })
        .min_by_key(|(_, distance, spare)| (*distance, -*spare))?
        .0;
    let y = client.top + (client_height - height) / 2;
    let screen = RECT {
        left: x,
        top: y,
        right: x + width,
        bottom: y + height,
    };
    let screen=axis_rect(screen,vertical);
    Some(Placement {screen,client_x:screen.left-original.left,client_y:screen.top-original.top})
}

fn rect_intersects(a: RECT, b: RECT) -> bool {
    a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top
}
fn rect_contains(outer: RECT, inner: RECT) -> bool {
    inner.left >= outer.left
        && inner.top >= outer.top
        && inner.right <= outer.right
        && inner.bottom <= outer.bottom
}
fn expand_rect(rect: RECT, by: i32) -> RECT {
    RECT {
        left: rect.left - by,
        top: rect.top - by,
        right: rect.right + by,
        bottom: rect.bottom + by,
    }
}
fn window_rect(hwnd: HWND) -> Option<RECT> {
    let mut rect = RECT::default();
    unsafe {
        GetWindowRect(hwnd, &mut rect).ok()?;
    }
    (rect.right > rect.left && rect.bottom > rect.top).then_some(rect)
}
fn child_position_matches(hwnd: HWND, parent: HWND, expected: RECT) -> bool {
    if unsafe { GetParent(hwnd).ok() } != Some(parent) {
        return false;
    }
    window_rect(hwnd).is_some_and(|actual| {
        (actual.left - expected.left).abs() <= 2
            && (actual.top - expected.top).abs() <= 2
            && actual.right - actual.left == expected.right - expected.left
            && actual.bottom - actual.top == expected.bottom - expected.top
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_hits_use_displayed_pixels_and_drag_updates_coalesce() {
        use daozai::taskbar_layout::{Action,Hit,NoticeOp};
        let _=TaskbarPreview::take_actions();
        *NOTICE_HITS.get_or_init(Default::default).lock().unwrap()=vec![Hit{
            rect:egui::Rect::from_min_size(egui::pos2(48.0,8.0),egui::vec2(150.0,24.0)),
            action:Action{key:"volume-card".into(),op:NoticeOp::Volume(0)}}];
        assert_eq!(notice_action_at(egui::pos2(123.0,20.0)).unwrap().op,NoticeOp::Volume(50));
        assert!(notice_action_at(egui::pos2(10.0,20.0)).is_none());
        assert_eq!(notice_drag_action(egui::pos2(400.0,100.0),&Action{key:"volume-card".into(),op:NoticeOp::Volume(0)}).unwrap().op,NoticeOp::Volume(100));
        for v in [10,30,95]{queue_notice_action(Action{key:"volume-card".into(),op:NoticeOp::Volume(v)});}
        assert_eq!(TaskbarPreview::take_actions(),vec![Action{key:"volume-card".into(),op:NoticeOp::Volume(95)}]);
        NOTICE_HITS.get().unwrap().lock().unwrap().clear();
    }

    #[test]
    fn old_notification_readback_does_not_consume_current_pending_frame() {
        let mut preview=TaskbarPreview::new(egui::Context::default());
        preview.pending_capture=Some(PendingCapture{token:CaptureToken(2),surface:[1,1],bounds:egui::Rect::EVERYTHING,
            scale:1.0,polygons:Vec::new(),expected_size:[1,1],hits:Vec::new(),at:Instant::now()});
        assert!(!preview.present_screenshot(CaptureToken(1),[1,1],&[0;4]));
        assert_eq!(preview.pending_capture.as_ref().unwrap().token,CaptureToken(2));
    }

    #[test]
    fn pending_layout_retry_keeps_specific_failure_and_floating_fallback() {
        let mut preview=TaskbarPreview::new(egui::Context::default());
        preview.connection=Connection::Failed;
        preview.status=Some("无法确认 WinUI 通知区完整边界，已回退普通岛仔".into());
        preview.claimed=true;
        for _ in 0..10 {preview.wait_for_layout();}
        assert_eq!(preview.connection,Connection::Failed);
        assert_eq!(preview.status.as_deref(),Some("无法确认 WinUI 通知区完整边界，已回退普通岛仔"));
        assert!(matches!(preview.presentation(false,false),Presentation::Floating));
    }

    #[test]
    fn empty_legacy_tray_uses_verified_winui_span_and_preserves_safe_placement() {
        for scale in [1,2] {
            let r=|l,t,r,b|rect(l*scale,t*scale,r*scale,b*scale);
            let client=r(-100,1000,2460,1048);
            let buttons=[r(2194,1000,2226,1048),r(2226,1000,2258,1048),r(2448,1000,2460,1048)];
            let tray=verified_uia_tray(client,&buttons,true).expect("WinUI tray verified");
            assert_eq!(tray,r(2194,1000,2460,1048));
            let occupied=[r(-100,1000,87,1048),tray];
            let placed=choose_placement_at(client,&occupied,560*scale,40*scale,1.0).unwrap();
            assert!(!rect_intersects(placed.screen,tray));
            assert!(rect_contains(client,placed.screen));
            assert!(verified_uia_tray(client,&buttons,false).is_none(),"no verified right edge");
            assert!(verified_uia_tray(client,&buttons[..1],true).is_none(),"incomplete tray tree");
            let outside=[buttons[0],r(2450,1000,2500,1048)];
            assert!(verified_uia_tray(client,&outside,true).is_none());
            assert!(verified_uia_tray(client,&[buttons[0],r(2400,1000,2400,1048)],true).is_none());
        }
    }

    /// Creates a hidden child only, never changes Explorer's styles or existing child layout.
    #[test]
    #[ignore = "requires an unlocked Windows 11 desktop with its primary taskbar"]
    fn native_hidden_child_lifecycle() {
        let display = daozai::display_layout::connected()
            .into_iter()
            .find(|display| display.primary)
            .expect("primary display");
        let _dpi = DpiContext::enter().expect("physical coordinates");
        let shell = unsafe { taskbar_shell(&display) }.expect("primary taskbar");
        let (parent, pid, dpi) = (shell.hwnd, shell.pid, shell.dpi);
        let mut preview = TaskbarPreview::new(egui::Context::default());
        preview.parent = parent;
        preview.parent_pid = pid;
        preview.parent_dpi = dpi;
        preview
            .create_child()
            .expect("hidden taskbar child must be created");
        let child = preview.hwnd;
        assert!(!unsafe { IsWindowVisible(child).as_bool() });
        assert_eq!(unsafe { GetParent(child) }.unwrap(), parent);
        drop(preview);
        assert!(!unsafe { IsWindow(child).as_bool() }, "no orphan child");
    }

    #[test]
    #[ignore = "reads the live Windows 11 primary taskbar and positions one hidden child"]
    fn native_layout_and_layered_frame() {
        let _dpi = DpiContext::enter().expect("physical coordinates");
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
        }
        let display = daozai::display_layout::connected()
            .into_iter()
            .find(|display| display.primary)
            .unwrap();
        let (parent, pid, dpi) = unsafe { taskbar_window(&display) }.expect("bottom taskbar");
        let ui = unsafe {
            CoCreateInstance::<_, IUIAutomation>(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
        }
        .unwrap();
        let (client, blocked, _, _) =
            unsafe { inspect_taskbar(parent, &display, Some(&ui)) }.expect("verified layout");
        println!("taskbar={client:?}, blocked={blocked:?}");
        let mut preview = TaskbarPreview::new(egui::Context::default());
        preview.parent = parent;
        preview.parent_pid = pid;
        preview.parent_dpi = dpi;
        preview.create_child().unwrap();
        preview.placement = Some(
            unsafe { preview.find_and_place(client, &blocked, (180, 34)) }.expect("safe placement"),
        );
        preview.bitmap = Some(Bitmap {
            size: (180, 34),
            bgra: [0, 0, 0, 0].repeat(180 * 34),
            alpha: vec![0; 180 * 34],
            hash: 1,
        });
        assert!(
            preview.apply_bitmap(),
            "layered child frame must keep verified screen position: {:?}",
            window_rect(preview.hwnd)
        );
        assert!(
            !unsafe { IsWindowVisible(preview.hwnd).as_bool() },
            "check must remain invisible"
        );
        drop(preview);
        drop(ui);
        unsafe {
            CoUninitialize();
        }
    }

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn all_taskbar_edges_detect_follow_hide_and_keep_axis_safe_gaps() {
        for scale in [1,2] {
            let r=|l,t,r,b|rect(l*scale,t*scale,r*scale,b*scale);
            let monitor=r(-1920,-200,640,1240);
            for (edge,client,hidden,start,tray) in [
                (TaskbarEdge::Top,r(-1920,-200,640,-152),r(-1920,-246,640,-198),r(-1920,-200,-1700,-152),r(340,-200,640,-152)),
                (TaskbarEdge::Bottom,r(-1920,1192,640,1240),r(-1920,1238,640,1286),r(-1920,1192,-1700,1240),r(340,1192,640,1240)),
                (TaskbarEdge::Left,r(-1920,-200,-1872,1240),r(-1966,-200,-1918,1240),r(-1920,-200,-1872,20),r(-1920,940,-1872,1240)),
                (TaskbarEdge::Right,r(592,-200,640,1240),r(638,-200,686,1240),r(592,-200,640,20),r(592,940,640,1240)),
            ] {
                assert_eq!(taskbar_visibility(monitor,client,false,true),Some((edge,false)));
                assert_eq!(taskbar_visibility(monitor,hidden,true,true),Some((edge,true)));
                assert_eq!(taskbar_visibility(monitor,hidden,false,true),None);
                let size=if edge.vertical(){(40*scale,400*scale)}else{(400*scale,40*scale)};
                for offset in [-1.0,0.0,1.0] {
                    let placed=choose_placement_with_gap(client,&[start,tray],size.0,size.1,offset,5*scale).unwrap();
                    assert!(rect_contains(client,placed.screen));
                    assert!(!rect_intersects(placed.screen,start)&&!rect_intersects(placed.screen,tray));
                    assert_eq!(placed.client_x,placed.screen.left-client.left);
                    assert_eq!(placed.client_y,placed.screen.top-client.top);
                }
                let peers=if edge.vertical(){vec![r(client.left/scale,940,client.right/scale,980),r(client.left/scale,1228,client.right/scale,1240)]}
                    else{vec![r(340,client.top/scale,380,client.bottom/scale),r(628,client.top/scale,640,client.bottom/scale)]};
                assert_eq!(verified_uia_tray(client,&peers,true),Some(tray));
            }
        }
    }

    #[test]
    fn moving_edge_invalidates_old_capture_anchor_and_clicks() {
        let mut preview=TaskbarPreview::new(egui::Context::default());
        preview.pending_capture=Some(PendingCapture{token:CaptureToken(9),surface:[1,1],bounds:egui::Rect::EVERYTHING,scale:1.0,polygons:vec![],expected_size:[1,1],hits:vec![],at:Instant::now()});
        preview.last_anchor=Some(rect(0,900,500,940));
        let epoch=preview.layout_epoch;
        preview.invalidate_layout();
        assert_eq!(preview.layout_epoch,epoch+1);
        assert!(preview.pending_capture.is_none()&&preview.last_anchor.is_none());
        assert!(!preview.present_screenshot(CaptureToken(9),[1,1],&[0;4]));
    }

    #[test]
    fn placement_uses_only_a_verified_gap_and_centers_vertically() {
        let client = rect(100, 1000, 1100, 1048);
        let blocked = [rect(100, 1000, 340, 1048), rect(850, 1000, 1100, 1048)];
        let placement = choose_placement(client, &blocked, 180, 34).unwrap();
        assert!(rect_contains(client, placement.screen));
        assert!(!rect_intersects(
            expand_rect(blocked[0], EDGE_GAP),
            placement.screen
        ));
        assert!(!rect_intersects(
            expand_rect(blocked[1], EDGE_GAP),
            placement.screen
        ));
        assert_eq!(placement.screen.top, 1007);
        assert_eq!(placement.client_x, placement.screen.left - client.left);
    }

    #[test]
    fn occupied_or_short_taskbars_safely_have_no_candidate() {
        let client = rect(0, 1000, 800, 1048);
        let blocked = [rect(0, 1000, 420, 1048), rect(380, 1000, 800, 1048)];
        assert!(choose_placement(client, &blocked, 180, 34).is_none());
        assert!(choose_placement(client, &[], 180, 49).is_none());
        assert!(choose_placement(client, &[], 180, 40).is_some());
    }

    #[test]
    fn position_slider_moves_inside_safe_gaps_and_clamps_before_buttons() {
        let client = rect(0, 1392, 2560, 1440);
        let blocked = [rect(0, 1392, 360, 1440), rect(2200, 1392, 2560, 1440)];
        let mut previous = i32::MIN;
        for offset in [-1.0, -0.5, 0.0, 0.5, 1.0] {
            let placement = choose_placement_at(client, &blocked, 220, 38, offset).unwrap();
            assert!(placement.screen.left >= previous);
            for blocked in blocked {
                assert!(!rect_intersects(
                    expand_rect(blocked, EDGE_GAP),
                    placement.screen
                ));
            }
            previous = placement.screen.left;
        }
        let center = choose_placement_at(client, &blocked, 220, 38, 0.0).unwrap();
        assert_eq!(center.screen.left, (2560 - 220) / 2);
        assert!(
            choose_placement_at(client, &blocked, 220, 38, 1.0)
                .unwrap()
                .screen
                .left
                > center.screen.left
        );
    }

    #[test]
    fn disconnected_safe_gaps_use_the_one_nearest_the_requested_position() {
        let client = rect(-1280, 1000, 1280, 1048);
        let blocked = [
            rect(-1280, 1000, -1100, 1048),
            rect(-200, 1000, 300, 1048),
            rect(1100, 1000, 1280, 1048),
        ];
        let left = choose_placement_at(client, &blocked, 180, 34, -0.7).unwrap();
        let right = choose_placement_at(client, &blocked, 180, 34, 0.7).unwrap();
        assert!(left.screen.right < -200 && right.screen.left > 300);
    }

    #[test]
    fn auto_hide_slide_is_not_a_failed_taskbar_or_a_new_default_position() {
        let monitor = rect(0, 0, 2560, 1440);
        assert_eq!(
            bottom_taskbar_visibility(monitor, rect(0, 1392, 2560, 1440), true, true),
            Some(false)
        );
        for top in [1396, 1410, 1438, 1440] {
            assert_eq!(
                bottom_taskbar_visibility(monitor, rect(0, top, 2560, top + 48), true, true),
                Some(true)
            );
        }
        assert_eq!(
            bottom_taskbar_visibility(monitor, rect(0, 1438, 2560, 1486), false, true),
            None
        );
        assert_eq!(
            bottom_taskbar_visibility(monitor, rect(0, 0, 48, 1440), true, true),
            None
        );
        assert_eq!(
            bottom_taskbar_visibility(monitor, rect(0, 1392, 2560, 1440), false, false),
            None
        );
    }

    #[test]
    fn collapse_handoff_and_layout_rechecks_never_flash_the_floating_island() {
        assert_eq!(
            presentation(Connection::Ready, true, true, true, false),
            Presentation::Floating
        );
        // Close intent immediately chooses the cached taskbar frame, even while springs still run.
        assert_eq!(
            presentation(Connection::Ready, true, true, false, false),
            Presentation::Taskbar
        );
        assert_eq!(
            presentation(Connection::Ready, true, false, false, false),
            Presentation::Suppressed
        );
        assert_eq!(
            presentation(Connection::Checking, true, false, false, false),
            Presentation::Suppressed
        );
        assert_eq!(
            presentation(Connection::AutoHidden, true, true, false, false),
            Presentation::Suppressed
        );
        assert_eq!(
            presentation(Connection::Ready, true, true, false, false),
            Presentation::Taskbar
        );
        assert_eq!(
            presentation(Connection::Failed, true, false, false, false),
            Presentation::Floating
        );
        assert_eq!(
            presentation(Connection::Off, false, false, false, false),
            Presentation::Floating
        );
        assert_eq!(
            presentation(Connection::Ready, true, true, true, true),
            Presentation::Suppressed
        );
    }

    #[test]
    #[ignore = "requires the real primary Windows taskbar to be auto-hidden; changes no Windows settings"]
    fn native_auto_hidden_bar_keeps_collapsed_ownership_and_offset() {
        let display = daozai::display_layout::connected()
            .into_iter()
            .find(|display| display.primary)
            .unwrap();
        let mut preview = TaskbarPreview::new(egui::Context::default());
        preview.reconcile(true, Some(&display), 1.4, 0.4);
        assert_eq!(
            preview.connection,
            Connection::AutoHidden,
            "taskbar must currently be auto-hidden for this live check"
        );
        assert!(preview.owns_collapsed());
        assert_eq!(preview.presentation(false, false), Presentation::Suppressed);
        assert_eq!(preview.position_offset, 0.4);
        assert!(!preview.is_attached());
    }

    #[test]
    fn transparent_taskbar_gaps_keep_input_only_inside_the_safe_outline() {
        let outline=vec![vec![(1.0,1.0),(4.0,1.0),(4.0,4.0),(1.0,4.0)]];
        let mut rgba=vec![0;5*5*4];
        rgba[(2*5+2)*4..(2*5+2)*4+4].copy_from_slice(&[70,80,90,255]);
        let mut bitmap=crop_bitmap([5,5],&rgba,egui::Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(5.0,5.0)),1.0,&outline).unwrap();
        let before=bitmap.hash;
        retain_taskbar_input(&mut bitmap,&outline);
        assert_ne!(before,bitmap.hash);
        assert_eq!(&bitmap.bgra[..4],&[0,0,0,0],"outside the card stays click-through");
        assert_eq!(&bitmap.bgra[(1*5+1)*4..(1*5+1)*4+4],&[0,0,0,1],"blank gap receives native mouse messages");
        assert!(bitmap.alpha[1*5+1]>=8,"blank gap passes the body hit test");
        assert_eq!(bitmap.alpha[0],0);
        assert_eq!(&bitmap.bgra[(2*5+2)*4..(2*5+2)*4+4],&[90,80,70,255],"foreground is unchanged");
        let stable=bitmap.hash;
        retain_taskbar_input(&mut bitmap,&outline);
        assert_eq!(stable,bitmap.hash,"no artificial frame changes");
    }

    #[test]
    fn transition_alpha_keeps_shadow_outside_body_without_expanding_body_mask() {
        let size=[8,8];
        let bounds=egui::Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(8.0,8.0));
        let outline=vec![vec![(2.0,2.0),(6.0,2.0),(6.0,6.0),(2.0,6.0)]];
        let mut pixels=vec![0;8*8*4];
        pixels[(3*8+1)*4..(3*8+1)*4+4].copy_from_slice(&[0,0,0,35]);
        pixels[(3*8+3)*4..(3*8+3)*4+4].copy_from_slice(&[40,50,60,180]);
        let animated=crop_transition_bitmap(size,&pixels,bounds,1.0,&outline).unwrap();
        let resident=crop_bitmap(size,&pixels,bounds,1.0,&outline).unwrap();
        assert_eq!(animated.bgra[(3*8+1)*4+3],35,"animation keeps the real soft shadow");
        assert_eq!(resident.bgra[(3*8+1)*4+3],0,"taskbar body stays clipped to its safe outline");
        assert_eq!(&animated.bgra[(3*8+3)*4..(3*8+3)*4+4],&[60,50,40,180]);
        assert_eq!(animated.bgra[3],0,"no extra rectangular shadow background");
        let opaque=[40,50,60,255].repeat(64);
        let fallback=crop_transition_bitmap(size,&opaque,bounds,1.0,&outline).unwrap();
        assert_eq!(fallback.bgra[(3*8+1)*4+3],0,"opaque readbacks still require body clipping");
    }

    #[test]
    fn screenshot_crop_is_transparent_and_keeps_rendered_color_channels() {
        let frame = [10, 20, 30, 255, 80, 70, 60, 0, 1, 2, 3, 255, 4, 5, 6, 255];
        let bitmap = crop_bitmap(
            [2, 2],
            &frame,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(2.0, 2.0)),
            1.0,
            &[],
        )
        .unwrap();
        assert_eq!(&bitmap.bgra[..4], &[30, 20, 10, 255]);
        assert_eq!(bitmap.alpha, [255, 0, 255, 255]);
    }

    #[test]
    fn opaque_readback_requires_and_applies_the_existing_island_outline() {
        let frame = [90, 70, 50, 255].repeat(16);
        let bounds = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(4.0, 4.0));
        assert!(crop_bitmap([4, 4], &frame, bounds, 1.0, &[]).is_none());
        let outline = vec![vec![(0.0, 0.0), (2.0, 0.0), (2.0, 4.0), (0.0, 4.0)]];
        let bitmap = crop_bitmap([4, 4], &frame, bounds, 1.0, &outline).unwrap();
        assert_eq!(bitmap.alpha[0], 255);
        assert_eq!(bitmap.alpha[3], 0);
        assert_eq!(&bitmap.bgra[12..16], &[0, 0, 0, 0]);
    }
}
