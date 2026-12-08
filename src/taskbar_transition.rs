//! A short-lived visual bridge; all pages, devices and animation frames still come from App.
use super::{crop_transition_bitmap, draw_layered, Bitmap, DpiContext, Placement};
use eframe::egui;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::*;

use daozai::taskbar_layout::TaskbarEdge;

const CLASS: windows::core::PCWSTR = w!("DaozaiTaskbarTransition");
static TOGGLE: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameToken(u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FrameSource {
    Floating,
    Taskbar,
}

struct Request {
    token: FrameToken,
    surface: [usize; 2],
    bounds: egui::Rect,
    scale: f32,
    polygons: Vec<Vec<(f32, f32)>>,
    screen: RECT,
    expanded: bool,
    stable: bool,
    source: FrameSource,
    geometry: FrameGeometry,
}

struct Scene {
    bitmap: Bitmap,
    screen: RECT,
    expanded: bool,
    stable: bool,
    source: FrameSource,
    geometry: FrameGeometry,
}

impl Scene {
    fn ready_to_handoff(&self, expanded: bool) -> bool {
        self.stable
            && self.expanded == expanded
            && (expanded || self.source == FrameSource::Taskbar)
    }
}

/// Geometry belongs to the exact captured App frame, in physical bitmap pixels.
#[derive(Clone, Debug)]
pub struct FrameGeometry {
    pub body: egui::Rect,
    pub progress: f32,
    pub pieces: Vec<daozai::app::BlurPiece>,
}
impl FrameGeometry {
    pub fn whole(width: i32, height: i32, progress: f32) -> Self {
        Self {
            body: egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(width as f32, height as f32),
            ),
            progress,
            pieces: Vec::new(),
        }
    }
}

/// Translate the captured pixels without resizing them. App alone controls body dimensions.
/// Transparent margins move with the body but never enter the alignment calculation.
fn translated_frame_at(edge:TaskbarEdge,anchor: RECT, screen: RECT, geometry: &FrameGeometry) -> (RECT, RECT) {
    let body = geometry
        .body
        .translate(egui::vec2(screen.left as f32, screen.top as f32));
    let p = geometry.progress.clamp(0.0, 1.0);
    let dx = (((anchor.left as f32 + anchor.right as f32) * 0.5 - body.center().x) * (1.0 - p))
        .round() as i32;
    let (dx,dy)=match edge {
        TaskbarEdge::Bottom=>(dx,((anchor.bottom as f32-body.bottom())*(1.0-p)).round() as i32),
        TaskbarEdge::Top=>(dx,((anchor.top as f32-body.top())*(1.0-p)).round() as i32),
        TaskbarEdge::Left=>(((anchor.left as f32-body.left())*(1.0-p)).round() as i32,(((anchor.top+anchor.bottom) as f32/2.0-body.center().y)*(1.0-p)).round() as i32),
        TaskbarEdge::Right=>(((anchor.right as f32-body.right())*(1.0-p)).round() as i32,(((anchor.top+anchor.bottom) as f32/2.0-body.center().y)*(1.0-p)).round() as i32),
    };
    let moved = RECT {
        left: screen.left + dx,
        top: screen.top + dy,
        right: screen.right + dx,
        bottom: screen.bottom + dy,
    };
    let visible = RECT {
        left: body.left().round() as i32 + dx,
        top: body.top().round() as i32 + dy,
        right: body.right().round() as i32 + dx,
        bottom: body.bottom().round() as i32 + dy,
    };
    (moved, visible)
}

thread_local! {
    static VISIBLE_BODY:std::cell::Cell<Option<RECT>>=const{std::cell::Cell::new(None)};
}

#[cfg(test)]
fn translated_frame(anchor:RECT,screen:RECT,geometry:&FrameGeometry)->(RECT,RECT) {translated_frame_at(TaskbarEdge::Bottom,anchor,screen,geometry)}

pub struct Transition {
    edge:TaskbarEdge,
    hwnd: HWND,
    active: bool,
    target_open: bool,
    observed_open: bool,
    anchor: Option<RECT>,
    scene: Option<Scene>,
    backdrop: Option<daozai::composition::Backdrop>,
    blur_requested: bool,
    blur_failed: bool,
    blur_shown: bool,
    blur_seen: bool,
    blur_affinity: Option<bool>,
    body_path: Vec<[i32; 4]>,
    last_presented: u64,
    started: Option<Instant>,
    waiting: bool,
    main_frame_ready: bool,
    handoff: u8,
    requests: VecDeque<Request>,
    sequence: u64,
    last_rect: Option<RECT>,
    first_rect: Option<RECT>,
    frames: u32,
}

impl Default for Transition {
    fn default() -> Self {
        Self {
            edge:TaskbarEdge::Bottom,
            hwnd: HWND::default(),
            active: false,
            target_open: false,
            observed_open: false,
            anchor: None,
            scene: None,
            backdrop: None,
            blur_requested: false,
            blur_failed: false,
            blur_shown: false,
            blur_seen: false,
            body_path: Vec::new(),
            last_presented: 0,
            blur_affinity: None,
            started: None,
            waiting: false,
            main_frame_ready: false,
            handoff: 0,
            requests: VecDeque::new(),
            sequence: 0,
            last_rect: None,
            first_rect: None,
            frames: 0,
        }
    }
}

impl Transition {
    pub fn set_edge(&mut self,edge:TaskbarEdge) {if edge!=self.edge {self.cancel();self.edge=edge;}}

    pub fn set_blur(&mut self, enabled: bool) {
        self.blur_requested = enabled;
        // Prepare while collapsed, so the first moving frame need not create a compositor.
        if enabled && !self.observed_open && self.backdrop.is_none() && !self.blur_failed {
            match daozai::composition::Backdrop::new() {
                Ok(backdrop) => self.backdrop = Some(backdrop),
                Err(_) => self.blur_failed = true,
            }
        }
    }
    pub fn blur_active(&self) -> bool {
        self.blur_shown
    }
    pub fn needs_main_backdrop(&self) -> bool {
        self.active && !self.target_open && self.scene.is_some()
    }
    pub fn adopt_backdrop(&mut self, backdrop: daozai::composition::Backdrop) {
        if let Some(mut previous) = self.backdrop.replace(backdrop) {
            previous.hide();
        }
        self.blur_failed = false;
        self.blur_affinity = None;
        self.blur_shown = true;
    }
    pub fn take_open_backdrop(&mut self) -> Option<daozai::composition::Backdrop> {
        if !self.active || !self.target_open || self.handoff == 0 || !self.blur_shown {
            return None;
        }
        let backdrop = self.backdrop.take();
        self.blur_shown = false;
        self.blur_affinity = None;
        backdrop
    }

    pub fn take_toggle() -> bool {
        TOGGLE.swap(false, Ordering::AcqRel)
    }
    pub fn active(&self) -> bool {
        self.active
    }

    /// Some(true): overlay owns display; Some(false): keep the live window until its first
    /// closing frame arrives. None: the ordinary main/taskbar presentation can take over.
    pub fn update(
        &mut self,
        owner: HWND,
        enabled: bool,
        expanded: bool,
        anchor: Option<RECT>,
        seed: Option<&Bitmap>,
        hidden: bool,
        excluded: bool,
    ) -> Option<bool> {
        let now = Instant::now();
        if !enabled || hidden {
            self.cancel();
            self.observed_open = expanded;
            return None;
        }
        if expanded != self.observed_open {
            self.main_frame_ready=false;
            self.observed_open = expanded;
            if self.active {
                self.handoff = 0;
                self.target_open = expanded;
                self.requests.clear();
            } else if let Some(anchor) = anchor {
                if !self.create(owner, excluded) {
                    return None;
                }
                self.anchor = Some(anchor);
                self.target_open = expanded;
                self.active = true;
                self.waiting = true;
                self.started = Some(now);
                self.requests.clear();
                self.first_rect = None;
                self.frames = 0;
                self.body_path.clear();
                self.blur_seen = false;
                self.scene = if expanded {
                    seed.map(|bitmap| Scene {
                        bitmap: bitmap.clone(),
                        screen: anchor,
                        expanded: false,
                        stable: false,
                        source: FrameSource::Taskbar,
                        geometry: FrameGeometry::whole(bitmap.size.0, bitmap.size.1, 0.0),
                    })
                } else {
                    None
                };
            }
        }
        if !self.active {
            return None;
        }
        if self
            .started
            .is_some_and(|start| start.elapsed() > Duration::from_secs(3))
        {
            // A lost GPU readback must never leave an input-blocking window on screen.
            self.cancel();
            return None;
        }
        if self.handoff > 0 {
            return None;
        }
        let Some(scene) = self.scene.as_ref() else {
            return Some(false);
        };
        if let Some(anchor) = anchor {
            self.anchor = Some(anchor);
        }
        let Some(anchor) = self.anchor else {
            self.cancel();
            return None;
        };
        let (rect, body) = translated_frame_at(self.edge,anchor, scene.screen, &scene.geometry);
        if (rect.right - rect.left, rect.bottom - rect.top) != scene.bitmap.size {
            self.cancel();
            return None;
        }
        let ready = !self.waiting && scene.ready_to_handoff(expanded) && (!expanded || self.main_frame_ready);
        let pieces = scene.geometry.pieces.clone();
        let _dpi = DpiContext::enter();
        let placement = Placement {
            screen: rect,
            client_x: rect.left,
            client_y: rect.top,
        };
        if !unsafe { draw_layered(self.hwnd, placement, &scene.bitmap) } {
            self.cancel();
            return None;
        }
        // Explorer can raise its topmost taskbar while receiving the click. Creation-time
        // WS_EX_TOPMOST is insufficient: maintain overlay ordering for every moving frame.
        if unsafe{SetWindowPos(self.hwnd,HWND_TOPMOST,0,0,0,0,
            SWP_NOMOVE|SWP_NOSIZE|SWP_NOACTIVATE|SWP_NOOWNERZORDER)}.is_err(){
            self.cancel();return None;
        }
        let blur_opacity = daozai::anim::smoothstep(0.0, 0.2, scene.geometry.progress);
        self.sync_blur(excluded, &pieces, blur_opacity);
        VISIBLE_BODY.with(|slot| slot.set(Some(body)));
        if self.body_path.len() < 240 {
            self.body_path
                .push([body.left, body.top, body.right, body.bottom]);
        }
        self.last_rect = Some(rect);
        self.first_rect.get_or_insert(rect);
        self.frames += 1;
        if ready {
            // Keep the exact final frame for two submissions while the real HWND becomes visible.
            self.handoff = 2;
            return None;
        }
        Some(true)
    }

    pub fn finish_frame(&mut self, owns: Option<bool>) {
        if !self.active {
            return;
        }
        if owns == Some(true) {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                // Native.update may hide/reorder the owning main HWND after update().
                // Enforce the final submission order here, above Explorer's acrylic too.
                if SetWindowPos(self.hwnd,HWND_TOPMOST,0,0,0,0,
                    SWP_NOMOVE|SWP_NOSIZE|SWP_NOACTIVATE|SWP_NOOWNERZORDER).is_err(){
                    self.cancel();return;
                }
            }
            if self.blur_shown {
                if let Some((backdrop,scene))=self.backdrop.as_mut().zip(self.scene.as_ref()) {
                    if backdrop.show(self.hwnd,&scene.geometry.pieces,None).is_err(){
                        backdrop.hide();self.blur_shown=false;
                    }
                }
            }
        }
        if self.handoff > 0 {
            // The exact final pixels are already uploaded before Native.update
            // shows the main HWND; remove this layer in the same submission.
            // Native.update has already made the main backdrop visible. Do not keep two
            // live backdrop brushes stacked underneath the final overlay submission.
            if let Some(backdrop) = &mut self.backdrop {
                backdrop.hide();
            }
            self.blur_shown = false;
            // Once the live HWND is shown, keeping the translucent screenshot above it
            // composites the tint/text twice and causes a visible dark flash.
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
            self.handoff -= 1;
            if self.handoff == 0 {
                self.cancel();
            }
        }
    }

    pub fn request_frame(
        &mut self,
        surface: [usize; 2],
        bounds: egui::Rect,
        scale: f32,
        polygons: Vec<Vec<(f32, f32)>>,
        screen: RECT,
        expanded: bool,
        stable: bool,
        source: FrameSource,
        geometry: FrameGeometry,
    ) -> Option<egui::UserData> {
        if !self.active || self.handoff > 0 || self.requests.len() >= 2 {
            return None;
        }
        self.sequence = self.sequence.wrapping_add(1).max(1);
        let token = FrameToken(self.sequence);
        self.requests.push_back(Request {
            token,
            surface,
            bounds,
            scale,
            polygons,
            screen,
            expanded,
            stable,
            source,
            geometry,
        });
        Some(egui::UserData::new(eframe::TaggedFrameCapture {
            deadline: Instant::now() + Duration::from_secs_f64(1.0 / 60.0),
            user_data: egui::UserData::new(token),
        }))
    }

    pub fn present(&mut self, token: FrameToken, size: [usize; 2], rgba: &[u8]) -> bool {
        let Some(index) = self
            .requests
            .iter()
            .position(|request| request.token == token)
        else {
            return false;
        };
        let request = self.requests.remove(index).unwrap();
        if !self.active
            || request.surface != size
            || token.0 <= self.last_presented
            || request.expanded != self.target_open
            || (!request.expanded && request.stable && request.source != FrameSource::Taskbar)
        {
            return false;
        }
        let Some(bitmap) =
            crop_transition_bitmap(size, rgba, request.bounds, request.scale, &request.polygons)
        else {
            return false;
        };
        self.waiting = false;
        self.last_presented = token.0;
        self.main_frame_ready=false;
        self.scene = Some(Scene {
            bitmap,
            screen: request.screen,
            expanded: request.expanded,
            stable: request.stable,
            source: request.source,
            geometry: request.geometry,
        });
        self.scene.as_ref().is_some_and(|scene|scene.ready_to_handoff(true))
    }

    pub fn confirm_main_frame(&mut self,token:FrameToken) {
        if self.last_presented==token.0 && self.target_open && self.scene.as_ref().is_some_and(|scene|scene.ready_to_handoff(true)) {
            self.main_frame_ready=true;
        }
    }

    fn sync_blur(&mut self, excluded: bool, pieces: &[daozai::app::BlurPiece], opacity: f32) {
        self.blur_shown = false;
        if !self.blur_requested || pieces.is_empty() || opacity <= 0.001 || self.blur_failed {
            if let Some(backdrop) = &mut self.backdrop {
                backdrop.hide();
            }
            return;
        }
        if self.backdrop.is_none() {
            match daozai::composition::Backdrop::new() {
                Ok(backdrop) => self.backdrop = Some(backdrop),
                Err(_) => {
                    self.blur_failed = true;
                    return;
                }
            }
        }
        if let Some(backdrop) = &mut self.backdrop {
            if self.blur_affinity != Some(excluded) {
                if unsafe {
                    SetWindowDisplayAffinity(
                        backdrop.hwnd(),
                        if excluded {
                            WDA_EXCLUDEFROMCAPTURE
                        } else {
                            WDA_NONE
                        },
                    )
                }
                .is_err()
                {
                    backdrop.hide();
                    self.blur_failed = true;
                    return;
                }
                self.blur_affinity = Some(excluded);
            }
            if backdrop.set_opacity(opacity).is_ok()
                && backdrop.show(self.hwnd, pieces, None).is_ok()
            {
                self.blur_shown = true;
                self.blur_seen = true;
            } else {
                backdrop.hide();
                self.blur_failed = true;
            }
        }
    }

    #[cfg(test)]
    fn request(
        &mut self,
        surface: [usize; 2],
        bounds: egui::Rect,
        scale: f32,
        polygons: Vec<Vec<(f32, f32)>>,
        screen: RECT,
        expanded: bool,
        stable: bool,
        source: FrameSource,
    ) -> Option<egui::UserData> {
        let geometry = FrameGeometry::whole(
            (bounds.width() * scale).round() as i32,
            (bounds.height() * scale).round() as i32,
            if expanded { 1.0 } else { 0.0 },
        );
        self.request_frame(
            surface, bounds, scale, polygons, screen, expanded, stable, source, geometry,
        )
    }

    pub fn cancel(&mut self) {
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
        if let Some(backdrop) = &mut self.backdrop {
            backdrop.hide();
        }
        self.blur_shown = false;
        VISIBLE_BODY.with(|slot| slot.set(None));
        if self.active {
            let data = serde_json::json!({"direction":if self.target_open{"open"}else{"close"},"frames":self.frames,
                "firstRect":self.first_rect.map(|r|[r.left,r.top,r.right,r.bottom]),
                "lastRect":self.last_rect.map(|r|[r.left,r.top,r.right,r.bottom]),
                "durationMs":self.started.map(|start|start.elapsed().as_millis()),
                "bodyPath":self.body_path,"blurDuringAnimation":self.blur_seen,
                "finalFrame":self.scene.as_ref().map(|scene|match scene.source{FrameSource::Taskbar=>"taskbar",FrameSource::Floating=>"floating"})});
            let _ = std::fs::write(
                daozai::model::config_dir().join("taskbar-transition-last.json"),
                data.to_string(),
            );
        }
        self.active = false;
        self.scene = None;
        self.requests.clear();
        self.handoff = 0;
        self.main_frame_ready=false;
    }

    fn create(&mut self, owner: HWND, excluded: bool) -> bool {
        if !self.hwnd.0.is_null() {
            return unsafe {
                IsWindow(self.hwnd).as_bool()
                    && SetWindowDisplayAffinity(
                        self.hwnd,
                        if excluded {
                            WDA_EXCLUDEFROMCAPTURE
                        } else {
                            WDA_NONE
                        },
                    )
                    .is_ok()
            };
        }
        let _dpi = DpiContext::enter();
        unsafe {
            let Ok(instance) = GetModuleHandleW(None) else {
                return false;
            };
            let class = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(proc),
                hInstance: windows::Win32::Foundation::HINSTANCE(instance.0),
                lpszClassName: CLASS,
                ..Default::default()
            };
            let _ = RegisterClassExW(&class);
            let Ok(hwnd) = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
                CLASS,
                w!(""),
                WS_POPUP,
                0,
                0,
                1,
                1,
                owner,
                None,
                class.hInstance,
                None,
            ) else {
                return false;
            };
            if excluded && SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE).is_err() {
                let _ = DestroyWindow(hwnd);
                return false;
            }
            self.hwnd = hwnd;
            true
        }
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_NCHITTEST => {
            let x = lp.0 as u32 as u16 as i16 as i32;
            let y = (lp.0 as u32 >> 16) as u16 as i16 as i32;
            let inside = VISIBLE_BODY.with(|slot| {
                slot.get()
                    .is_some_and(|r| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
            });
            LRESULT(if inside {
                HTCLIENT as isize
            } else {
                HTTRANSPARENT as isize
            })
        }
        WM_LBUTTONDOWN => {
            let _ = SetCapture(hwnd);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let _ = ReleaseCapture();
            TOGGLE.store(true, Ordering::Release);
            super::ROOT_CONTEXT.with(|slot| {
                if let Some(ctx) = slot.borrow().as_ref() {
                    ctx.request_repaint_of(egui::ViewportId::ROOT);
                }
            });
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

impl Drop for Transition {
    fn drop(&mut self) {
        self.cancel();
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn four_edges_land_on_exact_collapsed_rect_without_resizing_pixels() {
        let screen=RECT{left:100,top:100,right:140,bottom:500};
        let geometry=FrameGeometry::whole(40,400,0.0);
        for edge in [TaskbarEdge::Top,TaskbarEdge::Bottom,TaskbarEdge::Left,TaskbarEdge::Right] {
            let anchor=RECT{left:-400,top:300,right:-360,bottom:700};
            let (moved,body)=translated_frame_at(edge,anchor,screen,&geometry);
            assert_eq!(body,anchor);assert_eq!(moved,anchor);
            let expanded=FrameGeometry::whole(40,400,1.0);
            assert_eq!(translated_frame_at(edge,anchor,screen,&expanded).0,screen);
            let mut transition=Transition::default();transition.set_edge(edge);
            transition.waiting=true;transition.main_frame_ready=true;
            transition.set_edge(if edge==TaskbarEdge::Top{TaskbarEdge::Bottom}else{TaskbarEdge::Top});
            assert!(!transition.active()&&!transition.main_frame_ready);
        }
    }

    use super::*;
    fn token(data: egui::UserData) -> FrameToken {
        *data
            .data
            .as_ref()
            .unwrap()
            .downcast_ref::<eframe::TaggedFrameCapture>()
            .unwrap()
            .user_data
            .data
            .as_ref()
            .unwrap()
            .downcast_ref::<FrameToken>()
            .unwrap()
    }

    #[test]
    fn close_requires_the_taskbar_frame_and_discards_previous_direction_readbacks() {
        let mut transition = Transition::default();
        transition.active = true;
        transition.waiting = true;
        transition.target_open = false;
        let surface = [80, 40];
        let bounds = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(80.0, 40.0));
        let polygons = vec![vec![(0.0, 0.0), (80.0, 0.0), (80.0, 40.0), (0.0, 40.0)]];
        let screen = RECT {
            left: 100,
            top: 1000,
            right: 180,
            bottom: 1040,
        };
        let legacy = token(
            transition
                .request(
                    surface,
                    bounds,
                    1.0,
                    polygons.clone(),
                    screen,
                    false,
                    true,
                    FrameSource::Floating,
                )
                .unwrap(),
        );
        transition.present(legacy, surface, &[10, 10, 10, 255].repeat(80 * 40));
        assert!(
            transition.scene.is_none(),
            "the old stable pill cannot end the close handoff"
        );
        assert!(transition.waiting);
        let moving = token(
            transition
                .request(
                    surface,
                    bounds,
                    1.0,
                    polygons.clone(),
                    screen,
                    false,
                    false,
                    FrameSource::Floating,
                )
                .unwrap(),
        );
        transition.present(moving, surface, &[10, 10, 10, 255].repeat(80 * 40));
        assert!(!transition.scene.as_ref().unwrap().ready_to_handoff(false));
        let taskbar = token(
            transition
                .request(
                    surface,
                    bounds,
                    1.0,
                    polygons.clone(),
                    screen,
                    false,
                    true,
                    FrameSource::Taskbar,
                )
                .unwrap(),
        );
        transition.present(taskbar, surface, &[25, 27, 32, 156].repeat(80 * 40));
        let final_frame = transition.scene.as_ref().unwrap();
        assert_eq!(final_frame.source, FrameSource::Taskbar);
        assert!(final_frame.ready_to_handoff(false));
        let expected = final_frame.bitmap.bgra.clone();
        let previous_open = token(
            transition
                .request(
                    surface,
                    bounds,
                    1.0,
                    polygons.clone(),
                    screen,
                    true,
                    true,
                    FrameSource::Floating,
                )
                .unwrap(),
        );
        transition.present(
            previous_open,
            surface,
            &[200, 200, 200, 255].repeat(80 * 40),
        );
        assert_eq!(transition.scene.as_ref().unwrap().bitmap.bgra, expected);
        transition.target_open = true;
        let previous_close = token(
            transition
                .request(
                    surface,
                    bounds,
                    1.0,
                    polygons.clone(),
                    screen,
                    false,
                    true,
                    FrameSource::Taskbar,
                )
                .unwrap(),
        );
        transition.present(
            previous_close,
            surface,
            &[250, 250, 250, 255].repeat(80 * 40),
        );
        assert_eq!(transition.scene.as_ref().unwrap().bitmap.bgra, expected);
        // This is a pure readback test; it creates no HWND or user diagnostic file.
        transition.active = false;
    }

    #[test]
    fn taskbar_path_keeps_captured_size_and_ignores_transparent_margins() {
        let anchor = RECT {
            left: 1800,
            top: 1396,
            right: 2176,
            bottom: 1436,
        };
        for step in 0..=60 {
            let p = step as f32 / 60.0;
            let w = (376.0 + (588.0 - 376.0) * p).round() as i32;
            let h = (40.0 + (300.0 - 40.0) * p).round() as i32;
            let screen = RECT {
                left: 1988 - w / 2 - 18,
                top: 1380 - h - 22,
                right: 1988 - w / 2 + w + 26,
                bottom: 1408,
            };
            let geometry = FrameGeometry {
                body: egui::Rect::from_min_size(
                    egui::pos2(18.0, 22.0),
                    egui::vec2(w as f32, h as f32),
                ),
                progress: p,
                pieces: vec![],
            };
            let (frame, body) = translated_frame(anchor, screen, &geometry);
            assert_eq!(
                (frame.right - frame.left, frame.bottom - frame.top),
                (screen.right - screen.left, screen.bottom - screen.top)
            );
            assert_eq!((body.right - body.left, body.bottom - body.top), (w, h));
            assert!(((body.left + body.right) / 2 - 1988).abs() <= 1);
            if step == 0 {
                assert_eq!(body, anchor);
            }
            if step == 60 {
                assert_eq!(frame, screen);
            }
        }
    }

    #[test]
    #[ignore = "creates an offscreen transition and checks its real Composition backdrop"]
    fn native_transition_blur_follows_the_same_frame_and_cleans_up() {
        unsafe {
            let _dpi = DpiContext::enter().unwrap();
            let owner = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                -10000,
                -10000,
                640,
                480,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let mut transition = Transition::default();
            transition.set_blur(true);
            assert!(
                transition.backdrop.is_some(),
                "system backdrop initialization must succeed on this Windows 11 test host"
            );
            let backdrop = transition.backdrop.as_ref().unwrap().hwnd();
            let anchor = RECT {
                left: -9900,
                top: -9540,
                right: -9700,
                bottom: -9500,
            };
            assert_eq!(
                transition.update(owner, true, true, Some(anchor), None, false, false),
                Some(false)
            );
            let screen = RECT {
                left: -9908,
                top: -9706,
                right: -9692,
                bottom: -9594,
            };
            let bounds = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(216.0, 112.0));
            let geometry = FrameGeometry {
                body: egui::Rect::from_min_size(egui::pos2(8.0, 6.0), egui::vec2(200.0, 100.0)),
                progress: 0.5,
                pieces: vec![daozai::app::BlurPiece {
                    x: 8.0,
                    y: 6.0,
                    w: 200.0,
                    h: 100.0,
                    radius: 12.0,
                }],
            };
            let frame = token(
                transition
                    .request_frame(
                        [216, 112],
                        bounds,
                        1.0,
                        vec![],
                        screen,
                        true,
                        false,
                        FrameSource::Floating,
                        geometry.clone(),
                    )
                    .unwrap(),
            );
            transition.present(frame, [216, 112], &[20, 20, 20, 160].repeat(216 * 112));
            assert_eq!(
                transition.update(owner, true, true, Some(anchor), None, false, false),
                Some(true)
            );
            transition.finish_frame(Some(true));
            assert!(transition.blur_active());
            assert_eq!(
                super::super::window_rect(backdrop),
                super::super::window_rect(transition.hwnd)
            );
            assert!(IsWindowVisible(backdrop).as_bool());
            let overlay = transition.hwnd;
            // Finish opening with the same live compositor. Never stack the translucent
            // screenshot over the now visible main content for the old two-frame delay.
            let mut final_geometry = geometry.clone();
            final_geometry.progress = 1.0;
            let final_frame = token(
                transition
                    .request_frame(
                        [216, 112],
                        bounds,
                        1.0,
                        vec![],
                        screen,
                        true,
                        true,
                        FrameSource::Floating,
                        final_geometry,
                    )
                    .unwrap(),
            );
            transition.present(
                final_frame,
                [216, 112],
                &[20, 20, 20, 160].repeat(216 * 112),
            );
            assert_eq!(transition.update(owner,true,true,Some(anchor),None,false,false),Some(true),"stable geometry alone cannot release the overlay");
            transition.confirm_main_frame(FrameToken(final_frame.0.saturating_sub(1)));
            assert!(!transition.main_frame_ready,"stale main frames cannot complete handoff");
            transition.confirm_main_frame(final_frame);
            assert_eq!(
                transition.update(owner, true, true, Some(anchor), None, false, false),
                None
            );
            let mut shared = transition
                .take_open_backdrop()
                .expect("ready backdrop transfers to main HWND");
            assert_eq!(shared.hwnd(), backdrop);
            shared.show(owner, &geometry.pieces, None).unwrap();
            transition.finish_frame(None);
            assert!(
                !IsWindowVisible(overlay).as_bool(),
                "no double tint during handoff"
            );
            assert!(
                IsWindowVisible(backdrop).as_bool(),
                "the same blur brush remains visible"
            );
            transition.finish_frame(None);
            assert!(
                IsWindowVisible(backdrop).as_bool(),
                "transition cleanup cannot hide the transferred brush"
            );
            assert_eq!(
                transition.update(owner, true, false, Some(anchor), None, false, false),
                Some(false)
            );
            transition.adopt_backdrop(shared);
            assert_eq!(transition.backdrop.as_ref().unwrap().hwnd(), backdrop);
            transition.cancel();
            assert!(!IsWindowVisible(backdrop).as_bool());
            assert!(!IsWindowVisible(overlay).as_bool());
            assert!(VISIBLE_BODY.with(|slot| slot.get().is_none()));
            drop(transition);
            assert!(!IsWindow(backdrop).as_bool());
            assert!(!IsWindow(overlay).as_bool());
            let _ = DestroyWindow(owner);
        }
    }

    #[test]
    #[ignore = "creates an invisible owned transition window on Windows"]
    fn native_overlay_uses_screen_coordinates_and_leaves_no_window_after_drop() {
        unsafe {
            let _dpi = DpiContext::enter().unwrap();
            let owner = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                -10000,
                -10000,
                640,
                480,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let child;
            {
                let mut transition = Transition::default();
                assert!(transition.create(owner, false));
                child = transition.hwnd;
                let rect = RECT {
                    left: -9500,
                    top: -9500,
                    right: -9300,
                    bottom: -9462,
                };
                let bitmap = Bitmap {
                    size: (200, 38),
                    bgra: [0, 0, 0, 0].repeat(200 * 38),
                    alpha: vec![],
                    hash: 1,
                };
                assert!(draw_layered(
                    child,
                    Placement {
                        screen: rect,
                        client_x: rect.left,
                        client_y: rect.top
                    },
                    &bitmap
                ));
                assert_eq!(super::super::window_rect(child), Some(rect));
                assert!(!IsWindowVisible(child).as_bool());
                assert_ne!(
                    GetWindowLongPtrW(child, GWL_EXSTYLE) & WS_EX_NOACTIVATE.0 as isize,
                    0
                );
                assert_ne!(GetWindowLongPtrW(child, GWL_STYLE) & WS_POPUP.0 as isize, 0);
                assert_eq!(GetWindow(child, GW_OWNER).unwrap(), owner);
            }
            assert!(!IsWindow(child).as_bool());
            let _ = DestroyWindow(owner);
        }
    }

    #[test]
    #[ignore = "exercises both window handoffs entirely outside the visible desktop"]
    fn native_both_handoffs_use_tagged_frames_and_finish_without_a_stuck_overlay() {
        unsafe {
            let _dpi = DpiContext::enter().unwrap();
            let owner = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                -10000,
                -10000,
                640,
                480,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let anchor = RECT {
                left: -9900,
                top: -9538,
                right: -9700,
                bottom: -9500,
            };
            let screen = RECT {
                left: -10000,
                top: -9800,
                right: -9360,
                bottom: -9500,
            };
            let seed = Bitmap {
                size: (200, 38),
                bgra: [20, 20, 20, 255].repeat(200 * 38),
                alpha: vec![255; 200 * 38],
                hash: 1,
            };
            let mut transition = Transition::default();
            assert_eq!(
                transition.update(owner, true, true, Some(anchor), Some(&seed), false, false),
                Some(true)
            );
            assert_eq!(transition.first_rect, Some(anchor));
            transition.finish_frame(Some(true));
            for expanded in [true, false] {
                if !expanded {
                    assert_eq!(
                        transition.update(
                            owner,
                            true,
                            false,
                            Some(anchor),
                            Some(&seed),
                            false,
                            false
                        ),
                        Some(false)
                    );
                }
                let source = if expanded { screen } else { anchor };
                let surface = [
                    (source.right - source.left) as usize,
                    (source.bottom - source.top) as usize,
                ];
                let bounds = egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(surface[0] as f32, surface[1] as f32),
                );
                let polygons = vec![vec![
                    (0.0, 0.0),
                    (surface[0] as f32, 0.0),
                    (surface[0] as f32, surface[1] as f32),
                    (0.0, surface[1] as f32),
                ]];
                let data = transition
                    .request(
                        surface,
                        bounds,
                        1.0,
                        polygons,
                        source,
                        expanded,
                        true,
                        if expanded {
                            FrameSource::Floating
                        } else {
                            FrameSource::Taskbar
                        },
                    )
                    .unwrap();
                let tagged = data
                    .data
                    .as_ref()
                    .unwrap()
                    .downcast_ref::<eframe::TaggedFrameCapture>()
                    .unwrap();
                let token = *tagged
                    .user_data
                    .data
                    .as_ref()
                    .unwrap()
                    .downcast_ref::<FrameToken>()
                    .unwrap();
                transition.present(
                    token,
                    surface,
                    &[20, 20, 20, 255].repeat(surface[0] * surface[1]),
                );
                if expanded {transition.confirm_main_frame(token);}
                assert_eq!(
                    transition.update(
                        owner,
                        true,
                        expanded,
                        Some(anchor),
                        Some(&seed),
                        false,
                        false
                    ),
                    None
                );
                assert_eq!(
                    transition.last_rect,
                    Some(if expanded { screen } else { anchor })
                );
                transition.finish_frame(None);
                assert!(
                    transition.active(),
                    "one full submission must pass before removing the bridge"
                );
                assert_eq!(
                    transition.update(
                        owner,
                        true,
                        expanded,
                        Some(anchor),
                        Some(&seed),
                        false,
                        false
                    ),
                    None
                );
                transition.finish_frame(None);
                assert!(!transition.active());
                assert!(!IsWindowVisible(transition.hwnd).as_bool());
            }
            let overlay = transition.hwnd;
            drop(transition);
            assert!(!IsWindow(overlay).as_bool());
            let _ = DestroyWindow(owner);
        }
    }
}
