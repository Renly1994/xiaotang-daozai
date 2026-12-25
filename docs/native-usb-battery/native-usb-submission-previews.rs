use super::*;
use std::{path::Path, sync::{Arc, Mutex}};

fn sample_devices() -> Vec<Device> {
    [("VID_35BB&PID_D00E",70),("VID_36B0&PID_3071",37),("VID_36B0&PID_3075",38)]
        .into_iter().map(|(id,level)| {
            let mut device=crate::bt::native_receiver_fixture(id,level);
            device.reading.as_mut().unwrap().charging=Some(id.ends_with("3075"));
            device
        }).collect()
}

fn caption(ctx:&egui::Context,y:f32) {
    ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground,egui::Id::new("synthetic-caption")))
        .text(egui::pos2(320.0,y),egui::Align2::CENTER_CENTER,
            "合成数据 · 投稿界面示例 · 非实机读数",egui::FontId::proportional(13.0),egui::Color32::from_gray(205));
}

fn save(dest:&Path,name:&str,raster:&mut crate::preview_raster::Raster,ctx:&egui::Context,out:egui::FullOutput) {
    raster.update_textures(&out.textures_delta);
    raster.buf.fill([0.10,0.11,0.14,1.0]);
    raster.draw(&ctx.tessellate(out.shapes,out.pixels_per_point),out.pixels_per_point);
    let mut rgba=Vec::new();raster.to_rgba8(&mut rgba);
    image::save_buffer(dest.join(name),&rgba,raster.w as u32,raster.h as u32,image::ColorType::Rgba8).unwrap();
}

fn page(dest:&Path,name:&str,focus:Option<usize>,resident:bool) {
    let mut h=H::new();
    h.ctx.set_pixels_per_point(2.0);
    h.app.settings.pet=false;
    h.app.settings.skin=crate::model::Skin::Classic;
    h.app.settings.bluetooth_notifications=false;
    h.app.settings.bluetooth_battery_notifications=false;
    h.receivers=sample_devices();
    if resident {
        h.app.settings.bluetooth_resident_custom=true;
        h.app.settings.bluetooth_pinned=h.receivers.iter().take(2).map(|d|d.id.clone()).collect();
    } else {
        h.app.show_page(BLUETOOTH_PAGE);
        h.app.wireless_focus=focus.map(|i|h.receivers[i].id.clone());
    }
    let height=if resident {104.0} else {254.0};
    let mut raster=crate::preview_raster::Raster::new(1280,(height*2.0) as usize);
    for frame in 0..70 {
        let t=frame as f64/60.0;
        let env=Env{t,clock:"10:24:00".into(),today:"2026-11-18".into(),date:"11月18日 周三".into(),
            bt_ready:true,receivers:h.receivers.clone(),cursor:(!resident).then(||H::local(200.0,100.0)),..Default::default()};
        let out=h.ctx.run(egui::RawInput{screen_rect:Some(Rect::from_min_size(Pos2::ZERO,egui::vec2(640.0,height))),time:Some(t),..Default::default()},|ctx| {
            egui::CentralPanel::default().frame(egui::Frame::new()).show(ctx,|ui| {
                h.app.frame(ui,Rect::from_min_size(Pos2::ZERO,egui::vec2(WIN_W,WIN_H)),&env);
            });
            caption(ctx,height-18.0);
        });
        raster.update_textures(&out.textures_delta);
        if frame==69 {
            let labels=out.shapes.iter().filter_map(|s|if let egui::Shape::Text(t)=&s.shape {Some(t.galley.text())}else{None}).collect::<Vec<_>>();
            if !resident {assert!(labels.iter().any(|s|s.contains(&focus.map_or("70%".to_owned(),|i|format!("{}%",[70,37,38][i])))),"{name}: fixture percent must reach UI");}
            if focus==Some(2) {assert!(labels.iter().any(|s|s.contains("USB 有线电量")),"wired source must render");}
            save(dest,name,&mut raster,&h.ctx,out);
        }
    }
}

fn matching(dest:&Path,name:&str,wired_only:bool) {
    let mut h=H::new();
    h.ctx.set_pixels_per_point(2.0);
    h.app.settings.settings_theme=crate::settings_theme::SettingsTheme::Dark;
    h.app.settings.visible_pages[BLUETOOTH_PAGE]=true;
    h.app.wireless_devices=if wired_only {vec![sample_devices().remove(2)]} else {sample_devices()};
    let rows=if wired_only {Vec::new()} else {
        h.app.wireless_devices.iter().take(2).enumerate().map(|(i,d)|crate::bt::Candidate{
            id:d.id.clone(),name:d.name.clone(),known:true,
            usb:["35BB:D00E","36B0:3071"][i].into(),
            route:["HecateEx7Ultra","WobRainy75V2"][i].into(),
            hid:vec![["---FF1C-0092","---FF60-0061"][i].into()],
        }).collect()
    };
    // Fixture for the existing settings view; production candidate filtering has separate regressions.
    h.app.plugins.submission_seed_match(rows);
    h.app.open_settings();h.ctx.set_embed_viewports(false);
    let output=Arc::new(Mutex::new(None));let capture=output.clone();
    egui::Context::set_immediate_viewport_renderer(move|ctx,mut viewport| {
        let id=viewport.ids.this;
        let out=ctx.run(egui::RawInput{viewport_id:id,focused:true,
            screen_rect:Some(Rect::from_min_size(Pos2::ZERO,egui::vec2(690.0,920.0))),
            viewports:std::iter::once((id,egui::ViewportInfo{focused:Some(true),..Default::default()})).collect(),
            ..Default::default()},|ctx| {
                (viewport.viewport_ui_cb)(ctx);caption(ctx,900.0);
            });
        *capture.lock().unwrap()=Some(out);
    });
    let mut raster=crate::preview_raster::Raster::new(1380,1840);
    for frame in 0..8 {
        h.app.settings_tab=crate::extras::SETTINGS_TAB_WIRELESS;
        let _=h.ctx.run(Default::default(),|ctx|h.app.settings_ui(ctx,false));
        let out=output.lock().unwrap().take().expect("settings viewport must render");
        raster.update_textures(&out.textures_delta);
        if frame==7 {
            let labels=out.shapes.iter().filter_map(|s|if let egui::Shape::Text(t)=&s.shape {Some(t.galley.text())}else{None}).collect::<Vec<_>>();
            assert!(!labels.iter().any(|s|s.contains("电量未知")||s.contains("36B0:3075")||s.contains("FIXTURE")));
            if wired_only {assert!(labels.iter().any(|s|s.contains("插入 2.4G 接收器")),"empty receiver fixture should show receiver hint: {labels:?}");}
            else {assert!(labels.iter().any(|s|s.contains("已识别 2 个接收器 · 2 个读到电量")),"{labels:?}");}
            save(dest,name,&mut raster,&h.ctx,out);
        }
    }
}

#[test]
#[ignore="Explicit offline synthetic PR screenshot export; not a hardware test"]
fn export_native_usb_submission_screenshots() {
    let dest=std::path::PathBuf::from(std::env::var_os("DAOZAI_SUBMISSION_PREVIEW_DIR").expect("Set output directory"));
    let _guard=ENV_LOCK.lock().unwrap_or_else(|e|e.into_inner());
    std::fs::create_dir_all(&dest).unwrap();
    page(&dest,"01-device-list.png",None,false);
    page(&dest,"02-hecate-detail.png",Some(0),false);
    page(&dest,"03-rainy75-wireless-detail.png",Some(1),false);
    page(&dest,"04-rainy75-wired-detail.png",Some(2),false);
    page(&dest,"05-wireless-resident.png",None,true);
    matching(&dest,"06-matching-mixed.png",false);
    matching(&dest,"07-matching-wired-only.png",true);
}
