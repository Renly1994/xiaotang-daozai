//! 音乐页空闲时，分页显示本机识别到的播放器和手动添加的应用。
use crate::app::Cmd;
use crate::model::Settings;
use crate::paint::{self, Card, H};
use crate::theme::{self, W};
use eframe::egui::{self, Color32, Rect, Vec2};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::Instant;

const PAGE_SIZE: usize = 8;

pub(crate) const PLAYERS: [&str; 8] = [
    "网易云音乐", "QQ音乐", "汽水音乐", "酷狗音乐", "酷我音乐", "波点音乐", "Apple Music", "Spotify",
];

#[derive(Clone, Debug)]
pub(crate) struct Candidate {
    pub path: String,
    pub name: String,
    pub title: String,
}

pub(crate) fn same_app(a: &str, b: &str) -> bool {
    a.trim_end_matches('/').eq_ignore_ascii_case(b.trim_end_matches('/'))
}

pub(crate) fn contains_app(apps: &[(String, String)], path: &str) -> bool {
    apps.iter().any(|(saved, _)| same_app(saved, path))
}

fn player_index(id: &str) -> Option<usize> {
    let trimmed = id.trim_end_matches(['\\', '/']);
    let name = trimmed.rsplit(['\\', '/']).next()?.to_lowercase();
    let stem = name.strip_suffix(".app").unwrap_or(&name);
    Some(match stem {
        "neteasemusic" | "网易云音乐" | "cloudmusic" | "com.netease.163music" => 0,
        "qqmusic" | "qq音乐" | "tencent.qqmusic" | "com.tencent.qqmusicmac" => 1,
        "sodamusic" | "汽水音乐" | "com.soda.music" => 2,
        "kugoumusic" | "kugou" | "酷狗音乐" | "com.kugou.mac.music" => 3,
        "kuwomusic" | "kwmusic" | "酷我音乐" => 4,
        "bodianmusic" | "bodian" | "波点音乐" => 5,
        "music" | "apple music" | "applemusic" | "com.apple.music" => 6,
        "spotify" | "spotifymusic" | "com.spotify.client" => 7,
        _ => return None,
    })
}

struct Player {
    index: usize,
    target: PathBuf,
    icon: Option<egui::TextureHandle>,
}

#[derive(Default)]
pub(crate) struct Launcher {
    players: Vec<Player>,
    page: usize,
    icons: crate::icons::Cache,
    pending: Option<mpsc::Receiver<Vec<Player>>>,
    scanned: Option<Instant>,
}

fn app_roots() -> Vec<PathBuf> {
    let mut roots = vec![
        PathBuf::from("/Applications"),
        PathBuf::from("/System/Applications"),
    ];
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        roots.push(home.join("Applications"));
    }
    roots
}

fn discover(ctx: &egui::Context) -> Vec<Player> {
    let mut players: Vec<Player> = Vec::new();
    for root in app_roots() {
        let Ok(entries) = std::fs::read_dir(&root) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("app")) {
                continue;
            }
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else { continue };
            let Some(index) = player_index(name) else { continue };
            if players.iter().any(|p| p.index == index) {
                continue;
            }
            let icon = crate::icons::app_icon(&path).map(|image| {
                ctx.load_texture(PLAYERS[index], image, egui::TextureOptions::LINEAR)
            });
            players.push(Player { index, target: path, icon });
        }
    }
    players.sort_by_key(|p| p.index);
    players
}

fn executable(path: &Path) -> bool {
    path.is_absolute()
        && path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("app") || ext.eq_ignore_ascii_case("exe"))
}

fn exists_app(path: &Path) -> bool {
    if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("app")) {
        path.is_dir()
    } else {
        path.is_file()
    }
}

pub(crate) fn saved_apps(json: &str) -> Vec<(String, String)> {
    let mut saved = Vec::new();
    for (path, name) in serde_json::from_str::<Vec<(String, String)>>(json).unwrap_or_default() {
        if executable(Path::new(&path)) && !name.trim().is_empty() && !contains_app(&saved, &path) {
            saved.push((path, name));
        }
    }
    saved
}

fn from_app_path(path: PathBuf) -> Result<Candidate, &'static str> {
    if !executable(&path) || !exists_app(&path) {
        return Err(crate::tr!(
            "请选择本机已安装的 .app 应用程序。",
            "Select an installed .app application."
        ));
    }
    let name = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let target = path.to_string_lossy().into_owned();
    Ok(Candidate { path: target.clone(), title: target, name })
}

pub(crate) fn browse() -> Result<Option<Candidate>, &'static str> {
    #[cfg(target_os = "macos")]
    {
        return crate::macos::dialog::pick_app()
            .map_err(|_| crate::tr!("无法打开文件选择窗口", "Could not open the file picker"))?
            .map(from_app_path)
            .transpose();
    }
    #[cfg(not(target_os = "macos"))]
    Err("仅支持 macOS")
}

fn list_candidates() -> Result<Vec<Candidate>, String> {
    let mut list = Vec::new();
    for root in [PathBuf::from("/Applications"), std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default().join("Applications")] {
        let Ok(entries) = std::fs::read_dir(&root) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("app")) || !path.is_dir() {
                continue;
            }
            let name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            if name.is_empty() || name == "岛仔" || name.eq_ignore_ascii_case("Daozai") {
                continue;
            }
            let full = path.to_string_lossy().into_owned();
            if !list.iter().any(|c: &Candidate| same_app(&c.path, &full)) {
                list.push(Candidate { path: full.clone(), name, title: full });
            }
        }
    }
    list.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    Ok(list)
}

#[derive(Default)]
pub(crate) struct Picker {
    pub(crate) open: bool,
    pub(crate) entries: Vec<Candidate>,
    query: String,
    selected: Option<String>,
    rx: Option<Receiver<Result<Vec<Candidate>, String>>>,
    error: String,
    icons: crate::icons::Cache,
}

impl Picker {
    pub(crate) fn show(&mut self, ctx: &egui::Context) {
        self.open = true;
        self.query.clear();
        self.entries.clear();
        if !cfg!(test) {
            self.refresh(ctx);
        }
    }

    fn refresh(&mut self, ctx: &egui::Context) {
        if self.rx.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        self.error.clear();
        self.selected = None;
        let ctx = ctx.clone();
        let _ = std::thread::spawn(move || {
            let _ = tx.send(list_candidates());
            ctx.request_repaint();
        });
    }

    fn icon(&mut self, ui: &egui::Ui, rect: Rect, path: &str, name: &str) {
        if let Some(texture) = self.icons.get(ui.ctx(), Path::new(path)).and_then(|p| p.image) {
            ui.painter().image(
                texture.id(),
                rect,
                Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        } else {
            ui.painter().rect_filled(rect, 7.0, ui.visuals().widgets.inactive.bg_fill);
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                name.chars().next().unwrap_or('♪'),
                crate::theme::font(17.0, W::Semibold),
                ui.visuals().text_color(),
            );
        }
    }

    pub(crate) fn dialog_for(&mut self, ctx: &egui::Context, settings: &mut Settings, launcher: &mut Launcher) {
        if !self.open {
            return;
        }
        let mut chosen = None;
        let mut do_browse = false;
        if let Some(rx) = &self.rx {
            match rx.try_recv() {
                Ok(result) => {
                    self.rx = None;
                    match result {
                        Ok(entries) => self.entries = entries,
                        Err(error) => self.error = error,
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.rx = None;
                    self.error = crate::tr!("无法读取应用列表，请刷新重试", "Could not read the app list. Refresh to try again.").into();
                }
                _ => {}
            }
        }
        let mut close = false;
        let response = egui::Modal::new(egui::Id::new("music-picker"))
            .frame(crate::extras::settings_modal_frame(ctx))
            .backdrop_color(Color32::from_black_alpha(110))
            .show(ctx, |ui| {
                ui.visuals_mut().override_text_color = Some(crate::settings_theme::color(
                    ctx,
                    Color32::from_gray(235),
                    Color32::from_gray(30),
                ));
                ui.set_width(410.0);
                if crate::extras::settings_modal_title(ui, crate::tr!("添加音乐应用", "Add a music app")) {
                    close = true;
                }
                crate::extras::settings_hint(
                    ui,
                    crate::tr!(
                        "从「应用程序」选择本机播放器，或点「浏览本机」指定任意位置的 .app 应用包。岛仔会自动读取名称和图标。",
                        "Select an installed player, or click Browse to choose any .app bundle. The name and icon are read automatically."
                    ),
                );
                ui.add_space(12.0);
                ui.add(
                    egui::TextEdit::singleline(&mut self.query)
                        .hint_text(crate::tr!("搜索应用名称或路径", "Search app name or path"))
                        .desired_width(f32::INFINITY),
                );
                ui.add_space(8.0);
                if !self.error.is_empty() {
                    ui.colored_label(ui.visuals().error_fg_color, &self.error);
                }
                if self.rx.is_some() {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(crate::tr!("正在读取应用…", "Loading apps…"));
                    });
                }
                let query = self.query.trim().to_lowercase();
                let entries: Vec<_> = self
                    .entries
                    .iter()
                    .filter(|a| a.name.to_lowercase().contains(&query) || a.title.to_lowercase().contains(&query))
                    .cloned()
                    .collect();
                let reserve = 295.0 + if self.error.is_empty() { 0.0 } else { 35.0 };
                egui::ScrollArea::vertical()
                    .id_salt("music-apps")
                    .max_height((ctx.screen_rect().height() - reserve).clamp(85.0, 285.0))
                    .show(ui, |ui| {
                        if entries.is_empty() && self.rx.is_none() {
                            ui.label(crate::tr!("未找到匹配的应用，可点下方「浏览本机」手动选择。", "No matches. Click Browse below to select an app."));
                        }
                        for app in &entries {
                            let reason = launcher.reason(settings, &app.path);
                            let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 58.0), egui::Sense::click());
                            if self.selected.as_ref().is_some_and(|p| same_app(p, &app.path)) {
                                ui.painter().rect_filled(rect, 7.0, ui.visuals().selection.bg_fill);
                            } else if reason.is_none() && response.hovered() {
                                ui.painter().rect_filled(rect, 7.0, ui.visuals().widgets.hovered.bg_fill);
                            }
                            self.icon(ui, Rect::from_min_size(rect.min + egui::vec2(8.0, 13.0), Vec2::splat(32.0)), &app.path, &app.name);
                            let c = crate::paint::Card::new(ui, rect.min, rect);
                            let ink = if reason.is_some() { ui.visuals().weak_text_color() } else { ui.visuals().text_color() };
                            let width = (rect.width() - 56.0 - if reason.is_some() { 112.0 } else { 0.0 }).max(40.0);
                            c.centered_text(50.0, 19.0, &c.fit(&app.name, 13.0, W::Regular, width), 13.0, W::Regular, ink, H::Left);
                            c.centered_text(50.0, 39.0, &c.fit(&app.title, 11.0, W::Regular, width), 11.0, W::Regular, ui.visuals().weak_text_color(), H::Left);
                            if let Some(reason) = reason {
                                c.centered_text(rect.width() - 8.0, 29.0, reason, 10.5, W::Regular, ui.visuals().weak_text_color(), H::Right);
                            }
                            if response.clicked() && reason.is_none() {
                                self.selected = Some(app.path.clone());
                                self.error.clear();
                            }
                            response.on_hover_text(format!("{}\n{}", app.name, app.path));
                        }
                    });
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.add_enabled(self.rx.is_none(), egui::Button::new(crate::tr!("浏览本机…", "Browse…"))).clicked() {
                        do_browse = true;
                    }
                    if ui.add_enabled(self.rx.is_none(), egui::Button::new(crate::tr!("刷新列表", "Refresh"))).clicked() {
                        self.refresh(ctx);
                    }
                });
                ui.add_space(12.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let selected = entries.iter().find(|a| self.selected.as_ref().is_some_and(|p| same_app(p, &a.path)) && launcher.reason(settings, &a.path).is_none());
                    if ui.add_enabled(selected.is_some(), egui::Button::new(crate::tr!("添加", "Add")).min_size(egui::vec2(72.0, 30.0))).clicked() {
                        chosen = selected.cloned();
                    }
                    if ui.add_sized([72.0, 30.0], egui::Button::new(crate::tr!("取消", "Cancel"))).clicked() {
                        close = true;
                    }
                });
            });
        if do_browse {
            match browse() {
                Ok(Some(app)) => {
                    self.query = app.name.clone();
                    self.selected = Some(app.path.clone());
                    self.error = launcher.reason(settings, &app.path).unwrap_or_default().into();
                    self.entries.retain(|old| !same_app(&old.path, &app.path));
                    self.entries.insert(0, app);
                }
                Ok(None) => {}
                Err(error) => self.error = error.into(),
            }
        }
        if let Some(app) = chosen {
            match launcher.add(settings, app) {
                Ok(()) => {
                    settings.save();
                    close = true;
                }
                Err(error) => self.error = error.into(),
            }
        }
        if close || response.should_close() {
            self.open = false;
            self.rx = None;
            self.error.clear();
        }
    }
}

impl Launcher {
    fn update(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(players) => self.players = players,
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => {}
            }
            self.pending = None;
        }
        if self.scanned.is_some_and(|t| t.elapsed().as_secs() < 300) {
            return;
        }
        self.scanned = Some(Instant::now());
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        self.pending = Some(rx);
        let _ = std::thread::Builder::new().name("music-apps".into()).spawn(move || {
            let _ = tx.send(discover(&ctx));
            ctx.request_repaint();
        });
    }

    fn detected(&self, path: &str) -> bool {
        player_index(path).is_some_and(|index| self.players.iter().any(|player| player.index == index))
    }

    pub(crate) fn reason(&self, settings: &Settings, path: &str) -> Option<&'static str> {
        if self.detected(path) {
            Some(crate::tr!("已自动识别", "Detected"))
        } else if contains_app(&settings.music_apps, path) {
            Some(crate::tr!("已添加", "Added"))
        } else {
            None
        }
    }

    pub(crate) fn add(&mut self, settings: &mut Settings, app: Candidate) -> Result<(), &'static str> {
        if let Some(reason) = self.reason(settings, &app.path) {
            return Err(reason);
        }
        let path = Path::new(&app.path);
        if !executable(path) || !exists_app(path) {
            return Err(crate::tr!(
                "找不到播放器，请重新选择本机已安装的 .app 应用程序。",
                "Player not found. Select an installed .app application."
            ));
        }
        self.icons.remove(path);
        settings.music_apps.push((app.path, app.name));
        self.page = usize::MAX;
        Ok(())
    }

    pub(crate) fn settings(&mut self, ui: &mut egui::Ui, settings: &mut Settings, picker: &mut Picker) {
        use crate::extras::{settings_card, settings_control_row_right, settings_hint, settings_label};
        if !cfg!(test) {
            self.update(ui.ctx());
        }
        settings_label(ui, crate::tr!("音乐应用快捷入口", "Music shortcuts"));
        settings_card(ui, |ui| {
            settings_control_row_right(ui, crate::tr!("手动添加", "Custom apps"), |ui| {
                if ui.button(crate::tr!("＋ 添加音乐应用", "+ Add music app")).clicked() {
                    picker.show(ui.ctx());
                }
            });
            settings_hint(
                ui,
                crate::tr!(
                    "没有歌曲时，音乐页先显示自动识别的播放器，再按添加顺序显示下列应用。每页最多 8 款，点标题旁的箭头翻页。",
                    "When no track is active, detected players appear first, followed by your apps in the order added. Use the arrows beside the title to browse eight per page."
                ),
            );
            settings_hint(
                ui,
                crate::tr!(
                    "点击入口会打开播放器。是否自动播放由播放器设置决定。",
                    "Shortcuts open the player. Autoplay depends on the player’s settings."
                ),
            );
            let mut remove = None;
            for (i, (path, name)) in settings.music_apps.iter().enumerate() {
                ui.separator();
                ui.horizontal(|ui| {
                    let (rect, _) = ui.allocate_exact_size(egui::Vec2::splat(24.0), egui::Sense::hover());
                    if let Some(icon) = self.icons.get(ui.ctx(), Path::new(path)).and_then(|p| p.image) {
                        ui.painter().image(
                            icon.id(),
                            rect,
                            egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.)),
                            Color32::WHITE,
                        );
                    }
                    ui.add_sized([ui.available_width() - 68.0, 24.0], egui::Label::new(name).truncate())
                        .on_hover_text(path);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button(crate::tr!("移除", "Remove")).clicked() {
                            remove = Some(i);
                        }
                    });
                });
            }
            if let Some(i) = remove {
                let (path, _) = settings.music_apps.remove(i);
                self.icons.remove(Path::new(&path));
            }
        });
    }

    pub(crate) fn draw(&mut self, c: &Card, settings: &Settings, cmds: &mut Vec<Cmd>) -> bool {
        if c.live && !cfg!(test) {
            self.update(c.ui.ctx());
        }
        let custom: Vec<_> = settings.music_apps.iter().filter(|(path, _)| !self.detected(path)).collect();
        let total = self.players.len() + custom.len();
        let pages = total.div_ceil(PAGE_SIZE).max(1);
        self.page = self.page.min(pages - 1);
        let center = crate::app::PW / 2.0;
        let title = if total == 0 {
            crate::tr!("暂无音乐", "No music playing")
        } else {
            crate::tr!("打开音乐应用", "Open a music app")
        };
        let left = center - (c.text_w(title, 14.0, W::Bold) + 22.0) / 2.0;
        let pink = Color32::from_rgb(255, 125, 160);
        paint::note(c, left + 7.0, 47.0, 15.0, pink);
        c.text(left + 22.0, 52.0, title, 14.0, W::Bold, theme::WHITE, H::Left);
        if pages > 1 {
            for (id, x, dir, enabled) in [
                ("music-prev-page", 308., -1., self.page > 0),
                ("music-next-page", 367., 1., self.page + 1 < pages),
            ] {
                if enabled {
                    let r = c.hit(x - 11., 35., 22., 24., id).on_hover_cursor(egui::CursorIcon::PointingHand);
                    let (hover, press) = c.hover_t(&r);
                    paint::chevron(c, x, 47., dir, hover, press);
                    if r.clicked() {
                        self.page = self.page.saturating_add_signed(dir as isize);
                    }
                } else {
                    paint::chevron(&c.faded(0.35), x, 47., dir, 0., 0.);
                }
            }
            c.text(337.5, 51., &format!("{}/{}", self.page + 1, pages), 10.5, W::Semibold, theme::GRAY, H::Center);
        }
        let start = self.page * PAGE_SIZE;
        let count = (total - start).min(PAGE_SIZE);
        let step = (344.0 / (count + 1) as f32).min(if count == 0 { 112.0 } else { 80.0 });
        let mut add = false;
        for i in 0..=count {
            let x = center + (i as f32 - count as f32 / 2.0) * step;
            let w = step - 2.0;
            let index = start + i;
            let r = if i == count {
                c.hit(x - w / 2., 62., w, 65., "music-add")
            } else if let Some(player) = self.players.get(index) {
                c.hit(x - w / 2., 62., w, 65., ("music-app", player.index))
            } else {
                c.hit(x - w / 2., 62., w, 65., ("music-custom", &custom[index - self.players.len()].0))
            };
            let r = r.on_hover_cursor(egui::CursorIcon::PointingHand);
            let (hover, press) = c.hover_t(&r);
            let card = c.scaled(x, 94.5, 1.0 - 0.07 * press);
            if hover > 0.0 || r.has_focus() {
                card.faded(if r.has_focus() { 1.0 } else { hover }).fill(x - w / 2.0, 62.0, w, 65.0, 10.0, theme::BTN);
            }
            let y = 85.0 - 1.5 * hover;
            if i == count {
                let label = if total == 0 { crate::tr!("添加播放器", "Add player") } else { crate::tr!("添加", "Add") };
                paint::plus(&card, x, y, 14.0, paint::mix(theme::BTN, theme::BTN_HOVER, hover), pink);
                card.text(x, 118.0, label, 10.5, W::Regular, pink, H::Center);
                add = r.clicked();
                continue;
            }
            let (name, target, icon) = if let Some(player) = self.players.get(index) {
                (PLAYERS[player.index], player.target.as_path(), player.icon.clone())
            } else {
                let (path, name) = custom[index - self.players.len()];
                let path = Path::new(path);
                (name.as_str(), path, self.icons.get(c.ui.ctx(), path).and_then(|p| p.image))
            };
            let size = if count == PAGE_SIZE { 28.0 } else { 32.0 };
            if let Some(icon) = icon {
                card.painter.image(
                    icon.id(),
                    card.rect(x - size / 2., y - size / 2., size, size),
                    egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
            } else {
                card.fill(x - 14., y - 14., 28., 28., 8., theme::BTN_HOVER);
                paint::note(&card, x, y, 16., theme::WHITE);
            }
            let label = if c.text_w(name, 10.5, W::Regular) <= w - 2.0 {
                name
            } else if name == "Apple Music" {
                "Apple"
            } else {
                name.strip_suffix("音乐").unwrap_or(name)
            };
            card.text(
                x,
                118.0,
                &c.fit(label, 10.5, W::Regular, w - 2.),
                10.5,
                W::Regular,
                paint::mix(theme::GRAY, theme::WHITE, hover),
                H::Center,
            );
            if r.clicked() {
                cmds.push(Cmd::Open(target.to_path_buf()));
            }
        }
        add
    }
}

#[cfg(test)]
impl Launcher {
    pub(crate) fn sample(count: usize) -> Self {
        let players = (0..count)
            .map(|index| Player { index, target: PathBuf::from(PLAYERS[index]), icon: None })
            .collect();
        Self { players, ..Default::default() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_player_bundles_are_matched_and_non_players_ignored() {
        assert_eq!(player_index("/Applications/NeteaseMusic.app"), Some(0));
        assert_eq!(player_index("/Applications/QQMusic.app"), Some(1));
        assert_eq!(player_index("/Applications/汽水音乐.app"), Some(2));
        assert_eq!(player_index("/System/Applications/Music.app"), Some(6));
        assert_eq!(player_index("/Applications/Spotify.app"), Some(7));
        assert_eq!(player_index("/Applications/Safari.app"), None);
    }

    #[test]
    fn saved_apps_accepts_absolute_app_bundles_and_deduplicates() {
        let raw = r#"[["/Applications/IINA.app","IINA"],["/applications/iina.app","重复"],["relative.app","无效"]]"#;
        assert_eq!(saved_apps(raw), vec![("/Applications/IINA.app".into(), "IINA".into())]);
    }
}
