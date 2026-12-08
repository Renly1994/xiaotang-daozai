//! Reuses App's resident data and individual painters with taskbar-specific geometry.
use super::*;
use crate::taskbar_layout::{self, Frame, Spec};

impl App {
    fn taskbar_resident_destination_ready(&mut self) -> bool {
        // Opening from a collapsed entry is not a page-to-page slide. The first
        // revealed content must already belong to the clicked destination.
        self.page_from=self.page;
        self.page_from_offset=0.0;
        self.page_t0=self.t-f64::from(PAGE_TURN_DURATION);
        true
    }
    pub(super) fn taskbar_resident_key(&self, slot: usize) -> String {
        #[cfg(feature="sdk-js")]
        if let Some(index)=self.resident.target.pinned_slots().position(|pin|pin==slot) {
            if let Some(display)=self.pinned_displays.get(index) {
                let ordinal=self.pinned_displays[..index].iter().filter(|p|p.plugin==display.plugin).count();
                return display.taskbar_identity(ordinal, self.side());
            }
        }
        if let Some(position)=self.resident.target.quota_slots().position(|pin|pin==slot) {
            if let Some(index)=self.quota_bar_indices().get(position) {
                return format!("resident:quota:{}",self.quota.config.accounts[*index].id);
            }
        }
        format!("resident:{slot}")
    }

    /// Native hit rectangles belong to the displayed frame. Revalidate their semantic
    /// identity before selecting a page; never trust an index after pins are reordered.
    pub fn handle_taskbar_resident_action(&mut self, ctx: &egui::Context, action: &taskbar_layout::Action) -> bool {
        if let taskbar_layout::NoticeOp::Lyrics(track)=&action.op {
            if self.taskbar_current_notice().is_some() || !self.collapsed_lyric_sample().is_some_and(|s|s.track==*track) {return false;}
            self.show_page(0);
            return self.taskbar_resident_destination_ready();
        }
        let taskbar_layout::NoticeOp::Resident(slot)=action.op else {return false;};
        if self.taskbar_current_notice().is_some() || self.collapsed_lyric_sample().is_some()
            || self.resident.target.x.get(slot).is_none_or(Option::is_none)
            || self.taskbar_resident_key(slot)!=action.key {return false;}
        let page=match slot {
            bar::CLOCK=>Some(CALENDAR_PAGE),bar::WEATHER=>Some(WEATHER_PAGE),
            bar::MUSIC=>Some(0),bar::FOCUS=>Some(1),bar::BELL=>Some(MAIL_PAGE),
            bar::PERFORMANCE|bar::BATTERY=>Some(PERFORMANCE_PAGE),bar::BLUETOOTH=>Some(BLUETOOTH_PAGE),_=>None,
        };
        #[cfg(feature="sdk-js")]
        if let Some(index)=self.resident.target.pinned_slots().position(|pin|pin==slot) {
            let Some(display)=self.pinned_displays.get(index) else {return false;};
            let id=display.plugin.clone();
            let primary = display.taskbar_primary(self.taskbar_dock.is_some_and(|dock| dock.is_side()));
            self.click_pinned(ctx, &id, primary);
            // Clipboard/link actions may complete without opening a page.
            // Preserve that SDK behavior instead of expanding the previous page.
            return self.open && self.taskbar_resident_destination_ready();
        }
        if let Some(position)=self.resident.target.quota_slots().position(|pin|pin==slot) {
            if let Some(index)=self.quota_bar_indices().get(position) {
                let id=self.quota.config.accounts[*index].id.clone();
                self.open_quota_account(id);
                return self.taskbar_resident_destination_ready();
            }
        }
        if let Some(page)=page {
            if page==PERFORMANCE_PAGE {self.performance.view=None;}
            self.show_page(page);
        }
        // Pets and other decorative slots retain the ordinary open-last-page action.
        self.taskbar_resident_destination_ready()
    }

    pub fn draw_taskbar_resident(&mut self, ui: &egui::Ui, env: &Env, spec: Spec) -> Option<Frame> {
        self.draw_taskbar_layer(ui, env, spec, None)
    }

    pub(super) fn draw_taskbar_content(
        &mut self,
        ui: &egui::Ui,
        env: &Env,
        spec: Spec,
        panel: Rect,
        progress: f32,
    ) {
        let _ = self.draw_taskbar_layer(ui, env, spec, Some((panel, progress)));
    }

    fn draw_taskbar_layer(
        &mut self,
        ui: &egui::Ui,
        env: &Env,
        spec: Spec,
        transition: Option<(Rect, f32)>,
    ) -> Option<Frame> {
        let edge_key=egui::Id::new("taskbar-presentation-edge");
        if ui.ctx().data_mut(|d|{let old=d.get_temp::<taskbar_layout::TaskbarEdge>(edge_key);d.insert_temp(edge_key,spec.edge);old.is_some_and(|edge|edge!=spec.edge)}) {
            super::taskbar_motion::reset(ui.ctx());super::taskbar_cards::reset_width(ui.ctx());
        }
        if spec.edge.vertical() {return self.draw_taskbar_vertical(ui,env,spec,transition);}
        let opacity = transition.map_or(1.0, |(_, p)| 1.0 - smoothstep(0.12, 0.45, p));
        let hidden=opacity<=0.001;
        if !spec.dpi_scale.is_finite() || spec.dpi_scale <= 0.0 {
            return None;
        }
        // App's root canvas has the user's island zoom. Compensate before tessellation so
        // text is rasterized at native taskbar DPI, rather than resizing a finished bitmap.
        let k = spec.dpi_scale / ui.ctx().pixels_per_point();
        let ctx = ui.ctx();
        super::taskbar_motion::metrics(ctx,k);
        let layer = egui::LayerId::new(egui::Order::Foreground, egui::Id::new("taskbar-resident"));
        let mut painter = ctx.layer_painter(layer);
        painter.multiply_opacity(opacity);
        if transition.is_none() {
            ctx.graphics_mut(|graphics| {
                let list = graphics.entry(ui.layer_id());
                let count = list.next_idx().0;
                for i in 0..count {
                    list.reset_shape(egui::layers::ShapeIdx(i));
                }
                let list = graphics.entry(layer);
                for i in 0..list.next_idx().0 {
                    list.reset_shape(egui::layers::ShapeIdx(i));
                }
            });
        }
        let ppp = ctx.pixels_per_point();
        let capture_origin = egui::pos2(
            (ui.max_rect().left() * ppp).round() / ppp + 2.0 / ppp,
            (ui.max_rect().top() * ppp).round() / ppp + 2.0 / ppp,
        );
        let origin = capture_origin;
        let mut layout = self.resident.target.clone();
        // The floating island may omit an entire wireless group when its own canvas is
        // narrow. The taskbar has a separate budget and must make its own prefix choice.
        if layout.x[bar::BLUETOOTH].is_none() && !self.wireless_resident().is_empty() {
            layout.append_bluetooth(self.wireless_bar_width());
            let mut order: Vec<_> = if self.settings.resident_order.is_empty() {
                bar::DEFAULT_ORDER.to_vec()
            } else {
                self.settings
                    .resident_order
                    .iter()
                    .flat_map(|item| match item {
                        bar::ResidentItem::Builtin(slot) => vec![*slot],
                        #[cfg(feature = "sdk-js")]
                        bar::ResidentItem::Plugin(id) => layout
                            .pinned_slots()
                            .zip(&self.pinned_displays)
                            .filter_map(|(slot, display)| (display.plugin == *id).then_some(slot))
                            .collect(),
                        #[cfg(not(feature = "sdk-js"))]
                        bar::ResidentItem::Plugin(_) => vec![],
                    })
                    .collect()
            };
            if !order.contains(&bar::BLUETOOTH) {
                order.push(bar::BLUETOOTH);
            }
            layout.reorder(&order);
        }
        let day = if self.settings.resident_date == model::ResidentDate::Off {
            None
        } else {
            chrono::NaiveDate::parse_from_str(&env.today, "%Y-%m-%d")
                .ok()
                .and_then(|date| ResidentDay::new(self.settings.resident_date, date))
        };
        let clock = self.settings.clock_text(&env.clock);
        let measure = Card {
            ui,
            painter: painter.clone(),
            origin,
            s: k,
            live: false,
        };
        let mut ordered: Vec<(usize, f32)> = layout
            .x
            .iter()
            .enumerate()
            .filter_map(|(slot, x)| x.map(|x| (slot, x)))
            .collect();
        ordered.sort_by(|a, b| a.1.total_cmp(&b.1));
        #[cfg(feature = "sdk-js")]
        let pins: Vec<_> = layout.pinned_slots().collect();
        let mut items = Vec::new();
        for (slot, _) in ordered {
            let factor = match slot {
                bar::CLOCK => ((spec.height_dip()-4.0)*0.5).clamp(12.0,18.0) / size::PILL_CLOCK,
                bar::PET => ((spec.height_dip()-4.0)/30.0).clamp(0.25,1.0),
                bar::BLUETOOTH | bar::PERFORMANCE | bar::WEATHER => ((spec.height_dip()-4.0)/36.0).clamp(0.55,1.0),
                bar::MUSIC => ((spec.height_dip()-4.0)/25.0).clamp(0.65,1.4),
                bar::BELL => ((spec.height_dip()-4.0)/18.0).clamp(0.65,1.8),
                _ => ((spec.height_dip()-4.0)/27.0).clamp(0.65,1.35),
            };
            let mut natural = if slot==bar::MUSIC{20.0}else{layout.widths[slot]};
            if slot == bar::CLOCK {
                let c = measure.scaled(0.0, 0.0, factor);
                natural = if let Some(day) = &day {
                    day.group_width(ctx, self.settings.show_clock.then_some(clock.as_str()))
                } else {
                    paint::clock_width(&c, &clock, size::PILL_CLOCK).max(paint::clock_width(
                        &c,
                        "00:00:00",
                        size::PILL_CLOCK,
                    ))
                };
            }
            if slot == bar::BLUETOOTH {
                natural = self.taskbar_wireless_width(&measure);
            }
            if slot==bar::PERFORMANCE {natural=self.taskbar_performance_width(&measure);}
            if slot==bar::WEATHER {if let Some(snapshot)=self.weather_pill(){natural=self.taskbar_weather_width(&measure,snapshot);}}
            #[cfg(feature = "sdk-js")]
            let factor = if let Some(index) = pins.iter().position(|pin| *pin == slot) {
                let display = self.pinned_displays.get(index)?;
                natural = display.taskbar_width(&measure,spec.height_dip());
                display.taskbar_scale(spec.height_dip())
            } else {
                factor
            };
            let width=natural*factor;
            items.push((slot, width, factor));
        }
        // Empty bars retain a small visible entry point to the existing island.
        let badges=self.taskbar_badges();
        let badge_width=if badges.is_empty(){0.0}else{(badges.len().min(5) as f32)*28.0+8.0};
        let widths: Vec<_> = items.iter().map(|(_, width, _)| *width).collect();
        let gaps:Vec<f32>=items.windows(2).map(|pair| {
            let (a,b)=(pair[0].0,pair[1].0);
            #[cfg(feature="sdk-js")]
            if let (Some(a),Some(b))=(pins.iter().position(|pin|*pin==a),pins.iter().position(|pin|*pin==b)) {
                if self.pinned_displays[a].plugin==self.pinned_displays[b].plugin {return taskbar_layout::RELATED_GAP;}
            }
            if layout.quota_slots().any(|slot|slot==a) && layout.quota_slots().any(|slot|slot==b) {7.0}
            else {taskbar_layout::RESIDENT_GAP}
        }).collect();
        let fit = taskbar_layout::fit_prefix(&widths, &gaps, (spec.width_dip()-badge_width).max(28.0))?;
        let height = spec.height_dip();
        let width = if items.is_empty() {
            fit.width.max(36.0).min(spec.width_dip())
        } else {
            fit.width
        };
        let resident_width=(width+badge_width).min(spec.width_dip());
        let active=self.taskbar_current_notice();
        let layers=self.taskbar_notice_layers(ctx,active.as_ref(),hidden);
        let lyrics=self.collapsed_lyric_sample();
        let music_active=lyrics.is_some();
        let (music_sample,music_mix,music_animating)=super::taskbar_lyrics::music_transition(ctx,lyrics);
        let pet_factor=((height-4.0)/30.0).clamp(0.25,1.0);
        let pet_space=if self.pet_enabled(){56.0*pet_factor+8.0}else{0.0};
        let focus_space=if self.pomo.running{crate::focus_bar::LYRIC_WIDTH+12.0}else{0.0};
        let target_width=if let Some(alert)=&active {
            self.taskbar_notice_view(&measure,alert,(spec.width_dip()-badge_width).max(28.0)).width+badge_width
        }else if music_active{(420.0+pet_space+focus_space+badge_width).min(spec.width_dip())}else{resident_width};
        // The native handoff owns a fixed collapsed endpoint. Width changes resume
        // inside the taskbar after the main-window transition completes.
        let (width,width_animating)=if transition.is_some_and(|(_,p)|self.open||p>0.001){
            let held=env.taskbar_size.map_or(target_width,|size|size.x/k).clamp(28.0,spec.width_dip().max(28.0));
            super::taskbar_cards::hold_width(ctx,held);(held,false)
        }else{super::taskbar_notices::strip_width(ctx,target_width.min(spec.width_dip()),spec.width_dip())};
        if hidden{super::taskbar_motion::reset(ctx);return None;}
        let total_alpha=layers.iter().map(|layer|layer.motion.pos.clamp(0.0,1.0)).sum::<f32>().min(1.0);
        let item_sum: f32=items.iter().take(fit.count).map(|(_,w,_)|*w).sum();
        let padding=taskbar_layout::RESIDENT_PADDING;
        let minimum=item_sum+padding*2.0+badge_width;
        let wait_for_room=ctx.data_mut(|data| {
            let id=egui::Id::new("taskbar-resident-return-room");
            let mut wait=data.get_temp::<bool>(id).unwrap_or(false);
            if active.is_some() || total_alpha>0.001 || music_mix>0.001 {wait=true;}
            if width+0.01>=resident_width && active.is_none() && total_alpha<=0.001 && music_mix<=0.001 {wait=false;}
            data.insert_temp(id,wait);wait
        });
        // A sensor/counter width update must not fade the entire resident strip.
        // The all-at-once room guard belongs only to returns from covered states.
        let room_alpha=if !wait_for_room || width+0.01>=resident_width {1.0}else{smoothstep(minimum,resident_width,width)};
        let content_alpha=smoothstep(0.20,0.95,1.0-total_alpha);
        let resident_alpha=(1.0-music_mix)*content_alpha*room_alpha;
        let gap_sum:f32=gaps.iter().take(fit.count.saturating_sub(1)).sum();
        let gap_scale=if gap_sum>0.0 {((width-padding*2.0-badge_width-item_sum)/gap_sum).clamp(0.0,1.0)}else{0.0};
        let size_px = [(width * spec.dpi_scale).ceil() as u32, spec.height_px];
        let origin = if let Some((panel, p)) = transition {
            let height = size_px[1] as f32 / ppp;
            let centered = panel.center().y - height / 2.0;
            egui::pos2(
                panel.center().x - size_px[0] as f32 / ppp / 2.0,
                if spec.edge==taskbar_layout::TaskbarEdge::Top {lerp(centered,panel.bottom()-height,smoothstep(0.0,0.45,p))}
                else{lerp(centered,panel.top(),smoothstep(0.0,0.45,p))},
            )
        } else {
            capture_origin
        };
        let bounds = Rect::from_min_size(
            origin,
            egui::vec2(size_px[0] as f32 / ppp, size_px[1] as f32 / ppp),
        );
        let radius = spec.corner_radius_px() / ppp;
        let dark = spec.theme.dark();
        let hover =
            ctx.animate_bool_with_time(egui::Id::new("taskbar-strip-hover"), spec.hovered, 0.12);
        let fill = spec.fill_with_opacity(hover, self.settings.taskbar_background_opacity);
        if transition.is_none() {
            painter.rect_filled(bounds, radius, fill);
            painter.rect_stroke(
                bounds,
                radius,
                egui::Stroke::new(1.0 / ppp, spec.border_with_opacity(self.settings.taskbar_background_opacity)),
                egui::StrokeKind::Inside,
            );
        } else if let Some((panel, _)) = transition {
            painter = painter.with_clip_rect(panel.intersect(ui.max_rect()));
        }
        let from = crate::skin_paint::shape_count(ctx, layer);
        let mut hits=Vec::new();
        for notice_layer in &layers {
            let raw=notice_layer.motion.pos.clamp(0.0,1.0);
            let alpha=if active.is_none()&&layers.len()==1&&!music_active {
                1.0-smoothstep(0.0,0.70,(1.0-total_alpha)*room_alpha)
            }else{raw};
            if alpha<0.001{continue;}
            let live=active.as_ref().is_some_and(|a|super::taskbar_cards::signature(a)==super::taskbar_cards::signature(&notice_layer.alert))&&raw>0.97&&transition.is_none();
            let c=Card{ui,painter:painter.with_clip_rect(bounds.intersect(painter.clip_rect())),origin,s:k,live:false}.faded(alpha).shifted(0.0,notice_layer.offset.pos);
            let view=self.taskbar_notice_view(&c,&notice_layer.alert,(spec.width_dip()-badge_width).max(28.0));
            hits.extend(self.paint_taskbar_card(&c,&notice_layer.alert,&view,(width-badge_width).max(28.0),height,live));
        }
        let mut lyric_painter=painter.clone();lyric_painter.multiply_opacity(content_alpha*music_mix);
        if let Some(sample)=&music_sample {
            let content_end=(width-badge_width).max(28.0);
            let text_left=10.0+pet_space;
            let text_end=content_end-36.0-focus_space;
            let c=Card{ui,painter:lyric_painter.with_clip_rect(bounds.intersect(lyric_painter.clip_rect())),origin,s:k,live:false};
            if text_end>text_left+24.0 {
                self.paint_collapsed_lyrics(&c.shifted(text_left,0.0),text_end-text_left,height,sample);
            }
            if content_end>text_left+32.0 {
                paint::playback_bars(&c,content_end-18.0,height/2.0,self.t,sample.playing,theme::WHITE);
            }
            if transition.is_none() && active.is_none() && music_active && music_mix>0.97 && content_alpha>0.97 {
                hits.push(taskbar_layout::Hit {rect:c.rect(text_left,0.0,(content_end-text_left).max(0.0),height).intersect(bounds),
                    action:taskbar_layout::Action{key:format!("lyrics:{}",sample.track),op:taskbar_layout::NoticeOp::Lyrics(sample.track.clone())}});
            }
            if self.pomo.running&&text_end>text_left+24.0 {
                crate::focus_bar::draw(&c,content_end-36.0-crate::focus_bar::LYRIC_WIDTH/2.0,height/2.0,self.t,&self.pomo,self.phase_secs(self.pomo.phase),true);
            }
        }
        // The pet is a shared element between music and resident layouts. It has one
        // painter, one state machine, and a continuous position when lyrics are toggled.
        let mut resident_cursor=padding;
        let mut resident_pet=None;
        for (index,&(slot,item_width,_)) in items.iter().take(fit.count).enumerate() {
            if slot==bar::PET{resident_pet=Some(resident_cursor+item_width/2.0);}
            resident_cursor+=item_width+gaps.get(index).copied().unwrap_or(0.0)*gap_scale;
        }
        let music_pet=10.0+28.0*pet_factor;
        let pet_target=lerp(resident_pet.unwrap_or(music_pet),music_pet,music_mix);
        let (pet_x,_,_,_)=super::taskbar_motion::position(ctx,"shared:pet",pet_target,56.0*pet_factor);
        let pet_alpha=self.pet_a*content_alpha*if resident_pet.is_some(){lerp(room_alpha,1.0,music_mix)}else{music_mix};
        if self.pet_enabled()&&pet_alpha>0.001 {
            let mut pet_painter=painter.with_clip_rect(bounds.intersect(painter.clip_rect()));
            pet_painter.multiply_opacity(pet_alpha);
            let c=Card{ui,painter:pet_painter,origin:origin+egui::vec2(pet_x*k,(height/2.0-15.0*pet_factor)*k),s:k*pet_factor,live:false};
            self.pet.draw(&c,0.0,self.t,None);
        }
        let badge_painter=painter.clone();
        painter.multiply_opacity(resident_alpha);
        let mut cursor = padding;
        let original = layout.clone();
        let mut active_nodes=Vec::new();
        for (index,&(slot, width, factor)) in items.iter().take(fit.count).enumerate() {
            layout = original.clone();
            let target_center=cursor+width/2.0;
            let node_key=self.taskbar_resident_key(slot);
            active_nodes.push(node_key.clone());
            let (center,animated_width,shown,_)=super::taskbar_motion::position(ctx,&node_key,target_center,width);
            let clip = Rect::from_min_size(
                origin + egui::vec2((center-animated_width.max(width)/2.0) * k, 0.0),
                egui::vec2(animated_width.max(width) * k, height * k),
            )
            .intersect(bounds);
            let c = Card {
                ui,
                painter: {let mut p=painter.with_clip_rect(clip.intersect(painter.clip_rect()));p.multiply_opacity(shown);p},
                origin: origin + egui::vec2(center * k, (height / 2.0 - 15.0 * factor) * k),
                s: k * factor,
                live: false,
            };
            // The original painters use each slot's local x. Offset that slot to zero and
            // clip the other painters when a quota group contains several accounts.
            let previous = layout.x[slot];
            for other in layout.quota_slots().collect::<Vec<_>>() {
                if other != slot {
                    layout.x[other] = None;
                }
            }
            layout.x[slot] = Some(0.0);
            if let Some(pet) = layout.x.get_mut(bar::PET) {
                if slot != bar::PET {
                    *pet = None;
                }
            }
            let salt=if slot==bar::BATTERY{format!("{:?}:{}",env.battery,env.charging)}else{String::new()};
            // Live readings and plugin-native animations update in place. Only the
            // node's position/presence is animated by this outer presentation layer.
            super::taskbar_motion::visual(&c,&node_key,&salt,false,|c|{
            match slot {
                bar::CLOCK => {
                    if let Some(day) = &day {
                        day.draw_group(c, 0.0, self.settings.show_clock.then_some(clock.as_str()));
                    } else {
                        paint::clock(
                            c,
                            -paint::clock_width(&c, &clock, size::PILL_CLOCK) / 2.0,
                            21.0,
                            &clock,
                            size::PILL_CLOCK,
                        );
                    }
                }
                bar::BATTERY => paint::battery(&c, 0.0, 15.0, env.battery, env.charging, 1.0),
                bar::WEATHER => {
                    if let Some(snapshot) = self.weather_pill().cloned() {
                        self.paint_taskbar_weather(&c, &snapshot);
                    }
                }
                bar::PERFORMANCE => self.paint_taskbar_performance(&c, 0.0),
                bar::BLUETOOTH => self.paint_taskbar_wireless(&c, 0.0),
                bar::MUSIC => {
                    paint::playback_bars(&c, 0.0, 15.0, self.t, self.media.playing, paint::alpha(theme::WHITE,0.9))
                }
                bar::FOCUS => crate::focus_bar::draw(
                    &c,
                    0.0,
                    15.0,
                    self.t,
                    &self.pomo,
                    self.phase_secs(self.pomo.phase),
                    false,
                ),
                bar::PET => {}, // Drawn once above, across both resident and music layouts.
                bar::BELL => paint::bell(&c, 0.0, 15.0, theme::WHITE, 0.0),
                _ => {
                    #[cfg(feature = "sdk-js")]
                    if let Some(index) = pins.iter().position(|pin| *pin == slot) {
                        if let Some(display) = self.pinned_displays.get(index) {
                            let (_, delay, animating) = display.draw(
                                &c,
                                0.0,
                                15.0,
                                width / factor,
                                false,
                                crate::plugin_canvas_ui::CanvasTheme {
                                    palette: None,
                                    accent: None,
                                    background: fill,
                                },
                            );
                            self.pinned_frame.include(delay, animating);
                            if let Some(delay) = delay {
                                ctx.request_repaint_after(delay);
                            }
                        }
                    } else {
                        self.draw_quota_bar(&c, 0.0, &layout);
                    }
                    #[cfg(not(feature = "sdk-js"))]
                    self.draw_quota_bar(&c, 0.0, &layout);
                }
            }
            });
            if transition.is_none() && resident_alpha>0.97 && shown>0.97 && clip.is_positive() {
                hits.push(taskbar_layout::Hit {rect:clip,action:taskbar_layout::Action {
                    key:node_key,op:taskbar_layout::NoticeOp::Resident(slot),
                }});
            }
            layout.x[slot] = previous;
            cursor += width + gaps.get(index).copied().unwrap_or(0.0)*gap_scale;
        }
        let tail=Card{ui,painter:painter.with_clip_rect(bounds),origin,s:k,live:false};
        super::taskbar_motion::finish(&tail,"resident:",&active_nodes);
        if resident_alpha>0.001 && (fit.overflow || items.is_empty()) {
            let c = Card {
                ui,
                painter: painter.clone(),
                origin,
                s: k,
                live: false,
            };
            c.centered_text(
                if fit.count == 0 {
                    width / 2.0
                } else {
                    width - badge_width - 20.0
                },
                height / 2.0,
                "…",
                16.0,
                W::Semibold,
                theme::WHITE,
                H::Center,
            );
        }
        self.paint_taskbar_badges(ui,&badge_painter.with_clip_rect(bounds.intersect(badge_painter.clip_rect())),origin,k,height,width,&badges,&mut hits,transition.is_none());
        let to = crate::skin_paint::shape_count(ctx, layer);
        let palette = if dark {
            crate::skin_paint::GLASS_DARK
        } else {
            crate::skin_paint::GLASS_LIGHT
        };
        crate::skin_paint::recolor_layer(ctx, layer, &[(from, to)], &palette);
        #[cfg(feature="sdk-js")]
        let plugin_animating=self.pinned_frame.animating;
        #[cfg(not(feature="sdk-js"))]
        let plugin_animating=false;
        Some(Frame {
            bounds,
            content_clip: vec![GlassShape::Round(bounds, radius)],
            size_px,
            visible_items: fit.count,
            total_items: items.len(),
            hits,
            animated:width_animating || super::taskbar_motion::animating(ctx) || layers.iter().any(|l|!l.motion.settled(1.0)||!l.offset.settled(1.0)) || music_animating || music_sample.as_ref().is_some_and(|l|l.playing) || self.pet_enabled() || self.media.playing || self.pomo.running || plugin_animating,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn taskbar_clock_ticks_keep_one_opaque_reading_and_background_alpha_is_independent() {
        let _guard=crate::ui_tests::ENV_LOCK.lock().unwrap_or_else(|e|e.into_inner());
        let previous=std::env::var_os("DAOZAI_DATA_DIR");
        let data=std::env::temp_dir().join(format!("daozai-taskbar-alpha-clock-{}",std::process::id()));
        std::env::set_var("DAOZAI_DATA_DIR",&data);
        for dpi in [1.0_f32,1.25,2.0] {
            for theme in [taskbar_layout::Theme::Dark,taskbar_layout::Theme::Light] {
                for opacity in [0,taskbar_layout::DEFAULT_BACKGROUND_OPACITY,100] {
                    let ctx=egui::Context::default();
                    let mut app=App::new(&ctx,Options{fetch_lyrics:false,pet_idle:1e9});
                    app.settings=model::Settings::default();
                    app.settings.taskbar_collapsed=true;
                    app.settings.taskbar_background_opacity=opacity;
                    app.settings.pet=false;
                    app.settings.show_weather=false;
                    app.settings.show_battery=false;
                    app.settings.show_performance=false;
                    app.settings.show_bluetooth=false;
                    app.settings.clock_seconds=true;
                    let spec=Spec {edge:crate::taskbar_layout::TaskbarEdge::Bottom, dpi_scale:dpi,height_px:(40.0*dpi) as u32,max_width_px:(600.0*dpi) as u32,theme,hovered:false,pressed:false};
                    let mut baseline=None;
                    for tick in 0..150 {
                        let clock=if tick<90 {"08:59:59"}else if tick<120 {"09:00:00"}else{"09:00:01"};
                        let t=tick as f64/60.0;
                        let env=Env{t,clock:clock.into(),taskbar_spec:Some(spec),taskbar_size:Some(egui::vec2(200.0,40.0)),..Default::default()};
                        let mut frame=None;
                        let mut raw=egui::RawInput{time:Some(t),screen_rect:Some(Rect::from_min_size(Pos2::ZERO,egui::vec2(900.0,200.0))),..Default::default()};
                        raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point=Some(dpi);
                        let output=ctx.run(raw,|ctx|{egui::CentralPanel::default().frame(egui::Frame::NONE).show(ctx,|ui|{
                            app.frame(ui,Rect::from_min_size(Pos2::ZERO,egui::vec2(WIN_W,WIN_H)),&env);
                            frame=app.draw_taskbar_resident(ui,&env,spec);
                        });});
                        let clocks:Vec<_>=output.shapes.iter().filter_map(|s|match &s.shape {
                            egui::Shape::Text(text) if text.galley.text().contains(':')=>Some(text),_=>None
                        }).collect();
                        if tick>=80 {
                            assert_eq!(clocks.len(),1,"clock must not replay its previous whole reading");
                            assert_eq!(clocks[0].galley.text(),clock);
                            assert!(clocks[0].opacity_factor>0.999,"normal ticks stay fully opaque");
                            let y=*baseline.get_or_insert(clocks[0].pos.y);
                            assert!((clocks[0].pos.y-y).abs()<0.01,"normal ticks do not slide");
                        }
                        if tick==149 {
                            let bounds=frame.unwrap().bounds;
                            let mut raster=crate::preview_raster::Raster::new((900.0*dpi) as usize,(200.0*dpi) as usize);
                            raster.update_textures(&output.textures_delta);
                            raster.draw(&ctx.tessellate(output.shapes,output.pixels_per_point),output.pixels_per_point);
                            let x=((bounds.left()+4.0)*dpi) as usize;
                            let y=(bounds.center().y*dpi) as usize;
                            let alpha=raster.buf[y*raster.w+x][3];
                            assert!((alpha-f32::from(opacity)/100.0).abs()<0.01,"only the backdrop alpha changes: {alpha} at {opacity}");
                        }
                    }
                }
            }
        }
        match previous {Some(value)=>std::env::set_var("DAOZAI_DATA_DIR",value),None=>std::env::remove_var("DAOZAI_DATA_DIR")};
    }

    #[test]
    fn taskbar_animation_returns_directly_to_actual_size_at_every_zoom_and_after_reversal() {
        let _guard = crate::ui_tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let previous = std::env::var_os("DAOZAI_DATA_DIR");
        let data = std::env::temp_dir().join(format!("daozai-taskbar-path-{}", std::process::id()));
        std::env::set_var("DAOZAI_DATA_DIR", &data);
        for ppp in [0.8_f32, 1.4, 2.0] {
            for width_px in [180.0_f32, 376.0, 660.0] {
                let ctx = egui::Context::default();
                let mut app = App::new(
                    &ctx,
                    Options {
                        fetch_lyrics: false,
                        pet_idle: 1e9,
                    },
                );
                app.settings = model::Settings::default();
                app.settings.dock = model::Dock::Bottom;
                app.settings.island_shape = model::IslandShape::Pill;
                app.settings.pet = false;
                app.settings.show_weather = false;
                app.settings.show_performance = false;
                let mut env = Env {
                    clock: "09:41:00".into(),
                    taskbar_size: Some(egui::vec2(width_px / ppp, 40.0 / ppp)),
                    ..Default::default()
                };
                let mut last = None;
                let draw = |app: &mut App, env: &mut Env, last: &mut Option<f32>| {
                    env.t += 1.0 / 120.0;
                    let mut raw = egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(
                            Pos2::ZERO,
                            egui::vec2(1000.0, WIN_H),
                        )),
                        ..Default::default()
                    };
                    raw.viewports
                        .get_mut(&egui::ViewportId::ROOT)
                        .unwrap()
                        .native_pixels_per_point = Some(ppp);
                    let mut result = None;
                    let _ = ctx.run(raw, |ctx| {
                        egui::CentralPanel::default()
                            .frame(egui::Frame::NONE)
                            .show(ctx, |ui| {
                                let frame = app.frame(
                                    ui,
                                    Rect::from_min_size(Pos2::ZERO, egui::vec2(1000.0, WIN_H)),
                                    env,
                                );
                                let (body, p) = frame.taskbar_body.unwrap();
                                let width = env.taskbar_size.unwrap().x;
                                assert!((body.width() - lerp(width, PW, p)).abs() < 0.02);
                                if let Some(previous) = *last {
                                    assert!((p - previous).abs() < 0.2, "geometry jumped at {ppp}");
                                }
                                *last = Some(p);
                                result = Some((body, p));
                            });
                    });
                    result.unwrap()
                };
                let (body, p) = draw(&mut app, &mut env, &mut last);
                assert_eq!(p, 0.0);
                assert!((body.width() * ppp - width_px).abs() < 0.02);
                assert!((body.height() * ppp - 40.0).abs() < 0.02);
                app.open_from_taskbar_preview();
                for _ in 0..24 {
                    draw(&mut app, &mut env, &mut last);
                }
                app.close_from_taskbar_preview();
                for _ in 0..12 {
                    draw(&mut app, &mut env, &mut last);
                }
                app.open_from_taskbar_preview();
                for _ in 0..160 {
                    draw(&mut app, &mut env, &mut last);
                }
                assert!(app.is_expanded());
                // A new verified slot size while expanded becomes the next closing endpoint.
                env.taskbar_size = Some(egui::vec2((width_px + 64.0) / ppp, 40.0 / ppp));
                draw(&mut app, &mut env, &mut last);
                app.close_from_taskbar_preview();
                for _ in 0..220 {
                    draw(&mut app, &mut env, &mut last);
                }
                let (body, p) = draw(&mut app, &mut env, &mut last);
                assert!(!app.is_expanded());
                assert!(p < 0.0001);
                assert!((body.width() * ppp - (width_px + 64.0)).abs() < 0.05);
                assert!((body.height() * ppp - 40.0).abs() < 0.05);
                assert_eq!(
                    app.settings.island_size, 100,
                    "rendering does not write the zoom setting"
                );
            }
        }
        match previous {
            Some(value) => std::env::set_var("DAOZAI_DATA_DIR", value),
            None => std::env::remove_var("DAOZAI_DATA_DIR"),
        };
    }

    #[test]
    fn taskbar_live_transition_uses_strip_corners_and_preserves_expanded_contour() {
        let _guard = crate::ui_tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let previous = std::env::var_os("DAOZAI_DATA_DIR");
        let data =
            std::env::temp_dir().join(format!("daozai-taskbar-morph-{}", std::process::id()));
        std::env::set_var("DAOZAI_DATA_DIR", &data);
        for dpi in [1.0_f32, 1.5, 2.0] {
            for zoom in [0.8_f32, 1.0, 1.4, 2.0] {
                let ctx = egui::Context::default();
                let mut app = App::new(
                    &ctx,
                    Options {
                        fetch_lyrics: false,
                        pet_idle: 1e9,
                    },
                );
                app.settings = model::Settings::default();
                app.settings.pet = false;
                app.settings.show_weather = false;
                app.settings.show_performance = false;
                app.settings.island_shape = model::IslandShape::Pill;
                let spec = Spec {
                    edge:crate::taskbar_layout::TaskbarEdge::Bottom, dpi_scale: dpi,
                    height_px: (40.0 * dpi) as u32,
                    max_width_px: 600,
                    theme: taskbar_layout::Theme::Dark,
                    hovered: false,
                    pressed: false,
                };
                let ppp = dpi * zoom;
                let mut env = Env {
                    clock: "09:41:00".into(),
                    opaque_surface: true,
                    taskbar_corner_radius: Some(spec.corner_radius_px() / ppp),
                    ..Default::default()
                };
                let draw = |app: &mut App, env: &Env| {
                    let mut raw = egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(
                            Pos2::ZERO,
                            egui::vec2(WIN_W, WIN_H),
                        )),
                        ..Default::default()
                    };
                    raw.viewports
                        .get_mut(&egui::ViewportId::ROOT)
                        .unwrap()
                        .native_pixels_per_point = Some(ppp);
                    app.last_t = None;
                    let mut radius = None;
                    let _ = ctx.run(raw, |ctx| {
                        egui::CentralPanel::default()
                            .frame(egui::Frame::NONE)
                            .show(ctx, |ui| {
                                let frame = app.frame(
                                    ui,
                                    Rect::from_min_size(Pos2::ZERO, egui::vec2(WIN_W, WIN_H)),
                                    env,
                                );
                                if let Some(GlassShape::Round(_, r)) =
                                    frame.glass.as_ref().and_then(|shapes| shapes.first())
                                {
                                    radius = Some(*r);
                                }
                            });
                    });
                    radius.unwrap()
                };
                // Both actual App screenshot contour and taskbar bitmap start at 8 native DIP.
                let collapsed = draw(&mut app, &env);
                assert!((collapsed * ppp - spec.corner_radius_px()).abs() < 0.01);
                env.taskbar_corner_radius = None;
                assert!(
                    draw(&mut app, &env) > collapsed + 1.0,
                    "ordinary pill is a different contour"
                );
                app.open = true;
                app.hold_open = true;
                app.w.snap(PW);
                app.h.snap(app.expanded_height());
                app.page_height.snap(app.expanded_height());
                let ordinary = draw(&mut app, &env);
                env.taskbar_corner_radius = Some(spec.corner_radius_px() / ppp);
                assert!(
                    (draw(&mut app, &env) - ordinary).abs() < 0.01,
                    "expanded contour must be unchanged"
                );
            }
        }
        match previous {
            Some(value) => std::env::set_var("DAOZAI_DATA_DIR", value),
            None => std::env::remove_var("DAOZAI_DATA_DIR"),
        };
    }

    #[test]
    fn taskbar_resident_rasterizes_at_native_dpi_and_keeps_complete_prefixes() {
        let _guard = crate::ui_tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let previous = std::env::var_os("DAOZAI_DATA_DIR");
        let data =
            std::env::temp_dir().join(format!("daozai-taskbar-style-{}", std::process::id()));
        std::env::set_var("DAOZAI_DATA_DIR", &data);
        let env = Env {
            clock: "09:41:00".into(),
            today: "2026-12-02".into(),
            date: "12月2日 周三".into(),
            battery: Some(88),
            ..Default::default()
        };
        let output_dir = std::env::current_dir()
            .unwrap()
            .join("target/taskbar-style-visuals");
        std::fs::create_dir_all(&output_dir).unwrap();
        for (dpi_index, dpi) in [1.0_f32, 1.25, 1.5, 2.0].into_iter().enumerate() {
            for theme in [taskbar_layout::Theme::Light, taskbar_layout::Theme::Dark] {
                let mut baseline = None;
                for zoom in [0.8_f32, 1.0, 1.4] {
                    let ctx = egui::Context::default();
                    let mut app = App::new(
                        &ctx,
                        Options {
                            fetch_lyrics: false,
                            pet_idle: 1e9,
                        },
                    );
                    app.settings = model::Settings::default();
                    app.settings.pet = false;
                    app.settings.show_weather = false;
                    app.settings.show_clock = true;
                    app.settings.clock_seconds = false;
                    app.settings.visible_pages[PERFORMANCE_PAGE] = true;
                    for max_width in [600.0_f32, 120.0, 28.0] {
                        let spec = Spec {
                            edge:crate::taskbar_layout::TaskbarEdge::Bottom, dpi_scale: dpi,
                            height_px: (40.0 * dpi) as u32,
                            max_width_px: (max_width * dpi) as u32,
                            theme,
                            hovered: false,
                            pressed: false,
                        };
                        let mut drawn = None;
                        let mut raw = egui::RawInput {
                            screen_rect: Some(Rect::from_min_size(
                                Pos2::ZERO,
                                egui::vec2(900.0, 200.0),
                            )),
                            ..Default::default()
                        };
                        raw.viewports
                            .get_mut(&egui::ViewportId::ROOT)
                            .unwrap()
                            .native_pixels_per_point = Some(dpi * zoom);
                        let output = ctx.run(raw, |ctx| {
                            egui::CentralPanel::default().frame(egui::Frame::NONE).show(
                                ctx,
                                |ui| {
                                    app.frame(
                                        ui,
                                        Rect::from_min_size(Pos2::ZERO, egui::vec2(WIN_W, WIN_H)),
                                        &env,
                                    );
                                    drawn = app.draw_taskbar_resident(ui, &env, spec);
                                },
                            );
                        });
                        let drawn = drawn.unwrap();
                        assert_eq!(drawn.size_px[1], (40.0 * dpi) as u32);
                        assert!(drawn.size_px[0] <= spec.max_width_px);
                        if max_width == 600.0 {
                            assert_eq!(drawn.visible_items, drawn.total_items);
                            if let Some(expected) = baseline {
                                assert!(
                                    (drawn.size_px[0] as i32 - expected as i32).abs() <= 2,
                                    "zoom changed taskbar width at dpi={dpi}"
                                );
                            } else {
                                baseline = Some(drawn.size_px[0]);
                            }
                        }
                        if max_width == 28.0 {
                            assert_eq!(drawn.visible_items, 0);
                        }
                        let text: Vec<_> = output
                            .shapes
                            .iter()
                            .filter_map(|shape| match &shape.shape {
                                egui::Shape::Text(text) => Some((shape.clip_rect, text)),
                                _ => None,
                            })
                            .collect();
                        assert!(!text.is_empty());
                        for (clip, text) in text {
                            assert!(
                                clip.expand(1.0).contains_rect(text.visual_bounding_rect()),
                                "clipped text {}: {:?} vs {:?}",
                                text.galley.text(),
                                text.visual_bounding_rect(),
                                clip
                            );
                        }
                        if zoom == 1.0 && max_width == 600.0 {
                            let width = 900.0 * dpi;
                            let height = 200.0 * dpi;
                            let mut raster =
                                crate::preview_raster::Raster::new(width as usize, height as usize);
                            raster.update_textures(&output.textures_delta);
                            let primitives = ctx.tessellate(output.shapes, output.pixels_per_point);
                            raster.draw(&primitives, output.pixels_per_point);
                            let pixels = raster
                                .buf
                                .iter()
                                .flat_map(|pixel| {
                                    pixel
                                        .iter()
                                        .map(|value| (value.clamp(0.0, 1.0) * 255.0).round() as u8)
                                })
                                .collect();
                            let image =
                                image::RgbaImage::from_raw(width as u32, height as u32, pixels)
                                    .unwrap();
                            let x = (drawn.bounds.left() * output.pixels_per_point).round() as u32;
                            let y = (drawn.bounds.top() * output.pixels_per_point).round() as u32;
                            image::imageops::crop_imm(
                                &image,
                                x,
                                y,
                                drawn.size_px[0],
                                drawn.size_px[1],
                            )
                            .to_image()
                            .save(output_dir.join(format!("{}-{dpi_index}.png", theme.key())))
                            .unwrap();
                        }
                    }
                }
            }
        }
        match previous {
            Some(value) => std::env::set_var("DAOZAI_DATA_DIR", value),
            None => std::env::remove_var("DAOZAI_DATA_DIR"),
        };
    }
}
