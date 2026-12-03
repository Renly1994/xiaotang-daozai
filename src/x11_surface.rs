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
        self.x11.conn.intern_atom(false, name.as_bytes()).ok()?.reply().ok().map(|r| r.atom)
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
}
