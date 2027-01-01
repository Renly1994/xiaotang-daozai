use super::*;

#[test]
fn interface_language_switches_and_survives_restart() {
    use crate::locale::Language;
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = H::new();
    let path = crate::model::config_dir().join("settings.txt");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "pet=0\n").unwrap();
    assert_eq!(crate::model::Settings::load().language, Language::Chinese);
    std::fs::write(&path, "language=unknown\n").unwrap();
    assert_eq!(crate::model::Settings::load().language, Language::Chinese);

    h.app.alert("待办到时间了", "阅读邮件", crate::app::TODO_PAGE, false);
    let reminder = h.app.history.front().unwrap().clone();
    let external = crate::extras::Alert {
        source: crate::extras::AlertSource::External("test.app".into()),
        ..reminder.clone()
    };
    assert_eq!(reminder.display_title(), "待办到时间了");
    h.app.open_settings();
    h.ctx.set_embed_viewports(false);
    let output = std::sync::Arc::new(Mutex::new(None));
    let capture = output.clone();
    let events = std::sync::Arc::new(Mutex::new(Vec::new()));
    let input = events.clone();
    egui::Context::set_immediate_viewport_renderer(move |ctx, mut viewport| {
        let id = viewport.ids.this;
        let raw = egui::RawInput {
            viewport_id: id,
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(600.0, 450.0))),
            viewports: std::iter::once((id, egui::ViewportInfo::default())).collect(),
            events: std::mem::take(&mut *input.lock().unwrap()),
            ..Default::default()
        };
        *capture.lock().unwrap() = Some(ctx.run(raw, |ctx| (viewport.viewport_ui_cb)(ctx)));
    });
    let frame = |h: &mut H| {
        let _ = h.ctx.run(Default::default(), |ctx| h.app.settings_ui(ctx, false));
        output.lock().unwrap().take().unwrap()
    };
    let label = |frame: &egui::FullOutput, text: &str| {
        frame.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(t) if t.galley.text() == text
                && shape.clip_rect.contains_rect(t.visual_bounding_rect()) => Some(t.visual_bounding_rect().center()),
            _ => None,
        })
    };
    let _ = frame(&mut h);
    let chinese = frame(&mut h);
    assert!(label(&chinese, "界面语言").is_some());
    let click = |h: &mut H, pos| {
        for pressed in [true, false] {
            *events.lock().unwrap() = vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE },
            ];
            let _ = frame(h);
        }
        frame(h)
    };
    let english = click(&mut h, label(&chinese, "English").unwrap());
    assert!(label(&english, "Language").is_some());
    assert!(label(&english, "General").is_some());
    assert_eq!(h.app.navigation_page_name(crate::app::MUSIC_PAGE), "Music");
    assert_eq!(reminder.display_title(), "Task Due");
    assert_eq!(reminder.display_body(), "阅读邮件");
    assert_eq!(external.display_title(), "待办到时间了");
    assert_eq!(external.display_body(), "阅读邮件");
    assert_eq!(crate::model::Settings::load().language, Language::English);
    let restarted = App::new(&egui::Context::default(), Options { fetch_lyrics: false, pet_idle: 1e9 });
    assert_eq!(restarted.navigation_page_name(crate::app::MUSIC_PAGE), "Music");

    let chinese = click(&mut h, label(&english, "简体中文").unwrap());
    assert!(label(&chinese, "界面语言").is_some());
    assert_eq!(reminder.display_title(), "待办到时间了");
    assert_eq!(crate::model::Settings::load().language, Language::Chinese);
}

/// 旧版「新邮件提醒」关着的用户：升级后邮箱模块关闭，内部开关恢复为开，不会突然开始收信。
#[test]
fn merged_mail_switch_migrates_old_off_to_module_off(){
    let _g=ENV_LOCK.lock().unwrap_or_else(|e|e.into_inner());let mut h=H::new();h.frame(vec![]);
    h.app.settings.visible_pages[crate::app::MAIL_PAGE]=true;h.app.settings.mail_enabled=false;
    assert!(!h.app.mail_active());
    h.app.migrate_merged_switches();
    assert!(!h.app.settings.visible_pages[crate::app::MAIL_PAGE],"旧的新邮件提醒关闭，迁移为邮箱模块关闭");
    assert!(h.app.settings.mail_enabled,"内部开关恢复为开，以后只由模块开关控制");
    assert!(!h.app.mail_active(),"迁移前后都不收信");
    assert!(crate::model::Settings::load().mail_enabled,"迁移结果要保存");
    h.app.set_page_visible(crate::app::MAIL_PAGE,true);
    assert!(h.app.mail_active(),"重新打开模块即恢复收信，不再需要第二个开关");
}

#[test]
fn merged_quota_switch_migrates_old_off_to_module_off(){
    let _g=ENV_LOCK.lock().unwrap_or_else(|e|e.into_inner());let mut h=H::new();h.frame(vec![]);
    h.app.settings.visible_pages[crate::app::QUOTA_PAGE]=true;h.app.quota.config.enabled=false;
    h.app.migrate_merged_switches();
    assert!(!h.app.settings.visible_pages[crate::app::QUOTA_PAGE]);
    assert!(h.app.quota.config.enabled);
    assert!(!h.app.quota_active());
}

/// 已经开着的用户不受影响。
#[test]
fn merged_switches_keep_enabled_users_unchanged(){
    let _g=ENV_LOCK.lock().unwrap_or_else(|e|e.into_inner());let mut h=H::new();h.frame(vec![]);
    let pages=h.app.settings.visible_pages;
    h.app.settings.mail_enabled=true;h.app.quota.config.enabled=true;
    h.app.migrate_merged_switches();
    assert_eq!(h.app.settings.visible_pages,pages);
    assert!(h.app.settings.mail_enabled && h.app.quota.config.enabled);
}

/// 只剩邮箱一个页面时模块关不掉：保持原来的“页面在、不收信”，不改变行为。
#[test]
fn merged_mail_switch_keeps_last_page_behavior(){
    let _g=ENV_LOCK.lock().unwrap_or_else(|e|e.into_inner());let mut h=H::new();h.frame(vec![]);
    h.app.settings.visible_pages.fill(false);h.app.settings.visible_pages[crate::app::MAIL_PAGE]=true;
    h.app.settings.mail_enabled=false;
    h.app.migrate_merged_switches();
    assert!(h.app.settings.visible_pages[crate::app::MAIL_PAGE]);
    assert!(!h.app.settings.mail_enabled,"关不掉模块时保留旧的内部开关");
    assert!(!h.app.mail_active());
}

/// 旧的分页序号（岛上入口、更新提示等按序号跳转）仍能打开合并后的页面，每个序号只属于一个侧栏项。
#[test]
fn settings_old_tab_numbers_open_merged_pages(){
    use crate::extras::settings_tab_group_for_tests as group;
    assert_eq!(group(2),"专注与健康");assert_eq!(group(3),"专注与健康");
    assert_eq!(group(4),"待办与置物");assert_eq!(group(5),"待办与置物");
    assert_eq!(group(6),"消息提醒");assert_eq!(group(7),"邮箱");assert_eq!(group(8),"日程");
    assert_eq!(group(0),"通用");assert_eq!(group(13),"外观");assert_eq!(group(14),"位置");
    assert_eq!(group(10),"页面管理");assert_eq!(group(9),"关于");
    assert_eq!(group(19),"时光岛");
}

/// 每个分页都能正常绘制（含功能关闭时的提示），不会因为挪动布局而崩溃。
#[test]
fn settings_every_tab_renders_with_modules_on_and_off(){
    let _g=ENV_LOCK.lock().unwrap_or_else(|e|e.into_inner());
    for on in [true,false] {
        let mut h=H::new();h.app.open_settings();h.ctx.set_embed_viewports(true);
        if !on {for page in 0..crate::app::PAGE_NAMES.len() {if page!=crate::app::MUSIC_PAGE {h.app.settings.visible_pages[page]=false;}}}
        if on {h.app.set_page_visible(crate::app::PERFORMANCE_PAGE,true);}
        for tab in (0..=16).chain([crate::extras::SETTINGS_TAB_TIME_ISLAND]) {
            h.app.settings_tab=tab;
            for _ in 0..2 {let _=h.ctx.run(egui::RawInput::default(),|ctx|h.app.settings_ui(ctx,false));}
            assert_eq!(h.app.settings_tab,tab,"绘制分页 {tab} 不应自行跳转");
        }
    }
}

/// 最小窗口保留清晰的行距，滚到底部可进入靠后的功能，页脚始终可见。
#[test]
fn settings_sidebar_keeps_about_visible_at_minimum_height() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut ui = SettingsSearchUi::new(crate::locale::Language::Chinese);
    let about = ui.text("关于", true).unwrap();
    let general = ui.text("通用", true).unwrap();
    ui.frame(vec![egui::Event::PointerMoved(general)]);
    ui.frame(vec![egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point, delta: egui::vec2(0.0, -480.0), modifiers: egui::Modifiers::NONE,
    }]);
    for _ in 0..30 { ui.frame(vec![]); }
    assert_eq!(ui.text("关于", true), Some(about));
    #[cfg(feature="sdk-js")]
    assert!(ui.text("插件", true).unwrap().y < about.y);
    assert!(ui.text("天气", true).is_some());
    let time = ui.text("时光岛", true).unwrap();
    ui.click_at(time);
    assert_eq!(ui.h.app.settings_tab, crate::extras::SETTINGS_TAB_TIME_ISLAND);
}

#[test]
fn settings_sidebar_keeps_icons_separated_when_resized() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for size in [[929,750], [690,560], [600,450]] {
        let ui = SettingsSearchUi::at_size(crate::locale::Language::Chinese, crate::settings_theme::SettingsTheme::Dark, size);
        let icons = ui.search_icons();
        let icon = |name| {
            let y = ui.text(name, true).unwrap().y;
            icons.iter().find(|r| r.top() <= y && y <= r.bottom()).unwrap_or_else(|| panic!("缺少 {name} 图标"))
        };
        for (first, second) in [("通用","外观"), ("音乐","专注与健康"), ("专注与健康","待办与置物")] {
            let gap = icon(second).top() - icon(first).bottom();
            assert!(gap >= 6.0, "{size:?} {first} 与 {second} 的图标间距只有 {gap}");
        }
        assert!(ui.text("关于", true).is_some());
    }
}

struct SettingsSearchUi {
    h: H,
    size: [u32; 2],
    scale: f32,
    rendered_scale: f32,
    ime: Option<egui::output::IMEOutput>,
}

impl SettingsSearchUi {
    fn new(language: crate::locale::Language) -> Self {
        let theme = if language == crate::locale::Language::English {
            crate::settings_theme::SettingsTheme::Dark
        } else {
            crate::settings_theme::SettingsTheme::Light
        };
        Self::at_size(language, theme, [600, 450])
    }

    fn at_size(language: crate::locale::Language, theme: crate::settings_theme::SettingsTheme, size: [u32; 2]) -> Self {
        let mut h = H::new();
        crate::locale::set(language);
        h.app.settings.language = language;
        h.app.settings.settings_theme = theme;
        h.app.open_settings();
        h.ctx.set_embed_viewports(false);
        let mut ui = Self { h, size, scale: 1.0, rendered_scale: 1.0, ime: None };
        for _ in 0..3 { ui.frame(vec![]); }
        ui
    }

    fn frame(&mut self, events: Vec<egui::Event>) {
        self.h.t += 1.0 / 60.0;
        let time = self.h.t;
        let size = self.size;
        let scale = self.scale;
        let output = std::sync::Arc::new(Mutex::new(None));
        let capture = output.clone();
        egui::Context::set_immediate_viewport_renderer(move |ctx, mut viewport| {
            let id = viewport.ids.this;
            let raw = egui::RawInput {
                time: Some(time), viewport_id: id, events: events.clone(),
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(size[0] as f32, size[1] as f32))),
                viewports: std::iter::once((id, egui::ViewportInfo {
                    native_pixels_per_point: Some(scale), ..Default::default()
                })).collect(),
                ..Default::default()
            };
            *capture.lock().unwrap() = Some(ctx.run(raw, |ctx| (viewport.viewport_ui_cb)(ctx)));
        });
        let _root = self.h.ctx.run(egui::RawInput { time: Some(time), ..Default::default() },
            |ctx| self.h.app.settings_ui(ctx, false));
        let Some(child) = output.lock().unwrap().take() else {
            assert!(!self.h.app.settings_open, "设置打开时应绘制子视口");
            self.ime = None;
            self.h.shapes.clear();
            return;
        };
        self.rendered_scale = child.pixels_per_point;
        self.ime = child.platform_output.ime;
        self.h.shapes = child.shapes;
    }

    fn text(&self, label: &str, sidebar: bool) -> Option<Pos2> {
        self.text_where(label, |pos| (pos.x < 180.0) == sidebar)
    }

    fn text_where(&self, label: &str, visible: impl Fn(Pos2) -> bool) -> Option<Pos2> {
        self.h.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.text() == label => {
                let rect = text.visual_bounding_rect();
                (visible(rect.center()) && shape.clip_rect.contains_rect(rect))
                    .then_some(rect.center())
            }
            _ => None,
        })
    }

    fn click(&mut self, label: &str) {
        let pos = self.text(label, true).unwrap_or_else(|| panic!("侧栏未显示 {label}"));
        self.click_at(pos);
    }

    fn click_result(&mut self, label: &str) {
        let pos = self.result(label)
            .unwrap_or_else(|| panic!("搜索 {:?} 时没有结果 {label}", self.h.app.settings_search));
        self.click_at(pos);
    }

    fn result(&self, label: &str) -> Option<Pos2> {
        let search_bottom = 42.0;
        self.text_where(label, |pos| pos.x < 180.0 && pos.y > search_bottom)
    }

    fn result_with_page(&self, title: &str, page: &str) -> Pos2 {
        let pos = self.result(title).unwrap_or_else(|| panic!("结果缺少 {title}"));
        assert!(self.text_where(page, |p| p.x < 180.0 && (18.0..25.0).contains(&(p.y - pos.y))).is_some(),
            "{title} 的副文本应是 {page}");
        pos
    }

    fn sidebar_highlight(&self, fill: egui::Color32) -> Option<(Rect, Rect)> {
        self.h.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Rect(rect) if rect.fill == fill && rect.rect.left() == 10.0 && rect.rect.right() <= 180.0 => {
                assert_eq!(rect.corner_radius, egui::CornerRadius::same(7));
                Some((rect.rect, shape.clip_rect))
            }
            _ => None,
        })
    }

    fn search_icons(&self) -> Vec<Rect> {
        self.h.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Rect(r) if r.brush.is_some() && r.rect.left() == 19.5 && r.rect.width() == 23.0 => Some(r.rect),
            _ => None,
        }).collect()
    }

    fn click_at(&mut self, pos: Pos2) {
        self.frame(vec![egui::Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            self.frame(vec![egui::Event::PointerButton {
                pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default(),
            }]);
        }
        self.frame(vec![]);
    }

    fn click_search_clear(&mut self) {
        self.click_at(Pos2::new(156.0, 28.0));
    }

    fn search_clear_strokes(&self) -> Vec<([Pos2; 2], egui::Stroke)> {
        let center = Pos2::new(156.0, 28.0);
        self.h.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::LineSegment { points, stroke }
                if points[0].lerp(points[1], 0.5).distance(center) < 0.01 => Some((*points,*stroke)),
            _ => None,
        }).collect()
    }

    fn type_query(&mut self, query: &str) {
        if self.h.app.settings_search.is_empty() {
            self.click(crate::tr!("搜索设置", "Search settings"));
        } else {
            self.click_search_clear();
        }
        self.frame(vec![egui::Event::Text(query.into())]);
        self.frame(vec![]);
        assert_eq!(self.h.app.settings_search, query);
    }

    fn advance_focus_time(&mut self, elapsed: f64) {
        use crate::settings_search_focus::Phase;
        let Phase::Animate(start) = self.h.app.settings_search_focus.expect("已定位").phase else {
            panic!("定位动画尚未开始");
        };
        self.h.t = start + elapsed - 1.0 / 60.0;
        self.frame(vec![]);
    }

    fn body_highlight(&self, color: egui::Color32) -> Option<(Rect, egui::CornerRadius, Rect)> {
        self.h.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Rect(r) if r.rect.left() > 180.0 && r.rect.width() > 270.0 && r.fill == color => {
                Some((r.rect, r.corner_radius, shape.clip_rect))
            }
            _ => None,
        })
    }

    fn body_dividers(&self) -> Vec<(f32, egui::Color32)> {
        self.h.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::LineSegment { points: [a,b], stroke } if a.x > 190.0 && b.x - a.x > 270.0
                && (a.y - b.y).abs() < 0.01 => Some((a.y,stroke.color)),
            _ => None,
        }).collect()
    }
}

#[test]
fn settings_search_prioritizes_real_pages_and_lists_their_visible_controls() {
    use crate::locale::Language::{Chinese, English};
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for language in [Chinese, English] {
        let mut ui = SettingsSearchUi::new(language);
        let page = crate::tr!("音乐", "Music");
        let island = crate::tr!("岛上歌词", "Lyrics on the Island");
        let expanded = crate::tr!("展开时显示歌词", "Lyrics in Expanded View");
        let offset = crate::tr!("时间偏移", "Timing Offset");
        for query in [page, crate::tr!("音乐", "Mus")] {
            ui.type_query(query);
            let direct = ui.result(page).unwrap();
            let controls = [island, expanded, offset].map(|label| ui.result_with_page(label, page));
            assert!(direct.y < controls[0].y && controls[0].y < controls[1].y && controls[1].y < controls[2].y);
            ui.click_result(page);
            assert_eq!(ui.h.app.settings_tab, 1);
        }
        ui.type_query(crate::tr!("专注", "Focus"));
        let merged = crate::tr!("专注与健康", "Focus & Health");
        let focus = ui.result(merged).unwrap();
        assert!(focus.y < ui.result_with_page(crate::tr!("专注", "Focus"), merged).y);
        ui.result_with_page(crate::tr!("休息", "Break"), merged);
        assert!(ui.result(crate::tr!("喝水提醒", "Hydration Alerts")).is_none());

        ui.h.app.settings.hidden_settings_pages[crate::app::WATER_PAGE] = true;
        ui.type_query(merged);
        ui.click_result(merged);
        assert_eq!(ui.h.app.settings_tab, 2);
        ui.result_with_page(crate::tr!("休息", "Break"), merged);
        assert!(ui.result(crate::tr!("喝水提醒", "Hydration Alerts")).is_none());
        ui.type_query(crate::tr!("健康", "Health"));
        assert!(ui.result(crate::tr!("未找到匹配的设置", "No matching settings")).is_some());
    }
}

#[test]
fn settings_search_clear_icon_is_centered_at_native_scales() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for (theme, ink) in [
        (crate::settings_theme::SettingsTheme::Light, 64),
        (crate::settings_theme::SettingsTheme::Dark, 213),
    ] {
        for scale in [1.0, 1.25] {
            let mut ui = SettingsSearchUi::at_size(crate::locale::Language::Chinese, theme, [600,450]);
            ui.scale = scale;
            for _ in 0..3 { ui.frame(vec![]); }
            assert_eq!(ui.rendered_scale, scale);
            assert!(ui.search_clear_strokes().is_empty());
            ui.type_query("歌词");
            let strokes = ui.search_clear_strokes();
            assert_eq!(strokes.len(), 2);
            let center = Pos2::new(156.0, 28.0);
            let mut slopes = Vec::new();
            for (ends, stroke) in strokes {
                assert_eq!(ends[0].lerp(ends[1], 0.5), center);
                assert_eq!(stroke, egui::Stroke::new(1.0, egui::Color32::from_gray(ink)));
                let axis = ends[1] - ends[0];
                assert!((axis.x.abs() - axis.y.abs()).abs() < 0.001);
                assert!((8.0..=9.0).contains(&(axis.x.abs() + stroke.width)));
                slopes.push(axis.y.is_sign_positive());
            }
            assert_ne!(slopes[0], slopes[1]);
            ui.click_at(Pos2::new(145.0, 17.0));
            assert!(ui.search_clear_strokes().is_empty());
            assert!(ui.h.app.settings_search.is_empty() && ui.ime.is_some());
        }
    }
}

#[test]
fn settings_search_locates_music_rows_and_restores_dividers() {
    use crate::locale::Language::{Chinese, English};
    use crate::settings_search_focus::{Phase, Target};
    use crate::settings_theme::SettingsTheme::{Dark, Light};
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for (language, theme, size, color) in [
        (Chinese, Light, [690,560], egui::Color32::from_rgb(214,221,232)),
        (English, Dark, [600,450], egui::Color32::from_rgb(43,43,46)),
    ] {
        let mut ui = SettingsSearchUi::at_size(language, theme, size);
        ui.h.app.settings_tab = 1;
        ui.frame(vec![]);
        let original = ui.body_dividers();
        assert_eq!(original.len(), 2);
        ui.type_query(crate::tr!("歌词", "Lyrics"));
        for (target, label, muted, corners) in [
            (Target::IslandLyrics, crate::tr!("岛上歌词", "Lyrics on the Island"), 1, [10,10,0,0]),
            (Target::ExpandedLyrics, crate::tr!("展开时显示歌词", "Lyrics in Expanded View"), 2, [0,0,0,0]),
            (Target::LyricsOffset, crate::tr!("时间偏移", "Timing Offset"), 1, [0,0,10,10]),
        ] {
            ui.click_result(label);
            ui.frame(vec![egui::Event::PointerGone]);
            let focus = ui.h.app.settings_search_focus.expect("正文应定位");
            assert_eq!(focus.target, target);
            assert!(matches!(focus.phase, Phase::Animate(_)));
            ui.advance_focus_time(0.150);
            let (rect, radius, clip) = ui.body_highlight(color).expect("原生选中色填满正文行");
            assert!(clip.contains_rect(rect));
            assert_eq!([radius.nw,radius.ne,radius.sw,radius.se], corners);
            let peak = ui.body_dividers();
            assert_eq!(peak.iter().filter(|(_, c)| c.a() == 0).count(), muted);
            ui.advance_focus_time(1.590);
            assert!(ui.h.app.settings_search_focus.is_none());
            assert_eq!(ui.body_dividers(), original);
            assert!(ui.body_highlight(color).is_none());
        }
    }
}

#[test]
fn settings_search_scrolls_to_controls_and_replays_or_cancels_highlight() {
    use crate::settings_search_focus::{Phase, Target};
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut ui = SettingsSearchUi::new(crate::locale::Language::Chinese);
    assert!(ui.text("展开速度", false).is_none());
    ui.type_query("展开速度");
    ui.click_result("展开速度");
    for _ in 0..3 { ui.frame(vec![]); }
    assert!(ui.text("展开速度", false).is_some());
    assert_eq!(ui.h.app.settings_search_focus.unwrap().target, Target::ExpandSpeed);
    ui.advance_focus_time(0.150);
    let ink = egui::Color32::from_rgb(214,221,232);
    let (rect, radius, clip) = ui.body_highlight(ink).expect("展开速度整卡选中");
    assert!(clip.contains_rect(rect) && clip.bottom() - rect.bottom() >= 4.0);
    assert_eq!(radius, egui::CornerRadius::same(10));

    ui.type_query("验证码隐藏");
    ui.click_result("验证码隐藏");
    for _ in 0..3 { ui.frame(vec![]); }
    assert_eq!(ui.h.app.settings_tab, 7);
    assert!(ui.text("验证码隐藏", false).is_some(), "自动展开高级区");
    let state = ui.h.app.settings_search_focus.unwrap();
    assert_eq!(state.target, Target::HideCodes);
    ui.click_result("验证码隐藏");
    let replay = ui.h.app.settings_search_focus.unwrap();
    assert!(matches!((state.phase, replay.phase), (Phase::Animate(a), Phase::Animate(b)) if b > a));

    ui.type_query("音乐");
    ui.click_result("音乐");
    assert!(ui.h.app.settings_search_focus.is_none(), "页面直达不闪动控件");
    let (_, plate_clip) = ui.sidebar_highlight(ink).expect("侧栏搜索选中底板");
    assert!(plate_clip.width() > 0.0);
    ui.h.app.settings_open = false;
    ui.frame(vec![]);
    assert!(ui.h.app.settings_search_focus.is_none());
}

#[test]
fn settings_search_catalog_targets_all_reach_wired_rows() {
    use crate::settings_search_focus::Phase;
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    crate::locale::set(crate::locale::Language::Chinese);
    let mut ui = SettingsSearchUi::new(crate::locale::Language::Chinese);
    ui.h.app.settings.visible_pages.fill(true);
    ui.h.app.settings.hidden_settings_pages.fill(false);
    ui.h.app.settings.lunch_rest = true;
    ui.h.app.settings.skin = crate::model::Skin::GlassDark;
    let mut missing = Vec::new();
    for (focus, label) in crate::extras::settings_search_catalog_for_tests() {
        ui.h.app.settings_tab = focus.page;
        ui.h.app.settings.dock = if focus.target == crate::settings_search_focus::Target::VerticalPosition {
            crate::model::Dock::Left
        } else { crate::model::Dock::Top };
        assert!(ui.h.app.settings_search_has_target_for_tests(label, focus), "{label} must link to requested row");
        ui.h.app.settings_search_focus = Some(focus);
        for _ in 0..3 { ui.frame(vec![]); }
        if !ui.h.app.settings_search_focus.is_some_and(|found| matches!(found.phase, Phase::Animate(_))) {
            missing.push((focus.page, label, focus.target));
        }
    }
    assert!(missing.is_empty(), "未定位的搜索登记项：{missing:?}");
}
