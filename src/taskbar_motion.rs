//! Presentation-only motion. No device/plugin state or command is copied here.
use super::*;
use std::collections::BTreeMap;

type Pixels = Vec<(egui::epaint::ClippedShape, f32)>;
#[derive(Clone)]
struct Node {
    at: f64,
    dt: f32,
    x: Spring,
    width: Spring,
    shown: Spring,
    change: Spring,
    caption: String,
    current: Pixels,
    previous: Pixels,
    y: f32,
    scale: f32,
}
#[derive(Clone, Default)]
struct Nodes {
    first: Option<f64>,
    items: BTreeMap<String, Node>,
}
fn id() -> egui::Id {
    egui::Id::new("taskbar-presentation-nodes")
}
pub(super) fn animating(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<Nodes>(id()))
        .is_some_and(|nodes| {
            nodes.items.values().any(|n| {
                !n.x.settled(n.width.target.max(1.0))
                    || !n.width.settled(n.width.target.max(1.0))
                    || !n.shown.settled(1.0)
                    || !n.change.settled(1.0)
            })
        })
}
pub(super) fn reset(ctx: &egui::Context) {
    ctx.data_mut(|d| d.remove::<Nodes>(id()));
}
pub(super) fn metrics(ctx: &egui::Context, scale: f32) {
    let key = egui::Id::new("taskbar-node-scale");
    let changed = ctx.data_mut(|d| {
        let old = d.get_temp::<f32>(key);
        d.insert_temp(key, scale);
        old.is_some_and(|v| (v - scale).abs() > 0.0001)
    });
    if changed {
        reset(ctx);
    }
}

pub(super) fn position(
    ctx: &egui::Context,
    key: &str,
    x: f32,
    width: f32,
) -> (f32, f32, f32, bool) {
    let now = ctx.input(|i| i.time);
    let result = ctx.data_mut(|data| {
        let nodes = data.get_temp_mut_or_default::<Nodes>(id());
        let initial = *nodes.first.get_or_insert(now) == now;
        let n = nodes.items.entry(key.into()).or_insert_with(|| Node {
            at: now,
            dt: 0.0,
            x: Spring::new(x, CLOSE.0, CLOSE.1),
            width: Spring::new(width, CLOSE.0, CLOSE.1),
            shown: Spring::new(if initial { 1.0 } else { 0.0 }, 330.0, 1.0),
            change: Spring::new(1.0, 330.0, 1.0),
            caption: String::new(),
            current: vec![],
            previous: vec![],
            y: 0.0,
            scale: 1.0,
        });
        n.x.target = x;
        n.width.target = width;
        n.shown.target = 1.0;
        n.dt = (now - n.at).clamp(0.0, 0.05) as f32;
        n.at = now;
        n.x.step(n.dt);
        n.width.step(n.dt);
        n.shown.step(n.dt);
        n.change.step(n.dt);
        let moving = !n.x.settled(width.max(1.0))
            || !n.width.settled(width.max(1.0))
            || !n.shown.settled(1.0)
            || !n.change.settled(1.0);
        (
            n.x.pos,
            n.width.pos.max(1.0),
            n.shown.pos.clamp(0.0, 1.0),
            moving,
        )
    });
    if result.3 {
        ctx.request_repaint_after(std::time::Duration::from_millis(16));
    }
    result
}

fn caption(shape: &egui::Shape, out: &mut String) {
    match shape {
        egui::Shape::Text(t) => {
            out.push_str(t.galley.text());
            out.push('\0');
        }
        egui::Shape::Vec(shapes) => {
            for s in shapes {
                caption(s, out);
            }
        }
        _ => {}
    }
}
fn draw_pixels(c: &Card, pixels: &Pixels, alpha: f32, dy: f32) {
    if alpha <= 0.001 {
        return;
    }
    let textures = c.ui.ctx().tex_manager();
    let textures = textures.read();
    for (piece, weight) in pixels {
        let texture = piece.shape.texture_id();
        if texture != egui::TextureId::default()
            && !textures.allocated().any(|(id, _)| *id == texture)
        {
            continue;
        }
        let mut shape = piece.shape.clone();
        shape.translate(c.origin.to_vec2() + egui::vec2(0.0, dy * c.s));
        let clip = piece
            .clip_rect
            .translate(c.origin.to_vec2())
            .intersect(c.painter.clip_rect());
        if matches!(shape, egui::Shape::Text(_))
            && !clip.expand(0.5).contains_rect(shape.visual_bounding_rect())
        {
            continue;
        }
        let mut painter = c.painter.with_clip_rect(clip);
        painter.multiply_opacity(alpha * weight);
        painter.add(shape);
    }
}

/// Capture vector/text output in local coordinates, then paint old/new readings. Only
/// the exact old and new values are shown; sensor values are never interpolated.
pub(super) fn visual(c: &Card, key: &str, salt: &str, animate_change: bool, draw: impl FnOnce(&Card)) {
    let ctx = c.ui.ctx();
    let layer = egui::LayerId::new(
        egui::Order::Foreground,
        egui::Id::new(("taskbar-node-scratch", key)),
    );
    let mut local_painter = ctx.layer_painter(layer);
    // Local item coordinates may be negative. Intersecting them with the screen
    // would cut the left half of centered text before it is translated back.
    local_painter.set_clip_rect(c.painter.clip_rect().translate(-c.origin.to_vec2()));
    let scratch = Card {
        ui: c.ui,
        painter: local_painter,
        origin: Pos2::ZERO,
        s: c.s,
        live: false,
    };
    draw(&scratch);
    let mut pixels = Vec::new();
    ctx.graphics_mut(|graphics| {
        let list = graphics.entry(layer);
        pixels.extend(
            list.all_entries()
                .filter(|s| !matches!(s.shape, egui::Shape::Noop))
                .cloned()
                .map(|s| (s, 1.0)),
        );
        for i in 0..list.next_idx().0 {
            list.reset_shape(egui::layers::ShapeIdx(i));
        }
    });
    if !animate_change && pixels.iter().any(|(piece,_)| {
        if !matches!(piece.shape,egui::Shape::Text(_)) {return false;}
        let bounds=piece.shape.visual_bounding_rect().translate(c.origin.to_vec2());
        !c.painter.clip_rect().expand(0.5).contains_rect(bounds)
    }) {
        // Keep the last complete reading while newly required horizontal room
        // arrives. Never blink or display a partly clipped numeric value.
        if let Some(old)=ctx.data(|data|data.get_temp::<Nodes>(id()).and_then(|nodes|nodes.items.get(key).map(|n|n.current.clone()))) {
            if !old.is_empty() {pixels=old;}
        }
    }
    let mut label = salt.to_owned();
    for (p, _) in &pixels {
        caption(&p.shape, &mut label);
    }
    let (previous, mix) = ctx.data_mut(|data| {
        let nodes = data.get_temp_mut_or_default::<Nodes>(id());
        let n = nodes.items.get_mut(key).expect("position before paint");
        if !animate_change {
            // A clock tick updates its reading in place. Its node still animates
            // position, appearance and retirement with the rest of the strip.
            n.previous.clear();
            n.change.snap(1.0);
        } else if !n.current.is_empty() && n.caption != label {
            let p = n.change.pos.clamp(0.0, 1.0);
            n.previous = n
                .previous
                .iter()
                .cloned()
                .map(|(s, w)| (s, w * (1.0 - p)))
                .chain(n.current.iter().cloned().map(|(s, w)| (s, w * p)))
                .filter(|(_, w)| *w > 0.01)
                .take(128)
                .collect();
            n.change.snap(0.0);
            n.change.target = 1.0;
        }
        n.caption = label;
        n.current = pixels.clone();
        n.y = c.origin.y;
        n.scale = c.s;
        if n.change.settled(1.0) {
            n.previous.clear();
        }
        (n.previous.clone(), n.change.pos.clamp(0.0, 1.0))
    });
    draw_pixels(c, &previous, 1.0 - mix, -4.0 * mix);
    draw_pixels(c, &pixels, mix, 4.0 * (1.0 - mix));
    if mix < 0.999 {
        ctx.request_repaint_after(std::time::Duration::from_millis(16));
    }
}

/// Removed items retain only a short visual tail. They own no hit regions.
pub(super) fn finish(c: &Card, prefix: &str, active: &[String]) {
    let now = c.ui.ctx().input(|i| i.time);
    let outgoing = c.ui.ctx().data_mut(|data| {
        let nodes = data.get_temp_mut_or_default::<Nodes>(id());
        let mut outgoing = Vec::new();
        for (key, n) in &mut nodes.items {
            if !key.starts_with(prefix) || active.contains(key) {
                continue;
            }
            n.shown.target = 0.0;
            n.shown.step((now - n.at).clamp(0.0, 0.05) as f32);
            n.at = now;
            if !n.shown.settled(1.0) {
                outgoing.push(n.clone());
            }
        }
        nodes.items.retain(|key, n| {
            !key.starts_with(prefix) || active.contains(key) || !n.shown.settled(1.0)
        });
        outgoing
    });
    for n in &outgoing {
        let node = Card {
            ui: c.ui,
            painter: c.painter.clone(),
            origin: egui::pos2(c.origin.x + n.x.pos * c.s, n.y),
            s: n.scale,
            live: false,
        };
        draw_pixels(
            &node,
            &n.current,
            n.shown.pos.clamp(0.0, 1.0),
            -5.0 * (1.0 - n.shown.pos),
        );
    }
    if !outgoing.is_empty() {
        c.ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(16));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn taskbar_nodes_move_on_reorder_crossfade_exact_readings_and_retire_without_hits() {
        let ctx = egui::Context::default();
        theme::load_fonts(&ctx);
        let mut time = 0.0;
        let mut frame = |x: f32, label: Option<&str>| {
            time += 1.0 / 60.0;
            ctx.run(
                egui::RawInput {
                    time: Some(time),
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(500.0, 100.0))),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let c = Card::new(ui, egui::pos2(10.0, 10.0), ui.max_rect());
                        let mut active = Vec::new();
                        if let Some(label) = label {
                            let (px, _, alpha, _) = position(ctx, "resident:temp", x, 100.0);
                            let node = c.shifted(px, 0.0).faded(alpha);
                            visual(&node, "resident:temp", "", true, |c| {
                                c.centered_text(
                                    0.0,
                                    20.0,
                                    label,
                                    14.0,
                                    W::Semibold,
                                    theme::WHITE,
                                    H::Center,
                                )
                            });
                            active.push("resident:temp".into());
                        }
                        finish(&c, "resident:", &active);
                    });
                },
            )
        };
        frame(100.0, Some("24.9℃"));
        let moved = frame(200.0, Some("24.9℃"));
        let x = moved
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == "24.9℃" => {
                    Some(t.visual_bounding_rect().center().x)
                }
                _ => None,
            })
            .unwrap();
        assert!(x > 110.0 && x < 210.0, "重排不能瞬移");
        frame(200.0, Some("25.1℃"));
        let changing = frame(200.0, Some("25.1℃"));
        let readings: Vec<_> = changing
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some(t.galley.text()),
                _ => None,
            })
            .collect();
        assert!(readings.contains(&"24.9℃") && readings.contains(&"25.1℃"));
        assert!(
            readings.iter().all(|t| ["24.9℃", "25.1℃"].contains(t)),
            "不产生虚构读数"
        );
        for _ in 0..90 {
            frame(200.0, Some("25.1℃"));
        }
        let retired = frame(200.0, None);
        assert!(
            retired
                .shapes
                .iter()
                .any(|s| matches!(&s.shape,egui::Shape::Text(t)if t.galley.text()=="25.1℃")),
            "移除保留短暂退场"
        );
        let mut end = retired;
        for _ in 0..90 {
            end = frame(200.0, None);
        }
        assert!(!end
            .shapes
            .iter()
            .any(|s| matches!(&s.shape, egui::Shape::Text(_))));
    }
}
