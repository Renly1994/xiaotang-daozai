//! Upright taskbar presentations; all readings, actions and lifecycle still belong to App.
use super::*;
use crate::taskbar_layout::{self,Action,Frame,Hit,NoticeOp,Spec,TaskbarEdge};
use super::taskbar_cards::{Kind,NoticeView};

fn lines(c:&Card,text:&str,width:f32,size:f32,limit:usize)->Vec<String> {
    let all=c.wrap(text,size,W::Semibold,width.max(8.0),usize::MAX);
    let mut shown:Vec<_>=all.iter().take(limit).cloned().collect();
    if all.len()>limit {if let Some(last)=shown.last_mut(){
        while c.text_w(&format!("{last}…"),size,W::Semibold)>width && !last.is_empty(){last.pop();}
        last.push('…');
    }}
    shown
}
fn text_lines(c:&Card,text:&[String],cx:f32,top:f32,size:f32,color:Color32) {
    for (i,line) in text.iter().enumerate(){c.centered_text(cx,top+size/2.0+i as f32*(size+4.0),line,size,W::Semibold,color,H::Center);}
}
fn vhit(hits:&mut Vec<Hit>,c:&Card,rect:Rect,key:&str,op:NoticeOp,enabled:bool) {
    let rect=Rect::from_min_max(c.pos(rect.left(),rect.top()),c.pos(rect.right(),rect.bottom()));
    if enabled && c.painter.clip_rect().expand(0.05).contains_rect(rect) {hits.push(Hit{rect,action:Action{key:key.into(),op}});}
}
fn button(hits:&mut Vec<Hit>,c:&Card,y:f32,width:f32,label:&str,key:&str,op:NoticeOp,live:bool) {
    let rect=Rect::from_min_size(egui::pos2(3.0,y),egui::vec2((width-6.0).max(1.0),26.0));
    c.fill(rect.left(),rect.top(),rect.width(),rect.height(),5.0,paint::alpha(theme::WHITE,0.12));
    let font=(12.0*((width-8.0)/c.text_w(label,12.0,W::Semibold)).min(1.0)).max(9.0);
    c.centered_text(width/2.0,y+13.0,label,font,W::Semibold,theme::WHITE,H::Center);
    vhit(hits,c,rect,key,op,live);
}
fn notice_height(c:&Card,v:&NoticeView,width:f32)->f32 {
    let inner=(width-8.0).max(12.0);
    let title=lines(c,&v.title,inner,if v.kind==Kind::Code{26.0}else{14.0},if v.kind==Kind::Code{12}else{3});
    if v.kind==Kind::Code {18.0+title.len() as f32*30.0+if v.primary.is_empty(){0.0}else{34.0}}
    else {36.0+title.len() as f32*18.0+lines(c,&v.detail,inner,14.0,4).len() as f32*18.0
        +if v.kind==Kind::Hud{72.0}else{(if v.primary.is_empty(){0.0}else{32.0})+if v.secondary.is_some(){32.0}else{0.0}}}
}

impl App {
    pub(super) fn draw_taskbar_vertical(&mut self,ui:&egui::Ui,env:&Env,spec:Spec,transition:Option<(Rect,f32)>)->Option<Frame> {
        if !spec.dpi_scale.is_finite()||spec.dpi_scale<=0.0{return None;}
        let ctx=ui.ctx();let ppp=ctx.pixels_per_point();let k=spec.dpi_scale/ppp;
        let width=spec.height_dip();let maximum=spec.width_dip().min((ui.max_rect().height()-4.0/ppp)/k).max(28.0);
        let opacity=transition.map_or(1.0,|(_,p)|1.0-smoothstep(0.12,0.45,p));
        let layer=egui::LayerId::new(egui::Order::Foreground,egui::Id::new("taskbar-resident"));
        let mut painter=ctx.layer_painter(layer);
        if transition.is_none(){ctx.graphics_mut(|g|{
            for id in [ui.layer_id(),layer] {let list=g.entry(id);for i in 0..list.next_idx().0 {list.reset_shape(egui::layers::ShapeIdx(i));}}
        });}
        painter.multiply_opacity(opacity);
        let measure=Card{ui,painter:painter.clone(),origin:Pos2::ZERO,s:k,live:false};
        let active=self.taskbar_current_notice();
        let notice_layers=self.taskbar_notice_layers(ctx,active.as_ref(),opacity<0.001);
        let notice_mix=notice_layers.iter().map(|l|l.motion.pos.clamp(0.0,1.0)).sum::<f32>().min(1.0);
        let (lyric,music_mix,music_moving)=super::taskbar_lyrics::music_transition(ctx,self.collapsed_lyric_sample());
        let badges=self.taskbar_badges();let badge_count=badges.len().min(5).min(((maximum-28.0).max(0.0)/32.0).floor() as usize);
        let badge_space=badge_count as f32*32.0;
        let mut layout=self.resident.target.clone();
        if layout.x[bar::BLUETOOTH].is_none()&&!self.wireless_resident().is_empty(){layout.append_bluetooth(self.wireless_bar_width());}
        let mut ordered:Vec<_>=layout.x.iter().enumerate().filter_map(|(slot,x)|x.map(|x|(slot,x))).collect();
        ordered.sort_by(|a,b|a.1.total_cmp(&b.1));
        let mut items=Vec::new();
        for (slot,_) in ordered {
            let h=match slot {
                bar::CLOCK=>(if self.settings.clock_seconds{66.0}else{46.0})+if self.settings.resident_date!=model::ResidentDate::Off{40.0}else{0.0},
                bar::PET=>36.0,bar::WEATHER=>54.0,bar::PERFORMANCE=>self.taskbar_vertical_performance_height(),
                bar::BLUETOOTH=>self.wireless_resident().len() as f32*56.0,
                bar::BATTERY=>42.0,bar::MUSIC=>28.0,bar::FOCUS=>42.0,bar::BELL=>28.0,
                _=>58.0,
            };
            items.push((slot,h));
        }
        let lengths:Vec<_>=items.iter().map(|(_,h)|*h).collect();
        let fit=taskbar_layout::fit_prefix(&lengths,&vec![8.0;items.len().saturating_sub(1)],(maximum-badge_space).max(28.0))?;
        let resident_len=(fit.width+badge_space).min(maximum);
        let view=active.as_ref().map(|a|self.taskbar_vertical_view(&measure,a));
        let desired=if let Some(v)=&view {notice_height(&measure,v,width)+badge_space}
            else if music_mix>0.001 {(if self.pet_enabled(){40.0}else{0.0})+128.0+32.0+badge_space}
            else{resident_len};
        let (length,moving)=super::taskbar_cards::spring_width(ctx,desired,maximum);
        let size_px=[spec.height_px,(length*spec.dpi_scale).ceil() as u32];
        let origin=transition.map_or_else(||egui::pos2((ui.max_rect().left()*ppp).round()/ppp+2.0/ppp,(ui.max_rect().top()*ppp).round()/ppp+2.0/ppp),|(panel,p)| {
            let x=if spec.edge==TaskbarEdge::Left{panel.left()}else{panel.right()-width*k};
            egui::pos2(x,lerp(panel.center().y-length*k/2.0,panel.center().y-length*k/2.0,p))
        });
        let bounds=Rect::from_min_size(origin,egui::vec2(size_px[0] as f32/ppp,size_px[1] as f32/ppp));
        let radius=spec.corner_radius_px()/ppp;
        if transition.is_none(){
            painter.rect_filled(bounds,radius,spec.fill_with_opacity(if spec.hovered{1.0}else{0.0},self.settings.taskbar_background_opacity));
            painter.rect_stroke(bounds,radius,egui::Stroke::new(1.0/ppp,spec.border_with_opacity(self.settings.taskbar_background_opacity)),egui::StrokeKind::Inside);
        }
        let from=crate::skin_paint::shape_count(ctx,layer);
        let content_bottom=(length-badge_space).max(0.0);
        let content=Rect::from_min_size(origin,egui::vec2(width*k,content_bottom*k)).intersect(bounds);
        let c=Card{ui,painter:painter.with_clip_rect(content),origin,s:k,live:false};
        let live=transition.is_none()&&!moving&&opacity>0.97;
        let mut hits=Vec::new();
        let show_resident=(1.0-notice_mix)*(1.0-music_mix)*smoothstep((resident_len-8.0).max(0.0),resident_len,length);
        if show_resident>0.001 {
            let c=c.faded(show_resident);let mut cursor=6.0;let mut nodes=Vec::new();
            #[cfg(feature="sdk-js")]
            let pins:Vec<_>=layout.pinned_slots().collect();
            for &(slot,h) in items.iter().take(fit.count) {
                let key=self.taskbar_resident_key(slot);nodes.push(key.clone());
                let (center,_,alpha,_)=super::taskbar_motion::position(ctx,&key,cursor+h/2.0,h);
                let cc=c.faded(alpha).shifted(0.0,center-h/2.0).clipped(0.0,0.0,width,h);
                self.paint_taskbar_vertical_item(&cc,slot,width,h,env,&layout);
                #[cfg(feature="sdk-js")]
                if let Some(index)=pins.iter().position(|pin|*pin==slot) {
                    if let Some(display)=self.pinned_displays.get(index) {
                        {
                            let theme=self.pinned_canvas_theme();
                            let (_,delay,animating)=display.draw(&cc,width/2.0,h/2.0,(width-4.0).max(8.0),true,theme);
                            self.pinned_frame.include(delay,animating);
                            if let Some(delay)=delay{ctx.request_repaint_after(delay);}
                        }
                    }
                }
                vhit(&mut hits,&cc,Rect::from_min_size(Pos2::ZERO,egui::vec2(width,h)),&key,NoticeOp::Resident(slot),live&&show_resident>0.97&&alpha>0.97);
                cursor+=h+8.0;
            }
            super::taskbar_motion::finish(&c,"resident:",&nodes);
            if fit.overflow||items.is_empty(){
                c.centered_text(width/2.0,(content_bottom-14.0).max(12.0),"…",18.0,W::Semibold,theme::WHITE,H::Center);
            }
        }
        for layer in &notice_layers {
            if layer.motion.pos<=0.001{continue;}
            let cc=c.faded(layer.motion.pos).shifted(0.0,layer.offset.pos);
            let v=self.taskbar_vertical_view(&cc,&layer.alert);
            let enabled=live&&active.as_ref().is_some_and(|a|super::taskbar_cards::signature(a)==super::taskbar_cards::signature(&layer.alert))&&layer.motion.pos>0.97;
            if notice_height(&cc,&v,width)>content_bottom {
                // A whole-card fallback is preferable to clipped controls or unreadable text.
                cc.centered_text(width/2.0,content_bottom/2.0,"…",18.0,W::Semibold,theme::WHITE,H::Center);
            }else{self.paint_taskbar_vertical_notice(&cc,&layer.alert,&v,width,&mut hits,enabled);}
        }
        if let Some(sample)=lyric.filter(|_|music_mix>0.001&&notice_mix<0.999) {
            let cc=c.faded(music_mix*(1.0-notice_mix));
            let mut y=8.0;
            if self.pet_enabled(){self.pet.draw(&cc,width/2.0,self.t,None);y=40.0;}
            self.paint_taskbar_vertical_lyrics(&cc,&sample,width,y,content_bottom-32.0);
            paint::playback_bars(&cc,width/2.0,content_bottom-16.0,self.t,sample.playing,theme::WHITE);
            vhit(&mut hits,&cc,Rect::from_min_max(egui::pos2(0.0,y),egui::pos2(width,content_bottom)),&format!("lyrics:{}",sample.track),NoticeOp::Lyrics(sample.track),live&&notice_mix<0.01&&music_mix>0.97);
        }
        let badge_card=Card{ui,painter:painter.with_clip_rect(bounds),origin,s:k,live:false};
        for (i,badge) in badges.iter().take(badge_count).enumerate(){
            let y=length-badge_space+i as f32*32.0;
            let label=if i==4&&badges.len()>5{"…"}else{&badge.label};
            let shown=lines(&badge_card,label,width-6.0,11.0,1);
            text_lines(&badge_card,&shown,width/2.0,y+9.0,11.0,theme::WHITE);
            vhit(&mut hits,&badge_card,Rect::from_min_size(egui::pos2(0.0,y),egui::vec2(width,32.0)),&self.taskbar_badge_key(),if i==4&&badges.len()>5{NoticeOp::Unread}else{badge.op.clone()},live);
        }
        crate::skin_paint::recolor_layer(ctx,layer,&[(from,crate::skin_paint::shape_count(ctx,layer))],&if spec.theme.dark(){crate::skin_paint::GLASS_DARK}else{crate::skin_paint::GLASS_LIGHT});
        #[cfg(feature="sdk-js")]
        let plugin_animating=self.pinned_frame.animating;
        #[cfg(not(feature="sdk-js"))]
        let plugin_animating=false;
        Some(Frame{bounds,content_clip:vec![GlassShape::Round(bounds,radius)],size_px,visible_items:fit.count,total_items:items.len(),hits,
            animated:plugin_animating||moving||music_moving||super::taskbar_motion::animating(ctx)||notice_layers.iter().any(|l|!l.motion.settled(1.0))||self.pet_enabled()||self.media.playing||self.pomo.running})
    }

    fn taskbar_vertical_view(&self,c:&Card,a:&crate::extras::Alert)->NoticeView {
        let mut view=self.taskbar_notice_view(c,a,600.0);
        if view.kind==Kind::Hud {
            match a.title.as_str() {
                "系统音量"=>{view.title=self.volume_ui.map_or_else(||a.body.clone(),|(v,m)|if m{"静音".into()}else{format!("{v}%")});view.detail.clear();},
                "屏幕亮度"=>{view.title=a.body.replace("亮度","").trim().to_string();view.detail.clear();},
                "大写锁定"=>{view.title=if a.body.contains("开启"){"大写"}else{"小写"}.into();view.detail.clear();},
                "键盘输入语言"=>{view.title=a.body.clone();view.detail.clear();},
                _=>{},
            }
        }
        view
    }

    fn paint_taskbar_vertical_item(&mut self,c:&Card,slot:usize,width:f32,h:f32,env:&Env,layout:&bar::Layout) {
        let cx=width/2.0;
        match slot {
            bar::PET=>self.pet.draw(c,cx,self.t,None),
            bar::CLOCK=>{
                let clock=self.settings.clock_text(&env.clock);let (hour,minute)=crate::side_dock::side_clock(&clock);
                c.centered_text(cx,12.0,&hour,18.0,W::Semibold,theme::WHITE,H::Center);
                c.centered_text(cx,34.0,&minute,18.0,W::Semibold,theme::WHITE,H::Center);
                if self.settings.clock_seconds {c.centered_text(cx,56.0,clock.rsplit(':').next().unwrap_or("--"),14.0,W::Regular,theme::GRAY,H::Center);}
                if self.settings.resident_date!=model::ResidentDate::Off {
                    if let Some(date)=chrono::NaiveDate::parse_from_str(&env.today,"%Y-%m-%d").ok().and_then(|d|ResidentDay::new(self.settings.resident_date,d)) {date.draw_side(c,cx,h-20.0);}
                }
            },
            bar::WEATHER=>if let Some(snapshot)=self.weather_pill(){
                crate::weather_ui::icon(c,cx,13.0,20.0,crate::weather::kind(snapshot.code,snapshot.day));
                let text=format!("{:.0}°",snapshot.temp);let size=(18.0*((width-6.0)/c.text_w(&text,18.0,W::Semibold)).min(1.0)).max(12.0);
                c.centered_text(cx,40.0,&text,size,W::Semibold,theme::WHITE,H::Center);
            },
            bar::BATTERY=>{paint::battery(c,cx,11.0,env.battery,env.charging,1.0);c.centered_text(cx,32.0,&env.battery.map_or("—".into(),|v|format!("{v}%")),14.0,W::Semibold,theme::WHITE,H::Center);},
            bar::PERFORMANCE=>self.paint_taskbar_vertical_performance(c,width,h),
            bar::BLUETOOTH=>self.paint_taskbar_wireless_vertical(c,width),
            bar::MUSIC=>paint::playback_bars(c,cx,h/2.0,self.t,self.media.playing,theme::WHITE),
            bar::BELL=>paint::bell(c,cx,h/2.0,theme::WHITE,0.0),
            bar::FOCUS=>{c.circle(cx,10.0,4.0,theme::RED);c.centered_text(cx,30.0,&format!("{}′",(self.pomo.remaining/60.0).ceil() as u32),16.0,W::Semibold,theme::WHITE,H::Center);},
            _=>if let Some(index)=layout.quota_slots().position(|s|s==slot){self.draw_quota_side(c,cx,h/2.0,h,index);},
        }
    }

    fn paint_taskbar_vertical_notice(&mut self,c:&Card,a:&crate::extras::Alert,v:&NoticeView,width:f32,hits:&mut Vec<Hit>,live:bool) {
        let key=super::taskbar_notices::key(a);let inner=(width-8.0).max(12.0);
        let mut y=8.0;
        if v.kind!=Kind::Code {crate::extras::notice_icon(c,width/2.0,18.0,a);y=36.0;}
        let size=if v.kind==Kind::Code{26.0}else{14.0};
        let title=lines(c,&v.title,inner,size,if v.kind==Kind::Code{12}else{3});
        text_lines(c,&title,width/2.0,y,size,theme::WHITE);y+=title.len() as f32*(size+4.0);
        if v.kind!=Kind::Code {let detail=lines(c,&v.detail,inner,14.0,4);text_lines(c,&detail,width/2.0,y,14.0,theme::WHITE);y+=detail.len() as f32*18.0;}
        y+=6.0;
        if v.kind==Kind::Hud {
            if a.title=="系统音量" {
                button(hits,c,y,width,"＋",&key,NoticeOp::VolumeStep(5),live);y+=30.0;
                button(hits,c,y,width,"−",&key,NoticeOp::VolumeStep(-5),live);
            }
        }else{
            if !v.primary.is_empty(){button(hits,c,y,width,&v.primary,&key,NoticeOp::Primary,live);y+=32.0;}
            if let Some(label)=v.secondary {button(hits,c,y,width,label,&key,if label=="详情"{NoticeOp::Details}else{NoticeOp::Secondary},live);}
        }
    }

    fn paint_taskbar_vertical_lyrics(&self,c:&Card,sample:&super::taskbar_lyrics::LyricSample,width:f32,top:f32,bottom:f32) {
        let all=c.wrap(&sample.text,14.0,W::Semibold,(width-8.0).max(12.0),usize::MAX);
        let area=(bottom-top).max(0.0);if area<18.0{return;}
        let shown=(area/18.0).floor().min(4.0).max(1.0) as usize;
        let remaining=all.len().saturating_sub(shown) as f32;
        let elapsed=(sample.position-sample.start).max(0.0) as f32;
        let progress=(elapsed/((sample.end-sample.start) as f32).max(0.1)).clamp(0.0,1.0);
        let offset=remaining*18.0*smoothstep(0.12,0.92,progress);
        #[derive(Clone)]
        struct Turn {text:String,previous:Option<String>,at:f64}
        let now=c.ui.ctx().input(|i|i.time);
        let key=egui::Id::new(("taskbar-vertical-lyric-text",&sample.track));
        let turn=c.ui.ctx().data_mut(|d|{
            let mut state=d.get_temp::<Turn>(key).unwrap_or(Turn{text:sample.text.clone(),previous:None,at:now-1.0});
            if state.text!=sample.text {state.previous=Some(std::mem::replace(&mut state.text,sample.text.clone()));state.at=now;}
            if now-state.at>=0.24{state.previous=None;}
            d.insert_temp(key,state.clone());state
        });
        let t=smoothstep(0.0,0.24,(now-turn.at) as f32);
        let clip=c.clipped(2.0,top,width-4.0,shown as f32*18.0);
        if let Some(previous)=turn.previous {
            let old=c.wrap(&previous,14.0,W::Semibold,(width-8.0).max(12.0),usize::MAX);
            text_lines(&clip.faded(1.0-t),&old,width/2.0,top-t*18.0,14.0,theme::WHITE);
            c.ui.ctx().request_repaint_after(std::time::Duration::from_millis(16));
        }
        text_lines(&clip.faded(t),&all,width/2.0,top-offset+(1.0-t)*18.0,14.0,theme::WHITE);
    }
}
