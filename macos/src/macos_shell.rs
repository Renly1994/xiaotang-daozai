//! macOS 外壳：把岛体窗口、菜单栏、系统数据接到平台无关的 `daozai::app::App`。
//!
//! 与 Windows 的 `main.rs` 对应，能力上少了消息客户端、通知监听与材质渲染。

use std::time::{Duration, Instant};

use daozai::app::{self, App, Cmd, Env, Options};
use daozai::macos::{dialog, drag, drop_target::DropTarget, system, tray, window};
use daozai::poll_clock::PollClock;
use daozai::smtc;
use eframe::egui::{self, Color32, Pos2};

use crate::diagnostics;

fn module_off() -> &'static str {
    daozai::tr!("该功能已在「页面管理」中关闭", "This feature is disabled in Pages")
}

/// 额度线程只关心总开关和账号身份；别名、置顶只影响显示，改了不重新查询。
fn quota_sig(enabled: bool, config: &daozai::quota::Config) -> (bool, Vec<daozai::quota::Account>) {
    (enabled, config.accounts.iter().cloned().map(|mut a| { a.alias.clear(); a.pinned = false; a }).collect())
}

fn quota_sig_matches(known: &(bool, Vec<daozai::quota::Account>), enabled: bool, config: &daozai::quota::Config) -> bool {
    known.0 == enabled
        && known.1.len() == config.accounts.len()
        && known.1.iter().zip(&config.accounts).all(|(known, current)| {
            let daozai::quota::Account { id, provider, alias: _, source, slot, enabled, pinned: _ } = current;
            known.id == *id
                && known.provider == *provider
                && known.source == *source
                && known.slot == *slot
                && known.enabled == *enabled
        })
}

pub struct Shell {
    app: App,
    t0: Instant,
    interaction_interval: Duration,
    media: smtc::Shared,
    seek_rx: Option<(&'static str, std::sync::mpsc::Receiver<bool>)>,
    media_control: Option<smtc::ControlWorker>,
    music_volume_rx: Option<(String, std::sync::mpsc::Receiver<bool>)>,
    _resource_monitor: Option<daozai::resources::Monitor>,
    resource_at: PollClock,
    guard_notified: bool,
    media_enabled: smtc::Poller,
    media_fast_until: Option<Instant>,
    placed: bool,
    placement_at: PollClock,
    placement_scale: f32,
    placement_key: (String, i32, daozai::model::Dock, bool),
    horizontal_width: f32,
    win_x: f32,
    sys: (Option<u8>, bool, PollClock),
    system_state: system::Snapshot,
    system_ready: bool,
    system_rx: std::sync::mpsc::Receiver<system::Observation>,
    bt_service: Option<daozai::bt::Service>,
    bt: Vec<daozai::bt::Device>,
    bt_ready: bool,
    receivers: Vec<daozai::bt::Device>,
    volume_quiet: PollClock,
    mail: Option<daozai::mail::Service>,
    mail_sig: Option<(bool, u32, Vec<daozai::mail::Account>)>,
    cal: Option<daozai::calendar::Service>,
    cal_sig: Option<(Vec<daozai::calendar::Config>, bool)>,
    task_cal: Option<daozai::calendar::Service>,
    task_cal_sig: Option<(Vec<daozai::calendar::Config>, bool, bool)>,
    clipboard_watch: Option<daozai::clipboard::Watcher>,
    quota: daozai::quota::Service,
    quota_sig: Option<(bool, Vec<daozai::quota::Account>)>,
    quota_at: PollClock,
    native: Option<window::Window>,
    drag: Option<drag::Monitor>,
    drop_target: Option<DropTarget>,
    shelf_motion: Vec<egui::Event>,
    tray: Option<tray::Tray>,
    autostart: (daozai::model::AutostartState, PollClock),
    fullscreen_probe: window::FullscreenProbe,
    locked: bool,
    cursor_poll: PollClock,
    state_at: PollClock,
}

impl Shell {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        // winit 启动事件循环时可能将没有应用包的进程重置为普通应用。
        // 在创建岛体时再设为附件，避免被隔离在全屏 Space 之外。
        window::set_accessory();
        diagnostics::graphics(cc);
        diagnostics::startup("加载本地配置");
        let mut app = App::new(&cc.egui_ctx, Options::default());
        eframe::set_root_viewport_scale(app.settings.island_scale());
        app.render_compat_running = false;
        diagnostics::startup("迁移配置");
        app.migrate_merged_switches();
        if std::env::args().any(|arg| arg == "--settings") {
            app.open_settings();
        }
        if std::env::args().any(|arg| arg == "--calendar") {
            app.open_calendar(None);
        }
        diagnostics::startup("初始化媒体和菜单栏");
        let media = smtc::shared();
        let media_enabled = smtc::spawn_poller(media.clone(), cc.egui_ctx.clone());
        media_enabled.store(app.settings.visible_pages[0], std::sync::atomic::Ordering::Relaxed);
        media_enabled.set_browser_audio(app.settings.browser_audio);
        let tray = tray::Tray::start(tray::State {
            pet: app.settings.pet,
            minimal: app.settings.minimal,
            autostart: tray::autostart_status() == daozai::model::AutostartState::On,
        });
        diagnostics::startup("创建后台采样与窗口");
        let system_state = system::Snapshot::default();
        let system_rx = system::observe(cc.egui_ctx.clone(), system_state.clone());
        let native = window::Window::new(cc);
        let drag = window::island_window().as_deref().and_then(drag::Monitor::new);
        if drag.is_some() {
            diagnostics::startup("原生拖拽监听已就绪");
        } else {
            daozai::resources::append_log(&daozai::model::config_dir().join("diagnostics"), "drag", "无法初始化原生拖拽监听器");
        }
        diagnostics::startup(if tray.is_some() { "菜单栏与窗口创建完成" } else { "窗口创建完成（菜单栏图标创建失败）" });
        Self {
            app,
            t0: Instant::now(),
            interaction_interval: daozai::display_layout::DEFAULT_INTERACTION_INTERVAL,
            media,
            seek_rx: None,
            media_control: None,
            music_volume_rx: None,
            _resource_monitor: daozai::resources::Monitor::start(daozai::model::config_dir().join("diagnostics")),
            resource_at: PollClock::default(),
            guard_notified: false,
            media_enabled,
            media_fast_until: None,
            placed: false,
            placement_at: PollClock::default(),
            placement_scale: 0.0,
            placement_key: (String::new(), 0, daozai::model::Dock::Top, true),
            horizontal_width: app::WIN_W,
            win_x: 0.0,
            sys: (None, false, PollClock::default()),
            system_state,
            system_ready: false,
            system_rx,
            bt_service: None,
            bt: Vec::new(),
            bt_ready: false,
            receivers: Vec::new(),
            volume_quiet: PollClock::default(),
            mail: None,
            mail_sig: None,
            cal: None,
            cal_sig: None,
            task_cal: None,
            task_cal_sig: None,
            clipboard_watch: None,
            quota: daozai::quota::Service::start(),
            quota_sig: None,
            quota_at: PollClock::default(),
            native,
            drag,
            drop_target: window::island_window().as_deref().and_then(|w| DropTarget::new(w, &cc.egui_ctx)),
            shelf_motion: Vec::new(),
            tray,
            autostart: (tray::autostart_status(), PollClock::default()),
            fullscreen_probe: Default::default(),
            locked: false,
            cursor_poll: PollClock::default(),
            state_at: PollClock::default(),
        }
    }

    /// 按模块开关启停后台服务：关闭的模块不保留任何线程，重新开启时从头对齐配置。
    fn reconcile_modules(&mut self, ctx: &egui::Context) {
        let wireless_on = self.app.module_on(app::BLUETOOTH_PAGE);
        if wireless_on != self.bt_service.is_some() {
            self.bt_service = wireless_on.then(|| daozai::bt::spawn(Default::default()));
            self.bt.clear();
            self.bt_ready = false;
        }
        if let Some(service) = &self.bt_service {
            while let Ok(devices) = service.rx.try_recv() {
                self.bt = devices;
                self.bt_ready = true;
            }
        }
        let mail_on = self.app.module_on(app::MAIL_PAGE);
        if mail_on != self.mail.is_some() {
            self.mail = mail_on.then(daozai::mail::Service::start);
            self.mail_sig = None;
        }
        let cal_on = self.app.module_on(app::CALENDAR_PAGE);
        if cal_on != self.cal.is_some() {
            self.cal = cal_on.then(daozai::calendar::Service::start);
            self.cal_sig = None;
        }
        let tasks_on = self.app.task_calendar_active();
        if tasks_on != self.task_cal.is_some() {
            self.task_cal = tasks_on.then(daozai::calendar::Service::start);
            self.task_cal_sig = None;
        }
        let clipboard_on = self.app.clipboard_active();
        if clipboard_on != self.clipboard_watch.is_some() {
            let ctx = ctx.clone();
            self.clipboard_watch = if clipboard_on {
                daozai::clipboard::watch(self.app.clipboard.clone(), move || ctx.request_repaint())
            } else {
                None
            };
        }
    }

    fn poll_tray(&mut self) {
        let events = match &self.tray {
            Some(tray) => tray.poll(),
            None => return,
        };
        for event in events {
            match event {
                tray::Event::OpenSettings => self.app.open_settings(),
                tray::Event::OpenAbout => self.app.open_about(),
                tray::Event::OpenCalendar => self.app.open_calendar(None),
                tray::Event::TogglePet => {
                    self.app.set_pet(!self.app.settings.pet);
                    self.app.say(if self.app.settings.pet {
                        daozai::tr!("吉祥物已打开", "Mascot enabled")
                    } else {
                        daozai::tr!("吉祥物已关闭", "Mascot disabled")
                    });
                }
                tray::Event::ToggleMinimal => {
                    self.app.set_minimal(!self.app.settings.minimal);
                    self.app.say(if self.app.settings.minimal {
                        daozai::tr!("极简刘海已打开", "Minimal notch enabled")
                    } else {
                        daozai::tr!("极简刘海已关闭", "Minimal notch disabled")
                    });
                }
                tray::Event::SetAutostart(on) => self.set_autostart(on),
                tray::Event::Quit => {
                    self.app.save_window_before_exit();
                    std::process::exit(0);
                }
            }
        }
        let state = tray::State {
            pet: self.app.settings.pet,
            minimal: self.app.settings.minimal,
            autostart: self.autostart.0 == daozai::model::AutostartState::On,
        };
        if let Some(tray) = &self.tray {
            tray.sync(state);
        }
    }

    fn set_autostart(&mut self, on: bool) {
        use daozai::model::AutostartState;
        let result = tray::set_autostart(on);
        let status = tray::autostart_status();
        self.autostart = (status, PollClock::now());
        if let Err(error) = result {
            self.app.say(error);
            return;
        }
        let message = match (on, status) {
            (true, AutostartState::On) => daozai::tr!("已设为开机启动", "Launch at login enabled"),
            (false, AutostartState::Off) => daozai::tr!("已取消开机启动", "Launch at login disabled"),
            _ => daozai::tr!("无法确认开机启动状态", "Could not verify the launch-at-login status"),
        };
        self.app.say(message);
    }

    fn restart_app(&mut self) -> bool {
        if diagnostics::spawn_replacement() {
            self.app.save_window_before_exit();
            std::process::exit(0);
        }
        false
    }

    fn env(&mut self, ctx: &egui::Context, bounds: Option<daozai::display_layout::Bounds>, scale: f32, fullscreen_compact: bool) -> Env {
        if let Some((source, rx)) = &self.music_volume_rx {
            if let Ok(success) = rx.try_recv() {
                if !success && self.media.lock().is_ok_and(|media| media.source == *source) {
                    self.app.say(daozai::tr!("音乐应用音量暂不可调，请稍后重试", "Music app volume is unavailable. Try again shortly."));
                }
                self.music_volume_rx = None;
            }
        }
        let (clock, today, date) = local_now();
        let shown = self
            .app
            .settings
            .clock_zone()
            .map(|tz| daozai::clock_zone::ShownTime::new(daozai::clock_zone::now_in(tz)));
        // 电量变化很慢，每 5 秒读一次就够。
        if self.sys.2.ready(Duration::from_secs(5)) {
            let (b, c) = system::read_power();
            if self.app.settings.show_battery && self.sys.0.is_some() && self.sys.1 != c && self.app.settings.system_hud {
                self.app.alert(
                    if c { "电源已连接" } else { "已切换电池供电" },
                    b.map(|v| daozai::tr!("当前电量 {}%", "Battery {}%"; v))
                        .unwrap_or_else(|| daozai::tr!("桌面电源状态已更新", "Power status changed").to_string()),
                    5,
                    false,
                );
            }
            if self.app.settings.show_battery && b.is_some_and(|v| v <= 20) && !c && self.sys.0.is_some_and(|v| v > 20) {
                self.app.alert(
                    "电量偏低",
                    daozai::tr!("剩余 {}% · 请连接电源", "{}% left · Connect to power"; b.unwrap()),
                    5,
                    true,
                );
            }
            self.sys = (b, c, PollClock::now());
        }
        // 屏幕坐标（点）换算到 egui 的逻辑点：岛体窗口的逻辑点 = 点 / 岛体大小倍率。
        let origin = self
            .native
            .as_ref()
            .and_then(|w| w.origin())
            .map(|(x, y)| Pos2::new(x as f32, y as f32))
            .or_else(|| ctx.input(|i| i.viewport().outer_rect).map(|r| r.min))
            .unwrap_or(Pos2::new(self.win_x, 0.0));
        let point = window::cursor_position();
        let desktop_cursor = point.map(|(x, y)| (x.round() as i32, y.round() as i32));
        let cursor = point.map(|(x, y)| Pos2::new((x as f32 - origin.x) / scale, (y as f32 - origin.y) / scale));
        // 和定位共用实际选中的停靠区域，包含默认主屏、断屏回退和菜单栏偏移。
        let screen = bounds.map(|b| {
            egui::Rect::from_min_max(
                Pos2::new((b.left as f32 - origin.x) / scale, (b.top as f32 - origin.y) / scale),
                Pos2::new((b.right as f32 - origin.x) / scale, (b.bottom as f32 - origin.y) / scale),
            )
        });
        Env {
            t: self.t0.elapsed().as_secs_f64(),
            interaction_interval: self.interaction_interval,
            clock,
            today,
            date,
            shown,
            battery: self.sys.0,
            charging: self.sys.1,
            network: Some(self.system_state.network),
            cursor,
            desktop_cursor,
            primary_down: self.app.needs_drag_input().then(window::primary_button_down),
            cancel_position_drag: false,
            idle_seconds: system::idle_seconds(),
            screen_locked: self.locked,
            recording: false,
            fullscreen_compact,
            island_hotkey_pressed: false,
            browser_at_top: None,
            media: self.media.lock().map(|m| m.clone()).unwrap_or_default(),
            volume: self.system_state.volume,
            bt: self.bt.clone(),
            bt_ready: self.bt_ready,
            bt_error: self.bt_service.as_ref().and_then(daozai::bt::Service::error),
            receivers: self.receivers.clone(),
            screen,
            backdrop: None,
            glass_blur: false,
            opaque_surface: false,
        }
    }
}

impl eframe::App for Shell {
    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        if input.viewport_id != egui::ViewportId::ROOT { return; }
        if let Some(target) = &self.drop_target { target.input(input); }
        input.predicted_dt = self.interaction_interval.as_secs_f32();
        if !self.shelf_motion.is_empty() {
            input.events.splice(..0, self.shelf_motion.drain(..));
        }
        if self.app.page() == app::SHELF_PAGE {
            self.shelf_motion = drag::defer_motion_after_press(&mut input.events);
            if !self.shelf_motion.is_empty() { ctx.request_repaint(); }
        }
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.app.finish_install() {
            self.app.save_window_before_exit();
            std::process::exit(0);
        }
        daozai::resources::FRAMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let frame_start = Instant::now();
        if self.resource_at.ready(Duration::from_secs(30)) {
            let (count, bytes) = {
                let textures = ctx.tex_manager();
                let textures = textures.read();
                (textures.num_allocated(), textures.allocated().map(|(_, info)| info.bytes_used()).sum())
            };
            daozai::resources::TEXTURES.store(count, std::sync::atomic::Ordering::Relaxed);
            daozai::resources::TEXTURE_BYTES.store(bytes, std::sync::atomic::Ordering::Relaxed);
            daozai::resources::GALLEYS.store(ctx.fonts(|fonts| fonts.num_galleys_in_cache()), std::sync::atomic::Ordering::Relaxed);
            self.resource_at = PollClock::now();
        }

        let music_on = self.app.module_on(app::MUSIC_PAGE);
        let guarded = daozai::resources::GUARD.tripped();
        if music_on && guarded && !self.guard_notified {
            self.guard_notified = true;
            self.app.opts.fetch_lyrics = false;
            self.app.alert(
                "岛仔已暂停音乐功能",
                daozai::tr!(
                    "检测到资源占用异常，已暂停读取音乐信息和歌词。重启岛仔即可恢复；诊断记录在数据目录的 diagnostics 文件夹。",
                    "High resource usage detected. Restart Daozai to resume music and lyrics. Details are in the diagnostics folder."
                ),
                0,
                false,
            );
        }
        self.media_enabled.store(music_on && !guarded, std::sync::atomic::Ordering::Relaxed);
        self.media_enabled.set_browser_audio(self.app.settings.browser_audio);
        if !music_on {
            self.seek_rx = None;
            self.music_volume_rx = None;
            self.media_fast_until = None;
        }
        if self.media_fast_until.is_some_and(|until| Instant::now() >= until) {
            self.media_fast_until = None;
        }
        self.media_enabled.set_interval(if self.media_fast_until.is_some() {
            smtc::POLL_FAST
        } else {
            self.app.media_poll_interval()
        });

        // ---- 屏幕与定位 ----
        // 岛体大小只作用于主窗口：画布的逻辑尺寸不变，按倍率提高像素密度。
        let refresh = self.placement_at.ready(Duration::from_secs(1)) || self.app.displays.is_empty();
        if refresh {
            self.placement_at = PollClock::now();
            self.app.displays = window::connected();
        }
        let cursor_point = window::cursor_position().map(|(x, y)| (x.round() as i32, y.round() as i32));
        self.app.set_cursor_display(daozai::follow_display::display_at(&self.app.displays, cursor_point));
        let target_display_id = self.app.island_display_id().to_owned();
        if !refresh && self.placement_key.0 != target_display_id {
            self.placement_at = PollClock::now();
            self.app.displays = window::connected();
            self.app.set_cursor_display(daozai::follow_display::display_at(&self.app.displays, cursor_point));
        }
        let display = daozai::display_layout::selected(&self.app.displays, &target_display_id).cloned();
        let island_scale = display.as_ref().map_or_else(
            || self.app.settings.island_scale(),
            |d| self.app.island_scale_on(d, ctx.zoom_factor()),
        );
        eframe::set_root_viewport_scale(island_scale);
        let scale = island_scale * ctx.zoom_factor();
        let offset = self.app.placement_offset();
        let requested_width = self.app.requested_horizontal_width();
        let width_changed = (self.horizontal_width - requested_width).abs() > 0.5;
        if width_changed {
            self.horizontal_width = requested_width;
        }
        let placement_key = (
            target_display_id,
            (offset * 10000.0).round() as i32,
            self.app.settings.dock,
            self.app.settings.avoids_top_bar(),
        );
        if let Some(display) = &display {
            self.interaction_interval = display.interaction_interval();
        }
        let previous_fullscreen = self.fullscreen_probe.current();
        let fullscreen = self.fullscreen_probe.sample(display.as_ref());
        let fullscreen_compact = fullscreen.is_some_and(|f| {
            daozai::display_layout::Fullscreen { monitor: f.monitor, game: false }
                .compacts_island(&self.app.settings, display.as_ref().map(|d| d.bounds), self.app.dragging_position())
        });
        let bounds = display.map(|d| match fullscreen {
            Some(full) => full.dock_bounds(),
            None => d.dock_bounds(self.app.settings.dock, self.app.settings.avoids_top_bar()),
        });
        if !self.placed || refresh || width_changed || self.placement_scale != scale || self.placement_key != placement_key
            || fullscreen != previous_fullscreen
        {
            self.placement_scale = scale;
            self.placement_key = placement_key;
            let placed = match (&mut self.native, bounds) {
                (Some(native), Some(bounds)) => {
                    native.set_overlay_level(!self.app.settings.avoids_top_bar(), fullscreen);
                    native.place(bounds, offset, self.app.settings.dock, self.horizontal_width, scale)
                }
                _ => false,
            };
            if placed {
                if !self.placed {
                    diagnostics::startup("目标屏幕定位完成，已请求显示");
                    self.placed = true;
                }
            } else if self.t0.elapsed() >= Duration::from_secs(2) && !self.placed {
                // 屏幕枚举失败时也别让窗口一直藏着。
                self.placed = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            }
        }

        // ---- 系统状态 ----
        while let Ok(observation) = self.system_rx.try_recv() {
            let new = observation.system;
            if new.audio_endpoint != self.system_state.audio_endpoint {
                self.volume_quiet = PollClock::now();
            }
            if self.system_ready && self.app.settings.system_hud {
                for (title, body) in new.changes(&self.system_state) {
                    if title == "系统音量" && !self.volume_quiet.ready(Duration::from_millis(900)) {
                        continue;
                    }
                    self.app.alert(title, body, 5, false);
                }
            }
            self.system_state = new;
            self.system_ready = true;
        }
        if self.cursor_poll.ready(Duration::from_secs(2)) {
            self.cursor_poll = PollClock::now();
            self.locked = system::screen_locked();
        }

        if let Some((message, rx)) = &self.seek_rx {
            if let Some(success) = match rx.try_recv() {
                Ok(success) => Some(success),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(false),
                Err(_) => None,
            } {
                let message = *message;
                self.seek_rx = None;
                if !success {
                    self.app.say(message);
                }
            }
        }

        let env = self.env(ctx, bounds, scale, fullscreen_compact);
        self.reconcile_modules(ctx);

        // ---- 邮件 / 日程 / 额度 ----
        if let Some(mail) = &self.mail {
            let (mail_enabled, mail_interval) = (self.app.mail_active(), self.app.settings.mail_interval);
            if !self.mail_sig.as_ref().is_some_and(|known| (known.0, known.1) == (mail_enabled, mail_interval) && known.2.as_slice() == self.app.mail_accounts()) {
                let sig = (mail_enabled, mail_interval, self.app.mail_accounts().to_vec());
                let accounts: &[daozai::mail::Account] = if sig.0 { &sig.2 } else { &[] };
                mail.sync(accounts, sig.1);
                self.mail_sig = Some(sig);
            }
            while let Some(ev) = mail.try_recv() {
                self.app.mail_event(ev);
            }
        }
        if let Some(service) = &self.cal {
            let auto_sync = self.app.settings.calendar_auto_sync;
            let same = self.cal_sig.as_ref().is_some_and(|(known, known_sync)| *known_sync == auto_sync && self.app.calendar_configs_match(known));
            if !same {
                let cal = self.app.calendar_configs();
                service.configure(cal.clone(), auto_sync);
                self.cal_sig = Some((cal, auto_sync));
            }
            while let Some(ev) = service.try_recv() {
                self.app.calendar_event(ev);
            }
        }
        if let Some(service) = &self.task_cal {
            let auto_sync = self.app.settings.calendar_tasks_auto_sync;
            let dedicated = self.app.task_calendar_is_dedicated();
            let read_tasks = self.app.settings.calendar_read_tasks;
            let same = self.task_cal_sig.as_ref().is_some_and(|(known, auto, source)| {
                *auto == auto_sync && *source == dedicated && self.app.task_calendar_accounts().filter(|_| read_tasks).eq(known)
            });
            if !same {
                let configs: Vec<_> = self.app.task_calendar_accounts().filter(|_| read_tasks).cloned().collect();
                service.configure_tasks(configs.clone(), auto_sync, dedicated);
                self.task_cal_sig = Some((configs, auto_sync, dedicated));
            }
            while let Some(event) = service.try_recv() {
                self.app.task_calendar_event(event);
            }
        }
        let (active, config) = (self.app.quota_active(), self.app.quota_config());
        if !self.quota_sig.as_ref().is_some_and(|known| quota_sig_matches(known, active, config)) || self.quota_at.ready(Duration::from_secs(180)) {
            let sig = quota_sig(active, config);
            let accounts: Vec<_> = sig.1.iter().filter(|a| sig.0 && a.enabled).cloned().collect();
            if self.quota.refresh(accounts.clone()) {
                self.app.quota_pending(&accounts);
                self.quota_sig = Some(sig);
                self.quota_at = PollClock::now();
            }
        }
        while let Some(ev) = self.quota.try_recv(self.app.quota_config()) {
            self.app.quota_event(ev);
        }

        // ---- 绘制 ----
        let mut out = None;
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(Color32::TRANSPARENT))
            .show(ctx, |ui| {
                let width = self.horizontal_width;
                let size = if self.app.settings.dock.is_side() {
                    egui::vec2(daozai::side_dock::SIDE_W, daozai::side_dock::SIDE_H)
                } else {
                    egui::vec2(width, app::WIN_H)
                };
                let win = egui::Rect::from_min_size(ui.max_rect().min, size);
                out = Some(self.app.frame(ui, win, &env));
            });
        let Some(out) = out else { return };

        // 排障：每 5 秒记一次窗口几何与岛体状态，不依赖屏幕截图就能确认定位是否正确。
        if self.state_at.ready(Duration::from_secs(5)) || !self.placed {
            let origin = self.native.as_ref().and_then(|w| w.origin());
            let displays: Vec<String> = self.app.displays.iter().map(|d| format!("{}@({},{})-({},{})", d.id, d.bounds.left, d.bounds.top, d.bounds.right, d.bounds.bottom)).collect();
            let (page, open) = self.app.debug_state();
            daozai::resources::append_log(
                &daozai::model::config_dir().join("diagnostics"),
                "macos-state",
                &format!(
                    "窗口原点 {:?}｜岛体 {}x{}｜停靠 {:?}｜页面 {}｜展开 {}｜全屏 {}｜细线模式 {}｜锁屏 {}｜命中 {:?}｜穿透 {}｜菜单栏 {}｜窗口 {}｜拖出 {}｜屏幕 [{}]",
                    origin, self.horizontal_width, app::WIN_H, self.app.settings.dock, page, open,
                    fullscreen.is_some(), env.fullscreen_compact, self.locked, out.hit, self.native.as_ref().is_some_and(|w| w.is_passthrough()),
                    self.tray.is_some(), self.native.is_some(), self.drag.is_some(), displays.join(" ")
                ),
            );
            self.state_at = PollClock::now();
        }

        // ---- 命中区与穿透 ----
        // 岛体窗口本身不可激活，鼠标位置要每帧自己取；光标进入命中区时关掉穿透。
        let inside = !self.locked && env.cursor.is_some_and(|p| out.hit.contains(p) || out.notice_hit.is_some_and(|r| r.contains(p)));
        // 从岛内按下时保留原有捕获，避免文件接收视图拦截置物架拖出和岛体换边。
        let holding = self.drag.as_ref().is_some_and(drag::Monitor::holding);
        let area = out.file_drop_zone.filter(|_| !self.locked && !holding).map(|r| r.union(out.hit));
        let incoming = self.drop_target.as_mut().is_some_and(|target| target.update(area, scale, env.cursor));
        if let Some(native) = &mut self.native {
            let clickable = inside && (!out.click_through || out.notice_hit.is_some());
            let passthrough = self.locked || !(holding || incoming || clickable);
            native.set_passthrough(passthrough);
            native.set_key_capable(out.editing && out.expanded && !self.locked);
            if self.placed && !self.locked {
                native.ensure_visible();
            }
        }

        for cmd in out.cmds {
            match cmd {
                Cmd::Media(t) => {
                    if !self.app.module_on(app::MUSIC_PAGE) {
                        continue;
                    }
                    self.media_fast_until = Some(Instant::now() + Duration::from_secs(3));
                    self.media_enabled.set_interval(smtc::POLL_FAST);
                    let source = self.media.lock().map(|media| media.source.clone()).unwrap_or_default();
                    let message = daozai::tr!("播放器未完成跳转，请打开客户端后重试", "Could not seek. Open your music app and try again.");
                    if self.media_control.is_none() {
                        self.media_control = smtc::ControlWorker::start(ctx.clone());
                    }
                    match self.media_control.as_ref().ok_or(()).and_then(|worker| worker.submit(t, source)) {
                        Ok(Some(rx)) => self.seek_rx = Some((message, rx)),
                        Ok(None) => {}
                        Err(()) => self.app.say(daozai::tr!("播放器正在响应，请稍后重试", "The music app is busy. Try again shortly.")),
                    }
                }
                Cmd::MusicVolume(command, source) => {
                    if !self.app.module_on(app::MUSIC_PAGE) {
                        continue;
                    }
                    self.media_fast_until = Some(Instant::now() + Duration::from_secs(3));
                    self.media_enabled.set_interval(smtc::POLL_FAST);
                    if self.media_control.is_none() {
                        self.media_control = smtc::ControlWorker::start(ctx.clone());
                    }
                    match self.media_control.as_ref().ok_or(()).and_then(|worker| worker.submit(command, source.clone())) {
                        Ok(Some(rx)) => self.music_volume_rx = Some((source, rx)),
                        _ => self.app.say(daozai::tr!("音乐应用音量暂不可调，请稍后重试", "Music app volume is unavailable. Try again shortly.")),
                    }
                }
                Cmd::ViewMessenger(_) => {
                    self.app.say(daozai::tr!("当前版本暂不支持消息提醒", "Message reminders are unavailable in this version"));
                }
                Cmd::RestartApp => {
                    if !self.restart_app() {
                        self.app.say(daozai::tr!("无法重新启动岛仔，请从菜单栏退出后手动打开", "Could not restart Daozai. Quit from the menu bar and reopen it."));
                    }
                }
                Cmd::Open(p) => {
                    if let Err(e) = system::open_path(&p) {
                        self.app.say(e);
                    }
                }
                Cmd::OpenUrl(url) => {
                    if let Some(url) = daozai::mail::web_url(&url) {
                        if system::open_path(std::path::Path::new(&url)).is_err() {
                            self.app.say(daozai::tr!("无法打开默认浏览器", "Could not open the browser."));
                        }
                    }
                }
                Cmd::CalendarImport => match dialog::pick_files(true) {
                    Ok(files) if !files.is_empty() => {
                        let read: Vec<(String, String)> = files
                            .iter()
                            .map(|path| {
                                let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                                let text = std::fs::read(path)
                                    .ok()
                                    .filter(|raw| raw.len() <= 20 * 1024 * 1024)
                                    .map(|raw| String::from_utf8_lossy(&raw).into_owned())
                                    .unwrap_or_default();
                                (name, text)
                            })
                            .collect();
                        let note = self.app.import_ics(&read);
                        self.app.say(note);
                    }
                    Ok(_) => {}
                    Err(e) => self.app.say(daozai::tr!("无法选择文件：{}", "Could not select files: {}"; e)),
                },
                Cmd::AddFiles => match dialog::pick_files(true) {
                    Ok(files) if !files.is_empty() => {
                        self.app.on_drop(files);
                        self.app.show_page(3);
                    }
                    Ok(_) => {}
                    Err(e) => self.app.say(daozai::tr!("无法选择文件：{}", "Could not select files: {}"; e)),
                },
                Cmd::DragFiles(_) | Cmd::DragText(_) => {
                    let result = match (&self.drag, cmd) {
                        (Some(monitor), Cmd::DragFiles(paths)) => monitor.drag_files(&paths),
                        (Some(monitor), Cmd::DragText(text)) => monitor.drag_text(&text),
                        _ => Err(daozai::tr!("原生拖拽不可用", "Native drag is unavailable").into()),
                    };
                    if let Err(error) = result {
                        self.app.say(daozai::tr!("无法拖出：{}", "Could not drag out: {}"; error));
                    }
                    // 原生会话通常会消费 mouseUp，指针与控件的拖动状态需要一起清理。
                    ctx.stop_dragging();
                    ctx.input_mut(|i| i.pointer = Default::default());
                }
                Cmd::DisconnectNotifications => {
                    self.app.settings.read_notifications = false;
                    self.app.settings.save();
                    self.app.listener_status = daozai::tr!("已断开，不再读取通知", "Disconnected from notifications").into();
                }
                Cmd::Reveal(p) => {
                    if let Err(error) = system::reveal(&p) {
                        self.app.say(error);
                    }
                }
                Cmd::QuotaChooseFile => match dialog::pick_files(false) {
                    Ok(files) => {
                        if let Some(path) = files.into_iter().next() {
                            self.app.quota_set_source(path);
                        }
                    }
                    Err(_) => self.app.say(daozai::tr!("无法选择登录文件", "Could not select the sign-in file")),
                },
                Cmd::QuotaRefresh => {
                    if self.quota_at.ready(Duration::from_secs(15)) {
                        let (active, config) = (self.app.quota_active(), self.app.quota_config());
                        let accounts: Vec<_> = config.accounts.iter().filter(|a| active && a.enabled).cloned().collect();
                        if self.quota.refresh(accounts.clone()) {
                            self.app.quota_pending(&accounts);
                            self.quota_at = PollClock::now();
                        }
                    } else {
                        self.app.say(daozai::tr!("请稍后再刷新", "Try refreshing again shortly"));
                    }
                }
                Cmd::QuotaVerified => {
                    // 刚从余额接口获得了实时快照，无需再次请求所有账号。
                    self.quota_sig = Some(quota_sig(self.app.quota_active(), self.app.quota_config()));
                    self.quota_at = PollClock::now();
                }
                Cmd::QuotaConnected => {
                    self.quota_sig = None;
                }
                Cmd::SetAutostart(on) => self.set_autostart(on),
                Cmd::SetVolume(v) => {
                    system::set_volume(v);
                    self.volume_quiet = PollClock::now();
                }
                Cmd::ToggleMute => {
                    system::toggle_mute();
                    self.volume_quiet = PollClock::now();
                }
                Cmd::CopyCode(text) => {
                    if !daozai::clipboard::copy_code(&text) {
                        self.app.say(daozai::tr!("复制失败，请重试", "Couldn't copy. Try again."));
                    }
                }
                Cmd::Copy(text) => {
                    ctx.copy_text(text);
                    self.app.say(daozai::tr!("已复制", "Copied"));
                }
                Cmd::Notify(title, body, sound) => {
                    if sound != app::NotificationSound::Silent {
                        system::play_sound("Glass");
                    }
                    if self.app.settings.system_notify {
                        dialog::notify(App::notification_title(&title), App::notification_body(&title, &body).as_ref());
                    }
                }
                Cmd::PlayReminderSound => system::play_sound("Glass"),
                Cmd::RequestNotifications | Cmd::RequestQqNotifications => {
                    self.app.listener_status = daozai::tr!("当前版本暂不支持消息提醒", "Message reminders are unavailable in this version").into();
                }
                Cmd::MailSync => {
                    if let Some(mail) = &self.mail {
                        let enabled = self.app.mail_active();
                        let accounts = if enabled { self.app.mail_accounts().to_vec() } else { Vec::new() };
                        mail.sync(&accounts, self.app.settings.mail_interval);
                        self.mail_sig = Some((enabled, self.app.settings.mail_interval, self.app.mail_accounts().to_vec()));
                    }
                }
                Cmd::MailTest(account, password) => match &self.mail {
                    Some(mail) => mail.test(account, password),
                    None => self.app.say(module_off()),
                },
                Cmd::MailManage(request) => match &self.mail {
                    Some(mail) => mail.manage(request),
                    None => self.app.say(module_off()),
                },
                Cmd::CalendarTest(cfg, password) => match &self.cal {
                    Some(cal) => cal.test(cfg, password),
                    None => self.app.say(module_off()),
                },
                Cmd::CalendarSync => {
                    if let Some(cal) = &self.cal {
                        cal.sync_now();
                    }
                }
                Cmd::TaskCalendarTest(id, cfg, password) => match &self.task_cal {
                    Some(cal) => cal.test_tasks(id, cfg, password),
                    None => self.app.say(module_off()),
                },
                Cmd::TaskCalendarSync => {
                    if let Some(cal) = &self.task_cal {
                        cal.sync_now();
                    }
                }
                Cmd::CalendarMonth(month) => {
                    if let Some(cal) = &self.cal {
                        cal.view_month(month);
                    }
                }
                Cmd::CalendarForget => {
                    if let Err(error) = daozai::calendar::forget_config() {
                        self.app.say(&error);
                        continue;
                    }
                    if let Some(old) = self.app.forget_calendar() {
                        daozai::calendar::secrets::delete(&old);
                    }
                    if let Some(cal) = &self.cal {
                        let configs = self.app.calendar_configs();
                        let auto_sync = self.app.settings.calendar_auto_sync;
                        cal.configure(configs.clone(), auto_sync);
                        self.cal_sig = Some((configs, auto_sync));
                    }
                }
                Cmd::Focus => {
                    if let Some(native) = &self.native {
                        native.focus();
                    }
                }
            }
        }

        // ---- 菜单栏与设置窗口 ----
        self.poll_tray();
        if self.app.settings_open {
            if self.autostart.1.ready(Duration::from_secs(1)) {
                self.autostart = (tray::autostart_status(), PollClock::now());
            }
            ctx.request_repaint_after(Duration::from_secs(1));
        } else {
            self.autostart.1 = PollClock::default();
        }
        let autostart = self.autostart.0;
        self.app.settings_ui(ctx, autostart);
        self.app.mail_reader_ui(ctx);

        // 细线允许点击穿透，必须继续轮询全局鼠标。悬停展开后仍需及时感知全屏切换。
        let repaint_after = if self.locked {
            Duration::from_secs(1)
        } else if !inside || out.click_through {
            out.repaint_after.min(Duration::from_millis(50))
        } else {
            out.repaint_after.min(Duration::from_millis(200))
        };
        let predicted = ctx.input(|i| Duration::from_secs_f32(i.predicted_dt));
        ctx.request_repaint_after(repaint_after.saturating_add(predicted));

        let elapsed = frame_start.elapsed();
        if elapsed >= Duration::from_millis(60) {
            let (page, open) = self.app.debug_state();
            daozai::resources::append_log(
                &daozai::model::config_dir().join("diagnostics"),
                "frames",
                &format!(
                    "帧 {:.0} ms｜页面 {}｜展开 {}",
                    elapsed.as_secs_f64() * 1000.0,
                    page,
                    open
                ),
            );
        }
    }
}


enum Instance {
    Primary(std::fs::File),
    Existing(Option<libc::pid_t>),
}

/// 旧版只写 PID。系统可能已把该号码分给其他程序，此时允许接管。
fn legacy_instance(pid: libc::pid_t) -> bool {
    if pid <= 0 || pid == std::process::id() as libc::pid_t { return false; }
    let mut name = [0_u8; 64];
    // SAFETY: 缓冲区可写，长度按字节传入；只读取指定进程的名称。
    let len = unsafe { libc::proc_name(pid, name.as_mut_ptr().cast(), name.len() as u32) };
    len > 0 && name.split(|&byte| byte == 0).next() == Some(b"daozai".as_slice())
}

/// 同一目录只允许一个进程写入。始终锁住同一个文件，退出时由系统释放锁。
fn single_instance(directory: &std::path::Path) -> std::io::Result<Instance> {
    use std::fs::{OpenOptions, TryLockError};
    use std::io::{Read, Seek, Write};
    use std::os::unix::fs::OpenOptionsExt;

    std::fs::create_dir_all(directory)?;
    let mut file = OpenOptions::new()
        .read(true).write(true).create(true).truncate(false)
        .custom_flags(libc::O_NOFOLLOW).open(directory.join("daozai.lock"))?;
    let acquired = match file.try_lock() {
        Ok(()) => true,
        Err(TryLockError::WouldBlock) => false,
        Err(TryLockError::Error(error)) => return Err(error),
    };
    let mut content = Vec::new();
    (&file).take(32).read_to_end(&mut content)?;
    let pid = std::str::from_utf8(&content).ok()
        .and_then(|s| s.trim().parse::<libc::pid_t>().ok()).filter(|&p| p > 0);
    if !acquired || pid.is_some_and(legacy_instance) {
        return Ok(Instance::Existing(pid));
    }
    file.rewind()?;
    file.set_len(0)?;
    write!(file, "{}", std::process::id())?;
    Ok(Instance::Primary(file))
}

#[cfg(test)]
#[test]
fn instance_lock_is_exclusive_and_recovers_stale_pids() {
    let directory = std::env::temp_dir().join(format!("daozai-instance-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("daozai.lock");
    // 锁文件可能记录了已被系统重新分配给其他程序的 PID。
    let mut other = std::process::Command::new("/bin/sleep").arg("0.2").spawn().unwrap();
    std::fs::write(&path, other.id().to_string()).unwrap();
    let Instance::Primary(lock) = single_instance(&directory).unwrap() else { panic!("未接管旧锁") };
    assert_eq!(std::fs::read_to_string(&path).unwrap(), std::process::id().to_string());
    assert!(matches!(single_instance(&directory).unwrap(), Instance::Existing(Some(pid)) if pid == std::process::id() as libc::pid_t));
    drop(lock);
    assert!(matches!(single_instance(&directory).unwrap(), Instance::Primary(_)));
    other.wait().unwrap();
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(directory).unwrap();
}

/// 本地时间：`HH:MM:SS`、`YYYY-MM-DD`、顶栏日期。
fn local_now() -> (String, String, String) {
    use chrono::{Datelike, Local, Timelike};
    let now = Local::now();
    let weekday = ["周日", "周一", "周二", "周三", "周四", "周五", "周六"][now.weekday().num_days_from_sunday() as usize];
    let date = if daozai::locale::is_english() {
        let days = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
        let months = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
        format!("{}, {} {}", days[now.weekday().num_days_from_sunday() as usize], months[now.month0() as usize], now.day())
    } else {
        format!("{}月{}日 {}", now.month(), now.day(), weekday)
    };
    (
        format!("{:02}:{:02}:{:02}", now.hour(), now.minute(), now.second()),
        format!("{:04}-{:02}-{:02}", now.year(), now.month(), now.day()),
        date,
    )
}

/// 启动岛仔。
pub fn run() -> eframe::Result<()> {
    diagnostics::wait_for_previous_instance();
    // 文件句柄必须保留到事件循环退出。锁文件仍只写十进制 PID，兼容旧版。
    let _instance = match single_instance(&daozai::model::config_dir())
        .map_err(|error| eframe::Error::AppCreation(Box::new(error)))?
    {
        Instance::Primary(lock) => lock,
        Instance::Existing(pid) => {
            if let Some(pid) = pid { window::activate_existing(pid); }
            return Ok(());
        }
    };
    diagnostics::startup("初始化图形窗口");
    let viewport = egui::ViewportBuilder::default()
        .with_title("岛仔")
        .with_icon(daozai::theme::app_icon())
        .with_inner_size([app::CANVAS_W, app::WIN_H])
        .with_decorations(false)
        .with_transparent(true)
        .with_active(false)
        .with_resizable(false)
        .with_taskbar(false)
        .with_always_on_top()
        .with_visible(false);
    let opts = eframe::NativeOptions { viewport, vsync: true, ..Default::default() };
    eframe::run_native("岛仔", opts, Box::new(|cc| Ok(Box::new(Shell::new(cc)))))
}

#[cfg(test)]
mod quota_sig_tests {
    use super::*;
    use daozai::quota::{Account,Config};

    fn account(id:&str)->Account{
        Account{id:id.into(),provider:daozai::quota::Provider::Claude,alias:"工作".into(),source:"a.json".into(),slot:None,enabled:true,pinned:false}
    }

    #[test]
    fn matching_without_copy_agrees_with_the_copied_signature(){
        let mut config=Config::default();
        config.accounts=vec![account("a"),account("b")];
        let known=quota_sig(true,&config);
        assert!(quota_sig_matches(&known,true,&config));
        let mut display_only=config.clone();display_only.accounts[0].alias="改名".into();display_only.accounts[1].pinned=true;
        assert!(quota_sig_matches(&known,true,&display_only),"改别名、置顶不应重新查询");
        assert_eq!(quota_sig(true,&display_only),known);
        let changes:[fn(&mut Config);6]=[
            |c|c.enabled=false,
            |c|c.accounts[1].enabled=false,
            |c|c.accounts[0].source="b.json".into(),
            |c|c.accounts[0].slot=Some("org".into()),
            |c|{c.accounts.pop();},
            |c|c.accounts.swap(0,1),
        ];
        for change in changes {
            let mut changed=config.clone();change(&mut changed);
            assert!(!quota_sig_matches(&known,changed.enabled,&changed));
            assert_ne!(quota_sig(changed.enabled,&changed),known,"两种判断必须一致");
        }
        assert!(!quota_sig_matches(&known,false,&config),"关闭 AI 额度模块后应停止查询");
    }
}
