//! 为插件注册用户授权并录制的 Windows 全局快捷键，触发后投递 `shortcut.triggered`。

use crate::model::KeyCombination;
use eframe::egui;
use std::cell::Cell;
use windows::{
    core::w,
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        UI::{
            Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_NOREPEAT},
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE, WM_HOTKEY},
        },
    },
};

pub(super) const DEFAULT: &str = "Ctrl+Alt+H";
const HOTKEY_ID: i32 = 1;

pub(super) fn valid(shortcut: &str) -> bool {
    KeyCombination::parse_island(shortcut.trim()).is_some()
}

fn keys(shortcut: &str) -> Option<(u32, u32)> {
    let shortcut = KeyCombination::parse_island(shortcut.trim())?;
    Some((u32::from(shortcut.modifiers), u32::from(shortcut.key)))
}

struct Messages {
    ctx: egui::Context,
    triggered: Cell<bool>,
    keys: u32,
}

unsafe extern "system" fn window_message(
    hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _id: usize, data: usize,
) -> LRESULT {
    if msg == WM_HOTKEY && wp.0 == HOTKEY_ID as usize {
        let messages = &*(data as *const Messages);
        if lp.0 as u32 == messages.keys {
            messages.triggered.set(true);
            messages.ctx.request_repaint_of(egui::ViewportId::ROOT);
        }
        return LRESULT(0);
    }
    DefSubclassProc(hwnd, msg, wp, lp)
}

struct Registration {
    hwnd: HWND,
    messages: Box<Messages>,
}

impl Registration {
    fn new(shortcut: &str, ctx: &egui::Context) -> Option<Self> {
        let (modifiers, vk) = keys(shortcut)?;
        let messages = Box::new(Messages {
            ctx: ctx.clone(),
            triggered: Cell::new(false),
            keys: (vk << 16) | modifiers,
        });
        // 消息窗口及其子类回调都运行在岛仔界面线程。
        unsafe {
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0), w!("STATIC"), w!(""), WINDOW_STYLE(0),
                0, 0, 0, 0, HWND_MESSAGE, None, None, None,
            ).ok()?;
            let registration = Self { hwnd, messages };
            if SetWindowSubclass(hwnd, Some(window_message), 1, (&*registration.messages as *const Messages) as usize).ok().is_err() {
                let _ = DestroyWindow(hwnd);
                return None;
            }
            if RegisterHotKey(hwnd, HOTKEY_ID, HOT_KEY_MODIFIERS(modifiers) | MOD_NOREPEAT, vk).is_err() {
                let _ = RemoveWindowSubclass(hwnd, Some(window_message), 1);
                let _ = DestroyWindow(hwnd);
                return None;
            }
            Some(registration)
        }
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        unsafe {
            let _ = UnregisterHotKey(self.hwnd, HOTKEY_ID);
            let _ = RemoveWindowSubclass(self.hwnd, Some(window_message), 1);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

#[derive(Default)]
pub(super) struct Session {
    desired: Option<(String, String)>,
    window: Option<Registration>,
}

impl Session {
    pub(super) fn conflicts(&self, id: &str, shortcut: &str) -> bool {
        self.desired.as_ref().is_some_and(|(owner, key)| owner == id && key == shortcut.trim()) && self.window.is_none()
    }

    pub(super) fn poll(
        &mut self, ctx: &egui::Context, desired: Option<(String, String)>,
    ) -> Option<(String, String)> {
        if self.desired != desired {
            self.window = None;
            self.window = desired.as_ref().and_then(|(_, key)| Registration::new(key, ctx));
            self.desired = desired;
        }
        let triggered = self.window.as_ref().is_some_and(|window| window.messages.triggered.replace(false));
        triggered.then(|| self.desired.clone()).flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_and_recorded_shortcuts_use_the_host_key_rules() {
        assert!(valid(DEFAULT));
        assert!(valid("Ctrl+Alt+H"));
        assert!(valid("Ctrl+Shift+F11"));
        assert!(!valid("H"));
        assert!(!valid("Ctrl+Alt+F12"));
        assert!(!valid("Ctrl+Alt+F4"));
    }

    #[test]
    fn hotkey_message_triggers_the_active_owner_once() {
        use windows::Win32::UI::WindowsAndMessaging::SendMessageW;
        let ctx = egui::Context::default();
        let mut session = Session::default();
        let key = "Ctrl+Alt+Shift+F8".to_owned();
        let desired = Some(("example.shortcut".to_owned(), key.clone()));
        assert_eq!(session.poll(&ctx, desired.clone()), None);
        assert!(!session.conflicts("example.shortcut", &key));
        let window = session.window.as_ref().expect("test shortcut should register");
        unsafe {
            SendMessageW(window.hwnd, WM_HOTKEY, WPARAM(HOTKEY_ID as usize), LPARAM(window.messages.keys as isize));
        }
        assert_eq!(session.poll(&ctx, desired.clone()), Some(("example.shortcut".to_owned(), key)));
        assert_eq!(session.poll(&ctx, desired), None);
        assert_eq!(session.poll(&ctx, None), None);
        assert!(session.window.is_none());
    }
}
