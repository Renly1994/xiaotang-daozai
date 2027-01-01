//! 设置窗口独立的位置与大小记录；仅在关闭或退出程序时落盘。
use eframe::egui::{self,Pos2,Rect,Vec2};
use std::{io::Read,path::PathBuf};

const MIN_SIZE:Vec2=egui::vec2(600.0,450.0);
#[derive(Clone,Copy,Debug,PartialEq,serde::Serialize,serde::Deserialize)]
struct Placement {position:[f32;2],size:[f32;2]}
impl Placement {
    fn valid(self)->bool{self.position.iter().all(|v|v.is_finite()) && self.size.iter().all(|v|v.is_finite() && *v>0.0)}
}
#[derive(Clone,Copy)]
struct Area {rect:Rect,scale:f32}
struct Fit {placement:Placement,minimum:Vec2}

/// macOS 的工作区用 AppKit 逻辑点表示，winit 已经处理了 Retina 倍率。
/// 位置只需还原 egui 的界面缩放，Windows 则沿用显示器物理像素。
fn position_scale(ctx: &egui::Context) -> f32 {
    if cfg!(target_os = "macos") { ctx.zoom_factor() } else { ctx.pixels_per_point() }
}

fn fit(saved:Placement,areas:&[Area],frame:Vec2)->Option<Fit>{
    if !saved.valid(){return None;}
    let position=Pos2::from(saved.position);
    let area=areas.iter().find(|area|area.rect.contains(position)).or_else(||areas.first())?;
    if !area.scale.is_finite() || area.scale<=0.0 || !area.rect.is_finite() || !area.rect.is_positive(){return None;}
    let available=(area.rect.size()/area.scale-frame).max(Vec2::splat(1.0));
    let minimum=MIN_SIZE.min(available);let size=Vec2::from(saved.size).max(minimum).min(available);
    let limit=area.rect.max-(size+frame)*area.scale;
    let position=position.clamp(area.rect.min,limit.max(area.rect.min));
    Some(Fit{placement:Placement{position:position.into(),size:size.into()},minimum})
}

#[derive(Default)]
pub(crate) struct State {path:Option<PathBuf>,saved:Option<Placement>,current:Option<Placement>,opened:bool,dark:Option<bool>}
impl State {
    pub(crate) fn load()->Self{
        if cfg!(test){return Self::default();}
        let path=crate::model::config_dir().join("settings-window.json");
        Self::load_at(path)
    }
    fn load_at(path:PathBuf)->Self{
        let saved=(||{let mut bytes=Vec::new();std::fs::File::open(&path).ok()?.take(4097).read_to_end(&mut bytes).ok()?;
            if bytes.len()>4096{return None;}
            serde_json::from_slice::<Placement>(&bytes).ok().filter(|p|p.valid())})();
        Self{path:Some(path),saved,current:saved,..Default::default()}
    }
    pub(crate) fn open(&mut self)->bool{let first=!self.opened;self.opened=true;first}
    pub(crate) fn apply_theme(&mut self,ctx:&egui::Context,dark:bool){
        if self.dark.replace(dark)!=Some(dark) {
            ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(if dark{egui::SystemTheme::Dark}else{egui::SystemTheme::Light}));
        }
    }
    pub(crate) fn restore(&self,ctx:&egui::Context)->bool{
        if self.current.or(self.saved).is_none() || ctx.viewport_id()==egui::ViewportId::ROOT{return false;}
        let mut areas=work_areas();for area in &mut areas{area.scale*=ctx.zoom_factor();}
        self.restore_in(ctx,&areas)
    }
    fn restore_in(&self,ctx:&egui::Context,areas:&[Area])->bool{
        let Some(saved)=self.current.or(self.saved) else{return false;};
        let frame=ctx.input(|i|i.viewport().outer_rect.zip(i.viewport().inner_rect).map(|(outer,inner)|(outer.size()-inner.size()).max(Vec2::ZERO))).unwrap_or(egui::vec2(16.0,40.0));
        let Some(fitted)=fit(saved,areas,frame)else{return false;};
        // 位置按移动前的倍率换算。窗口移到目标屏后，后续尺寸命令会按该屏的 DPI 换算逻辑尺寸。
        ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(Pos2::from(fitted.placement.position)/position_scale(ctx)));
        ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(fitted.minimum));
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(Vec2::from(fitted.placement.size)));
        ctx.request_repaint();true
    }
    pub(crate) fn observe(&mut self,ctx:&egui::Context){
        if ctx.viewport_id()==egui::ViewportId::ROOT{return;}
        let scale=position_scale(ctx);
        let placement=ctx.input(|i|{let v=i.viewport();if v.minimized==Some(true)||v.maximized==Some(true){return None;}
            Some(Placement{position:(v.outer_rect?.min*scale).into(),size:v.inner_rect?.size().into()})});
        if let Some(placement)=placement.filter(|p|p.valid()){self.current=Some(placement);}
    }
    pub(crate) fn close(&mut self)->bool{
        let was_open=std::mem::take(&mut self.opened);
        self.dark=None;
        if was_open{self.persist();}
        was_open
    }
    fn persist(&mut self){
        if self.current==self.saved{return;}
        let (Some(path),Some(current))=(&self.path,self.current)else{return;};
        if let Some(parent)=path.parent(){if std::fs::create_dir_all(parent).is_err(){return;}}
        if let Ok(bytes)=serde_json::to_vec(&current){if crate::model::atomic_write(path,&bytes).is_ok(){self.saved=Some(current);}}
    }
}
impl Drop for State {fn drop(&mut self){self.persist();}}

#[cfg(target_os = "macos")]
fn mac_work_area(work: crate::display_layout::Bounds) -> Area {
    Area {
        rect: Rect::from_min_max(
            egui::pos2(work.left as f32, work.top as f32),
            egui::pos2(work.right as f32, work.bottom as f32),
        ),
        scale: 1.0,
    }
}

#[cfg(target_os = "macos")]
fn work_areas() -> Vec<Area> {
    // NSScreen 只在主线程读取。connected 已按主屏优先排列，work 排除了菜单栏和 Dock。
    if objc2_foundation::MainThreadMarker::new().is_none() { return Vec::new(); }
    crate::macos::window::connected().into_iter().map(|display| mac_work_area(display.work)).collect()
}

#[cfg(not(target_os = "macos"))]
fn work_areas()->Vec<Area>{Vec::new()}

#[cfg(test)]
mod tests {
    use super::*;
    fn area(x:f32,y:f32,w:f32,h:f32,scale:f32)->Area{Area{rect:Rect::from_min_size(egui::pos2(x,y),egui::vec2(w,h)),scale}}
    #[test]
    fn settings_window_restoration_fits_current_monitors_and_dpi(){
        let screens=[area(0.0,0.0,1920.0,1040.0,1.0),area(-2560.0,-400.0,2560.0,1400.0,1.5)];
        let saved=Placement{position:[-2200.0,-200.0],size:[900.0,600.0]};
        let restored=fit(saved,&screens,egui::vec2(16.0,40.0)).unwrap();assert_eq!(restored.placement,saved);
        let moved=fit(saved,&screens[..1],egui::vec2(16.0,40.0)).unwrap();assert_eq!(moved.placement.position,[0.0,0.0]);
        for scale in [1.0,1.25,1.5,2.0]{
            let screen=area(100.0,50.0,1366.0,700.0,scale);
            let fit=fit(Placement{position:[1400.0,700.0],size:[3000.0,2000.0]},&[screen],egui::vec2(16.0,40.0)).unwrap();
            let p=Pos2::from(fit.placement.position);let end=p+(Vec2::from(fit.placement.size)+egui::vec2(16.0,40.0))*scale;
            assert!(screen.rect.contains(p)&&end.x<=screen.rect.right()+0.1&&end.y<=screen.rect.bottom()+0.1);
        }
        for size in [[f32::NAN,600.0],[900.0,-1.0]]{assert!(fit(Placement{size,..saved},&screens,Vec2::ZERO).is_none());}
    }
    #[test]
    fn settings_window_moves_before_applying_logical_sizes_without_resizing_the_root(){
        let ctx=egui::Context::default();let id=egui::ViewportId::from_hash_of("settings-restore-test");
        let state=State{path:None,current:Some(Placement{position:[-2000.0,0.0],size:[900.0,600.0]}),..Default::default()};
        let raw=egui::RawInput{viewport_id:id,viewports:std::iter::once((id,egui::ViewportInfo{native_pixels_per_point:Some(1.0),..Default::default()})).collect(),..Default::default()};
        let output=ctx.run(raw,|ctx|assert!(state.restore_in(ctx,&[area(-2560.0,-400.0,2560.0,1400.0,1.5)])));
        let commands=&output.viewport_output[&id].commands;
        assert!(matches!(commands.as_slice(), [
            egui::ViewportCommand::OuterPosition(position),
            egui::ViewportCommand::MinInnerSize(minimum),
            egui::ViewportCommand::InnerSize(size),
        ] if *position==egui::pos2(-2000.0,0.0) && *minimum==MIN_SIZE && *size==egui::vec2(900.0,600.0)));
        assert!(!output.viewport_output.get(&egui::ViewportId::ROOT).is_some_and(|v|v.commands.iter().any(|command|matches!(command,egui::ViewportCommand::InnerSize(_)))));
    }
    #[test]
    fn settings_window_records_normal_geometry_and_writes_only_at_close(){
        let path=std::env::temp_dir().join(format!("daozai-settings-window-{}.json",std::process::id()));
        let mut state=State{path:Some(path.clone()),..Default::default()};assert!(state.open());assert!(!state.open());
        let ctx=egui::Context::default();let id=egui::ViewportId::from_hash_of("settings-memory-test");
        let observe=|state:&mut State,minimized,maximized|{
            let raw=egui::RawInput{viewport_id:id,screen_rect:Some(Rect::from_min_size(Pos2::ZERO,egui::vec2(800.0,600.0))),viewports:std::iter::once((id,egui::ViewportInfo{native_pixels_per_point:Some(1.5),inner_rect:Some(Rect::from_min_size(egui::pos2(0.0,0.0),egui::vec2(800.0,600.0))),outer_rect:Some(Rect::from_min_size(egui::pos2(-1000.0,80.0),egui::vec2(816.0,640.0))),minimized:Some(minimized),maximized:Some(maximized),..Default::default()})).collect(),..Default::default()};
            let _=ctx.run(raw,|ctx|state.observe(ctx));
        };
        observe(&mut state,false,false);let normal=state.current;
        let expected = if cfg!(target_os = "macos") { [-1000.0,80.0] } else { [-1500.0,120.0] };
        assert_eq!(normal.unwrap().position,expected);assert!(!path.exists());
        observe(&mut state,true,false);observe(&mut state,false,true);assert_eq!(state.current,normal);
        state.close();let bytes=std::fs::read(&path).unwrap();assert_eq!(serde_json::from_slice::<Placement>(&bytes).unwrap(),normal.unwrap());
        assert_eq!(State::load_at(path.clone()).saved,normal,"重启后应读回原始普通窗口位置与大小");
        state.close();assert_eq!(std::fs::read(&path).unwrap(),bytes);std::fs::remove_file(path).unwrap();
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn settings_window_retina_positions_use_logical_work_areas_across_displays() {
        use crate::display_layout::Bounds;
        let ctx = egui::Context::default();
        let id = egui::ViewportId::from_hash_of("settings-retina-test");
        let input = |native| egui::RawInput {
            viewport_id: id,
            viewports: [(id, egui::ViewportInfo {
                native_pixels_per_point: Some(native),
                outer_rect: Some(Rect::from_min_size(egui::pos2(-960.0, 16.0), egui::vec2(800.0, 528.0))),
                inner_rect: Some(Rect::from_min_size(egui::pos2(-960.0, 44.0), egui::vec2(800.0, 500.0))),
                ..Default::default()
            })].into_iter().collect(),
            ..Default::default()
        };
        let mut state = State::default();
        ctx.set_zoom_factor(1.25);
        let _ = ctx.run(input(2.0), |ctx| state.observe(ctx));
        assert_eq!(state.current, Some(Placement { position: [-1200.0, 20.0], size: [800.0, 500.0] }));

        let screens = [
            mac_work_area(Bounds { left: 0, top: 32, right: 1512, bottom: 910 }),
            mac_work_area(Bounds { left: -1440, top: -100, right: 0, bottom: 850 }),
        ];
        let zoomed = screens.map(|area| Area { scale: area.scale * 1.25, ..area });
        let output = ctx.run(input(2.0), |ctx| assert!(state.restore_in(ctx, &zoomed)));
        assert!(matches!(output.viewport_output[&id].commands.first(),
            Some(egui::ViewportCommand::OuterPosition(position)) if *position == egui::pos2(-960.0, 16.0)));
        ctx.set_zoom_factor(1.0);
        for native in [1.0, 2.0] {
            let output = ctx.run(input(native), |ctx| assert!(state.restore_in(ctx, &screens)));
            assert!(matches!(output.viewport_output[&id].commands.as_slice(), [
                egui::ViewportCommand::OuterPosition(position),
                egui::ViewportCommand::MinInnerSize(minimum),
                egui::ViewportCommand::InnerSize(size),
            ] if *position == egui::pos2(-1200.0, 20.0) && *minimum == MIN_SIZE && *size == egui::vec2(800.0, 500.0)));
        }
        // 拔掉副屏后，窗口回到主屏，标题栏不能被菜单栏遮住。
        let output = ctx.run(input(2.0), |ctx| assert!(state.restore_in(ctx, &screens[..1])));
        assert!(matches!(output.viewport_output[&id].commands.first(),
            Some(egui::ViewportCommand::OuterPosition(position)) if *position == egui::pos2(0.0, 32.0)));
    }
    #[test]
    fn invalid_window_records_fall_back_without_rewriting_them(){
        let path=std::env::temp_dir().join(format!("daozai-invalid-window-{}.json",std::process::id()));
        for bytes in [b"invalid".to_vec(),b"{\"position\":[0,0],\"size\":[-1,560]}".to_vec(),vec![b' ';4097]]{
            std::fs::write(&path,&bytes).unwrap();let state=State::load_at(path.clone());assert!(state.saved.is_none());drop(state);
            assert_eq!(std::fs::read(&path).unwrap(),bytes);
        }
        std::fs::remove_file(path).unwrap();
    }
}
