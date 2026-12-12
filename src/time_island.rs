//! 时光岛按所选时刻合并日程、待办和已有的逐小时天气。
mod shore;
use crate::app::{App, Cmd, Env, CALENDAR_PAGE, FOCUS_PAGE, TODO_PAGE, WEATHER_PAGE};
use crate::paint::{self, Card, H};
use crate::theme::{self, W};
use crate::weather::{self, Kind};
use crate::weather_ui::{temp_text, weather_now, MOON, RAIN, SNOW, SUN, SUN_LIGHT};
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
    moved: f64,
    conditions: (bool, bool, bool),
    agenda: Option<Agenda>,
    failed: bool,
}

struct Plan {
    start: i64,
    end: Option<i64>,
    label: String,
    page: usize,
}

struct Agenda {
    key: (i64, bool, bool, Option<i64>),
    hours: Vec<weather::Hour>,
    untimed: Option<String>,
    checked: f64,
    plans: Vec<Plan>,
    pending: usize,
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
    let codes = [0, 0, 1, 2, 80, 61, 3, 0, 0];
    std::array::from_fn(|i| weather::Hour {
        at: i as i64 * 3600,
        hour: 14 + i as u32,
        temp: Some([24., 24., 23., 21., 19., 18., 18., 17., 17.][i]),
        code: Some(codes[i]),
        day: i < 4,
        rain: Some([0, 0, 10, 20, 80, 65, 20, 5, 0][i]),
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

impl App {
    // 同一时间轴在拖动时共用一次合并结果。只读本地与已同步的记录。
    fn island_agenda(
        &self,
        key: (i64, bool, bool, Option<i64>),
        checked: f64,
        forecast: &[weather::Hour],
    ) -> Agenda {
        let (now, calendar, tasks, _) = key;
        let mut plans = Vec::new();
        let mut pending = 0;
        let mut untimed = None;
        if self.time_island.demo {
            for (hour, title) in [
                (14, crate::tr!("脚本讨论", "Script review")),
                (16, crate::tr!("剪片", "Edit video")),
                (18, crate::tr!("出门聚餐", "Dinner")),
                (20, crate::tr!("河边散步", "Riverside walk")),
            ] {
                plans.push(Plan {
                    start: (hour - 14) * 3600,
                    end: None,
                    label: format!("{hour}:00  {title}"),
                    page: CALENDAR_PAGE,
                });
            }
            return Agenda {
                key,
                hours: example().into(),
                untimed,
                checked,
                plans,
                pending,
            };
        }
        let day = local_time(now).date_naive();
        let mut add = |start: i64, end: Option<i64>, title: &str, page: usize| {
            if start <= now + 86400 && (start >= now || end.is_some_and(|t| t > now)) {
                let at = local_time(start);
                let prefix = if at.date_naive() > day {
                    crate::tr!("明天 ", "Tomorrow ")
                } else {
                    ""
                };
                plans.push(Plan {
                    start,
                    end,
                    label: format!("{prefix}{}  {title}", at.format("%H:%M")),
                    page,
                });
            }
        };
        if calendar {
            for entry in self.timed_entries(day, now, now + 86400) {
                let event = entry.event;
                add(event.start, event.end, &event.title, CALENDAR_PAGE);
            }
        }
        if tasks {
            for date in day.iter_days().take(2) {
                let today = date.to_string();
                let mut task = |due: Option<&str>, title: &str, repeat: bool| {
                    if date == day {
                        pending += 1;
                        if untimed.is_none() && due.is_none() {
                            untimed = Some(crate::tr!("待办  {title}","Task  {title}";));
                        }
                    }
                    let Some(due) = due.filter(|d| repeat || d.get(..10) == Some(today.as_str())) else {
                        return;
                    };
                    let Some(clock) = due
                        .get(11..16)
                        .and_then(|s| chrono::NaiveTime::parse_from_str(s, "%H:%M").ok())
                    else {
                        return;
                    };
                    if let Some(t) = date.and_time(clock).and_local_timezone(Local).earliest() {
                        add(t.timestamp(), None, title, TODO_PAGE);
                    }
                };
                for item in &self.todos.items {
                    if !item.done_for(&today) && item.scheduled_on(&today) {
                        task(item.due.as_deref(), &item.text, item.is_repeating());
                    }
                }
                for item in self.synced_tasks().filter(|t| !t.completed) {
                    task(item.due.as_deref(), &item.title, false);
                }
            }
        }
        plans.sort_by_key(|plan| plan.start);
        Agenda {
            key,
            hours: clock_hours(now, forecast),
            untimed,
            checked,
            plans,
            pending,
        }
    }

    pub(crate) fn page_time_island(&mut self, c: &Card, header: &Card, env: &Env, cmds: &mut Vec<Cmd>) {
        let now = weather_now(env);
        let demo = self.time_island.demo;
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
        }
        let stale = available.is_some_and(|s| self.weather_is_stale(s)) || self.weather.error.is_some();
        let state = &mut self.time_island;
        let agenda = state.agenda.as_ref().unwrap();
        let hours = &agenda.hours[..];
        let switch = c
            .hit(318., 39., 63., 23., "island-example")
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        let from = crate::skin_paint::shape_count(c.ui.ctx(), c.painter.layer_id());
        let mut jump = None;

        let max = (hours.len() - 1) * 4;
        let margin = crate::app::STATUS_BODY_MARGIN;
        let width = crate::app::PW - 2. * margin;
        let drag = c
            .hit_drag(margin, 162., width, 51., "island-timeline")
            .on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
        let scene = c
            .hit_drag(margin, 62., width, 99., "island-sky")
            .on_hover_cursor(egui::CursorIcon::Grab);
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
        let kind = weather::kind(hour.code.unwrap_or(3), hour.day);
        let wet = matches!(kind, Kind::Drizzle | Kind::Rain | Kind::Shower | Kind::Thunder);
        let snow = kind == Kind::Snow;
        let wind = hour.wind_scale.unwrap_or_default() >= 5;
        if state.conditions != (wet, snow, wind) {
            state.conditions = (wet, snow, wind);
            state.moved = env.t;
        }
        let elapsed = (env.t - state.moved).clamp(0., 1.5) as f32;
        let active = wet || snow || wind;
        if active && c.live && elapsed < 1.5 {
            c.ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(40));
        }
        let sun = available.filter(|_| !demo).and_then(|s| {
            s.sun_times
                .iter()
                .chain(&s.next_sun_times)
                .find(|d| (d.day_start..d.day_end).contains(&at))
        });
        let h = hour.hour as f32 + min as f32 / 60.;
        let daylight = sun.map_or((h - 6.) / 12., |d| {
            (at - d.sunrise) as f32 / (d.sunset - d.sunrise).max(1) as f32
        });
        let night = if sun.is_some() {
            !(0.0..1.).contains(&daylight)
        } else {
            !hour.day
        };
        let scene = shore::Scene {
            night,
            daylight,
            wet,
            snow,
            wind,
            kind,
            elapsed,
        };
        let Some(backdrop) = state.backdrop.take() else {
            return;
        };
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
        shore::draw(&c.shifted(24., 36.), scene, backdrop, light);

        let city = if demo {
            crate::tr!("时光岛  ·  演示", "Time Isle  ·  Demo").into()
        } else if let Some(s) = available.filter(|_| !forecast.is_empty()) {
            format!(
                "{}  ·  {}",
                s.place,
                if stale {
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
        let temp = hour.temp.map(temp_text).unwrap_or_else(|| "—".into());
        let label = hour.code.map(weather::describe).unwrap_or("—");
        let rain = hour
            .rain
            .map(|n| crate::tr!("  ·  降水 {n}%","  ·  Rain {n}%";))
            .unwrap_or_default();

        let text = if demo || hour.code.is_some() {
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
        let plan = agenda
            .plans
            .iter()
            .find(|p| p.start >= at || p.end.is_some_and(|end| end > at));
        let mut hint = plan.map_or_else(
            || {
                if let Some(title) = &agenda.untimed {
                    title.clone()
                } else if !demo && !tasks && !calendar {
                    crate::tr!("日程和待办已关闭", "Calendar & tasks off").into()
                } else {
                    crate::tr!("暂无定时安排", "No timed plans").into()
                }
            },
            |p| p.label.clone(),
        );
        if plan.is_some()
            && !demo
            && (local_time(hour.at).hour() != hour.hour || local_time(hour.at).minute() != 0)
        {
            hint.insert_str(0, crate::tr!("本机 ", "PC "));
        }
        let visible = c.fit(&hint, 10.5, W::Semibold, 156.);
        let w = c.text_w(&visible, 10.5, W::Semibold) + 22.;
        c.fill(
            40.,
            122.,
            w,
            22.,
            11.,
            if light {
                Color32::from_white_alpha(165)
            } else {
                Color32::from_black_alpha(100)
            },
        );
        c.circle(49., 133., 2., accent);
        c.centered_text(56., 133., &visible, 10.5, W::Semibold, fg, H::Left);

        if !demo && (plan.is_some() || agenda.untimed.is_some()) {
            if c.hit(40., 122., w, 22., "island-agenda")
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text(&hint)
                .clicked()
            {
                jump = Some(plan.map_or(TODO_PAGE, |p| p.page));
            }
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
        } else if night {
            RAIN
        } else {
            SUN_LIGHT
        };
        c.seg((LEFT, Y), (LEFT + SPAN, Y), 1.2, paint::alpha(fg, 0.30));
        if step > 0 {
            c.seg((LEFT, Y), (x, Y), 1.5, tint)
        }
        c.glow(x, Y, 15., paint::alpha(tint, 0.6));
        c.circle(x, Y, 6., Color32::WHITE);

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

        crate::skin_paint::tone_since(c.ui.ctx(), c.painter.layer_id(), from, |color, _| color);
        let pending = agenda.pending;
        let calendar_day = plan
            .filter(|p| jump == Some(CALENDAR_PAGE) && p.page == CALENDAR_PAGE)
            .map(|p| local_time(at.max(p.start)).date_naive());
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
            for (x, page, label) in [
                (235., TODO_PAGE, crate::tr!("待办 {pending}","Tasks {pending}";)),
                (318., FOCUS_PAGE, crate::tr!("去专注", "Focus").to_owned()),
            ] {
                if !self.module_on(page) {
                    continue;
                }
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
            if weather_on && !forecast.is_empty() {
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
                    self.time_island = State {
                        moved: env.t,
                        ..Default::default()
                    };
                }
            }
        }
        if let Some(day) = calendar_day {
            self.calendar.agenda = false;
            self.select_calendar_day(day);
        }
        if wet && !demo && tasks && at - 600 > now + 59 {
            let from = crate::skin_paint::shape_count(c.ui.ctx(), c.painter.layer_id());
            self.umbrella_reminder(c, at - 600);
            crate::skin_paint::tone_since(c.ui.ctx(), c.painter.layer_id(), from, |color, _| color);
        }
        if let Some(page) = jump {
            self.show_page(page);
        }
        if switch.clicked() {
            self.time_island = State {
                demo: !demo,
                step: if demo { 0 } else { 12 },
                moved: env.t,
                ..Default::default()
            };
            c.ui.ctx().request_repaint();
        }
    }

    fn umbrella_reminder(&mut self, c: &Card, at: i64) {
        let due = local_time(at).format("%Y-%m-%d %H:%M").to_string();
        let title = crate::tr!("出门记得带伞", "Take an umbrella");
        let saved = self
            .todos
            .items
            .iter()
            .any(|item| item.due.as_ref() == Some(&due) && item.text == title && item.done_on.is_none());
        let button=c.hit(242.,83.,76.,84.,"umbrella").on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(crate::tr!("提前 10 分钟提醒带伞，电脑本地时间 {due}","Remind me 10 minutes before, local time {due}";));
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
