//! Notification layout and motion, shared by the taskbar's live and captured frames.
use super::*;
use crate::extras::{Alert, AlertSource};
use crate::taskbar_layout::{Action, Hit, NoticeOp};

#[derive(Clone)]
pub(super) struct NoticeLayer {
    pub alert: Alert,
    pub motion: Spring,
    pub offset: Spring,
}
#[derive(Clone, Default)]
struct Layers {
    at: Option<f64>,
    items: Vec<NoticeLayer>,
}
#[derive(Clone)]
struct WidthMotion {
    at: f64,
    spring: Spring,
}

pub(super) fn reset_width(ctx:&egui::Context) {
    ctx.data_mut(|d|d.remove::<WidthMotion>(egui::Id::new("taskbar-width-spring")));
}

pub(super) fn hold_width(ctx: &egui::Context, width: f32) {
    let at = ctx.input(|i| i.time);
    ctx.data_mut(|d| {
        d.insert_temp(
            egui::Id::new("taskbar-width-spring"),
            WidthMotion {
                at,
                spring: Spring::new(width, CLOSE.0, CLOSE.1),
            },
        )
    });
}

pub(super) fn spring_width(ctx: &egui::Context, target: f32, maximum: f32) -> (f32, bool) {
    let id = egui::Id::new("taskbar-width-spring");
    let target = target.clamp(28.0, maximum.max(28.0));
    let now = ctx.input(|input| input.time);
    let (width, moving) = ctx.data_mut(|data| {
        let mut state = data.get_temp::<WidthMotion>(id).unwrap_or(WidthMotion {
            at: now,
            spring: Spring::new(target, CLOSE.0, CLOSE.1),
        });
        state.spring.target = target;
        if now > state.at {
            state.spring.step((now - state.at).min(0.1) as f32);
            state.at = now;
        }
        let moving = !state.spring.settled(target.max(1.0));
        let width = state.spring.pos.clamp(28.0, maximum.max(28.0));
        data.insert_temp(id, state);
        (width, moving)
    });
    if moving {
        ctx.request_repaint_after(std::time::Duration::from_millis(16));
    }
    (width, moving)
}

pub(super) fn signature(a: &Alert) -> String {
    if a.is_hud() && matches!(a.title.as_str(), "系统音量" | "屏幕亮度") {
        format!("{:?}:{}:{}", a.source, a.title, a.simulated)
    } else {
        format!("{:?}:{}:{}:{}", a.source, a.title, a.body, a.simulated)
    }
}

impl App {
    pub(super) fn taskbar_current_notice(&self) -> Option<Alert> {
        self.notice
            .clone()
            .filter(|a| !(a.simulated && a.title == "同步歌词"))
            .or_else(|| {
                let (text, at) = self.toast.as_ref().filter(|(_, at)| self.t - at < 2.4)?;
                Some(Alert {
                    simulated: false,
                    title: "操作结果提示".into(),
                    body: text.clone(),
                    source: AlertSource::Internal,
                    page: usize::MAX,
                    at: *at,
                    duration: 2.4,
                    bluetooth: None,
                    meeting: None,
                    unread: None,
                })
            })
    }
    pub(super) fn taskbar_notice_layers(
        &self,
        ctx: &egui::Context,
        active: Option<&Alert>,
        hidden: bool,
    ) -> Vec<NoticeLayer> {
        let id = egui::Id::new("taskbar-notice-layers");
        let now = ctx.input(|i| i.time);
        let layers = ctx.data_mut(|data| {
            let initial = data.get_temp::<Layers>(id).is_none();
            let mut state = data.get_temp::<Layers>(id).unwrap_or_default();
            let wanted = active.map(signature);
            if let Some(alert) = active {
                if let Some(layer) = state
                    .items
                    .iter_mut()
                    .find(|layer| Some(signature(&layer.alert)) == wanted)
                {
                    layer.alert = alert.clone();
                } else {
                    state.items.push(NoticeLayer {
                        alert: alert.clone(),
                        motion: Spring::new(if initial { 1.0 } else { 0.0 }, CLOSE.0, CLOSE.1),
                        offset: Spring::new(if initial { 0.0 } else { 8.0 }, 330.0, 1.0),
                    });
                }
            }
            let dt = state.at.map_or(0.0, |at| (now - at).clamp(0.0, 0.1) as f32);
            for layer in &mut state.items {
                layer.motion.target = if Some(signature(&layer.alert)) == wanted {
                    1.0
                } else {
                    0.0
                };
                layer.offset.target = if layer.motion.target == 1.0 {
                    0.0
                } else {
                    -8.0
                };
                if hidden {
                    layer.motion.snap(layer.motion.target);
                    layer.offset.snap(layer.offset.target);
                } else {
                    layer.motion.step(dt);
                    layer.offset.step(dt);
                }
            }
            state.at = Some(now);
            state
                .items
                .retain(|layer| layer.motion.target > 0.0 || !layer.motion.settled(1.0));
            if state.items.len() > 4 {
                state
                    .items
                    .sort_by(|a, b| b.motion.pos.total_cmp(&a.motion.pos));
                state.items.truncate(4);
            }
            let result = state.items.clone();
            data.insert_temp(id, state);
            result
        });
        if layers
            .iter()
            .any(|l| !l.motion.settled(1.0) || !l.offset.settled(1.0))
        {
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        }
        layers
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Kind {
    Hud,
    Code,
    Single,
    Message,
}
pub(super) struct NoticeView {
    pub kind: Kind,
    pub title: String,
    pub detail: String,
    pub primary: String,
    pub secondary: Option<&'static str>,
    pub width: f32,
}
impl App {
    pub(super) fn taskbar_notice_view(&self, c: &Card, a: &Alert, maximum: f32) -> NoticeView {
        let mut v = NoticeView {
            kind: Kind::Single,
            title: a.display_title().into(),
            detail: a.display_body().into_owned(),
            primary: "查看".into(),
            secondary: None,
            width: 390.0,
        };
        if a.is_hud() && a.title != "蓝牙设备" {
            v.kind = Kind::Hud;
            v.width = HUD_W;
            return v;
        }
        if a.title == "蓝牙设备" {
            let (name, status) = a.body.split_once(" · ").unwrap_or((&a.body, ""));
            v.title = name.into();
            v.detail = status.into();
            v.primary.clear();
        } else if let AlertSource::MailCode(account, uid) = &a.source {
            v.kind = Kind::Code;
            v.primary = "复制".into();
            if a.simulated {
                v.title = "482916".into();
                v.detail = "调试验证码".into();
            } else if let Some(item) = self.mail.alert_code_item(
                account,
                *uid,
                self.t,
                self.settings.mail_code_hide_seconds,
            ) {
                v.title = item.code.clone().unwrap_or_default();
                v.detail = item.from.clone();
            } else {
                v.title = "—".into();
                v.detail = "验证码已隐藏".into();
                v.primary.clear();
            }
        } else if let Some((meeting, _)) = &a.meeting {
            v.title = meeting.title.clone();
            let left = meeting.start - chrono::Local::now().timestamp();
            let time = chrono::DateTime::from_timestamp(meeting.start, 0)
                .map(|t| t.with_timezone(&chrono::Local).format("%H:%M").to_string())
                .unwrap_or_else(|| meeting.at.clone());
            v.detail = format!(
                "{time} · {}",
                if left > 0 {
                    format!("{} 分钟后", (left + 59) / 60)
                } else {
                    "正在开始".into()
                }
            );
            v.secondary = Some("关闭");
        } else if let Some(health) = a.health() {
            v.title = if health == crate::extras::HealthReminder::Water {
                "该喝水了"
            } else {
                "起来活动一下"
            }
            .into();
            v.detail.clear();
            v.primary = if health == crate::extras::HealthReminder::Water {
                "喝一口"
            } else {
                "起身了"
            }
            .into();
            v.secondary = Some("知道了");
        } else if a.page == FOCUS_PAGE {
            v.title = a.body.clone();
            v.detail = "专注计时".into();
            v.primary = "开始".into();
        } else if a.title == "待办到时间了" {
            v.title = a.body.clone();
            v.detail = "待办".into();
        } else if a.messenger().is_some()
            || matches!(a.source, AlertSource::External(_))
            || a.title == "新邮件"
        {
            v.kind = Kind::Message;
            if a.messenger().is_some() {
                v.secondary = Some("关闭");
            }
            if matches!(a.source, AlertSource::External(_)) {
                v.primary = "关闭".into();
            }
        }
        #[cfg(windows)]
        if let AlertSource::Plugin { source, id } = &a.source {
            if let Some((title, label)) = self.taskbar_plugin_caption(source, id) {
                v.title = title;
                v.primary = label;
            }
            v.kind = Kind::Message;
            v.secondary = Some("详情");
        }
        if a.simulated && a.title == "未读来源叠放" {
            v.title = "3 个未读来源".into();
            v.detail.clear();
            v.width = 390.0;
            return v;
        }
        if matches!(
            a.title.as_str(),
            "操作结果提示" | "音乐功能暂停" | "岛仔已暂停音乐功能"
        ) {
            v.title = a.body.clone();
            v.detail.clear();
            v.primary.clear();
        }
        if a.title == "电量偏低" {
            v.width = 390.0_f32.min(maximum);
            return v;
        }
        let buttons = if v.primary.is_empty() {
            0.0
        } else {
            74.0 + if v.secondary.is_some() { 64.0 } else { 0.0 }
        };
        let natural = match v.kind {
            Kind::Code => c.text_w(&v.title, 26.0, W::Bold) + buttons + 64.0,
            Kind::Message => (c.text_w(&v.title, 11.5, W::Semibold)
                + c.text_w(&v.detail, 15.0, W::Semibold)
                + buttons
                + 68.0)
                .clamp(390.0, 560.0),
            _ => {
                c.text_w(&v.title, 16.0, W::Semibold)
                    + c.text_w(&v.detail, 12.0, W::Regular)
                    + buttons
                    + 70.0
            }
        };
        v.width = natural.clamp(260.0, maximum.max(260.0)).min(maximum);
        v
    }
    pub(super) fn paint_taskbar_card(
        &mut self,
        c: &Card,
        a: &Alert,
        v: &NoticeView,
        width: f32,
        height: f32,
        interactive: bool,
    ) -> Vec<Hit> {
        let mut hits = Vec::new();
        let id = super::taskbar_notices::key(a);
        if v.kind == Kind::Hud {
            let scale = (height / 38.0).min(1.0).min(width / HUD_W);
            let hc = c
                .shifted((width - HUD_W * scale) / 2.0, (height - 38.0 * scale) / 2.0)
                .scaled(0.0, 0.0, scale);
            self.draw_notice(
                &hc,
                Rect::from_min_size(Pos2::ZERO, egui::vec2(HUD_W, 38.0)),
                a,
                &mut Vec::new(),
            );
            if a.title == "系统音量" {
                hit(
                    &mut hits,
                    &hc,
                    12.0,
                    7.0,
                    28.0,
                    25.0,
                    NoticeOp::ToggleMute,
                    &id,
                    interactive,
                );
                hit(
                    &mut hits,
                    &hc,
                    HUD_TRACK_X,
                    7.0,
                    HUD_TRACK_W,
                    25.0,
                    NoticeOp::Volume(0),
                    &id,
                    interactive,
                );
            }
            return hits;
        }
        let cy = height / 2.0;
        if a.title == "电量偏低" {
            crate::extras::notice_badge(c, 22.0, cy, a);
            c.centered_text(
                44.0,
                cy - 7.0,
                "电量偏低",
                11.0,
                W::Semibold,
                theme::WHITE,
                H::Left,
            );
            c.centered_text(
                44.0,
                cy + 8.0,
                &c.fit(&v.detail, 10.0, W::Regular, (width - 128.0).max(0.0)),
                10.0,
                W::Regular,
                theme::GRAY,
                H::Left,
            );
            let x = width - 72.0;
            c.fill(x, cy - 12.5, 60.0, 25.0, 6.0, Color32::from_white_alpha(24));
            c.centered_text(
                x + 30.0,
                cy,
                "知道了",
                10.5,
                W::Semibold,
                theme::WHITE,
                H::Center,
            );
            hit(
                &mut hits,
                c,
                x,
                cy - 12.5,
                60.0,
                25.0,
                NoticeOp::Primary,
                &id,
                interactive,
            );
            return hits;
        }
        let stacked = a.simulated && a.title == "未读来源叠放";
        if stacked {
            for (i, source) in [Messenger::Wechat, Messenger::Qq, Messenger::Feishu]
                .into_iter()
                .enumerate()
            {
                let x = 22.0 + i as f32 * 30.0;
                crate::extras::messenger_icon(&c.scaled(x, cy, 0.7), x, cy, source);
                c.circle(x + 8.0, cy - 8.0, 2.4, theme::RED_TOP);
            }
        } else if let Some(source) = a.messenger() {
            crate::extras::messenger_icon(&c.scaled(22.0, cy, 0.7), 22.0, cy, source);
        } else {
            crate::extras::notice_badge(c, 22.0, cy, a);
        }
        let bx = width - 72.0;
        let end = if v.primary.is_empty() {
            width - 12.0
        } else {
            bx - 8.0 - if v.secondary.is_some() { 62.0 } else { 0.0 }
        };
        let x = if stacked { 110.0 } else { 44.0 };
        let room = (end - x).max(0.0);
        if v.kind == Kind::Code {
            let size = (height - 6.0).clamp(16.0, 26.0);
            c.centered_text(
                x,
                cy,
                &c.fit(&v.title, size, W::Bold, room),
                size,
                W::Bold,
                theme::GREEN,
                H::Left,
            );
        } else if v.kind == Kind::Message {
            let title_w = c.text_w(&v.title, 11.5, W::Semibold) + 10.0;
            if title_w + c.text_w(&v.detail, 15.0, W::Semibold) <= room {
                c.centered_text(x, cy, &v.title, 11.5, W::Semibold, theme::GRAY, H::Left);
                c.centered_text(
                    x + title_w,
                    cy,
                    &v.detail,
                    15.0,
                    W::Semibold,
                    theme::WHITE,
                    H::Left,
                );
            } else if height >= 34.0 {
                // Keep a complete short body on the second row instead of orphaning its punctuation.
                let label_w = title_w.min(room * 0.32);
                c.centered_text(
                    x,
                    cy - 8.0,
                    &c.fit(&v.title, 10.5, W::Semibold, label_w - 4.0),
                    10.5,
                    W::Semibold,
                    theme::GRAY,
                    H::Left,
                );
                if c.text_w(&v.detail, 14.0, W::Semibold) <= room {
                    c.centered_text(
                        x,
                        cy + 8.0,
                        &v.detail,
                        14.0,
                        W::Semibold,
                        theme::WHITE,
                        H::Left,
                    );
                } else {
                    let lines = wrap_two(c, &v.detail, 14.0, room, label_w);
                    c.centered_text(
                        x + label_w,
                        cy - 8.0,
                        &lines.0,
                        14.0,
                        W::Semibold,
                        theme::WHITE,
                        H::Left,
                    );
                    c.centered_text(
                        x,
                        cy + 8.0,
                        &lines.1,
                        14.0,
                        W::Semibold,
                        theme::WHITE,
                        H::Left,
                    );
                }
            } else {
                c.centered_text(
                    x,
                    cy,
                    &c.fit(&v.detail, 14.0, W::Semibold, room),
                    14.0,
                    W::Semibold,
                    theme::WHITE,
                    H::Left,
                );
            }
        } else {
            let secondary_w = c.text_w(&v.detail, 12.0, W::Regular).min(room * 0.45);
            let text_room =
                (room - secondary_w - if v.detail.is_empty() { 0.0 } else { 12.0 }).max(0.0);
            c.centered_text(
                x,
                cy,
                &c.fit(&v.title, 16.0, W::Semibold, text_room),
                16.0,
                W::Semibold,
                theme::WHITE,
                H::Left,
            );
            if !v.detail.is_empty() {
                c.centered_text(
                    end,
                    cy,
                    &c.fit(&v.detail, 12.0, W::Regular, secondary_w),
                    12.0,
                    W::Regular,
                    theme::GRAY,
                    H::Right,
                );
            }
        }
        if !v.primary.is_empty() && width >= 200.0 {
            c.fill(
                bx,
                cy - 13.0,
                62.0,
                26.0,
                6.0,
                Color32::from_white_alpha(24),
            );
            c.centered_text(
                bx + 31.0,
                cy,
                &c.fit(&v.primary, 12.0, W::Semibold, 56.0),
                12.0,
                W::Semibold,
                theme::WHITE,
                H::Center,
            );
            hit(
                &mut hits,
                c,
                bx,
                cy - 13.0,
                62.0,
                26.0,
                NoticeOp::Primary,
                &id,
                interactive,
            );
            if let Some(label) = v.secondary {
                c.centered_text(
                    bx - 34.0,
                    cy,
                    label,
                    11.0,
                    W::Regular,
                    theme::GRAY,
                    H::Center,
                );
                hit(
                    &mut hits,
                    c,
                    bx - 62.0,
                    cy - 13.0,
                    56.0,
                    26.0,
                    if label == "详情" {
                        NoticeOp::Details
                    } else {
                        NoticeOp::Secondary
                    },
                    &id,
                    interactive,
                );
            }
        }
        hits
    }
}
fn wrap_two(c: &Card, text: &str, size: f32, width: f32, inset: f32) -> (String, String) {
    let chars: Vec<char> = text.chars().collect();
    let mut split = 0;
    while split < chars.len()
        && c.text_w(
            &chars[..=split].iter().collect::<String>(),
            size,
            W::Semibold,
        ) <= width - inset
    {
        split += 1;
    }
    if split == 0 {
        return (String::new(), c.fit(text, size, W::Semibold, width));
    }
    (
        chars[..split].iter().collect(),
        c.fit(
            chars[split..].iter().collect::<String>().trim_start(),
            size,
            W::Semibold,
            width,
        ),
    )
}
fn hit(
    hits: &mut Vec<Hit>,
    c: &Card,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    op: NoticeOp,
    key: &str,
    live: bool,
) {
    let rect = c.rect(x, y, w, h);
    if live && c.painter.clip_rect().expand(0.01).contains_rect(rect) {
        hits.push(Hit {
            rect: rect.intersect(c.painter.clip_rect()),
            action: Action {
                key: key.into(),
                op,
            },
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn taskbar_width_budget_changes_do_not_recreate_a_running_spring() {
        let ctx = egui::Context::default();
        let mut time = 0.0;
        let mut step = |target, limit| {
            time += 1.0 / 60.0;
            let mut width = 0.0;
            let _ = ctx.run(
                egui::RawInput {
                    time: Some(time),
                    ..Default::default()
                },
                |ctx| width = spring_width(ctx, target, limit).0,
            );
            width
        };
        assert_eq!(step(280.0, 700.0), 280.0);
        let before = step(500.0, 700.0);
        let next = step(500.0, 699.0);
        assert!(
            next > before && next < 400.0,
            "预算变更不能把动画直接重置到目标宽度"
        );
    }

    #[test]
    fn taskbar_discrete_hud_changes_slide_while_continuous_volume_keeps_its_identity() {
        let _lock = crate::ui_tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let previous = std::env::var_os("DAOZAI_DATA_DIR");
        let dir = std::env::temp_dir().join(format!("daozai-motion-{}", std::process::id()));
        std::env::set_var("DAOZAI_DATA_DIR", &dir);
        let ctx = egui::Context::default();
        let app = App::new(
            &ctx,
            Options {
                fetch_lyrics: false,
                ..Default::default()
            },
        );
        let mut alert = Alert {
            simulated: true,
            title: "大写锁定".into(),
            body: "已开启".into(),
            source: AlertSource::Internal,
            page: usize::MAX,
            at: 0.0,
            duration: 5.0,
            bluetooth: None,
            meeting: None,
            unread: None,
        };
        let mut time = 0.0;
        let mut draw = |a: &Alert, hidden: bool| {
            time += 1.0 / 60.0;
            let mut result = vec![];
            let _ = ctx.run(
                egui::RawInput {
                    time: Some(time),
                    ..Default::default()
                },
                |ctx| result = app.taskbar_notice_layers(ctx, Some(a), hidden),
            );
            result
        };
        draw(&alert, false);
        let first = signature(&alert);
        alert.body = "已关闭".into();
        assert_ne!(signature(&alert), first);
        let changed = draw(&alert, false);
        assert_eq!(changed.len(), 2);
        assert!(changed.iter().any(|n| n.offset.pos > 0.0));
        assert!(changed.iter().any(|n| n.offset.pos < 0.0));
        let hidden = draw(&alert, true);
        assert_eq!(hidden.len(), 1);
        assert_eq!(hidden[0].offset.pos, 0.0);
        assert_eq!(hidden[0].motion.pos, 1.0);
        alert.title = "系统音量".into();
        alert.body = "音量 10%".into();
        let volume = signature(&alert);
        alert.body = "音量 99%".into();
        assert_eq!(signature(&alert), volume);
        match previous {
            Some(v) => std::env::set_var("DAOZAI_DATA_DIR", v),
            None => std::env::remove_var("DAOZAI_DATA_DIR"),
        };
        let _ = std::fs::remove_dir_all(dir);
    }
    #[test]
    fn taskbar_width_spring_preserves_position_and_velocity_on_interruption() {
        let ctx = egui::Context::default();
        let mut t = 0.0;
        let mut step = |target: f32| {
            t += 1.0 / 60.0;
            let mut value = 0.0;
            let _ = ctx.run(
                egui::RawInput {
                    time: Some(t),
                    ..Default::default()
                },
                |ctx| value = spring_width(ctx, target, 700.0).0,
            );
            value
        };
        assert_eq!(step(280.0), 280.0);
        let mut previous = 280.0;
        for _ in 0..5 {
            let next = step(500.0);
            assert!((next - previous).abs() < 70.0);
            previous = next;
        }
        let reversed = step(280.0);
        assert!((reversed - previous).abs() < 70.0);
        assert!(reversed > 280.0, "must not reset on reversal");
        for _ in 0..100 {
            previous = step(280.0);
        }
        assert!((previous - 280.0).abs() < 0.1);
    }
    #[test]
    fn taskbar_message_wrap_preserves_order_and_readable_line_widths() {
        let ctx = egui::Context::default();
        theme::load_fonts(&ctx);
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let c = Card::new(ui, Pos2::ZERO, ui.max_rect());
                let text = "The first sentence continues on the second line";
                let (a, b) = wrap_two(&c, text, 14.0, 210.0, 40.0);
                assert!(!a.is_empty() && !b.is_empty());
                assert!(text.starts_with(&a));
                assert!(c.text_w(&a, 14.0, W::Semibold) <= 170.01);
                assert!(c.text_w(&b, 14.0, W::Semibold) <= 210.01);
            });
        });
    }
}
