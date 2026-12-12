//! 时光岛自己的时钟。停留在其他页面时不推进，也不追赶后台经过的时间。
use super::{weather::Kind, Env};
use crate::anim::smoothstep;
use std::time::Duration;

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct Scene {
    pub sun: f32,
    pub night: f32,
    pub dusk: f32,
    pub cloud: f32,
    pub rain: f32,
    pub snow: f32,
    pub wind: f32,
}

impl Scene {
    pub fn at(daylight: f32, day_minutes: f32, kind: Kind, windy: bool) -> Self {
        let distance = (0.5 - (daylight - 0.5).abs()) * day_minutes;
        Self {
            sun: daylight.clamp(0., 1.),
            night: 1. - smoothstep(-50., 40., distance),
            dusk: 1. - smoothstep(30., 170., distance),
            cloud: match kind {
                Kind::Sun | Kind::Moon => 0.,
                Kind::Partly | Kind::PartlyNight => 0.12,
                Kind::Cloud => 0.55,
                _ => 1.,
            },
            rain: match kind {
                Kind::Drizzle => 0.34,
                Kind::Rain => 0.7,
                Kind::Shower | Kind::Thunder => 1.,
                _ => 0.,
            },
            snow: if kind == Kind::Snow { 1. } else { 0. },
            wind: if windy { 1. } else { 0. },
        }
    }

    fn blend(self, to: Self, f: f32) -> Self {
        let mix = |a: f32, b: f32| if (a - b).abs() < 0.001 { b } else { a + (b - a) * f };
        Self {
            sun: mix(self.sun, to.sun),
            night: mix(self.night, to.night),
            dusk: mix(self.dusk, to.dusk),
            cloud: mix(self.cloud, to.cloud),
            rain: mix(self.rain, to.rain),
            snow: mix(self.snow, to.snow),
            wind: mix(self.wind, to.wind),
        }
    }
}

#[derive(Default)]
pub(super) struct Motion {
    last: Option<f64>,
    elapsed: f32,
    scene: Scene,
}

impl Motion {
    pub fn frame(&mut self, goal: Scene, env: &Env, active: bool) -> (Scene, f32, Option<Duration>) {
        let dt = self.last.map(|t| (env.t - t).clamp(0., 0.15) as f32);
        self.last = active.then_some(env.t);
        let mut changing = false;
        if let Some(dt) = dt.filter(|_| active) {
            self.elapsed += dt;
            if self.scene != goal {
                self.scene = self.scene.blend(goal, 1. - (-9. * dt).exp());
                changing = self.scene != goal;
            }
        } else {
            self.scene = goal;
        }
        let ms = if !env.charging && env.battery.is_some_and(|v| v <= 20) {
            125
        } else if changing || goal.rain > 0. || goal.snow > 0. {
            60
        } else {
            83
        };
        (
            self.scene,
            self.elapsed,
            active.then(|| Duration::from_millis(ms)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn twilight_and_drags_do_not_cut_between_palettes() {
        let scene = |minute: f32| Scene::at(minute / 720., 720., Kind::Sun, false);
        for m in [0., 720.] {
            let twilight = scene(m).night;
            assert!((0.3..0.7).contains(&twilight));
            assert!((scene(m - 1.).night - scene(m + 1.).night).abs() < 0.04);
        }
        let mut motion = Motion::default();
        let mut env = Env::default();
        motion.frame(scene(360.), &env, true);
        env.t = 0.05;
        let (first, t, delay) = motion.frame(scene(840.), &env, true);
        assert!(first.night > 0. && first.night < 0.5 && delay.is_some());
        env.t += 300.;
        assert_eq!(motion.frame(scene(840.), &env, false).2, None);
        env.battery = Some(8);
        env.charging = false;
        let (last, resumed, delay) = motion.frame(scene(840.), &env, true);
        assert_eq!(t, resumed);
        assert_eq!(last.night, 1.);
        assert_eq!(delay, Some(Duration::from_millis(125)));
    }
}
