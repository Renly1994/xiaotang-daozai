//! Keep the preferred fullscreen owner across foreground changes. Selection
//! belongs to the UI, observations may also come from the system worker.
use super::{covering_monitor, Bounds, Foreground, Fullscreen};
use windows::Win32::{
    Foundation::HWND,
    Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST},
    System::Threading::GetCurrentProcessId,
    UI::WindowsAndMessaging::GetWindowThreadProcessId,
};

#[derive(Clone, Copy)]
pub(super) enum FullscreenQuery {
    // The observer follows the UI's selection. Only the UI can disable tracking.
    Observe,
    Select(Option<Bounds>),
}

#[derive(Default)]
pub(super) struct HomeTracker {
    bounds: Option<Bounds>,
    window: Option<(Foreground, Fullscreen)>,
}

impl HomeTracker {
    pub(super) fn select(&mut self, query: FullscreenQuery) -> bool {
        if let FullscreenQuery::Select(bounds) = query {
            if self.bounds != bounds {
                self.bounds = bounds;
                self.window = None;
                return true;
            }
        }
        false
    }

    pub(super) fn observe(
        &mut self,
        hwnd: HWND,
        active: Option<Fullscreen>,
        owner: Option<Foreground>,
    ) -> Option<Fullscreen> {
        self.update(active, owner, |previous, home| unsafe {
            let window = HWND(previous.hwnd as *mut _);
            if covering_monitor(window) != Some(home) || window_pid(window) != previous.pid {
                return false;
            }
            // The owner is known to cover home. Only inspect the foreground PID
            // when it could actually obscure the retained fullscreen window.
            retain_home(monitor_bounds(hwnd) == Some(home), || {
                window_pid(hwnd) == GetCurrentProcessId()
            })
        })
    }

    fn update(
        &mut self,
        active: Option<Fullscreen>,
        owner: Option<Foreground>,
        retain: impl FnOnce(Foreground, Bounds) -> bool,
    ) -> Option<Fullscreen> {
        let home = self.bounds?;
        if let Some(full) = active.filter(|full| full.monitor == home) {
            self.window = owner.map(|owner| (owner, full));
            return Some(full);
        }
        self.window = self.window.filter(|(previous, _)| retain(*previous, home));
        self.window.map(|(_, full)| full)
    }
}

fn retain_home(foreground_on_home: bool, own_window: impl FnOnce() -> bool) -> bool {
    !foreground_on_home || own_window()
}

unsafe fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    pid
}

unsafe fn monitor_bounds(hwnd: HWND) -> Option<crate::display_layout::Bounds> {
    if hwnd.0.is_null() {
        return None;
    }
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info).as_bool() {
        return None;
    }
    let r = info.rcMonitor;
    Some(crate::display_layout::Bounds {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAX: Foreground = Foreground {
        hwnd: 100,
        pid: 7,
        root_owner: 100,
        app_window: true,
    };

    #[test]
    fn fullscreen_foreground_other_monitor_skips_identity_query() {
        assert!(retain_home(false, || panic!("unneeded PID query")));
        assert!(retain_home(true, || true));
        assert!(!retain_home(true, || false));
    }

    #[test]
    fn fullscreen_background_poll_preserves_home_until_close_or_deselection() {
        let monitor = Bounds {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let game = Fullscreen { monitor, game: true };
        let mut tracker = HomeTracker::default();
        assert!(tracker.select(FullscreenQuery::Select(Some(monitor))));
        assert_eq!(tracker.update(Some(game), Some(MAX), |_, _| false), Some(game));
        for query in [
            FullscreenQuery::Select(Some(monitor)),
            FullscreenQuery::Observe,
            FullscreenQuery::Select(Some(monitor)),
        ] {
            assert!(!tracker.select(query));
            assert_eq!(
                tracker.update(None, None, |owner, home| owner == MAX && home == monitor),
                Some(game)
            );
        }
        assert_eq!(tracker.update(None, None, |_, _| false), None);
        tracker.update(Some(game), Some(MAX), |_, _| false);
        assert!(tracker.select(FullscreenQuery::Select(None)));
        assert_eq!(tracker.update(None, None, |_, _| true), None);
    }
}
