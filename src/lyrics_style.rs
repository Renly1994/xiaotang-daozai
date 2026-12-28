//! Bounded, declarative lyrics styling. The pack never executes code or receives lyrics.
use crate::{lyrics::LyricsLine, paint::Card};
use eframe::egui::{self, Color32, Pos2, Rect};
use serde::Deserialize;
use std::collections::HashSet;
use std::sync::Arc;

#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StylePack {
    #[serde(default = "legacy_version")]
    pub(crate) version: u8,
    #[serde(default, deserialize_with = "optional_color")]
    pub(crate) active: Option<Color32>,
    #[serde(default, deserialize_with = "optional_color")]
    pub(crate) inactive: Option<Color32>,
    #[serde(default, deserialize_with = "present")]
    pub(crate) island: Option<Surface>,
    #[serde(default, deserialize_with = "present")]
    pub(crate) expanded: Option<Surface>,
    #[serde(default)]
    pub(crate) presets: Vec<ColorPreset>,
    #[serde(default, rename = "defaultPreset")]
    pub(crate) default_preset: Option<String>,
    #[serde(default, rename = "allowCustomColor")]
    pub(crate) allow_custom_color: bool,
}

fn legacy_version() -> u8 { 1 }

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct ColorPreset {
    pub(crate) id: String,
    pub(crate) label: String,
    #[serde(deserialize_with = "stops")]
    pub(crate) colors: Vec<Color32>,
    #[serde(default)]
    pub(crate) flow_speed: f32,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct Surface {
    #[serde(default, deserialize_with = "optional_color")]
    pub(crate) base: Option<Color32>,
    #[serde(default, deserialize_with = "present")]
    pub(crate) highlight: Option<Highlight>,
    #[serde(default, deserialize_with = "present")]
    pub(crate) opacity: Option<Track>,
    #[serde(default, deserialize_with = "present")]
    pub(crate) offset_y: Option<Track>,
    #[serde(default, deserialize_with = "present")]
    pub(crate) outline: Option<Outline>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct Highlight {
    mode: Mode,
    #[serde(deserialize_with = "stops")]
    colors: Vec<Color32>,
    #[serde(default)]
    fallback: Fallback,
    #[serde(default)]
    gradient_scope: GradientScope,
    #[serde(default)]
    flow_speed: f32,
    #[serde(default)]
    use_preset: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Mode { Line, Segment }

/// 普通逐行歌词（无真实分段时间戳 `spans`）在 `mode: "segment"` 下的回退策略。
/// `None` 保持底色不伪造进度；`Line` 整行上色；`Estimated` 显式使用行内估算进度平滑染色。
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Fallback {
    #[default]
    None,
    Line,
    Estimated,
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum GradientScope {
    #[default]
    Segment,
    Line,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Outline {
    #[serde(deserialize_with = "color")]
    color: Color32,
    width: f32,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Track {
    from: f32,
    to: f32,
    #[serde(default)]
    driver: Driver,
    #[serde(default)]
    easing: Easing,
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Driver { #[default] Line, Segment }

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Easing { #[default] Linear, Smooth, Pulse }

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ActivePalette {
    pub(crate) colors: Vec<Color32>,
    pub(crate) flow_speed: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProgressSource {
    Measured,
    Estimated,
}

pub(crate) struct DrawState<'a> {
    pub(crate) now: f32,
    pub(crate) end: f32,
    pub(crate) estimated_end: f32,
    pub(crate) anim_time: f32,
    pub(crate) playing: bool,
    pub(crate) allow_motion: bool,
    pub(crate) allow_offset: bool,
    pub(crate) palette: Option<&'a ActivePalette>,
}

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub(crate) fn parse_hex_color(s: &str) -> Option<Color32> {
    let s = s.trim().strip_prefix('#')?;
    if s.len() != 6 || !s.bytes().all(|b| b.is_ascii_hexdigit()) { return None; }
    let n = u32::from_str_radix(s, 16).ok()?;
    Some(Color32::from_rgb((n >> 16) as u8, (n >> 8) as u8, n as u8))
}

pub(crate) fn format_hex_color(c: Color32) -> String {
    format!("#{:02X}{:02X}{:02X}", c.r(), c.g(), c.b())
}

fn color<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Color32, D::Error> {
    parse_hex_color(&String::deserialize(d)?).ok_or_else(|| serde::de::Error::custom("expected #RRGGBB"))
}

fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(d: D) -> std::result::Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

fn optional_color<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Option<Color32>, D::Error> {
    color(d).map(Some)
}

fn stops<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Vec<Color32>, D::Error> {
    Vec::<String>::deserialize(d)?
        .into_iter()
        .map(|s| parse_hex_color(&s).ok_or_else(|| serde::de::Error::custom("expected #RRGGBB")))
        .collect()
}

fn valid_preset_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 32
        && id != "custom"
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
}

impl StylePack {
    pub(crate) fn decode(raw: &str) -> Result<Self> {
        let pack: Self = serde_json::from_str(raw)?;
        let surfaces = [pack.island.as_ref(), pack.expanded.as_ref()];
        let has_preset_fields = !pack.presets.is_empty() || pack.default_preset.is_some() || pack.allow_custom_color;
        if !matches!(pack.version, 1 | 2)
            || pack.version == 1 && (surfaces.iter().any(Option::is_some) || has_preset_fields)
            || pack.version == 1 && pack.active.is_none() && pack.inactive.is_none()
            || pack.version == 2 && surfaces.iter().all(Option::is_none)
        {
            return Err("invalid lyrics style version or empty style".into());
        }
        if pack.presets.len() > 16 {
            return Err("too many lyrics color presets".into());
        }
        let mut seen_ids = HashSet::new();
        for preset in &pack.presets {
            let label = preset.label.trim();
            if !valid_preset_id(&preset.id)
                || !seen_ids.insert(preset.id.as_str())
                || label.is_empty()
                || label.chars().count() > 24
                || !(1..=8).contains(&preset.colors.len())
                || !preset.flow_speed.is_finite()
                || !(0.0..=1.0).contains(&preset.flow_speed)
            {
                return Err("invalid lyrics color preset".into());
            }
        }
        if let Some(default_id) = pack.default_preset.as_deref() {
            if !seen_ids.contains(default_id) {
                return Err("defaultPreset does not match any preset".into());
            }
        }
        for s in surfaces.into_iter().flatten() {
            if s.base.is_none() && s.highlight.is_none() && s.opacity.is_none() && s.offset_y.is_none() && s.outline.is_none() {
                return Err("empty lyrics surface".into());
            }
            if let Some(h) = &s.highlight {
                if !(1..=8).contains(&h.colors.len())
                    || !h.flow_speed.is_finite()
                    || !(0.0..=1.0).contains(&h.flow_speed)
                {
                    return Err("lyrics style value out of range".into());
                }
                if h.use_preset && pack.presets.is_empty() && !pack.allow_custom_color {
                    return Err("usePreset requires presets or allowCustomColor".into());
                }
            }
            if s.opacity.is_some_and(|t| !t.in_range(0.25, 1.0))
                || s.offset_y.is_some_and(|t| !t.in_range(-3.0, 3.0))
                || s.outline.as_ref().is_some_and(|o| !(0.25..=1.5).contains(&o.width))
            {
                return Err("lyrics style value out of range".into());
            }
        }
        Ok(pack)
    }

    pub(crate) fn has_color_controls(&self) -> bool {
        !self.presets.is_empty() || self.allow_custom_color
    }

    pub(crate) fn has_offset_animation(&self) -> bool {
        [self.island.as_ref(), self.expanded.as_ref()]
            .into_iter()
            .flatten()
            .any(|s| s.offset_y.is_some())
    }

    pub(crate) fn uses_estimated_fallback(&self) -> bool {
        [self.island.as_ref(), self.expanded.as_ref()]
            .into_iter()
            .flatten()
            .any(|s| s.highlight.as_ref().is_some_and(|h| matches!(h.mode, Mode::Segment) && matches!(h.fallback, Fallback::Estimated)))
    }

    pub(crate) fn effective_preset_id<'a>(&'a self, selected: Option<&'a str>) -> Option<&'a str> {
        if self.allow_custom_color && selected == Some("custom") {
            return Some("custom");
        }
        if let Some(id) = selected.filter(|id| self.presets.iter().any(|p| p.id == *id)) {
            return Some(id);
        }
        if let Some(id) = self.default_preset.as_deref() {
            return Some(id);
        }
        if let Some(first) = self.presets.first() {
            return Some(first.id.as_str());
        }
        self.allow_custom_color.then_some("custom")
    }

    pub(crate) fn resolve_palette(&self, selected_preset: Option<&str>, custom_color: Option<Color32>) -> Option<ActivePalette> {
        let active = self.effective_preset_id(selected_preset)?;
        if active == "custom" {
            let rgb = custom_color.unwrap_or(Color32::from_rgb(56, 189, 248));
            return Some(ActivePalette { colors: vec![rgb], flow_speed: 0.0 });
        }
        let preset = self.presets.iter().find(|p| p.id == active)?;
        Some(ActivePalette { colors: preset.colors.clone(), flow_speed: preset.flow_speed })
    }
}

impl Track {
    fn in_range(self, lo: f32, hi: f32) -> bool {
        self.from.is_finite() && self.to.is_finite() && (lo..=hi).contains(&self.from) && (lo..=hi).contains(&self.to)
    }
    fn sample(self, line: f32, segment: Option<f32>, animate: bool) -> f32 {
        if !animate { return self.from; }
        let p = match self.driver { Driver::Line => line, Driver::Segment => segment.unwrap_or(0.0) };
        let p = match self.easing {
            Easing::Linear => p,
            Easing::Smooth => p * p * (3.0 - 2.0 * p),
            Easing::Pulse => (p * std::f32::consts::PI).sin().clamp(0.0, 1.0),
        };
        self.from + (self.to - self.from) * p
    }
}

fn blend(a: Color32, b: Color32, p: f32) -> Color32 {
    let x = a.to_array();
    let y = b.to_array();
    let channel = |i: usize| (f32::from(x[i]) + (f32::from(y[i]) - f32::from(x[i])) * p).round() as u8;
    Color32::from_rgb(channel(0), channel(1), channel(2))
}

pub(crate) fn sample_gradient(stops: &[Color32], p: f32) -> Color32 {
    if stops.len() <= 1 { return stops.first().copied().unwrap_or(Color32::WHITE); }
    let cursor = p.clamp(0.0, 1.0) * (stops.len() - 1) as f32;
    let i = cursor.floor() as usize;
    blend(stops[i], stops[(i + 1).min(stops.len() - 1)], cursor - i as f32)
}

fn sample_gradient_cyclic(stops: &[Color32], p: f32) -> Color32 {
    if stops.len() <= 1 { return stops.first().copied().unwrap_or(Color32::WHITE); }
    let wrapped = p.rem_euclid(1.0) * stops.len() as f32;
    let i = wrapped.floor() as usize % stops.len();
    let next = (i + 1) % stops.len();
    blend(stops[i], stops[next], wrapped - wrapped.floor())
}

fn sample_highlight(colors: &[Color32], u: f32, phase: f32, flow_speed: f32) -> Color32 {
    if colors.len() <= 1 {
        return colors.first().copied().unwrap_or(Color32::WHITE);
    }
    if flow_speed > 0.0 {
        sample_gradient_cyclic(colors, u * 0.78 + phase)
    } else {
        sample_gradient(colors, u)
    }
}

fn ratio(now: f32, from: f32, to: f32) -> f32 {
    if now.is_finite() && to > from { ((now - from) / (to - from)).clamp(0.0, 1.0) } else { 0.0 }
}

type GlyphTiming = (f32, f32, f32);

fn segment_positions(line: &LyricsLine, now: f32) -> Vec<Option<GlyphTiming>> {
    if line.spans.is_empty() { return Vec::new(); }
    let mut result = vec![None; line.text.len()];
    for span in &line.spans {
        let Some(text) = line.text.get(span.from..span.to) else { continue; };
        let progress = ratio(now * 1000.0, span.start_ms as f32, span.end_ms as f32);
        let count = text.chars().count() as f32;
        for (index, (byte, _)) in text.char_indices().enumerate() {
            let i = index as f32;
            result[span.from + byte] = Some(((progress * count - i).clamp(0.0, 1.0), i / count, (i + 1.0) / count));
        }
    }
    result
}

/// 普通逐行 LRC（无 `spans`）的显式行内估算进度：仅按整行时间跨度估算字序推进，绝不修改 `line.spans`。
fn estimated_positions(line: &LyricsLine, now: f32, estimated_end: f32) -> Vec<Option<GlyphTiming>> {
    let total = line.text.chars().count();
    if total == 0 { return Vec::new(); }
    let line_frac = ratio(now, line.t, estimated_end);
    let count = total as f32;
    let mut result = vec![None; line.text.len()];
    for (index, (byte, _)) in line.text.char_indices().enumerate() {
        let i = index as f32;
        result[byte] = Some(((line_frac * count - i).clamp(0.0, 1.0), i / count, (i + 1.0) / count));
    }
    result
}

fn resolve_timings(line: &LyricsLine, surface: &Surface, state: &DrawState<'_>) -> (Vec<Option<GlyphTiming>>, Option<ProgressSource>) {
    if !state.allow_motion {
        return (Vec::new(), None);
    }
    if !line.spans.is_empty() {
        return (segment_positions(line, state.now), Some(ProgressSource::Measured));
    }
    if surface.highlight.as_ref().is_some_and(|h| matches!(h.mode, Mode::Segment) && matches!(h.fallback, Fallback::Estimated)) {
        return (estimated_positions(line, state.now, state.estimated_end), Some(ProgressSource::Estimated));
    }
    (Vec::new(), None)
}

fn segment_position(positions: &[Option<GlyphTiming>], byte: usize, rtl: bool) -> Option<GlyphTiming> {
    let (p, left, right) = positions.get(byte).copied().flatten()?;
    Some(if rtl { (p, right, left) } else { (p, left, right) })
}

pub(crate) const STYLED_TEXT_LIMIT: usize = 1024;

/// A display section stores the source offset even across bidirectional reordering or wrapping.
pub(crate) fn job(text: &str, font: egui::FontId, ink: Color32, max: f32, width: impl Fn(&str) -> f32)
    -> (egui::text::LayoutJob, Vec<(usize, bool)>)
{
    let mut job = egui::text::LayoutJob::default();
    job.wrap.max_width = max;
    let format = egui::TextFormat::simple(font, ink);
    let mut mapping = Vec::new();
    for (c, offset, rtl) in crate::rtl_text::display_wrapped_mapped(text, max, width) {
        job.append(c.encode_utf8(&mut [0; 4]), 0.0, format.clone());
        mapping.push((offset, rtl));
    }
    (job, mapping)
}

fn effective_highlight<'a>(h: &'a Highlight, palette: Option<&'a ActivePalette>) -> (&'a [Color32], f32) {
    if h.use_preset {
        if let Some(pal) = palette.filter(|p| !p.colors.is_empty()) {
            return (&pal.colors, pal.flow_speed);
        }
    }
    (&h.colors, h.flow_speed)
}

fn draw_on(
    ctx: &egui::Context,
    painter: &egui::Painter,
    scale: f32,
    position: Pos2,
    galley: Arc<egui::Galley>,
    map: &[(usize, bool)],
    line: &LyricsLine,
    surface: &Surface,
    fallback: Color32,
    state: &DrawState<'_>,
) {
    let p = ratio(state.now, line.t, state.end);
    let (timings, progress_source) = resolve_timings(line, surface, state);
    let hl_info = surface.highlight.as_ref().map(|h| {
        let (colors, flow_speed) = effective_highlight(h, state.palette);
        (h, colors, flow_speed)
    });
    let flowing = hl_info.is_some_and(|(h, colors, flow)| {
        flow > 0.0 && colors.len() > 1 && (matches!(h.mode, Mode::Line) || matches!(h.gradient_scope, GradientScope::Line))
    });
    let offset_track = state.allow_offset.then_some(surface.offset_y).flatten();
    let dynamic = state.allow_motion && (
        (state.now >= line.t && state.now < state.end
            && [surface.opacity, offset_track].into_iter().flatten().any(|t| matches!(t.driver, Driver::Line)))
        || (matches!(progress_source, Some(ProgressSource::Measured))
            && line.spans.iter().any(|s| state.now * 1000.0 >= s.start_ms as f32 && state.now * 1000.0 < s.end_ms as f32)
            && (surface.highlight.as_ref().is_some_and(|h| matches!(h.mode, Mode::Segment))
                || surface.opacity.is_some() || offset_track.is_some()))
        || (matches!(progress_source, Some(ProgressSource::Estimated))
            && state.now >= line.t && state.now < state.estimated_end)
        || flowing
    );
    if state.playing && dynamic {
        ctx.request_repaint_after(std::time::Duration::from_millis(33));
    }
    let base = surface.base.unwrap_or(fallback);
    let mut styled = (*galley).clone();
    let fallback_width = galley.size().x.max(1.0);
    for row in &mut styled.rows {
        let (row_min_x, row_span_x) = if row.visuals.mesh_bounds.is_positive() {
            (row.visuals.mesh_bounds.min.x, (row.visuals.mesh_bounds.max.x - row.visuals.mesh_bounds.min.x).max(1.0))
        } else {
            (0.0, fallback_width)
        };
        let mut vertex = row.visuals.glyph_vertex_range.start;
        for glyph in &row.glyphs {
            if glyph.uv_rect.is_nothing() { continue; }
            let (byte, rtl) = map.get(glyph.section_index as usize).copied().unwrap_or((usize::MAX, false));
            let seg = segment_position(&timings, byte, rtl);
            let opacity = surface.opacity.map_or(1.0, |t| t.sample(p, seg.map(|s| s.0), state.allow_motion));
            let dy = offset_track.map_or(0.0, |t| t.sample(p, seg.map(|s| s.0), state.allow_motion)) * scale;
            let glyph_left = glyph.pos.x;
            let glyph_width = glyph.advance_width.max(0.01);
            let Some(quad) = row.visuals.mesh.vertices.get_mut(vertex..vertex + 4) else { break; };
            for v in quad {
                let x = ((v.pos.x - glyph_left) / glyph_width).clamp(0.0, 1.0);
                let line_u = ((v.pos.x - row_min_x) / row_span_x).clamp(0.0, 1.0);
                let color = match hl_info {
                    Some((h, colors, flow)) if matches!(h.mode, Mode::Line) => {
                        let phase = if state.allow_motion && flow > 0.0 { (state.anim_time * flow * 0.16).rem_euclid(1.0) } else { 0.0 };
                        sample_highlight(colors, line_u, phase, flow)
                    }
                    Some((h, colors, flow)) if state.allow_motion && seg.is_some() => {
                        let (done, l, r) = seg.unwrap();
                        let sample = if rtl { 1.0 - x } else { x };
                        let reveal = if done >= 1.0 { 1.0 } else if done <= 0.0 { 0.0 }
                            else { (done + (0.5 - sample) * 2.0 * done.min(1.0 - done)).clamp(0.0, 1.0) };
                        let grad_u = match h.gradient_scope {
                            GradientScope::Segment => l + (r - l) * x,
                            GradientScope::Line => line_u,
                        };
                        let phase = if matches!(h.gradient_scope, GradientScope::Line) && flow > 0.0 {
                            (state.anim_time * flow * 0.16).rem_euclid(1.0)
                        } else {
                            0.0
                        };
                        let hi = sample_highlight(colors, grad_u, phase, if matches!(h.gradient_scope, GradientScope::Line) { flow } else { 0.0 });
                        blend(base, hi, reveal)
                    }
                    Some((h, colors, flow)) if line.spans.is_empty() && matches!(h.fallback, Fallback::Line) => {
                        let phase = if state.allow_motion && flow > 0.0 { (state.anim_time * flow * 0.16).rem_euclid(1.0) } else { 0.0 };
                        sample_highlight(colors, line_u, phase, flow)
                    }
                    _ => base,
                };
                v.color = color.gamma_multiply(opacity);
                v.pos.y += dy;
            }
            vertex += 4;
        }
        row.visuals.mesh_bounds = row.visuals.mesh.calc_bounds();
    }
    let styled = Arc::new(styled);
    let from = crate::skin_paint::shape_count(ctx, painter.layer_id());
    if let Some(outline) = &surface.outline {
        let d = outline.width * scale;
        for delta in [egui::vec2(-d, 0.0), egui::vec2(d, 0.0), egui::vec2(0.0, -d), egui::vec2(0.0, d)] {
            painter.galley_with_override_text_color(position + delta, styled.clone(), outline.color);
        }
    }
    painter.galley(position, styled, base);
    crate::skin_paint::tone_since(ctx, painter.layer_id(), from, crate::skin_paint::map_lyric_foreground);
}

/// Reuse the native text layout and replace only glyph color/position. Font UVs and clipping
/// stay in the ordinary Galley path. No repaint is requested unless a visible track is moving.
pub(crate) fn draw(
    card: &Card,
    position: Pos2,
    galley: Arc<egui::Galley>,
    map: &[(usize, bool)],
    line: &LyricsLine,
    surface: &Surface,
    fallback: Color32,
    state: &DrawState<'_>,
) {
    draw_on(card.ui.ctx(), &card.painter, card.s, position, galley, map, line, surface, fallback, state);
}

/// 设置页动态预览条：复用同一套 `draw_on` 引擎渲染原创示例歌词，让用户选色时即时看到真实效果。
pub(crate) fn draw_preview(
    ui: &mut egui::Ui,
    rect: Rect,
    surface: &Surface,
    palette: Option<&ActivePalette>,
    animate: bool,
    allow_offset: bool,
) {
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, rect.height() / 2.0, Color32::from_rgb(24, 27, 34));
    painter.rect_stroke(rect, rect.height() / 2.0, egui::Stroke::new(1.0_f32, Color32::from_white_alpha(24)), egui::StrokeKind::Inside);

    let sample_text = crate::tr!("听见风吹过海岸和远方的回声", "Hear the breeze across the quiet shore");
    let font = crate::theme::font(12.5, crate::theme::W::Semibold);
    let max_w = (rect.width() - 32.0).max(80.0);
    let (mut layout_job, map) = job(sample_text, font.clone(), Color32::WHITE, max_w, |s| {
        painter.layout_no_wrap(s.to_owned(), font.clone(), Color32::WHITE).size().x
    });
    layout_job.wrap.max_rows = 1;
    let galley = painter.layout_job(layout_job);
    let pos = Pos2::new(
        rect.center().x - galley.size().x * 0.5,
        rect.center().y - galley.size().y * 0.5,
    );

    // 构造带等距真实分段的原创示例句，4 秒循环一次。
    let mut spans = Vec::new();
    let chars: Vec<(usize, char)> = sample_text.char_indices().collect();
    let total = chars.len().max(1) as u32;
    let total_ms = 3600u32;
    for (idx, (byte, ch)) in chars.iter().enumerate() {
        let start_ms = (idx as u32) * total_ms / total;
        let end_ms = (((idx as u32) + 1) * total_ms / total).max(start_ms + 1);
        spans.push(crate::lyrics::TimedSpan {
            from: *byte,
            to: byte + ch.len_utf8(),
            start_ms,
            end_ms,
        });
    }
    let line = LyricsLine { t: 0.0, text: sample_text.to_owned(), spans };
    let t = ui.input(|i| i.time) as f32;
    let cycle = if animate { t.rem_euclid(4.4) } else { 2.2 };
    let state = DrawState {
        now: cycle.min(3.6),
        end: 3.6,
        estimated_end: 3.6,
        anim_time: if animate { t } else { 0.0 },
        playing: animate,
        allow_motion: true,
        allow_offset,
        palette,
    };
    draw_on(ui.ctx(), &painter, 1.0, pos, galley, &map, &line, surface, Color32::WHITE, &state);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lyrics_style_accepts_independent_combinations_and_legacy() {
        assert!(StylePack::decode(r##"{"active":"#AA00BB"}"##).is_ok());
        assert!(StylePack::decode(include_str!("../docs/plugins/examples/lyrics-style-high-contrast.json")).is_ok());
        let pack = StylePack::decode(r##"{"version":2,"island":{"base":"#DDDDDD","highlight":{"mode":"segment","colors":["#112233","#FF9900"]},"offsetY":{"from":0,"to":-2,"driver":"segment","easing":"pulse"}},"expanded":{"highlight":{"mode":"line","colors":["#FFFFFF"]},"outline":{"color":"#000000","width":1}}}"##).unwrap();
        assert!(matches!(pack.island.unwrap().highlight.unwrap().mode, Mode::Segment));
        assert!(matches!(pack.expanded.unwrap().highlight.unwrap().mode, Mode::Line));
        for invalid in [
            r#"{"version":3,"island":{}}"#,
            r#"{"version":2,"expanded":{}}"#,
            r#"{"version":2,"island":{"highlight":{"mode":"line","colors":[]}}}"#,
            r#"{"version":2,"island":{"offsetY":{"from":0,"to":50}}}"#,
            r#"{"active":null}"#,
            r##"{"active":"#AA00BB","allowCustomColor":true}"##,
            r##"{"version":2,"island":{"highlight":{"mode":"segment","colors":["#FFFFFF"],"usePreset":true}}}"##,
            r##"{"version":2,"presets":[{"id":"custom","label":"Bad","colors":["#FFFFFF"]}],"island":{"base":"#FFFFFF"}}"##,
            r##"{"version":2,"presets":[{"id":"a","label":"A","colors":["#FFFFFF"]}],"defaultPreset":"missing","island":{"base":"#FFFFFF"}}"##,
            r##"{"version":2,"island":{"highlight":{"mode":"line","colors":["#FFFFFF"],"flowSpeed":2.5}}}"##,
        ] {
            assert!(StylePack::decode(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn lyrics_style_uses_measured_spans_instead_of_guessing_by_default() {
        let mut line = LyricsLine {
            t: 1.0,
            text: "你 know".into(),
            spans: vec![
                crate::lyrics::TimedSpan { from: 0, to: 3, start_ms: 1000, end_ms: 1100 },
                crate::lyrics::TimedSpan { from: 4, to: 8, start_ms: 1500, end_ms: 2500 },
            ],
        };
        assert_eq!(segment_position(&segment_positions(&line, 1.5), 0, false).unwrap().0, 1.0);
        assert_eq!(segment_position(&segment_positions(&line, 1.2), 4, false).unwrap().0, 0.0);
        assert_eq!(segment_position(&segment_positions(&line, 2.0), 6, false).unwrap().0, 0.0);
        assert_eq!(segment_position(&segment_positions(&line, 2.0), 4, false).unwrap().0, 1.0);
        assert_eq!(segment_position(&segment_positions(&line, 2.0), 4, true).unwrap(), (1.0, 0.25, 0.0));
        assert_eq!(segment_position(&segment_positions(&line, 2.0), 3, false), None);
        line.spans.clear();
        assert_eq!(segment_position(&segment_positions(&line, 2.0), 0, false), None);
    }

    #[test]
    fn lyrics_style_distinguishes_measured_and_explicit_estimated_fallback() {
        let pack = StylePack::decode(r##"{
            "version": 2,
            "presets": [
                {"id": "rainbow", "label": "彩虹", "colors": ["#FF6086", "#FFE259", "#48CAFF"], "flowSpeed": 0.4},
                {"id": "sky", "label": "晴空蓝", "colors": ["#38BDF8"]}
            ],
            "defaultPreset": "rainbow",
            "allowCustomColor": true,
            "island": {
                "base": "#FFFFFF",
                "highlight": {"mode": "segment", "colors": ["#38BDF8"], "fallback": "estimated", "gradientScope": "line", "usePreset": true}
            },
            "expanded": {
                "base": "#FFFFFF",
                "highlight": {"mode": "segment", "colors": ["#38BDF8"]}
            }
        }"##).unwrap();
        let plain_lrc = LyricsLine { t: 10.0, text: "晚风轻吹".into(), spans: Vec::new() };
        let state = DrawState {
            now: 12.0,
            end: 40.0,
            estimated_end: 14.0,
            anim_time: 12.0,
            playing: true,
            allow_motion: true,
            allow_offset: true,
            palette: None,
        };
        // island 显式声明 fallback: estimated → 产生 Estimated 进度（不写入 spans）
        let (est_timings, est_src) = resolve_timings(&plain_lrc, pack.island.as_ref().unwrap(), &state);
        assert_eq!(est_src, Some(ProgressSource::Estimated));
        assert!(plain_lrc.spans.is_empty());
        assert_eq!(segment_position(&est_timings, 0, false).unwrap().0, 1.0);
        assert_eq!(segment_position(&est_timings, 9, false).unwrap().0, 0.0);

        // expanded 默认 fallback: none → 不估算进度
        let (none_timings, none_src) = resolve_timings(&plain_lrc, pack.expanded.as_ref().unwrap(), &state);
        assert_eq!(none_src, None);
        assert!(none_timings.is_empty());

        // 纯文本（allow_motion = false）→ 即使 fallback: estimated 也不产生动画
        let unsynced = DrawState { allow_motion: false, ..state };
        assert_eq!(resolve_timings(&plain_lrc, pack.island.as_ref().unwrap(), &unsynced).1, None);

        // 预设与自定义色号解析
        let def = pack.resolve_palette(None, None).unwrap();
        assert_eq!(def.colors.len(), 3);
        assert!((def.flow_speed - 0.4).abs() < 0.001);
        let custom = pack.resolve_palette(Some("custom"), Some(Color32::from_rgb(10, 20, 30))).unwrap();
        assert_eq!(custom.colors, vec![Color32::from_rgb(10, 20, 30)]);
        assert_eq!(custom.flow_speed, 0.0);
    }
}
