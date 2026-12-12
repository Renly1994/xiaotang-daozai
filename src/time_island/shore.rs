//! 微缩海岸。地标位置固定，远景和水面铺满岛体，向上下两端渐隐。
use super::*;

pub(super) struct Scene {
    pub night: bool,
    pub daylight: f32,
    pub wet: bool,
    pub snow: bool,
    pub wind: bool,
    pub kind: Kind,
    pub elapsed: f32,
}

fn rgb(n: u32) -> Color32 {
    Color32::from_rgb((n >> 16) as u8, (n >> 8) as u8, n as u8)
}

pub(crate) struct Backdrop {
    pub slot: egui::layers::ShapeIdx,
    pub rect: egui::Rect,
    pub dock: crate::model::Dock,
    pub radius: f32,
    pub shoulder: Option<(f32, f32)>,
    pub palette: Option<crate::skin_paint::Palette>,
    pub translucent: bool,
}

// 天空和水色共用岛体轮廓。仅在长直边之间补点，整片底色只提交一个网格。
impl Backdrop {
    fn paint(&self, c: &Card, shade: impl Fn(f32, f32) -> Color32) {
        use crate::shape;
        let dock = if self.shoulder.is_some() {
            self.dock
        } else {
            crate::model::Dock::Top
        };
        let (map, rect) = shape::EdgeMap::of(self.rect, dock);
        let (flare, h) = self.shoulder.unwrap_or_default();
        let mut rows = shape::sections(rect, flare, h, self.radius);
        if self.shoulder.is_none() {
            rows.retain(|r| r.0 >= rect.bottom() - self.radius);
            let top = rows
                .iter()
                .rev()
                .map(|&(y, l, r)| (2. * rect.center().y - y, l, r))
                .collect::<Vec<_>>();
            rows.splice(0..0, top);
        }
        let mut mesh = egui::Mesh::default();
        let cols = if dock.is_side() { 19 } else { 12 };
        let mut row = |y: f32, l: f32, r: f32| {
            for i in 0..=cols {
                let p = map.apply(egui::pos2(l + (r - l) * i as f32 / cols as f32, y));
                let local = c.to_local(p);
                let n = mesh.vertices.len() as u32;
                mesh.colored_vertex(p, shade(local.x, local.y));
                if i > 0 && n > cols {
                    mesh.add_triangle(n - cols - 2, n - cols - 1, n);
                    mesh.add_triangle(n - cols - 2, n, n - 1);
                }
            }
        };
        for pair in rows.windows(2) {
            let (ya, la, ra) = pair[0];
            let (yb, lb, rb) = pair[1];
            let steps = ((yb - ya) / 14.).ceil().max(1.) as u32;
            for j in 0..steps {
                let t = j as f32 / steps as f32;
                row(ya + (yb - ya) * t, la + (lb - la) * t, ra + (rb - ra) * t);
            }
        }
        let &(y, l, r) = rows.last().unwrap();
        row(y, l, r);
        let mut painter = c.ui.painter().clone();
        painter.multiply_opacity(c.painter.opacity());
        painter.set(self.slot, egui::Shape::mesh(mesh));
    }
}

// 沿横向连接山脊、海岸等不规则曲线，让前景在纵向自然过渡。
fn ribbon<const N: usize>(c: &Card, cols: impl Iterator<Item = (f32, [(f32, Color32); N])>) {
    let mut mesh = egui::Mesh::default();
    for (x, points) in cols {
        for (i, (y, color)) in points.into_iter().enumerate() {
            let n = mesh.vertices.len() as u32;
            mesh.colored_vertex(c.pos(x, y), color);
            if i > 0 && n > N as u32 {
                let prev = n - N as u32;
                mesh.add_triangle(prev - 1, n - 1, n);
                mesh.add_triangle(prev - 1, n, prev);
            }
        }
    }
    c.painter.add(egui::Shape::mesh(mesh));
}

pub(super) fn draw(c: &Card, s: Scene, body: Backdrop, light: bool) {
    use crate::anim::smoothstep;
    let dusk = ((s.daylight - 0.5).abs() * 4. - 0.58).clamp(0., 1.);
    let overcast = s.wet || s.snow || s.kind == Kind::Fog;
    let palette = if overcast {
        [0x253455, 0xa2bbd2, 0x536e95, 0x23385b, 0x121d36, 0x426078]
    } else if s.night {
        [0x131639, 0x8179bc, 0x504e8a, 0x2a2a62, 0x121434, 0x32365b]
    } else {
        [0x2482dc, 0xfff4d8, 0x6fbfd5, 0x3379a4, 0x153654, 0x64844c]
    };
    let sunset = [0x674997, 0xffb967, 0xffa469, 0x844c75, 0x281d40, 0xa95348];
    let [sky, haze, surf, deep, ink, turf] = std::array::from_fn(|i| {
        paint::mix(
            rgb(palette[i]),
            rgb(sunset[i]),
            if overcast || s.night { 0. } else { dusk },
        )
    });
    let paper = body.palette.map_or(rgb(0x050917), |p| {
        Color32::from_rgb(p.paper[0], p.paper[1], p.paper[2])
    });
    let ground = if light {
        paint::mix(paper, haze, 0.15)
    } else {
        paint::mix(paper, ink, 0.43)
    };
    let top = if light {
        paint::mix(paper, sky, 0.15)
    } else {
        paint::mix(ground, sky, 0.3)
    };
    let lower = if light {
        paint::mix(paper, surf, 0.3)
    } else {
        paint::mix(ground, deep, 0.52)
    };
    let visibility = |x| 0.045 + 0.955 * smoothstep(81., 204., x);
    let high = paint::mix(top, sky, if light { 0.5 } else { 0.88 });
    body.paint(c, |x, y| {
        let focus = visibility(x);
        let sky_t = smoothstep(-32., 82., y);
        let sunset = paint::mix(high, haze, sky_t * sky_t);
        let shore = paint::mix(lower, ground, smoothstep(119., 236., y + (x - 172.) * 0.09));
        let land = smoothstep(69., 129., y + 0.00065 * (x - 205.) * (x - 205.));
        let near = paint::mix(top, shore, smoothstep(-34., 140., y));
        let far = paint::mix(sunset, shore, land);
        let open = smoothstep(-41., 34., y) * (0.15 + 0.85 * focus);
        let tint = paint::mix(near, far, open);
        let strength = if body.translucent {
            0.46 + 0.51 * open * (1. - smoothstep(90., 205., y))
        } else {
            0.96
        };
        paint::alpha(tint, strength)
    });
    // 岛体上、下圆角只由底层网格绘制。其余物件落在中间的直边区域。
    let clip = c.painter.clip_rect();
    let (tl, br) = (c.to_local(clip.min), c.to_local(clip.max));
    let left = tl.x;
    let right = br.x;
    let y0 = (tl.y + body.radius).max(-4.);
    let y1 = (br.y - body.radius).min(194.);
    if y1 <= y0 {
        return;
    }
    let view = c.clipped(left, y0, right - left, y1 - y0);
    let c = &view;
    let mut seed = 7303u32;
    let mut random = || {
        seed = seed.wrapping_mul(16807).wrapping_add(11);
        (seed >> 16) as f32 / 65536.
    };
    let x = if s.night {
        213.
    } else {
        208. + (s.daylight - 0.5) * 30.
    };
    let y = if s.night {
        31.
    } else {
        24. + (s.daylight - 0.5).abs().min(0.5) * 88.
    };
    if s.night && !overcast {
        for _ in 0..36 {
            c.circle(
                144. + random() * (right - 150.),
                9. + random() * 52.,
                0.3 + random() * 0.65,
                Color32::from_white_alpha(185),
            );
        }
        crate::weather_ui::sparkle(c, 269., 19., 3., MOON);
        crate::weather_ui::sparkle(c, 177., 35., 2.2, MOON);
    }
    if !overcast {
        let color = if s.night { MOON } else { rgb(0xfff7c8) };
        let sun = c.clipped(4., -3., 363., 83.);
        sun.glow(
            x,
            y,
            if s.night { 29. } else { 57_f32.min(y + 2.) },
            paint::alpha(if s.night { color } else { rgb(0xffac42) }, 0.65),
        );
        c.circle(x, y, if s.night { 8. } else { 10. }, color);
    }
    for _ in 0..if overcast { 13 } else { 7 } {
        let (x, y) = (153. + random() * 192., 8. + random() * 43.);
        let w = 21. + random() * 34.;
        let h = if overcast { 6. } else { 2.4 };
        let cloud = paint::alpha(
            if overcast { sky } else { haze },
            if s.night || light { 0.14 } else { 0.22 },
        );
        c.fill(x - w / 2., y, w, h, h / 2., cloud);
        c.fill(x - w * 0.26, y - h * 0.9, w * 0.55, h * 1.2, h / 2., cloud);
    }
    for i in 0..2 {
        let mountains = if i == 0 {
            [
                (left, 48.),
                (90., 65.),
                (138., 51.),
                (177., 67.),
                (208., 72.),
                (252., 64.),
                (300., 50.),
                (right, 70.),
            ]
        } else {
            [
                (left, 48.),
                (85., 70.),
                (119., 62.),
                (155., 68.),
                (221., 75.),
                (247., 69.),
                (309., 66.),
                (right, 42.),
            ]
        };

        let color = paint::mix(deep, haze, if i == 0 { 0.54 } else { 0.26 });
        ribbon(
            c,
            mountains.into_iter().map(|(x, y)| {
                let tint = paint::alpha(color, visibility(x));
                (x, [(y, tint), (77., tint)])
            }),
        );
    }
    let columns = || (0..=28).map(|i| left + (right - left) * i as f32 / 28.);
    ribbon(
        c,
        columns().map(|x| {
            let a = visibility(x);
            (
                x,
                [
                    (77., paint::alpha(surf, a)),
                    (99., paint::alpha(deep, 0.8 * a)),
                    (130. + (x * 0.03).cos() * 8., Color32::TRANSPARENT),
                ],
            )
        }),
    );
    for _ in 0..65 {
        let (x, y) = (left + random() * (right - left - 21.), 77. + random() * 39.);
        c.fill(
            x,
            y,
            random() * 19. + 2.,
            0.75,
            0.3,
            paint::alpha(haze, 0.38 * visibility(x)),
        );
    }
    if !overcast {
        for _ in 0..33 {
            let y = random() * 37.;
            let w = 4. + random() * 16.;
            c.fill(
                x - w / 2. + (random() - 0.5) * (y + 15.),
                77. + y,
                w,
                0.5 + random() * 0.65,
                0.4,
                paint::alpha(if s.night { MOON } else { rgb(0xffebae) }, 0.7),
            );
        }
    }
    c.poly(
        &[(242., 87.), (276., 78.), (303., 65.), (right, 53.), (right, 88.)],
        ink,
    );
    for i in 0..10 {
        let (x, b) = if i < 4 {
            (273. + i as f32 * 6., 81. - i as f32 * 2.)
        } else {
            (303. + i as f32 * 7., 70.)
        };
        let h = 15. + random() * 15.;
        for j in 0..3 {
            let r = h * (0.1 + j as f32 * 0.042);
            let top = b - h + j as f32 * h * 0.23;
            c.poly(&[(x, top), (x + r, top + h * 0.54), (x - r, top + h * 0.54)], ink);
        }
    }
    let lit = s.night || overcast || dusk > 0.75;
    let white = if lit { rgb(0xeed9cd) } else { rgb(0xfff6e4) };
    let red = rgb(0xcf4846);
    if lit {
        let mut light = egui::Mesh::default();
        light.colored_vertex(
            c.pos(304., 33.),
            Color32::from_rgba_unmultiplied(255, 211, 135, 100),
        );
        light.colored_vertex(c.pos(180., 49.), Color32::TRANSPARENT);
        light.colored_vertex(c.pos(180., 30.), Color32::TRANSPARENT);
        light.add_triangle(0, 1, 2);
        c.painter.add(egui::Shape::mesh(light));
    }
    c.poly(&[(300., 38.), (308., 38.), (311., 69.), (297., 69.)], white);
    for y in [43., 57.] {
        let w = 4.4 + (y - 43.) * 0.1;
        c.poly(
            &[
                (304. - w, y),
                (304. + w, y),
                (304.6 + w, y + 5.),
                (303.4 - w, y + 5.),
            ],
            red,
        );
    }
    c.poly(
        &[(304., 38.), (308., 38.), (311., 69.), (305., 69.)],
        Color32::from_black_alpha(53),
    );
    c.fill(302., 51., 3., 4., 1., ink);
    c.fill(299., 29., 10., 9., 1., ink);
    c.fill(297., 37., 14., 2., 0.5, ink);
    c.poly(&[(304., 24.), (311., 30.), (297., 30.)], red);
    c.fill(301., 31., 6., 5., 0., SUN_LIGHT);
    if lit {
        c.glow(304., 33., 14., paint::alpha(SUN, 0.59));
        c.circle(304., 33., 2.3, Color32::WHITE);
    }
    for i in 0..3 {
        let (x, y) = (314. + i as f32 * 13., 70. - i as f32 * 1.5);
        c.fill(x, y - 8., 12., 8., 0., white);
        c.poly(&[(x - 1., y - 8.), (x + 6., y - 14.), (x + 13., y - 8.)], red);
        for k in [2., 8.] {
            c.fill(x + k, y - 6., 2.4, 4., 0., if lit { SUN } else { deep });
        }
    }
    if !s.night && !overcast {
        for (x, y) in [(217., 27.), (226., 23.), (236., 29.)] {
            c.path(&[(x - 3., y), (x, y + 1.6), (x + 3., y - 0.7)], 1., ink);
        }
    }

    let ground = |x: f32| 117. + 2.5 * ((x - 256.) * 0.033).sin() - ((x - 266.) * 0.2).max(0.);
    let grass = if s.snow {
        SNOW
    } else if light {
        paint::mix(turf, haze, 0.32)
    } else {
        turf
    };
    let bank = if light { paint::mix(lower, deep, 0.31) } else { ink };
    ribbon(
        c,
        columns().map(|x| {
            let y = ground(x);
            let a = visibility(x);
            (
                x,
                [
                    (y, paint::alpha(grass, a)),
                    (y + 4., paint::alpha(grass, a)),
                    (y + 7., paint::alpha(bank, a)),
                    (y + 32. + (x * 0.02).cos() * 7., Color32::TRANSPARENT),
                ],
            )
        }),
    );
    // 前景起伏延续到时间轴下方，不在控件两侧截断。
    ribbon(
        c,
        columns().map(|x| {
            let crest = 145. + 10. * (x * 0.019).sin() - x * 0.027;
            let tint = if light { paint::mix(haze, surf, 0.44) } else { ink };
            (
                x,
                [
                    (crest, paint::alpha(tint, 0.22)),
                    (crest + 42., Color32::TRANSPARENT),
                ],
            )
        }),
    );
    for _ in 0..48 {
        let x = 126. + random() * (right - 129.);
        let y = ground(x) + 2.;
        let h = random() * 9.;
        c.seg((x, y), (x - 1., y - h), 1.2, grass);
        if h > 6. {
            c.circle(x - 1., y - h, 1., if s.snow { SNOW } else { SUN_LIGHT });
        }
    }
    if s.wet || s.snow {
        for _ in 0..80 {
            let x = 147. + random() * (right - 151.);
            let y = 9. + (random() * 107. + s.elapsed * if s.wet { 87. } else { 17. }) % 107.;
            if s.snow {
                c.circle(
                    x + (s.elapsed + y).sin() * 3.,
                    y,
                    0.6 + random() * 1.3,
                    Color32::from_white_alpha(207),
                )
            } else {
                c.seg(
                    (x, y),
                    (x - 2., y + random() * 6. + 4.),
                    0.8,
                    Color32::from_white_alpha(92),
                );
            }
        }
    }
    companion(c, &s);
}

fn companion(c: &Card, s: &Scene) {
    let lean = if s.wind {
        -(s.elapsed * 6.).sin() * 3. - 3.
    } else {
        0.
    };
    let c = &c.shifted(256. + lean, 101.);
    if s.wet {
        let b = (1. - s.elapsed * 5.).max(0.);
        let umbrella = c.scaled(-12., -17., 1. - b * 0.5);
        umbrella.seg((-12., 7.), (-16., -47.), 2.4, SUN);
        let canopy: [_; 25] = std::array::from_fn(|i| {
            let a = PI + i as f32 * PI / 24.;
            (-15. + 25. * a.cos(), -18. + 25. * a.sin())
        });
        umbrella.poly(&canopy, SUN);
        let middle: [_; 17] = std::array::from_fn(|i| {
            let a = PI + i as f32 * PI / 16.;
            (-15. + 11. * a.cos(), -18. + 25. * a.sin())
        });
        umbrella.poly(&middle, SUN_LIGHT);
        for dx in [-22., -12., 0., 12., 22.] {
            umbrella.circle(-15. + dx, -18., 1.3, if dx == 0. { SUN_LIGHT } else { SUN });
        }
    }
    for x in [-9., 9.] {
        c.fill(x - 4., 10., 8., 6., 3., rgb(0x181628));
    }
    c.vgrad(-22., -13., 44., 26., 13., rgb(0x282538), rgb(0x090a14));
    c.stroke(-22., -13., 44., 26., 13., 0.8, Color32::from_white_alpha(98));
    for d in [-1., 1.] {
        let x = d * 7. - 1.;
        if s.wet || s.wind {
            c.fill(x - 1.9, -5., 3.8, 8., 1.9, Color32::WHITE);
        } else {
            c.arc(x, -0.3, 3., PI, TAU, 2., Color32::WHITE);
        }
        c.fill(d * 12. - 3., 3., 5., 2.7, 1.3, rgb(0xff8da2));
    }
    if s.snow {
        c.fill(-19., -15., 37., 5., 2.5, Color32::WHITE);
        c.circle(36., 7., 9., SNOW);
        c.circle(36., -5., 6., Color32::WHITE);
        c.circle(34., -6., 1., Color32::BLACK);
        c.circle(38., -6., 1., Color32::BLACK);
        c.fill(29., -1., 14., 3., 1., rgb(0xea5840));
    }
}
