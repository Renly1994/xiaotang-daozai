//! 轮询 macOS 剪贴板的变更计数。仅在内容变化时读取文本。

use std::sync::mpsc;
use std::time::Duration;

use objc2::{rc::autoreleasepool, runtime::ProtocolObject};
use objc2_app_kit::{NSPasteboard, NSPasteboardItem, NSPasteboardTypeString};
use objc2_foundation::{NSArray, NSString};

use crate::clipboard::Shared;

const POLL: Duration = Duration::from_millis(400);
const HISTORY_COPY: &str = "com.renly.daozai.clipboard-history-copy";
const CONCEALED: &str = "org.nspasteboard.ConcealedType";
pub(super) const IGNORED_TYPES: [&str; 3] = [
    HISTORY_COPY,
    CONCEALED,
    "org.nspasteboard.TransientType",
];

/// 文本与来源标记一起写入，避免从历史复制后被监听器当作新内容置顶。
pub fn copy_history(text: &str) -> bool {
    // SAFETY: 界面只在用户点击复制时写入系统剪贴板。
    write_marked(unsafe { &NSPasteboard::generalPasteboard() }, text, HISTORY_COPY)
}

/// 给从邮件复制的验证码加上敏感数据标记，避免保存到历史。
pub fn copy_code(text: &str) -> bool {
    write_marked(unsafe { &NSPasteboard::generalPasteboard() }, text, CONCEALED)
}

fn write_marked(board: &NSPasteboard, text: &str, marker: &str) -> bool {
    // SAFETY: 两种类型都由同一 NSPasteboardItem 提供，在清空旧内容前先完成准备。
    unsafe {
        let item = NSPasteboardItem::new();
        if !item.setString_forType(&NSString::from_str(text), NSPasteboardTypeString)
            || !item.setString_forType(&NSString::from_str("1"), &NSString::from_str(marker))
        {
            return false;
        }
        let items = NSArray::from_vec(vec![ProtocolObject::from_retained(item)]);
        board.clearContents();
        board.writeObjects(&items)
    }
}

/// 持有者销毁时断开通道，立即唤醒并停止轮询线程。
pub struct Watcher {
    _stop: mpsc::Sender<()>,
}

pub fn watch(shared: Shared, repaint: impl Fn() + Send + 'static) -> Option<Watcher> {
    let (stop, stopped) = mpsc::channel();
    std::thread::Builder::new()
        .name("daozai-clipboard".into())
        .spawn(move || {
            // SAFETY: 剪贴板和临时对象都留在轮询线程内，每轮及时清理自动释放对象。
            let board = autoreleasepool(|_| unsafe { NSPasteboard::generalPasteboard() });
            let mut last = autoreleasepool(|_| unsafe { board.changeCount() });
            while let Err(mpsc::RecvTimeoutError::Timeout) = stopped.recv_timeout(POLL) {
                if autoreleasepool(|_| poll(&board, &mut last, &shared)) {
                    repaint();
                }
            }
        })
        .ok()?;
    Some(Watcher { _stop: stop })
}

fn poll(board: &NSPasteboard, last: &mut isize, shared: &Shared) -> bool {
    // SAFETY: 查询前检查来源和敏感标记，读完再次核对计数，避免内容在两次读取间被替换。
    unsafe {
        let count = board.changeCount();
        if count == *last { return false; }
        *last = count;
        if !shared.is_enabled() { return false; }
        let Some(types) = board.types() else { return false };
        if types.iter().any(|kind| IGNORED_TYPES.contains(&kind.to_string().as_str())) {
            return false;
        }
        let Some(text) = board.stringForType(NSPasteboardTypeString) else { return false };
        board.changeCount() == count && shared.record(&text.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{atomic::AtomicBool, Arc};

    #[test]
    fn history_copy_preserves_order_but_external_copy_promotes() {
        let shared = Shared { history: Default::default(), enabled: Arc::new(AtomicBool::new(true)) };
        let text = "较早的一条\n第二行 🐝";
        shared.record(text);
        shared.record("最近的一条");
        let before = shared.lock().items.clone();
        // SAFETY: 测试使用独立命名剪贴板，全程不读取也不写入用户的系统剪贴板。
        autoreleasepool(|_| unsafe {
            let board = NSPasteboard::pasteboardWithUniqueName();
            let mut last = board.changeCount();
            assert!(write_marked(&board, text, HISTORY_COPY));
            assert_eq!(board.stringForType(NSPasteboardTypeString).unwrap().to_string(), text);
            assert_ne!(last, board.changeCount());
            assert!(!poll(&board, &mut last, &shared));
            assert_eq!(shared.lock().items, before);
            for marker in &IGNORED_TYPES[1..] {
                assert!(write_marked(&board, "不记录", marker));
                assert_eq!(board.stringForType(NSPasteboardTypeString).unwrap().to_string(), "不记录");
                assert!(!poll(&board, &mut last, &shared));
                assert_eq!(shared.lock().items, before);
            }
            board.clearContents();
            assert!(board.setString_forType(&NSString::from_str(text), NSPasteboardTypeString));
            assert!(poll(&board, &mut last, &shared));
            assert_eq!(shared.lock().items[0].text, text);
            assert!(!poll(&board, &mut last, &shared));
            let _: () = objc2::msg_send![&*board, releaseGlobally];
        });
    }
}
