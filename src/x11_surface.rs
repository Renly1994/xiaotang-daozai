//! X11 上的窗口级能力：输入形状（点击穿透）、全局指针坐标、键盘锁定键。
//!
//! Windows 用分层窗口 + 区域裁剪让「岛外透明区域」把点击让给下层程序，X11 的对应物是
//! SHAPE 扩展的 `ShapeInput`：只改变事件投递范围，不影响绘制，正是这里要的语义。
//! 一旦岛外不再接收鼠标事件，egui 的指针就会「消失」，所以还必须自己查全局指针
//! （`XQueryPointer`），否则穿透之后岛就再也唤不回来。
//!
//! 连接只建一次：每帧一次往返，本机开销在亚毫秒级；SHAPE 请求只在区域变化时发送。

use x11rb::connection::Connection as _;
use x11rb::connection::RequestConnection as _;
use x11rb::protocol::shape::{self, SK, SO};
use x11rb::protocol::xproto::{
    self, Atom, AtomEnum, ClientMessageEvent, ClipOrdering, ConfigureWindowAux, ConnectionExt as _,
    EventMask, PropMode, Rectangle, StackMode, Window,
};
use x11rb::rust_connection::RustConnection;

/// 一个 X 连接 + 根窗口；不绑定具体窗口，穿透与采样共用。
pub struct X11 {
    conn: RustConnection,
    root: Window,
}

impl X11 {
    pub fn connect() -> Option<Self> {
        let (conn, screen) = x11rb::connect(None).ok()?;
        let root = conn.setup().roots.get(screen)?.root;
        Some(Self { conn, root })
    }

    /// 指针的根窗口坐标（即整块桌面的物理像素）。
    pub fn pointer(&self) -> Option<(i32, i32)> {
        let reply = self.conn.query_pointer(self.root).ok()?.reply().ok()?;
        Some((i32::from(reply.root_x), i32::from(reply.root_y)))
    }

    /// 顶层窗口左上角在根窗口里的位置。
    pub fn origin(&self, win: Window) -> Option<(i32, i32)> {
        let reply = self
            .conn
            .translate_coordinates(win, self.root, 0, 0)
            .ok()?
            .reply()
            .ok()?;
        Some((i32::from(reply.dst_x), i32::from(reply.dst_y)))
    }

    /// 三个锁定键的当前状态 `(caps, num, scroll)`。
    ///
    /// `led_mask` 的位序由键盘映射决定。XKB 的默认指示灯表是
    /// LED1=CapsLock、LED2=NumLock、LED3=ScrollLock，即 bit0/1/2；
    /// 在 deepin 上实测按 CapsLock 点亮的是 bit0（旧的「bit0=ScrollLock」说法是
    /// 非 XKB 时代的约定，照那样读会把大小写锁当成滚动锁）。
    pub fn locks(&self) -> Option<(bool, bool, bool)> {
        let reply = self.conn.get_keyboard_control().ok()?.reply().ok()?;
        let mask = reply.led_mask;
        Some((mask & 1 != 0, mask & 2 != 0, mask & 4 != 0))
    }

    /// 一次读全桌面：屏幕布局、面板占位、全屏窗口。
    ///
    /// 三样东西都从同一批请求里来（RandR、根窗口属性、`_NET_CLIENT_LIST`），
    /// 拆成三个函数会在每秒一次的采样里把同一份窗口列表读三遍。
    fn desktop(&self, own: Window) -> Desktop {
        let clients = self.clients();
        let root = self.root_bounds();
        let struts = self.struts(&clients);
        let monitors: Vec<Monitor> = self
            .randr_monitors()
            .into_iter()
            .map(|m| Monitor {
                id: m.id,
                label: m.label,
                bounds: m.bounds,
                work: apply_struts(m.bounds, &struts, root),
                primary: m.primary,
            })
            .collect();
        let fullscreen = self.fullscreen(&clients, &monitors, own);
        Desktop { dpi: self.dpi(), monitors, fullscreen }
    }

    fn root_bounds(&self) -> Rect {
        // 连接可能落在任何 screen 上，按 root 反查，别假定是第一个。
        let screen = self.conn.setup().roots.iter().find(|screen| screen.root == self.root);
        screen.map_or_else(Rect::default, |screen| Rect {
            left: 0,
            top: 0,
            right: i32::from(screen.width_in_pixels),
            bottom: i32::from(screen.height_in_pixels),
        })
    }

    /// RandR 的显示器列表。1.5 之前的服务器（以及部分闭源驱动）没有 GetMonitors，
    /// 退回单个 `GetMonitorInfo`，至少保证岛体有地方可放。
    fn randr_monitors(&self) -> Vec<RawMonitor> {
        use x11rb::protocol::randr;
        let reply = randr::ConnectionExt::randr_get_monitors(&self.conn, self.root, true)
            .ok()
            .and_then(|cookie| cookie.reply().ok());
        if let Some(reply) = reply.filter(|r| !r.monitors.is_empty()) {
            return reply
                .monitors
                .iter()
                .enumerate()
                .map(|(index, info)| {
                    let name = self.atom_name(info.name).unwrap_or_default();
                    // 1.5 的 monitor name 就是输出名；个别驱动给的是空 atom，用序号兜底。
                    let id = if name.is_empty() { format!("monitor-{index}") } else { name.clone() };
                    RawMonitor {
                        id: id.clone(),
                        label: if name.is_empty() { format!("显示器 {}", index + 1) } else { name },
                        bounds: Rect {
                            left: i32::from(info.x),
                            top: i32::from(info.y),
                            right: i32::from(info.x) + i32::from(info.width),
                            bottom: i32::from(info.y) + i32::from(info.height),
                        },
                        primary: info.primary,
                    }
                })
                .collect();
        }
        // RandR 1.5 之前的服务器没有 GetMonitors，也没有别的单屏查询；
        // 用根窗口尺寸当唯一屏幕，至少保证岛体有地方可放。
        let bounds = self.root_bounds();
        vec![RawMonitor { id: "default".into(), label: "显示器".into(), bounds, primary: true }]
    }

    fn atom(&self, name: &str) -> Option<Atom> {
        self.conn.intern_atom(false, name.as_bytes()).ok()?.reply().ok().map(|reply| reply.atom)
    }

    fn atom_name(&self, atom: Atom) -> Option<String> {
        if atom == x11rb::NONE {
            return None;
        }
        let reply = self.conn.get_atom_name(atom).ok()?.reply().ok()?;
        let name = String::from_utf8_lossy(&reply.name).into_owned();
        (!name.is_empty()).then_some(name)
    }

    /// 顶层窗口列表，面板占位与全屏判定都从它出发。
    fn clients(&self) -> Vec<Window> {
        let Some(atom) = self.atom("_NET_CLIENT_LIST") else { return Vec::new() };
        let Ok(cookie) = self
            .conn
            .get_property(false, self.root, atom, AtomEnum::WINDOW, 0, 1024)
        else {
            return Vec::new();
        };
        let Ok(reply) = cookie.reply() else { return Vec::new() };
        reply.value32().map(|values| values.collect()).unwrap_or_default()
    }

    /// 面板（顶栏、dde-dock）通过 strut 声明自己占掉的屏幕边缘。
    fn struts(&self, clients: &[Window]) -> Vec<Strut> {
        let partial = self.atom("_NET_WM_STRUT_PARTIAL");
        let simple = self.atom("_NET_WM_STRUT");
        let mut out = Vec::new();
        for &win in clients {
            let values = partial
                .and_then(|atom| self.cardinals(win, atom, 12))
                .or_else(|| simple.and_then(|atom| self.cardinals(win, atom, 4)));
            let Some(values) = values else { continue };
            let at = |index: usize| values.get(index).copied().unwrap_or(0) as i32;
            let strut = if values.len() >= 12 {
                Strut {
                    left: at(0),
                    right: at(1),
                    top: at(2),
                    bottom: at(3),
                    left_from: at(4),
                    left_to: at(5),
                    right_from: at(6),
                    right_to: at(7),
                    top_from: at(8),
                    top_to: at(9),
                    bottom_from: at(10),
                    bottom_to: at(11),
                }
            } else {
                // 老式的四元组只有厚度，没有区间，按整条边处理。
                Strut {
                    left: at(0),
                    right: at(1),
                    top: at(2),
                    bottom: at(3),
                    left_from: i32::MIN / 2,
                    left_to: i32::MAX / 2,
                    right_from: i32::MIN / 2,
                    right_to: i32::MAX / 2,
                    top_from: i32::MIN / 2,
                    top_to: i32::MAX / 2,
                    bottom_from: i32::MIN / 2,
                    bottom_to: i32::MAX / 2,
                }
            };
            if strut.left + strut.right + strut.top + strut.bottom > 0 {
                out.push(strut);
            }
        }
        out
    }

    fn cardinals(&self, win: Window, atom: Atom, count: u32) -> Option<Vec<u32>> {
        let reply = self
            .conn
            .get_property(false, win, atom, AtomEnum::CARDINAL, 0, count)
            .ok()?
            .reply()
            .ok()?;
        reply.value32().map(|values| values.collect())
    }

    /// 读一个属性为 `_NET_WM_STATE_KIND` 这类 ATOM 列表。
    ///
    /// 注意属性类型：`get_property` 会校验类型，`_NET_WM_STATE` 声明的是 ATOM，
    /// 按 CARDINAL 去读会被服务器判为不匹配而直接返回空——看起来就像「没有状态」。
    fn atom_list(&self, win: Window, property: Atom, count: u32) -> Option<Vec<u32>> {
        let reply = self
            .conn
            .get_property(false, win, property, AtomEnum::ATOM, 0, count)
            .ok()?
            .reply()
            .ok()?;
        reply.value32().map(|values| values.collect())
    }

    /// 被全屏窗口盖住的那块屏幕。EWMH 只在真正的全屏（播放器、F11）时设置这个状态，
    /// 普通最大化不会，所以不必像 Windows 那样再去比对工作区。
    fn fullscreen(&self, clients: &[Window], monitors: &[Monitor], own: Window) -> Option<Rect> {
        let full = self.atom("_NET_WM_STATE_FULLSCREEN")?;
        let state = self.atom("_NET_WM_STATE")?;
        for &win in clients {
            if win == own || win == self.root {
                continue;
            }
            let Some(atoms) = self.atom_list(win, state, 32) else { continue };
            if !atoms.contains(&full) {
                continue;
            }
            let (x, y) = match self.origin(win) {
                Some(point) => point,
                None => continue,
            };
            let size = self
                .conn
                .get_geometry(win)
                .ok()
                .and_then(|cookie| cookie.reply().ok())
                .map(|geo| (i32::from(geo.width), i32::from(geo.height)))
                .unwrap_or((0, 0));
            // 多屏时按窗口中心落在哪块屏幕上判定，与 X 的 monitor 划分一致。
            let center = (x + size.0 / 2, y + size.1 / 2);
            if let Some(monitor) = monitors.iter().find(|m| m.bounds.contains(center)) {
                return Some(monitor.bounds);
            }
        }
        None
    }

    /// 系统级缩放。deepin 在 `Xft.dpi` 里写实际 DPI（96 为 100%）。
    fn dpi(&self) -> u32 {
        let Ok(cookie) = self.conn.get_property(
            false,
            self.root,
            AtomEnum::RESOURCE_MANAGER,
            AtomEnum::STRING,
            0,
            8192,
        ) else {
            return 96;
        };
        let Ok(reply) = cookie.reply() else { return 96 };
        let text = String::from_utf8_lossy(&reply.value);
        for line in text.lines() {
            let Some((key, value)) = line.split_once(':') else { continue };
            if key.trim() != "Xft.dpi" {
                continue;
            }
            if let Ok(dpi) = value.trim().parse::<f64>() {
                // 0 和离谱的值（某些主题会写 1 或 2000）不如不认。
                if (48.0..=480.0).contains(&dpi) {
                    return dpi.round() as u32;
                }
            }
        }
        96
    }
}

/// 根窗口坐标里的一个矩形（物理像素）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub fn width(self) -> i32 {
        self.right - self.left
    }

    pub fn height(self) -> i32 {
        self.bottom - self.top
    }

    pub fn contains(self, (x, y): (i32, i32)) -> bool {
        (self.left..self.right).contains(&x) && (self.top..self.bottom).contains(&y)
    }
}

/// 一块屏幕。`id` 取 RandR 的输出名（`eDP-1`、`HDMI-1`），
/// 设置里记住的显示器就是它——比数字编号稳定，插拔后不会张冠李戴。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Monitor {
    pub id: String,
    pub label: String,
    pub bounds: Rect,
    /// 扣掉面板（顶栏、dde-dock）之后的可用区域。
    pub work: Rect,
    pub primary: bool,
}

/// 一次采样读到的桌面状态。
#[derive(Clone, Debug, Default)]
pub struct Desktop {
    pub dpi: u32,
    pub monitors: Vec<Monitor>,
    /// 被全屏窗口盖住的那块屏幕；没有全屏窗口时为 None。
    pub fullscreen: Option<Rect>,
}

struct RawMonitor {
    id: String,
    label: String,
    bounds: Rect,
    primary: bool,
}

/// EWMH 的面板占位：四条边的厚度，加上每条边横跨的区间。
#[derive(Clone, Copy, Debug, Default)]
struct Strut {
    left: i32,
    right: i32,
    top: i32,
    bottom: i32,
    left_from: i32,
    left_to: i32,
    right_from: i32,
    right_to: i32,
    top_from: i32,
    top_to: i32,
    bottom_from: i32,
    bottom_to: i32,
}

/// 从屏幕矩形里扣掉面板占位。
///
/// strut 的厚度从根窗口边缘算起（top strut 就是「屏幕顶部 0..top 归面板」），
/// 而区间是它在根坐标里横跨的那一段，所以只有被它真正压住的屏幕才需要裁。
/// 面板比屏幕还大（配置错乱）时退回整屏，免得留下空矩形把岛挤没。
fn apply_struts(bounds: Rect, struts: &[Strut], root: Rect) -> Rect {
    let mut work = bounds;
    let spans_x = |from: i32, to: i32| to > bounds.left && from < bounds.right;
    let spans_y = |from: i32, to: i32| to > bounds.top && from < bounds.bottom;
    for s in struts {
        if s.top > 0 && bounds.top < s.top && spans_x(s.top_from, s.top_to) {
            work.top = work.top.max(s.top.min(bounds.bottom));
        }
        if s.bottom > 0 && bounds.bottom > root.bottom - s.bottom && spans_x(s.bottom_from, s.bottom_to) {
            work.bottom = work.bottom.min((root.bottom - s.bottom).max(bounds.top));
        }
        if s.left > 0 && bounds.left < s.left && spans_y(s.left_from, s.left_to) {
            work.left = work.left.max(s.left.min(bounds.right));
        }
        if s.right > 0 && bounds.right > root.right - s.right && spans_y(s.right_from, s.right_to) {
            work.right = work.right.min((root.right - s.right).max(bounds.left));
        }
    }
    if work.right <= work.left || work.bottom <= work.top {
        bounds
    } else {
        work
    }
}

const DESKTOP_TTL: std::time::Duration = std::time::Duration::from_millis(400);

thread_local! {
    static DESKTOP: std::cell::RefCell<Option<(std::time::Instant, Desktop)>> =
        std::cell::RefCell::new(None);
}

/// 桌面状态入口：屏幕布局 + 面板占位 + 全屏窗口。
///
/// 岛体每秒采一次，这里再缓存 400 毫秒——同一帧里多处查询（定位、
/// 全屏判定、缩放）共用一次往返，而不是各建一条 X 连接。
pub fn desktop(own: Window) -> Desktop {
    DESKTOP.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some((at, cached)) = cache.as_ref() {
            if at.elapsed() < DESKTOP_TTL {
                return cached.clone();
            }
        }
        let fresh = X11::connect().map(|x11| x11.desktop(own)).unwrap_or_default();
        *cache = Some((std::time::Instant::now(), fresh.clone()));
        fresh
    })
}

/// 显示器插拔后立刻重读，不等缓存过期。
pub fn invalidate() {
    DESKTOP.with(|cache| *cache.borrow_mut() = None);
}

/// 绑定到某个顶层窗口的会话：负责把交互区域写进 ShapeInput。
pub struct Surface {
    x11: X11,
    win: Window,
    /// 当前生效的像素矩形；与上一帧相同就不再发请求。
    applied: Option<Vec<Rectangle>>,
    /// SHAPE 扩展是否可用（不可用时静默退化为「整窗可点」）。
    usable: bool,
}

impl Surface {
    pub fn attach(window: u32) -> Option<Self> {
        let x11 = X11::connect()?;
        let usable = x11
            .conn
            .extension_information(shape::X11_EXTENSION_NAME)
            .ok()
            .flatten()
            .is_some();
        Some(Self { x11, win: Window::from(window), applied: None, usable })
    }

    /// 写入交互区域。`rects` 为空即整窗穿透（岛隐藏或极简细条）。
    pub fn set_input(&mut self, rects: &[Rectangle]) {
        if !self.usable || self.applied.as_deref().is_some_and(|applied| same(applied, rects)) {
            return;
        }
        let request = shape::rectangles(
            &self.x11.conn,
            SO::SET,
            SK::INPUT,
            ClipOrdering::UNSORTED,
            self.win,
            0,
            0,
            rects,
        );
        if request.is_ok() && self.x11.conn.flush().is_ok() {
            self.applied = Some(rects.to_vec());
        } else {
            // 请求失败（窗口刚销毁、连接断开）就不要反复重试。
            self.usable = false;
        }
    }

    pub fn pointer(&self) -> Option<(i32, i32)> {
        self.x11.pointer()
    }

    /// 自己的顶层窗口号：全屏检测要把它从 `_NET_CLIENT_LIST` 里排除掉。
    pub fn window(&self) -> Window {
        self.win
    }

    pub fn origin(&self) -> Option<(i32, i32)> {
        self.x11.origin(self.win)
    }

    pub fn locks(&self) -> Option<(bool, bool, bool)> {
        self.x11.locks()
    }

    /// 让窗口常驻最上层。
    ///
    /// winit 在窗口**映射之前**就发出了 `_NET_WM_STATE_ABOVE` 的客户端消息，
    /// dde-kwin 此时还没接管这个窗口，消息被丢弃，属性上是空的——结果岛仔会被
    /// 普通窗口盖住（连点击都收不到）。这里直接写属性（WM 管理时能读到），
    /// 再补一条客户端消息让已经在管的 WM 重新抬升，最后显式 raise 一次。
    ///
    /// 返回是否真的改动了属性，供调用方决定要不要重复调用。
    pub fn stay_above(&mut self) -> Option<bool> {
        let above = self.atom("_NET_WM_STATE_ABOVE")?;
        let state = self.atom("_NET_WM_STATE")?;
        let current = self
            .x11
            .conn
            .get_property(false, self.win, state, AtomEnum::ATOM, 0, 64)
            .ok()?
            .reply()
            .ok()?;
        let mut atoms: Vec<u32> = current
            .value32()
            .map(|values| values.collect())
            .unwrap_or_default();
        let changed = !atoms.contains(&above);
        if changed {
            atoms.push(above);
            let raw: Vec<u8> = atoms.iter().flat_map(|v| v.to_ne_bytes()).collect();
            xproto::change_property(
                &self.x11.conn,
                PropMode::REPLACE,
                self.win,
                state,
                AtomEnum::ATOM,
                32,
                atoms.len() as u32,
                &raw,
            )
            .ok()?;
        }
        // 1 = _NET_WM_STATE_ADD；source 位标记为用户操作发起的请求。
        let event = ClientMessageEvent::new(32, self.win, state, [1, above, 0, 1, 0]);
        self.x11
            .conn
            .send_event(
                false,
                self.x11.root,
                EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                event,
            )
            .ok()?;
        xproto::configure_window(
            &self.x11.conn,
            self.win,
            &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE),
        )
        .ok()?;
        self.x11.conn.flush().ok()?;
        Some(changed)
    }

    fn atom(&self, name: &str) -> Option<Atom> {
        self.x11.atom(name)
    }
}

/// xproto 的 `Rectangle` 不带 `PartialEq`（协议结构体统一如此），比较只能逐字段。
fn same(a: &[Rectangle], b: &[Rectangle]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(a, b)| a.x == b.x && a.y == b.y && a.width == b.width && a.height == b.height)
}

/// 把 egui 的点坐标矩形换算成 X11 的像素矩形，并按窗口范围裁剪。
///
/// 入参是 `(left, top, width, height)`：与 `main.rs` 里 `hit`/`notice_hit` 的表示一致，
/// 这样调用处不必关心像素对齐；越界、反向、零面积的矩形直接丢弃，交给 SHAPE 的
/// 列表就必须是「合法的非空矩形」，否则整份区域会被判为无效。
pub fn pixel_rects(areas: &[(f32, f32, f32, f32)], ppp: f32, size: (f32, f32)) -> Vec<Rectangle> {
    let ppp = if ppp.is_finite() && ppp > 0.0 { ppp } else { 1.0 };
    let max_x = (size.0 * ppp).round() as i32;
    let max_y = (size.1 * ppp).round() as i32;
    let px = |v: f32| if v.is_finite() { v.round() as i32 } else { 0 };
    let mut out: Vec<Rectangle> = Vec::with_capacity(areas.len());
    for &(left, top, width, height) in areas {
        if !(width > 0.0 && height > 0.0) {
            continue;
        }
        let x = px(left * ppp).clamp(0, max_x);
        let y = px(top * ppp).clamp(0, max_y);
        let right = px((left + width) * ppp).clamp(0, max_x);
        let bottom = px((top + height) * ppp).clamp(0, max_y);
        if right <= x || bottom <= y {
            continue;
        }
        let rect = Rectangle {
            x: x as i16,
            y: y as i16,
            width: (right - x) as u16,
            height: (bottom - y) as u16,
        };
        // 同一块区域常被 hit 与 notice 同时给出，重复项会让请求体积翻倍。
        if !out.iter().any(|seen| same(std::slice::from_ref(seen), std::slice::from_ref(&rect))) {
            out.push(rect);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `Rectangle` 没有 `PartialEq`，断言用四元组，读数也更直观。
    fn tuples(rects: &[Rectangle]) -> Vec<(i16, i16, u16, u16)> {
        rects.iter().map(|r| (r.x, r.y, r.width, r.height)).collect()
    }

    #[test]
    fn scales_points_to_physical_pixels() {
        // 1.5 倍缩放下，320×36 点的岛条是 480×54 像素。
        let rects = pixel_rects(&[(0.0, 0.0, 320.0, 36.0)], 1.5, (640.0, 402.0));
        assert_eq!(tuples(&rects), vec![(0, 0, 480, 54)]);
    }

    #[test]
    fn keeps_the_island_and_notice_apart() {
        let rects = pixel_rects(
            &[(160.0, 0.0, 320.0, 36.0), (400.0, 40.0, 200.0, 60.0)],
            1.0,
            (640.0, 402.0),
        );
        assert_eq!(tuples(&rects), vec![(160, 0, 320, 36), (400, 40, 200, 60)]);
    }

    #[test]
    fn clips_areas_that_leave_the_window() {
        // 通知浮层可能伸出画布，超出部分不能写进区域（X 会按窗口外坐标处理）。
        let rects = pixel_rects(&[(-10.0, 380.0, 200.0, 60.0)], 1.0, (640.0, 402.0));
        assert_eq!(tuples(&rects), vec![(0, 380, 190, 22)]);
    }

    #[test]
    fn drops_empty_and_inverted_areas() {
        let rects = pixel_rects(
            &[(0.0, 0.0, 0.0, 36.0), (10.0, 10.0, 5.0, -1.0), (2000.0, 0.0, 100.0, 36.0)],
            1.0,
            (640.0, 402.0),
        );
        assert!(rects.is_empty(), "零面积、负高度、完全出界都要丢弃：{rects:?}");
    }

    #[test]
    fn duplicate_areas_collapse_to_one_rectangle() {
        let area = (160.0, 0.0, 320.0, 36.0);
        let rects = pixel_rects(&[area, area], 1.0, (640.0, 402.0));
        assert_eq!(rects.len(), 1);
    }

    #[test]
    fn empty_input_means_whole_window_passes_clicks_through() {
        assert!(pixel_rects(&[], 1.0, (640.0, 402.0)).is_empty());
    }

    #[test]
    fn bad_scale_falls_back_to_one_to_one() {
        let rects = pixel_rects(&[(0.0, 0.0, 10.0, 10.0)], f32::NAN, (640.0, 402.0));
        assert_eq!(tuples(&rects), vec![(0, 0, 10, 10)]);
    }

    /// 真机往返：把区域写进一个探针窗口，再用 SHAPE.GetRectangles 读回来。
    /// 需要 X 服务器，默认不跑（`cargo test -- --ignored` 才执行）。
    #[test]
    #[ignore]
    fn input_region_round_trips_through_the_x_server() {
        use x11rb::protocol::xproto::{CreateWindowAux, EventMask, WindowClass};

        let mut surface = Surface::attach(0).expect("需要可用的 DISPLAY");
        let conn = &surface.x11.conn;
        let root = surface.x11.root;
        let win = conn.generate_id().unwrap();
        conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            win,
            root,
            0,
            0,
            640,
            402,
            0,
            WindowClass::INPUT_OUTPUT,
            x11rb::COPY_FROM_PARENT,
            &CreateWindowAux::new().event_mask(EventMask::EXPOSURE),
        )
        .unwrap();
        conn.flush().unwrap();
        surface.win = win;

        let read = |surface: &Surface| -> Vec<(i16, i16, u16, u16)> {
            let reply = shape::get_rectangles(&surface.x11.conn, win, SK::INPUT)
                .unwrap()
                .reply()
                .unwrap();
            tuples(&reply.rectangles)
        };

        surface.set_input(&pixel_rects(&[(160.0, 0.0, 320.0, 36.0)], 1.0, (640.0, 402.0)));
        assert_eq!(read(&surface), vec![(160, 0, 320, 36)], "写进去的区域要能原样读回");

        // 空区域 = 整窗穿透，这是「岛隐藏/极简细条」的状态。
        surface.set_input(&[]);
        assert!(read(&surface).is_empty(), "空区域应读回 0 个矩形");

        // 窗口销毁后不能因为残留连接而 panic。
        drop(surface);
    }

    /// 读一个真实窗口的输入区域（`DAOZAI_SHAPE_WINDOW=<id>`），给端到端取证用。
    #[test]
    #[ignore]
    fn reports_the_live_windows_input_region() {
        let Some(id) = std::env::var("DAOZAI_SHAPE_WINDOW").ok().and_then(|v| v.parse::<u32>().ok())
        else {
            panic!("需要 DAOZAI_SHAPE_WINDOW=<窗口 id>");
        };
        let surface = Surface::attach(id).expect("需要可用的 DISPLAY");
        let reply = shape::get_rectangles(&surface.x11.conn, surface.win, SK::INPUT)
            .unwrap()
            .reply()
            .unwrap();
        println!("窗口 {id} 的输入区域：{:?}", tuples(&reply.rectangles));
    }

    #[test]
    fn same_compares_geometry_field_by_field() {
        let a = Rectangle { x: 1, y: 2, width: 3, height: 4 };
        assert!(same(&[a], &[Rectangle { x: 1, y: 2, width: 3, height: 4 }]));
        assert!(!same(&[a], &[Rectangle { x: 1, y: 2, width: 3, height: 5 }]));
        assert!(!same(&[a], &[]));
    }

    /// 整屏 1920×1080，底部一条贯穿全宽的 48px dock。
    fn full_hd() -> Rect {
        Rect { left: 0, top: 0, right: 1920, bottom: 1080 }
    }

    fn bottom_dock(height: i32) -> Strut {
        Strut { bottom: height, bottom_from: 0, bottom_to: 1920, ..Default::default() }
    }

    #[test]
    fn bottom_dock_shrinks_the_work_area() {
        let work = apply_struts(full_hd(), &[bottom_dock(48)], full_hd());
        assert_eq!(work.bottom, 1032, "dock 占掉的高度要从工作区里扣掉");
        assert_eq!(work.top, 0);
    }

    #[test]
    fn top_panel_and_bottom_dock_accrue() {
        let top = Strut { top: 32, top_from: 0, top_to: 1920, ..Default::default() };
        let work = apply_struts(full_hd(), &[top, bottom_dock(48)], full_hd());
        assert_eq!((work.top, work.bottom), (32, 1032));
    }

    #[test]
    fn a_dock_on_another_output_leaves_this_one_alone() {
        // 副屏在主屏左边，它的 dock 只横跨 -1920..0。
        let root = Rect { left: -1920, top: 0, right: 1920, bottom: 1080 };
        let left_dock = Strut { bottom: 48, bottom_from: -1920, bottom_to: 0, ..Default::default() };
        assert_eq!(apply_struts(full_hd(), &[left_dock], root).bottom, 1080);
        let left = Rect { left: -1920, top: 0, right: 0, bottom: 1080 };
        assert_eq!(apply_struts(left, &[left_dock], root).bottom, 1032);
    }

    #[test]
    fn a_panel_taller_than_the_screen_falls_back_to_the_full_screen() {
        // 配置错乱时不能把工作区算成空矩形，否则岛体没有落脚点。
        let work = apply_struts(full_hd(), &[bottom_dock(2000)], full_hd());
        assert_eq!(work, full_hd());
    }

    #[test]
    fn rectangles_answer_the_basic_questions() {
        let rect = Rect { left: 10, top: 20, right: 30, bottom: 50 };
        assert_eq!((rect.width(), rect.height()), (20, 30));
        assert!(rect.contains((10, 20)));
        assert!(!rect.contains((30, 50)), "右下边界不算在里面");
    }

    /// 真机读数：屏幕划分、工作区、全屏窗口、系统缩放。`cargo test -- --ignored` 才跑。
    #[test]
    #[ignore = "需要 X 服务器，单独运行看真实桌面"]
    fn prints_the_live_desktop() {
        crate::x11_surface::invalidate();
        let desktop = super::desktop(0);
        println!("dpi={} fullscreen={:?}", desktop.dpi, desktop.fullscreen);
        for m in &desktop.monitors {
            println!(
                "{} ({}) bounds={:?} work={:?} primary={}",
                m.id, m.label, m.bounds, m.work, m.primary
            );
        }
        assert!(!desktop.monitors.is_empty(), "至少应认出一块屏幕");
    }
}
