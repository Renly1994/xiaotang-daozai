//! Linux 托盘：StatusNotifierItem + DBusMenu。
//!
//! 平台选型：
//! - deepin / KDE / GNOME(AppIndicator) 都走 `org.kde.StatusNotifierWatcher` 这套协议，
//!   它要求进程在总线上**导出对象**并接收方法调用，`gdbus` 这类命令做不到，所以这里引 zbus；
//! - 菜单用 `com.canonical.dbusmenu`，勾选态由 `sync()` 刷新后发 `LayoutUpdated`；
//! - 单实例复用了同一个总线连接：抢占 `org.daozai.Island` 这个名字，
//!   抢不到就说明已有实例，再由 `Activate` 方法把窗口叫出来，不需要额外的锁文件。
//!
//! 和 Windows 的差异：
//! - Windows 左右键都弹原生菜单；Linux 左键交给宿主唤出岛仔，右键菜单由宿主按 dbusmenu 绘制；
//! - 开机启动从注册表换成 `~/.config/autostart/daozai.desktop`；
//! - 通知气泡不存在，`notify` 由系统通知中心接管（main.rs 里已有 notify-send 通路）。

use std::collections::HashMap;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Mutex, OnceLock};

use zbus::blocking::Connection;
use zbus::interface;
use zbus::zvariant::{Array, Dict, ObjectPath, OwnedValue, StructureBuilder, Value};

use crate::model::AutostartState;

/// 单实例用的名字，同时也是宿主查找托盘图标时使用的服务名。
const BUS_NAME: &str = "org.daozai.Island";
const ITEM_PATH: &str = "/StatusNotifierItem";
const MENU_PATH: &str = "/MenuBar";
const CONTROL_PATH: &str = "/Island";
const CONTROL_IFACE: &str = "org.daozai.Island";
const WATCHER_NAME: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const WATCHER_IFACE: &str = "org.kde.StatusNotifierWatcher";
const MENU_IFACE: &str = "com.canonical.dbusmenu";

const ID_AUTOSTART: i32 = 1;
const ID_MASCOT: i32 = 2;
const ID_MINIMAL: i32 = 3;
const ID_SEPARATOR: i32 = 4;
const ID_SETTINGS: i32 = 5;
const ID_ABOUT: i32 = 6;
const ID_QUIT: i32 = 7;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub pet: bool,
    pub minimal: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    TogglePet,
    OpenSettings,
    OpenCalendar,
    ToggleMinimal,
    SetAutostart(bool),
}

/// 菜单里的勾选态。`sync()` 每次变化都递增 `revision`，宿主据此重新拉取布局。
struct MenuState {
    pet: bool,
    minimal: bool,
    revision: u32,
}

/// 事件通道只有一条：界面线程轮询 `poll()`，托盘侧（菜单、宿主调用）往里投递。
static SENDER: OnceLock<Sender<Event>> = OnceLock::new();
static RECEIVER: OnceLock<Mutex<Option<Receiver<Event>>>> = OnceLock::new();

fn sender() -> Sender<Event> {
    SENDER
        .get_or_init(|| {
            let (tx, rx) = channel();
            if let Ok(mut slot) = RECEIVER.get_or_init(|| Mutex::new(None)).lock() {
                *slot = Some(rx);
            }
            tx
        })
        .clone()
}

/// 界面线程的唤醒器。egui 平时按秒级节拍重绘，托盘菜单点一下要等下一拍才生效，
/// 手感很差；这里在投递事件的同时主动请求一帧。Windows 靠窗口消息天然有这效果。
static WAKE: OnceLock<Mutex<Option<Box<dyn Fn() + Send>>>> = OnceLock::new();

pub fn set_wake(callback: impl Fn() + Send + 'static) {
    if let Ok(mut slot) = WAKE.get_or_init(|| Mutex::new(None)).lock() {
        *slot = Some(Box::new(callback));
    }
}

fn wake() {
    let slot = WAKE.get_or_init(|| Mutex::new(None));
    let Ok(guard) = slot.lock() else { return };
    if let Some(callback) = guard.as_ref() {
        callback();
    }
}

/// 取走接收端；`Tray` 没启动过时返回一条永远不会来事件的空通道。
fn take_receiver() -> Receiver<Event> {
    sender();
    let taken = RECEIVER.get().and_then(|slot| slot.lock().ok().and_then(|mut slot| slot.take()));
    taken.unwrap_or_else(|| {
        let (tx, rx) = channel();
        std::mem::forget(tx);
        rx
    })
}

/// 会话总线连接：抢到 `org.daozai.Island` 才算第一个实例。
static CONNECTION: OnceLock<Option<Connection>> = OnceLock::new();

fn connection() -> Option<&'static Connection> {
    CONNECTION
        .get_or_init(|| {
            let builder = zbus::blocking::connection::Builder::session().ok()?;
            // 名字被占用时会在这里失败，正好当作单实例判断。
            let builder = builder.name(BUS_NAME).ok()?;
            builder.build().ok()
        })
        .as_ref()
}

/// 抢单实例名；第二次启动会返回 false。
///
/// 注意「没有总线」和「名字被占」必须区分开：没有会话总线的机器上
/// 不能因为抢不到名字就判定已有实例，否则岛仔根本起不来（只是没有托盘）。
pub fn single_instance() -> bool {
    if connection().is_some() {
        return true;
    }
    if !session_bus_available() {
        return true;
    }
    !instance_alive()
}

fn session_bus_available() -> bool {
    Connection::session().is_ok()
}

/// 名字没抢到说明有进程占着，但占着不代表它还活着（可能是卡死的旧进程）。
fn instance_alive() -> bool {
    let Ok(conn) = Connection::session() else { return false };
    let Ok(proxy) = zbus::blocking::Proxy::new(&conn, BUS_NAME, CONTROL_PATH, CONTROL_IFACE) else {
        return false;
    };
    proxy.call::<_, _, bool>("Ping", &()).unwrap_or(false)
}

/// 把已有实例的窗口叫出来。宿主可能还在注册对象，给一小段重试窗口。
pub fn activate_existing(calendar: bool) -> bool {
    for _ in 0..15 {
        let attempt = (|| {
            let conn = Connection::session().ok()?;
            let proxy =
                zbus::blocking::Proxy::new(&conn, BUS_NAME, CONTROL_PATH, CONTROL_IFACE).ok()?;
            proxy.call::<_, _, ()>("Activate", &(calendar,)).ok()
        })();
        if attempt.is_some() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    false
}

// ---------------------------------------------------------------- 界面接口

/// 单实例唤醒入口：第二个进程调它，本进程投递事件给界面线程。
struct Control {
    tx: Mutex<Sender<Event>>,
}

#[interface(name = "org.daozai.Island")]
impl Control {
    fn activate(&self, calendar: bool) {
        if let Ok(tx) = self.tx.lock() {
            let _ = tx.send(if calendar { Event::OpenCalendar } else { Event::OpenSettings });
        }
        wake();
    }

    /// 供外部探活，避免宿主把僵尸进程当成可用实例。
    fn ping(&self) -> bool {
        true
    }
}

/// StatusNotifierItem：图标、标题与左键行为。
struct SniItem {
    tx: Mutex<Sender<Event>>,
    title: String,
    tooltip: String,
    icon: Vec<(i32, i32, Vec<u8>)>,
}

impl SniItem {
    fn send(&self, event: Event) {
        if let Ok(tx) = self.tx.lock() {
            let _ = tx.send(event);
        }
    }
}

#[interface(name = "org.kde.StatusNotifierItem")]
impl SniItem {
    #[zbus(property)]
    fn category(&self) -> &str {
        "ApplicationStatus"
    }

    #[zbus(property)]
    fn id(&self) -> &str {
        "daozai"
    }

    #[zbus(property)]
    fn title(&self) -> &str {
        self.title.as_str()
    }

    #[zbus(property)]
    fn status(&self) -> &str {
        "Active"
    }

    #[zbus(property)]
    fn window_id(&self) -> i32 {
        0
    }

    #[zbus(property)]
    fn icon_name(&self) -> &str {
        ""
    }

    #[zbus(property)]
    fn icon_pixmap(&self) -> Vec<(i32, i32, Vec<u8>)> {
        self.icon.clone()
    }

    #[zbus(property, name = "OverlayIconName")]
    fn overlay_icon_name(&self) -> &str {
        ""
    }

    #[zbus(property, name = "AttentionIconName")]
    fn attention_icon_name(&self) -> &str {
        ""
    }

    #[zbus(property, name = "AttentionIconPixmap")]
    fn attention_icon_pixmap(&self) -> Vec<(i32, i32, Vec<u8>)> {
        Vec::new()
    }

    #[zbus(property, name = "AttentionMovieName")]
    fn attention_movie_name(&self) -> &str {
        ""
    }

    #[zbus(property, name = "ToolTip")]
    fn tooltip(&self) -> (String, Vec<(i32, i32, Vec<u8>)>, String, String) {
        (String::new(), self.icon.clone(), self.title.clone(), self.tooltip.clone())
    }

    #[zbus(property, name = "ItemIsMenu")]
    fn item_is_menu(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn menu(&self) -> zbus::zvariant::OwnedObjectPath {
        ObjectPath::try_from(MENU_PATH)
            .expect("菜单路径是常量，必然合法")
            .into()
    }

    /// 左键：和 Windows 上「再次启动岛仔」一样，打开设置面板。
    fn activate(&self, _x: i32, _y: i32) {
        self.send(Event::OpenSettings);
    }

    /// 中键：直接翻日历。
    fn secondary_activate(&self, _x: i32, _y: i32) {
        self.send(Event::OpenCalendar);
    }

    fn context_menu(&self, _x: i32, _y: i32) {}

    fn scroll(&self, _delta: i32, _orientation: &str) {}
}

// ---------------------------------------------------------------- 菜单

/// dbusmenu 的布局节点：`(id, 属性, 子节点)`，签名 `(ia{sv}av)`。
type Layout = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);

fn v_str(text: &str) -> OwnedValue {
    OwnedValue::try_from(Value::from(text.to_string())).unwrap_or_else(|_| {
        OwnedValue::try_from(Value::from(String::new())).expect("空字符串总能转为可变值")
    })
}

fn v_bool(flag: bool) -> OwnedValue {
    OwnedValue::try_from(Value::from(flag)).expect("布尔总能转为可变值")
}

fn v_i32(number: i32) -> OwnedValue {
    OwnedValue::try_from(Value::from(number)).expect("整数总能转为可变值")
}

/// 菜单的一行。文案与勾选态在这里定，D-Bus 布局只是它的投影，
/// 这样「顺序、勾选、分隔线」可以直接拿数据来断言，不必解析变体。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    Item { id: i32, label: &'static str, toggle: Option<bool> },
    Separator { id: i32 },
}

impl Row {
    fn id(self) -> i32 {
        match self {
            Row::Item { id, .. } | Row::Separator { id } => id,
        }
    }
}

/// 与 Windows 托盘同一份顺序：三个勾选项、一条分隔线、设置、关于、退出。
fn rows(state: &MenuState) -> [Row; 7] {
    let autostart = autostart_status() == AutostartState::On;
    [
        Row::Item { id: ID_AUTOSTART, label: crate::tr!("开机启动", "Launch at startup"), toggle: Some(autostart) },
        Row::Item { id: ID_MASCOT, label: crate::tr!("吉祥物", "Mascot"), toggle: Some(state.pet) },
        Row::Item { id: ID_MINIMAL, label: crate::tr!("极简刘海", "Minimal notch"), toggle: Some(state.minimal) },
        Row::Separator { id: ID_SEPARATOR },
        Row::Item { id: ID_SETTINGS, label: crate::tr!("设置…", "Settings…"), toggle: None },
        Row::Item { id: ID_ABOUT, label: crate::tr!("关于岛仔", "About Daozai"), toggle: None },
        Row::Item { id: ID_QUIT, label: crate::tr!("退出", "Quit"), toggle: None },
    ]
}

fn props_of(row: Row) -> Layout {
    let mut props = HashMap::new();
    props.insert("visible".to_string(), v_bool(true));
    match row {
        Row::Item { id, label, toggle } => {
            props.insert("label".to_string(), v_str(label));
            props.insert("enabled".to_string(), v_bool(true));
            match toggle {
                Some(on) => {
                    props.insert("toggle-type".to_string(), v_str("checkmark"));
                    props.insert("toggle-state".to_string(), v_i32(if on { 1 } else { 0 }));
                }
                None => {
                    props.insert("toggle-type".to_string(), v_str(""));
                    props.insert("toggle-state".to_string(), v_i32(-1));
                }
            }
            (id, props, Vec::new())
        }
        Row::Separator { id } => {
            props.insert("type".to_string(), v_str("separator"));
            (id, props, Vec::new())
        }
    }
}

/// 子节点必须是 `v`（变体），否则宿主按 `av` 解析会整份布局作废。
fn variant_of(layout: Layout) -> OwnedValue {
    let (id, props, children) = layout;
    let structure = StructureBuilder::new()
        .append_field(Value::from(id))
        .append_field(Value::from(Dict::from(props)))
        .append_field(Value::from(Array::from(children)))
        .build();
    OwnedValue::try_from(Value::Structure(structure)).expect("布局节点总能转为变体")
}

fn build_layout(state: &MenuState) -> (u32, Layout) {
    let mut root = HashMap::new();
    root.insert("children-display".to_string(), v_str("submenu"));
    let children = rows(state).iter().map(|row| variant_of(props_of(*row))).collect();
    (state.revision, (0, root, children))
}

fn item_props(id: i32, state: &MenuState) -> Option<HashMap<String, OwnedValue>> {
    rows(state).iter().find(|row| row.id() == id).map(|row| props_of(*row).1)
}

struct Menu {
    state: std::sync::Arc<Mutex<MenuState>>,
    before_exit: Mutex<Box<dyn Fn() + Send>>,
}

impl Menu {
    fn state(&self) -> std::sync::MutexGuard<'_, MenuState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[interface(name = "com.canonical.dbusmenu")]
impl Menu {
    #[zbus(property)]
    fn version(&self) -> u32 {
        3
    }

    #[zbus(property)]
    fn status(&self) -> &str {
        "normal"
    }

    #[zbus(property, name = "TextDirection")]
    fn text_direction(&self) -> &str {
        "ltr"
    }

    #[zbus(property, name = "IconThemePath")]
    fn icon_theme_path(&self) -> Vec<String> {
        Vec::new()
    }

    fn get_layout(&self, parent_id: i32, _recursion: i32, _names: Vec<String>) -> (u32, Layout) {
        if parent_id != 0 {
            return (self.state().revision, (parent_id, HashMap::new(), Vec::new()));
        }
        build_layout(&self.state())
    }

    #[zbus(name = "GetGroupProperties")]
    fn get_group_properties(
        &self,
        ids: Vec<i32>,
        _names: Vec<String>,
    ) -> Vec<(i32, HashMap<String, OwnedValue>)> {
        let state = self.state();
        ids.into_iter().filter_map(|id| item_props(id, &state).map(|props| (id, props))).collect()
    }

    #[zbus(name = "GetProperty")]
    fn get_property(&self, id: i32, name: &str) -> OwnedValue {
        let state = self.state();
        item_props(id, &state)
            .and_then(|props| props.get(name).and_then(|value| value.try_clone().ok()))
            .unwrap_or_else(|| v_i32(0))
    }

    /// 宿主点菜单只发这一个方法，事件 id 只有 `clicked` 需要处理。
    #[zbus(name = "Event")]
    fn event(&self, id: i32, event_id: &str, _data: OwnedValue, _timestamp: u32) {
        if event_id != "clicked" {
            return;
        }
        match id {
            ID_AUTOSTART => send(Event::SetAutostart(autostart_status() != AutostartState::On)),
            ID_MASCOT => send(Event::TogglePet),
            ID_MINIMAL => send(Event::ToggleMinimal),
            ID_SETTINGS => send(Event::OpenSettings),
            ID_ABOUT => about(),
            ID_QUIT => {
                if let Ok(before) = self.before_exit.lock() {
                    before();
                }
                std::process::exit(0);
            }
            _ => {}
        }
    }

    #[zbus(name = "AboutToShow")]
    fn about_to_show(&self, _id: i32) -> bool {
        false
    }

    #[zbus(name = "EventGroup")]
    fn event_group(&self, _events: Vec<(i32, String, OwnedValue, u32)>) {}
}

fn send(event: Event) {
    let _ = sender().send(event);
    wake();
}

// ---------------------------------------------------------------- 托盘本体

pub struct Tray {
    events: Receiver<Event>,
    state: std::sync::Arc<Mutex<MenuState>>,
    conn: Connection,
}

impl Tray {
    pub fn start(state: State) -> Option<Self> {
        Self::start_with_exit(state, || {})
    }

    pub fn start_with_exit(state: State, before_exit: impl Fn() + Send + 'static) -> Option<Self> {
        let conn = connection()?.clone();
        let events = take_receiver();
        let tx = sender();
        let shared = std::sync::Arc::new(Mutex::new(MenuState {
            pet: state.pet,
            minimal: state.minimal,
            revision: 1,
        }));
        let title = crate::tr!("岛仔", "Daozai");
        let tooltip = crate::tr!("左键打开设置，右键看菜单", "Left-click for settings, right-click for the menu");
        let item = SniItem {
            tx: Mutex::new(tx.clone()),
            title: title.to_string(),
            tooltip: tooltip.to_string(),
            icon: tray_icon(),
        };
        let menu = Menu {
            state: shared.clone(),
            before_exit: Mutex::new(Box::new(before_exit)),
        };
        let control = Control { tx: Mutex::new(tx) };
        // 三个对象都要挂上去，缺一个宿主就只认半个托盘；`at` 返回 Err 视为托盘不可用。
        let registered = {
            let server = conn.object_server();
            server.at(ITEM_PATH, item).is_ok()
                && server.at(MENU_PATH, menu).is_ok()
                && server.at(CONTROL_PATH, control).is_ok()
        };
        if !registered {
            return None;
        }
        register_with_watcher(&conn);
        Some(Self { events, state: shared, conn })
    }

    pub fn poll(&self) -> Vec<Event> {
        self.events.try_iter().collect()
    }

    /// 勾选态变了才发信号，避免每帧都惊动宿主。
    pub fn sync(&self, state: State) {
        let mut shared = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if shared.pet == state.pet && shared.minimal == state.minimal {
            return;
        }
        shared.pet = state.pet;
        shared.minimal = state.minimal;
        shared.revision = shared.revision.wrapping_add(1);
        let revision = shared.revision;
        drop(shared);
        let _ = self.conn.emit_signal(None::<&str>, MENU_PATH, MENU_IFACE, "LayoutUpdated", &(revision, 0i32));
    }

    pub fn exit_process(&self) -> ! {
        std::process::exit(0)
    }
}

/// 图标按 ARGB32（大端）打包，SNI 协议要求的就是这个字节序。
fn tray_icon() -> Vec<(i32, i32, Vec<u8>)> {
    let icon = crate::theme::app_icon();
    let mut argb = Vec::with_capacity(icon.rgba.len());
    for px in icon.rgba.chunks_exact(4) {
        argb.extend_from_slice(&[px[3], px[0], px[1], px[2]]);
    }
    vec![(icon.width as i32, icon.height as i32, argb)]
}

/// 面板（dde-dock 之类）可能比岛仔起得晚，甚至中途重启：
/// 第一次没注册上就在短时间内重试，避免开机自启时托盘图标干脆不出现。
fn register_with_watcher(conn: &Connection) {
    if try_register(conn) {
        return;
    }
    let conn = conn.clone();
    let _ = std::thread::Builder::new().name("daozai-tray-register".into()).spawn(move || {
        for _ in 0..20 {
            std::thread::sleep(std::time::Duration::from_secs(2));
            if try_register(&conn) {
                return;
            }
        }
    });
}

fn try_register(conn: &Connection) -> bool {
    let Ok(proxy) = zbus::blocking::Proxy::new(conn, WATCHER_NAME, WATCHER_PATH, WATCHER_IFACE)
    else {
        return false;
    };
    proxy.call::<_, _, ()>("RegisterStatusNotifierItem", &(BUS_NAME,)).is_ok()
}

// ---------------------------------------------------------------- 开机启动

fn autostart_dir() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| std::path::PathBuf::from(home).join(".config")))
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    base.join("autostart")
}

pub fn autostart_file() -> std::path::PathBuf {
    autostart_dir().join("daozai.desktop")
}

/// `.desktop` 里的 Exec 与当前可执行文件一致才算真的启用了：
/// 换目录、换版本后旧条目会指向不存在的路径，这时应当显示成未启用。
fn exec_path(desktop: &str) -> Option<String> {
    for line in desktop.lines() {
        let Some(rest) = line.strip_prefix("Exec=") else { continue };
        let rest = rest.trim();
        let path = match rest.strip_prefix('"') {
            Some(quoted) => quoted.split('"').next().unwrap_or(quoted),
            None => rest.split_whitespace().next().unwrap_or(rest),
        };
        return Some(path.to_string());
    }
    None
}

pub fn autostart_status() -> AutostartState {
    status_at(&autostart_file())
}

pub fn set_autostart(on: bool) -> Result<(), String> {
    set_autostart_at(&autostart_file(), on)
}

fn status_at(path: &std::path::Path) -> AutostartState {
    let Ok(desktop) = std::fs::read_to_string(path) else {
        return AutostartState::Off;
    };
    match (exec_path(&desktop), std::env::current_exe().ok()) {
        (Some(registered), Some(exe)) if registered == exe.to_string_lossy() => AutostartState::On,
        _ => AutostartState::Off,
    }
}

fn set_autostart_at(path: &std::path::Path, on: bool) -> Result<(), String> {
    if !on {
        if path.exists() {
            std::fs::remove_file(path).map_err(|e| format!("删除开机启动失败：{e}"))?;
        }
        return Ok(());
    }
    let exe = std::env::current_exe().map_err(|e| format!("找不到程序路径：{e}"))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建 autostart 目录失败：{e}"))?;
    }
    std::fs::write(path, desktop_entry(&exe.to_string_lossy()))
        .map_err(|e| format!("写入开机启动失败：{e}"))
}

fn desktop_entry(exe: &str) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=岛仔\nName[en]=Daozai\nComment=桌面顶部信息岛\nExec=\"{exe}\"\nX-GNOME-Autostart-enabled=true\nTerminal=false\n"
    )
}

// ---------------------------------------------------------------- 系统集成

/// 健康提醒的提示音：优先 paplay，退到 canberra。
pub fn play_health_sound() {
    // Windows 直接从内存里播内嵌 WAV；Linux 的播放器只认文件，先把内嵌音频落到
    // 运行时目录（`$XDG_RUNTIME_DIR`，重启即清），再交给 paplay / pw-play。
    const WAV: &[u8] = include_bytes!("../../assets/health-reminder.wav");
    if let Some(path) = write_sound(WAV) {
        if spawn_player("paplay", &path) || spawn_player("pw-play", &path) {
            return;
        }
    }
    // 两者都没有时退回系统主题音，至少不会静默失败。
    const THEME: [&str; 3] = [
        "/usr/share/sounds/freedesktop/stereo/complete.oga",
        "/usr/share/sounds/freedesktop/stereo/bell.oga",
        "/usr/share/sounds/freedesktop/stereo/message.oga",
    ];
    for path in THEME {
        if std::path::Path::new(path).exists() && spawn_player("paplay", std::path::Path::new(path)) {
            return;
        }
    }
    let _ = std::process::Command::new("canberra-gtk-play")
        .args(["-i", "complete"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

/// 把内嵌音频写到运行时目录；内容没变就不重写，避免每次提醒都动磁盘。
fn write_sound(bytes: &[u8]) -> Option<std::path::PathBuf> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(std::path::PathBuf::from)
        .filter(|dir| dir.is_dir())
        .unwrap_or_else(std::env::temp_dir);
    let path = dir.join("daozai-health.wav");
    if !std::fs::read(&path).is_ok_and(|existing| existing == bytes) {
        std::fs::write(&path, bytes).ok()?;
    }
    Some(path)
}

fn spawn_player(program: &str, path: &std::path::Path) -> bool {
    std::process::Command::new(program)
        .arg(path)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .is_ok()
}

/// Windows 用 MessageBox，这里交给通知中心，至少不会阻塞托盘线程。
fn about() {
    let body = format!(
        "{} {}\n{}",
        crate::tr!("版本", "Version"),
        env!("CARGO_PKG_VERSION"),
        crate::tr!("桌面顶部的信息岛", "An information island for your desktop")
    );
    let _ = std::process::Command::new("notify-send")
        .args(["-a", "岛仔", "-i", "daozai", "岛仔", &body])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toggle_of(rows: &[Row], id: i32) -> Option<Option<bool>> {
        rows.iter().find(|row| row.id() == id).and_then(|row| match row {
            Row::Item { toggle, .. } => Some(*toggle),
            Row::Separator { .. } => None,
        })
    }

    #[test]
    fn menu_matches_the_windows_order_and_checkmarks() {
        let state = MenuState { pet: true, minimal: false, revision: 7 };
        let rows = rows(&state);
        assert_eq!(rows.len(), 7, "六项 + 一条分隔线");
        let labels: Vec<&str> = rows
            .iter()
            .filter_map(|row| match row {
                Row::Item { label, .. } => Some(*label),
                Row::Separator { .. } => None,
            })
            .collect();
        assert_eq!(labels, ["开机启动", "吉祥物", "极简刘海", "设置…", "关于岛仔", "退出"]);
        assert_eq!(rows[3], Row::Separator { id: ID_SEPARATOR });
        assert_eq!(toggle_of(&rows, ID_MASCOT), Some(Some(true)));
        assert_eq!(toggle_of(&rows, ID_MINIMAL), Some(Some(false)));
        assert_eq!(toggle_of(&rows, ID_SETTINGS), Some(None), "普通项不显示勾");
        assert!(matches!(toggle_of(&rows, ID_AUTOSTART), Some(Some(_))), "开机启动永远带勾选态");

        let (revision, layout) = build_layout(&state);
        assert_eq!(revision, 7);
        assert_eq!(layout.0, 0, "根节点 id 必须是 0");
        assert_eq!(layout.2.len(), 7);
        assert!(item_props(ID_QUIT, &state).is_some_and(|props| props.len() > 2), "退出项要有 label/visible 等属性");
        assert!(item_props(99, &state).is_none(), "未知 id 不返回属性");
    }

    #[test]
    fn layout_signature_is_the_one_hosts_expect() {
        use zbus::zvariant::Type;
        assert_eq!(<(u32, Layout)>::signature(), "(u(ia{sv}av))");
    }

    #[test]
    fn icon_is_argb32_network_order() {
        let icon = tray_icon();
        let (width, height, pixels) = &icon[0];
        assert_eq!(*width as usize * *height as usize * 4, pixels.len());
        let source = crate::theme::app_icon();
        assert_eq!(pixels[0], source.rgba[3], "首字节是 alpha");
        assert_eq!(pixels[1], source.rgba[0], "随后是红");
    }

    #[test]
    fn autostart_entry_quotes_the_executable_path() {
        let entry = desktop_entry("/opt/岛仔/daozai");
        assert!(entry.contains("Exec=\"/opt/岛仔/daozai\""), "含空格或中文时要带引号");
        assert_eq!(exec_path(&entry).as_deref(), Some("/opt/岛仔/daozai"));
        assert_eq!(exec_path("[Desktop Entry]\nType=Application\n"), None);
    }

    #[test]
    fn autostart_status_follows_the_file_and_the_executable() {
        let dir = std::env::temp_dir().join(format!("daozai-autostart-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("daozai.desktop");
        assert_eq!(status_at(&file), AutostartState::Off, "文件不存在时是关闭");
        set_autostart_at(&file, true).expect("应能写入");
        assert!(file.exists());
        assert_eq!(status_at(&file), AutostartState::On);
        // 指向别的程序时不算启用：换目录后旧条目会指向不存在的路径。
        std::fs::write(&file, desktop_entry("/usr/bin/other")).unwrap();
        assert_eq!(status_at(&file), AutostartState::Off);
        set_autostart_at(&file, false).expect("应能删除");
        assert!(!file.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
