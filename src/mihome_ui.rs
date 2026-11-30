//! 米家：岛上的设备开关页，以及设置里「米家」这一分页。
use crate::app::{App, Cmd, MIIO_PAGE, MIIO_ROWS};
use crate::extras::{setting_row, settings_card, settings_hint, settings_label};
use crate::mihome::{Event, Link};
use crate::paint::{self, capsule, Card, H};
use crate::theme::{self, size, W};
use eframe::egui::{self, Color32};

impl App {
    // ---------------------------------------------------------------
    // 岛上页面
    // ---------------------------------------------------------------
    pub(crate) fn page_mihome(&mut self, c: &Card, _cmds: &mut Vec<Cmd>) {
        // 先把要画的设备拷出来，后面才能放心改 self。
        let rows: Vec<(String, String, bool, Option<bool>, u32, u32)> = self.mihome.shown().iter().filter_map(|device| {
            let entry = self.mihome.config.entry(&device.did)?;
            Some((device.did.clone(), device.name.clone(), device.online, device.power, entry.siid, entry.piid))
        }).collect();
        let total = rows.len();
        let on_count = rows.iter().filter(|row| row.3 == Some(true)).count();
        let busy = self.mihome.busy;

        if c.hit(303.0, 8.0, 32.0, 21.0, "miio-refresh").on_hover_text(if busy { "正在刷新设备" } else { "刷新设备状态" }).clicked() {
            self.pending.push(Cmd::MiHomeRefresh);
        }
        paint::reset(c, 319.0, 18.5, if busy { (self.t * 2.4) as f32 } else { 0.0 }, if busy { theme::WHITE } else { theme::GRAY });

        if !self.mihome.connected() {
            c.text(43.0, 62.0, "还没有连接米家", 13.0, W::Bold, theme::WHITE, H::Left);
            // 登录过期、上次取数失败时把这句写在这里，别只说「扫码」。
            let hint = if self.mihome.note.is_empty() { "用米家 App 扫码，在岛上开关设备".to_string() }
                else { c.fit(&self.mihome.note, 10.5, W::Regular, 300.0) };
            c.text(43.0, 81.0, &hint, 10.5, W::Regular, theme::GRAY, H::Left);
            let (connect, _) = capsule(c, 43.0, 92.0, 94.0, 24.0, "miio-connect", theme::BTN, theme::BTN_HOVER);
            c.text(90.0, 108.0, "连接米家", 10.0, W::Semibold, theme::WHITE, H::Center);
            if connect.clicked() { self.open_mihome_settings(); }
            return;
        }

        let w = c.text(42.0, 61.0, &format!("{on_count}"), size::HERO, W::Bold, if on_count > 0 { theme::GREEN } else { theme::WHITE }, H::Left);
        c.text(42.0 + w, 61.0, &format!("/{total}"), size::HERO, W::Bold, theme::WHITE, H::Left);
        c.text(42.0, 78.0, "设备已开", size::SMALL, W::Regular, theme::GRAY, H::Left);

        let (all_off, _) = capsule(c, 41.0, 96.0, 74.0, 26.0, "miio-all-off", theme::BTN, theme::BTN_HOVER);
        c.text(78.0, 113.0, "全部关", size::BODY, W::Regular, theme::WHITE, H::Center);
        let (settings, ac) = capsule(c, 121.0, 96.0, 68.0, 26.0, "miio-settings", theme::BTN, theme::BTN_HOVER);
        paint::gear(&ac, 135.0, 109.0, theme::WHITE);
        ac.text(145.0, 112.5, "设置", size::BODY, W::Regular, theme::WHITE, H::Left);
        if settings.clicked() { self.open_mihome_settings(); }

        c.fill(196.0, 31.0, 181.0, 127.0, 12.0, theme::CARD);
        if total == 0 {
            c.text(286.5, 86.0, "岛上还没有设备", size::SMALL, W::Regular, theme::GRAY, H::Center);
            // 读失败（登录过期、网络不通）比「没有设备」更常见，直接说清楚原因。
            let hint = if busy { "正在读取米家设备…".to_string() }
                else if self.mihome.note.is_empty() { "在设置里选择要显示的设备".to_string() }
                else { c.fit(&self.mihome.note, size::TINY, W::Regular, 168.0) };
            c.text(286.5, 103.0, &hint, size::TINY, W::Regular, theme::DIM, H::Center);
            return;
        }

        let first = self.mihome.first.min(total.saturating_sub(MIIO_ROWS));
        let mut hide = None;
        let mut open_settings = false;
        for (row, (did, name, online, power, siid, piid)) in rows.iter().skip(first).take(MIIO_ROWS).enumerate() {
            let y = 50.0 + row as f32 * 25.0;
            let response = c.hit(202.0, y - 10.0, 169.0, 21.0, ("miio", did.as_str()));
            let (hover, _) = c.hover_t(&response);
            if hover > 0.01 { c.fill(202.0, y - 10.0, 169.0, 21.0, 7.0, Color32::from_white_alpha((12.0 * hover) as u8)); }
            c.circle(210.0, y - 1.5, 2.4, if *online { theme::GREEN } else { Color32::from_gray(88) });
            let text = c.fit(name, size::BODY, W::Regular, 108.0);
            c.text(218.0, y + 3.8, &text, size::BODY, W::Regular, if *online { theme::WHITE } else { theme::DIM }, H::Left);
            switch(c, 352.0, y - 1.5, power.unwrap_or(false), *online && power.is_some());
            if !online {
                response.clone().on_hover_text(format!("{name} 当前离线，无法开关"));
            } else if power.is_none() {
                response.clone().on_hover_text(format!("{name} 没有回报开关状态，可能不支持直接开关"));
            } else {
                response.clone().on_hover_text(if *power == Some(true) { format!("{name} · 点击关闭") } else { format!("{name} · 点击开启") });
            }
            response.context_menu(|ui| {
                if ui.button("在岛上隐藏").clicked() { hide = Some(did.clone()); ui.close_menu(); }
                if ui.button("打开米家设置").clicked() { open_settings = true; ui.close_menu(); }
            });
            if response.clicked() && *online {
                if let Some(on) = power {
                    let on = !*on;
                    self.pending.push(Cmd::MiHomeToggle { did: did.clone(), siid: *siid, piid: *piid, on });
                    self.mihome.set_power(did, on);
                } else {
                    self.say("这台设备没有回报开关状态");
                }
            }
        }
        if total > MIIO_ROWS {
            c.text(370.0, 152.0, &format!("共 {total} 个 · 滚轮查看"), size::TINY, W::Regular, theme::DIM, H::Right);
        }
        if let Some(did) = hide {
            self.mihome.set_hidden(&did, true);
            self.say("已从岛上隐藏，可在设置里恢复");
        }
        if open_settings { self.open_mihome_settings(); }
        if all_off.clicked() {
            let mut asked = false;
            for (did, _, online, power, siid, piid) in rows.iter() {
                if *online && *power == Some(true) {
                    self.pending.push(Cmd::MiHomeToggle { did: did.clone(), siid: *siid, piid: *piid, on: false });
                    self.mihome.set_power(did, false);
                    asked = true;
                }
            }
            if !asked { self.say("设备都已经是关闭的"); }
        }
    }

    fn open_mihome_settings(&mut self) {
        self.settings_tab = crate::extras::SETTINGS_TAB_MIIO;
        self.open_settings();
    }

    // ---------------------------------------------------------------
    // 设置分页
    // ---------------------------------------------------------------
    pub(crate) fn mihome_settings(&mut self, ui: &mut egui::Ui) {
        let connected = self.mihome.connected();
        let connecting = matches!(self.mihome.link, Link::Connecting);
        let account = match &self.mihome.link { Link::On(account) => account.clone(), _ => self.mihome.account.clone() };
        let error = match &self.mihome.link { Link::Error(message) => Some(message.clone()), _ => None };
        let busy = self.mihome.busy;
        let note = self.mihome.note.clone();
        let rows = self.mihome.listed();
        let mut connect_open = false;
        let mut refresh = false;
        let mut forget = false;
        let mut show_all = false;
        let mut hide_all = false;
        let mut changes: Vec<(String, bool)> = Vec::new();

        settings_card(ui, |ui| {
            if connected {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("米家账号").size(13.0).strong());
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new(&account).size(12.0).color(Color32::from_gray(160)));
                    if busy { ui.add_space(4.0); ui.spinner(); }
                });
                ui.horizontal(|ui| {
                    if ui.button(if busy { "正在刷新…" } else { "刷新设备" }).clicked() { refresh = true; }
                    if ui.button("退出登录").clicked() { forget = true; }
                    if ui.button("重新扫码登录").clicked() { connect_open = true; }
                });
                if !note.is_empty() { settings_hint(ui, &note); }
            } else {
                ui.label(egui::RichText::new("扫码登录米家").size(13.0).strong());
                settings_hint(ui, "打开米家 App 扫一下二维码就能登进来，岛仔会读到你账号下的设备，可以在岛上直接开关。只用米家云端接口，不需要网关或局域网。");
                ui.horizontal(|ui| {
                    if ui.button(if connecting { "正在扫码…" } else { "扫码登录" }).clicked() { connect_open = true; }
                    if connecting { ui.spinner(); }
                });
                if let Some(error) = &error { settings_hint(ui, error); }
            }
        });
        ui.add_space(10.0);

        if connected {
            settings_card(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("在岛上显示的设备").size(13.0).strong());
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new(format!("{} 台", rows.len())).size(12.0).color(Color32::from_gray(150)));
                });
                settings_hint(ui, "关掉的设备不再出现在岛上；设置随时可以改，设备本身不受影响。");
                ui.add_space(2.0);
                if rows.is_empty() {
                    settings_hint(ui, if busy { "正在读取米家设备…" } else { "米家账号下还没有设备，或者这次没有读到。" });
                }
                for (entry, device) in &rows {
                    let mut visible = !entry.hidden;
                    let online = device.as_ref().is_some_and(|device| device.online);
                    let mut details: Vec<String> = Vec::new();
                    if let Some(device) = device { details.push(device.kind().to_string()); }
                    details.push(if online || device.is_none() { "在线".into() } else { "离线".into() });
                    match device.as_ref().and_then(|device| device.power) {
                        Some(true) => details.push("已开启".into()),
                        Some(false) => details.push("已关闭".into()),
                        None => {}
                    }
                    setting_row(ui, &entry.name, &details.join(" · "), &mut visible);
                    if visible != !entry.hidden { changes.push((entry.did.clone(), !visible)); }
                }
                if rows.len() > 1 {
                    ui.horizontal(|ui| {
                        if ui.button("全部显示").clicked() { show_all = true; }
                        if ui.button("全部隐藏").clicked() { hide_all = true; }
                    });
                }
            });
            ui.add_space(10.0);
            settings_card(ui, |ui| {
                settings_label(ui, "开关说明");
                settings_hint(ui, "岛上的开关用的是米家的通用电源属性（siid 2 / piid 1），灯、插座、风扇、取暖器等大部分设备都支持；报「没有回报开关状态」的设备多半只支持只读或需要专用协议。");
                settings_hint(ui, "登录凭证保存在 Windows 凭据管理器里，退出登录会一并删除；凭证过期时会提示重新扫码。");
            });
        }

        for (did, hidden) in changes { self.mihome.set_hidden(&did, hidden); }
        if show_all || hide_all {
            let hidden = hide_all;
            for (entry, _) in &rows { if entry.hidden != hidden { self.mihome.set_hidden(&entry.did, hidden); } }
        }
        if refresh {
            self.mihome.busy = true;
            self.pending.push(Cmd::MiHomeRefresh);
        }
        if forget { self.pending.push(Cmd::MiHomeForget); }
        if connect_open {
            // 开窗就要码：直接让后台要一张新的二维码。
            self.mihome_open = true;
            self.mihome.qr = None;
            self.mihome.busy = true;
            self.mihome.link = Link::Connecting;
            self.mihome.note = "正在获取二维码…".into();
            self.pending.push(Cmd::MiHomeScan);
        }
        self.mihome_connect_window(ui.ctx());
    }

    fn mihome_connect_window(&mut self, ctx: &egui::Context) {
        let mut open = self.mihome_open;
        if !open { return; }
        let mut rescan = false;
        let mut cancel = false;
        let qr = self.mihome.qr.clone();
        let busy = self.mihome.busy;
        let note = self.mihome.note.clone();
        let error = match &self.mihome.link { Link::Error(message) => Some(message.clone()), _ => None };
        egui::Window::new("扫码登录米家")
            .id(egui::Id::new("mihome-connect-window"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .default_width(320.0)
            .show(ctx, |ui| {
                ui.set_width(320.0);
                ui.vertical_centered(|ui| {
                    match qr.as_deref() {
                        Some(text) => qr_code(ui, text, 224.0),
                        None => {
                            ui.add_space(64.0);
                            ui.label(egui::RichText::new(if busy { "正在向米家要二维码…" } else { "二维码已失效" }).size(12.0).color(Color32::from_gray(150)));
                            ui.add_space(64.0);
                        }
                    }
                    ui.add_space(8.0);
                    let tip = if qr.is_some() {
                        "打开米家 App，用「扫一扫」扫描二维码，然后在手机上确认登录"
                    } else if busy {
                        "请稍等，马上就好"
                    } else {
                        "点下面的按钮重新获取二维码"
                    };
                    ui.label(egui::RichText::new(tip).size(12.0).color(Color32::from_gray(160)));
                    if let Some(error) = &error {
                        ui.add_space(4.0);
                        ui.label(egui::RichText::new(error).size(12.0).color(Color32::from_rgb(232, 108, 108)));
                    } else if !note.is_empty() && !busy {
                        ui.add_space(4.0);
                        ui.label(egui::RichText::new(&note).size(12.0).color(Color32::from_gray(140)));
                    }
                });
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    let label = if busy && qr.is_none() { "正在获取…" } else if qr.is_some() { "重新获取二维码" } else { "获取二维码" };
                    if ui.add_enabled(!busy, egui::Button::new(label)).clicked() { rescan = true; }
                    if ui.button("关闭").clicked() { cancel = true; }
                });
                ui.add_space(2.0);
                settings_hint(ui, "岛仔只读设备状态并下发开关，不改动其他设置。登录凭证保存在 Windows 凭据管理器，可在「米家」设置里退出登录清除。");
            });
        if rescan {
            self.mihome.qr = None;
            self.mihome.busy = true;
            self.mihome.link = Link::Connecting;
            self.mihome.note = "正在获取二维码…".into();
            self.pending.push(Cmd::MiHomeScan);
            self.mihome_open = true;
            return;
        }
        if cancel { open = false; }
        if !open { self.pending.push(Cmd::MiHomeCancelScan); }
        self.mihome_open = open;
    }

    // ---------------------------------------------------------------
    // 后台事件
    // ---------------------------------------------------------------
    pub fn mihome_active(&self) -> bool { self.module_on(MIIO_PAGE) && self.mihome.connected() }

    pub fn mihome_event(&mut self, event: Event) {
        crate::mihome::log(&match &event {
            Event::Qr(_) => "收到二维码".to_string(),
            Event::Linked(account) => format!("已登录 {account}"),
            Event::Devices(devices) => format!("读取到 {} 台设备", devices.len()),
            Event::Power { did, on } => format!("开关 {did} → {on:?}"),
            Event::Failed(message) => format!("失败：{message}"),
            Event::Note(text) => format!("提示：{text}"),
            Event::Forgotten => "已退出登录".to_string(),
        });
        match event {
            Event::Qr(login) => {
                self.mihome.qr = Some(login);
                self.mihome.busy = true;
                self.mihome.note = "等待扫码…".into();
            }
            Event::Linked(account) => {
                self.mihome.link = Link::On(account.clone());
                self.mihome.account = account;
                self.mihome.qr = None;
                self.mihome_open = false;
                self.mihome.busy = false;
                self.mihome.note = "已连接米家".into();
                if !self.settings.visible_pages[MIIO_PAGE] { self.set_page_visible(MIIO_PAGE, true); }
                self.say("已连接米家");
            }
            Event::Devices(devices) => {
                let added = self.mihome.config.merge(&devices);
                if added { self.mihome.config.save(); }
                self.mihome.apply(devices);
                self.mihome.busy = false;
                self.mihome.note.clear();
                if !self.settings.visible_pages[MIIO_PAGE] && !self.mihome.config.devices.is_empty() {
                    self.set_page_visible(MIIO_PAGE, true);
                }
            }
            Event::Power { did, on } => { if let Some(on) = on { self.mihome.set_power(&did, on); } }
            Event::Failed(message) => {
                self.mihome.busy = false;
                // 二维码等不到结果（过期、被换掉）就收起来，让用户重新获取。
                self.mihome.qr = None;
                if message == crate::mihome::EXPIRED {
                    // 凭据作废：回到未连接，岛上直接给「连接米家」入口，别停在 0/0 的空列表。
                    self.mihome.link = Link::Off;
                    self.mihome.devices.clear();
                } else if matches!(self.mihome.link, Link::Connecting) {
                    self.mihome.link = Link::Error(message.clone());
                }
                self.mihome.note = message;
            }
            Event::Note(text) => { self.mihome.busy = false; self.mihome.note = text; }
            Event::Forgotten => {
                self.mihome.link = Link::Off;
                self.mihome.devices.clear();
                self.mihome.qr = None;
                self.mihome_open = false;
                self.mihome.busy = false;
                self.mihome.note = "已退出米家登录".into();
            }
        }
    }
}

/// 小开关：胶囊底 + 圆点，禁用时整体压暗。
fn switch(c: &Card, cx: f32, cy: f32, on: bool, enabled: bool) {
    let w = 26.0;
    let h = 15.0;
    let x = cx - w / 2.0;
    let y = cy - h / 2.0;
    let base = if !enabled { Color32::from_rgb(46, 46, 50) } else if on { theme::GREEN } else { Color32::from_rgb(62, 62, 68) };
    c.fill(x, y, w, h, h / 2.0, base);
    let knob = if on { x + w - h / 2.0 } else { x + h / 2.0 };
    c.circle(knob, cy, h / 2.0 - 2.2, if enabled { Color32::WHITE } else { theme::DIM });
}

/// 把扫码地址画成二维码：白底 + 四模块静区，深色模块多铺半像素避免缩放时出现缝。
fn qr_code(ui: &mut egui::Ui, text: &str, side: f32) {
    let Some(matrix) = crate::mihome::qr_matrix(text) else {
        ui.label(egui::RichText::new("二维码生成失败，点「重新获取二维码」再试一次").size(12.0).color(Color32::from_gray(160)));
        return;
    };
    let (rect, _) = ui.allocate_exact_size(egui::vec2(side, side), egui::Sense::hover());
    if !ui.is_rect_visible(rect) { return; }
    let painter = ui.painter();
    painter.rect_filled(rect, 6.0, Color32::WHITE);
    let module = side / (matrix.side as f32 + 8.0);
    let quiet = module * 4.0;
    let origin = rect.min + egui::vec2(quiet, quiet);
    let dark = Color32::from_rgb(20, 20, 22);
    for y in 0..matrix.side {
        for x in 0..matrix.side {
            if !matrix.dark[(y * matrix.side + x) as usize] { continue; }
            let min = origin + egui::vec2(x as f32 * module, y as f32 * module);
            painter.rect_filled(egui::Rect::from_min_size(min, egui::vec2(module + 0.4, module + 0.4)), 0.0, dark);
        }
    }
}

