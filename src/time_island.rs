//! 时光岛按所选时刻合并日程、待办和已有的逐小时天气。
mod agenda;
mod motion;
mod shore;
use crate::app::{App, Cmd, Env, CALENDAR_PAGE, FOCUS_PAGE, TODO_PAGE, WEATHER_PAGE};
use crate::paint::{self, Card, H};
use crate::theme::{self, W};
use crate::weather::{self, Kind};
use crate::weather_ui::{temp_text, weather_now, MOON, RAIN, SNOW, SUN, SUN_LIGHT};
use agenda::Agenda;
use chrono::{DateTime, Local, TimeZone, Timelike};
use eframe::egui::{self, Color32};
pub(crate) use shore::Backdrop;
use std::f32::consts::{PI, TAU};

pub(crate) const HEIGHT: f32 = 268.;
const LEFT: f32 = 42.;
const SPAN: f32 = 335.;
const Y: f32 = 182.;

#[derive(Default)]
pub(crate) struct State {
    pub(crate) backdrop: Option<Backdrop>,
    pub(crate) demo: bool,
    step: usize,
    drag_origin: usize,
    list_page: Option<usize>,
    pub(crate) repaint_after: Option<std::time::Duration>,
    motion: motion::Motion,
    background: Option<shore::Cache>,
    agenda: Option<Agenda>,
    reminder: Option<(i64, String, bool)>,
    failed: bool,
}

fn clock_hours(now: i64, forecast: &[weather::Hour]) -> Vec<weather::Hour> {
    let first = if let Some(h) = forecast.first() {
        now - (now - h.at).rem_euclid(3600)
    } else {
        let time = local_time(now);
        now - (time.minute() * 60 + time.second()) as i64
    };
    (0..weather::FORECAST_HOURS)
        .map(|i| {
            let at = first + 3600 * i as i64;
            if let Some(h) = forecast.iter().find(|h| h.at == at) {
                return h.clone();
            }
            let hour = forecast.first().map_or_else(
                || local_time(at).hour(),
                |h| (h.hour as i64 + (at - h.at) / 3600).rem_euclid(24) as u32,
            );
            weather::Hour {
                at,
                hour,
                day: (6..18).contains(&hour),
                ..Default::default()
            }
        })
        .collect()
}

fn example() -> [weather::Hour; 9] {
    let codes = [0, 0, 1, 2, 80, 61, 3, 71, 0];
    std::array::from_fn(|i| weather::Hour {
        at: i as i64 * 3600,
        hour: 14 + i as u32,
        temp: Some([24., 24., 23., 21., 19., 16., 9., 1., 0.][i]),
        code: Some(codes[i]),
        day: i < 4,
        wind_scale: Some(if i == 6 { 6 } else { 2 }),
        rain: Some([0, 0, 10, 20, 80, 65, 20, 90, 0][i]),
        ..Default::default()
    })
}

fn at_step(hours: &[weather::Hour], step: usize) -> (&weather::Hour, u32) {
    let idx = (step / 4).min(hours.len() - 1);
    let minutes = if hours.get(idx + 1).is_some_and(|h| h.at - hours[idx].at == 3600) {
        (step % 4) as u32 * 15
    } else {
        0
    };
    (&hours[idx], minutes)
}

fn local_time(at: i64) -> DateTime<Local> {
    Local.timestamp_opt(at, 0).single().unwrap_or_else(Local::now)
}

// 光标中心就是落点，拖动时两翼收拢。只在岛内的有效拖动区域接管系统指针。
fn scrub_cursor(c: &Card, track: &egui::Response, sky: &egui::Response, night: f32) {
    let held = track.is_pointer_button_down_on() || sky.is_pointer_button_down_on();
    if !c.live || !(held || track.hovered() || sky.hovered()) {
        return;
    }
    let Some(pos) = c.ui.input(|i| i.pointer.hover_pos()) else {
        return;
    };
    if !c.painter.clip_rect().shrink(8. * c.s).contains(pos) {
        return;
    }
    if !held
        && c.ui
            .ctx()
            .output(|o| o.cursor_icon == egui::CursorIcon::PointingHand)
    {
        return;
    }
    c.ui.ctx().set_cursor_icon(egui::CursorIcon::None);
    let p = c.to_local(pos);
    let c = &c.shifted(p.x, p.y);
    let radius = if held { 12. } else { 15. };
    let tint = paint::mix(SUN_LIGHT, MOON, night);
    c.fill(
        -radius,
        -7.,
        radius * 2.,
        14.,
        7.,
        Color32::from_rgba_unmultiplied(12, 22, 45, 227),
    );
    c.stroke(-radius, -7., radius * 2., 14., 7., 0.85, paint::alpha(tint, 0.86));
    for d in [-1., 1.] {
        let x = (radius - 4.) * d;
        c.path(
            &[(x - 2.3 * d, -2.4), (x, 0.), (x - 2.3 * d, 2.4)],
            1.3,
            Color32::WHITE,
        );
    }
    c.circle(0., -1.3, 2.75, tint);
    c.seg((-3.4, 1.8), (3.4, 1.8), 1.15, theme::CYAN);
    c.seg((-1.6, 3.7), (1.6, 3.7), 0.85, theme::CYAN);
}

impl App {
    pub(crate) fn shortcut_pages(&self) -> impl Iterator<Item = usize> + '_ {
        self.settings
            .page_order
            .iter()
            .copied()
            .filter(|&page| page != crate::app::TIME_ISLAND_PAGE && page != TODO_PAGE && self.module_on(page))
    }

    pub(crate) fn page_time_island(&mut self, c: &Card, header: &Card, env: &Env, cmds: &mut Vec<Cmd>) {
        let now = weather_now(env);
        let demo = crate::app::test_scenes_enabled() && self.time_island.demo;
        let weather_on = self.module_on(WEATHER_PAGE);
        let tasks = self.module_on(TODO_PAGE);
        let calendar = self.module_on(CALENDAR_PAGE);
        let available = self.weather.snapshot.as_ref().filter(|_| weather_on && !demo);
        let forecast = available.map_or(&[][..], |s| s.forecast_hours(now));
        let key = (
            now.div_euclid(60) * 60,
            calendar,
            tasks,
            forecast.first().map(|h| h.at),
        );
        if self
            .time_island
            .agenda
            .as_ref()
            .is_none_or(|a| a.key != key || env.t - a.checked >= 5.)
        {
            self.time_island.agenda = Some(self.island_agenda(key, env.t, forecast));
            self.time_island.reminder = None;
        }
        let stale = available.is_some_and(|s| self.weather_is_stale(s)) || self.weather.error.is_some();
        let visible = self.open
            && self.module_on(crate::app::TIME_ISLAND_PAGE)
            && self.page == crate::app::TIME_ISLAND_PAGE
            && c.live
            && !env.fullscreen_hidden
            && !env.screen_locked;
        let state = &mut self.time_island;
        let agenda = state.agenda.as_ref().unwrap();
        let hours = &agenda.hours[..];
        let live_c = c;
        let list_open = state.list_page.is_some();
        let muted = c.ghost();
        let c = if list_open { &muted } else { c };
        let switch = crate::app::test_scenes_enabled().then(|| {
            c.hit(318., 39., 63., 23., "island-example")
                .on_hover_cursor(egui::CursorIcon::PointingHand)
        });
        let from = crate::skin_paint::shape_count(c.ui.ctx(), c.painter.layer_id());
        let mut jump = None;

        let max = (hours.len() - 1) * 4;
        let margin = crate::app::STATUS_BODY_MARGIN;
        let width = crate::app::PW - 2. * margin;
        let drag = c.hit_drag(margin, 162., width, 51., "island-timeline");
        let scene = c.hit_drag(margin, 62., width, 99., "island-sky");
        if scene.drag_started() {
            state.drag_origin = state.step;
        }
        let target = if drag.is_pointer_button_down_on() || drag.clicked() {
            drag.interact_pointer_pos()
                .map(|p| (c.to_local(p).x - LEFT) / SPAN * max as f32)
        } else if scene.dragged() {
            c.ui.input(|i| i.pointer.press_origin())
                .zip(scene.interact_pointer_pos())
                .map(|(start, end)| state.drag_origin as f32 + (end.x - start.x) * max as f32 / (c.s * SPAN))
        } else {
            None
        };
        let next = target.map_or(state.step, |t| t.round() as usize).min(max);
        if state.step != next {
            state.failed = false;
            state.step = next;
        }
        let step = state.step;
        let (hour, min) = at_step(hours, step);
        let min = if !demo && hour.at <= now && now < hour.at + 3600 {
            min.max(((now - hour.at) / 60) as u32)
        } else {
            min
        };
        let at = hour.at + min as i64 * 60;
        let current = available.filter(|s| at == key.0 && (0..3600).contains(&(now - s.at)) && !stale);
        let code = current.map(|s| s.code).or(hour.code);
        let kind = weather::kind(code.unwrap_or(3), hour.day);
        let wet = matches!(kind, Kind::Drizzle | Kind::Rain | Kind::Shower | Kind::Thunder);
        let wind = current
            .and_then(|s| s.wind)
            .map_or(hour.wind_scale.unwrap_or_default() >= 5, |kmh| kmh >= 28.8);
        let sun = available.and_then(|s| {
            s.sun_times
                .iter()
                .chain(&s.next_sun_times)
                .find(|d| (d.day_start..d.day_end).contains(&at))
        });
        let h = hour.hour as f32 + min as f32 / 60.;
        let (daylight, day_minutes) = sun.map_or(((h - 6.) / 12., 720.), |d| {
            let day = (d.sunset - d.sunrise).max(1) as f32;
            ((at - d.sunrise) as f32 / day, day / 60.)
        });
        let Some(backdrop) = state.backdrop.take() else {
            return;
        };
        let active = visible
            && !list_open
            && crate::bar_layout::animations_enabled()
            && c.ui.style().animation_time > 0.;
        let (view, elapsed, delay) =
            state
                .motion
                .frame(motion::Scene::at(daylight, day_minutes, kind, wind), env, active);
        state.repaint_after = delay;
        let light = backdrop
            .palette
            .as_ref()
            .is_some_and(crate::skin_paint::light_paper);
        let fg = if light {
            Color32::from_rgb(43, 37, 54)
        } else {
            theme::WHITE
        };
        let accent = if light {
            Color32::from_rgb(147, 76, 21)
        } else {
            SUN
        };
        shore::draw(
            &c.shifted(24., 36.),
            view,
            elapsed,
            backdrop,
            light,
            &mut state.background,
        );
        if list_open {
            let target = agenda.list(live_c, &mut state.list_page, at, light);
            crate::skin_paint::tone_since(c.ui.ctx(), c.painter.layer_id(), from, |color, _| color);
            if let Some((page, focus)) = target {
                self.open_island_plan(page, focus);
            }
            return;
        }

        let city = if demo {
            crate::tr!("时光岛  ·  演示", "Time Isle  ·  Demo").into()
        } else if let Some(s) = available.filter(|_| !forecast.is_empty() || current.is_some()) {
            format!(
                "{}  ·  {}",
                s.place,
                if current.is_some() {
                    crate::tr!("实况", "Now")
                } else if stale {
                    crate::tr!("缓存", "Cached")
                } else {
                    crate::tr!("逐小时预报", "Hourly")
                }
            )
        } else {
            crate::tr!("本机时间", "Local time").into()
        };
        c.text(
            42.,
            58.,
            &c.fit(&city, 10.5, W::Semibold, 162.),
            10.5,
            W::Semibold,
            paint::alpha(fg, 0.88),
            H::Left,
        );
        let time = format!("{:02}:{min:02}", hour.hour);
        let width = c.text(40., 91., &time, 30., W::Bold, fg, H::Left);
        if hour.hour < hours[0].hour && !demo {
            c.text(
                47. + width,
                88.,
                crate::tr!("明天", "Tomorrow"),
                10.,
                W::Semibold,
                fg,
                H::Left,
            );
        }
        let temp = current
            .map(|s| s.temp)
            .or(hour.temp)
            .map(temp_text)
            .unwrap_or_else(|| "—".into());
        let label = code.map(weather::describe).unwrap_or("—");
        let rain = hour
            .rain
            .map(|n| crate::tr!("  ·  降水 {n}%","  ·  Rain {n}%";))
            .unwrap_or_default();

        let text = if demo || code.is_some() {
            format!("{temp}  {label}{rain}")
        } else if weather_on {
            crate::tr!("逐小时预报待更新", "Waiting for hourly data").into()
        } else {
            crate::tr!("天气已关闭", "Weather is off").into()
        };
        c.text(
            42.,
            111.,
            &c.fit(&text, 11., W::Semibold, 176.),
            11.,
            W::Semibold,
            fg,
            H::Left,
        );
        let plan = agenda.next(at);
        let target = agenda.summary(c, &mut state.list_page, at, light);
        if state.list_page.is_some() {
            state.repaint_after = None;
        }
        let mut last = 0.;
        for plan in &agenda.plans {
            if plan.start > hours.last().unwrap().at {
                break;
            }
            let x = LEFT + (plan.start - hours[0].at) as f32 * SPAN / (max as f32 * 900.);
            if x >= LEFT && x - last > 5. {
                c.circle(
                    x,
                    Y - 10.,
                    2.,
                    if plan.page == TODO_PAGE {
                        if light {
                            Color32::from_rgb(19, 106, 146)
                        } else {
                            theme::CYAN
                        }
                    } else {
                        accent
                    },
                );
                last = x;
            }
        }
        for i in 0..=max {
            let x = LEFT + i as f32 * SPAN / max.max(1) as f32;
            let major = i % 4 == 0;
            let r = if major { 4. } else { 2. };
            c.seg(
                (x, Y - r),
                (x, Y + r),
                1.,
                paint::alpha(fg, if major { 0.76 } else { 0.35 }),
            );
            if major && (i == max || (i % 8 == 0 && max - i >= 6)) {
                let label = if i == 0 && !demo && (hours[0].at..hours[0].at + 3600).contains(&now) {
                    crate::tr!("现在", "Now").to_string()
                } else {
                    format!("{:02}:00", hours[i / 4].hour)
                };
                c.text(
                    x,
                    202.,
                    &label,
                    9.5,
                    W::Regular,
                    paint::alpha(fg, 0.90),
                    H::Center,
                );
            }
        }
        let x = LEFT + step as f32 * SPAN / max.max(1) as f32;
        let tint = if light {
            accent
        } else {
            paint::mix(SUN_LIGHT, RAIN, view.night)
        };
        c.seg((LEFT, Y), (LEFT + SPAN, Y), 1.2, paint::alpha(fg, 0.30));
        if step > 0 {
            c.seg((LEFT, Y), (x, Y), 1.5, tint)
        }
        c.glow(x, Y, 15., paint::alpha(tint, 0.6));
        c.circle(x, Y, 6., Color32::WHITE);

        if let Some(switch) = &switch {
            c.fill(
                319.,
                41.,
                61.,
                19.,
                9.5,
                if light {
                    Color32::from_white_alpha(if switch.hovered() { 225 } else { 156 })
                } else {
                    Color32::from_black_alpha(if switch.hovered() { 185 } else { 115 })
                },
            );
            c.centered_text(
                349.5,
                50.5,
                if demo {
                    crate::tr!("退出演示", "End demo")
                } else {
                    crate::tr!("看演示", "Demo")
                },
                10.,
                W::Semibold,
                fg,
                H::Center,
            );
        }
        let reminder = wet && !demo && tasks && at - 600 > now + 59;
        let on_umbrella = reminder
            && c.ui.input(|i| {
                i.pointer
                    .hover_pos()
                    .is_some_and(|p| c.rect(242., 83., 76., 84.).contains(p))
            });
        if visible && !on_umbrella && state.list_page.is_none() {
            scrub_cursor(c, &drag, &scene, view.night);
        }
        crate::skin_paint::tone_since(c.ui.ctx(), c.painter.layer_id(), from, |color, _| color);
        let pending = agenda.pending;
        let gap = match plan {
            Some(p) if p.start <= at => {
                if p.end.is_some_and(|end| end > at) {
                    crate::tr!("日程进行中", "In progress").into()
                } else {
                    crate::tr!("正好到点", "Due now").into()
                }
            }
            Some(p) => {
                let minutes = (p.start - at + 59) / 60;
                if minutes >= 60 {
                    crate::tr!("离下一项还有 {} 小时 {} 分","Next in {} h {} min";minutes/60, minutes%60)
                } else {
                    crate::tr!("离下一项还有 {minutes} 分钟","Next in {minutes} min";)
                }
            }
            None => crate::tr!("左右拖动，预览接下来的时光", "Drag to explore the day").into(),
        };
        c.centered_text(28., 235., &gap, 11.5, W::Semibold, theme::WHITE, H::Left);
        if demo {
            c.centered_text(
                390.,
                235.,
                crate::tr!("演示安排", "Sample plans"),
                11.,
                W::Regular,
                theme::GRAY,
                H::Right,
            );
        } else {
            let shortcut = self
                .settings
                .time_island_shortcut
                .filter(|page| self.shortcut_pages().any(|p| p == *page));
            for page in tasks.then_some(TODO_PAGE).into_iter().chain(shortcut) {
                let x = if page == TODO_PAGE && shortcut.is_some() {
                    235.
                } else {
                    318.
                };
                let label = match page {
                    TODO_PAGE => crate::tr!("待办 {pending}","Tasks {pending}";),
                    FOCUS_PAGE => crate::tr!("去专注", "Focus").to_owned(),
                    _ => self.navigation_page_name(page).to_owned(),
                };
                let button = c
                    .hit(x, 222., 76., 26., ("island-open", page))
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                c.fill(
                    x,
                    223.,
                    76.,
                    24.,
                    12.,
                    paint::alpha(theme::CYAN, if button.hovered() { 0.24 } else { 0.12 }),
                );
                c.centered_text(
                    x + 38.,
                    235.,
                    &c.fit(&label, 11., W::Semibold, 70.),
                    11.,
                    W::Semibold,
                    theme::CYAN,
                    H::Center,
                );
                if button.clicked() {
                    jump = Some(page);
                }
            }
            if weather_on && (!forecast.is_empty() || current.is_some()) {
                self.weather_credit(c, HEIGHT - 4., true, cmds);
            }
            if step > 0 {
                header.centered_text(
                    319.,
                    18.,
                    crate::tr!("回到现在", "Now"),
                    11.,
                    W::Semibold,
                    theme::CYAN,
                    H::Center,
                );
                if header
                    .hit(290., 6., 58., 24., "island-now")
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    self.time_island.step = 0;
                    self.time_island.failed = false;
                }
            }
        }
        if let Some((page, focus)) = target {
            self.open_island_plan(page, focus);
        }
        if reminder {
            let from = crate::skin_paint::shape_count(c.ui.ctx(), c.painter.layer_id());
            self.umbrella_reminder(c, at - 600);
            crate::skin_paint::tone_since(c.ui.ctx(), c.painter.layer_id(), from, |color, _| color);
        }
        if let Some(page) = jump {
            self.show_page(page);
        }
        if switch.is_some_and(|r| r.clicked()) {
            self.time_island = State {
                demo: !demo,
                step: if demo { 0 } else { 12 },
                motion: std::mem::take(&mut self.time_island.motion),
                ..Default::default()
            };
            c.ui.ctx().request_repaint();
        }
    }

    fn umbrella_reminder(&mut self, c: &Card, at: i64) {
        let title = crate::tr!("出门记得带伞", "Take an umbrella");
        let button = c
            .hit(242., 83., 76., 84., "umbrella")
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        let cache = &mut self.time_island.reminder;
        if button.clicked() || cache.as_ref().is_none_or(|(time, _, _)| *time != at) {
            let due = local_time(at).format("%Y-%m-%d %H:%M").to_string();
            let saved =
                self.todos.items.iter().any(|item| {
                    item.due.as_ref() == Some(&due) && item.text == title && item.done_on.is_none()
                });
            *cache = Some((at, due, saved));
        }
        let (_, due, saved) = cache.as_ref().unwrap();
        let saved = *saved;
        let button=button.on_hover_ui(|ui| {
            ui.label(crate::tr!("提前 10 分钟提醒带伞，电脑本地时间 {due}","Remind me 10 minutes before, local time {due}";));
        });
        let mut added = saved;
        if button.clicked() && !saved {
            let mut list = self.todos.clone();
            let mut item = crate::model::TodoItem::new(title);
            item.due = Some(due.clone());
            list.items.push(item);
            if list.try_save().is_ok() {
                self.todos = list;
                added = true;
                self.time_island.failed = false;
                self.time_island.agenda = None;
            } else {
                self.time_island.failed = true
            }
        }
        let label = if added {
            crate::tr!("已设 {}","Set {}";&due[11..])
        } else if self.time_island.failed {
            crate::tr!("重试", "Retry").into()
        } else {
            crate::tr!("提醒带伞", "Remind me").into()
        };
        c.fill(242., 149., 76., 18., 9., SUN_LIGHT);
        c.centered_text(
            280.,
            158.,
            &label,
            9.5,
            W::Semibold,
            Color32::from_gray(30),
            H::Center,
        );
    }
}
