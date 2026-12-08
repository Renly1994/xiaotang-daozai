//! Taskbar-only metrics. DIP values are independent of the island's user zoom.
use eframe::egui;

/// Matches the original strip's resting alpha (156/255).
pub const DEFAULT_BACKGROUND_OPACITY: u8 = 61;
pub(crate) const RESIDENT_PADDING: f32 = 6.0;
// Match the floating pill's spacing hierarchy; glyph-to-value gaps live inside a slot.
pub(crate) const RESIDENT_GAP: f32 = 12.0;
pub(crate) const RELATED_GAP: f32 = 8.0;
pub(crate) const ICON_GAP: f32 = 5.0;
pub(crate) const VALUE_SIZE: f32 = 18.0;
pub(crate) const UNIT_SIZE: f32 = 14.0;
pub(crate) const ICON_SIZE: f32 = 20.0;

/// A single galley preserves a reading's identity while giving its unit less weight.
/// All painters anchor the main digits to the same baseline, even for missing values.
fn value_galley(c:&crate::paint::Card,text:&str,color:egui::Color32)->std::sync::Arc<egui::Galley> {
    let unit=["℃","°C","°F","%","°"].into_iter().find(|unit|text.ends_with(unit));
    let number=unit.map_or(text,|unit|&text[..text.len()-unit.len()]);
    let mut job=egui::text::LayoutJob::default();
    job.append(number,0.0,egui::TextFormat {font_id:c.font(VALUE_SIZE,crate::theme::W::Semibold),color,..Default::default()});
    if let Some(unit)=unit {
        job.append(unit,0.0,egui::TextFormat {font_id:c.font(UNIT_SIZE,crate::theme::W::Regular),color:crate::paint::alpha(color,0.85),..Default::default()});
    }
    c.painter.layout_job(job)
}
pub(crate) fn value_width(c:&crate::paint::Card,text:&str,reserve:&str)->f32 {
    value_galley(c,text,egui::Color32::WHITE).size().x.max(value_galley(c,reserve,egui::Color32::WHITE).size().x)/c.s
}
pub(crate) fn paint_value(c:&crate::paint::Card,x:f32,cy:f32,text:&str,reserve:&str,color:egui::Color32) {
    let g=value_galley(c,text,color);
    let zero=c.galley("0",VALUE_SIZE,crate::theme::W::Semibold,color);
    let baseline=zero.rows[0].glyphs[0].pos.y-zero.mesh_bounds.center().y;
    let ascent=g.rows.first().and_then(|row|row.glyphs.first()).map_or(0.0,|glyph|glyph.pos.y);
    let dx=value_width(c,text,reserve)*c.s-g.size().x;
    c.painter.galley(c.pos(x,cy)+egui::vec2(dx,baseline-ascent),g,color);
}

/// Keep the expanded body over the actual taskbar slot, using the existing safe canvas
/// travel limits. This affects native placement only; the saved position is unchanged.
pub fn floating_offset(
    bounds: crate::display_layout::Bounds,
    scale: f32,
    width: f32,
    center: f32,
) -> Option<f32> {
    if !scale.is_finite() || scale <= 0.0 || !center.is_finite() || bounds.right <= bounds.left {
        return None;
    }
    let middle = (bounds.left as f64 + bounds.right as f64) * 0.5;
    let travel = ((bounds.right as f64 - bounds.left as f64) * 0.5
        - crate::display_layout::horizontal_half_extent(width) as f64 * scale as f64)
        .max(0.0);
    Some(if travel > 0.0 {
        ((center as f64 - middle) / travel).clamp(-1.0, 1.0) as f32
    } else {
        0.0
    })
}

/// Map the desired taskbar center into the existing side-window travel range,
/// clamping against the actual expanded page height including shadow margins.
pub fn side_floating_offset(bounds:crate::display_layout::Bounds,scale:f32,height:f32,center:f32)->Option<f32> {
    if !scale.is_finite()||scale<=0.0||!height.is_finite()||height<=0.0||!center.is_finite()||bounds.bottom<=bounds.top{return None;}
    let middle=(bounds.top as f64+bounds.bottom as f64)/2.0;
    let span=(bounds.bottom as f64-bounds.top as f64)/2.0;
    let native_travel=(span-crate::side_dock::SIDE_HALF_EXTENT as f64*scale as f64).max(0.0);
    let visible_travel=(span-(height as f64/2.0+24.0).max(crate::side_dock::SIDE_HALF_EXTENT as f64)*scale as f64).max(0.0);
    Some(if native_travel>0.0{((center as f64-middle).clamp(-visible_travel,visible_travel)/native_travel) as f32}else{0.0})
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}
impl Theme {
    pub fn key(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }
    pub fn parse(value: &str) -> Self {
        match value {
            "light" => Self::Light,
            "dark" => Self::Dark,
            _ => Self::System,
        }
    }
    pub fn dark(self) -> bool {
        match self {
            Self::Light => false,
            Self::Dark => true,
            Self::System => system_dark(),
        }
    }
}

fn system_dark() -> bool {
    #[cfg(windows)]
    {
        use windows::{core::w, Win32::System::Registry::*};
        let mut light = 0u32;
        let mut size = 4u32;
        unsafe {
            let _ = RegGetValueW(
                HKEY_CURRENT_USER,
                w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
                w!("SystemUsesLightTheme"),
                RRF_RT_REG_DWORD,
                None,
                Some((&mut light as *mut u32).cast()),
                Some(&mut size),
            );
        }
        light == 0
    }
    #[cfg(not(windows))]
    {
        true
    }
}

/// Physical Explorer edge; never persisted as the user's ordinary island dock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TaskbarEdge { Top, #[default] Bottom, Left, Right }
impl TaskbarEdge {
    pub fn vertical(self)->bool {matches!(self,Self::Left|Self::Right)}
    pub fn dock(self)->crate::model::Dock {match self {Self::Top=>crate::model::Dock::Top,Self::Bottom=>crate::model::Dock::Bottom,Self::Left=>crate::model::Dock::Left,Self::Right=>crate::model::Dock::Right}}
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spec {
    pub edge: TaskbarEdge,
    pub dpi_scale: f32,
    /// Physical thickness; vertical taskbars use this as bitmap width.
    pub height_px: u32,
    /// Available length along the taskbar (legacy field name).
    pub max_width_px: u32,
    pub theme: Theme,
    pub hovered: bool,
    pub pressed: bool,
}

impl Spec {
    pub fn fill(self, hover: f32) -> egui::Color32 {
        self.fill_with_opacity(hover, DEFAULT_BACKGROUND_OPACITY)
    }
    pub fn fill_with_opacity(self, hover: f32, opacity: u8) -> egui::Color32 {
        let base = f32::from(opacity.min(100)) * 255.0 / 100.0;
        let feedback = if self.pressed {205.0 / 156.0} else {1.0 + hover.clamp(0.0, 1.0) * 25.0 / 156.0};
        let alpha = (base * feedback).round().clamp(0.0, 255.0) as u8;
        if self.theme.dark() {
            egui::Color32::from_rgba_unmultiplied(25, 27, 32, alpha)
        } else {
            egui::Color32::from_rgba_unmultiplied(248, 249, 252, alpha)
        }
    }
    pub fn border(self) -> egui::Color32 {
        self.border_with_opacity(DEFAULT_BACKGROUND_OPACITY)
    }
    pub fn border_with_opacity(self, opacity: u8) -> egui::Color32 {
        let color = if self.theme.dark() {
            egui::Color32::from_white_alpha(34)
        } else {
            egui::Color32::from_black_alpha(30)
        };
        color.gamma_multiply((f32::from(opacity) / f32::from(DEFAULT_BACKGROUND_OPACITY)).clamp(0.0, 1.0))
    }

    pub fn corner_radius_px(self) -> f32 {
        (8.0 * self.dpi_scale).min(self.height_px as f32 * 0.25)
    }

    pub fn height_dip(self) -> f32 {
        self.height_px as f32 / self.dpi_scale
    }
    pub fn width_dip(self) -> f32 {
        self.max_width_px as f32 / self.dpi_scale
    }
}

pub fn native_height(bar_height: i32, dpi: u32) -> Option<u32> {
    if dpi == 0 || bar_height <= 0 {
        return None;
    }
    let scale = dpi as f32 / 96.0;
    let height = (bar_height as f32 - 8.0 * scale).min(40.0 * scale).round();
    (height >= 20.0 * scale).then_some(height as u32)
}

#[derive(Debug)]
pub struct Frame {
    pub bounds: egui::Rect,
    pub content_clip: Vec<crate::app::GlassShape>,
    pub size_px: [u32; 2],
    pub visible_items: usize,
    pub total_items: usize,
    pub hits: Vec<Hit>,
    pub animated: bool,
}

#[derive(Clone,Debug,PartialEq)]
pub enum NoticeOp {Dismiss,Primary,Secondary,Details,Volume(u32),VolumeStep(i32),ToggleMute,Unread,Health(usize),Messenger(usize),Plugin(String,String),Resident(usize),Lyrics(String)}
#[derive(Clone,Debug,PartialEq)]
pub struct Action {pub key:String,pub op:NoticeOp}
#[derive(Clone,Debug)]
pub struct Hit {pub rect:egui::Rect,pub action:Action}

#[derive(Clone, Debug)]
pub(crate) struct Prefix {
    pub count: usize,
    pub width: f32,
    pub overflow: bool,
}

pub(crate) fn fit_prefix(widths: &[f32], gaps: &[f32], max_width: f32) -> Option<Prefix> {
    const PAD: f32 = RESIDENT_PADDING;
    const GAP: f32 = RESIDENT_GAP;
    const MORE: f32 = 20.0;
    if !max_width.is_finite() || max_width < 28.0 {
        return None;
    }
    let mut used = PAD * 2.0;
    for (index, &width) in widths.iter().enumerate() {
        let next = used + if index == 0 { 0.0 } else { gaps.get(index-1).copied().unwrap_or(GAP) } + width;
        let reserve = if index + 1 < widths.len() {
            GAP + MORE
        } else {
            0.0
        };
        if next + reserve > max_width {
            return Some(Prefix {
                count: index,
                width: (used + if index > 0 { GAP } else { 0.0 } + MORE).min(max_width),
                overflow: true,
            });
        }
        used = next;
    }
    Some(Prefix {
        count: widths.len(),
        width: used.max(28.0),
        overflow: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn vertical_expanded_pages_and_shadows_stay_in_work_area_at_both_extremes() {
        let bounds=crate::display_layout::Bounds{left:-1920,top:-200,right:640,bottom:1240};
        for scale in [0.8,1.0,1.5,2.0] {for height in [140.0,330.0,380.0] {for desired in [-500.0,100.0,1800.0] {
            let offset=side_floating_offset(bounds,scale,height,desired).unwrap();
            let (_,y)=crate::display_layout::side_origin(bounds,crate::model::Dock::Left,(500.0,600.0),crate::side_dock::SIDE_HALF_EXTENT,scale,offset).unwrap();
            let center=y as f32+300.0*scale;
            assert!(center-(height/2.0+24.0)*scale>=bounds.top as f32-1.0);
            assert!(center+(height/2.0+24.0)*scale<=bounds.bottom as f32+1.0);
        }}}
        assert!(side_floating_offset(bounds,0.0,200.0,10.0).is_none());
    }
    #[test]
    fn taskbar_group_spacing_fits_exact_budget_without_losing_a_whole_item() {
        let all=fit_prefix(&[40.0,50.0,60.0],&[12.0,8.0],182.0).unwrap();
        assert_eq!(all.count,3);assert_eq!(all.width,182.0);assert!(!all.overflow);
        let overflow=fit_prefix(&[40.0,50.0,60.0],&[12.0,8.0],181.0).unwrap();
        assert_eq!(overflow.count,2);assert!(overflow.overflow);assert!(overflow.width<=181.0);
    }
    #[test]
    fn taskbar_readings_keep_a_shared_baseline_and_stable_digit_slots() {
        let ctx=egui::Context::default();crate::theme::load_fonts(&ctx);
        for dpi in [0.8,1.0,1.25,1.5,2.0] {
            let mut raw=egui::RawInput{screen_rect:Some(egui::Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(600.0,60.0))),..Default::default()};
            raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point=Some(dpi);
            let output=ctx.run(raw,|ctx| {egui::CentralPanel::default().show(ctx,|ui| {
                let c=crate::paint::Card::new(ui,egui::pos2(10.0,10.0),ui.max_rect());
                let slot=value_width(&c,"88%","88%");
                for value in ["1%","9%","11%","99%"] {assert_eq!(value_width(&c,value,"88%"),slot);}
                for (i,text) in ["24.7℃","31%","9%","-5°","—"].into_iter().enumerate() {
                    paint_value(&c,100.0*i as f32,15.0,text,"",egui::Color32::WHITE);
                }
            });});
            let texts:Vec<_>=output.shapes.iter().filter_map(|s|match &s.shape {egui::Shape::Text(t)=>Some((s.clip_rect,t)),_=>None}).collect();
            assert_eq!(texts.len(),5);
            let baseline=|text:&egui::epaint::TextShape|text.pos.y+text.galley.rows[0].glyphs[0].pos.y;
            let expected=baseline(texts[0].1);
            for (clip,text) in texts {
                assert!((baseline(text)-expected).abs()<0.01);
                assert!(clip.expand(1.0).contains_rect(text.visual_bounding_rect()));
                if text.galley.text()!="—" {
                    let sections=&text.galley.job.sections;
                    assert_eq!(sections.len(),2);
                    assert!(sections[0].format.font_id.size>sections[1].format.font_id.size);
                }
            }
        }
    }
    #[test]
    fn taskbar_background_opacity_preserves_old_style_and_never_fades_foreground() {
        for theme in [Theme::Light, Theme::Dark] {
            let mut spec = Spec {edge:crate::taskbar_layout::TaskbarEdge::Bottom, dpi_scale:1.0,height_px:40,max_width_px:600,theme,hovered:false,pressed:false};
            assert_eq!(spec.fill(0.0).a(), 156);
            assert_eq!(spec.border().a(), if theme.dark(){34}else{30});
            for pressed in [false, true] {
                spec.pressed=pressed;
                for hover in [0.0, 0.5, 1.0] {
                    assert_eq!(spec.fill_with_opacity(hover, 0), egui::Color32::TRANSPARENT);
                    assert_eq!(spec.border_with_opacity(0), egui::Color32::TRANSPARENT);
                    assert_eq!(spec.fill_with_opacity(hover, 100).a(),255);
                    let alphas: Vec<_>=(0..=100).map(|opacity|spec.fill_with_opacity(hover, opacity).a()).collect();
                    assert!(alphas.windows(2).all(|w|w[0]<=w[1]));
                }
            }
        }
    }
    #[test]
    fn taskbar_expanded_center_follows_slot_and_clamps_to_work_area() {
        let bounds = crate::display_layout::Bounds {
            left: 0,
            top: 0,
            right: 2560,
            bottom: 1392,
        };
        for scale in [0.8_f32, 1.0, 1.4, 2.0] {
            for width in [crate::app::WIN_W, 900.0] {
                let half = crate::display_layout::horizontal_half_extent(width) * scale;
                for center in [0.0_f32, 800.0, 1280.0, 1988.0, 2560.0] {
                    let offset = floating_offset(bounds, scale, width, center).unwrap();
                    let origin = crate::display_layout::horizontal_origin_for_width(
                        bounds,
                        crate::model::Dock::Bottom,
                        scale,
                        offset,
                        width,
                    )
                    .unwrap();
                    let actual = origin.0 as f32 + width * scale * 0.5;
                    let expected = center.clamp(half, 2560.0 - half);
                    assert!(
                        (actual - expected).abs() <= 1.0,
                        "{center} at {scale}: {actual} != {expected}"
                    );
                }
            }
        }
    }
    #[test]
    fn native_height_tracks_dpi_without_user_zoom() {
        for dpi in [96, 120, 144, 192] {
            let scale = dpi as f32 / 96.0;
            assert_eq!(
                native_height((48.0 * scale) as i32, dpi),
                Some((40.0 * scale) as u32)
            );
        }
        assert_eq!(native_height(32, 96), Some(24));
    }
    #[test]
    fn overflow_retains_whole_prefix_and_a_clickable_more_entry() {
        let all = fit_prefix(&[40.0, 50.0, 60.0], &[], 250.0).unwrap();
        assert_eq!(all.count, 3);
        assert!(!all.overflow);
        let some = fit_prefix(&[40.0, 50.0, 60.0], &[], 130.0).unwrap();
        assert_eq!(some.count, 1);
        assert!(some.overflow);
        assert!(some.width <= 130.0);
        let only = fit_prefix(&[80.0], &[], 28.0).unwrap();
        assert_eq!(only.count, 0);
        assert!(only.overflow);
        assert_eq!(only.width, 28.0);
        assert!(fit_prefix(&[40.0], &[], 27.0).is_none());
    }
    #[test]
    fn themes_round_trip_and_old_config_uses_system() {
        for theme in [Theme::System, Theme::Light, Theme::Dark] {
            assert_eq!(Theme::parse(theme.key()), theme);
        }
        assert_eq!(Theme::parse(""), Theme::System);
    }
}
