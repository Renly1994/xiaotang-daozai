//! Taskbar-only music presentation; the ordinary floating island retains its original lyrics.
use super::*;

#[derive(Clone)]
pub(super) struct LyricSample {
    pub track: String,
    pub text: String,
    pub position: f64,
    pub start: f64,
    pub end: f64,
    pub playing: bool,
}
#[derive(Clone)]
struct Scroll {
    track: String,
    text: String,
    previous: Option<(String, f32)>,
    turn: Spring,
    at: f64,
    position: f64,
    offset: f32,
}

#[derive(Clone)]
struct MusicTransition {
    sample: Option<LyricSample>,
    mix: Spring,
    at: f64,
}

/// A visual snapshot only: playback, pet and settings remain owned by App.
pub(super) fn music_transition(
    ctx: &egui::Context,
    sample: Option<LyricSample>,
) -> (Option<LyricSample>, f32, bool) {
    let id = egui::Id::new("taskbar-music-transition");
    let now = ctx.input(|i| i.time);
    let result = ctx.data_mut(|data| {
        let target = if sample.is_some() { 1.0 } else { 0.0 };
        let mut state = data
            .get_temp::<MusicTransition>(id)
            .unwrap_or(MusicTransition {
                sample: None,
                mix: Spring::new(target, CLOSE.0, CLOSE.1),
                at: now,
            });
        state.mix.target = target;
        if sample.is_some() {
            state.sample = sample;
        }
        if now > state.at {
            state.mix.step((now - state.at).min(0.1) as f32);
        }
        state.at = now;
        let moving = !state.mix.settled(1.0);
        if target == 0.0 && !moving {
            state.sample = None;
        }
        let result = (state.sample.clone(), state.mix.pos.clamp(0.0, 1.0), moving);
        data.insert_temp(id, state);
        result
    });
    if result.2 {
        ctx.request_repaint_after(std::time::Duration::from_millis(16));
    }
    result
}

impl App {
    pub(super) fn lyric_preview_active(&self) -> bool {
        self.notice
            .as_ref()
            .is_some_and(|a| a.simulated && a.title == "同步歌词")
    }
    pub(super) fn taskbar_lyrics_active(&self) -> bool {
        (!self.side() || self.taskbar_dock.is_some())
            && !self.browser_minimal_active
            && (self.lyric_preview_active()
                && self.notification_debug.lyric_setting_at_send == self.settings.island_lyrics
                || self.settings.island_lyrics
                    && self.settings.visible_pages[0]
                    && self.media.is_music())
    }
    pub(super) fn collapsed_lyric_sample(&self) -> Option<LyricSample> {
        if self.lyric_preview_active() {
            if self.notification_debug.lyric_setting_at_send != self.settings.island_lyrics {
                return None;
            }
            let d = &self.notification_debug;
            let mut lines: Vec<_> = d
                .body
                .lines()
                .filter(|line| !line.trim().is_empty())
                .map(str::to_string)
                .collect();
            if lines.is_empty() {
                lines.push("这是第一句正在播放的歌词".into());
            }
            if lines.len() == 1 {
                lines.extend([
                    "第二句歌词随播放进度平滑滚动".into(),
                    "这是一句比较长的歌词，用来检查横向滚动、暂停和拖动播放进度后的同步效果".into(),
                ]);
            }
            let index = (d.lyric_position / 6.0) as usize % lines.len();
            return Some(LyricSample {
                track: "debug-lyrics".into(),
                text: lines[index].clone(),
                position: d.lyric_position,
                start: (d.lyric_position / 6.0).floor() * 6.0,
                end: (d.lyric_position / 6.0).floor() * 6.0 + 6.0,
                playing: d.lyric_playing,
            });
        }
        if !self.taskbar_lyrics_active() {
            return None;
        }
        let position = self.lyric_position().max(0.0) as f64;
        let track = format!("{}|{}", self.media.title, self.media.artist);
        if !self.music_lyrics_limited() && lyric_key_matches(&self.ly.key, &self.media) {
            if let Some(lyrics) = self.ly.lyrics.as_ref().filter(|lyrics| lyrics.synced) {
                if let Some(index) = lyrics.index_at(position as f32) {
                    let line = &lyrics.lines[index];
                    return Some(LyricSample {
                        track,
                        text: if line.text.trim().is_empty() {
                            crate::tr!("间奏", "Interlude").into()
                        } else {
                            line.text.trim().into()
                        },
                        position,
                        start: line.t as f64,
                        end: lyrics
                            .lines
                            .iter()
                            .skip(index + 1)
                            .find(|next| next.t > line.t)
                            .map_or(self.media.duration.max(position + 6.0), |line| {
                                line.t as f64
                            }),
                        playing: self.media.playing,
                    });
                } else {
                    return Some(LyricSample {
                        track,
                        text: crate::tr!("前奏", "Intro").into(),
                        position,
                        start: 0.0,
                        end: lyrics.lines.first().map_or(6.0, |line| line.t as f64),
                        playing: self.media.playing,
                    });
                }
            }
        }
        Some(LyricSample {
            track,
            text: self.media.title.clone(),
            position,
            start: (position / 14.0).floor() * 14.0,
            end: (position / 14.0).floor() * 14.0 + 14.0,
            playing: self.media.playing,
        })
    }

    pub(super) fn paint_collapsed_lyrics(
        &self,
        c: &Card,
        width: f32,
        height: f32,
        sample: &LyricSample,
    ) {
        let size = 16.0;
        let room = (width - 24.0).max(1.0);
        let overflow = (c.text_w(&sample.text, size, W::Semibold) - room).max(0.0);
        let progress = if sample.end > sample.start {
            ((sample.position - sample.start) / (sample.end - sample.start)).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        let offset = overflow * smoothstep(0.12, 0.88, progress);
        let id = egui::Id::new("taskbar-lyric-scroll");
        let now = c.ui.ctx().input(|i| i.time);
        let mut state =
            c.ui.ctx()
                .data_mut(|data| data.get_temp::<Scroll>(id))
                .unwrap_or(Scroll {
                    track: sample.track.clone(),
                    text: sample.text.clone(),
                    previous: None,
                    turn: Spring::new(1.0, 330.0, 1.0),
                    at: now,
                    position: sample.position,
                    offset,
                });
        let seek = (sample.position - state.position).abs() > 1.0;
        if state.track != sample.track || seek || (!sample.playing && state.text != sample.text) {
            state.previous = None;
            state.text = sample.text.clone();
            state.track = sample.track.clone();
            state.turn.snap(1.0);
        } else if state.text != sample.text {
            state.previous = Some((state.text.clone(), state.offset));
            state.text = sample.text.clone();
            state.turn.snap(0.0);
            state.turn.target = 1.0;
        }
        if sample.playing && now > state.at {
            state.turn.step((now - state.at).min(0.1) as f32);
        }
        state.at = now;
        state.position = sample.position;
        state.offset = offset;
        if state.turn.settled(1.0) {
            state.previous = None;
        }
        c.ui.ctx()
            .data_mut(|data| data.insert_temp(id, state.clone()));
        let clip = c.clipped(12.0, 2.0, room, height - 4.0);
        let p = state.turn.pos.clamp(0.0, 1.0);
        let x = if overflow > 0.0 {
            12.0 - offset
        } else {
            width / 2.0
        };
        let align = if overflow > 0.0 { H::Left } else { H::Center };
        clip.faded(p).centered_text(
            x,
            height / 2.0 + (1.0 - p) * height * 0.7,
            &sample.text,
            size,
            W::Semibold,
            theme::WHITE,
            align,
        );
        if let Some((text, old_offset)) = &state.previous {
            let old_overflow = c.text_w(text, size, W::Semibold) > room;
            clip.faded(1.0 - p).centered_text(
                if old_overflow {
                    12.0 - *old_offset
                } else {
                    width / 2.0
                },
                height / 2.0 - p * height * 0.7,
                text,
                size,
                W::Semibold,
                theme::WHITE,
                if old_overflow { H::Left } else { H::Center },
            );
        }
        if sample.playing {
            c.ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(16));
        }
    }
}
