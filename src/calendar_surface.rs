use std::{borrow::Cow, cell::Cell, num::NonZeroIsize, rc::Rc};
use raw_window_handle::{HandleError, HasWindowHandle, RawWindowHandle, Win32WindowHandle, WindowHandle};
use windows::{core::w, Win32::{Foundation::{HWND,POINT},Graphics::Gdi::{ClientToScreen,CreateRectRgn,DeleteObject,SetWindowRgn},UI::WindowsAndMessaging::*}};
use wry::{WebView,WebViewBuilder,WebViewBuilderExtWindows,WebContext};
const URL:&str="https://journal.localhost/?date=system";
struct Panel(HWND);
impl HasWindowHandle for Panel {
    fn window_handle(&self)->Result<WindowHandle<'_>,HandleError>{
        let handle=Win32WindowHandle::new(NonZeroIsize::new(self.0.0 as isize).ok_or(HandleError::Unavailable)?);
        Ok(unsafe {WindowHandle::borrow_raw(RawWindowHandle::Win32(handle))})
    }
}
impl Drop for Panel {fn drop(&mut self){unsafe{let _=DestroyWindow(self.0);}}}
struct Browser {view:WebView,panel:Panel,_context:WebContext}
#[derive(Default)]
pub struct Surface {browser:Option<Browser>,size:Rc<Cell<(i32,i32)>>,bounds:Option<(i32,i32,i32,i32)>,placement:Option<(i32,i32,i32,i32)>,viewport:Option<(i32,i32)>,clip:Option<(i32,i32)>,failed:bool,editing:Rc<Cell<bool>>,focus_requested:Rc<Cell<bool>>,page_turn:Rc<Cell<Option<bool>>>}
impl Surface {
    pub fn content_height(&self)->f32 { let h=self.size.get().1; if h==0 {480.0} else {h as f32} }
    pub fn editing(&self)->bool { self.bounds.is_some() && self.editing.get() }
    pub fn take_page_turn(&self)->Option<bool> { self.page_turn.take() }
    fn create(&self,owner:HWND,ctx:&eframe::egui::Context)->Result<Browser,Box<dyn std::error::Error>>{
        let panel=Panel(unsafe{CreateWindowExW(WINDOW_EX_STYLE::default(),w!("STATIC"),w!("日历记事"),WS_CHILD|WS_CLIPCHILDREN,0,0,395,480,owner,None,None,None)?});
        let mut context=WebContext::new(Some(daozai::model::config_dir().join("calendar-journal-web")));
        let size=self.size.clone();
        let editing=self.editing.clone();
        let focus_requested=self.focus_requested.clone();
        let page_turn=self.page_turn.clone();
        let ctx=ctx.clone();
        let view=WebViewBuilder::new_with_web_context(&mut context)
            .with_https_scheme(true)
            .with_custom_protocol("journal".into(),|_,_|wry::http::Response::builder()
                .header("Content-Type","text/html; charset=utf-8")
                .header("Content-Security-Policy","default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; media-src data:; img-src data:; base-uri 'none'; form-action 'none'")
                .body(Cow::Borrowed(include_bytes!("../assets/calendar-journal/embedded.html").as_slice())).unwrap())
            .with_navigation_handler(|url|url==URL)
            .with_new_window_req_handler(|_,_|wry::NewWindowResponse::Deny)
            .with_download_started_handler(|_,_|false)
            .with_ipc_handler(move|request|{
                match request.body().as_str() {
                    "edit" => { if !editing.replace(true) { focus_requested.set(true); } },
                    "done" => { editing.set(false); focus_requested.set(false); },
                    "next" => page_turn.set(Some(true)), "prev" => page_turn.set(Some(false)), _ => {}
                }
                ctx.request_repaint();
                if let Ok([width,height])=serde_json::from_str::<[i32;2]>(request.body()){
                    size.set((width.clamp(387,725),height.clamp(240,1000)));ctx.request_repaint();
                }
            }).with_url(URL).build_as_child(&panel)?;
        Ok(Browser{view,panel,_context:context})
    }
    pub fn hovered(&self,cursor:Option<(i32,i32)>)->bool{
        self.bounds.zip(cursor).is_some_and(|((x,y,w,h),(a,b))|a>=x && a<x+w && b>=y && b<y+h)
    }
    pub fn update(&mut self,owner:HWND,offset:[i32;2],hit:eframe::egui::Rect,scale:f32,visible:bool,preload:bool,max_height:f32,allow_focus:bool,ctx:&eframe::egui::Context){
        if preload && self.browser.is_none() && !self.failed {
            self.size.set((395,480));
            match self.create(owner,ctx){Ok(b)=>self.browser=Some(b),Err(err)=>{eprintln!("Calendar surface: {err}");self.failed=true;}}
        }
        if !visible {
            if self.bounds.take().is_some(){if let Some(b)=&self.browser{unsafe{let _=ShowWindow(b.panel.0,SW_HIDE);}}}
            self.placement=None;
            return;
        }
        let Some(b)=&self.browser else{return};
        // Reserve the module header, navigation rails and footer. Child windows
        // are clipped by the island itself during resize and collapse.
        let width=(hit.width()-24.).max(1.);
        let height=(hit.height()-60.).clamp(1.,self.content_height());
        let x=((hit.center().x-width/2.)*scale).round() as i32-offset[0];
        let y=((hit.top()+36.)*scale).round() as i32-offset[1];
        let w=(width*scale).round().max(1.) as i32;
        let h=(height*scale).round().max(1.) as i32;
        let mut origin=POINT{x,y};
        if !unsafe{ClientToScreen(owner,&mut origin)}.as_bool(){return}
        let bounds=(origin.x,origin.y,w,h);
        let viewport_h=(self.content_height().min(max_height)*scale).round().max(1.) as i32;
        // The island reveals the page by clipping its child. Keep the browser
        // viewport stable while that clip follows the island height animation.
        if self.viewport!=Some((w,viewport_h)) {
            let _=b.view.set_bounds(wry::Rect{position:wry::dpi::PhysicalPosition::new(0,0).into(),
                size:wry::dpi::PhysicalSize::new(w as u32,viewport_h as u32).into()});
            self.viewport=Some((w,viewport_h));
        }
        // Clip the native child itself so WebView2 cannot paint ahead of the
        // island's animated body, even if its controller keeps a larger surface.
        if self.clip!=Some((w,h)) {
            unsafe {
                let region=CreateRectRgn(0,0,w,h);
                if SetWindowRgn(b.panel.0,region,true)!=0 {
                    self.clip=Some((w,h));
                } else {
                    let _=DeleteObject(region);
                }
            }
        }
        if self.placement!=Some((x,y,w,viewport_h)) {
            unsafe{let _=SetWindowPos(b.panel.0,None,x,y,w,viewport_h,SWP_NOZORDER|SWP_NOACTIVATE|SWP_SHOWWINDOW);}
            self.placement=Some((x,y,w,viewport_h));
        }
        self.bounds=Some(bounds);
        if self.focus_requested.replace(false) && allow_focus && self.editing.get() {
            unsafe { let _=SetForegroundWindow(owner); }
            let _=b.view.focus();
        }
    }
}
