use super::*;
use crate::{
    extras::{
        page_visibility_action, settings_apply_style, settings_card, settings_control_row,
        settings_hint, settings_label, PAGE_VISIBILITY_ACTION_WIDTH, SETTINGS_SWITCH_W,
    },
    paint::{self, Card, H},
    settings_theme::color,
    theme::{self, W},
};
use eframe::egui::{self, Color32};
#[path = "plugin_feedback_ui.rs"]
mod plugin_feedback_ui;
use plugin_feedback_ui::plugin_feedback;
#[path = "script_settings_ui.rs"]
mod script_settings_ui;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SettingsNavigation {
    Tab(usize),
    Plugin(String),
    OpenStatus(String),
}

const COVERS: &str = "settings-plugin-covers";
type CoverCache = std::collections::VecDeque<(egui::Id, Option<egui::TextureHandle>)>;

fn forget_covers(ui: &egui::Ui) {
    ui.data_mut(|data| data.remove::<CoverCache>(egui::Id::new(COVERS)));
}

/// 插件封面，按 16:9 居中裁切。`muted` 用于已停用的插件：去色后淡化到 45%，
/// 不同风格的封面停用后都会往卡片底色靠，看起来是同一种褪掉的样子。
fn plugin_cover(
    ui: &mut egui::Ui,
    key: egui::Id,
    width: f32,
    radius: egui::CornerRadius,
    placeholder: &str,
    muted: bool,
    load: impl FnOnce() -> Option<std::result::Result<Vec<u8>, ()>>,
) -> bool {
    let key = if muted { key.with("muted") } else { key };
    let size = egui::vec2(width, width * 9.0 / 16.0);
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let cache_id = egui::Id::new(COVERS);
    let cached = ui.data_mut(|data| {
        let cache = data.get_temp_mut_or_default::<CoverCache>(cache_id);
        let index = cache.iter().position(|(id, _)| *id == key)?;
        let entry = cache.remove(index)?;
        let texture = entry.1.clone();
        cache.push_front(entry);
        Some(texture)
    });
    if !ui.is_rect_visible(rect) {
        return cached.is_some_and(|texture| texture.is_some());
    }
    let frame = ui.ctx().cumulative_pass_nr();
    let queued = cached.is_none()
        && !ui.data_mut(|data| {
            let budget = data.get_temp_mut_or_default::<(u64, u8)>(cache_id.with("decode"));
            if budget.0 != frame {
                *budget = (frame, 0);
            }
            if budget.1 == 2 {
                return false;
            }
            budget.1 += 1;
            true
        });
    let mut pending = queued;
    let texture = if queued {
        ui.ctx().request_repaint();
        None
    } else {
        cached.unwrap_or_else(|| {
            let Some(result) = load() else {
                pending = true;
                return None;
            };
            let texture = result.ok().and_then(|png| {
                let image =
                    image::load_from_memory_with_format(&png, image::ImageFormat::Png).ok()?;
                let (w, h) = (image.width(), image.height());
                let crop_w = w.min((h * 16 / 9).max(1));
                let crop_h = h.min((w * 9 / 16).max(1));
                let mut pixels = image
                    .crop_imm((w - crop_w) / 2, (h - crop_h) / 2, crop_w, crop_h)
                    .thumbnail(768, 432)
                    .to_rgba8();
                if muted {
                    for pixel in pixels.pixels_mut() {
                        let [r, g, b, _] = pixel.0;
                        let gray = (0.299 * f32::from(r) + 0.587 * f32::from(g) + 0.114 * f32::from(b))
                            .round() as u8;
                        pixel.0[..3].fill(gray);
                    }
                }
                let size = [pixels.width() as usize, pixels.height() as usize];
                let image = egui::ColorImage::from_rgba_unmultiplied(size, pixels.as_raw());
                Some(
                    ui.ctx()
                        .load_texture("plugin-cover", image, egui::TextureOptions::LINEAR),
                )
            });
            ui.data_mut(|data| {
                let cache = data.get_temp_mut_or_default::<CoverCache>(cache_id);
                cache.push_front((key, texture.clone()));
                cache.truncate(32);
            });
            texture
        })
    };
    if texture.is_none() || !muted {
        ui.painter().rect_filled(
            rect,
            radius,
            color(
                ui.ctx(),
                Color32::from_rgb(45, 45, 50),
                Color32::from_rgb(233, 236, 241),
            ),
        );
    }
    if let Some(texture) = texture {
        let image = egui::Image::new(&texture).corner_radius(radius);
        let image = if muted {
            image.tint(Color32::from_white_alpha(115))
        } else {
            image
        };
        image.paint_at(ui, rect);
        true
    } else {
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            if pending {
                crate::tr!("正在加载封面…", "Loading cover…")
            } else {
                placeholder
            },
            egui::FontId::proportional(if width < 100.0 { 10.0 } else { 11.5 }),
            color(ui.ctx(), Color32::from_gray(170), Color32::from_gray(92)),
        );
        false
    }
}

fn plugin_accent(ui: &egui::Ui) -> Color32 {
    color(
        ui.ctx(),
        Color32::from_rgb(140, 127, 208),
        Color32::from_rgb(91, 80, 140),
    )
}

fn muted_color(ui: &egui::Ui) -> Color32 {
    color(ui.ctx(), Color32::from_gray(160), Color32::from_rgb(92, 101, 117))
}

fn line_color(ui: &egui::Ui) -> Color32 {
    color(
        ui.ctx(),
        Color32::from_rgb(58, 58, 63),
        Color32::from_rgb(224, 227, 234),
    )
}

fn card_color(ui: &egui::Ui) -> Color32 {
    color(ui.ctx(), Color32::from_rgb(35, 35, 38), Color32::WHITE)
}

fn warn_color(ui: &egui::Ui) -> Color32 {
    color(
        ui.ctx(),
        Color32::from_rgb(238, 181, 91),
        Color32::from_rgb(139, 88, 12),
    )
}

/// 插件提供的设置项，不论落在哪个设置页（待办、日程、外观材质……），标题旁都用它标出来源。
/// 新增插件设置入口时也调用这里，不单独画。
pub(crate) fn plugin_tag(ui: &mut egui::Ui) {
    small_tag(ui, crate::tr!("插件", "Plugin"));
}

pub(crate) fn sidebar_plugin_tag(ui: &egui::Ui, row: egui::Rect) {
    let (galley, fg, bg) = tag_style(ui, crate::tr!("插件", "Plugin"));
    let size = galley.size() + egui::vec2(12.0, 2.0);
    let center = egui::pos2(row.right() - 7.0 - size.x / 2.0, row.center().y);
    paint_tag(ui, egui::Rect::from_center_size(center, size), galley, fg, bg);
}

/// 名称旁的小标签，例如「官方」「验收样例」「插件」。高度贴着文字，不撑高标题行。
fn small_tag(ui: &mut egui::Ui, label: &str) {
    let (galley, fg, bg) = tag_style(ui, label);
    let size = galley.size() + egui::vec2(12.0, 2.0);
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    paint_tag(ui, rect, galley, fg, bg);
}

fn tag_style(ui: &egui::Ui, label: &str) -> (std::sync::Arc<egui::Galley>, Color32, Color32) {
    let ctx = ui.ctx().clone();
    let fg = color(&ctx, Color32::from_rgb(215, 201, 252), Color32::from_rgb(91, 80, 140));
    let bg = color(&ctx, Color32::from_rgb(57, 49, 81), Color32::from_rgb(237, 232, 249));
    let galley = ui.fonts(|fonts| {
        fonts.layout_no_wrap(label.to_owned(), egui::FontId::proportional(10.5), fg)
    });
    (galley, fg, bg)
}

fn paint_tag(
    ui: &egui::Ui, rect: egui::Rect, galley: std::sync::Arc<egui::Galley>, fg: Color32, bg: Color32,
) {
    ui.painter().rect_filled(rect, 4.0, bg);
    let pos = rect.min + egui::vec2(6.0, 1.0);
    ui.painter().galley(pos, galley.clone(), fg);
    ui.painter().galley(pos + egui::vec2(0.3, 0.0), galley, fg);
}

/// 两段或多段的切换条。返回被点中的序号。`dots` 为真的一段右上角带一个紫点。
fn segmented(
    ui: &mut egui::Ui,
    id: &str,
    options: &[String],
    selected: usize,
    dots: &[bool],
    size: f32,
) -> Option<usize> {
    segmented_counts(ui, id, options, &[], selected, dots, size)
}

/// 切换条，`counts` 里的数字用小一号的弱化颜色跟在名字后面。
fn segmented_counts(
    ui: &mut egui::Ui,
    id: &str,
    options: &[String],
    counts: &[Option<usize>],
    selected: usize,
    dots: &[bool],
    size: f32,
) -> Option<usize> {
    let ctx = ui.ctx().clone();
    let mut chosen = None;
    egui::Frame::new()
        .fill(color(&ctx, Color32::from_rgb(26, 26, 30), Color32::from_rgb(240, 241, 245)))
        .stroke(egui::Stroke::new(1.0, color(&ctx, Color32::from_rgb(46, 46, 52), Color32::from_rgb(230, 232, 238))))
        .corner_radius(9.0)
        .inner_margin(egui::Margin::same(3))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                // 放在右对齐的标题行时，egui 会从右往左排；倒着画，保证第一项始终在左边。
                let mut order: Vec<_> = options.iter().enumerate().collect();
                if ui.layout().prefer_right_to_left() {
                    order.reverse();
                }
                for (index, option) in order {
                    let on = index == selected;
                    let font = egui::FontId::proportional(size);
                    let text_color = if on {
                        color(&ctx, Color32::WHITE, Color32::from_rgb(29, 34, 48))
                    } else {
                        muted_color(ui)
                    };
                    let galley = ui.fonts(|fonts| fonts.layout_no_wrap(option.clone(), font, text_color));
                    let count_color = muted_color(ui);
                    let count = counts.get(index).copied().flatten().map(|count| {
                        ui.fonts(|fonts| {
                            fonts.layout_no_wrap(
                                count.to_string(),
                                egui::FontId::proportional(size - 2.0),
                                count_color,
                            )
                        })
                    });
                    let dot = dots.get(index).copied().unwrap_or(false);
                    let count_w = count.as_ref().map_or(0.0, |count| count.size().x + 5.0);
                    let extra = if dot { 10.0 } else { 0.0 } + count_w;
                    let pad = if size < 13.0 { 10.0 } else { 14.0 };
                    let height = if size < 13.0 { 22.0 } else { 26.0 };
                    let desired = egui::vec2(galley.size().x + pad * 2.0 + extra, height);
                    let (rect, _) = ui.allocate_exact_size(desired, egui::Sense::hover());
                    let response = ui.interact(rect, egui::Id::new((id, index)), egui::Sense::click());
                    response.widget_info(|| {
                        egui::WidgetInfo::selected(egui::WidgetType::Button, true, on, option)
                    });
                    if on {
                        ui.painter().rect_filled(
                            rect.translate(egui::vec2(0.0, 1.0)),
                            7.0,
                            Color32::from_black_alpha(18),
                        );
                        ui.painter().rect_filled(
                            rect,
                            7.0,
                            color(&ctx, Color32::from_rgb(56, 56, 63), Color32::WHITE),
                        );
                    } else if response.hovered() {
                        ui.painter().rect_filled(
                            rect,
                            7.0,
                            color(&ctx, Color32::from_rgb(38, 38, 44), Color32::from_rgb(232, 234, 239)),
                        );
                    }
                    if response.has_focus() {
                        ui.painter().rect_stroke(
                            rect,
                            7.0,
                            egui::Stroke::new(1.0, plugin_accent(ui)),
                            egui::StrokeKind::Inside,
                        );
                    }
                    let text_pos = egui::pos2(rect.left() + pad, rect.center().y - galley.size().y / 2.0);
                    if on {
                        // 选中项加粗：同一行文字叠一像素绘制，宽度不跳动。
                        ui.painter().galley(text_pos + egui::vec2(0.35, 0.0), galley.clone(), text_color);
                    }
                    let text_w = galley.size().x;
                    ui.painter().galley(text_pos, galley, text_color);
                    if let Some(count) = count {
                        let pos = egui::pos2(
                            text_pos.x + text_w + 5.0,
                            rect.center().y - count.size().y / 2.0,
                        );
                        ui.painter().galley(pos, count, muted_color(ui));
                    }
                    if dot {
                        ui.painter().circle_filled(
                            egui::pos2(rect.right() - pad - 3.0, rect.center().y),
                            3.5,
                            plugin_accent(ui),
                        );
                    }
                    if response.clicked() {
                        chosen = Some(index);
                    }
                }
            });
        });
    chosen.filter(|&index| index != selected)
}

const PLUGIN_SWITCH_WIDTH: f32 = 38.0;

/// 插件开关统一用紫色表示开启、灰色表示关闭。
fn plugin_switch(ui: &mut egui::Ui, id: &str, on: bool, label: &str) -> bool {
    plugin_switch_sized(ui, id, on, label, egui::vec2(PLUGIN_SWITCH_WIDTH, 22.0))
}

fn plugin_switch_sized(ui: &mut egui::Ui, id: &str, on: bool, label: &str, size: egui::Vec2) -> bool {
    let (_, rect) = ui.allocate_space(size);
    let radius = size.y / 2.0;
    let response = ui.interact(
        rect,
        egui::Id::new(("settings-plugin-switch", id)),
        egui::Sense::click(),
    );
    response
        .widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Checkbox, true, on, label));
    let t = ui
        .ctx()
        .animate_bool_with_time(response.id.with("t"), on, 0.15);
    let off = color(
        ui.ctx(),
        Color32::from_gray(86),
        Color32::from_rgb(203, 207, 214),
    );
    ui.painter()
        .rect_filled(rect, radius, paint::mix(off, plugin_accent(ui), t));
    if response.has_focus() {
        ui.painter().rect_stroke(
            rect.expand(2.0),
            radius + 2.0,
            egui::Stroke::new(1.0, plugin_accent(ui)),
            egui::StrokeKind::Outside,
        );
    }
    let x = egui::lerp((rect.left() + radius)..=(rect.right() - radius), t);
    ui.painter()
        .circle_filled(egui::pos2(x, rect.center().y), radius - 3.0, Color32::WHITE);
    response.on_hover_text(label).clicked()
}

pub(crate) fn plugin_setting_switch_row(
    ui: &mut egui::Ui,
    id: &str,
    title: &str,
    description: &str,
    on: bool,
    tagged: bool,
) -> bool {
    ui.horizontal(|ui| {
        let text_width =
            (ui.available_width() - PLUGIN_SWITCH_WIDTH - ui.spacing().item_spacing.x).max(0.0);
        ui.vertical(|ui| {
            ui.set_max_width(text_width);
            ui.horizontal(|ui| {
                ui.scope(|ui| {
                    if tagged {
                        ui.set_max_width((ui.available_width() - 44.0).max(0.0));
                    }
                    ui.add(egui::Label::new(title).truncate()).on_hover_text(title);
                });
                if tagged { plugin_tag(ui); }
            });
            settings_hint(ui, description);
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            plugin_switch(ui, id, on, title)
        })
        .inner
    })
    .inner
}

/// 已安装列表里的「路径」：显示设置归属，点一下就是前往设置。
fn path_button(ui: &mut egui::Ui, text: &str, warn: bool, tip: &str) -> bool {
    let base = if warn { warn_color(ui) } else { muted_color(ui) };
    let id = ui.id().with(("plugin-path", text));
    let hovered = ui.ctx().animate_bool_with_time(id, ui.ctx().read_response(id).is_some_and(|r| r.hovered()), 0.1);
    let tint = paint::mix(base, plugin_accent(ui), if warn { 0.0 } else { hovered });
    let galley = ui.fonts(|fonts| {
        fonts.layout_no_wrap(text.to_owned(), egui::FontId::proportional(12.0), tint)
    });
    let (rect, _) = ui.allocate_exact_size(galley.size(), egui::Sense::hover());
    let response = ui
        .interact(rect, id, egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Link, true, text));
    ui.painter().galley(rect.min, galley, tint);
    if response.has_focus() {
        ui.painter().rect_stroke(
            rect.expand(2.0),
            3.0,
            egui::Stroke::new(1.0, plugin_accent(ui)),
            egui::StrokeKind::Outside,
        );
    }
    response.on_hover_text(tip).clicked()
}

/// 弹窗里的大号选项：粗体标题加一行后果说明，整块可点。
fn option_card(ui: &mut egui::Ui, title: &str, detail: &str, danger: bool) -> bool {
    let ctx = ui.ctx().clone();
    let id = ui.id().with(("plugin-option", title));
    let hovered = ctx.read_response(id).is_some_and(|r| r.hovered());
    let frame = egui::Frame::new()
        .fill(card_color(ui))
        .stroke(egui::Stroke::new(
            1.0,
            if hovered { plugin_accent(ui) } else { line_color(ui) },
        ))
        .corner_radius(9.0)
        .inner_margin(egui::Margin::symmetric(12, 9))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 2.0;
            let title_color = if danger {
                color(&ctx, Color32::from_rgb(240, 138, 128), Color32::from_rgb(180, 55, 44))
            } else {
                ui.visuals().strong_text_color()
            };
            ui.add(
                egui::Label::new(egui::RichText::new(title).strong().color(title_color))
                    .selectable(false),
            );
            ui.add(
                egui::Label::new(egui::RichText::new(detail).size(12.0).color(muted_color(ui)))
                    .selectable(false)
                    .wrap(),
            );
        });
    let response = ui
        .interact(frame.response.rect, id, egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, title));
    response.clicked()
}

/// 设置归属在界面上的名字，顺序与设置侧栏一致。
fn owners() -> [(&'static str, &'static str); 9] {[
    ("appearance", crate::tr!("外观", "Appearance")),
    ("pages", crate::tr!("页面管理", "Pages")),
    ("status", crate::tr!("独立功能", "Standalone features")),
    ("music", crate::tr!("音乐", "Music")),
    ("calendar", crate::tr!("日程", "Calendar")),
    ("tasks", crate::tr!("待办与置物", "Tasks and shelf")),
    ("quota", crate::tr!("AI 额度", "AI Quota")),
    ("wireless", crate::tr!("无线设备", "Wireless")),
    ("mail", crate::tr!("邮箱", "Mail")),
]}

fn owner_label(owner: &str) -> Option<&'static str> {
    owners()
        .iter()
        .find(|(key, _)| *key == owner)
        .map(|(_, label)| *label)
}

fn owner_settings_tab(owner: &str) -> usize {
    match owner {
        "calendar" => crate::app::PAGE_SETTINGS_TABS[crate::app::CALENDAR_PAGE],
        "quota" => crate::app::PAGE_SETTINGS_TABS[crate::app::QUOTA_PAGE],
        "mail" => crate::app::PAGE_SETTINGS_TABS[crate::app::MAIL_PAGE],
        "music" => crate::app::PAGE_SETTINGS_TABS[crate::app::MUSIC_PAGE],
        "pages" | "status" => crate::extras::SETTINGS_TAB_PAGES,
        "wireless" => crate::extras::SETTINGS_TAB_WIRELESS,
        "appearance" => crate::extras::SETTINGS_TAB_APPEARANCE,
        _ => crate::app::PAGE_SETTINGS_TABS[crate::app::TODO_PAGE],
    }
}

fn standalone_settings_page(manifest: &Manifest) -> bool {
    manifest.owner == "status" && manifest.is_status_page()
        && (manifest.has_settings_content() || manifest.source_kind().is_some() || manifest.has_capability("codex.tasks")
            || manifest.events.as_ref().is_some_and(|events| events.contains(&EventName::DeviceUse)))
}

// 官方面板按实际用途分组。其他清单字段保持原来的显示顺序。
fn settings_section(id: &str, key: &str) -> (u8, &'static str) {
    match (id, key) {
        ("daozai.gold", "unit" | "range" | "up_color") => (1, crate::tr!("报价", "Quotes")),
        ("daozai.gold", "alert_usd" | "alert_cny") => (2, crate::tr!("价格提醒", "Price alerts")),
        ("daozai.live-pay", "salary" | "days" | "start" | "end") => (1, crate::tr!("薪资与班次", "Pay and shifts")),
        ("daozai.live-pay", "breaks") => (2, crate::tr!("休息时段", "Breaks")),
        ("daozai.world-clock", "cities") => (1, crate::tr!("城市", "Cities")),
        ("daozai.days", "days") => (1, crate::tr!("我的日子", "My dates")),
        ("daozai.days", "show_holidays") => (2, crate::tr!("显示", "Display")),
        ("daozai.notes", "pin_mode")
        | ("daozai.live-pay", "pinned_show")
        | ("daozai.world-clock", "pinned_city")
        | ("daozai.days", "pinned_day") => (3, crate::tr!("常驻内容", "Pinned content")),
        _ => (0, crate::tr!("设置", "Settings")),
    }
}

/// 已安装分组的小标题，例如「外观 · 每类外观同时选用一个」。
fn group_header(ui: &mut egui::Ui, title: &str, note: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.label(egui::RichText::new(title).size(12.0).strong().color(muted_color(ui)));
        if !note.is_empty() {
            ui.label(egui::RichText::new(note).size(11.5).color(muted_color(ui)));
        }
    });
    ui.add_space(2.0);
}

/// 一组插件共用一张卡片，行与行之间用细线分开。
fn plugin_list(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(card_color(ui))
        .stroke(egui::Stroke::new(1.0, line_color(ui)))
        .corner_radius(10.0)
        .inner_margin(egui::Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            add(ui);
        });
}

fn row_separator(ui: &mut egui::Ui) {
    ui.add_space(4.0);
    let y = ui.cursor().top();
    let line = color(ui.ctx(), Color32::from_rgb(46, 46, 52), Color32::from_rgb(236, 238, 243));
    ui.painter()
        .hline(ui.max_rect().x_range(), y, egui::Stroke::new(1.0, line));
    ui.add_space(5.0);
}

impl LocalPlugins {
    pub(crate) fn page_shortcut_settings(&self, ui: &mut egui::Ui, show: &mut bool, hide_arrows: &mut bool) -> bool {
        if self.active_page_shortcut_colors().is_none() {
            return false;
        }
        let display_changed = plugin_setting_switch_row(
            ui,
            "page-shortcuts-display",
            crate::tr!("快捷切换图标", "Page shortcut icons"),
            crate::tr!("在岛仔展开后的底部与页码点同排显示", "Show next to the page dots at the bottom of the expanded island"),
            *show,
            true,
        );
        if display_changed {
            *show = !*show;
        }
        ui.separator();
        let arrows_changed = plugin_setting_switch_row(
            ui,
            "page-shortcuts-hide-arrows",
            crate::tr!("隐藏左右翻页箭头", "Hide page arrows"),
            crate::tr!("显示快捷切换图标时生效", "Applies when shortcut icons are shown"),
            *hide_arrows,
            true,
        );
        if arrows_changed {
            *hide_arrows = !*hide_arrows;
        }
        if display_changed || arrows_changed {
            ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
        }
        true
    }

    pub fn card(&mut self, c: &Card) -> bool {
        let mut cards = self.cards.iter();
        let count = cards.clone().count();
        if count == 0 {
            return false;
        }
        self.card_index %= count;
        let (id, body) = cards.nth(self.card_index).unwrap();
        c.fill(42., 130., 335., 40., 9., theme::CARD);
        let manifest = &self.records[id].package.as_ref().unwrap().manifest;
        let has_settings = manifest.has_settings_content();
        c.text(
            52.,
            145.,
            &c.fit(&manifest.name, 11., W::Regular, 220.),
            11.,
            W::Regular,
            theme::CYAN,
            H::Left,
        );
        c.text(
            52.,
            163.,
            &c.fit(
                body,
                14.,
                W::Semibold,
                if has_settings { 290. } else { 305. },
            ),
            14.,
            W::Semibold,
            theme::WHITE,
            H::Left,
        );
        if count > 1 {
            c.text(
                if has_settings { 343. } else { 367. },
                145.,
                &format!("{}/{} ›", self.card_index + 1, count),
                11.,
                W::Regular,
                theme::GRAY,
                H::Right,
            );
            if c.hit(
                42.,
                130.,
                if has_settings { 307. } else { 335. },
                40.,
                "local-plugin-next",
            )
            .on_hover_text(crate::tr!("下一张卡片", "Next card"))
            .clicked()
            {
                self.card_index = (self.card_index + 1) % count;
            }
        }
        if has_settings {
            let response = c
                .hit(349., 130., 28., 40., "local-plugin-settings")
                .on_hover_text(crate::tr!("打开插件设置", "Open plugin settings"));
            let (hover, press) = c.hover_t(&response);
            c.circle(
                363.,
                145.,
                11.,
                egui::Color32::from_white_alpha((hover * 24.) as u8),
            );
            paint::gear(
                &c.scaled(363., 145., 0.8 * (1. - press * 0.08)),
                363.,
                145.,
                paint::mix(theme::GRAY, theme::WHITE, hover),
            );
            if response.clicked() {
                self.focus = Some(id.clone());
                return true;
            }
        }
        false
    }

    fn visible_ids(&self) -> Vec<String> {
        self.records
            .iter()
            .filter(|(_, r)| {
                r.package.as_ref().is_some_and(|p| {
                    !p.manifest.is_material()
                })
            })
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Mac 版只显示本地插件，无需切换标签。
    pub fn header_tabs(&mut self, ui: &mut egui::Ui) {
        let _ = ui;
    }

    /// 设置 → 插件。已安装的插件按设置归属分组。
    pub(crate) fn manage(
        &mut self,
        ui: &mut egui::Ui,
        tasks_on: bool,
        calendar_on: bool,
        quota_on: bool,
    ) -> Option<SettingsNavigation> {
        let mut jump = None;
        let ids = self.visible_ids();
        if !self.notice.is_empty() {
            settings_hint(ui, &self.notice);
            ui.add_space(4.0);
        }
        if ids.is_empty() && self.invalid.is_empty() {
            settings_card(ui, |ui| {
                ui.strong(crate::tr!("还没有安装插件", "No plugins installed"));
                settings_hint(ui, crate::tr!("装好后可以在这里管理。", "Installed plugins appear here."));
            });
        }
        // 按插件清单写明的设置归属分组，顺序与设置侧栏一致。不认识的归属单独成组，不并进别的组。
        let owner_of = |id: &String| {
            self.records[id]
                .package
                .as_ref()
                .map(|package| package.manifest.owner.clone())
                .unwrap_or_default()
        };
        let mut groups: Vec<(String, Vec<String>)> = owners()
            .iter()
            .map(|(key, _)| ((*key).to_owned(), Vec::new()))
            .collect();
        for id in ids {
            let owner = owner_of(&id);
            match groups.iter_mut().find(|(key, _)| *key == owner) {
                Some((_, group)) => group.push(id),
                None => groups.push((owner, vec![id])),
            }
        }
        for (group_owner, group) in groups {
            if group.is_empty() {
                continue;
            }
            let title = owner_label(&group_owner).unwrap_or(group_owner.as_str());
            let note = if group_owner == "appearance" { crate::tr!("每类外观同时选用一个", "Select one per appearance type") } else { "" };
            group_header(ui, title, note);
            plugin_list(ui, |ui| {
                for (index, id) in group.iter().enumerate() {
                    if index > 0 {
                        row_separator(ui);
                    }
                    ui.push_id(id, |ui| {
                        self.installed_row(
                            ui,
                            id,
                            tasks_on,
                            calendar_on,
                            quota_on,
                            &mut jump,
                        );
                    });
                }
            });
            ui.add_space(14.0);
        }
        if !self.invalid.is_empty() {
            group_header(ui, crate::tr!("需要处理", "Needs attention"), "");
            let invalid: Vec<_> = self.invalid.iter().cloned().collect();
            plugin_list(ui, |ui| {
                for (index, id) in invalid.iter().enumerate() {
                    if index > 0 {
                        row_separator(ui);
                    }
                    ui.push_id(("invalid", id), |ui| self.invalid_row(ui, id));
                }
            });
            ui.add_space(14.0);
        }
        self.uninstall_dialog(ui);
        plugin_feedback(ui);
        jump
    }

    /// 已安装列表的一行：缩略图、名称和版本、路径；右侧是开关和卸载按钮。
    fn installed_row(
        &mut self,
        ui: &mut egui::Ui,
        id: &str,
        tasks_on: bool,
        calendar_on: bool,
        quota_on: bool,
        jump: &mut Option<SettingsNavigation>,
    ) {
        let r = &self.records[id];
        let package = r.package.as_ref().unwrap();
        let manifest = &package.manifest;
        let material = manifest.is_material();
        let appearance = manifest.appearance_kind();
        let owner_key = manifest.owner.clone();
        let retired = manifest.is_retired_lunar_preview();
        let revoked = false;
        let module_on = match owner_key.as_str() {
            "calendar" => calendar_on,
            "quota" => quota_on,
            "status" => !r.status_page_disabled,
            "pages" | "wireless" | "appearance" | "mail" | "music" => true,
            _ => tasks_on,
        };
        let has_settings = manifest.has_settings_content();
        let key = egui::Id::new(("installed", &r.origin, id, &manifest.version));
        let cover = package.cover.clone();
        let runtime_error = self.errors.get(id).cloned();
        let (name, author, version) = (
            manifest.name.clone(),
            manifest.author.clone(),
            manifest.version.clone(),
        );
        let selected = false;
        let on = if material { selected } else { r.enabled };
        let standalone = standalone_settings_page(manifest);
        let paused = !material && !standalone && !module_on;
        // 路径和跳转都按插件清单写明的设置归属，不写死某一页。
        let owner_key = owner_key.as_str();
        let place = owner_label(owner_key).unwrap_or(owner_key);
        let (path, tip) = if material {
            (crate::tr!("设置 › 外观 › 材质 ›", "Settings › Appearance › Material ›").to_owned(), crate::tr!("前往外观设置", "Open Appearance").to_owned())
        } else if let Some(kind) = appearance {
            (crate::tr!("设置 › 外观 › {} ›", "Settings › Appearance › {} ›"; kind.label()), crate::tr!("前往外观设置", "Open Appearance").to_owned())
        } else if standalone {
            (crate::tr!("设置 › {name} ›", "Settings › {name} ›";), crate::tr!("前往插件设置", "Open plugin settings").to_owned())
        } else if owner_key == "status" {
            (
                crate::tr!("页面管理 › {place} ›", "Pages › {place} ›";),
                crate::tr!("管理这个插件的详情页和数据读取", "Manage the plugin page and data access").to_owned(),
            )
        } else if paused {
            (
                crate::tr!("页面管理 › {place} ›", "Pages › {place} ›";),
                crate::tr!("「{place}」在页面管理里关着，打开后插件才会运行", "Enable {place} in Pages to run this plugin";),
            )
        } else {
            (crate::tr!("设置 › {place} ›", "Settings › {place} ›";), crate::tr!("前往设置", "Open settings").to_owned())
        };
        let row_h = if runtime_error.is_some() { 58.0 } else { 42.0 };
        let row_w = ui.available_width();
        ui.allocate_ui_with_layout(
            egui::vec2(row_w, row_h),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
            ui.set_min_height(row_h);
            ui.spacing_mut().item_spacing.x = 12.0;
            plugin_cover(ui, key, 64.0, egui::CornerRadius::same(6), crate::tr!("暂无封面", "No cover"), !on, || {
                Some(cover.as_ref().map(|cover| cover.bytes().to_vec()).ok_or(()))
            });
            let actions_w = 96.0;
            let info_w = (ui.available_width() - actions_w).max(80.0);
            ui.allocate_ui_with_layout(
                egui::vec2(info_w, row_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.set_width(info_w);
                    ui.spacing_mut().item_spacing.y = 3.0;
                    let text_h = if runtime_error.is_some() { 52.0 } else { 36.0 };
                    ui.add_space(((row_h - text_h) / 2.0).max(0.0));
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let title = egui::RichText::new(&name).size(13.5).strong();
                        ui.add(egui::Label::new(title).truncate())
                            .on_hover_text(format!("{name}\n{author} · v{version}"));
                        let version_color = if revoked { warn_color(ui) } else { muted_color(ui) };
                        let version_label = ui.label(
                            egui::RichText::new(format!("v{version}"))
                                .size(11.0)
                                .color(version_color),
                        );
                        if revoked {
                            version_label.on_hover_text(crate::tr!("此版本已撤回", "This version was withdrawn"));
                        }
                    });
                    if retired && !revoked {
                        settings_hint(ui, crate::tr!("已撤回 · 等待更新", "Withdrawn · Waiting for update"));
                    } else if !revoked && owner_key == "pages" && !on {
                        settings_hint(ui, crate::tr!("启用后可在页面管理设置", "Enable to configure in Pages"));
                    } else if !revoked && appearance.is_some() && !on {
                        settings_hint(ui, crate::tr!("启用后可在外观设置中选用", "Enable to select in Appearance"));
                    } else if !revoked {
                        let show_path = |ui: &mut egui::Ui| {
                            if owner_key == "status" && !on {
                                settings_hint(ui, crate::tr!("启用后显示功能页", "Enable to show the page"));
                                false
                            } else {
                                path_button(ui, &path, paused, &tip)
                            }
                        };
                        let navigate = show_path(ui);
                        if navigate {
                            if material {
                                *jump = Some(SettingsNavigation::Tab(crate::extras::SETTINGS_TAB_APPEARANCE));
                            } else if paused {
                                *jump = Some(SettingsNavigation::Tab(crate::extras::SETTINGS_TAB_PAGES));
                            } else if standalone || (on && has_settings) {
                                *jump = Some(SettingsNavigation::Plugin(id.to_owned()));
                            } else {
                                *jump = Some(SettingsNavigation::Tab(owner_settings_tab(owner_key)));
                            }
                        }
                    }
                    if let Some(e) = &runtime_error {
                        settings_hint(ui, &crate::tr!("刷新失败 · {e}", "Refresh failed · {e}";));
                    }
                },
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if ui.add(egui::Button::new(crate::tr!("卸载…", "Uninstall…")).frame(false)).clicked() {
                    self.pending = Some(id.to_owned());
                }
                if !revoked && plugin_switch(ui, id, on, if on { crate::tr!("停用插件", "Disable plugin") } else { crate::tr!("启用插件", "Enable plugin") }) {
                    if material {
                    } else {
                        self.notice = self
                            .enable(id, !on)
                            .err()
                            .map(|e| e.to_string())
                            .unwrap_or_default();
                        if self.notice.is_empty() {
                            ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
                        }
                    }
                }
            });
            },
        );
    }

    /// 重启检查没通过的记录：插件已暂停运行，可以移除记录。
    fn invalid_row(&mut self, ui: &mut egui::Ui, id: &str) {
        let row_w = ui.available_width();
        ui.allocate_ui_with_layout(
            egui::vec2(row_w, 42.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
            ui.set_min_height(42.0);
            ui.spacing_mut().item_spacing.x = 12.0;
            plugin_cover(
                ui,
                egui::Id::new(("invalid", id)),
                64.0,
                egui::CornerRadius::same(6),
                crate::tr!("无法读取", "Unable to read"),
                false,
                || Some(Err(())),
            );
            let info_w = (ui.available_width() - 170.0).max(80.0);
            ui.allocate_ui_with_layout(
                egui::vec2(info_w, 40.0),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.set_width(info_w);
                    ui.spacing_mut().item_spacing.y = 3.0;
                    ui.add(egui::Label::new(egui::RichText::new(id).size(13.5).strong()).truncate());
                    settings_hint(ui, crate::tr!("安装记录没有通过检查，已暂停运行", "The install record failed validation. The plugin is paused."));
                },
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(egui::Button::new(crate::tr!("移除记录", "Remove record")).frame(false)).clicked() {
                    self.notice = self
                        .remove_invalid(id)
                        .err()
                        .map(|e| e.to_string())
                        .unwrap_or_default();
                }
            });
            },
        );
    }

    /// 卸载确认：二选一，每项写明后果。
    fn uninstall_dialog(&mut self, ui: &mut egui::Ui) {
        use crate::extras::{settings_modal_frame, settings_modal_title};
        let Some(id) = self.pending.clone() else {
            return;
        };
        let Some(name) = self
            .records
            .get(&id)
            .and_then(|record| record.package.as_ref())
            .map(|package| package.manifest.name.clone())
        else {
            self.pending = None;
            return;
        };
        let ctx = ui.ctx().clone();
        let mut choice = None;
        let mut close = false;
        let modal = egui::Modal::new(egui::Id::new("plugin-uninstall"))
            .frame(settings_modal_frame(&ctx))
            .backdrop_color(Color32::from_black_alpha(110))
            .show(&ctx, |ui| {
                ui.set_width(360.0);
                settings_apply_style(ui);
                close = settings_modal_title(ui, &crate::tr!("卸载「{name}」", "Uninstall {name}";));
                settings_hint(ui, crate::tr!("停止运行并移除插件文件。你的设置和数据怎么处理？", "Uninstall stops the plugin and removes its files. Choose what to do with its settings and data."));
                ui.add_space(4.0);
                if option_card(ui, crate::tr!("保留数据", "Keep data"), crate::tr!("以后重新安装，设置和数据都还在", "Keep settings and data for a future reinstall"), false) {
                    choice = Some(true);
                }
                if option_card(ui, crate::tr!("删除数据", "Delete data"), crate::tr!("一并删除插件保存的设置和数据，不能恢复", "Permanently delete plugin settings and data"), true) {
                    choice = Some(false);
                }
                ui.add_space(4.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    close |= ui.button(crate::tr!("取消", "Cancel")).clicked();
                });
            });
        if let Some(keep) = choice {
            self.notice = self
                .uninstall(&id, keep)
                .err()
                .map(|e| e.to_string())
                .unwrap_or_default();
            if self.notice.is_empty() {
                forget_covers(ui);
                ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
            }
            self.pending = None;
        } else if close || modal.should_close() {
            self.pending = None;
        }
    }

    pub(crate) fn standalone_settings_pages(&self) -> impl Iterator<Item = (&str, &str)> {
        self.records.iter().filter_map(|(id, record)| {
            let manifest = &record.package.as_ref()?.manifest;
            (record.enabled && standalone_settings_page(manifest))
                .then_some((id.as_str(), manifest.name.as_str()))
        })
    }

    pub(crate) fn settings_destination(&mut self, id: &str) -> Option<usize> {
        let record = self.records.get(id)?;
        let manifest = &record.package.as_ref()?.manifest;
        self.focus = (record.enabled && manifest.has_settings_content())
            .then(|| id.to_owned());
        (record.enabled || manifest.owner != "status").then(|| owner_settings_tab(&manifest.owner))
    }

    pub(crate) fn standalone_settings(&mut self, ui: &mut egui::Ui, id: &str) {
        let Some(record) = self.records.get(id) else {
            return;
        };
        let Some(manifest) = record.package.as_ref().map(|package| &package.manifest) else {
            return;
        };
        if !record.enabled {
            settings_hint(ui, crate::tr!("插件已停用，可在「插件 → 已安装」启用", "Plugin disabled. Enable it under Plugins → Installed."));
            return;
        }
        if standalone_settings_page(manifest) {
            let on = !record.status_page_disabled;
            let switch_id = format!("{id}:status-page");
            let title = crate::tr!("启用{}", "Enable {}"; manifest.name);
            let mut switched = false;
            settings_card(ui, |ui| {
                switched = plugin_setting_switch_row(
                    ui,
                    &switch_id,
                    &title,
                    crate::tr!("关闭后隐藏岛上功能页并暂停后台", "Turning this off hides the page and pauses background updates"),
                    on,
                    false,
                );
            });
            if switched {
                let draft = self.drafts.remove(id);
                if let Err(error) = self.set_status_page_enabled(id, !on) {
                    self.notice = error.to_string();
                }
                if let Some(draft) = draft {
                    self.drafts.insert(id.to_owned(), draft);
                }
                ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
            }
        } else if record.status_page_disabled {
            settings_hint(ui, crate::tr!("岛上功能页已关闭，可在「页面管理」开启", "Island page hidden. Enable it under Pages."));
        }
        let built_in_controls = false;
        if !built_in_controls {
            ui.push_id(id, |ui| self.settings_form(ui, id));
        }
        if !self.notice.is_empty() {
            settings_hint(ui, &self.notice);
        }
    }

    pub(crate) fn status_page_settings(&mut self, ui: &mut egui::Ui, id: &str) -> Option<SettingsNavigation> {
        let (_, name, _, page_on) = self.independent_status_page_preferences()
            .find(|(plugin, _, enabled, _)| *plugin == id && *enabled)?;
        let name = name.to_owned();
        let manifest = &self.records[id].package.as_ref().unwrap().manifest;
        let configurable = standalone_settings_page(manifest);
        let hidden = self.status_page_settings_hidden(id);
        let description = crate::tr!("关闭后隐藏功能页并暂停后台", "Turning this off hides the page and pauses background updates");
        ui.vertical(|ui| {
            let (switched, visibility_changed, jumped, settings) = ui.horizontal(|ui| {
                let open_width = 42.0;
                let settings_width = 58.0;
                let text_width = ui.available_width() - open_width - SETTINGS_SWITCH_W - PAGE_VISIBILITY_ACTION_WIDTH - settings_width
                    - 4.0 * ui.spacing().item_spacing.x;
                let action = |ui: &mut egui::Ui, label: &str, width: f32, shown: bool| {
                    if !shown {
                        ui.allocate_space(egui::vec2(width, 26.0));
                        return false;
                    }
                    ui.add_sized([width, 26.0], egui::Button::new(egui::RichText::new(label).size(12.0)).frame(false)).clicked()
                };
                ui.vertical(|ui| {
                    ui.set_width(text_width.max(0.0));
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.horizontal(|ui| {
                        ui.scope(|ui| {
                            let badge_width = if configurable { 0.0 } else { 44.0 };
                            ui.set_max_width((ui.available_width() - badge_width).max(0.0));
                            let title = egui::RichText::new(name.as_str()).size(13.0)
                                .color(color(ui.ctx(), Color32::WHITE, Color32::from_rgb(30, 34, 41)));
                            ui.add(egui::Label::new(title).truncate()).on_hover_text(name.as_str());
                        });
                        if !configurable { plugin_tag(ui); }
                    });
                    let hint = egui::RichText::new(description).size(11.5)
                        .color(color(ui.ctx(), Color32::from_gray(185), Color32::from_gray(82)));
                    ui.add(egui::Label::new(hint).truncate()).on_hover_text(description);
                });
                let jumped = action(ui, crate::tr!("打开", "Open"), open_width, page_on);
                let switched = plugin_switch_sized(ui, id, page_on, &name, egui::vec2(SETTINGS_SWITCH_W, 20.0));
                let visibility_changed = if configurable {
                    page_visibility_action(ui, page_on, hidden, true)
                } else {
                    ui.allocate_space(egui::vec2(PAGE_VISIBILITY_ACTION_WIDTH, 26.0));
                    false
                };
                let settings = action(ui, crate::tr!("设置 ›", "Settings ›"), settings_width, configurable);
                (switched, visibility_changed, jumped, settings)
            }).inner;
            let change = if switched { Some((!page_on, false)) }
                else if visibility_changed { Some((false, !hidden)) }
                else { None };
            let error_id = ui.make_persistent_id(("status-page-preference-error", id));
            if let Some((on, hidden)) = change {
                let error = self.set_status_page_display(id, on, hidden)
                    .err().map(|e| e.to_string()).unwrap_or_default();
                ui.data_mut(|data| data.insert_temp(error_id, error));
                ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
            }
            if let Some(error) = ui.data(|data| data.get_temp::<String>(error_id)).filter(|s| !s.is_empty()) {
                settings_hint(ui, &error);
            }
            if settings { Some(SettingsNavigation::Plugin(id.to_owned())) }
            else if jumped { Some(SettingsNavigation::OpenStatus(id.to_owned())) }
            else { None }
        }).inner
    }

    /// 插件设置显示在所属设置页，标题旁带「插件」小标。从「已安装」点路径过来时，
    /// 滚到这张卡并用描边闪一下。
    pub fn settings(&mut self, ui: &mut egui::Ui, owner: &str, module_on: bool) {
        if !module_on {
            return;
        }
        let ids: Vec<_> = self
            .records
            .iter()
            .filter(|(_, r)| {
                r.enabled
                    && r.package.as_ref().is_some_and(|p| {
                        p.manifest.owner == owner && p.manifest.has_settings_content()
                    })
            })
            .map(|(id, _)| id.clone())
            .collect();
        if ids.is_empty() {
            return;
        }
        let now = ui.input(|input| input.time);
        let flash_id = egui::Id::new("plugin-settings-flash");
        for id in ids {
            ui.push_id(&id, |ui| {
                let card = ui.scope(|ui| {
                    ui.add_space(6.0);
                    let collapsible = id == "daozai.days";
                    let fold = ui.make_persistent_id("owner-settings-expanded");
                    let focused = self.focus.as_deref() == Some(&id);
                    let mut open = !collapsible || focused
                        || ui.data(|data| data.get_temp::<bool>(fold)).unwrap_or(false);
                    let header = ui.scope(|ui| {
                        let mut draw = |ui: &mut egui::Ui| {
                            ui.horizontal(|ui| {
                                ui.strong(&self.records[&id].package.as_ref().unwrap().manifest.name);
                                plugin_tag(ui);
                                if collapsible {
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        if ui.button(if open { "收起" } else { crate::tr!("展开设置", "Show settings") }).clicked() {
                                            open = !open;
                                        }
                                    });
                                }
                            });
                        };
                        if collapsible { settings_card(ui, draw); }
                        else { draw(ui); }
                    }).response;
                    if focused {
                        header.scroll_to_me(Some(egui::Align::Min));
                        self.focus = None;
                        ui.data_mut(|data| data.insert_temp(flash_id, (id.clone(), now)));
                    }
                    if collapsible {
                        ui.data_mut(|data| data.insert_temp(fold, open));
                    }
                    if open {
                        self.settings_form(ui, &id);
                    }
                });
                let flash = ui
                    .data(|data| data.get_temp::<(String, f64)>(flash_id))
                    .filter(|(flashed, _)| *flashed == id);
                if let Some((_, start)) = flash {
                    let age = (now - start) as f32;
                    let strength = if age < 0.7 { 1.0 } else { (1.0 - (age - 0.7) / 1.1).max(0.0) };
                    if strength > 0.0 {
                        let accent = plugin_accent(ui);
                        ui.painter().rect_stroke(
                            card.response.rect,
                            10.0,
                            egui::Stroke::new(2.0, accent.gamma_multiply(strength)),
                            egui::StrokeKind::Outside,
                        );
                        ui.ctx().request_repaint();
                    } else {
                        ui.data_mut(|data| data.remove::<(String, f64)>(flash_id));
                    }
                }
            });
        }
        if !self.notice.is_empty() {
            settings_hint(ui, &self.notice);
        }
    }

    fn settings_form(&mut self, ui: &mut egui::Ui, id: &str) {
        let record = &self.records[id];
        let package = record.package.as_ref().unwrap();
        let manifest = &package.manifest;
        let settings = manifest.settings.clone();
        let has_settings = manifest.has_settings();
        let supports_pinned = self.pinned_name(id).is_some();
        let standalone = standalone_settings_page(manifest);
        let quota_access = manifest.has_capability("quota.read").then(|| record.quota_accounts.clone());
        let grouped = id == "daozai.days" || standalone;
        let mut sections = std::collections::BTreeMap::<_, Vec<_>>::new();
        for field in &manifest.settings {
            sections.entry(settings_section(id, &field.key)).or_default().push(field);
        }
        let drafts = self.drafts.entry(id.to_owned()).or_insert_with(|| record.values.clone());
        let mut submit = false;
        for ((section, heading), fields) in sections {
            if grouped {
                settings_label(ui, heading);
            }
            settings_card(ui, |ui| {
                for (index, field) in fields.into_iter().enumerate() {
                    if grouped && index > 0 {
                        ui.separator();
                    }
                    if id == "daozai.days" && field.key == "pinned_day" {
                        let days = drafts.get("days").and_then(|value| serde_json::from_str::<Vec<Values>>(value).ok())
                            .unwrap_or_default();
                        let value = drafts.entry(field.key.clone()).or_insert_with(|| field.default.clone());
                        script_settings_ui::day_pin_row(ui, field, value, &days);
                    } else {
                        let value = drafts.entry(field.key.clone()).or_insert_with(|| field.default.clone());
                        submit |= script_settings_ui::field_row(ui, id, field, value);
                    }
                }
                match (id, section) {
                    ("daozai.gold", 2) => settings_hint(ui, crate::tr!("提醒价填 0 时关闭该提醒", "Enter 0 to turn off the alert")),
                    ("daozai.live-pay", 1) => settings_hint(ui, crate::tr!("月薪填 0 表示未设置", "Enter 0 to leave monthly pay unset")),
                    _ => {}
                }
            });
        }
        if manifest.settings_info.is_some() {
            settings_card(ui, |ui| settings_info::show(ui, package));
        }
        if let Some(grants) = quota_access {
            settings_label(ui, crate::tr!("AI 额度读取权限", "AI quota access"));
            let accounts: Vec<_> = self.quota_accounts.iter().map(|share| (share.id.clone(), share.name.clone())).collect();
            settings_card(ui, |ui| {
                if accounts.is_empty() {
                    settings_hint(ui, crate::tr!("请先在 AI 额度里添加账号。", "Add an account in AI Usage first."));
                }
                for (account, name) in &accounts {
                    let granted = grants.contains(account);
                    if plugin_setting_switch_row(ui, account, name,
                        crate::tr!("共享此账号的只读额度快照", "Share this account's read-only quota snapshot"), granted, true)
                    {
                        if let Err(error) = self.set_quota_share(id, account, !granted) {
                            self.notice = error.to_string();
                        }
                        ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
                    }
                }
            });
        }
        if supports_pinned {
            settings_label(ui, crate::tr!("岛上常驻", "Pin on island"));
            settings_card(ui, |ui| self.pinned_toggle(ui, id, !standalone));
        }
        if has_settings {
            ui.add_space(4.0);
            let notice_id = ui.make_persistent_id(("plugin-save-result", id));
            let save = ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let save = ui.add(egui::Button::new(egui::RichText::new(crate::tr!("保存设置", "Save settings")).color(Color32::WHITE))
                        .fill(plugin_accent(ui)).min_size(egui::vec2(86.0, 30.0)));
                    if let Some(notice) = ui.data(|data| data.get_temp::<String>(notice_id)) {
                        settings_hint(ui, &notice);
                    }
                    save.clicked()
                }).inner
            }).inner;
            if save || submit {
                let values = self.drafts[id].clone();
                let invalid = script_settings::invalid_setting(&settings, &values)
                    .map(|(field, _)| field.key.clone());
                let notice = match self.save(id, values) {
                    Ok(()) => {
                        ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
                        crate::tr!("设置已保存", "Settings saved").to_owned()
                    }
                    Err(error) => error.to_string(),
                };
                if let Some(key) = invalid {
                    ui.data_mut(|data| data.insert_temp(
                        egui::Id::new(("plugin-setting-scroll", id, key.as_str())), true));
                }
                ui.data_mut(|data| data.insert_temp(notice_id, notice));
            }
        }
    }

    fn pinned_toggle(&mut self, ui: &mut egui::Ui, id: &str, tagged: bool) {
        let enabled = self.pinned.order.iter().any(|item| item == id);
        if plugin_setting_switch_row(ui, &format!("{id}:pinned"), crate::tr!("在岛上常驻显示", "Pin on the island"), crate::tr!("岛收起时显示", "Show when the island is collapsed"), enabled, tagged) {
            if let Err(error) = self.set_pinned(id, !enabled) { self.notice = error.to_string(); }
            ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
        }
    }
}
