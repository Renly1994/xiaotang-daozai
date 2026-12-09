use std::{borrow::Cow, cell::Cell, num::NonZeroIsize, rc::Rc};
use raw_window_handle::{HandleError, HasWindowHandle, RawWindowHandle, Win32WindowHandle, WindowHandle};
use windows::{core::w, Win32::{Foundation::{HWND,POINT},Graphics::Gdi::{ClientToScreen,MonitorFromPoint,GetMonitorInfoW,MONITOR_DEFAULTTONEAREST,MONITORINFO},UI::WindowsAndMessaging::*}};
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
pub struct Surface {browser:Option<Browser>,size:Rc<Cell<(i32,i32)>>,bounds:Option<(i32,i32,i32,i32)>,failed:bool}
impl Surface {
    fn create(&self,owner:HWND,ctx:&eframe::egui::Context)->Result<Browser,Box<dyn std::error::Error>>{
        let panel=Panel(unsafe{CreateWindowExW(WS_EX_TOOLWINDOW,w!("STATIC"),w!("日历记事"),WS_POPUP|WS_CLIPCHILDREN,0,0,387,420,owner,None,None,None)?});
        let mut context=WebContext::new(Some(daozai::model::config_dir().join("calendar-journal-web")));
        let size=self.size.clone();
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
                if let Ok([width,height])=serde_json::from_str::<[i32;2]>(request.body()){
                    size.set((width.clamp(387,725),height.clamp(240,1000)));ctx.request_repaint();
                }
            }).with_url(URL).build_as_child(&panel)?;
        Ok(Browser{view,panel,_context:context})
    }
    pub fn hovered(&self,cursor:Option<(i32,i32)>)->bool{
        self.bounds.zip(cursor).is_some_and(|((x,y,w,h),(a,b))|a>=x && a<x+w && b>=y && b<y+h)
    }
    pub fn update(&mut self,owner:HWND,offset:[i32;2],hit:eframe::egui::Rect,scale:f32,visible:bool,ctx:&eframe::egui::Context){
        if !visible {
            if self.bounds.take().is_some(){if let Some(b)=&self.browser{unsafe{let _=ShowWindow(b.panel.0,SW_HIDE);}}}
            self.failed=false;
            return;
        }
        if self.browser.is_none() && !self.failed {
            self.size.set((387,430));
            match self.create(owner,ctx){Ok(b)=>self.browser=Some(b),Err(err)=>{eprintln!("Calendar surface: {err}");self.failed=true;}}
        }
        let Some(b)=&self.browser else{return};
        let mut origin=POINT{x:(hit.center().x*scale).round() as i32-offset[0],y:((hit.top()+32.)*scale).round() as i32-offset[1]};
        if !unsafe{ClientToScreen(owner,&mut origin)}.as_bool(){return}
        let (width,height)=self.size.get();
        let w=(width as f32*scale).round() as i32;
        let h=(height as f32*scale).round() as i32;
        let mut x=origin.x-(193.5*scale).round() as i32;
        let mut y=origin.y;
        let mut w=w;
        let mut h=h;
        let mut monitor=MONITORINFO{cbSize:std::mem::size_of::<MONITORINFO>() as u32,..Default::default()};
        if unsafe{GetMonitorInfoW(MonitorFromPoint(origin,MONITOR_DEFAULTTONEAREST),&mut monitor)}.as_bool() {
            let work=monitor.rcWork;
            w=w.min(work.right-work.left); h=h.min(work.bottom-work.top);
            x=x.clamp(work.left,work.right-w); y=y.clamp(work.top,work.bottom-h);
        }
        if self.bounds==Some((x,y,w,h)){return}
        unsafe{let _=SetWindowPos(b.panel.0,HWND_TOP,x,y,w,h,SWP_NOACTIVATE|SWP_SHOWWINDOW);}
        let _=b.view.set_bounds(wry::Rect{position:wry::dpi::PhysicalPosition::new(0,0).into(),size:wry::dpi::PhysicalSize::new(w as u32,h as u32).into()});
        self.bounds=Some((x,y,w,h));
    }
}
