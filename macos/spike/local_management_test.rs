use super::*;
use eframe::egui;

pub(super) fn frame(
    ctx: &egui::Context,
    events: Vec<egui::Event>,
    draw: impl FnMut(&mut egui::Ui),
) -> egui::FullOutput {
    frame_in(ctx, egui::vec2(500., 550.), events, draw)
}

/// 在指定大小的画布上绘制设置页。
fn frame_in(
    ctx: &egui::Context,
    size: egui::Vec2,
    events: Vec<egui::Event>,
    mut draw: impl FnMut(&mut egui::Ui),
) -> egui::FullOutput {
    ctx.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
            events,
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, &mut draw);
        },
    )
}

pub(super) fn click(ctx: &egui::Context, label: &str, mut draw: impl FnMut(&mut egui::Ui)) {
    let _ = frame(ctx, vec![], &mut draw);
    let out = frame(ctx, vec![], &mut draw);
    let pos = out
        .shapes
        .iter()
        .find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.text() == label => {
                Some(text.visual_bounding_rect().center())
            }
            _ => None,
        })
        .or_else(|| {
            let id = match label {
                "启用" | "停用" => ["example.payday", "example.material"]
                    .into_iter()
                    .map(|plugin| egui::Id::new(("settings-plugin-switch", plugin)))
                    .find(|id| ctx.read_response(*id).is_some())?,
                "刷新目录" => egui::Id::new("plugin-market-refresh"),
                _ => return None,
            };
            ctx.read_response(id).map(|response| response.rect.center())
        })
        .unwrap_or_else(|| panic!("找不到按钮 {label}"));
    click_at(ctx, pos, draw);
}

pub(super) fn click_at(ctx: &egui::Context, pos: egui::Pos2, mut draw: impl FnMut(&mut egui::Ui)) {
    for pressed in [true, false] {
        let _ = frame(
            ctx,
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                },
            ],
            &mut draw,
        );
    }
}

pub(super) fn has_text(output: &egui::FullOutput, label: &str) -> bool {
    output
        .shapes
        .iter()
        .any(|shape| matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text() == label))
}

#[test]
fn script_settings_controls_save_values_in_the_owner_page() -> Result<()> {
    const ID: &str = "example.script-settings";
    let dir = std::env::temp_dir().join(format!(
        "daozai-script-settings-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    let mut host = LocalPlugins::open(dir.clone());
    host.install(&Path::new(env!("CARGO_MANIFEST_DIR")).join("spike/examples/payday/plugin.json"))?;
    let mut record = host.records["example.payday"].clone();
    let package = record.package.as_mut().unwrap();
    package.manifest.id = ID.into();
    package.manifest.name = "设置控件测试".into();
    package.manifest.owner = "tasks".into();
    package.manifest.capabilities = vec!["card".into(), "settings".into()];
    package.manifest.settings = serde_json::from_value(json!([
        {"key":"switch", "label":"启用选项", "type":"switch", "default":"false"},
        {"key":"choice", "label":"计数方式", "type":"choice", "default":"remain",
         "choices":[{"value":"remain","label":"剩余天数"},{"value":"elapsed","label":"累计天数"}]},
        {"key":"number", "label":"计数步长", "type":"number", "default":"4",
         "min":1, "max":10, "step":1, "unit":"天", "precision":0},
        {"key":"time", "label":"提醒时间", "type":"time", "default":"08:00"},
        {"key":"weekdays", "label":"重复日期", "type":"weekdays", "default":"1,3"},
        {"key":"note", "label":"说明", "type":"text", "default":"第一行\n第二行", "multiline":true},
        {"key":"list", "label":"城市列表", "type":"list", "default":"[]", "maxItems":2,
         "item":[{"key":"city","label":"城市","type":"text","default":"北京"}]}
    ]))?;
    package.source = "function refresh() { return {card: '设置控件测试'}; }".into();
    package.manifest.validate()?;
    record.values = package.settings_values(&Values::new());
    host.put(ID, record)?;
    host.enable(ID, true)?;

    let ctx = egui::Context::default();
    crate::theme::load_fonts(&ctx);
    let mut draw = |ui: &mut egui::Ui| host.settings(ui, "tasks", true);
    let first = frame(&ctx, vec![], &mut draw);
    assert!(has_text(&first, "设置控件测试"));
    assert!(has_text(&first, "插件"));
    let switch = ctx
        .read_response(egui::Id::new(("settings-plugin-switch", format!("{ID}:switch"))))
        .expect("脚本插件设置开关")
        .rect
        .center();
    click_at(&ctx, switch, &mut draw);
    click(&ctx, "累计天数", &mut draw);
    click(&ctx, "4天", &mut draw);
    frame(&ctx, vec![], &mut draw);
    frame(&ctx, vec![egui::Event::Text("7".into())], &mut draw);
    frame(&ctx, vec![egui::Event::Key {
        key: egui::Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Default::default(),
    }], &mut draw);
    click(&ctx, "+", &mut draw);
    click(&ctx, "日", &mut draw);
    click(&ctx, "添加一行", &mut draw);
    click(&ctx, "保存设置", &mut draw);

    let mut changed = host.records[ID].values.clone();
    changed.insert("note".into(), "改过的第一行\n保留第二行".into());
    host.save(ID, changed)?;
    drop(host);
    let host = LocalPlugins::open(dir.clone());
    let values = &host.records[ID].values;
    assert_eq!(values["switch"], "true");
    assert_eq!(values["choice"], "elapsed");
    assert_eq!(values["number"], "7");
    assert_eq!(values["time"], "08:15");
    assert_eq!(values["weekdays"], "1,3,7");
    assert_eq!(values["note"], "改过的第一行\n保留第二行");
    assert_eq!(serde_json::from_str::<Value>(&values["list"])?, json!([{"city":"北京"}]));
    drop(host);
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn saving_notes_rotation_again_clears_only_the_manual_island_override() -> Result<()> {
    const ID: &str = "daozai.notes";
    let dir = std::env::temp_dir().join(format!(
        "daozai-notes-rotation-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    let mut host = LocalPlugins::open(dir.clone());
    let sample = Path::new(env!("CARGO_MANIFEST_DIR")).join("spike/examples/payday/plugin.json");
    host.install(&sample)?;
    let mut record = host.records["example.payday"].clone();
    let package = record.package.as_mut().unwrap();
    package.manifest.id = ID.into();
    package.manifest.name = "便签本".into();
    package.manifest.owner = "status".into();
    package.manifest.capabilities = vec![
        "status.page".into(), "settings".into(), "storage".into(), "island.pinned".into(),
    ];
    package.manifest.settings = serde_json::from_value(json!([{
        "key":"pin_mode", "label":"常驻便签", "type":"choice", "default":"latest",
        "choices":[
            {"value":"specified","label":"指定一张"},
            {"value":"latest","label":"最新一张"},
            {"value":"rotate","label":"置顶轮播"}
        ]
    }]))?;
    package.source = r#"
        function refresh({settings, storage}) {
            const note = storage.pin_override === settings.pin_mode
                ? storage.notes.find(note => note.id === storage.pin_id)
                : storage.notes.find(note => note.pinned);
            return {pinned: {text: note.text}, storage};
        }
    "#.into();
    package.manifest.validate()?;
    record.values = package.settings_values(&Values::new());
    record.values.insert("pin_mode".into(), "rotate".into());
    let expected = json!({
        "notes":[
            {"id":"n-1","text":"轮播中的便签","pinned":1},
            {"id":"n-2","text":"手动常驻的便签","pinned":null}
        ],
        "current":"n-2","pin_id":"n-2","next_id":3,"search":"手动"
    });
    record.storage = expected.clone();
    record.storage["pin_override"] = json!("rotate");
    host.put(ID, record)?;
    host.enable(ID, true)?;
    host.set_pinned(ID, true)?;

    let caption = |host: &mut LocalPlugins| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            host.tick(false, false, "2026-11-28");
            if let Some(display) = host.pinned_displays(false).0.into_iter().next() {
                return display.caption();
            }
            assert!(Instant::now() < deadline, "等待便签常驻超时：{:?}", host.errors.get(ID));
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    assert_eq!(caption(&mut host), "手动常驻的便签");

    let ctx = egui::Context::default();
    crate::theme::load_fonts(&ctx);
    click(&ctx, "保存设置", |ui| host.standalone_settings(ui, ID));
    assert_eq!(host.records[ID].values["pin_mode"], "rotate");
    assert_eq!(host.records[ID].storage, expected);
    assert_eq!(caption(&mut host), "轮播中的便签");

    drop(host);
    let mut host = LocalPlugins::open(dir.clone());
    assert_eq!(host.records[ID].values["pin_mode"], "rotate");
    assert_eq!(host.records[ID].storage, expected);
    assert_eq!(caption(&mut host), "轮播中的便签");
    drop(host);
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn status_plugin_settings_info_has_a_page_without_a_save_button() -> Result<()> {
    const ID: &str = "example.read-only-status";
    const NAME: &str = "模拟只读状态详情";
    let dir = std::env::temp_dir().join(format!(
        "daozai-read-only-settings-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    fs::create_dir_all(&dir)?;
    let manifest = dir.join("plugin.json");
    fs::write(&manifest, serde_json::to_vec(&json!({
        "id": ID, "name": NAME, "author": "岛仔", "version": "1.0.0", "api": 2,
        "runtime": "js", "entry": "main.js", "cover": "cover.png", "owner": "status",
        "capabilities": ["status.page"], "dataVersion": 1, "permissions": {}, "settings": [],
        "data": ["info.json"],
        "settingsInfo": [{
            "title": "兼容名单",
            "collapsed": false,
            "source": {"file": "info.json"},
            "labelField": "name",
            "valueFields": ["state"]
        }]
    }))?)?;
    fs::write(dir.join("main.js"), "function refresh() { return {status: null}; }")?;
    fs::write(dir.join("cover.png"), include_bytes!("examples/payday/cover.png"))?;
    fs::write(dir.join("info.json"), r#"[{"name": "键盘", "state": "已支持"}]"#)?;

    let mut host = LocalPlugins::open(dir.join("installed"));
    host.install(&manifest)?;
    assert!(host.standalone_settings_pages().next().is_none());
    host.enable(ID, true)?;
    assert_eq!(host.standalone_settings_pages().next(), Some((ID, NAME)));

    let ctx = egui::Context::default();
    crate::theme::load_fonts(&ctx);
    let settings = frame(&ctx, vec![], |ui| host.standalone_settings(ui, ID));
    for label in ["兼容名单", "键盘", "已支持"] {
        assert!(has_text(&settings, label), "只读设置页缺少 {label}");
    }
    assert!(!has_text(&settings, "保存设置"));

    drop(host);
    let _ = fs::remove_dir_all(dir);
    Ok(())
}

#[test]
fn status_page_management_opens_and_switches_independently() -> Result<()> {
    const ID: &str = "example.status-management";
    const NAME: &str = "模拟状态详情";
    let dir = std::env::temp_dir().join(format!(
        "daozai-status-management-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    let mut host = LocalPlugins::open(dir.clone());
    host.install(&Path::new(env!("CARGO_MANIFEST_DIR")).join("spike/examples/payday/plugin.json"))?;
    let mut record = host.records["example.payday"].clone();
    let package = record.package.as_mut().unwrap();
    package.manifest.id = ID.into();
    package.manifest.name = NAME.into();
    package.manifest.owner = "status".into();
    package.manifest.capabilities = vec!["status.page".into(), "settings".into()];
    package.source = "function refresh() { return {status: null}; }".into();
    record.values = package.settings_values(&Values::new());
    host.put(ID, record)?;
    let ctx = egui::Context::default();
    crate::theme::load_fonts(&ctx);
    let draw = |ui: &mut egui::Ui, host: &mut LocalPlugins| {
        let _ = host.status_page_settings(ui, ID);
    };
    let toggle_page = |host: &mut LocalPlugins| {
        for _ in 0..2 {
            frame(&ctx, vec![], |ui| draw(ui, host));
        }
        let switch = ctx
            .read_response(egui::Id::new(("settings-plugin-switch", ID)))
            .expect("页面管理中的插件开关")
            .rect
            .center();
        click_at(&ctx, switch, |ui| draw(ui, host));
    };
    let installed = |ui: &mut egui::Ui, host: &mut LocalPlugins| {
        host.manage(
            ui,
            true,
            true,
            true,
        )
    };
    let toggle_installed = |host: &mut LocalPlugins| {
        let installed_ctx = egui::Context::default();
        crate::theme::load_fonts(&installed_ctx);
        for _ in 0..2 {
            frame(&installed_ctx, vec![], |ui| {
                let _ = installed(ui, host);
            });
        }
        let switch = installed_ctx
            .read_response(egui::Id::new(("settings-plugin-switch", ID)))
            .expect("已安装中的插件开关")
            .rect
            .center();
        click_at(&installed_ctx, switch, |ui| {
            let _ = installed(ui, host);
        });
    };

    assert!(!host.records[ID].enabled);
    let disabled = frame(&ctx, vec![], |ui| draw(ui, &mut host));
    assert!(!has_text(&disabled, NAME));
    assert!(!has_text(&disabled, "独立插件功能"));
    assert!(!has_text(&disabled, "打开"));
    assert!(host.standalone_settings_pages().next().is_none());
    assert!(host.status_pages().next().is_none());
    assert!(host.settings_destination(ID).is_none());
    let direct = frame(&ctx, vec![], |ui| host.standalone_settings(ui, ID));
    assert!(!has_text(&direct, "倒计时名称"));

    let settings_link = format!("设置 › {NAME} ›");
    let mut route = None;
    let mut draw_installed = |ui: &mut egui::Ui| {
        route = installed(ui, &mut host).or(route.take());
    };
    frame(&ctx, vec![], &mut draw_installed);
    let listing = frame(&ctx, vec![], &mut draw_installed);
    assert!(has_text(&listing, NAME));
    assert!(!has_text(&listing, &settings_link));
    let hint = listing
        .shapes
        .iter()
        .find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.text() == "启用后显示功能页" => {
                Some(text.visual_bounding_rect().center())
            }
            _ => None,
        })
        .expect("停用的插件应提示启用后显示功能页");
    click_at(&ctx, hint, draw_installed);
    assert_eq!(route, None);

    toggle_installed(&mut host);
    assert!(host.records[ID].enabled);
    assert_eq!(host.standalone_settings_pages().next(), Some((ID, NAME)));
    assert_eq!(host.status_pages().next(), Some((ID, NAME)));
    click(&ctx, &settings_link, |ui| {
        route = installed(ui, &mut host).or(route.take());
    });
    assert_eq!(route, Some(SettingsNavigation::Plugin(ID.into())));
    let standalone = frame(&ctx, vec![], |ui| host.standalone_settings(ui, ID));
    assert!(has_text(&standalone, &format!("启用{NAME}")));
    let mut opened = None;
    click(&ctx, "打开", |ui| {
        opened = host.status_page_settings(ui, ID).or(opened.take());
    });
    assert_eq!(opened, Some(SettingsNavigation::OpenStatus(ID.into())));
    let mut settings = None;
    click(&ctx, "设置 ›", |ui| {
        settings = host.status_page_settings(ui, ID).or(settings.take());
    });
    assert_eq!(settings, Some(SettingsNavigation::Plugin(ID.into())));
    frame(&ctx, vec![], |ui| host.standalone_settings(ui, ID));
    let switch = ctx
        .read_response(egui::Id::new(("settings-plugin-switch", format!("{ID}:status-page"))))
        .expect("独立设置页开关")
        .rect
        .center();
    click_at(&ctx, switch, |ui| host.standalone_settings(ui, ID));
    assert!(host.records[ID].enabled);
    assert!(host.status_pages().next().is_none());
    assert!(!host.status_page_settings_hidden(ID), "普通关闭应保留左栏入口");
    assert!(!has_text(&frame(&ctx, vec![], |ui| draw(ui, &mut host)), "打开"));
    assert_eq!(host.standalone_settings_pages().next(), Some((ID, NAME)));
    assert!(has_text(&frame(&ctx, vec![], |ui| draw(ui, &mut host)), NAME));

    click(&ctx, "隐藏入口", |ui| draw(ui, &mut host));
    assert!(host.status_pages().next().is_none());
    assert!(host.status_page_settings_hidden(ID));
    click(&ctx, "显示入口", |ui| draw(ui, &mut host));
    assert!(host.status_pages().next().is_none());
    assert!(!host.status_page_settings_hidden(ID));
    toggle_page(&mut host);
    assert_eq!(host.status_pages().next(), Some((ID, NAME)));
    click(&ctx, "关闭并隐藏", |ui| draw(ui, &mut host));
    assert!(host.status_pages().next().is_none());
    assert!(host.status_page_settings_hidden(ID));
    assert_eq!(host.standalone_settings_pages().next(), Some((ID, NAME)));
    let mut hidden_route = None;
    click(&ctx, "设置 ›", |ui| {
        hidden_route = host.status_page_settings(ui, ID).or(hidden_route.take());
    });
    assert_eq!(hidden_route, Some(SettingsNavigation::Plugin(ID.into())));

    toggle_installed(&mut host);
    assert!(!host.records[ID].enabled);
    assert!(host.standalone_settings_pages().next().is_none());
    assert!(host.status_pages().next().is_none());
    assert!(host.settings_destination(ID).is_none());
    assert!(!has_text(&frame(&ctx, vec![], |ui| draw(ui, &mut host)), NAME));

    drop(host);
    let mut host = LocalPlugins::open(dir.clone());
    assert!(host.standalone_settings_pages().next().is_none());
    host.enable(ID, true)?;
    assert_eq!(host.status_page_preferences().next(), Some((ID, NAME, true, false)));
    assert!(host.status_page_settings_hidden(ID), "左栏隐藏偏好应持久化");
    toggle_page(&mut host);
    assert_eq!(host.status_pages().next(), Some((ID, NAME)));
    assert!(!host.status_page_settings_hidden(ID), "开启页面时应恢复左栏入口");
    let mut record = host.records[ID].clone();
    record.package.as_mut().unwrap().manifest.name = "独立功能模块".repeat(13);
    host.put(ID, record)?;
    let size = egui::vec2(310.0, 550.0);
    frame_in(&ctx, size, vec![], |ui| host.standalone_settings(ui, ID));
    let switch = ctx
        .read_response(egui::Id::new(("settings-plugin-switch", format!("{ID}:status-page"))))
        .expect("长名称的独立设置页开关");
    assert!(switch.rect.right() <= size.x, "插件名不能把开关挤出页面");
    drop(host);
    let _ = fs::remove_dir_all(dir);
    Ok(())
}

#[test]
fn embedded_status_plugin_only_has_settings_in_its_owner_module() -> Result<()> {
    const ID: &str = "example.payday";
    const NAME: &str = "待办关联日子";
    let dir = std::env::temp_dir().join(format!(
        "daozai-embedded-status-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos()
    ));
    let mut host = LocalPlugins::open(dir.clone());
    host.install(&Path::new(env!("CARGO_MANIFEST_DIR")).join("spike/examples/payday/plugin.json"))?;
    let mut record = host.records[ID].clone();
    let manifest = &mut record.package.as_mut().unwrap().manifest;
    manifest.name = NAME.into();
    manifest.capabilities.push("status.page".into());
    host.put(ID, record)?;
    host.enable(ID, true)?;
    let ctx = egui::Context::default();
    crate::theme::load_fonts(&ctx);

    let page_management = frame(&ctx, vec![], |ui| {
        assert_eq!(host.status_page_settings(ui, ID), None);
    });
    assert!(!has_text(&page_management, NAME));
    assert!(ctx.read_response(egui::Id::new(("settings-plugin-switch", ID))).is_none());

    assert_eq!(host.settings_destination(ID), Some(crate::app::PAGE_SETTINGS_TABS[crate::app::TODO_PAGE]));
    let tasks = frame(&ctx, vec![], |ui| host.settings(ui, "tasks", true));
    assert!(has_text(&tasks, NAME));
    assert!(has_text(&tasks, "插件"));
    let paused = frame(&ctx, vec![], |ui| host.settings(ui, "tasks", false));
    assert!(!has_text(&paused, NAME));

    drop(host);
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn days_settings_start_collapsed_and_open_for_direct_navigation() -> Result<()> {
    const ID: &str = "daozai.days";
    let dir = std::env::temp_dir().join(format!(
        "daozai-days-settings-fold-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos()
    ));
    let mut host = LocalPlugins::open(dir.clone());
    host.install(&Path::new(env!("CARGO_MANIFEST_DIR")).join("spike/examples/payday/plugin.json"))?;
    let mut record = host.records["example.payday"].clone();
    let manifest = &mut record.package.as_mut().unwrap().manifest;
    manifest.id = ID.into();
    manifest.name = "日子".into();
    host.put(ID, record)?;
    host.enable(ID, true)?;
    let ctx = egui::Context::default();
    crate::theme::load_fonts(&ctx);
    let mut draw = |ui: &mut egui::Ui| host.settings(ui, "tasks", true);
    let closed = frame(&ctx, vec![], &mut draw);
    assert!(has_text(&closed, "日子"));
    assert!(!has_text(&closed, "倒计时名称"));
    click(&ctx, "展开设置", &mut draw);
    assert!(has_text(&frame(&ctx, vec![], &mut draw), "倒计时名称"));
    click(&ctx, "收起", &mut draw);
    assert!(!has_text(&frame(&ctx, vec![], &mut draw), "倒计时名称"));
    assert!(host.settings_destination(ID).is_some());
    assert!(has_text(&frame(&ctx, vec![], |ui| host.settings(ui, "tasks", true)), "倒计时名称"));
    drop(host);
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn days_standalone_settings_switch_persists_without_the_tasks_page() -> Result<()> {
    const ID: &str = "daozai.days";
    const NAME: &str = "我的日子";
    let dir = std::env::temp_dir().join(format!("daozai-days-standalone-{}", std::process::id()));
    let mut host = LocalPlugins::open(dir.clone());
    host.install(&Path::new(env!("CARGO_MANIFEST_DIR")).join("spike/examples/payday/plugin.json"))?;
    let mut record = host.records["example.payday"].clone();
    let package = record.package.as_mut().unwrap();
    package.manifest.id = ID.into();
    package.manifest.name = NAME.into();
    package.manifest.owner = "status".into();
    package.manifest.capabilities = vec!["status.page".into(), "settings".into()];
    package.source = "function refresh() { return {status: null}; }".into();
    host.put(ID, record)?;
    host.enable(ID, true)?;
    host.tick_features(true, false, false, "2026-11-25");
    host.tick_features(false, false, false, "2026-11-25");
    assert_eq!(host.standalone_settings_pages().next(), Some((ID, NAME)));
    assert_eq!(host.status_pages().next(), Some((ID, NAME)));
    assert!(!host.has_card());

    let ctx = egui::Context::default();
    crate::theme::load_fonts(&ctx);
    let tasks = frame(&ctx, vec![], |ui| host.settings(ui, "tasks", true));
    assert!(!has_text(&tasks, NAME));
    let settings = frame(&ctx, vec![], |ui| host.standalone_settings(ui, ID));
    assert!(has_text(&settings, "启用我的日子"));
    assert!(!has_text(&settings, "插件"));
    host.drafts.get_mut(ID).unwrap().insert("title".into(), "未保存的日子".into());
    let switch = ctx
        .read_response(egui::Id::new(("settings-plugin-switch", "daozai.days:status-page")))
        .expect("我的日子独立开关")
        .rect
        .center();
    click_at(&ctx, switch, |ui| host.standalone_settings(ui, ID));
    assert!(host.records[ID].enabled);
    assert!(host.status_pages().next().is_none());
    assert_eq!(host.drafts[ID]["title"], "未保存的日子");
    drop(host);

    let mut host = LocalPlugins::open(dir.clone());
    assert_eq!(host.independent_status_page_preferences().next(), Some((ID, NAME, true, false)));
    assert_eq!(host.standalone_settings_pages().next(), Some((ID, NAME)));
    let pages = frame(&ctx, vec![], |ui| {
        let _ = host.status_page_settings(ui, ID);
    });
    assert!(!has_text(&pages, "打开"));
    let management_switch = ctx
        .read_response(egui::Id::new(("settings-plugin-switch", ID)))
        .expect("页面管理的独立开关")
        .rect
        .center();
    click_at(&ctx, management_switch, |ui| {
        let _ = host.status_page_settings(ui, ID);
    });
    assert_eq!(host.status_pages().next(), Some((ID, NAME)));
    drop(host);
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn management_buttons_jump_disable_and_confirm_uninstall() -> Result<()> {
    let dir = std::env::temp_dir().join(format!(
        "daozai-manage-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    let mut host = LocalPlugins::open(dir.clone());
    host.install(&Path::new(env!("CARGO_MANIFEST_DIR")).join("spike/examples/payday/plugin.json"))?;
    let mut legacy = host.records["example.payday"].clone();
    let package = legacy.package.as_mut().unwrap();
    package.manifest.cover = None;
    package.cover = None;
    host.put("example.payday", legacy)?;
    drop(host);
    let mut host = LocalPlugins::open(dir.clone());
    let ctx = egui::Context::default();
    crate::theme::load_fonts(&ctx);
    let first = frame(&ctx, vec![], |ui| {
        host.manage(
            ui,
            true,
            true,
            true,
        );
    });
    assert!(has_text(&first, "暂无封面"));
    let mut jumped = false;
    let mut click = |host: &mut LocalPlugins, label: &str| {
        click(&ctx, label, |ui| {
            let navigation = host.manage(
                ui,
                true,
                true,
                true,
            );
            if let Some(SettingsNavigation::Plugin(id)) = navigation {
                jumped |= host.settings_destination(&id) == Some(4);
            }
        });
    };
    click(&mut host, "启用");
    assert!(host.records["example.payday"].enabled);
    click(&mut host, "设置 › 待办与置物 ›");
    assert_eq!(host.focus.as_deref(), Some("example.payday"));
    click(&mut host, "停用");
    assert!(!host.records["example.payday"].enabled);
    click(&mut host, "卸载…");
    click(&mut host, "取消");
    assert!(host.records["example.payday"].package.is_some());
    click(&mut host, "卸载…");
    click(&mut host, "删除数据");
    assert!(!host.records.contains_key("example.payday"));
    assert!(jumped);
    fs::remove_dir(dir)?;
    Ok(())
}

#[test]
fn management_module_pause_and_plugin_switch_keep_their_own_choices() -> Result<()> {
    let dir = std::env::temp_dir().join(format!(
        "daozai-manage-switches-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    let mut host = LocalPlugins::open(dir.clone());
    host.install(&Path::new(env!("CARGO_MANIFEST_DIR")).join("spike/examples/payday/plugin.json"))?;
    let ctx = egui::Context::default();
    crate::theme::load_fonts(&ctx);
    let settings = |host: &mut LocalPlugins, owner| {
        frame(&ctx, vec![], |ui| host.settings(ui, "tasks", owner))
    };
    let manage = |host: &mut LocalPlugins, ui: &mut egui::Ui, owner| {
        host.manage(
            ui,
            owner,
            true,
            true,
        )
    };
    assert!(!has_text(&settings(&mut host, true), "倒计时名称"));
    click(&ctx, "启用", |ui| {
        let _ = manage(&mut host, ui, true);
    });
    assert!(has_text(&settings(&mut host, true), "倒计时名称"));
    assert!(!has_text(&settings(&mut host, false), "倒计时名称"));
    let paused = frame(&ctx, vec![], |ui| {
        let _ = manage(&mut host, ui, false);
    });
    assert!(has_text(&paused, "页面管理 › 待办与置物 ›"));
    assert!(!has_text(&paused, "设置 › 待办与置物 ›"));
    let mut jump = None;
    click(&ctx, "页面管理 › 待办与置物 ›", |ui| {
        jump = manage(&mut host, ui, false).or(jump.take());
    });
    assert_eq!(jump, Some(SettingsNavigation::Tab(crate::extras::SETTINGS_TAB_PAGES)));

    click(&ctx, "停用", |ui| {
        let _ = manage(&mut host, ui, false);
    });
    assert!(!has_text(&settings(&mut host, true), "倒计时名称"));
    click(&ctx, "启用", |ui| {
        let _ = manage(&mut host, ui, false);
    });
    assert!(!has_text(&settings(&mut host, false), "倒计时名称"));
    assert!(has_text(&settings(&mut host, true), "倒计时名称"));

    host.cards
        .insert("example.payday".into(), "发薪倒计时".into());
    let mut opened = false;
    let mut draw = |ui: &mut egui::Ui| {
        let card = crate::paint::Card::new(ui, egui::Pos2::ZERO, ui.max_rect());
        opened |= host.card(&card);
    };
    let _ = frame(&ctx, vec![], &mut draw);
    let _ = frame(&ctx, vec![], &mut draw);
    click_at(&ctx, egui::pos2(363., 145.), &mut draw);
    assert!(opened);
    assert_eq!(host.focus.as_deref(), Some("example.payday"));
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn invalid_record_can_be_removed_from_the_installed_list() -> Result<()> {
    let dir = std::env::temp_dir().join(format!(
        "daozai-manage-invalid-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    let mut host = LocalPlugins::open(dir.clone());
    host.install(&Path::new(env!("CARGO_MANIFEST_DIR")).join("spike/examples/payday/plugin.json"))?;
    drop(host);
    let record = dir.join("local-example.payday.json");
    fs::write(&record, "{}")?;
    let mut host = LocalPlugins::open(dir.clone());
    assert!(host.invalid.contains("example.payday"));
    let ctx = egui::Context::default();
    crate::theme::load_fonts(&ctx);
    let mut draw = |ui: &mut egui::Ui| {
        host.manage(
            ui,
            true,
            true,
            true,
        );
    };
    assert!(has_text(&frame(&ctx, vec![], &mut draw), "需要处理"));
    click(&ctx, "移除记录", &mut draw);
    assert!(host.invalid.is_empty());
    assert!(!record.exists());
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn local_plugin_manager_shows_empty_state_without_market_controls() {
    let dir = std::env::temp_dir().join(format!("daozai-header-tabs-{}", std::process::id()));
    let mut host = LocalPlugins::open(dir.join("installed"));
    let ctx = egui::Context::default();
    crate::theme::load_fonts(&ctx);
    let out = frame(&ctx, vec![], |ui| {
        host.header_tabs(ui);
        host.manage(ui, true, true, true);
    });
    assert!(has_text(&out, "还没有安装插件"));
    assert!(!has_text(&out, "集市"));
    assert!(!has_text(&out, "看教程"));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn invalid_settings_show_where_the_problem_is() -> Result<()> {
    const ID: &str = "example.invalid-settings";
    let dir = std::env::temp_dir().join(format!(
        "daozai-invalid-settings-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    let mut host = LocalPlugins::open(dir.clone());
    host.install(&Path::new(env!("CARGO_MANIFEST_DIR")).join("spike/examples/payday/plugin.json"))?;
    let mut record = host.records["example.payday"].clone();
    let package = record.package.as_mut().unwrap();
    package.manifest.id = ID.into();
    package.manifest.name = "设置报错测试".into();
    package.manifest.owner = "tasks".into();
    package.manifest.capabilities = vec!["card".into(), "settings".into()];
    package.manifest.settings = serde_json::from_value(json!([
        {"key":"note", "label":"说明", "type":"text", "default":"第一行"},
        {"key":"links", "label":"站点", "type":"list", "default":"[]", "maxItems":8,
         "item":[
            {"key":"name","label":"名字","type":"text","default":"站点"},
            {"key":"url","label":"网址","type":"text","default":"https://example.com"}
         ]}
    ]))?;
    package.source = "function refresh() { return {card: '设置报错测试'}; }".into();
    package.manifest.validate()?;
    record.values = package.settings_values(&Values::new());
    host.put(ID, record)?;
    host.enable(ID, true)?;

    let ctx = egui::Context::default();
    crate::theme::load_fonts(&ctx);

    let long = "长".repeat(81);
    let bad_links = json!([
        {"name": "第一行", "url": "https://example.com"},
        {"name": "第二行", "url": format!("https://example.com/{}", "a".repeat(90))}
    ])
    .to_string();
    let mut draft = host.records[ID].values.clone();
    draft.insert("note".into(), long.clone());
    draft.insert("links".into(), bad_links);
    host.drafts.insert(ID.into(), draft);

    let mut draw = |ui: &mut egui::Ui| host.settings(ui, "tasks", true);
    let out = frame(&ctx, vec![], &mut draw);
    assert!(
        has_text(&out, &format!("⚠ 最多 80 个字符（当前 {} 个）", long.chars().count())),
        "文本字段下方要标出原因"
    );
    assert!(
        has_text(&out, "⚠ 第 2 行的「网址」最多 80 个字符（当前 110 个）"),
        "列表要指出第几行的哪个子设置"
    );
    assert!(has_text(&out, "第 2 行 · 第二行"), "第三方插件的列表行要有行号");

    click(&ctx, "保存设置", &mut draw);
    let after = frame(&ctx, vec![], &mut draw);
    assert!(
        has_text(&after, "「说明」最多 80 个字符（当前 81 个）"),
        "保存失败的提示要带字段名"
    );
    drop(draw);
    assert_eq!(host.records[ID].values["note"], "第一行", "保存失败时不能写入");
    drop(host);
    fs::remove_dir_all(dir)?;
    Ok(())
}
