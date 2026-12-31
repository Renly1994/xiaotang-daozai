//! Select a temporary display without mutating the preferred display.
use super::App;
use crate::display_layout::{selected, Bounds, Display, Fullscreen, PRIMARY_FULLSCREEN_FALLBACK};

impl App {
    pub fn fullscreen_fallback_enabled(&self) -> bool {
        self.settings.display_id == PRIMARY_FULLSCREEN_FALLBACK
    }

    /// Temporarily use a free display without changing the saved display preference.
    pub fn fullscreen_home_bounds(&self) -> Option<Bounds> {
        if !self.fullscreen_fallback_enabled() {
            return None;
        }
        selected(&self.displays, "").map(|display| display.bounds)
    }

    pub fn update_fullscreen_fallback(&mut self, home: Option<Fullscreen>, active: Option<Fullscreen>) {
        if !self.fullscreen_fallback_enabled() {
            self.fullscreen_fallback_display = None;
            return;
        }
        // An explicit position drag takes priority over automatic relocation.
        if self.dragging_position() {
            if self
                .fullscreen_fallback_display
                .as_ref()
                .is_some_and(|id| !self.displays.iter().any(|d| d.id == *id))
            {
                self.fullscreen_fallback_display = None;
            }
            return;
        }
        if home.is_none() {
            self.fullscreen_fallback_display = None;
            return;
        }
        let next = selected(&self.displays, "")
            .and_then(|preferred| fullscreen_fallback_display(&self.displays, preferred, home, active, &self.settings))
            .map(|d| d.id.as_str());
        if next != self.fullscreen_fallback_display.as_deref() {
            self.fullscreen_fallback_display = next.map(str::to_owned);
        }
    }
}
/// Pick a free alternate display only when stock protection would hide the preferred one.
pub(crate) fn fullscreen_fallback_display<'a>(
    displays: &'a [Display],
    preferred: &Display,
    home: Option<Fullscreen>,
    active: Option<Fullscreen>,
    settings: &crate::model::Settings,
) -> Option<&'a Display> {
    if !home.is_some_and(|full| full.hides_island(settings, Some(preferred.bounds), false)) {
        return None;
    }
    displays
        .iter()
        .filter(|d| d.id != preferred.id && d.bounds != preferred.bounds)
        .filter(|d| !active.is_some_and(|full| full.hides_island(settings, Some(d.bounds), false)))
        .min_by(|left, right| (!left.primary, left.id.as_str()).cmp(&(!right.primary, right.id.as_str())))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fullscreen_fallback_prefers_a_free_monitor_and_handles_disconnect() {
        let primary = Bounds {
            left: 0,
            top: 0,
            right: 3840,
            bottom: 2160,
        };
        let secondary = Bounds {
            left: 3840,
            top: 0,
            right: 6400,
            bottom: 1440,
        };
        let third = Bounds {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1080,
        };
        let display = |id: &str, bounds, primary| Display {
            id: id.into(),
            label: id.into(),
            bounds,
            work: bounds,
            auto_bottom: 0,
            primary,
            dpi: 96,
            refresh_millihertz: 60000,
        };
        let displays = [
            display("lg", primary, true),
            display("acer", secondary, false),
            display("third", third, false),
        ];
        let game = Fullscreen {
            monitor: primary,
            game: true,
        };
        let video = Fullscreen {
            monitor: secondary,
            game: false,
        };
        let mut settings = crate::model::Settings::default();
        assert_eq!(
            fullscreen_fallback_display(&displays, &displays[0], Some(game), Some(game), &settings)
                .unwrap()
                .id,
            "acer"
        );
        assert_eq!(
            fullscreen_fallback_display(&displays, &displays[0], Some(game), Some(video), &settings)
                .unwrap()
                .id,
            "third"
        );
        assert!(
            fullscreen_fallback_display(&displays[..2], &displays[0], Some(game), Some(video), &settings).is_none()
        );
        assert!(fullscreen_fallback_display(&displays[..1], &displays[0], Some(game), Some(game), &settings).is_none());
        assert!(fullscreen_fallback_display(&displays, &displays[0], None, Some(video), &settings).is_none());
        assert_eq!(
            fullscreen_fallback_display(&displays, &displays[1], Some(video), Some(video), &settings)
                .unwrap()
                .id,
            "lg"
        );
        settings.hide_fullscreen = false;
        assert!(fullscreen_fallback_display(&displays, &displays[1], Some(video), Some(video), &settings).is_none());
        assert!(fullscreen_fallback_display(&displays, &displays[0], Some(game), Some(game), &settings).is_some());
        settings.fullscreen_game_guard = false;
        assert!(fullscreen_fallback_display(&displays, &displays[0], Some(game), Some(game), &settings).is_none());
    }
}
