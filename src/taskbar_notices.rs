//! Compact presentations of the existing Alert queue. No second device/plugin model.
use super::*;
use crate::extras::{Alert, AlertSource, HealthReminder};
use crate::taskbar_layout::{Action, Frame, Hit, NoticeOp, Spec};

pub(crate) struct DebugState {
    pub open: bool,
    focus: bool,
    kind: usize,
    pub(super) lyric_position:f64,
    pub(super) lyric_playing:bool,
    pub(super) lyric_setting_at_send:bool,
    lyric_at:f64,
    value: u32,
    muted: bool,
    title: String,
    pub(super) body: String,
    duration: f64,
    hold: bool,
    running: bool,
    next: f64,
    pub result: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Fixture {
        app: App,
        ctx: egui::Context,
        previous: Option<std::ffi::OsString>,
        dir: std::path::PathBuf,
    }
    impl Fixture {
        fn new() -> Self {
            let previous = std::env::var_os("DAOZAI_DATA_DIR");
            let dir = std::env::temp_dir().join(format!("daozai-notices-{}", std::process::id()));
            std::env::set_var("DAOZAI_DATA_DIR", &dir);
            let ctx = egui::Context::default();
            let mut app = App::new(
                &ctx,
                Options {
                    fetch_lyrics: false,
                    pet_idle: 1e9,
                },
            );
            app.t = 10.0;
            app.dt = 1.0 / 60.0;
            Self {
                app,
                ctx,
                previous,
                dir,
            }
        }
        fn render_edge(&mut self,edge:crate::taskbar_layout::TaskbarEdge,dpi:f32,zoom:f32,theme:crate::taskbar_layout::Theme)->(Frame,egui::FullOutput) {
            self.ctx.set_zoom_factor(zoom);
            self.app.taskbar_dock=Some(edge.dock());
            let canvas=Rect::from_min_size(Pos2::ZERO,egui::vec2(1000.0,620.0));
            let spec=Spec{edge,dpi_scale:dpi,height_px:(40.0*dpi) as u32,max_width_px:(600.0*dpi) as u32,theme,hovered:false,pressed:false};
            let mut raw=egui::RawInput{screen_rect:Some(canvas),time:Some(self.app.t),..Default::default()};
            raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point=Some(dpi);
            let mut frame=None;
            let output=self.ctx.run(raw,|ctx|{egui::CentralPanel::default().frame(egui::Frame::NONE).show(ctx,|ui| {
                frame=self.app.draw_taskbar_resident(ui,&Env{t:self.app.t,clock:"09:41:26".into(),today:"2026-12-08".into(),..Default::default()},spec);
            });});
            (frame.unwrap(),output)
        }
        fn render(
            &mut self,
            dpi: f32,
            zoom: f32,
            theme: crate::taskbar_layout::Theme,
        ) -> (Frame, egui::FullOutput) {
            self.ctx.set_zoom_factor(zoom);
            let canvas = Rect::from_min_size(Pos2::ZERO, egui::vec2(1000.0, 150.0));
            let spec = Spec {
                edge:crate::taskbar_layout::TaskbarEdge::Bottom, dpi_scale: dpi,
                height_px: (40.0 * dpi) as u32,
                max_width_px: (700.0 * dpi) as u32,
                theme,
                hovered: false,
                pressed: false,
            };
            let mut raw = egui::RawInput {
                screen_rect: Some(canvas),
                time: Some(self.app.t),
                ..Default::default()
            };
            raw.viewports
                .get_mut(&egui::ViewportId::ROOT)
                .unwrap()
                .native_pixels_per_point = Some(dpi);
            let mut frame = None;
            let out = self.ctx.run(raw, |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ctx, |ui| {
                        frame = self.app.draw_taskbar_resident(ui, &Env::default(), spec);
                    });
            });
            (frame.unwrap(), out)
        }
    }
    #[test]
    fn taskbar_four_edges_all_notices_stay_upright_clipped_and_keep_actions() {
        use crate::taskbar_layout::{TaskbarEdge as E,Theme};
        let _guard=crate::ui_tests::ENV_LOCK.lock().unwrap_or_else(|e|e.into_inner());
        let mut f=Fixture::new();f.app.settings=model::Settings::default();
        for edge in [E::Top,E::Bottom,E::Left,E::Right] {for dpi in [1.0,1.5,2.0] {for zoom in [0.8,1.0,2.0] {
            for kind in 0..CASES.len() {
                f.ctx.data_mut(|d|d.clear());
                f.app.notification_debug.kind=kind;
                f.app.notification_debug.body="请确认今日的会议安排及设备状态，这是一条用于验证竖向换行的长消息。".into();
                f.app.emit_debug_notice();
                let (frame,output)=f.render_edge(edge,dpi,zoom,Theme::Dark);
                assert!(frame.size_px[0]<=if edge.vertical(){(40.0*dpi) as u32}else{(600.0*dpi) as u32});
                assert!(frame.size_px[1]<=if edge.vertical(){(600.0*dpi) as u32}else{(40.0*dpi) as u32});
                for hit in &frame.hits {assert!(frame.bounds.expand(0.1).contains_rect(hit.rect));}
                for shape in &output.shapes {
                    if let egui::Shape::Text(t)=&shape.shape {
                        if !t.visual_bounding_rect().intersects(frame.bounds){continue;}
                        // Lyrics deliberately scroll within a clip. Other notice text must fit.
                        if kind!=32 {assert!(shape.clip_rect.expand(1.5).contains_rect(t.visual_bounding_rect()),"edge={edge:?} dpi={dpi} zoom={zoom} kind={kind} clipped {}",t.galley.text());}
                    }
                }
                if kind==16 {assert!(frame.hits.iter().any(|h|h.action.op==NoticeOp::Primary),"code copy must remain reachable");}
            }
        }}}
    }

    #[test]
    fn taskbar_all_edges_full_app_open_close_preserves_preferences_and_plugin_targets() {
        use crate::taskbar_layout::{TaskbarEdge as E,Theme};
        let _guard=crate::ui_tests::ENV_LOCK.lock().unwrap_or_else(|e|e.into_inner());
        let mut f=Fixture::new();f.app.settings=model::Settings::default();
        f.app.settings.pet=true;f.app.settings.show_weather=false;f.app.settings.show_performance=false;
        f.app.settings.show_clock=false;f.app.settings.show_battery=false;
        #[cfg(feature="sdk-js")]
        {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("spike/examples/printer-status/plugin.json");
            f.app.plugins.install(&path).unwrap();
            f.app.plugins.enable("example.printer-status", true).unwrap();
            f.app.plugins.taskbar_pin_fixture("example.printer-status", serde_json::json!({"text":"Printer","value":"Ready","icon":"chart"}));
        }
        let settings=format!("{:?}",f.app.settings);
        let ppp=1.0;
        for edge in [E::Bottom,E::Top,E::Left,E::Right,E::Bottom] {
            f.app.taskbar_dock=Some(edge.dock());f.ctx.data_mut(|d|d.clear());
            let spec=Spec{edge,dpi_scale:ppp,height_px:40,max_width_px:560,theme:Theme::Dark,hovered:false,pressed:false};
            let canvas=Rect::from_min_size(Pos2::ZERO,if edge.vertical(){egui::vec2(crate::side_dock::SIDE_W,crate::side_dock::SIDE_H)}else{egui::vec2(WIN_W,WIN_H)});
            let size=if edge.vertical(){egui::vec2(40.0,360.0)}else{egui::vec2(360.0,40.0)};
            let mut last=None;
            for tick in 0..210 {
                if tick==20{f.app.open_from_taskbar_preview();}
                if tick==110{f.app.close_from_taskbar_preview();}
                let t=10.0+tick as f64/60.0;
                let env=Env{t,clock:"09:41:26".into(),today:"2026-12-08".into(),taskbar_spec:Some(spec),taskbar_size:Some(size),..Default::default()};
                let raw=egui::RawInput{time:Some(t),screen_rect:Some(canvas),..Default::default()};
                let _=f.ctx.run(raw,|ctx|{egui::CentralPanel::default().frame(egui::Frame::NONE).show(ctx,|ui|{last=Some(f.app.frame(ui,canvas,&env));});});
                assert!(f.app.w.pos.is_finite()&&f.app.h.pos.is_finite());
                if tick==100{assert!(f.app.progress()>0.97,"edge {edge:?} failed to expand: {}",f.app.progress());}
            }
            assert!(f.app.progress()<0.02,"edge {edge:?} failed to collapse: {}",f.app.progress());
            assert!(last.unwrap().taskbar_body.is_some());
            #[cfg(feature="sdk-js")]
            {
                let (frame,_)=f.render_edge(edge,1.0,1.0,Theme::Dark);
                let hit=frame.hits.iter().find(|hit|hit.action.key=="resident:pin:example.printer-status:item-0")
                    .unwrap_or_else(||panic!("plugin target missing on {edge:?}"));
                assert!(f.app.handle_taskbar_resident_action(&f.ctx,&hit.action));
                assert_eq!(f.app.status_pages[f.app.page-PAGE_NAMES.len()].0,"example.printer-status");

            }
            assert_eq!(format!("{:?}",f.app.settings),settings);
        }
        f.app.taskbar_dock=None;
        assert_eq!(f.app.dock(),f.app.settings.dock);
    }

    #[test]
    #[ignore="exports four-edge taskbar layout snapshots without touching the live taskbar"]
    fn taskbar_export_four_edges() {
        use crate::taskbar_layout::{TaskbarEdge as E,Theme};
        let _guard=crate::ui_tests::ENV_LOCK.lock().unwrap_or_else(|e|e.into_inner());
        let mut f=Fixture::new();f.app.settings=model::Settings::default();
        let dest=std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/taskbar-four-edge-visuals");std::fs::create_dir_all(&dest).unwrap();
        let mut raster=crate::preview_raster::Raster::new(2000,1240);
        for edge in [E::Top,E::Bottom,E::Left,E::Right] {for theme in [Theme::Dark,Theme::Light] {for dpi in [1.0,2.0] {for kind in [16,18,32,99] {
            f.ctx.data_mut(|d|d.clear());f.app.notification_debug.kind=kind;
            f.app.notification_debug.body=if kind==32{"这是一句较长歌词随音乐滚动播放\n第二句歌词继续播放"}else{"请在下班之前确认项目计划，回复本周会议安排。"}.into();
            if kind==99 {
                f.app.notice=None;f.app.toast=None;
                f.app.settings.island_lyrics=false;
                f.app.resident.target=bar::Layout::new(false,0,true,false,false,true,true);
                f.app.resident.target.add_performance(190.0);
                #[cfg(feature="sdk-js")]
                {
                    f.app.plugins.taskbar_pin_fixture("example.metric",serde_json::json!({"text":"Metric","value":"24.7","icon":"chart"}));
                    f.app.pinned_displays=f.app.plugins.pinned_displays(false).0;
                    f.app.resident.target.append_pinned(&[100.0],1000.0);
                }
                f.app.weather.snapshot=Some(crate::weather::Snapshot{place:"预览".into(),temp:-5.0,code:0,day:true,at:chrono::Utc::now().timestamp(),..Default::default()});
                f.app.performance.latest.cpu=Some(9.0);f.app.performance.latest.gpu=Some(12.0);f.app.performance.latest.memory=Some((38,100));
            }else{f.app.emit_debug_notice();}
            let (frame,output)=f.render_edge(edge,dpi,1.0,theme);
            raster.update_textures(&output.textures_delta);
            raster.buf.fill(if theme==Theme::Dark{[0.14,0.18,0.24,1.0]}else{[0.88,0.91,0.95,1.0]});
            raster.draw(&f.ctx.tessellate(output.shapes,dpi),dpi);
            let mut pixels=vec![];raster.to_rgba8(&mut pixels);
            let image=image::RgbaImage::from_raw(raster.w as u32,raster.h as u32,pixels).unwrap();
            let x=(frame.bounds.left()*dpi) as u32;let y=(frame.bounds.top()*dpi) as u32;
            image::imageops::crop_imm(&image,x,y,frame.size_px[0].min(image.width()-x),frame.size_px[1].min(image.height()-y)).to_image().save(dest.join(format!("{edge:?}-{theme:?}-{}-{kind}.png",(dpi*100.0) as u32))).unwrap();
        }}}}
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => std::env::set_var("DAOZAI_DATA_DIR", value),
                None => std::env::remove_var("DAOZAI_DATA_DIR"),
            };
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn taskbar_collapsed_dual_paint_advances_width_and_captures_content_only_motion(){
        let _lock=crate::ui_tests::ENV_LOCK.lock().unwrap_or_else(|e|e.into_inner());
        let mut f=Fixture::new();f.app.settings=model::Settings::default();f.app.settings.dock=model::Dock::Bottom;f.app.settings.pet=false;f.app.settings.show_performance=false;f.app.settings.show_weather=false;
        let spec=Spec {edge:crate::taskbar_layout::TaskbarEdge::Bottom, dpi_scale:1.0,height_px:40,max_width_px:700,theme:crate::taskbar_layout::Theme::Dark,hovered:false,pressed:false};
        let mut env=Env{t:10.0,clock:"09:41".into(),taskbar_spec:Some(spec),taskbar_size:Some(egui::vec2(260.0,40.0)),..Default::default()};
        let draw=|f:&mut Fixture,env:&mut Env|{
            env.t+=1.0/60.0;let mut frame=None;let canvas=Rect::from_min_size(Pos2::ZERO,egui::vec2(1000.0,WIN_H));
            let _=f.ctx.run(egui::RawInput{time:Some(env.t),screen_rect:Some(canvas),..Default::default()},|ctx|{egui::CentralPanel::default().show(ctx,|ui|{
                f.app.frame(ui,canvas,env);frame=f.app.draw_taskbar_resident(ui,env,spec);
            });});
            let frame=frame.unwrap();env.taskbar_size=Some(egui::vec2(frame.size_px[0]as f32,40.0));frame
        };
        f.app.notification_debug.kind=0;f.app.emit_debug_notice();for _ in 0..90{draw(&mut f,&mut env);}
        let before=draw(&mut f,&mut env).size_px[0];
        f.app.notification_debug.kind=18;f.app.emit_debug_notice();let first=draw(&mut f,&mut env);
        assert!(first.size_px[0]>=before&&first.size_px[0]<500,"首次宽度变化不能被双重绘制重置或跳到终点");
        let mut final_width=before;for _ in 0..90{final_width=draw(&mut f,&mut env).size_px[0];}
        assert!(final_width>before+100,"静止收起态也必须真正推进宽度动画");
        f.app.notification_debug.kind=19;f.app.emit_debug_notice();
        let frame=draw(&mut f,&mut env);assert!(frame.animated,"同宽内容切换也要通知原生层按动画频率取帧");
    }

    #[test]
    fn taskbar_pending_status_handoff_has_one_badge_and_closes_without_a_second_expansion(){
        let _lock=crate::ui_tests::ENV_LOCK.lock().unwrap_or_else(|e|e.into_inner());
        let mut f=Fixture::new();f.app.settings=model::Settings::default();f.app.settings.dock=model::Dock::Bottom;
        f.app.settings.island_shape=model::IslandShape::Pill;f.app.settings.pet=false;
        f.app.settings.show_weather=false;f.app.settings.show_performance=false;
        f.app.settings.skin=model::Skin::GlassDark;
        f.app.notification_debug.kind=27;f.app.emit_debug_notice();
        let spec=Spec {edge:crate::taskbar_layout::TaskbarEdge::Bottom, dpi_scale:1.0,height_px:40,max_width_px:700,theme:crate::taskbar_layout::Theme::Dark,hovered:false,pressed:false};
        let mut env=Env{t:10.0,clock:"09:41".into(),taskbar_spec:Some(spec),taskbar_size:Some(egui::vec2(600.0,40.0)),..Default::default()};
        let draw=|f:&mut Fixture,env:&mut Env,events:Vec<egui::Event>|{
            env.t+=1.0/60.0;let canvas=Rect::from_min_size(Pos2::ZERO,egui::vec2(1100.0,WIN_H));
            let expected=env.taskbar_size.unwrap().x;let mut body=None;
            let output=f.ctx.run(egui::RawInput{time:Some(env.t),screen_rect:Some(canvas),events,..Default::default()},|ctx|{
                egui::CentralPanel::default().frame(egui::Frame::NONE).show(ctx,|ui|{
                    let out=f.app.frame(ui,canvas,env);let (rect,p)=out.taskbar_body.unwrap();body=Some((rect,p));
                    assert!((rect.width()-lerp(expected,PW,p)).abs()<0.1,"交接期间落点必须固定");
                    if p<0.3 {
                        if let Some(glass)=out.glass.as_ref().and_then(|s|s.first()){
                            let bounds=glass.outline().into_iter().fold(Rect::NOTHING,|r,p|r.union(Rect::from_min_max(p,p)));
                            assert!(bounds.width()<=rect.width()+0.1,"旧未读横条不能扩张任务栏过渡轮廓");
                        }
                    }
                    if !out.expanded&&!out.geometry_transitioning {
                        let frame=f.app.draw_taskbar_resident(ui,env,spec).unwrap();env.taskbar_size=Some(egui::vec2(frame.size_px[0]as f32,40.0));
                    }
                    assert!(out.cmds.is_empty());
                });
            });(output,body.unwrap())
        };
        for _ in 0..90{draw(&mut f,&mut env,vec![]);}
        let (out,_)=draw(&mut f,&mut env,vec![]);
        let dots=out.shapes.iter().filter(|s|matches!(&s.shape,egui::Shape::Circle(c)if(c.radius-2.3).abs()<0.01)).count();
        assert_eq!(dots,1,"插件卡片和公共状态栏不能重复画状态点");
        f.app.taskbar_open_plugin(DEBUG_PLUGIN,"preview",true,&mut vec![]);
        for _ in 0..90{draw(&mut f,&mut env,vec![]);}
        let (out,_)=draw(&mut f,&mut env,vec![]);
        let close=out.shapes.iter().find_map(|s|match &s.shape{egui::Shape::Text(t)if t.galley.text()=="关闭"=>Some(t.visual_bounding_rect().center()),_=>None}).unwrap();
        env.cursor=Some(close);
        draw(&mut f,&mut env,vec![egui::Event::PointerMoved(close)]);
        for pressed in [true,false]{draw(&mut f,&mut env,vec![egui::Event::PointerButton{pos:close,button:egui::PointerButton::Primary,pressed,modifiers:Default::default()}]);}
        assert!(!f.app.plugin_notice_detail_open());
        let mut previous=f.app.h.pos;
        for _ in 0..100 {
            draw(&mut f,&mut env,vec![]);
            assert!(f.app.h.pos<=previous+0.2,"关闭后不能先回弹到普通页面高度");previous=f.app.h.pos;
        }
        assert!(!f.app.open);assert!((f.app.h.pos-40.0).abs()<0.1);
        assert_eq!(f.app.taskbar_plugin_badges().len(),1,"关闭详情不清除待确认状态");
    }

    #[test]
    fn taskbar_lyrics_click_selects_music_before_opening_and_rejects_stale_tracks() {
        use crate::taskbar_layout::Theme;
        let _lock=crate::ui_tests::ENV_LOCK.lock().unwrap_or_else(|e|e.into_inner());
        let mut f=Fixture::new();
        f.app.settings=model::Settings::default();
        f.app.settings.taskbar_collapsed=true;
        f.app.settings.island_lyrics=true;
        f.app.page=WEATHER_PAGE;
        f.app.notification_debug.kind=32;
        f.app.notification_debug.body="点击这句直接进入音乐页\n下一句".into();
        f.app.emit_debug_notice();
        let spec=Spec {edge:crate::taskbar_layout::TaskbarEdge::Bottom, dpi_scale:1.0,height_px:40,max_width_px:800,theme:Theme::Dark,hovered:false,pressed:false};
        let mut last=None;
        for i in 0..100 {
            let t=i as f64/60.0;f.app.t=t;
            let _=f.ctx.run(egui::RawInput{time:Some(t),screen_rect:Some(Rect::from_min_size(Pos2::ZERO,egui::vec2(1000.0,150.0))),..Default::default()},|ctx|{
                egui::CentralPanel::default().frame(egui::Frame::NONE).show(ctx,|ui|{last=f.app.draw_taskbar_resident(ui,&Env::default(),spec);});
            });
        }
        let frame=last.unwrap();
        let hit=frame.hits.iter().find(|h|matches!(h.action.op,NoticeOp::Lyrics(_))).expect("lyrics and waveform share an explicit music route");
        assert!(hit.rect.width()>200.0);
        assert!(hit.rect.left()>frame.bounds.left()+20.0,"pet area retains its original action");
        assert!(f.app.handle_taskbar_resident_action(&f.ctx,&hit.action));
        assert_eq!(f.app.page,0);
        assert_eq!(f.app.page_from,0,"do not slide through the previous page");
        let stale=Action{key:"lyrics:stale".into(),op:NoticeOp::Lyrics("stale".into())};
        assert!(!f.app.handle_taskbar_resident_action(&f.ctx,&stale));
        f.app.settings.island_lyrics=false;
        assert!(!f.app.handle_taskbar_resident_action(&f.ctx,&hit.action));
    }

    #[test]
    #[cfg(feature="sdk-js")]
    fn taskbar_music_keeps_one_full_pet_waveform_and_no_album_across_lyrics_toggle() {
        use crate::sdk_spike::local::appearance_assets::Kind;
        let _guard=crate::ui_tests::ENV_LOCK.lock().unwrap_or_else(|e|e.into_inner());
        for (dpi,zoom) in [(1.0_f32,0.8_f32),(1.5,1.25),(2.0,2.0)] {
            let mut f=Fixture::new();f.ctx.set_zoom_factor(zoom);
            f.app.settings=model::Settings::default();f.app.settings.dock=model::Dock::Bottom;
            f.app.settings.show_weather=false;f.app.settings.show_performance=false;f.app.settings.island_lyrics=true;
            let package=std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("spike/examples/ginger-cat/plugin.json");
            f.app.plugins.install(&package).unwrap();f.app.plugins.enable("example.ginger-cat",true).unwrap();
            f.app.plugins.select_appearance(Kind::PetBody,Some("example.ginger-cat")).unwrap();
            let spec=Spec {edge:crate::taskbar_layout::TaskbarEdge::Bottom, dpi_scale:dpi,height_px:(40.0*dpi)as u32,max_width_px:(700.0*dpi)as u32,theme:crate::taskbar_layout::Theme::Dark,hovered:false,pressed:false};
            let mut env=Env{clock:"09:41".into(),taskbar_spec:Some(spec),taskbar_size:Some(egui::vec2(484.0/zoom,40.0/zoom)),
                media:crate::smtc::NowPlaying{title:"Track".into(),artist:"Artist".into(),duration:120.0,position:7.0,playing:true,
                    artwork:Some(std::sync::Arc::new(egui::ColorImage::new([8,8],Color32::RED))),..Default::default()},..Default::default()};
            let draw=|f:&mut Fixture,env:&mut Env|{
                env.t+=1.0/60.0;
                let canvas=Rect::from_min_size(Pos2::ZERO,egui::vec2(1100.0,WIN_H));
                let mut raw=egui::RawInput{screen_rect:Some(canvas),time:Some(env.t),..Default::default()};
                raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point=Some(dpi);
                f.ctx.run(raw,|ctx|{egui::CentralPanel::default().frame(egui::Frame::NONE).show(ctx,|ui|{f.app.frame(ui,canvas,env);});})
            };
            draw(&mut f,&mut env);
            f.app.set_lyrics("Track","Artist",120.0,crate::lyrics::parse_lrc("[00:05]任务栏里的当前歌词\n[00:15]下一句"));
            for _ in 0..90{draw(&mut f,&mut env);}
            let out=draw(&mut f,&mut env);
            let sprites:Vec<_>=out.shapes.iter().filter_map(|s|match &s.shape{egui::Shape::Mesh(m)if m.texture_id!=egui::TextureId::default()=>Some(m),_=>None}).collect();
            assert_eq!(sprites.len(),1,"收起态只能绘制一份完整角色，不能再绘制原浮岛宠物");
            let pet_texture=sprites[0].texture_id;
            let count=|out:&egui::FullOutput|out.shapes.iter().filter(|s|matches!(&s.shape,egui::Shape::Mesh(m)if m.texture_id==pet_texture)).count();
            let cover=f.app.music_artwork.as_ref().unwrap().1.id();
            assert!(!out.shapes.iter().any(|s|matches!(&s.shape,egui::Shape::Rect(r)if r.brush.as_ref().is_some_and(|b|b.fill_texture_id==cover))),"任务栏不显示专辑封面");
            let wave=out.shapes.iter().filter(|s|matches!(&s.shape,egui::Shape::Rect(r)if (r.rect.width()-1.9/zoom).abs()<0.1&&r.rect.height()>=3.4/zoom)).count();
            assert_eq!(wave,5,"歌词布局保留五条原播放声波");
            assert_eq!(f.app.pet.state,PetState::Music);
            f.app.open_from_taskbar_preview();for _ in 0..90{let out=draw(&mut f,&mut env);assert!(count(&out)<=1);}
            f.app.settings.island_lyrics=false;
            for _ in 0..20 {let out=draw(&mut f,&mut env);assert_eq!(count(&out),0,"展开页关闭岛上歌词不应闪现宠物");}
            f.app.close_from_taskbar_preview();
            for _ in 0..120{let out=draw(&mut f,&mut env);assert!(count(&out)<=1,"收起交接不能出现两个宠物");}
            let out=draw(&mut f,&mut env);assert_eq!(count(&out),1);assert_eq!(f.app.pet.state,PetState::Music);
            for enabled in [true,false,true,false] {
                f.app.settings.island_lyrics=enabled;
                for _ in 0..12{let out=draw(&mut f,&mut env);assert_eq!(count(&out),1,"快速切换歌词也保持同一个角色");}
            }
            env.media.playing=false;for _ in 0..90{draw(&mut f,&mut env);}
            assert_ne!(f.app.pet.state,PetState::Music,"宠物状态仍由真实播放状态驱动");
        }
    }

    #[test]
    fn taskbar_complete_native_pet_keeps_sleep_markers_in_music_and_resident_views() {
        let _guard=crate::ui_tests::ENV_LOCK.lock().unwrap_or_else(|e|e.into_inner());
        let mut f=Fixture::new();f.app.settings.pet=true;f.app.settings.minimal=false;f.app.pet_a=1.0;
        f.app.resident.target=bar::Layout::new(false,0,false,false,false,true,false);
        f.app.pet.step(PetState::Sleeping,1.0,1.0,[0.0;2],true);
        for music in [false,true] {
            f.app.settings.island_lyrics=music;
            f.app.media=crate::smtc::NowPlaying{title:"Track".into(),artist:"Artist".into(),playing:music,..Default::default()};
            f.ctx.data_mut(|data|data.clear());
            let (_,out)=f.render(1.0,1.0,crate::taskbar_layout::Theme::Dark);
            assert_eq!(out.shapes.iter().filter(|s|matches!(&s.shape,egui::Shape::Text(t)if t.galley.text()=="z")).count(),2,"完整绘制保留睡眠符号");
        }
    }

    #[test]
    fn taskbar_debug_lyrics_stop_after_the_real_lyrics_switch_changes() {
        let _guard=crate::ui_tests::ENV_LOCK.lock().unwrap_or_else(|e|e.into_inner());
        let mut f=Fixture::new();f.app.settings.island_lyrics=true;f.app.notification_debug.kind=32;f.app.emit_debug_notice();
        assert!(f.app.collapsed_lyric_sample().is_some());
        f.app.settings.island_lyrics=false;
        assert!(f.app.collapsed_lyric_sample().is_none(),"调试标记不能重新启用已经关闭的歌词");
        assert!(f.app.taskbar_current_notice().is_none(),"关闭后不能把歌词标记复活成通知卡片");
    }

    #[test]
    fn taskbar_all_simulations_render_at_native_dpi_and_never_persist_or_execute() {
        let _guard = crate::ui_tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut f = Fixture::new();
        let settings = format!("{:?}", f.app.settings);
        let health = f.app.health_pending;
        for dpi in [1.0, 1.25, 1.5, 2.0] {
            for zoom in [0.8, 1.0, 1.4, 2.0] {
                for theme in [
                    crate::taskbar_layout::Theme::Light,
                    crate::taskbar_layout::Theme::Dark,
                ] {
                    for index in 0..CASES.len() {
                        f.app.t += 1.0;
                        f.app.notification_debug.kind = index;
                        f.app.emit_debug_notice();
                        // Static layout checks start settled; interrupted motion has separate coverage.
                        f.ctx.data_mut(|data|data.clear());
                        let (frame, out) = f.render(dpi, zoom, theme);
                        assert_eq!(frame.size_px[1], (40.0 * dpi) as u32, "{}", CASES[index]);
                        assert!(frame.size_px[0] <= (700.0 * dpi) as u32);
                        let texts: Vec<_> = out
                            .shapes
                            .iter()
                            .filter_map(|shape| match &shape.shape {
                                egui::Shape::Text(text) => Some((shape.clip_rect, text)),
                                _ => None,
                            })
                            .collect();
                        assert!(!texts.is_empty(), "missing {}", CASES[index]);
                        for (clip, text) in &texts {
                            assert!(
                                if index==32 {clip.intersects(text.visual_bounding_rect())}else{clip.expand(1.0).contains_rect(text.visual_bounding_rect())},
                                "clipped {} in {} at dpi={dpi} zoom={zoom}",
                                text.galley.text(),
                                CASES[index]
                            );
                        }
                        for hit in &frame.hits {
                            assert!(
                                frame.bounds.contains_rect(hit.rect),
                                "{} dpi={dpi} zoom={zoom} hit={:?} bounds={:?}",
                                CASES[index],
                                hit.rect,
                                frame.bounds
                            );
                        }
                        let action = Action {
                            key: key(f.app.notice.as_ref().unwrap()),
                            op: NoticeOp::Primary,
                        };
                        f.app.handle_taskbar_action(action);
                        assert!(
                            f.app.pending.is_empty(),
                            "simulation emitted a command: {}",
                            CASES[index]
                        );
                        assert_eq!(f.app.health_pending, health);
                        assert!(f.app.history.is_empty());
                    }
                }
            }
        }
        assert_eq!(format!("{:?}", f.app.settings), settings);
        assert!(!f.dir.join("health-pending.txt").exists());
    }

    #[test]
    fn taskbar_large_code_single_line_and_message_layout_keep_real_action_bounds() {
        let _guard=crate::ui_tests::ENV_LOCK.lock().unwrap_or_else(|e|e.into_inner());
        let mut f=Fixture::new();
        for (kind,body) in [(16,"验证码"),(13,"耳机已连接"),(17,"会议"),(21,"喝水"),(22,"活动"),(23,"专注"),(18,"好"),(18,"请在下班之前确认本周的项目计划与会议安排，并且将需要沟通的事项整理后发送给我，谢谢。"),(25,"邮件正文较长，需要保留来源与两行内容的阅读空间，避免所有文字一起缩小。")]{
            f.app.notification_debug.kind=kind;f.app.notification_debug.body=body.into();f.app.emit_debug_notice();
            f.ctx.data_mut(|data|data.clear());
            let (frame,out)=f.render(1.5,0.8,crate::taskbar_layout::Theme::Light);
            let texts:Vec<_>=out.shapes.iter().filter_map(|s|match &s.shape{egui::Shape::Text(t)=>Some(t),_=>None}).collect();
            if kind==16 {
                let code=texts.iter().find(|t|t.galley.text()=="482916").unwrap();
                assert!(code.galley.job.sections[0].format.font_id.size*out.pixels_per_point/1.5>=25.9,"验证码不能受岛仔缩放挤小");
                assert!(texts.iter().any(|t|t.galley.text()=="复制"));
            }
            if [13,17,21,22,23].contains(&kind){
                let rows:Vec<_>=texts.iter().map(|t|t.pos.y+t.galley.rect.center().y).collect();
                assert!(rows.iter().all(|y|(y-rows[0]).abs()<1.0),"低密度提示应一行排布");
            }
            if kind!=13{assert!(!frame.hits.is_empty(),"保留已有操作");}
            assert!(frame.hits.iter().all(|h|frame.bounds.contains_rect(h.rect)));
        }
    }

    #[test]
    fn taskbar_interrupted_fades_never_reactivate_old_buttons_and_lyrics_resume_at_current_position() {
        let _guard=crate::ui_tests::ENV_LOCK.lock().unwrap_or_else(|e|e.into_inner());
        let mut f=Fixture::new();f.app.notification_debug.kind=16;f.app.emit_debug_notice();
        let (frame,_)=f.render(1.0,1.0,crate::taskbar_layout::Theme::Dark);assert!(!frame.hits.is_empty());
        let initial_width=frame.size_px[0];
        f.app.notification_debug.kind=18;f.app.t+=1.0/60.0;f.app.emit_debug_notice();
        let current=key(f.app.notice.as_ref().unwrap());
        for _ in 0..8 {
            f.app.t+=1.0/60.0;let (frame,_)=f.render(1.0,1.0,crate::taskbar_layout::Theme::Dark);
            assert!(frame.hits.iter().all(|hit|hit.action.key==current),"退场按钮不可操作");
            assert!(frame.size_px[0].abs_diff(initial_width)<330);
        }
        f.app.notice=None;
        f.app.settings.island_lyrics=true;f.app.settings.pet=false;
        f.app.media=crate::smtc::NowPlaying{title:"测试歌曲".into(),artist:"歌手".into(),position:2.0,duration:40.0,playing:true,..Default::default()};
        f.app.set_lyrics("测试歌曲","歌手",40.0,crate::lyrics::parse_lrc("[00:01]第一句歌词\n[00:06]第二句歌词\n[00:15]通知结束后跟随当前播放进度"));
        for _ in 0..60{f.app.t+=1.0/60.0;f.render(1.0,1.0,crate::taskbar_layout::Theme::Dark);}
        f.app.media.position=5.5;f.app.media.playing=false;f.app.t+=1.0/60.0;
        f.render(1.0,1.0,crate::taskbar_layout::Theme::Dark);
        f.app.media.position=6.1;f.app.t+=1.0/60.0;
        let (_,paused)=f.render(1.0,1.0,crate::taskbar_layout::Theme::Dark);
        assert!(paused.shapes.iter().any(|s|matches!(&s.shape,egui::Shape::Text(t)if t.galley.text()=="第二句歌词"&&t.opacity_factor>0.99)),"暂停时小幅跨句拖动也必须显示新句");
        f.app.media.playing=true;
        f.app.notification_debug.kind=0;f.app.emit_debug_notice();
        for _ in 0..45{f.app.t+=1.0/60.0;f.render(1.0,1.0,crate::taskbar_layout::Theme::Dark);}
        f.app.media.position=17.0;f.app.notice=None;
        for _ in 0..60{f.app.t+=1.0/60.0;let (frame,_)=f.render(1.0,1.0,crate::taskbar_layout::Theme::Dark);assert!(frame.hits.iter().all(|hit|matches!(hit.action.op,NoticeOp::Lyrics(_))),"old notification controls must not return; current lyrics may navigate");}
        let (_,out)=f.render(1.0,1.0,crate::taskbar_layout::Theme::Dark);
        assert!(out.shapes.iter().any(|s|matches!(&s.shape,egui::Shape::Text(t)if t.galley.text()=="通知结束后跟随当前播放进度")));
        assert!(!out.shapes.iter().any(|s|matches!(&s.shape,egui::Shape::Text(t)if t.galley.text()=="第一句歌词"||t.galley.text()=="第二句歌词")));
    }

    #[test]
    fn taskbar_actions_reject_stale_cards_and_simulated_volume_stays_local() {
        let _guard = crate::ui_tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut f = Fixture::new();
        f.app.emit_debug_notice();
        let old = key(f.app.notice.as_ref().unwrap());
        f.app.handle_taskbar_action(Action {
            key: old.clone(),
            op: NoticeOp::Volume(23),
        });
        assert_eq!(f.app.volume_ui, Some((23, false)));
        assert!(f.app.pending.is_empty());
        f.app.t += 1.0;
        f.app.notification_debug.kind = 2;
        f.app.emit_debug_notice();
        f.app.handle_taskbar_action(Action {
            key: old,
            op: NoticeOp::Primary,
        });
        assert_eq!(f.app.notice.as_ref().unwrap().title, "屏幕亮度");
        f.app.clear_debug_notices();
        f.app.alert("系统音量", "音量 20%", usize::MAX, false);
        f.app.tick_alerts();
        let id = key(f.app.notice.as_ref().unwrap());
        f.app.handle_taskbar_action(Action {
            key: id,
            op: NoticeOp::Volume(41),
        });
        assert_eq!(f.app.pending, vec![Cmd::SetVolume(41)]);
    }

    #[test]
    fn taskbar_debug_preserves_real_queue_and_clears_only_its_own_events() {
        let _guard = crate::ui_tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut f = Fixture::new();
        f.app.alert("系统音量", "音量 20%", usize::MAX, false);
        f.app.tick_alerts();
        let original = key(f.app.notice.as_ref().unwrap());
        f.app.notification_debug.kind = 21;
        f.app.emit_debug_notice();
        f.app.clear_debug_notices();
        f.app.tick_alerts();
        assert_eq!(key(f.app.notice.as_ref().unwrap()), original);
        assert!(!f.app.notice.as_ref().unwrap().simulated);
        assert_eq!(f.app.health_pending, [false, false]);
    }

    #[test]
    fn taskbar_debug_code_survives_full_frames_without_a_mail_account_and_expires() {
        let _guard = crate::ui_tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for taskbar in [false, true] {
            let mut f = Fixture::new();
            f.app.settings.mail_enabled = false;
            f.app.settings.mail_code_popup = false;
            f.app.settings.browser_minimal = false;
            f.app.settings.dock = model::Dock::Bottom;
            f.app.settings.pet = false;
            f.app.notification_debug.kind = 16;
            f.app.notification_debug.hold = false;
            f.app.notification_debug.duration = 2.0;
            f.app.emit_debug_notice();
            let at = f.app.t;
            let canvas = Rect::from_min_size(Pos2::ZERO, egui::vec2(1000.0, WIN_H));
            let spec = Spec {
                edge:crate::taskbar_layout::TaskbarEdge::Bottom, dpi_scale: 1.0,
                height_px: 40,
                max_width_px: 700,
                theme: crate::taskbar_layout::Theme::Dark,
                hovered: false,
                pressed: false,
            };
            for i in 1..=90 {
                let env = Env {
                    t: at + i as f64 / 60.0,
                    clock: "09:41".into(),
                    taskbar_spec: taskbar.then_some(spec),
                    taskbar_size: taskbar.then_some(egui::vec2(390.0, 40.0)),
                    ..Default::default()
                };
                let out = f.ctx.run(
                    egui::RawInput {
                        screen_rect: Some(canvas),
                        time: Some(env.t),
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default()
                            .frame(egui::Frame::NONE)
                            .show(ctx, |ui| {
                                let out = f.app.frame(ui, canvas, &env);
                                assert!(!out.cmds.iter().any(|cmd| matches!(cmd, Cmd::Copy(_))));
                                if taskbar {
                                    f.app.draw_taskbar_resident(ui, &env, spec);
                                }
                            });
                    },
                );
                assert!(
                    f.app.notice.as_ref().is_some_and(
                        |a| a.simulated && matches!(a.source, AlertSource::MailCode(..))
                    ),
                    "code lost on frame {i}, taskbar={taskbar}"
                );
                if i == 90 {
                    assert!(out.shapes.iter().any(|shape|matches!(&shape.shape,egui::Shape::Text(text)if text.galley.text()=="482916")),"no visible code in taskbar={taskbar}");
                }
            }
            f.app.t = at + 2.1;
            f.app.update_mail_code_alerts(&Env::default());
            f.app.tick_alerts();
            assert!(f.app.notice.is_none());
            assert!(!f.app.settings.mail_enabled && !f.app.settings.mail_code_popup);
        }
    }

    #[test]
    fn taskbar_real_code_still_requires_mail_item_and_debug_respects_screen_lock() {
        let _guard = crate::ui_tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut f = Fixture::new();
        f.app.notification_debug.kind = 16;
        f.app.emit_debug_notice();
        f.app.notice.as_mut().unwrap().simulated = false;
        f.app.update_mail_code_alerts(&Env::default());
        assert!(f.app.notice.is_none());
        f.app.emit_debug_notice();
        f.app.update_mail_code_alerts(&Env {
            screen_locked: true,
            ..Default::default()
        });
        assert!(f.app.notice.is_none());
        f.app.emit_debug_notice();
        f.app.update_mail_code_alerts(&Env {
            fullscreen_hidden: true,
            ..Default::default()
        });
        assert!(f.app.notice.is_none());
    }

    #[test]
    #[cfg(feature="sdk-js")]
    fn taskbar_pin_retention_keeps_visibility_guards_and_debug_clear_return_frame() {
        let _guard=crate::ui_tests::ENV_LOCK.lock().unwrap_or_else(|e|e.into_inner());
        let mut f=Fixture::new();f.app.settings.minimal=false;
        let spec=Spec {edge:crate::taskbar_layout::TaskbarEdge::Bottom, dpi_scale:1.0,height_px:40,max_width_px:700,theme:crate::taskbar_layout::Theme::Dark,hovered:false,pressed:false};
        let env=Env{taskbar_spec:Some(spec),..Default::default()};
        f.app.emit_debug_notice();f.app.hud_notice=f.app.notice.clone();f.app.hud_alpha=1.0;
        assert!(!f.app.plugin_pins_suppressed(&env));
        assert!(f.app.plugin_pins_suppressed(&Env::default()),"ordinary floating suppression keeps upstream behavior");
        for hidden in [Env{screen_locked:true,..env.clone()},Env{fullscreen_hidden:true,..env.clone()}] {
            assert!(f.app.plugin_pins_suppressed(&hidden));
        }
        f.app.taskbar_base_size=Some(egui::vec2(260.0,40.0));f.app.clear_debug_notices();
        assert!(f.app.notice.is_none());assert!(f.app.hud_notice.is_some());
        assert!(!f.app.plugin_pins_suppressed(&env));
        f.app.settings.minimal=true;assert!(f.app.plugin_pins_suppressed(&env));
    }

    #[test]
    #[ignore = "exports all notification cards for visual review"]
    fn taskbar_export_notification_cards() {
        let _guard = crate::ui_tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dest =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/taskbar-notice-visuals");
        std::fs::create_dir_all(&dest).unwrap();
        for theme in [
            crate::taskbar_layout::Theme::Light,
            crate::taskbar_layout::Theme::Dark,
        ] {
            for index in 0..CASES.len() {
                let mut f = Fixture::new();
                f.app.notification_debug.kind = index;
                f.app.emit_debug_notice();
                f.app.volume_a=0.65;
                let (frame, out) = f.render(1.0, 1.0, theme);
                let mut raster = crate::preview_raster::Raster::new(1000, 150);
                raster.update_textures(&out.textures_delta);
                raster.draw(
                    &f.ctx.tessellate(out.shapes, out.pixels_per_point),
                    out.pixels_per_point,
                );
                let mut pixels = Vec::new();
                raster.to_rgba8(&mut pixels);
                let image = image::RgbaImage::from_raw(1000, 150, pixels).unwrap();
                image::imageops::crop_imm(
                    &image,
                    frame.bounds.left().round() as u32,
                    frame.bounds.top().round() as u32,
                    frame.size_px[0],
                    frame.size_px[1],
                )
                .to_image()
                .save(dest.join(format!("{index:02}-{}.png", theme.key())))
                .unwrap();
            }
        }
    }
}
impl Default for DebugState {
    fn default() -> Self {
        Self {
            open: false,
            focus: false,
            kind: 0,
            lyric_position:0.0,lyric_playing:true,lyric_setting_at_send:false,lyric_at:0.0,
            value: 65,
            muted: false,
            title: "项目评审会议".into(),
            body: "这是一条模拟通知，可测试长文本与卡片变化。".into(),
            duration: 5.0,
            hold: true,
            running: false,
            next: 0.0,
            result: String::new(),
        }
    }
}
const CASES: &[&str] = &[
    "音量",
    "静音",
    "亮度",
    "大写开启",
    "大写关闭",
    "中文输入",
    "英文输入",
    "Wi-Fi 连接",
    "网络断开",
    "以太网",
    "接通电源",
    "电池供电",
    "低电量",
    "蓝牙连接及电量",
    "蓝牙断开",
    "蓝牙充电",
    "验证码",
    "会议提醒",
    "微信消息",
    "QQ 消息",
    "系统通知",
    "喝水提醒",
    "久坐提醒",
    "专注结束",
    "待办提醒",
    "新邮件",
    "插件完成通知",
    "插件状态/待确认",
    "未读来源叠放",
    "今日饮水目标达成",
    "音乐功能暂停",
    "操作结果提示",
    "同步歌词",
];
const DEBUG_PLUGIN: &str = "__daozai_notification_preview";

#[derive(Clone)]
pub(super) struct Badge {
    pub(super) label: String,
    pub(super) op: NoticeOp,
    pub(super) health: Option<HealthReminder>,
    pub(super) messenger: Option<Messenger>,
    pub(super) status: bool,
}

pub(super) fn key(a: &Alert) -> String {
    format!("{:?}:{}:{}:{}", a.source, a.title, a.at, a.simulated)
}

pub(super) fn strip_width(ctx:&egui::Context,target:f32,maximum:f32)->(f32,bool){super::taskbar_cards::spring_width(ctx,target,maximum)}

fn add_hit(hits: &mut Vec<Hit>, c: &Card, rect: Rect, op: NoticeOp, key: &str, interactive: bool) {
    let rect = Rect::from_min_max(
        c.pos(rect.left(), rect.top()),
        c.pos(rect.right(), rect.bottom()),
    );
    // A clipped button must never activate its invisible part during the width animation.
    if interactive && c.painter.clip_rect().expand(0.01).contains_rect(rect) {
        hits.push(Hit {
            rect: rect.intersect(c.painter.clip_rect()),
            action: Action {
                key: key.into(),
                op,
            },
        });
    }
}

impl App {
    pub fn open_notification_debug(&mut self) {
        self.notification_debug.open = true;
        self.notification_debug.focus = true;
    }
    pub fn notification_debug_ui(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.modifiers.ctrl && i.modifiers.shift && i.key_pressed(egui::Key::F10)) {
            self.open_notification_debug();
        }
        if !self.notification_debug.open {
            return;
        }
        let focus = std::mem::take(&mut self.notification_debug.focus);
        let mut send = false;
        let mut clear = false;
        ctx.show_viewport_immediate(egui::ViewportId::from_hash_of("notification-debug"),
            egui::ViewportBuilder::default().with_title("岛仔 · 通知与卡片调试")
                .with_inner_size([540.0,540.0]).with_min_inner_size([440.0,400.0])
                .with_icon(theme::app_icon()).with_active(focus),|ctx,_|{
            if focus {ctx.send_viewport_cmd(egui::ViewportCommand::Focus);}
            if ctx.input(|i|i.viewport().close_requested()) {self.notification_debug.open=false;clear=true;}
            egui::CentralPanel::default().show(ctx,|ui|{
                egui::ScrollArea::vertical().show(ui,|ui|{
                    ui.heading("收起卡片模拟");
                    ui.label("只模拟显示和交互反馈，不改变音量、亮度、设备、账号或健康记录。");
                    ui.separator();
                    let d=&mut self.notification_debug;
                    egui::ComboBox::from_id_salt("debug-case").selected_text(CASES[d.kind]).width(280.0).show_ui(ui,|ui|{
                        for (i,label) in CASES.iter().enumerate(){ui.selectable_value(&mut d.kind,i,*label);}
                    });
                    let value_changed=ui.add(egui::Slider::new(&mut d.value,0..=100).text("模拟读数 %")).changed();
                    let mute_changed=ui.checkbox(&mut d.muted,"静音").changed();
                    send|=(value_changed||mute_changed)&&d.kind<=2;
                    if d.kind==32 {
                        send|=ui.checkbox(&mut d.lyric_playing,"播放歌词模拟").changed();
                        send|=ui.add(egui::Slider::new(&mut d.lyric_position,0.0..=30.0).text("歌词进度 秒")).changed();
                    }
                    ui.label("标题 / 设备名 / 发送方");ui.text_edit_singleline(&mut d.title);
                    ui.label("正文 / 自定义状态文字");ui.text_edit_multiline(&mut d.body);
                    ui.add(egui::Slider::new(&mut d.duration,2.0..=20.0).text("停留秒数"));
                    ui.checkbox(&mut d.hold,"保持显示，直到下一条或清除（逐项播放时按停留秒数）");
                    ui.horizontal(|ui|{
                        send|=ui.button("发送模拟通知").clicked();
                        if ui.button(if d.running{"停止逐项播放"}else{"逐项播放全部"}).clicked(){d.running=!d.running;d.next=0.0;}
                        if ui.button("清除模拟").clicked(){clear=true;}
                    });
                    ui.separator();
                    if let Some(status)=&self.taskbar_preview_status {ui.label(status);}
                    ui.label(format!("共 {} 种输入。拖动读数可连续观察喇叭、太阳和进度条。",CASES.len()));
                    ui.label("任务栏中的按钮可点击；模拟事件只记录结果。关闭此窗口会清除模拟，真实通知继续保留。");
                    if !d.result.is_empty(){ui.label(&d.result);}
                });
            });
        });
        if clear {
            self.clear_debug_notices();
        }
        if send {
            self.emit_debug_notice();
        }
        if send || clear {
            ctx.request_repaint_of(egui::ViewportId::ROOT);
        }
        if self.notification_debug.running {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }
    pub(super) fn tick_notification_debug(&mut self) {
        let d=&mut self.notification_debug;
        if d.open&&d.lyric_playing&&d.kind==32&&d.lyric_at>0.0{d.lyric_position+=(self.t-d.lyric_at).clamp(0.0,0.1);}
        d.lyric_at=self.t;
        if self.notification_debug.open
            && self.notification_debug.running
            && self.t >= self.notification_debug.next
        {
            self.emit_debug_notice();
            self.notification_debug.kind = (self.notification_debug.kind + 1) % CASES.len();
        }
    }
    fn clear_debug_notices(&mut self) {
        self.notification_debug.running = false;
        self.alerts.retain(|a| !a.simulated);
        if self.notice.as_ref().is_some_and(|a| a.simulated) {
            self.notice = None;
        }
        // Taskbar return uses this existing outgoing frame until the complete resident
        // group fits. It is non-interactive and the ordinary HUD fade releases it.
        // Ordinary and taskbar views both retain the outgoing visual until their fade ends.
        #[cfg(windows)]
        self.taskbar_debug_plugin(DEBUG_PLUGIN, None);
        self.notification_debug.result = "模拟已清除".into();
    }
    fn emit_debug_notice(&mut self) {
        self.notification_debug.lyric_setting_at_send=self.settings.island_lyrics;
        let d = &self.notification_debug;
        let kind = d.kind;
        let value = d.value;
        let title = d.title.clone();
        let body = d.body.clone();
        let mut a = Alert {
            simulated: true,
            title: String::new(),
            body: body.clone(),
            source: AlertSource::Internal,
            page: usize::MAX,
            at: self.t,
            duration: if d.hold && !d.running {
                3600.0
            } else {
                d.duration
            },
            bluetooth: None,
            meeting: None,
            unread: None,
        };
        let (name, text, page) = match kind {
            0 | 1 => {
                let muted = d.muted || kind == 1;
                self.volume_ui = Some((value, muted));
                (
                    "系统音量",
                    if muted {
                        "已静音".into()
                    } else {
                        format!("音量 {value}%")
                    },
                    usize::MAX,
                )
            }
            2 => ("屏幕亮度", format!("亮度 {value}%"), usize::MAX),
            3 | 4 => (
                "大写锁定",
                if kind == 3 { "已开启" } else { "已关闭" }.into(),
                usize::MAX,
            ),
            5 | 6 => (
                "键盘输入语言",
                if kind == 5 { "中文" } else { "英语" }.into(),
                usize::MAX,
            ),
            7 | 8 | 9 => (
                "网络连接",
                match kind {
                    7 => "Wi-Fi · 网络已连接",
                    8 => "Wi-Fi · 网络已断开",
                    _ => "以太网 · 网络已连接",
                }
                .into(),
                usize::MAX,
            ),
            10 => ("电源已连接", format!("电量 {value}%"), usize::MAX),
            11 => ("已切换电池供电", format!("电量 {value}%"), usize::MAX),
            12 => ("电量偏低", format!("剩余电量 {value}%"), usize::MAX),
            13 | 14 | 15 => {
                a.bluetooth = Some((crate::bt::DeviceKind::Headphones, kind != 14));
                (
                    "蓝牙设备",
                    format!(
                        "{} · {}",
                        title,
                        match kind {
                            13 => format!("电量 {value}%"),
                            14 => "已断开".into(),
                            _ => format!("开始充电 · {value}%"),
                        }
                    ),
                    BLUETOOTH_PAGE,
                )
            }
            16 => {
                a.source = AlertSource::MailCode("debug".into(), 0);
                ("新邮件", "验证码 482916".into(), MAIL_PAGE)
            }
            17 => {
                let start = chrono::Local::now() + chrono::Duration::minutes(5);
                a.meeting = Some((
                    crate::mail::Meeting {
                        all_day: false,
                        title: title.clone(),
                        start: start.timestamp(),
                        end: None,
                        at: start.format("%m-%d %H:%M").to_string(),
                        uid: "debug-meeting".into(),
                    },
                    "模拟日程".into(),
                ));
                ("会议提醒", body.clone(), CALENDAR_PAGE)
            }
            18 | 19 => {
                let source = if kind == 18 {
                    Messenger::Wechat
                } else {
                    Messenger::Qq
                };
                a.source = AlertSource::Messenger(source);
                (source.name(), body.clone(), usize::MAX)
            }
            20 => {
                a.source = AlertSource::External("debug".into());
                ("系统通知", body.clone(), usize::MAX)
            }
            21 => ("喝水时间到了", body.clone(), WATER_PAGE),
            22 => (SIT_TITLE, body.clone(), WATER_PAGE),
            23 => ("专注计时", "专注结束，休息一下".into(), FOCUS_PAGE),
            24 => ("待办到时间了", title.clone(), TODO_PAGE),
            25 => ("新邮件", body.clone(), MAIL_PAGE),
            26 | 27 => {
                #[cfg(windows)]
                {
                    a.source = AlertSource::Plugin {
                        source: DEBUG_PLUGIN.into(),
                        id: "preview".into(),
                    };
                }
                (
                    if kind == 26 {
                        "插件任务完成"
                    } else {
                        "插件等待确认"
                    },
                    body.clone(),
                    usize::MAX,
                )
            }
            28 => ("未读来源叠放", body.clone(), usize::MAX),
            29 => ("今日饮水目标达成", body.clone(), WATER_PAGE),
            30 => ("岛仔已暂停音乐功能", body.clone(), MUSIC_PAGE),
            31 => ("操作结果提示", body.clone(), usize::MAX),
            _ => ("同步歌词", body.clone(), MUSIC_PAGE),
        };
        a.title = name.into();
        a.body = text;
        a.page = page;
        #[cfg(windows)]
        self.taskbar_debug_plugin(
            DEBUG_PLUGIN,
            if matches!(kind, 26 | 27) {
                Some((kind == 27, a.title.clone(), body))
            } else {
                None
            },
        );
        self.notification_debug.next = self.t + self.notification_debug.duration + 0.35;
        self.notification_debug.result = format!("已发送：{}", CASES[kind]);
        self.enqueue_alert(a, false);
    }

    pub(super) fn taskbar_badges(&self) -> Vec<Badge> {
        let mut badges: Vec<_> = self
            .pending_messengers
            .iter()
            .enumerate()
            .map(|(index, u)| Badge {
                label: u.source.name().into(),
                op: NoticeOp::Messenger(index),
                health: None,
                messenger: Some(u.source),
                status: false,
            })
            .collect();
        for health in self.health_badges() {
            badges.push(Badge {
                label: health.label().into(),
                op: NoticeOp::Health(health as usize),
                health: Some(health),
                messenger: None,
                status: false,
            });
        }
        #[cfg(windows)]
        for (label, source, id, status) in self.taskbar_plugin_badges() {
            badges.push(Badge {
                label,
                op: NoticeOp::Plugin(source, id),
                health: None,
                messenger: None,
                status,
            });
        }
        if badges.is_empty() && self.notification_bell().is_some() {
            badges.push(Badge {
                label: "新通知".into(),
                op: NoticeOp::Unread,
                health: None,
                messenger: None,
                status: false,
            });
        }
        badges
    }
    pub(super) fn paint_taskbar_badges(
        &self,
        ui: &egui::Ui,
        painter: &egui::Painter,
        origin: Pos2,
        k: f32,
        height: f32,
        width: f32,
        badges: &[Badge],
        hits: &mut Vec<Hit>,
        interactive: bool,
    ) {
        let count = badges.len().min(5);
        let c = Card {
            ui,
            painter: painter.clone(),
            origin,
            s: k,
            live: false,
        };
        let mut active_nodes=Vec::new();
        for (i, badge) in badges.iter().take(count).enumerate() {
            let target=width-10.0-(count-i)as f32*28.0+14.0;
            let node_key=format!("badge:{:?}",badge.op);active_nodes.push(node_key.clone());
            let (x,_,shown,_)=super::taskbar_motion::position(ui.ctx(),&node_key,target,26.0);
            if x < 14.0 {
                continue;
            }
            let icon=c.shifted(x,0.0).faded(shown);
            super::taskbar_motion::visual(&icon,&node_key,&format!("{}:{}",badge.label,badge.status),true,|c|{
            let x=0.0;
            if i == 4 && badges.len() > 5 {
                c.centered_text(x, height / 2.0, "…", 14.0, W::Bold, theme::WHITE, H::Center);
            } else if let Some(source) = badge.messenger {
                crate::extras::messenger_icon(
                    &c.scaled(x, height / 2.0, 0.7),
                    x,
                    height / 2.0,
                    source,
                );
            } else if let Some(health) = badge.health {
                health.icon(&c, x, height / 2.0, 0.65);
            } else {
                paint::bell(&c, x, height / 2.0, theme::WHITE, 0.0);
            }
            c.circle(
                x + 7.0,
                height / 2.0 - 8.0,
                2.3,
                if badge.status {
                    theme::CYAN
                } else {
                    theme::RED_TOP
                },
            );
            });
            add_hit(
                hits,
                &c,
                Rect::from_min_size(egui::pos2(x - 13.0, 0.0), egui::vec2(26.0, height)),
                if i == 4 && badges.len() > 5 {
                    NoticeOp::Unread
                } else {
                    badge.op.clone()
                },
                &self.taskbar_badge_key(),
                interactive&&shown>0.98,
            );
        }
        super::taskbar_motion::finish(&c,"badge:",&active_nodes);
    }
    pub(super) fn taskbar_badge_key(&self) -> String {
        format!(
            "badges:{:?}:{:?}:{:?}",
            self.pending_messengers,
            self.health_pending,
            {
                #[cfg(windows)]
                {
                    self.taskbar_plugin_badges()
                }
                #[cfg(not(windows))]
                {
                    Vec::<(String, String, String, bool)>::new()
                }
            }
        )
    }

    /// Revalidate the key from the exact bitmap the user clicked, on the existing UI thread.
    pub fn handle_taskbar_action(&mut self, action: Action) {
        // Resident navigation is validated separately with the current egui context.
        if matches!(action.op, NoticeOp::Resident(_)|NoticeOp::Lyrics(_)) { return; }
        let current = self.notice.clone();
        let badge = action.key == self.taskbar_badge_key();
        let Some(a) = current.filter(|a| key(a) == action.key).or_else(|| {
            badge.then(|| Alert {
                simulated: matches!(&action.op,NoticeOp::Plugin(source,_)if source==DEBUG_PLUGIN),
                title: String::new(),
                body: String::new(),
                source: AlertSource::Internal,
                page: usize::MAX,
                at: self.t,
                duration: 0.0,
                bluetooth: None,
                meeting: None,
                unread: None,
            })
        }) else {
            return;
        };
        if matches!(
            action.op,
            NoticeOp::Volume(_) | NoticeOp::VolumeStep(_) | NoticeOp::ToggleMute
        ) {
            if let Some(notice) = self.notice.as_mut() {
                notice.duration = notice.duration.max(self.t - notice.at + 2.5);
            }
        }
        if a.simulated {
            self.notification_debug.result = format!("模拟交互：{:?}（未执行实际操作）", action.op);
            match action.op {
                NoticeOp::Volume(v) => {
                    self.volume_ui = Some((v.min(100), false));
                    self.notice.as_mut().unwrap().body = format!("音量 {}%", v.min(100));
                }
                NoticeOp::VolumeStep(step) => {
                    let (v, _) = self.volume_ui.unwrap_or((0, false));
                    self.volume_ui = Some(((v as i32 + step).clamp(0, 100) as u32, false));
                }
                NoticeOp::ToggleMute => {
                    let (v, m) = self.volume_ui.unwrap_or((0, false));
                    self.volume_ui = Some((v, !m));
                }
                _ => {
                    self.notice = None;
                }
            }
            return;
        }
        match action.op {
            NoticeOp::Volume(v) => {
                self.volume_ui = Some((v.min(100), false));
                self.volume_quiet_until = self.t + 0.9;
                self.pending.push(Cmd::SetVolume(v.min(100)));
            }
            NoticeOp::VolumeStep(step) => {
                let (v, _) = self.volume_ui.unwrap_or((0, false));
                let v = (v as i32 + step).clamp(0, 100) as u32;
                self.volume_ui = Some((v, false));
                self.volume_quiet_until = self.t + 0.9;
                self.pending.push(Cmd::SetVolume(v));
            }
            NoticeOp::ToggleMute => {
                let (v, m) = self.volume_ui.unwrap_or((0, false));
                self.volume_ui = Some((v, !m));
                self.volume_quiet_until = self.t + 0.9;
                self.pending.push(Cmd::ToggleMute);
            }
            NoticeOp::Resident(_)|NoticeOp::Lyrics(_) => {},
            NoticeOp::Dismiss => {
                self.notice = None;
            }
            NoticeOp::Unread => {
                if self.unread_count() == 0 && self.module_on(MAIL_PAGE) {
                    self.show_page(MAIL_PAGE);
                } else {
                    self.reveal_unread();
                }
                self.open_from_taskbar_preview();
            }
            NoticeOp::Health(index) => {
                if let Some(health) = HealthReminder::ALL.get(index) {
                    self.confirm_health_reminder(*health);
                }
            }
            NoticeOp::Messenger(index) => {
                if let Some(unread) = self.pending_messengers.get(index) {
                    self.pending.push(Cmd::ViewMessenger(*unread));
                }
            }
            NoticeOp::Plugin(source, id) => {
                #[cfg(windows)]
                {
                    let mut cmds = Vec::new();
                    self.taskbar_open_plugin(&source, &id, true, &mut cmds);
                    self.pending.extend(cmds);
                    self.open_from_taskbar_preview();
                }
            }
            NoticeOp::Primary | NoticeOp::Secondary | NoticeOp::Details => {
                let secondary = action.op == NoticeOp::Secondary;
                if let Some(health) = a.health() {
                    if secondary {
                        self.confirm_health_reminder(health);
                    } else if health == HealthReminder::Water {
                        self.drink_water();
                    } else {
                        self.stood_up();
                    }
                    self.notice = None;
                } else if secondary {
                    if let Some(source) = a.messenger() {
                        if source.adapter().dismiss_unread {
                            if let Some(unread) = a.unread {
                                self.discard_unread(unread);
                            }
                        }
                    }
                    self.notice = None;
                    self.notification_bell_until = 0.0;
                } else if let AlertSource::MailCode(account, uid) = &a.source {
                    if let Some(code) = self
                        .mail
                        .alert_code_item(
                            account,
                            *uid,
                            self.t,
                            self.settings.mail_code_hide_seconds,
                        )
                        .and_then(|item| item.code.clone())
                    {
                        self.code_copied(&code);
                        self.pending.push(Cmd::Copy(code));
                        self.notice = None;
                    }
                } else if let Some((meeting, _)) = a.meeting {
                    self.notice = None;
                    self.open_calendar(Some(meeting));
                    self.open_from_taskbar_preview();
                } else if let Some(source) = a.messenger() {
                    self.pending.push(Cmd::ViewMessenger(
                        a.unread.unwrap_or_else(|| self.latest_unread(source)),
                    ));
                } else {
                    #[cfg(windows)]
                    if let AlertSource::Plugin { source, id } = &a.source {
                        let mut cmds = Vec::new();
                        self.taskbar_open_plugin(
                            source,
                            id,
                            action.op == NoticeOp::Details,
                            &mut cmds,
                        );
                        self.pending.extend(cmds);
                        self.open_from_taskbar_preview();
                        return;
                    }
                    if a.title == "电量偏低" || matches!(a.source, AlertSource::External(_)) {
                        self.notice = None;
                    } else if a.page == FOCUS_PAGE {
                        self.pomo.running = true;
                        self.notice = None;
                    } else if a.page < PAGE_NAMES.len() {
                        self.show_page(a.page);
                        self.open_from_taskbar_preview();
                    }
                }
            }
        }
    }
}
