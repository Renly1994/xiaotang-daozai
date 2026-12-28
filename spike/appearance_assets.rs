//! 外观资源包的校验、选择和宿主读取接口。
use super::{fail, font_assets, LocalPlugins, Manifest, Result};
use crate::model::Skin;
use crate::skin_paint::{Palette, CLASSIC, CREAM, GLASS_DARK, GLASS_LIGHT};
use base64::{engine::general_purpose::STANDARD, Engine};
use eframe::egui;
use image::ImageDecoder;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io::Cursor, sync::Arc};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Skin,
    Icon,
    Pet,
    PetBody,
    Font,
    Lyrics,
}

impl Kind {
    const SELECTABLE: [Self; 5] = [Self::Skin, Self::Icon, Self::Pet, Self::PetBody, Self::Lyrics];

    pub(super) fn of(manifest: &Manifest) -> Option<Self> {
        if manifest.runtime != "assets" {
            return None;
        }
        Self::SELECTABLE
            .into_iter()
            .chain([Self::Font])
            .find(|kind| manifest.capabilities.iter().any(|c| c == kind.capability()))
    }

    pub(super) fn capability(self) -> &'static str {
        match self {
            Self::Skin => "appearance.skin",
            Self::Icon => "appearance.icon",
            Self::Pet => "appearance.pet",
            Self::PetBody => "appearance.pet-body",
            Self::Font => "appearance.font",
            Self::Lyrics => "appearance.lyrics",
        }
    }

    pub(super) fn entry(self) -> &'static str {
        match self {
            Self::Skin => "theme.json",
            Self::Icon => "icons.json",
            Self::Pet => "expressions.json",
            Self::PetBody => "body.json",
            Self::Font => "fonts.json",
            Self::Lyrics => "lyrics.json",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Skin => crate::tr!("皮肤", "Skin"),
            Self::Icon => "功能图标",
            Self::Pet => "吉祥物表情",
            Self::PetBody => crate::tr!("吉祥物角色", "Mascot Character"),
            Self::Font => "画布字体",
            Self::Lyrics => crate::tr!("歌词样式","Lyrics Style"),
        }
    }

    pub(super) fn limit(self) -> u64 {
        match self {
            Self::Skin => 4096,
            Self::Icon => 128 * 1024,
            Self::Pet => 768 * 1024,
            Self::PetBody => super::pet_body::SOURCE_LIMIT,
            Self::Font => 4096,
            Self::Lyrics => 8192,
        }
    }
}

#[derive(Clone)]
pub(super) enum Pack {
    Skin(SkinPack),
    Icon(BTreeMap<String, Icon>),
    Pet(Arc<crate::pet_expressions::ExpressionSheets>),
    PetBody(Arc<super::pet_body::Body>),
    Font(font_assets::Entry),
    Lyrics(crate::lyrics_style::StylePack),
}

impl Pack {
    pub(super) fn decode(kind: Kind, source: &str) -> Result<Self> {
        if source.len() as u64 > kind.limit() {
            return Err(fail("外观资源入口文件过大"));
        }
        Ok(match kind {
            Kind::Skin => Self::Skin(SkinPack::decode(source)?),
            Kind::Icon => Self::Icon(parse_icons(source)?),
            Kind::Pet => Self::Pet(Arc::new(parse_expressions(source)?)),
            Kind::PetBody => return Err(fail("吉祥物角色包需要加载 PNG 图片")),
            Kind::Font => Self::Font(font_assets::Entry::decode(source)?),
            Kind::Lyrics => Self::Lyrics(crate::lyrics_style::StylePack::decode(source)?),
        })
    }
}

#[derive(Clone, Copy)]
pub(crate) struct SkinPack {
    pub(crate) base: Skin,
    pub(crate) palette: Palette,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SkinEntry {
    base: SkinBase,
    colors: SkinColors,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum SkinBase {
    Classic,
    Cream,
    GlassLight,
    GlassDark,
    Fluid,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SkinColors {
    #[serde(default, deserialize_with = "super::present_value")]
    paper: Option<String>,
    #[serde(default, deserialize_with = "super::present_value")]
    ink: Option<String>,
    #[serde(default, deserialize_with = "super::present_value")]
    accent: Option<String>,
}

impl SkinPack {
    fn decode(source: &str) -> Result<Self> {
        let entry: SkinEntry = serde_json::from_str(source)?;
        let (base, mut palette) = match entry.base {
            SkinBase::Classic => (Skin::Classic, CLASSIC),
            SkinBase::Cream => (Skin::Cream, CREAM),
            SkinBase::GlassLight => (Skin::GlassLight, GLASS_LIGHT),
            SkinBase::GlassDark => (Skin::GlassDark, GLASS_DARK),
            SkinBase::Fluid => (Skin::Fluid, CLASSIC),
        };
        let SkinColors { paper, ink, accent } = entry.colors;
        if paper.is_none() && ink.is_none() && accent.is_none() {
            return Err(fail("皮肤包至少需要一个颜色令牌"));
        }
        if !matches!(base, Skin::Classic | Skin::Cream) && (paper.is_some() || ink.is_some()) {
            return Err(fail("毛玻璃和悬浮云皮肤只开放 accent 配色"));
        }
        if let Some(paper) = paper {
            palette.paper = rgb(&paper)?;
        }
        if let Some(ink) = ink {
            palette.ink = rgb(&ink)?;
        }
        if let Some(accent) = accent {
            palette.accent = Some(rgb(&accent)?);
        }
        Ok(Self { base, palette })
    }
}

fn rgb(value: &str) -> Result<[u8; 3]> {
    let hex = value
        .strip_prefix('#')
        .filter(|hex| hex.len() == 6 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or_else(|| fail("颜色须为 #RRGGBB"))?;
    let [_, red, green, blue] = u32::from_str_radix(hex, 16)?.to_be_bytes();
    Ok([red, green, blue])
}

#[derive(Clone)]
pub(super) struct Icon {
    bytes: Arc<[u8]>,
    hash: String,
}

fn parse_icons(source: &str) -> Result<BTreeMap<String, Icon>> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Entry {
        icons: BTreeMap<String, String>,
    }
    let Entry { icons } = serde_json::from_str(source)?;
    if icons.is_empty()
        || !icons
            .keys()
            .all(|key| crate::app::PAGE_SHORTCUT_KEYS.contains(&key.as_str()))
    {
        return Err(fail("图标包需要至少一个已开放的功能页图标"));
    }
    icons
        .into_iter()
        .map(|(key, svg)| {
            validate_svg(&svg)?;
            let hash = ring::digest::digest(&ring::digest::SHA256, svg.as_bytes());
            let hash = hash
                .as_ref()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            Ok((
                key,
                Icon {
                    bytes: Arc::from(svg.into_bytes()),
                    hash,
                },
            ))
        })
        .collect()
}

fn validate_svg(svg: &str) -> Result<()> {
    load_static_svg(svg, 8 * 1024, 512)?;
    Ok(())
}

pub(super) fn load_static_svg(svg: &str, bytes: usize, side: u32) -> Result<eframe::egui::ColorImage> {
    const SVG_NS: &str = "http://www.w3.org/2000/svg";
    if svg.len() > bytes {
        return Err(fail("SVG 超过大小限制"));
    }
    let doc = roxmltree::Document::parse(svg)?;
    let root = doc.root_element();
    let view_box = root
        .attribute("viewBox")
        .unwrap_or_default()
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|word| !word.is_empty())
        .map(str::parse::<f64>)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if root.tag_name().name() != "svg"
        || root.tag_name().namespace() != Some(SVG_NS)
        || view_box.len() != 4
        || !view_box.iter().all(|v| v.abs() <= f64::from(side))
        || view_box[2] < 1.0
        || view_box[3] < 1.0
    {
        return Err(fail("SVG 功能图标需要有效的 viewBox"));
    }
    for node in doc.descendants() {
        if node.is_pi() || node.is_text() && !node.text().unwrap_or_default().trim().is_empty() {
            return Err(fail("SVG 功能图标只接受静态矢量图形"));
        }
        if !node.is_element() {
            continue;
        }
        if node.tag_name().namespace() != Some(SVG_NS)
            || node != root
                && !matches!(
                    node.tag_name().name(),
                    "g" | "path" | "rect" | "circle" | "ellipse" | "line" | "polyline" | "polygon"
                )
        {
            return Err(fail("SVG 功能图标只接受静态矢量图形"));
        }
        for attr in node.attributes() {
            let value = attr.value();
            let allowed = match attr.name() {
                "fill" | "stroke" => {
                    value.eq_ignore_ascii_case("none")
                        || value.eq_ignore_ascii_case("currentColor")
                        || value.strip_prefix('#').is_some_and(|hex| {
                            matches!(hex.len(), 3 | 4 | 6 | 8)
                                && hex.bytes().all(|byte| byte.is_ascii_hexdigit())
                        })
                }
                "width" | "height" if node == root => value
                    .strip_suffix("px")
                    .unwrap_or(value)
                    .parse::<f64>()
                    .is_ok_and(|n| (1.0..=f64::from(side)).contains(&n)),
                "viewBox" | "version" if node == root => true,
                "stroke-linecap" => matches!(value, "butt" | "round" | "square"),
                "stroke-linejoin" => matches!(value, "miter" | "round" | "bevel"),
                "fill-rule" => matches!(value, "evenodd" | "nonzero"),
                "d" | "points" | "transform" | "x" | "y" | "x1" | "x2" | "y1" | "y2" | "cx"
                | "cy" | "rx" | "ry" | "r" | "width" | "height" | "stroke-width" | "opacity"
                | "fill-opacity" | "stroke-opacity" => true,
                _ => false,
            };
            if attr.namespace().is_some() || !allowed {
                return Err(fail("SVG 功能图标包含不支持的属性或资源引用"));
            }
        }
    }
    // 用宿主实际的 SVG 解码器验证作者提供的尺寸和画布。
    egui_extras::image::load_svg_bytes(svg.as_bytes()).map_err(|e| fail(&e))
}

#[cfg(test)]
#[path = "appearance_assets_tests.rs"]
mod tests;

fn parse_expressions(source: &str) -> Result<crate::pet_expressions::ExpressionSheets> {
    use crate::pet_expressions::Expression;
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Entry {
        expressions: BTreeMap<String, String>,
    }
    let Entry { mut expressions } = serde_json::from_str(source)?;
    if expressions.is_empty() {
        return Err(fail("表情包需要至少一个表情序列"));
    }
    let mut sheets = crate::pet_expressions::ExpressionSheets::default();
    for expression in Expression::ALL {
        if let Some(encoded) = expressions.remove(expression.key()) {
            let limit: usize = 64 * 1024;
            if encoded.len() > limit.div_ceil(3) * 4 {
                return Err(fail("每个表情的 PNG 序列图最多 64 KiB"));
            }
            let bytes = STANDARD.decode(encoded)?;
            if bytes.len() > limit {
                return Err(fail("每个表情的 PNG 序列图最多 64 KiB"));
            }
            if !bytes.ends_with(b"\0\0\0\0IEND\xaeB`\x82") {
                return Err(fail("表情序列必须是完整的 PNG 图片"));
            }
            let mut limits = image::Limits::default();
            limits.max_image_width = Some(144);
            limits.max_image_height = Some(1440);
            limits.max_alloc = Some(4 * 1024 * 1024);
            let decoder = image::codecs::png::PngDecoder::with_limits(Cursor::new(&bytes), limits)?;
            if decoder.is_apng()? || decoder.dimensions() != (144, 1440) {
                return Err(fail("表情须为 144×1440 的单张 PNG 序列图"));
            }
            image::DynamicImage::from_decoder(decoder)?;
            sheets[expression as usize] = Some(bytes);
        }
    }
    if !expressions.is_empty() {
        return Err(fail("表情包包含未知的表情名称"));
    }
    Ok(sheets)
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Selection {
    #[serde(skip)]
    unreadable: bool,
    skin: Option<String>,
    icon: Option<String>,
    pet: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pet_body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    lyrics: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    lyrics_preset: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    lyrics_custom_color: Option<String>,
}

impl Selection {
    const FILE: &str = "active-appearance.json";

    pub(super) fn read(dir: &std::path::Path) -> Self {
        super::read_preference(&dir.join(Self::FILE), 2048)
            .unwrap_or_else(|_| Self { unreadable: true, ..Self::default() })
    }

    fn get(&mut self, kind: Kind) -> Option<&mut Option<String>> {
        match kind {
            Kind::Skin => Some(&mut self.skin),
            Kind::Icon => Some(&mut self.icon),
            Kind::Pet => Some(&mut self.pet),
            Kind::PetBody => Some(&mut self.pet_body),
            Kind::Lyrics => Some(&mut self.lyrics),
            Kind::Font => None,
        }
    }
}

impl LocalPlugins {
    #[cfg(all(windows, feature = "sdk-material"))]
    pub fn startup_has_selected_skin(dir: &std::path::Path) -> bool {
        let Some(id) = Selection::read(dir).skin.filter(|id| super::valid_id(id)) else {
            return false;
        };
        super::bounded(&dir.join(format!("local-{id}.json")), 2 * 1024 * 1024)
            .ok()
            .and_then(|text| serde_json::from_str::<super::Record>(&text).ok())
            .is_some_and(|record| {
                record.enabled && record.valid(&id) && record.package.as_ref()
                    .is_some_and(|package| Kind::of(&package.manifest) == Some(Kind::Skin))
            })
    }

    pub(super) fn retain_available_appearance(&mut self) {
        let mut selection = std::mem::take(&mut self.appearance);
        for kind in Kind::SELECTABLE {
            let Some(slot) = selection.get(kind) else { continue };
            if slot.as_deref().is_some_and(|id| self.appearance_package(id, kind).is_none() && !self.unreadable_record(id)) {
                *slot = None;
            }
        }
        self.appearance = selection;
    }

    pub(super) fn forget_appearance(&mut self, id: &str) -> Result<Option<Selection>> {
        if self.appearance.unreadable && self.records.get(id).and_then(|r| r.package.as_ref())
            .is_some_and(|pkg| pkg.manifest.appearance_kind().is_some()) {
            self.reload_appearance()?;
        }
        let mut selection = self.appearance.clone();
        let mut changed = false;
        for kind in Kind::SELECTABLE {
            if let Some(slot) = selection.get(kind).filter(|slot| slot.as_deref() == Some(id)) {
                *slot = None;
                changed = true;
            }
        }
        if changed {
            let previous = self.appearance.clone();
            self.save_appearance(selection)?;
            return Ok(Some(previous));
        }
        Ok(None)
    }

    fn reload_appearance(&mut self) -> Result<()> {
        self.appearance = super::read_preference(&self.dir.join(Selection::FILE), 2048)?;
        self.retain_available_appearance();
        Ok(())
    }

    pub(super) fn save_appearance(&mut self, selection: Selection) -> Result<()> {
        crate::model::atomic_write(
            &self.dir.join(Selection::FILE),
            &serde_json::to_vec(&selection)?,
        ).map_err(|e| super::plugin_file_error(&e))?;
        self.appearance = selection;
        Ok(())
    }

    fn appearance_package(&self, id: &str, kind: Kind) -> Option<&super::Package> {
        let record = self.records.get(id)?;
        if !record.enabled {
            return None;
        }
        let package = record.package.as_ref()?;
        (Kind::of(&package.manifest) == Some(kind)).then_some(package)
    }

    pub(crate) fn appearance_id(&self, kind: Kind) -> Option<&str> {
        let id = match kind {
            Kind::Skin => &self.appearance.skin,
            Kind::Icon => &self.appearance.icon,
            Kind::Pet => &self.appearance.pet,
            Kind::PetBody => &self.appearance.pet_body,
            Kind::Lyrics => &self.appearance.lyrics,
            Kind::Font => return None,
        }
        .as_deref()?;
        self.appearance_package(id, kind).map(|_| id)
    }

    pub(crate) fn appearance_choices(&self, kind: Kind) -> impl Iterator<Item = (&str, &str)> {
        self.records.keys().filter_map(move |id| {
            self.appearance_package(id, kind)
                .map(|package| (id.as_str(), package.manifest.name.as_str()))
        })
    }

    pub(crate) fn select_appearance(&mut self, kind: Kind, id: Option<&str>) -> Result<()> {
        if id.is_some_and(|id| self.appearance_package(id, kind).is_none()) {
            return Err(fail("所选外观资源包未安装或未启用"));
        }
        if self.appearance.unreadable { self.reload_appearance()?; }
        let mut selection = self.appearance.clone();
        let slot = selection.get(kind).ok_or_else(|| fail("画布字体随字体包启用"))?;
        if slot.as_deref() == id {
            return Ok(());
        }
        *slot = id.map(str::to_owned);
        self.save_appearance(selection)
    }

    fn active_appearance(&self, kind: Kind) -> Option<&Pack> {
        self.appearance_package(self.appearance_id(kind)?, kind)?
            .appearance
            .get()
    }

    pub(crate) fn active_skin(&self) -> Option<SkinPack> {
        match self.active_appearance(Kind::Skin)? {
            Pack::Skin(skin) => Some(*skin),
            _ => None,
        }
    }

    pub(crate) fn appearance_icon(
        &self,
        page: usize,
        sidebar: bool,
    ) -> Option<egui::ImageSource<'static>> {
        let Pack::Icon(icons) = self.active_appearance(Kind::Icon)? else {
            return None;
        };
        let icon = icons.get(*crate::app::PAGE_SHORTCUT_KEYS.get(page)?)?;
        let location = if sidebar { "sidebar" } else { "header" };
        Some(egui::ImageSource::Bytes {
            uri: format!("bytes://appearance-{location}-{}.svg", icon.hash).into(),
            bytes: icon.bytes.clone().into(),
        })
    }

    pub(crate) fn appearance_pet(&self) -> Option<Arc<crate::pet_expressions::ExpressionSheets>> {
        match self.active_appearance(Kind::Pet)? {
            Pack::Pet(sheets) => Some(sheets.clone()),
            _ => None,
        }
    }

    pub(crate) fn appearance_lyrics(&self) -> (Option<egui::Color32>, Option<egui::Color32>) {
        match self.active_appearance(Kind::Lyrics) {
            Some(Pack::Lyrics(pack)) => (pack.active, pack.inactive),
            _ => (None, None),
        }
    }

    pub(crate) fn lyrics_pack(&self) -> Option<&crate::lyrics_style::StylePack> {
        match self.active_appearance(Kind::Lyrics) {
            Some(Pack::Lyrics(pack)) => Some(pack),
            _ => None,
        }
    }

    pub(crate) fn lyrics_surface(&self,island:bool) -> Option<&crate::lyrics_style::Surface> {
        let pack = self.lyrics_pack()?;
        if island {pack.island.as_ref()} else {pack.expanded.as_ref()}
    }

    pub(crate) fn active_lyrics_palette(&self) -> Option<crate::lyrics_style::ActivePalette> {
        let pack = self.lyrics_pack()?;
        let custom = self
            .appearance
            .lyrics_custom_color
            .as_deref()
            .and_then(crate::lyrics_style::parse_hex_color);
        pack.resolve_palette(self.appearance.lyrics_preset.as_deref(), custom)
    }

    pub(crate) fn select_lyrics_preset(&mut self, preset: Option<&str>) -> Result<()> {
        let Some(pack) = self.lyrics_pack().cloned() else {
            return Err(fail("未选择歌词样式包"));
        };
        if let Some(id) = preset {
            let valid = (id == "custom" && pack.allow_custom_color)
                || pack.presets.iter().any(|p| p.id == id);
            if !valid {
                return Err(fail("所选歌词配色预设无效"));
            }
        }
        if self.appearance.unreadable { self.reload_appearance()?; }
        let mut selection = self.appearance.clone();
        if selection.lyrics_preset.as_deref() == preset {
            return Ok(());
        }
        selection.lyrics_preset = preset.map(str::to_owned);
        self.save_appearance(selection)
    }

    pub(crate) fn set_lyrics_custom_color(&mut self, hex: &str) -> Result<()> {
        let Some(pack) = self.lyrics_pack().cloned() else {
            return Err(fail("未选择歌词样式包"));
        };
        if !pack.allow_custom_color {
            return Err(fail("当前歌词样式包未启用自定义色号"));
        }
        let Some(color) = crate::lyrics_style::parse_hex_color(hex) else {
            return Err(fail("自定义色号格式须为 #RRGGBB"));
        };
        let normalized = crate::lyrics_style::format_hex_color(color);
        if self.appearance.unreadable { self.reload_appearance()?; }
        let mut selection = self.appearance.clone();
        if selection.lyrics_preset.as_deref() == Some("custom")
            && selection.lyrics_custom_color.as_deref() == Some(normalized.as_str())
        {
            return Ok(());
        }
        selection.lyrics_preset = Some("custom".into());
        selection.lyrics_custom_color = Some(normalized);
        self.save_appearance(selection)
    }

    /// 在「设置 → 音乐 → 歌词」中渲染当前歌词样式包的配色色块、自定义取色盘与实时动态预览条。
    pub(crate) fn lyrics_style_controls(&mut self, ui: &mut egui::Ui, island_on: bool, expanded_on: bool, allow_offset: bool) {
        let Some(pack) = self.lyrics_pack().cloned() else {
            return;
        };
        if pack.version < 2 {
            return;
        }
        let dark = ui.visuals().dark_mode;
        let accent = egui::Color32::from_rgb(108, 92, 231);
        let text_primary = if dark { egui::Color32::WHITE } else { egui::Color32::from_rgb(30, 34, 41) };
        let chip_bg = if dark { egui::Color32::from_rgb(42, 45, 54) } else { egui::Color32::from_rgb(245, 247, 251) };
        let chip_border = if dark { egui::Color32::from_white_alpha(28) } else { egui::Color32::from_rgb(218, 223, 232) };

        if pack.has_color_controls() {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(crate::tr!("已唱配色", "Highlight color")).size(12.5).color(text_primary));
                super::ui::plugin_tag(ui);
            });
            ui.add_space(4.0);

            let current_preset = pack
                .effective_preset_id(self.appearance.lyrics_preset.as_deref())
                .map(str::to_owned);
            let custom_rgb_color = self
                .appearance
                .lyrics_custom_color
                .as_deref()
                .and_then(crate::lyrics_style::parse_hex_color)
                .unwrap_or(egui::Color32::from_rgb(56, 189, 248));

            let mut clicked_preset: Option<String> = None;
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                for preset in &pack.presets {
                    let selected = current_preset.as_deref() == Some(preset.id.as_str());
                    if draw_color_swatch_chip(ui, &preset.label, &preset.colors, selected, chip_bg, chip_border, accent, text_primary) {
                        clicked_preset = Some(preset.id.clone());
                    }
                }
                if pack.allow_custom_color {
                    let selected = current_preset.as_deref() == Some("custom");
                    let custom_stops = [custom_rgb_color];
                    if draw_color_swatch_chip(
                        ui,
                        crate::tr!("自定义", "Custom"),
                        &custom_stops,
                        selected,
                        chip_bg,
                        chip_border,
                        accent,
                        text_primary,
                    ) {
                        clicked_preset = Some("custom".into());
                    }
                }
            });
            if let Some(target) = clicked_preset {
                if self.select_lyrics_preset(Some(&target)).is_ok() {
                    ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
                }
            }

            if pack.allow_custom_color && current_preset.as_deref() == Some("custom") {
                ui.add_space(6.0);
                let hex_id = ui.make_persistent_id("appearance-lyrics-custom-hex");
                let mut rgb = [custom_rgb_color.r(), custom_rgb_color.g(), custom_rgb_color.b()];
                let saved_hex = crate::lyrics_style::format_hex_color(custom_rgb_color);
                let mut hex_buf = ui
                    .data(|d| d.get_temp::<String>(hex_id))
                    .unwrap_or_else(|| saved_hex.clone());
                let mut updated_hex: Option<String> = None;
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(crate::tr!("自定义色号", "Custom hex")).size(12.0).color(text_primary));
                    if ui.color_edit_button_srgb(&mut rgb).changed() {
                        let c = egui::Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
                        let formatted = crate::lyrics_style::format_hex_color(c);
                        hex_buf = formatted.clone();
                        updated_hex = Some(formatted);
                    }
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut hex_buf)
                            .desired_width(88.0)
                            .hint_text("#38BDF8"),
                    );
                    if resp.changed() {
                        if let Some(parsed) = crate::lyrics_style::parse_hex_color(&hex_buf) {
                            updated_hex = Some(crate::lyrics_style::format_hex_color(parsed));
                        }
                    } else if resp.lost_focus() && crate::lyrics_style::parse_hex_color(&hex_buf).is_none() {
                        hex_buf = saved_hex.clone();
                    }
                });
                ui.data_mut(|d| d.insert_temp(hex_id, hex_buf));
                if let Some(hex) = updated_hex {
                    if self.set_lyrics_custom_color(&hex).is_ok() {
                        ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
                    }
                }
            }
        }

        if let Some(preview_surface) = pack.island.as_ref().or(pack.expanded.as_ref()) {
            ui.add_space(8.0);
            let palette = self.active_lyrics_palette();
            let preview_w = ui.available_width().clamp(220.0, 460.0);
            let (rect, _) = ui.allocate_exact_size(egui::vec2(preview_w, 34.0), egui::Sense::hover());
            crate::lyrics_style::draw_preview(ui, rect, preview_surface, palette.as_ref(), island_on || expanded_on, allow_offset);
            if pack.uses_estimated_fallback() {
                crate::extras::settings_hint(
                    ui,
                    crate::tr!(
                        "预览效果：带逐字时间戳的歌词（KRC / YRC）按真实词时推进；普通逐行歌词按句长平滑估算进度。",
                        "Preview: lyrics with measured spans (KRC/YRC) follow exact word timing; plain line-timed LRC uses estimated line progress."
                    ),
                );
            }
        }
    }

    pub(crate) fn appearance_pet_body(&self) -> Option<Arc<super::pet_body::Body>> {
        match self.active_appearance(Kind::PetBody)? {
            Pack::PetBody(body) => Some(body.clone()),
            _ => None,
        }
    }

    pub(crate) fn appearance_picker(
        &mut self,
        ui: &mut egui::Ui,
        kind: Kind,
        mut skin: Option<&mut Skin>,
    ) -> bool {
        #[derive(Clone, PartialEq)]
        enum Choice {
            BuiltIn(Option<Skin>),
            Plugin(String),
        }

        let mut choices = self.appearance_choices(kind).peekable();
        if choices.peek().is_none() {
            return false;
        }
        let built_in = skin.as_deref().copied();
        let current = self.appearance_id(kind);
        let title = current
            .and_then(|id| self.appearance_package(id, kind))
            .map_or_else(
                || built_in.map_or(crate::tr!("内置", "Built-in"), Skin::label),
                |pkg| pkg.manifest.name.as_str(),
            );
        let initial = current.map_or(Choice::BuiltIn(built_in), |id| Choice::Plugin(id.into()));
        let mut selection = initial.clone();
        let label = kind.label();
        let body = if kind == Kind::PetBody { self.appearance_pet_body() } else { None };
        crate::extras::settings_control_row(ui, label, 68.0, |ui| {
            ui.horizontal(|ui| {
                if let Some(body) = &body {
                    let (_, rect) = ui.allocate_space(egui::vec2(40.0, 28.0));
                    let id = ui.make_persistent_id("pet-body-preview");
                    let mut player = ui.data_mut(|data| {
                        data.get_temp::<super::pet_body::Player>(id).unwrap_or_default()
                    });
                    player.draw(body, ui.painter(), rect, crate::pet::PetState::Awake, 0.0);
                    ui.data_mut(|data| data.insert_temp(id, player));
                } else if kind == Kind::PetBody {
                    ui.data_mut(|data| data.remove::<super::pet_body::Player>(
                        ui.make_persistent_id("pet-body-preview"),
                    ));
                }
                egui::ComboBox::from_id_salt(label)
                    .selected_text(title)
                    .width((ui.available_width() - 40.0).clamp(90.0, 220.0))
                    .truncate()
                    .show_ui(ui, |ui| {
                        if built_in.is_some() {
                            for option in Skin::ALL {
                                ui.selectable_value(
                                    &mut selection,
                                    Choice::BuiltIn(Some(option)),
                                    option.label(),
                                );
                            }
                        } else {
                            ui.selectable_value(&mut selection, Choice::BuiltIn(None), crate::tr!("内置", "Built-in"));
                        }
                        ui.separator();
                        for (id, name) in choices {
                            ui.horizontal(|ui| {
                                ui.selectable_value(
                                    &mut selection,
                                    Choice::Plugin(id.into()),
                                    name,
                                );
                                super::ui::plugin_tag(ui);
                            });
                        }
                    });
                if current.is_some() {
                    super::ui::plugin_tag(ui);
                }
            })
            .response
        });
        let error_id = ui.make_persistent_id((label, "appearance-picker-error"));
        if initial != selection {
            let requested = match &selection {
                Choice::BuiltIn(_) => None,
                Choice::Plugin(id) => Some(id.as_str()),
            };
            match self.select_appearance(kind, requested) {
                Ok(()) => {
                    ui.data_mut(|data| data.remove::<String>(error_id));
                    if let (Choice::BuiltIn(Some(option)), Some(skin)) =
                        (selection, skin.as_deref_mut())
                    {
                        *skin = option;
                    }
                    ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
                }
                Err(error) => ui.data_mut(|data| data.insert_temp(error_id, error.to_string())),
            }
        }
        if let Some(error) = ui.data(|data| data.get_temp::<String>(error_id)) {
            crate::extras::settings_hint(ui, &error);
        }
        true
    }
}

fn draw_color_swatch_chip(
    ui: &mut egui::Ui,
    label: &str,
    stops: &[egui::Color32],
    selected: bool,
    bg: egui::Color32,
    border: egui::Color32,
    accent: egui::Color32,
    text_color: egui::Color32,
) -> bool {
    let font = crate::theme::font(12.0, crate::theme::W::Regular);
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font, text_color);
    let swatch_w = 16.0;
    let pad_x = 8.0;
    let gap = 6.0;
    let size = egui::vec2(pad_x * 2.0 + swatch_w + gap + galley.size().x, 26.0);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let fill = if selected { accent.gamma_multiply(0.14) } else if response.hovered() { bg.gamma_multiply(0.95) } else { bg };
        let stroke = if selected { egui::Stroke::new(1.5_f32, accent) } else { egui::Stroke::new(1.0_f32, border) };
        ui.painter().rect(rect, 8.0, fill, stroke, egui::StrokeKind::Inside);

        let sw = egui::Rect::from_min_size(
            egui::pos2(rect.left() + pad_x, rect.center().y - 5.0),
            egui::vec2(swatch_w, 10.0),
        );
        if stops.len() <= 1 {
            ui.painter().rect_filled(sw, 5.0, stops.first().copied().unwrap_or(egui::Color32::WHITE));
        } else {
            let slices = 6usize;
            let step = sw.width() / slices as f32;
            for i in 0..slices {
                let u = (i as f32 + 0.5) / slices as f32;
                let col = crate::lyrics_style::sample_gradient(stops, u);
                let seg = egui::Rect::from_min_max(
                    egui::pos2(sw.left() + i as f32 * step, sw.top()),
                    egui::pos2(sw.left() + (i + 1) as f32 * step, sw.bottom()),
                );
                let r = if i == 0 || i + 1 == slices { 2.0 } else { 0.0 };
                ui.painter().rect_filled(seg, r, col);
            }
        }
        ui.painter().rect_stroke(sw, 4.0, egui::Stroke::new(0.8_f32, egui::Color32::from_black_alpha(30)), egui::StrokeKind::Inside);

        let text_pos = egui::pos2(sw.right() + gap, rect.center().y - galley.size().y * 0.5);
        ui.painter().galley(text_pos, galley, text_color);
    }
    response.clicked()
}
