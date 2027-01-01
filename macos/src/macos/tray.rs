//! macOS 的菜单栏图标（对应 Windows 的托盘）。

use std::cell::RefCell;
use std::sync::mpsc::{self, Receiver, Sender};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, Sel};
use objc2::{declare_class, msg_send, msg_send_id, mutability, sel, ClassType, DeclaredClass};
use objc2_app_kit::{NSMenu, NSMenuItem, NSStatusBar, NSStatusItem, NSVariableStatusItemLength};
use objc2_foundation::{MainThreadMarker, NSString};

use crate::model::AutostartState;

/// 菜单项的标识；菜单顺序固定，文案跟随界面语言。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    OpenSettings,
    OpenAbout,
    OpenCalendar,
    TogglePet,
    ToggleMinimal,
    SetAutostart(bool),
    Quit,
}

/// 菜单里随状态变化的两项。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub pet: bool,
    pub minimal: bool,
    pub autostart: bool,
}

const TAG_SETTINGS: isize = 1;
const TAG_CALENDAR: isize = 2;
const TAG_PET: isize = 3;
const TAG_MINIMAL: isize = 4;
const TAG_AUTOSTART: isize = 5;
const TAG_ABOUT: isize = 6;
const TAG_QUIT: isize = 7;

thread_local! {
    /// 菜单回调只往这里发事件，由外壳每帧取走。
    static EVENTS: RefCell<Option<Sender<Event>>> = const { RefCell::new(None) };
}

fn send(event: Event) {
    EVENTS.with(|events| {
        if let Some(tx) = events.borrow().as_ref() {
            let _ = tx.send(event);
        }
    });
}

declare_class!(
    pub struct MenuTarget;

    unsafe impl ClassType for MenuTarget {
        type Super = NSObject;
        type Mutability = mutability::InteriorMutable;
        const NAME: &'static str = "DaozaiMenuTarget";
    }

    impl DeclaredClass for MenuTarget {}

    unsafe impl MenuTarget {
        #[method(onMenuItem:)]
        fn on_menu_item(&self, sender: Option<&AnyObject>) {
            let Some(sender) = sender else { return };
            let tag: isize = unsafe { msg_send![sender, tag] };
            match tag {
                TAG_SETTINGS => send(Event::OpenSettings),
                TAG_CALENDAR => send(Event::OpenCalendar),
                TAG_PET => send(Event::TogglePet),
                TAG_MINIMAL => send(Event::ToggleMinimal),
                TAG_AUTOSTART => {
                    let on = AUTOSTART.with(|state| !state.get());
                    send(Event::SetAutostart(on));
                }
                TAG_ABOUT => send(Event::OpenAbout),
                TAG_QUIT => send(Event::Quit),
                _ => {}
            }
        }
    }

    unsafe impl NSObjectProtocol for MenuTarget {}
);

thread_local! {
    static AUTOSTART: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn mtm() -> MainThreadMarker {
    // SAFETY: 菜单栏只在主线程（eframe 的 update）里创建和更新。
    unsafe { MainThreadMarker::new_unchecked() }
}

fn action_sel() -> Sel {
    sel!(onMenuItem:)
}

/// 菜单栏图标。
pub struct Tray {
    item: Retained<NSStatusItem>,
    menu: Retained<NSMenu>,
    target: Retained<MenuTarget>,
    items: Vec<(isize, Retained<NSMenuItem>)>,
    events: Receiver<Event>,
}

impl Tray {
    /// 在菜单栏右侧放一个图标，并建好菜单。
    pub fn start(state: State) -> Option<Self> {
        let mtm = mtm();
        let (tx, events) = mpsc::channel();
        EVENTS.with(|slot| *slot.borrow_mut() = Some(tx));
        AUTOSTART.with(|value| value.set(state.autostart));

        // SAFETY: 状态栏与菜单只在主线程使用；`statusItemWithLength` 返回的条目由我们持有。
        unsafe {
            let bar = NSStatusBar::systemStatusBar();
            let item = bar.statusItemWithLength(NSVariableStatusItemLength);
            let target: Retained<MenuTarget> = msg_send_id![mtm.alloc(), init];
            let menu = NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str("岛仔"));
            let mut items = Vec::new();

            let mut add = |tag: isize, title: &str, state: Option<bool>| {
                let entry = NSMenuItem::initWithTitle_action_keyEquivalent(
                    mtm.alloc(),
                    &NSString::from_str(title),
                    Some(action_sel()),
                    &NSString::from_str(""),
                );
                entry.setTarget(Some(target.as_ref()));
                entry.setTag(tag);
                if let Some(on) = state {
                    entry.setState(if on { 1 } else { 0 });
                }
                menu.addItem(&entry);
                items.push((tag, entry));
            };

            add(TAG_SETTINGS, crate::tr!("设置…", "Settings…"), None);
            add(TAG_CALENDAR, crate::tr!("日程", "Calendar"), None);
            menu.addItem(&NSMenuItem::separatorItem(mtm));
            add(TAG_PET, crate::tr!("吉祥物", "Mascot"), Some(state.pet));
            add(TAG_MINIMAL, crate::tr!("极简刘海", "Minimal notch"), Some(state.minimal));
            add(TAG_AUTOSTART, crate::tr!("开机启动", "Launch at login"), Some(state.autostart));
            menu.addItem(&NSMenuItem::separatorItem(mtm));
            add(TAG_ABOUT, crate::tr!("关于岛仔", "About Daozai"), None);
            add(TAG_QUIT, crate::tr!("退出", "Quit"), None);

            item.setMenu(Some(&menu));
            if let Some(button) = item.button(mtm) {
                button.setTitle(&NSString::from_str("岛"));
            }
            Some(Self { item, menu, target, items, events })
        }
    }

    /// 取走用户点过的菜单项。
    pub fn poll(&self) -> Vec<Event> {
        let mut out = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            out.push(event);
        }
        out
    }

    /// 把菜单里的勾选状态同步成当前设置。
    pub fn sync(&self, state: State) {
        AUTOSTART.with(|value| value.set(state.autostart));
        for (tag, item) in &self.items {
            let on = match *tag {
                TAG_PET => Some(state.pet),
                TAG_MINIMAL => Some(state.minimal),
                TAG_AUTOSTART => Some(state.autostart),
                _ => None,
            };
            if let Some(on) = on {
                // SAFETY: 菜单项由 `self.items` 持有。
                unsafe { item.setState(if on { 1 } else { 0 }) };
            }
        }
    }

    /// 显示或隐藏菜单栏图标。
    pub fn set_visible(&self, visible: bool) {
        // SAFETY: 状态栏条目由 `self.item` 持有。
        unsafe { self.item.setVisible(visible) };
    }

    /// 保留字段：菜单与回调目标需与状态栏条目同寿命。
    #[allow(dead_code)]
    pub fn keep_alive(&self) -> (&NSMenu, &MenuTarget) {
        (&self.menu, &self.target)
    }
}

// ---------------------------------------------------------------- 开机启动

/// 登录项 plist 的路径。
fn launch_agent_path() -> std::path::PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    std::path::PathBuf::from(home)
        .join("Library/LaunchAgents")
        .join("com.renly.daozai.plist")
}

pub fn autostart_status() -> AutostartState {
    if launch_agent_path().exists() {
        AutostartState::On
    } else {
        AutostartState::Off
    }
}

/// 写入或删除登录项。应用装在 `/Applications/岛仔.app` 时直接指向它，否则指向当前可执行文件。
pub fn set_autostart(on: bool) -> Result<(), String> {
    let path = launch_agent_path();
    if !on {
        return match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.to_string()),
        };
    }
    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    // 打包后从 `.app/Contents/MacOS/daozai` 启动，登录项指回同一个可执行文件。
    let program = exe.to_string_lossy().replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let plist = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n<dict>\n\
         \t<key>Label</key>\n\t<string>com.renly.daozai</string>\n\
         \t<key>ProgramArguments</key>\n\t<array>\n\t\t<string>{program}</string>\n\t</array>\n\
         \t<key>RunAtLoad</key>\n\t<true/>\n\
         \t<key>KeepAlive</key>\n\t<false/>\n\
         </dict>\n</plist>\n"
    );
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    std::fs::write(&path, plist).map_err(|error| error.to_string())
}
