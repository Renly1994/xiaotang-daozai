//! 按进程映像、MSIX 包身份或窗口显式 AppUserModelId 定位唯一播放器实例的顶层窗口，不依赖窗口类名或标题猜测。
use std::{collections::HashMap,ffi::c_void};
use windows::{core::{GUID,HRESULT,IUnknown,IUnknown_Vtbl,Interface,PCWSTR},Win32::{
    Foundation::{BOOL,HWND,LPARAM,RPC_E_CHANGED_MODE},
    System::Com::{CoInitializeEx,CoUninitialize,COINIT_MULTITHREADED},
    UI::WindowsAndMessaging::*,
}};

const MAX_WINDOWS:usize=4096;
const MAX_CHILDREN:usize=1024;
const MAX_ID_UNITS:usize=512;
const VT_LPWSTR:u16=31;

#[repr(C)]
struct PropertyKey {
    fmtid:GUID,
    pid:u32,
}

const PKEY_APPUSERMODEL_ID:PropertyKey=PropertyKey {
    fmtid:GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
    pid:5,
};

#[repr(C)]
struct RawPropVariant {
    vt:u16,
    reserved1:u16,
    reserved2:u16,
    reserved3:u16,
    data:[usize;2],
}

impl Default for RawPropVariant {
    fn default()->Self {
        Self{vt:0,reserved1:0,reserved2:0,reserved3:0,data:[0;2]}
    }
}

#[derive(Default)]
struct OwnedPropVariant(RawPropVariant);
impl Drop for OwnedPropVariant {
    fn drop(&mut self) {
        unsafe { let _=PropVariantClear(&mut self.0); }
    }
}

#[repr(transparent)]
#[derive(Clone)]
struct PropertyStore(IUnknown);

#[repr(C)]
struct PropertyStoreVtbl {
    base:IUnknown_Vtbl,
    get_count:unsafe extern "system" fn(*mut c_void,*mut u32)->HRESULT,
    get_at:unsafe extern "system" fn(*mut c_void,u32,*mut PropertyKey)->HRESULT,
    get_value:unsafe extern "system" fn(*mut c_void,*const PropertyKey,*mut RawPropVariant)->HRESULT,
    set_value:unsafe extern "system" fn(*mut c_void,*const PropertyKey,*const RawPropVariant)->HRESULT,
    commit:unsafe extern "system" fn(*mut c_void)->HRESULT,
}

unsafe impl Interface for PropertyStore {
    type Vtable=PropertyStoreVtbl;
    const IID:GUID=GUID::from_u128(0x886d8eeb_8cf2_4446_8d02_cdba1dbdcf99);
}

#[link(name="shell32")]
extern "system" {
    fn SHGetPropertyStoreForWindow(hwnd:HWND,riid:*const GUID,ppv:*mut *mut c_void)->HRESULT;
}

#[link(name="ole32")]
extern "system" {
    fn PropVariantClear(pvar:*mut RawPropVariant)->HRESULT;
}

struct Apartment(bool);
impl Apartment {
    fn enter()->Option<Self> {
        let result=unsafe{CoInitializeEx(None,COINIT_MULTITHREADED)};
        if result.is_ok(){Some(Self(true))}
        else if result==RPC_E_CHANGED_MODE{Some(Self(false))}
        else{None}
    }
}
impl Drop for Apartment {fn drop(&mut self){if self.0{unsafe{CoUninitialize();}}}}

/// `pid` 为顶层窗口所属进程，`app_pid` 为实际播放器实例进程（兼容 UWP ApplicationFrameHost 宿主窗口）。
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub(crate) struct PlayerWindow {
    pub(crate) hwnd:HWND,
    pub(crate) pid:u32,
    pub(crate) app_pid:u32,
}
impl PlayerWindow {
    /// 写入控制前重新校验窗口身份且没有出现第二个独立实例。
    pub(crate) fn is_current(self,source:&str)->bool {
        windows_for_source(source).contains(&self)
    }

    /// 原生子窗口句柄必须归属于同一顶层窗口及已验证进程。
    pub(crate) fn owns(self,hwnd:HWND)->bool {
        unsafe {
            window_pid(self.hwnd)==Some(self.pid)
                && GetAncestor(hwnd,GA_ROOT)==self.hwnd
                && window_pid(hwnd).is_some_and(|pid|pid==self.pid || pid==self.app_pid)
        }
    }
}

fn valid_id(id:&str)->bool {
    !id.trim().is_empty() && id.encode_utf16().count()<=MAX_ID_UNITS
        && !id.chars().any(char::is_control)
}

unsafe fn propvariant_id(raw:&RawPropVariant)->Option<String> {
    if raw.vt!=VT_LPWSTR {return None;}
    let text=raw.data[0] as *const u16;
    if text.is_null() {return None;}
    let len=(0..=MAX_ID_UNITS).find(|&index|*text.add(index)==0)?;
    let id=String::from_utf16(std::slice::from_raw_parts(text,len)).ok()?;
    valid_id(&id).then_some(id)
}

unsafe fn window_property_store(hwnd:HWND)->Option<PropertyStore> {
    let mut ptr=std::ptr::null_mut();
    SHGetPropertyStoreForWindow(hwnd,&PropertyStore::IID,&mut ptr).ok().ok()?;
    (!ptr.is_null()).then(||PropertyStore::from_raw(ptr))
}

unsafe fn window_id(hwnd:HWND)->Option<String> {
    let store=window_property_store(hwnd)?;
    let mut value=OwnedPropVariant::default();
    (store.vtable().get_value)(store.as_raw(),&PKEY_APPUSERMODEL_ID,&mut value.0).ok().ok()?;
    propvariant_id(&value.0)
}

unsafe fn window_pid(hwnd:HWND)->Option<u32> {
    let mut pid=0;
    (GetWindowThreadProcessId(hwnd,Some(&mut pid))!=0 && pid!=0).then_some(pid)
}

struct Scan {windows:Vec<HWND>,limit:usize,complete:bool}
unsafe extern "system" fn collect(hwnd:HWND,param:LPARAM)->BOOL {
    let scan=&mut *(param.0 as *mut Scan);
    if scan.windows.len()==scan.limit{scan.complete=false;return BOOL(0);}
    scan.windows.push(hwnd);
    BOOL(1)
}

unsafe fn enumerate(parent:Option<HWND>)->Option<Vec<HWND>> {
    let mut scan=Scan{windows:Vec::new(),limit:if parent.is_some(){MAX_CHILDREN}else{MAX_WINDOWS},complete:true};
    let param=LPARAM(&mut scan as *mut _ as isize);
    if let Some(parent)=parent {
        if !IsWindow(parent).as_bool(){return None;}
        let _=EnumChildWindows(parent,Some(collect),param);
        if !IsWindow(parent).as_bool(){return None;}
    }else{EnumWindows(Some(collect),param).ok()?;}
    scan.complete.then_some(scan.windows)
}

fn matches_process(pid:u32,source:&str,cache:&mut HashMap<u32,bool>)->bool {
    *cache.entry(pid).or_insert_with(||crate::music_volume::matches_source(pid,source))
}

fn sole_pid(pids:impl IntoIterator<Item=u32>)->Result<Option<u32>,()> {
    let mut found=None;
    for pid in pids {
        if pid==0 || found.is_some_and(|first|first!=pid){return Err(());}
        found=Some(pid);
    }
    Ok(found)
}

unsafe fn identify(hwnd:HWND,source:&str,cache:&mut HashMap<u32,bool>)->Result<Option<PlayerWindow>,()> {
    let Some(pid)=window_pid(hwnd)else{return Ok(None);};
    let id=window_id(hwnd);
    let exact=id.as_deref().is_some_and(|id|id.eq_ignore_ascii_case(source));
    let packaged=source.contains('!');
    if packaged && id.is_some() && !exact{return Ok(None);}
    let app_pid=if matches_process(pid,source,cache) {
        Some(pid)
    }else if packaged {
        let children=enumerate(Some(hwnd)).ok_or(())?;
        let pids=children.into_iter().filter_map(|child|window_pid(child))
            .filter(|child_pid|matches_process(*child_pid,source,cache));
        let app_pid=sole_pid(pids)?;
        if exact && app_pid.is_none(){return Err(());}
        app_pid
    }else if exact{Some(pid)}else{None};
    if app_pid.is_some() && window_pid(hwnd)!=Some(pid){return Err(());}
    Ok(app_pid.map(|app_pid|PlayerWindow{hwnd,pid,app_pid}))
}

fn unambiguous(windows:Vec<PlayerWindow>)->Vec<PlayerWindow> {
    if sole_pid(windows.iter().map(|window|window.app_pid)).is_err(){Vec::new()}else{windows}
}

/// 仅当匹配的顶层窗口收敛到唯一播放器进程实例时返回；多实例并存时返回空列表以避免误读或误控。
pub(crate) fn windows_for_source(source:&str)->Vec<PlayerWindow> {
    if !valid_id(source){return Vec::new();}
    let Some(_apartment)=Apartment::enter()else{return Vec::new();};
    unsafe {
        let Some(all)=enumerate(None)else{return Vec::new();};
        let mut cache=HashMap::new();
        let mut windows=Vec::new();
        for hwnd in all {
            match identify(hwnd,source,&mut cache) {
                Ok(Some(window))=>windows.push(window),
                Ok(None)=>{},
                Err(())=>return Vec::new(),
            }
        }
        unambiguous(windows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::{core::w,Win32::UI::Shell::SHStrDupW};

    fn token(hwnd:usize,pid:u32,app_pid:u32)->PlayerWindow {
        PlayerWindow{hwnd:HWND(hwnd as *mut _),pid,app_pid}
    }

    fn string_property(id:&str)->OwnedPropVariant {
        unsafe {
            let wide:Vec<u16>=id.encode_utf16().chain(Some(0)).collect();
            let ptr=SHStrDupW(PCWSTR(wide.as_ptr())).unwrap().0;
            let mut raw=RawPropVariant::default();
            raw.vt=VT_LPWSTR;
            raw.data[0]=ptr as usize;
            OwnedPropVariant(raw)
        }
    }

    #[test]
    fn rejects_another_instance_even_if_only_one_has_a_progress_control() {
        let first=token(1,10,10);
        let second=token(2,20,20);
        assert!(unambiguous(vec![first,second]).is_empty());
        assert!(unambiguous(vec![second,first]).is_empty());
        assert_eq!(unambiguous(vec![first,token(3,10,10)]).len(),2);
        assert!(sole_pid([0]).is_err());
    }

    #[test]
    fn packaged_frames_are_grouped_by_app_pid_not_a_shared_host_pid() {
        let first=token(1,100,10);
        let same=token(2,100,10);
        let other=token(3,100,20);
        assert_eq!(unambiguous(vec![first,same]).len(),2);
        assert!(unambiguous(vec![first,other]).is_empty());
        assert_eq!(sole_pid([10,10,10]),Ok(Some(10)));
        assert!(sole_pid([10,20]).is_err());
    }

    #[test]
    fn enumeration_limit_cannot_turn_a_partial_scan_into_a_unique_result() {
        let mut scan=Scan{windows:Vec::new(),limit:2,complete:true};
        let param=LPARAM(&mut scan as *mut _ as isize);
        unsafe {
            assert!(collect(token(1,10,10).hwnd,param).as_bool());
            assert!(collect(token(2,10,10).hwnd,param).as_bool());
            assert!(!collect(token(3,20,20).hwnd,param).as_bool());
        }
        assert!(!scan.complete);
    }

    #[test]
    fn property_identity_requires_a_bounded_string_without_coercion() {
        unsafe {
            for id in ["Vendor.Player","Vendor.Package_abcd!Player","UnlistedPlayer.exe"] {
                assert_eq!(propvariant_id(&string_property(id).0).as_deref(),Some(id));
            }
            for invalid in [
                OwnedPropVariant::default(),
                OwnedPropVariant(RawPropVariant{vt:3,data:[123,0],..Default::default()}),
                string_property(""),
                string_property("Vendor.\nPlayer"),
                string_property(&"x".repeat(MAX_ID_UNITS+1)),
            ] {
                assert!(propvariant_id(&invalid.0).is_none());
            }
            assert_eq!(propvariant_id(&string_property("Vendor.Player\0Other").0).as_deref(),Some("Vendor.Player"));
            let boundary="x".repeat(MAX_ID_UNITS);
            assert_eq!(propvariant_id(&string_property(&boundary).0).as_deref(),Some(boundary.as_str()));
        }
    }

    struct Window(HWND);
    impl Window {
        fn new(parent:Option<HWND>)->Self {
            Self(unsafe{CreateWindowExW(WINDOW_EX_STYLE::default(),w!("STATIC"),w!(""),
                if parent.is_some(){WS_CHILD}else{WS_OVERLAPPEDWINDOW},
                0,0,10,10,parent.unwrap_or_default(),None,None,None).unwrap()})
        }
        fn id(&self,id:&str) {
            unsafe {
                let value=string_property(id);
                let store=window_property_store(self.0).unwrap();
                (store.vtable().set_value)(store.as_raw(),&PKEY_APPUSERMODEL_ID,&value.0).ok().unwrap();
                (store.vtable().commit)(store.as_raw()).ok().unwrap();
            }
        }
    }
    impl Drop for Window {fn drop(&mut self){unsafe{let _=DestroyWindow(self.0);}}}

    #[test]
    fn hidden_window_property_matches_custom_aumid_and_isolates_other_windows() {
        let _apartment=Apartment::enter().unwrap();
        let nonce=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let source=format!("Daozai.Identity.{}.{nonce}",std::process::id());
        let first=Window::new(None);let second=Window::new(None);let unrelated=Window::new(None);
        first.id(&source);second.id(&source);unrelated.id("Daozai.Identity.Unrelated");
        assert!(!crate::music_volume::matches_source(std::process::id(),&source));
        assert!(!unsafe{IsWindowVisible(first.0)}.as_bool());
        let windows=windows_for_source(&source.to_ascii_lowercase());
        assert_eq!(windows.len(),2);
        let selected=*windows.iter().find(|window|window.hwnd==first.0).unwrap();
        assert_eq!(selected.pid,std::process::id());
        assert!(selected.is_current(&source));
        let child=Window::new(Some(first.0));
        assert!(selected.owns(child.0));assert!(!selected.owns(unrelated.0));
        first.id("Daozai.Identity.Changed");
        assert!(!selected.is_current(&source));
        assert_eq!(windows_for_source(&source).len(),1);
    }

    #[test]
    fn a_packaged_window_property_alone_cannot_impersonate_a_uwp_process() {
        let _apartment=Apartment::enter().unwrap();
        let source=format!("Daozai.Identity.Package_{}!Player",std::process::id());
        let window=Window::new(None);window.id(&source);
        assert_eq!(unsafe{window_id(window.0)}.as_deref(),Some(source.as_str()));
        assert!(windows_for_source(&source).is_empty());
    }
}
