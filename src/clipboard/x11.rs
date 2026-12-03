//! Linux 剪贴板记录：直接和 X11 选择区打交道。
//!
//! 为什么不用 xclip/xsel：deepin 默认不装，命令行工具还要额外起进程；
//! 这里用 x11rb 自己开一条连接、选 XFixes 的「选择区换主人」事件，
//! 有变化才去把 CLIPBOARD 里的文字取回来，没有轮询整块剪贴板。
//!
//! 与 Windows 的差别：
//! - Windows 有 `AddClipboardFormatListener` 推送；X11 只有 XFixes 的属主变更通知，
//!   内容仍要自己 `ConvertSelection` 去取；
//! - 「不要记进历史」的标记在 Windows 是剪贴板格式，这里没有对应物，
//!   改成进程内对「从历史里复制出去的那条」打标，避免旧条目被顶到最前；
//! - 大段内容会走 INCR 分块传输，收到空块才算结束，并受 `MAX_CHARS` 约束。

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::xfixes::{self, SelectionEvent, SelectionEventMask};
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ConnectionExt, CreateWindowAux, EventMask, SelectionNotifyEvent, Window,
    WindowClass,
};
use x11rb::protocol::Event;

use super::Shared;

/// 监听线程的停止开关：`Watcher` 一销毁就置位，线程最多再跑一个轮询周期。
#[derive(Default)]
pub struct Stop {
    requested: AtomicBool,
}

impl Stop {
    pub fn request(&self) {
        self.requested.store(true, Ordering::SeqCst);
    }
    fn stopped(&self) -> bool {
        self.requested.load(Ordering::SeqCst)
    }
}

struct Atoms {
    clipboard: Atom,
    utf8: Atom,
    string: Atom,
    text: Atom,
    incr: Atom,
    prop: Atom,
}

impl Atoms {
    fn new<C: ConnectionExt>(conn: &C) -> Option<Self> {
        let intern = |name: &str| -> Option<Atom> {
            Some(conn.intern_atom(false, name.as_bytes()).ok()?.reply().ok()?.atom)
        };
        Some(Self {
            clipboard: intern("CLIPBOARD")?,
            utf8: intern("UTF8_STRING")?,
            string: intern("STRING")?,
            text: intern("TEXT")?,
            incr: intern("INCR")?,
            prop: intern("DAOZAI_CLIPBOARD")?,
        })
    }
}

struct Watcher<'a> {
    conn: x11rb::rust_connection::RustConnection,
    win: Window,
    atoms: Atoms,
    shared: Shared,
    repaint: Box<dyn Fn() + Send>,
    stop: &'a Stop,
}

/// 把字节按目标类型解码；X11 的 STRING 是 Latin-1，不是 UTF-8。
/// 有些程序会给属性补一个结尾 NUL，去掉它，免得记录里带上不可见字符。
fn decode(kind: Atom, bytes: &[u8], atoms: &Atoms) -> Option<String> {
    let text = if kind == atoms.string {
        bytes.iter().map(|b| *b as char).collect::<String>()
    } else if kind == atoms.utf8 || kind == atoms.text {
        String::from_utf8_lossy(bytes).into_owned()
    } else {
        return None;
    };
    Some(text.trim_end_matches('\0').to_string())
}

impl Watcher<'_> {
    /// 把 CLIPBOARD 当前内容取回来。取不到（属主已退出、只提供图片等）就当没有变化。
    fn read(&mut self) -> Option<String> {
        for target in [self.atoms.utf8, self.atoms.string] {
            if let Some(text) = self.request(target) {
                return Some(text);
            }
        }
        None
    }

    fn request(&mut self, target: Atom) -> Option<String> {
        let prop = self.atoms.prop;
        self.conn
            .convert_selection(self.win, self.atoms.clipboard, target, prop, x11rb::CURRENT_TIME)
            .ok()?;
        self.conn.flush().ok()?;
        let deadline = Instant::now() + Duration::from_millis(600);
        while Instant::now() < deadline && !self.stop.stopped() {
            match self.conn.poll_for_event() {
                Ok(Some(Event::SelectionNotify(event))) if event.requestor == self.win => {
                    if event.property == x11rb::NONE {
                        // 属主拒绝了这个目标类型，换下一个再试。
                        self.conn.delete_property(self.win, prop).ok();
                        return None;
                    }
                    return self.take(prop, target);
                }
                Ok(Some(other)) => self.side_effect(other),
                Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                Err(_) => return None,
            }
        }
        None
    }

    /// 读属性；遇到 INCR 就循环取块，直到属主给出空块。
    fn take(&mut self, prop: Atom, target: Atom) -> Option<String> {
        let reply = self
            .conn
            .get_property(true, self.win, prop, AtomEnum::ANY, 0, u32::MAX / 4)
            .ok()?
            .reply()
            .ok()?;
        if reply.type_ == self.atoms.incr {
            return self.take_incr(prop, target);
        }
        if reply.format == 0 || reply.value.is_empty() {
            return None;
        }
        decode(target, &reply.value, &self.atoms)
    }

    /// INCR：属主先写一块、我们读走（delete=true 即确认），它再写下一块，空块表示结束。
    fn take_incr(&mut self, prop: Atom, target: Atom) -> Option<String> {
        let mut chunks = Vec::new();
        for _ in 0..1024 {
            if !self.wait_property(prop) {
                break;
            }
            let reply = self
                .conn
                .get_property(true, self.win, prop, AtomEnum::ANY, 0, u32::MAX / 4)
                .ok()?
                .reply()
                .ok()?;
            if reply.format == 0 || reply.value.is_empty() {
                break;
            }
            chunks.extend_from_slice(&reply.value);
            if chunks.len() > super::MAX_CHARS * 4 {
                // 超长内容本来就不会进历史，别把整段内容读进内存。
                return None;
            }
        }
        if chunks.is_empty() {
            return None;
        }
        decode(target, &chunks, &self.atoms)
    }

    fn wait_property(&mut self, prop: Atom) -> bool {
        let deadline = Instant::now() + Duration::from_millis(400);
        while Instant::now() < deadline {
            match self.conn.poll_for_event() {
                Ok(Some(Event::PropertyNotify(event))) if event.atom == prop => return true,
                Ok(Some(other)) => self.side_effect(other),
                Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                Err(_) => return false,
            }
        }
        false
    }

    /// 等待期间照样要处理别的事件，尤其是别的程序来要数据或我们丢了属主。
    fn side_effect(&mut self, event: Event) {
        match event {
            Event::XfixesSelectionNotify(notify) => {
                // 等待自己这次读取的过程中又换了属主：留给主循环下一轮处理。
                let _ = (notify.owner, notify.selection);
            }
            Event::SelectionRequest(request) => {
                // 我们不持有选择区，明确回「拿不到」，免得对方一直等。
                let notify = SelectionNotifyEvent {
                    response_type: x11rb::protocol::xproto::SELECTION_NOTIFY_EVENT,
                    sequence: 0,
                    time: request.time,
                    requestor: request.requestor,
                    selection: request.selection,
                    target: request.target,
                    property: x11rb::NONE,
                };
                let _ = self.conn.send_event(
                    false,
                    request.requestor,
                    EventMask::NO_EVENT,
                    notify,
                );
                let _ = self.conn.flush();
            }
            _ => {}
        }
    }
}

/// 监听线程主体。连接或扩展不可用时静默返回：剪贴板页只是没有新记录，不影响其他功能。
pub fn run(shared: Shared, repaint: Box<dyn Fn() + Send>, stop: &Stop) {
    let Ok((conn, screen)) = x11rb::connect(None) else { return };
    let root = conn.setup().roots[screen].root;
    // XFixes 是 Xorg 的标准扩展，缺失说明不是正常的桌面会话。
    if xfixes::query_version(&conn, 5, 0).is_err() {
        return;
    }
    let Ok(win) = conn.generate_id() else { return };
    let aux = CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE);
    if conn
        .create_window(
            x11rb::COPY_DEPTH_FROM_PARENT as u8,
            win,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            x11rb::COPY_FROM_PARENT as u32,
            &aux,
        )
        .is_err()
    {
        return;
    }
    let Some(atoms) = Atoms::new(&conn) else { return };
    // 只关心「换属主」：内容变没变由后续 ConvertSelection 决定。
    if xfixes::select_selection_input(
        &conn,
        root,
        atoms.clipboard,
        SelectionEventMask::SET_SELECTION_OWNER,
    )
    .is_err()
    {
        return;
    }
    let _ = conn.flush();

    let mut watcher = Watcher { conn, win, atoms, shared, repaint, stop };
    while !stop.stopped() {
        let mut changed = false;
        while let Ok(Some(event)) = watcher.conn.poll_for_event() {
            match event {
                Event::XfixesSelectionNotify(notify) => {
                    if notify.selection == watcher.atoms.clipboard
                        && notify.owner != x11rb::NONE
                        && notify.owner != watcher.win
                        && notify.subtype == SelectionEvent::SET_SELECTION_OWNER
                    {
                        changed = true;
                    }
                }
                other => watcher.side_effect(other),
            }
        }
        if changed {
            if let Some(text) = watcher.read() {
                // 从历史里复制出去的内容不再插一条，和 Windows 的自定义格式同一个语义。
                let from_history = super::take_self_copy(&text);
                if watcher.shared.record_update(&text, from_history) {
                    (watcher.repaint)();
                }
            }
        }
        std::thread::sleep(Duration::from_millis(60));
    }
    let _ = watcher.conn.destroy_window(watcher.win);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 只用原子编号就能测解码，不需要真的连 X。
    fn atoms() -> Atoms {
        Atoms { clipboard: 1, utf8: 2, string: 3, text: 4, incr: 5, prop: 7 }
    }

    #[test]
    fn utf8_decodes_and_strips_the_trailing_nul() {
        let atoms = atoms();
        assert_eq!(decode(atoms.utf8, "岛仔剪贴板\0".as_bytes(), &atoms).as_deref(), Some("岛仔剪贴板"));
        assert_eq!(decode(atoms.text, "line\nnext".as_bytes(), &atoms).as_deref(), Some("line\nnext"));
    }

    #[test]
    fn string_target_is_latin1_not_utf8() {
        let atoms = atoms();
        // 0xE9 在 Latin-1 里是 é，按 UTF-8 解会变成替换字符。
        assert_eq!(decode(atoms.string, &[0xE9, 0x41], &atoms).as_deref(), Some("éA"));
    }

    #[test]
    fn unsupported_targets_are_rejected() {
        let atoms = atoms();
        // INCR 只是传输标记，不是可显示的内容类型。
        assert_eq!(decode(atoms.incr, b"x", &atoms), None);
    }
}
