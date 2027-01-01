//! 让 AppKit 按置物架的实际区域接收文件和选中文字，避免把整块透明画布当成放置目标。

use crate::clipboard::{DRAG_TEXT_MIME, MAX_CHARS};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui;
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{declare_class, msg_send_id, mutability, ClassType, DeclaredClass};
use objc2_app_kit::{
    NSDragOperation, NSDraggingDestination, NSDraggingInfo, NSPasteboard, NSPasteboardTypeFileURL,
    NSPasteboardTypeString, NSResponder, NSView, NSWindow,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSCopying, NSPoint, NSRect, NSSize, NSString, NSURL,
};

type DragInfo = ProtocolObject<dyn NSDraggingInfo>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Files,
    Text,
}

/// 访达的文件也可以带有纯文字表示。按类型预览，真正放下前不取内容。
fn kind(board: &NSPasteboard) -> Option<Kind> {
    // SAFETY: 只读 AppKit 为当前拖拽会话公布的类型。
    let types = unsafe { board.types() }?;
    let mut kind = None;
    for ty in types.iter() {
        if super::clipboard::IGNORED_TYPES.contains(&ty.to_string().as_str()) {
            return None;
        }
        if *ty == *unsafe { NSPasteboardTypeFileURL } {
            kind = Some(Kind::Files);
        } else if kind.is_none() && *ty == *unsafe { NSPasteboardTypeString } {
            kind = Some(Kind::Text);
        }
    }
    kind
}

#[derive(Default)]
struct State {
    ctx: egui::Context,
    hovering: Cell<Option<Kind>>,
    text: RefCell<Option<egui::DroppedFile>>,
    files: RefCell<Vec<PathBuf>>,
}

impl State {
    fn set_hovering(&self, hovering: Option<Kind>) {
        if self.hovering.replace(hovering) != hovering {
            self.ctx.request_repaint();
        }
    }

    fn receiving(&self, pressed: bool, elapsed: Option<Duration>) -> bool {
        // 松手可能先于 performDragOperation。等到退出、取消或确认回调才撤掉接收区。
        // 如果会话异常中断且没有回调，最多再等一秒就恢复穿透。
        pressed
            || self.hovering.get().is_some() && elapsed.is_some_and(|t| t < Duration::from_secs(1))
    }

    fn perform(&self, board: &NSPasteboard) -> bool {
        let hover = self.hovering.get();
        self.set_hovering(None);
        let Some(payload) = hover.filter(|k| kind(board) == Some(*k)) else {
            return false;
        };
        // SAFETY: 只取本次投放的内容，不访问通用剪贴板。同一批中优先保存文件。
        match payload {
            Kind::Files => {
                let Some(items) = (unsafe { board.pasteboardItems() }) else {
                    return false;
                };
                let files: Vec<_> = items
                    .iter()
                    .filter_map(|item| {
                        let text = unsafe { item.stringForType(NSPasteboardTypeFileURL) }?;
                        file_path(&text)
                    })
                    .collect();
                if files.is_empty() {
                    return false;
                }
                self.files.borrow_mut().extend(files);
            }
            Kind::Text => {
                let Some(text) = (unsafe { board.stringForType(NSPasteboardTypeString) }) else {
                    return false;
                };
                // 先限制分配，超出上限时交给界面报错，不能截断后保存成不完整的片段。
                let bytes = (text.len_utf16() <= 2 * MAX_CHARS)
                    .then(|| text.to_string().into_bytes().into());
                self.text.replace(Some(egui::DroppedFile {
                    mime: DRAG_TEXT_MIME.into(),
                    bytes,
                    ..Default::default()
                }));
            }
        }
        true
    }

    fn input(&self, input: &mut egui::RawInput) {
        if let Some(hover) = self.hovering.get() {
            let mime = if hover == Kind::Text {
                DRAG_TEXT_MIME.to_owned()
            } else {
                String::new()
            };
            input
                .hovered_files
                .push(egui::HoveredFile { path: None, mime });
        }
        input.dropped_files.extend(self.text.take());
        input
            .dropped_files
            .extend(self.files.take().into_iter().map(|path| egui::DroppedFile {
                path: Some(path),
                ..Default::default()
            }));
    }
}

fn file_path(text: &NSString) -> Option<PathBuf> {
    // SAFETY: 由 Foundation 解析本地文件 URL，保留中文、空格和转义字符。
    unsafe {
        let url = NSURL::URLWithString(text)?;
        if !url.isFileURL() {
            return None;
        }
        let path = PathBuf::from(url.path()?.to_string());
        path.is_absolute().then_some(path)
    }
}

declare_class!(
    struct Receiver;

    unsafe impl ClassType for Receiver {
        #[inherits(NSResponder, NSObject)]
        type Super = NSView;
        type Mutability = mutability::MainThreadOnly;
        const NAME: &'static str = "DaozaiShelfReceiver";
    }

    impl DeclaredClass for Receiver {
        type Ivars = State;
    }

    unsafe impl NSObjectProtocol for Receiver {}

    unsafe impl NSDraggingDestination for Receiver {
        #[method(draggingEntered:)]
        fn entered(&self, sender: &DragInfo) -> NSDragOperation {
            // 同应用的拖出不能再投回置物架。这里只预览，不读取路径。
            // SAFETY: AppKit 回调期间 sender 有效，拖出操作只支持复制。
            if unsafe { sender.draggingSource().is_some() }
                || !unsafe { sender.draggingSourceOperationMask() }.contains(NSDragOperation::Copy)
            {
                return NSDragOperation::None;
            }
            let board = unsafe { sender.draggingPasteboard() };
            let hover = kind(&board);
            self.ivars().set_hovering(hover);
            if hover.is_some() { NSDragOperation::Copy } else { NSDragOperation::None }
        }

        #[method(draggingExited:)]
        fn exited(&self, _: Option<&DragInfo>) {
            self.ivars().set_hovering(None);
        }

        #[method(draggingEnded:)]
        fn ended(&self, _: &DragInfo) {
            self.ivars().set_hovering(None);
        }

        #[method(performDragOperation:)]
        fn perform(&self, sender: &DragInfo) -> bool {
            let board = unsafe { sender.draggingPasteboard() };
            self.ivars().perform(&board)
        }
    }
);

pub struct DropTarget {
    view: Retained<Receiver>,
    last_press: Option<Instant>,
}

impl DropTarget {
    pub fn new(window: &NSWindow, ctx: &egui::Context) -> Option<Self> {
        let mtm = MainThreadMarker::new()?;
        let this = mtm.alloc().set_ivars(State {
            ctx: ctx.clone(),
            ..Default::default()
        });
        // SAFETY: 主线程在 winit 的内容视图上挂载独立接收区，其他窗口仍由 winit 管理。
        unsafe {
            let parent = window.contentView()?;
            let view: Retained<Receiver> = msg_send_id![super(this), init];
            view.setHidden(true);
            view.registerForDraggedTypes(&NSArray::from_id_slice(&[
                NSPasteboardTypeFileURL.copy(),
                NSPasteboardTypeString.copy(),
            ]));
            parent.addSubview(&view);
            window.unregisterDraggedTypes();
            Some(Self {
                view,
                last_press: None,
            })
        }
    }

    pub fn input(&self, input: &mut egui::RawInput) {
        self.view.ivars().input(input);
    }

    pub fn update(
        &mut self,
        area: Option<egui::Rect>,
        scale: f32,
        cursor: Option<egui::Pos2>,
    ) -> bool {
        let pressed = area.is_some() && super::window::primary_button_down();
        if pressed {
            self.last_press = Some(Instant::now());
        }
        let state = self.view.ivars();
        let active = state.receiving(pressed, self.last_press.map(|t| t.elapsed()));
        let Some(area) = area.filter(|_| active) else {
            if self.last_press.take().is_some() {
                self.view.setHidden(true);
                state.set_hovering(None);
            }
            return false;
        };
        // winit 内容视图和 egui 都使用左上角原点，AppKit 以屏幕逻辑点为单位。
        let frame = NSRect::new(
            NSPoint::new((area.left() * scale).into(), (area.top() * scale).into()),
            NSSize::new(
                (area.width() * scale).into(),
                (area.height() * scale).into(),
            ),
        );
        if self.view.frame() != frame {
            unsafe { self.view.setFrame(frame) };
        }
        if unsafe { self.view.isHidden() } {
            self.view.setHidden(false);
        }
        // 进入前提前关闭窗口穿透，快速拖动到边缘后直接松手也能收到进入事件。
        // 实际可接收范围仍由上面的视图边界限制。
        state.hovering.get().is_some() || cursor.is_some_and(|p| area.expand(96.0).contains(p))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shelf_text_requires_confirmed_drop_and_file_urls_have_priority() {
        // SAFETY: 只操作测试专用的独立拖放板，不触及通用剪贴板。
        objc2::rc::autoreleasepool(|_| unsafe {
            let board = NSPasteboard::pasteboardWithUniqueName();
            let state = State::default();
            let text = "第一行\n第二行 🏝️";
            let put = |ty| board.setString_forType(&NSString::from_str(text), ty);
            board.clearContents();
            assert!(put(NSPasteboardTypeString));
            assert_eq!(kind(&board), Some(Kind::Text));
            state.set_hovering(kind(&board));
            let mut raw = egui::RawInput::default();
            state.input(&mut raw);
            assert_eq!(raw.hovered_files[0].mime, DRAG_TEXT_MIME);
            assert!(raw.dropped_files.is_empty());
            assert!(state.perform(&board));
            assert!(!state.perform(&board));
            state.input(&mut raw);
            state.input(&mut raw);
            assert_eq!(raw.dropped_files.len(), 1);
            assert_eq!(raw.dropped_files[0].bytes.as_deref(), Some(text.as_bytes()));
            board.clearContents();
            assert!(put(NSPasteboardTypeString));
            assert!(board.setString_forType(
                &NSString::from_str("file:///tmp/sample"),
                NSPasteboardTypeFileURL
            ));
            assert_eq!(kind(&board), Some(Kind::Files));
            board.clearContents();
            assert!(put(NSPasteboardTypeString));
            assert!(put(&NSString::from_str("org.nspasteboard.ConcealedType")));
            assert!(kind(&board).is_none());
            let _: () = objc2::msg_send![&*board, releaseGlobally];
        });
    }

    #[test]
    fn shelf_waits_for_appkit_after_release_and_cancellation_never_saves() {
        let state = State::default();
        let released = Some(Duration::from_millis(30));
        assert!(state.receiving(true, None));
        assert!(!state.receiving(false, released));
        state.set_hovering(Some(Kind::Files));
        assert!(state.receiving(false, released));
        assert!(!state.receiving(false, Some(Duration::from_secs(2))));
        let mut preview = egui::RawInput::default();
        state.input(&mut preview);
        assert_eq!(preview.hovered_files.len(), 1);
        assert!(preview.dropped_files.is_empty());
        state.set_hovering(None);
        assert!(!state.receiving(false, released));
        let mut cancelled = egui::RawInput::default();
        state.input(&mut cancelled);
        assert!(cancelled.hovered_files.is_empty() && cancelled.dropped_files.is_empty());
    }

    #[test]
    fn shelf_decodes_file_urls_and_delivers_the_batch_only_once() {
        objc2::rc::autoreleasepool(|_| {
            let state = State::default();
            for url in [
                "file:///tmp/%E5%B2%9B%20%231.txt",
                "file:///tmp/folder/",
                "https://example.com/file",
            ] {
                if let Some(path) = file_path(&NSString::from_str(url)) {
                    state.files.borrow_mut().push(path);
                }
            }
            let mut first = egui::RawInput::default();
            state.input(&mut first);
            let paths: Vec<_> = first
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect();
            assert_eq!(
                paths,
                [
                    PathBuf::from("/tmp/岛 #1.txt"),
                    PathBuf::from("/tmp/folder")
                ]
            );
            let mut next = egui::RawInput::default();
            state.input(&mut next);
            assert!(next.dropped_files.is_empty());
        });
    }
}
