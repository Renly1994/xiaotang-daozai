//! macOS 的窗口层：屏幕枚举、岛体定位、鼠标穿透与前台窗口检测。
//!
//! 与 Windows 的 `native.rs` 对应。坐标一律用「左上角为原点、逻辑点」的屏幕坐标系，
//! 与 egui 的 `monitor_position` / `OuterPosition` 一致。

use std::sync::atomic::{AtomicBool, Ordering};

use eframe::egui;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::msg_send_id;
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationPresentationOptions, NSEvent, NSScreen, NSWindow,
    NSWindowCollectionBehavior, NSWindowLevel, NSWorkspace,
};
use objc2_foundation::{MainThreadMarker, NSPoint, NSProcessInfo, NSSize, NSString};

use crate::display_layout::{Bounds, Display};
use crate::model::Dock;

/// 浮在普通窗口与浮动面板之上、但仍在菜单栏之下的窗口层级。
const ISLAND_LEVEL: NSWindowLevel = 6;

/// 菜单栏所在的窗口层级；高于它的窗口才能压在菜单栏上。
const MENU_BAR_LEVEL: NSWindowLevel = 24;

/// 岛体窗口是否允许成为焦点窗口。需要输入时才打开，避免抢走其他应用的输入。
static KEY_CAPABLE: AtomicBool = AtomicBool::new(false);

/// 主线程标记；窗口层只在主线程（eframe 的 update）里调用。
fn mtm() -> MainThreadMarker {
    // SAFETY: 调用方都在 eframe 的主线程里（`Shell::new` / `Shell::update`）。
    unsafe { MainThreadMarker::new_unchecked() }
}

/// 主屏（带菜单栏的那块，AppKit 坐标系以它的左下角为原点）的高度，
/// 用来把 AppKit 的左下角原点翻转成左上角原点。
///
/// 不能用 `NSScreen::mainScreen`：它返回键盘焦点所在的屏幕，多屏且分辨率不同时高度会变。
fn main_screen_height() -> f64 {
    let screens = NSScreen::screens(mtm());
    screens.iter().next().map(|screen| screen.frame().size.height).unwrap_or(0.0)
}

// ---------------------------------------------------------------- 屏幕

/// 接入的显示器。`id` 用屏幕在系统里的固定序号，重排后仍能对上。
pub fn connected() -> Vec<Display> {
    let mtm = mtm();
    let screens = NSScreen::screens(mtm);
    let main_height = main_screen_height();
    let mut displays = Vec::new();
    for (index, screen) in screens.iter().enumerate() {
        let frame = screen.frame();
        let visible = screen.visibleFrame();
        // AppKit 的 y 从屏幕底部往上；这里统一换成左上角原点。
        let top = main_height - frame.origin.y - frame.size.height;
        let visible_top = main_height - visible.origin.y - visible.size.height;
        let bounds = Bounds {
            left: frame.origin.x.round() as i32,
            top: top.round() as i32,
            right: (frame.origin.x + frame.size.width).round() as i32,
            bottom: (top + frame.size.height).round() as i32,
        };
        // 工作区顶边是菜单栏下沿：开启「避开顶栏」时岛落在菜单栏下方。
        let work = Bounds {
            left: visible.origin.x.round() as i32,
            top: visible_top.round() as i32,
            right: (visible.origin.x + visible.size.width).round() as i32,
            bottom: (visible_top + visible.size.height).round() as i32,
        };
        // 屏幕列表的第一块带菜单栏，即主屏。
        let primary = index == 0;
        // SAFETY: 只读取屏幕的显示名称与最高刷新率。
        let (name, refresh) = unsafe {
            (screen.localizedName(), screen.maximumFramesPerSecond())
        };
        displays.push(Display {
            id: format!("macos-screen-{index}"),
            label: name.to_string(),
            bounds,
            work,
            auto_bottom: 0,
            primary,
            // 屏幕和光标已是逻辑点。Retina 像素倍率由 winit 应用，拖动位置时不能再除一次。
            dpi: 96,
            refresh_millihertz: if refresh > 0 { (refresh as u32).saturating_mul(1000) } else { 0 },
        });
    }
    displays
}

// ---------------------------------------------------------------- 焦点窗口

thread_local! {
    /// 岛体窗口；方法覆盖里用它的指针区分岛体窗口和设置窗口。
    static ISLAND_WINDOW: std::cell::RefCell<Option<Retained<NSWindow>>> = const { std::cell::RefCell::new(None) };
}

/// 让岛体窗口只有在「需要输入」时才允许成为焦点窗口。
///
/// winit 的窗口类把 `canBecomeKeyWindow` 固定写成 true，无边框的岛体窗口会抢走其他应用的键盘输入。
/// 这里替换该类上的这两个方法：岛体窗口返回 `KEY_CAPABLE`，其余窗口（设置窗口）仍返回 true。
///
/// 不能给岛体窗口换一个窗口类：winit 用 KVO 观察窗口属性，换类会让观察失效并在回调里 panic。
/// 替换方法则没有这个问题，KVO 子类从原类继承新实现。
fn install_key_capable_override(window: &NSWindow) {
    use std::ffi::CString;
    use std::sync::OnceLock;

    unsafe extern "C" fn can_become_key(this: *mut AnyObject, _cmd: Sel) -> bool {
        let island = ISLAND_WINDOW.with(|slot| slot.borrow().as_ref().map(|window| Retained::as_ptr(window) as usize));
        if island == Some(this as usize) {
            KEY_CAPABLE.load(Ordering::Relaxed)
        } else {
            true
        }
    }

    static INSTALLED: OnceLock<()> = OnceLock::new();
    INSTALLED.get_or_init(|| {
        let class = window.class();
        let Ok(name) = CString::new(class.name()) else { return };
        // SAFETY: 类名以 NUL 结尾；替换的是该类上已有的两个无参方法，返回 BOOL，
        // 与 AppKit 的声明一致。只替换实现，不新增实例变量，也不改动类的继承关系。
        unsafe {
            let class = objc2::ffi::objc_getClass(name.as_ptr());
            if class.is_null() {
                return;
            }
            let types = c"c@:";
            let imp: unsafe extern "C" fn(*mut AnyObject, Sel) -> bool = can_become_key;
            let imp = std::mem::transmute::<
                unsafe extern "C" fn(*mut AnyObject, Sel) -> bool,
                unsafe extern "C" fn(),
            >(imp);
            for selector in [c"canBecomeKeyWindow", c"canBecomeMainWindow"] {
                let selector = objc2::ffi::sel_registerName(selector.as_ptr());
                objc2::ffi::class_replaceMethod(
                    class as *mut objc2::ffi::objc_class,
                    selector,
                    Some(imp),
                    types.as_ptr(),
                );
            }
        }
    });
}

// ---------------------------------------------------------------- 窗口

/// 岛体窗口：非激活、置顶、按需穿透鼠标。
pub struct Window {
    window: Retained<NSWindow>,
    /// 当前是否让鼠标事件穿透到下层窗口。
    passthrough: bool,
    /// 当前是否允许成为焦点窗口。
    key_capable: bool,
    /// 上一次定位用到的参数，避免每帧重复设置窗口位置。
    placed: Option<(i32, i32, i32, i32)>,
}

impl Window {
    /// 取到 eframe 创建的主窗口，并改成岛体需要的样式。
    pub fn new(cc: &eframe::CreationContext<'_>) -> Option<Self> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let handle = cc.window_handle().ok()?;
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else { return None };
        let view = appkit.ns_view.as_ptr() as *mut AnyObject;
        // SAFETY: `ns_view` 是 winit 窗口的内容视图；下面只读取它的 `window` 属性，
        // 并在整个 AppKit 调用期间保持窗口存活。
        unsafe {
            let window: Option<Retained<NSWindow>> = msg_send_id![view, window];
            let window = window?;
            ISLAND_WINDOW.with(|slot| *slot.borrow_mut() = Some(window.clone()));
            install_key_capable_override(&window);
            window.setLevel(ISLAND_LEVEL);
            window.setHasShadow(false);
            window.setOpaque(false);
            window.setIgnoresMouseEvents(true);
            window.setHidesOnDeactivate(false);
            let mut behavior = NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::IgnoresCycle
                | NSWindowCollectionBehavior::Stationary;
            if NSProcessInfo::processInfo().operatingSystemVersion().majorVersion >= 13 {
                behavior |= NSWindowCollectionBehavior::CanJoinAllApplications;
            }
            window.setCollectionBehavior(behavior);
            KEY_CAPABLE.store(false, Ordering::Relaxed);
            Some(Self { window, passthrough: true, key_capable: false, placed: None })
        }
    }

    /// 把窗口摆到目标屏幕。坐标是「左上角原点」的屏幕逻辑点，`scale` 是岛体大小的倍率。
    pub fn place(
        &mut self,
        bounds: Bounds,
        offset: f32,
        dock: Dock,
        horizontal_width: f32,
        scale: f32,
    ) -> bool {
        let horizontal_width = horizontal_width.max(crate::app::WIN_W);
        let canvas = if dock.is_side() {
            (crate::side_dock::SIDE_W, crate::side_dock::SIDE_H)
        } else {
            (horizontal_width + crate::app::CANVAS_W - crate::app::WIN_W, crate::app::WIN_H)
        };
        let origin = if dock.is_side() {
            crate::display_layout::side_origin(
                bounds,
                dock,
                canvas,
                crate::side_dock::SIDE_HALF_EXTENT,
                scale,
                offset,
            )
        } else {
            crate::display_layout::horizontal_origin_for_width(bounds, dock, scale, offset, horizontal_width)
        };
        let Some((x, y)) = origin else { return false };
        let (w, h) = ((canvas.0 * scale).round() as i32, (canvas.1 * scale).round() as i32);
        let (x, y, w, h) = (x, y, w.max(1), h.max(1));
        // 切换 Space 时，系统可能自行移动窗口而不改变上次请求的坐标。
        let height = main_screen_height();
        let origin = NSPoint::new(f64::from(x), height - f64::from(y + h));
        let actual = self.window.frame().origin;
        if self.placed != Some((x, y, w, h))
            || (actual.x - origin.x).abs() >= 1.0 || (actual.y - origin.y).abs() >= 1.0
        {
            // SAFETY: 窗口由 `self.window` 持有；这里只改窗口的几何。
            unsafe {
                self.window.setContentSize(NSSize::new(f64::from(w), f64::from(h)));
                // AppKit 的原点在左下角：窗口底边 y = 屏幕高 - 顶边 y - 窗口高。
                self.window.setFrameOrigin(origin);
            }
            self.placed = Some((x, y, w, h));
        }
        true
    }

    /// 全屏视频可能使用浮动层。只在目标屏幕全屏时抬高，切回桌面立即恢复。
    pub fn set_overlay_level(&mut self, above_menu: bool, fullscreen: Option<Fullscreen>) {
        let normal = if above_menu { MENU_BAR_LEVEL + 1 } else { ISLAND_LEVEL };
        let level = fullscreen.map_or(normal, |f| (f.layer + 1).max(MENU_BAR_LEVEL + 1));
        // SAFETY: 只在主线程读取本窗口的层级。
        if unsafe { self.window.level() } != level {
            self.window.setLevel(level);
            // AppKit 会随窗口层级和 Space 重新约束位置。
            self.placed = None;
        }
    }

    /// 窗口左上角在屏幕上的位置（逻辑点，左上角原点）。
    pub fn origin(&self) -> Option<(f64, f64)> {
        let frame = self.window.frame();
        let height = main_screen_height();
        Some((frame.origin.x, height - frame.origin.y - frame.size.height))
    }

    /// 当前是否让鼠标穿透到下层窗口。
    pub fn is_passthrough(&self) -> bool {
        self.passthrough
    }

    /// 设置鼠标是否穿透到下层窗口。
    pub fn set_passthrough(&mut self, passthrough: bool) {
        if self.passthrough != passthrough {
            self.passthrough = passthrough;
            self.window.setIgnoresMouseEvents(passthrough);
        }
    }

    /// 需要键盘输入时让窗口可以成为焦点窗口。
    pub fn set_key_capable(&mut self, capable: bool) {
        if self.key_capable != capable {
            self.key_capable = capable;
            KEY_CAPABLE.store(capable, Ordering::Relaxed);
        }
    }

    /// 把岛体窗口带到前台并取得键盘焦点。
    pub fn focus(&self) {
        KEY_CAPABLE.store(true, Ordering::Relaxed);
        // SAFETY: 激活应用并把窗口带到前台；窗口由 `self.window` 持有。
        unsafe {
            NSApplication::sharedApplication(mtm()).activate();
            self.window.makeKeyAndOrderFront(None);
        }
    }

    /// 交出键盘焦点，让其他应用恢复输入。
    pub fn resign_key(&self) {
        KEY_CAPABLE.store(false, Ordering::Relaxed);
        // SAFETY: 只让窗口放弃焦点状态。
        unsafe { self.window.resignKeyWindow() };
    }

    /// 切换全屏空间时仍保留窗口，不激活应用、不抢键盘焦点。
    pub fn ensure_visible(&self) {
        // SAFETY: 只在主线程操作由 self 持有的窗口。
        unsafe {
            if !self.window.isVisible() || !self.window.isOnActiveSpace() {
                self.window.orderFrontRegardless();
            }
        }
    }
}

// ---------------------------------------------------------------- 光标

/// 鼠标在屏幕上的位置（逻辑点，左上角原点）。
pub fn cursor_position() -> Option<(f64, f64)> {
    // SAFETY: `mouseLocation` 是类方法，不涉及对象生命周期。
    let point = unsafe { NSEvent::mouseLocation() };
    Some((point.x, main_screen_height() - point.y))
}

/// 鼠标左键当前是否按着。
pub fn primary_button_down() -> bool {
    // SAFETY: `pressedMouseButtons` 是类方法，返回按下的按钮位掩码。
    unsafe { NSEvent::pressedMouseButtons() & 1 != 0 }
}

// ---------------------------------------------------------------- 前台窗口

/// 全屏窗口的位置与层级。停靠时避开摄像头，不跟着自动弹出的菜单栏上下跳动。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fullscreen {
    pub monitor: Bounds,
    safe_top: i32,
    layer: NSWindowLevel,
}

impl Fullscreen {
    pub fn dock_bounds(self) -> Bounds {
        Bounds { top: self.monitor.top + self.safe_top, ..self.monitor }
    }
}

/// 枚举所有窗口比读取鼠标位置昂贵，不能随动画帧率反复查询。
#[derive(Default)]
pub struct FullscreenProbe {
    monitor: Option<Bounds>,
    checked: crate::poll_clock::PollClock,
    current: Option<Fullscreen>,
}

impl FullscreenProbe {
    pub fn current(&self) -> Option<Fullscreen> { self.current }

    pub fn sample(&mut self, display: Option<&Display>) -> Option<Fullscreen> {
        let monitor = display.map(|d| d.bounds);
        if self.monitor != monitor {
            self.monitor = monitor;
            self.current = None;
        } else if !self.checked.ready(std::time::Duration::from_millis(200)) {
            return self.current;
        }
        self.checked = crate::poll_clock::PollClock::now();
        let display = display?;
        // 系统短时无法提供窗口列表时沿用同屏上次读数。
        if let Some(windows) = window_infos() {
            let safe_top = camera_inset(display.bounds);
            // SAFETY: 主线程只读系统的展示模式和公开的应用信息，无需辅助功能权限。
            let front = unsafe { NSWorkspace::sharedWorkspace().frontmostApplication() }
                .map(|app| i64::from(unsafe { app.processIdentifier() }));
            let presentation = unsafe { NSApplication::sharedApplication(mtm()).currentSystemPresentationOptions() };
            let menu_top = if presentation.contains(NSApplicationPresentationOptions::NSApplicationPresentationFullScreen) {
                display.work.top
            } else { display.bounds.top };
            let layer = fullscreen_layer(&windows, display.bounds, safe_top, menu_top, front,
                i64::from(std::process::id()), |pid| unsafe {
                    objc2_app_kit::NSRunningApplication::runningApplicationWithProcessIdentifier(pid as _)
                        .is_some_and(|app| app.activationPolicy() == NSApplicationActivationPolicy::Regular)
                });
            self.current = layer.map(|layer| Fullscreen { monitor: display.bounds, safe_top, layer });
        }
        self.current
    }
}

fn camera_inset(bounds: Bounds) -> i32 {
    if NSProcessInfo::processInfo().operatingSystemVersion().majorVersion < 12 {
        return 0;
    }
    let height = main_screen_height();
    NSScreen::screens(mtm()).iter().find_map(|screen| {
        let frame = screen.frame();
        let top = (height - frame.origin.y - frame.size.height).round() as i32;
        (frame.origin.x.round() as i32 == bounds.left && top == bounds.top)
            .then(|| unsafe { screen.safeAreaInsets() }.top.ceil() as i32)
    }).unwrap_or(0)
}

struct WindowInfo {
    owner: i64,
    layer: i64,
    bounds: (f64, f64, f64, f64),
}

/// 读当前屏幕上所有窗口的归属、层级与范围（CoreGraphics 的坐标系是左上角原点）。
fn window_infos() -> Option<Vec<WindowInfo>> {
    use core_foundation::base::{CFType, TCFType};
    use core_foundation::dictionary::CFDictionary;
    use core_foundation::number::CFNumber;
    use core_foundation::string::CFString;
    use core_graphics::geometry::CGRect;
    use core_graphics::window::{
        copy_window_info, kCGWindowAlpha, kCGWindowBounds, kCGWindowLayer, kCGWindowOwnerPID,
        kCGWindowListExcludeDesktopElements, kCGWindowListOptionOnScreenOnly,
    };

    let option = kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements;
    let list = copy_window_info(option, 0)?;
    let mut out = Vec::new();
    for item in list.iter() {
        // SAFETY: 窗口列表里的每一项都是 CFDictionary；下面只按键取值，不改动它们。
        let dict: CFDictionary<CFString, CFType> =
            unsafe { CFDictionary::wrap_under_get_rule(*item as *const _) };
        let number = |key: *const _| -> Option<CFNumber> {
            let key = unsafe { CFString::wrap_under_get_rule(key as *const _) };
            let value = dict.find(&key)?;
            let number = unsafe { CFNumber::wrap_under_get_rule(value.as_CFTypeRef() as *const _) };
            Some(number)
        };
        let Some(layer) = number(unsafe { kCGWindowLayer }).and_then(|n| n.to_i64()) else { continue };
        if layer < 0
            || number(unsafe { kCGWindowAlpha }).and_then(|n| n.to_f64()) == Some(0.0) { continue; }
        let Some(owner) = number(unsafe { kCGWindowOwnerPID }).and_then(|n| n.to_i64()) else { continue };
        let key = unsafe { CFString::wrap_under_get_rule(kCGWindowBounds as *const _) };
        let Some(value) = dict.find(&key) else { continue };
        // `kCGWindowBounds` 的值是一份描述矩形的字典，用系统函数还原成 CGRect。
        let raw = value.as_CFTypeRef() as *const _;
        let rect_dict = unsafe { CFDictionary::wrap_under_get_rule(raw) };
        let Some(rect) = CGRect::from_dict_representation(&rect_dict) else { continue };
        let (x, y) = (rect.origin.x, rect.origin.y);
        let (w, h) = (rect.size.width, rect.size.height);
        out.push(WindowInfo { owner, layer, bounds: (x, y, w, h) });
    }
    Some(out)
}

/// 按前后顺序检查当前 Space 的窗口。全屏视频可以由另一进程展示，键盘焦点也可能在另一台显示器上。
fn fullscreen_layer(
    windows: &[WindowInfo], screen: Bounds, safe_top: i32, menu_top: i32,
    front: Option<i64>, own: i64, regular_app: impl Fn(i64) -> bool,
) -> Option<NSWindowLevel> {
    let close = |a: f64, b: i32| (a - f64::from(b)).abs() <= 2.0;
    for window in windows {
        // 拖文件时 Finder 等应用会创建一张与屏幕等大的拖影窗口（层级 500）。
        // 弹出菜单及以上的浮层不参与全屏判断，也不能遮掉下方真正的全屏窗口。
        if window.owner == own || window.layer >= objc2_app_kit::NSPopUpMenuWindowLevel as i64 {
            continue;
        }
        let (x, y, w, h) = window.bounds;
        let foreground = Some(window.owner) == front;
        let covers = close(x, screen.left) && close(x + w, screen.right)
            && close(y + h, screen.bottom)
            && (close(y, screen.top) || close(y, screen.top + safe_top)
                || foreground && close(y, menu_top));
        // Dock 和窗口管理器也可能在前台铺满整屏，仍需确认其归属。
        if covers && regular_app(window.owner) {
            return Some(window.layer as NSWindowLevel);
        }
        // 前台普通窗口即使偏在角落，也会遮住本屏后方的全屏窗口。
        // 排除细小工具条和仅在相邻显示器上的窗口。
        if foreground && window.layer == 0 && w >= 160.0 && h >= 100.0
            && (f64::from(screen.left)..f64::from(screen.right)).contains(&(x + w * 0.5))
            && (f64::from(screen.top)..f64::from(screen.bottom)).contains(&(y + h * 0.5))
        {
            return None;
        }
    }
    None
}

/// 仅激活持有相同数据目录的实例，避免把当前进程或隔离的测试实例带到前台。
pub fn activate_existing(pid: libc::pid_t) -> bool {
    use objc2_app_kit::{NSApplicationActivationOptions, NSRunningApplication};
    if pid <= 0 || pid == std::process::id() as libc::pid_t { return false; }
    let bundle = NSString::from_str("com.renly.daozai");
    // SAFETY: 主线程按包标识和锁文件记录的 PID 选择目标应用。
    let apps = unsafe { NSRunningApplication::runningApplicationsWithBundleIdentifier(&bundle) };
    apps.iter().any(|app| unsafe {
        app.processIdentifier() == pid && app.activateWithOptions(NSApplicationActivationOptions::empty())
    })
}

/// 岛体窗口；拖出需要从它的内容视图发起拖拽会话。
pub fn island_window() -> Option<Retained<NSWindow>> {
    ISLAND_WINDOW.with(|slot| slot.borrow().clone())
}

/// 当前的前台应用名。
pub fn frontmost_app_name() -> Option<String> {
    // SAFETY: 只读取前台应用的名称。
    let front = unsafe { NSWorkspace::sharedWorkspace().frontmostApplication() }?;
    unsafe { front.localizedName() }.map(|name| name.to_string())
}

// ---------------------------------------------------------------- 应用形态

/// 把应用设成「不在 Dock 显示、不抢菜单栏」的附件形态。
pub fn set_accessory() {
    let _ = NSApplication::sharedApplication(mtm())
        .setActivationPolicy(NSApplicationActivationPolicy::Accessory);
}

/// 应用当前是否处于前台。
pub fn app_active() -> bool {
    // SAFETY: 只读取应用的激活状态。
    unsafe { NSApplication::sharedApplication(mtm()).isActive() }
}

/// 取出窗口的类名，用于确认拿到的是 winit 的窗口而不是别的东西。
#[allow(dead_code)]
pub fn window_class_name(window: &NSWindow) -> String {
    window.class().name().to_string()
}

/// 让 egui 的主窗口坐标与 AppKit 坐标保持一致时用到的屏幕原点。
#[allow(dead_code)]
pub fn egui_monitor_origin() -> Option<egui::Pos2> {
    let screen = NSScreen::mainScreen(mtm())?;
    let frame = screen.frame();
    let height = main_screen_height();
    Some(egui::pos2(
        frame.origin.x as f32,
        (height - frame.origin.y - frame.size.height) as f32,
    ))
}

#[cfg(test)]
mod fullscreen_tests {
    use super::*;

    const SCREEN: Bounds = Bounds { left: -1440, top: -40, right: 0, bottom: 860 };
    fn window(owner: i64, layer: i64, top: f64, bottom: f64) -> WindowInfo {
        WindowInfo { owner, layer, bounds: (-1440.0, top, 1440.0, bottom - top) }
    }
    fn layer(windows: &[WindowInfo]) -> Option<NSWindowLevel> {
        fullscreen_layer(windows, SCREEN, 32, SCREEN.top, Some(1), 2, |pid| matches!(pid, 1 | 3))
    }

    #[test]
    fn fullscreen_native_video_and_secondary_display() {
        assert_eq!(layer(&[window(1, 0, -40., 860.)]), Some(0));
        assert_eq!(layer(&[window(1, 25, -41., 861.)]), Some(25));
        // 小浮层、岛仔自己的窗口和另一屏的活动窗口不影响全屏视频。
        let other_screen = WindowInfo { owner: 1, layer: 0, bounds: (0., 0., 1920., 1080.) };
        assert_eq!(layer(&[other_screen, window(2, 25, -40., 860.), window(1, 8, 0., 50.),
            window(3, 3, -40., 860.)]), Some(3));
        assert_eq!(layer(&[window(3, 0, -40., 860.)]), Some(0));
    }

    #[test]
    fn fullscreen_ignores_drag_images_even_when_owned_by_the_foreground_app() {
        let drag = || window(1, 500, -40., 860.);
        assert_eq!(layer(&[drag()]), None);
        assert_eq!(layer(&[drag(), window(1, 0, -8., 803.)]), None);
        assert_eq!(layer(&[drag(), window(3, 25, -40., 860.)]), Some(25));
        assert_eq!(layer(&[window(1, 101, -40., 860.)]), None);
        assert_eq!(fullscreen_layer(&[window(1, 20, -40., 860.)], SCREEN, 32, SCREEN.top,
            Some(1), 2, |_| false), None);
    }

    #[test]
    fn fullscreen_does_not_look_behind_a_small_foreground_window() {
        let corner = WindowInfo { owner: 1, layer: 0, bounds: (-1400., 42., 380., 250.) };
        assert_eq!(layer(&[corner, window(3, 0, -40., 860.)]), None);
    }

    #[test]
    fn fullscreen_avoids_notch_and_distinguishes_the_work_area() {
        assert_eq!(layer(&[window(1, 0, -8., 860.)]), Some(0));
        let full = Fullscreen { monitor: SCREEN, safe_top: 32, layer: 0 };
        assert_eq!(full.dock_bounds(), Bounds { top: -8, ..SCREEN });
        assert_eq!(layer(&[window(1, 0, -8., 803.)]), None);
        assert_eq!(layer(&[window(1, 0, -16., 860.)]), None);
        assert_eq!(fullscreen_layer(&[window(1, 0, -16., 860.)], SCREEN, 0, -16, Some(1), 2, |_| true), Some(0));
        assert_eq!(layer(&[window(2, 0, -40., 860.), window(4, 0, -40., 860.)]), None);
        assert_eq!(layer(&[window(1, 0, 20., 800.), window(3, 0, -40., 860.)]), None);
        let split = WindowInfo { owner: 1, layer: 0, bounds: (-1440., -40., 720., 900.) };
        assert_eq!(layer(&[split]), None);
    }
}
