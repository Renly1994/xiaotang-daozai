//! 从置物架向其他应用复制文件或文字。
//! egui 决定拖哪一行，AppKit 提供同一次手势的真实事件。两者可能相隔一帧。

use std::{cell::RefCell, path::{Path, PathBuf}, ptr::NonNull, rc::Rc};

use block2::RcBlock;
use eframe::egui::{Event, PointerButton};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, AnyProtocol, ClassBuilder, NSObject, ProtocolObject, Sel};
use objc2::{msg_send_id, sel, ClassType};
use objc2_app_kit::{
    NSDragOperation, NSDraggingContext, NSDraggingItem, NSDraggingSource, NSEvent, NSEventMask,
    NSEventType, NSImage, NSPasteboardWriting, NSView, NSWindow, NSWorkspace,
};
use objc2_foundation::{MainThreadMarker, NSArray, NSOperationQueue, NSPoint, NSRect, NSSize, NSString, NSURL};

fn log(message: &str) {
    // 只记录阶段，不把文件路径或剪贴板原文写进诊断。
    crate::resources::append_log(&crate::model::config_dir().join("diagnostics"), "drag", message);
}

/// egui 用一帧内最后的位置为按下事件选控件。快速拖动时鼠标可能已到另一行，
/// 先按起点命中，再在紧接的下一帧交付这批移动。已松开的点击保持原样。
pub fn defer_motion_after_press(events: &mut Vec<Event>) -> Vec<Event> {
    let Some(press) = events.iter().rposition(|e| matches!(e,
        Event::PointerButton { button: PointerButton::Primary, pressed: true, .. }
    )) else { return Vec::new() };
    let tail = &events[press + 1..];
    if tail.iter().any(|e| matches!(e, Event::PointerMoved(_)))
        && tail.iter().all(|e| matches!(e, Event::PointerMoved(_) | Event::MouseMoved(_) | Event::PointerGone))
    {
        events.split_off(press + 1)
    } else {
        Vec::new()
    }
}

// 置物架也能接收文件。禁止把自己的拖出会话回投到岛内。
unsafe extern "C" fn operation(
    _: *mut AnyObject, _: Sel, _: *mut AnyObject, context: NSDraggingContext,
) -> NSDragOperation {
    if context == NSDraggingContext::OutsideApplication {
        NSDragOperation::Copy
    } else {
        NSDragOperation::None
    }
}

unsafe extern "C" fn ended(
    _: *mut AnyObject, _: Sel, _: *mut AnyObject, _: NSPoint, result: NSDragOperation,
) {
    log(if result.is_empty() { "会话结束：取消或目标未接收" } else { "会话结束：已交给目标应用" });
}

fn source_class() -> Option<&'static AnyClass> {
    if let Some(existing) = AnyClass::get("DaozaiDragSource") {
        return Some(existing);
    }
    let mut builder = ClassBuilder::new("DaozaiDragSource", NSObject::class())?;
    builder.add_protocol(AnyProtocol::get("NSDraggingSource")?);
    // SAFETY: 两个方法的参数和返回值分别与 NSDraggingSource 的声明一致。
    unsafe {
        builder.add_method(
            sel!(draggingSession:sourceOperationMaskForDraggingContext:),
            operation as unsafe extern "C" fn(_, _, _, _) -> _,
        );
        builder.add_method(
            sel!(draggingSession:endedAtPoint:operation:),
            ended as unsafe extern "C" fn(_, _, _, _, _),
        );
    }
    Some(builder.register())
}

enum Payload {
    Files(Vec<Retained<NSString>>),
    Text(Retained<NSString>),
}

impl Payload {
    fn items(&self, mtm: MainThreadMarker, point: NSPoint) -> Vec<Retained<NSDraggingItem>> {
        // SAFETY: 两种对象均实现 NSPasteboardWriting，拖影是 NSImage。所有调用在主线程进行。
        unsafe {
            match self {
                Self::Files(paths) => paths
                    .iter()
                    .enumerate()
                    .map(|(i, path)| {
                        let writer: Retained<ProtocolObject<dyn NSPasteboardWriting>> =
                            ProtocolObject::from_retained(NSURL::fileURLWithPath(path));
                        let icon = NSWorkspace::sharedWorkspace().iconForFile(path);
                        let item = NSDraggingItem::initWithPasteboardWriter(mtm.alloc(), &writer);
                        let shift = (i.min(4) as f64) * 3.0;
                        let frame = NSRect::new(
                            NSPoint::new(point.x - 18.0 + shift, point.y - 18.0 - shift),
                            NSSize::new(36.0, 36.0),
                        );
                        item.setDraggingFrame_contents(frame, Some(&icon));
                        item
                    })
                    .collect(),
                Self::Text(text) => {
                    let writer: Retained<ProtocolObject<dyn NSPasteboardWriting>> =
                        ProtocolObject::from_retained(text.clone());
                    let icon = NSImage::imageWithSystemSymbolName_accessibilityDescription(
                        &NSString::from_str("doc.text.fill"), None,
                    ).unwrap_or_else(|| NSWorkspace::sharedWorkspace().iconForFile(&NSString::from_str("Text.txt")));
                    let item = NSDraggingItem::initWithPasteboardWriter(mtm.alloc(), &writer);
                    let frame = NSRect::new(NSPoint::new(point.x - 18.0, point.y - 18.0), NSSize::new(36.0, 36.0));
                    item.setDraggingFrame_contents(frame, Some(&icon));
                    vec![item]
                }
            }
        }
    }
}

struct Gesture {
    origin: NSPoint,
    event: Option<Retained<NSEvent>>,
    payload: Option<Payload>,
    queued: bool,
}

impl Gesture {
    fn moved(&self, point: NSPoint) -> bool {
        // 长按也会触发 egui 的 drag_started，实际移动后才能交给 AppKit。
        (point.x - self.origin.x).hypot(point.y - self.origin.y) >= 4.0
    }
}

struct State {
    gesture: RefCell<Option<Gesture>>,
    view: Retained<NSView>,
    source: Retained<AnyObject>,
    mtm: MainThreadMarker,
}

impl State {
    fn observe(self: &Rc<Self>, event: &NSEvent, window: &NSWindow) {
        // SAFETY: 本地监听器只接收三种左键鼠标事件。新按下和松手都撤销旧请求。
        unsafe {
            match event.r#type() {
                NSEventType::LeftMouseDown => {
                    self.gesture.replace((event.windowNumber() == window.windowNumber()).then(|| Gesture {
                        origin: event.locationInWindow(), event: None, payload: None, queued: false,
                    }));
                }
                NSEventType::LeftMouseDragged if event.windowNumber() == window.windowNumber() => {
                    {
                        let mut gesture = self.gesture.borrow_mut();
                        let Some(g) = gesture.as_mut() else { return };
                        if !g.moved(event.locationInWindow()) { return; }
                        g.event = Some(event.retain());
                    }
                    self.schedule_if_ready();
                }
                NSEventType::LeftMouseUp => { self.gesture.take(); }
                _ => {}
            }
        }
    }

    fn schedule_if_ready(self: &Rc<Self>) {
        // 按住后才移动和快速拖动两种情况下，命令、移动事件的到达顺序相反。
        {
            let mut gesture = self.gesture.borrow_mut();
            let Some(g) = gesture.as_mut() else { return };
            if g.queued || g.payload.is_none() || g.event.is_none() { return; }
            g.queued = true;
        }
        // beginDraggingSession 会回调 winit，不能在 update 里同步调用。
        let state = self.clone();
        let start = RcBlock::new(move || {
            // 进入 AppKit 前释放 RefCell 借用，允许会话同步派发事件。
            let ready = state.gesture.borrow_mut().take_if(|g| g.queued);
            if let Some(Gesture { event: Some(event), payload: Some(payload), .. }) = ready {
                if super::window::primary_button_down() {
                    state.begin(&event, payload);
                } else {
                    log("已在会话开始前松手");
                }
            }
        });
        // SAFETY: 主队列复制 block，在主线程执行，闭包所持的 Rc 不会跨线程使用。
        unsafe { NSOperationQueue::mainQueue().addOperationWithBlock(&start) };
    }

    fn begin(&self, event: &NSEvent, payload: Payload) {
        // SAFETY: 监听器保留了岛体窗口的真实拖动事件。视图可能翻转，坐标由 AppKit 转换。
        unsafe {
            let point = self.view.convertPoint_fromView(event.locationInWindow(), None);
            let list = payload.items(self.mtm, point);
            if list.is_empty() { return; }
            let items = NSArray::from_id_slice(&list);
            // 运行时注册的类实现 NSDraggingSource，Monitor 在会话期间持有该实例。
            let source = &*Retained::as_ptr(&self.source).cast::<ProtocolObject<dyn NSDraggingSource>>();
            log("启动原生拖拽会话");
            let session = self.view.beginDraggingSessionWithItems_event_source(&items, event, source);
            session.setAnimatesToStartingPositionsOnCancelOrFail(true);
        }
    }
}

/// 只观察本应用收到的鼠标事件，不截断 winit 的点击、右键菜单或其他窗口的输入。
pub struct Monitor {
    token: Retained<AnyObject>,
    state: Rc<State>,
}

impl Monitor {
    pub fn new(window: &NSWindow) -> Option<Self> {
        let mtm = MainThreadMarker::new()?;
        let class = source_class()?;
        // SAFETY: 主线程安装本地监听器。AppKit 传入的事件在回调内有效，跨帧使用前会 retain。
        unsafe {
            let window = window.retain();
            let state = Rc::new(State {
                gesture: RefCell::new(None), view: window.contentView()?, source: msg_send_id![class, new], mtm,
            });
            let observer = state.clone();
            let handler = RcBlock::new(move |event: NonNull<NSEvent>| {
                observer.observe(event.as_ref(), &window);
                event.as_ptr()
            });
            let mask = NSEventMask::LeftMouseDown | NSEventMask::LeftMouseDragged | NSEventMask::LeftMouseUp;
            let token = NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &handler)?;
            Some(Self { token, state })
        }
    }

    pub fn holding(&self) -> bool {
        self.state.gesture.borrow().is_some() && super::window::primary_button_down()
    }

    fn enqueue(&self, payload: Payload) -> Result<(), String> {
        let mut gesture = self.state.gesture.borrow_mut();
        let Some(g) = gesture.as_mut() else {
            log("拖出请求缺少有效的岛体左键手势");
            return Err(crate::tr!("请按住鼠标左键拖动", "Hold the left mouse button and drag").into());
        };
        g.payload = Some(payload);
        drop(gesture);
        self.state.schedule_if_ready();
        Ok(())
    }

    pub fn drag_file(&self, path: &Path) -> Result<(), String> {
        self.drag_files(&[path.to_path_buf()])
    }

    pub fn drag_files(&self, paths: &[PathBuf]) -> Result<(), String> {
        log("收到文件拖出请求");
        if paths.is_empty() {
            return Err(crate::tr!("未选择要拖出的文件", "No files selected to drag").into());
        }
        let mut items = Vec::with_capacity(paths.len());
        for path in paths {
            if !path.exists() {
                return Err(crate::tr!("文件已不存在", "The file no longer exists").into());
            }
            let text = path.to_str().ok_or_else(|| crate::tr!("文件路径无效", "Invalid file path").to_string())?;
            items.push(NSString::from_str(text));
        }
        self.enqueue(Payload::Files(items))
    }

    pub fn drag_text(&self, text: &str) -> Result<(), String> {
        log("收到文字拖出请求");
        if text.is_empty() || text.contains('\0') {
            return Err(crate::tr!("文字为空或含有非法字符", "The text is empty or contains invalid characters").into());
        }
        self.enqueue(Payload::Text(NSString::from_str(text)))
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.state.gesture.take();
        // SAFETY: token 由本实例安装，仅注销一次。
        unsafe { NSEvent::removeMonitor(&self.token) };
    }
}
