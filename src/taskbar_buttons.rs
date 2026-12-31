//! Bounded button-position cache for taskbar docking. Owned by one
//! taskbar worker and discarded when its target changes or polling pauses.
use super::Bounds;
use windows::Win32::{
    Foundation::{HWND, POINT},
    UI::WindowsAndMessaging::{GetCursorPos, GetForegroundWindow},
};

// Cache only the expensive cross-process button walk. Keep the existing
// geometry, theme, embedded-window and z-order checks at their normal rates.
#[derive(PartialEq)]
struct ShellState {
    window: isize,
    bar: Bounds,
    tray: Option<Bounds>,
    foreground: isize,
}

#[derive(Default)]
pub(super) struct ButtonCache {
    shell: Option<ShellState>,
    buttons: Vec<(i32, i32)>,
    skipped: u32,
}

impl ButtonCache {
    // Recheck background-only XAML changes even without a foreground event.
    const MAX_SKIPS: u32 = 4;

    fn refresh(
        &mut self,
        shell: ShellState,
        interacting: bool,
        read: impl FnOnce() -> Option<Vec<(i32, i32)>>,
    ) -> bool {
        if !interacting && self.shell.as_ref() == Some(&shell) && self.skipped < Self::MAX_SKIPS {
            self.skipped += 1;
            return true;
        }
        let changed = self.shell.as_ref() != Some(&shell);
        let Some(buttons) = read().filter(|buttons| !buttons.is_empty()) else {
            self.shell = None;
            return false;
        };
        // After a shell change allow the taskbar one more sample to settle.
        self.skipped = if changed || interacting || buttons != self.buttons {
            Self::MAX_SKIPS
        } else {
            0
        };
        self.shell = Some(shell);
        self.buttons = buttons;
        true
    }

    pub(super) unsafe fn read(
        &mut self,
        hwnd: HWND,
        bar: Bounds,
        tray: Option<Bounds>,
        read: impl FnOnce() -> Option<Vec<(i32, i32)>>,
    ) -> Option<Vec<(i32, i32)>> {
        let shell = ShellState {
            window: hwnd.0 as isize,
            bar,
            tray,
            foreground: GetForegroundWindow().0 as isize,
        };
        let mut cursor = POINT::default();
        let interacting = GetCursorPos(&mut cursor).is_err()
            || (bar.left..bar.right).contains(&cursor.x) && (bar.top..bar.bottom).contains(&cursor.y);
        self.refresh(shell, interacting, read).then(|| self.buttons.clone())
    }
}

#[test]
fn stable_taskbar_bounds_button_walks_and_invalidates_on_changes() {
    let shell = |foreground| ShellState {
        window: 1,
        bar: Bounds {
            left: 0,
            top: 950,
            right: 1920,
            bottom: 1000,
        },
        tray: None,
        foreground,
    };
    let mut cache = ButtonCache::default();
    let calls = std::cell::Cell::new(0);
    let read = || {
        calls.set(calls.get() + 1);
        Some(vec![(10, 100)])
    };
    for _ in 0..60 {
        assert!(cache.refresh(shell(1), false, read));
    }
    assert_eq!(calls.get(), 13);
    assert!(cache.refresh(shell(2), false, read));
    assert!(cache.refresh(shell(2), false, read));
    assert!(cache.refresh(shell(2), true, read));
    assert!(cache.refresh(shell(2), false, read));
    assert_eq!(calls.get(), 17);
    let mut moved = shell(2);
    moved.bar.top -= 10;
    assert!(!cache.refresh(moved, false, || None));
    assert!(!cache.refresh(shell(2), false, || Some(Vec::new())));
    assert!(cache.refresh(shell(2), false, read));
    assert_eq!(calls.get(), 18);
}


#[test]
fn cache_revalidates_background_changes_and_tray_changes() {
    let shell = |tray| ShellState {
        window: 1,
        bar: Bounds { left: 0, top: 950, right: 1920, bottom: 1000 },
        tray,
        foreground: 2,
    };
    let mut cache = ButtonCache::default();
    let original = vec![(10, 100)];
    let changed = vec![(10, 180)];
    // A taskbar or foreground transition gets two samples before reuse.
    assert!(cache.refresh(shell(None), false, || Some(original.clone())));
    assert!(cache.refresh(shell(None), false, || Some(original.clone())));
    for _ in 0..ButtonCache::MAX_SKIPS {
        assert!(cache.refresh(shell(None), false, || panic!("stable cache should skip")));
        assert_eq!(cache.buttons, original);
    }
    // A background-only icon change is observed by the bounded full rescan.
    assert!(cache.refresh(shell(None), false, || Some(changed.clone())));
    assert_eq!(cache.buttons, changed);
    let tray = Some(Bounds { left: 1700, top: 950, right: 1920, bottom: 1000 });
    assert!(cache.refresh(shell(tray), false, || Some(original.clone())));
    assert_eq!(cache.buttons, original);
    // Never reuse a stale cache after UI Automation fails.
    assert!(!cache.refresh(shell(tray), true, || None));
    assert!(cache.refresh(shell(tray), false, || Some(changed.clone())));
    assert_eq!(cache.buttons, changed);
}
