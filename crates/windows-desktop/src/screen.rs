//! How often the screens show a new picture.

#![expect(unsafe_code, reason = "Windows has a C interface")]

use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use roamer_protocol::rate;
use windows::{
    Win32::{
        Foundation::HWND,
        Graphics::Gdi::{
            DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, GetMonitorInfoW, HMONITOR,
            MONITOR_DEFAULTTONEAREST, MONITORINFOEXW, MonitorFromWindow,
        },
    },
    core::PCWSTR,
};

/// How long an answer counts. The user can choose another mode at any time.
const FRESH: Duration = Duration::from_secs(1);

/// Remembers what Windows has said, because the question comes with every picture.
#[derive(Default)]
pub struct Refresh(BTreeMap<isize, (Instant, u32)>);

impl Refresh {
    /// What the monitor has that shows most of a window, in thousandths of a Hz.
    pub fn of(&mut self, window: HWND) -> u32 {
        // SAFETY: takes no pointers. There is always a nearest one.
        let monitor = unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) };
        let now = Instant::now();
        let known = self.0.entry(monitor.0 as isize);
        let known = known.or_insert_with(|| (now, of_monitor(monitor)));
        if now - known.0 > FRESH {
            *known = (now, of_monitor(monitor));
        }
        known.1
    }
}

/// What a monitor has, in thousandths of a Hz.
pub fn of_monitor(monitor: HMONITOR) -> u32 {
    let mut about = MONITORINFOEXW::default();
    about.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    let mut mode = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..DEVMODEW::default()
    };
    // SAFETY: both structures are as large as they say, and the name in the first one ends
    // with a zero.
    let is_known = unsafe {
        GetMonitorInfoW(monitor, (&raw mut about).cast()).as_bool()
            && EnumDisplaySettingsW(
                PCWSTR(about.szDevice.as_ptr()),
                ENUM_CURRENT_SETTINGS,
                &mut mode,
            )
            .as_bool()
    };
    let hertz = if is_known { mode.dmDisplayFrequency } else { 0 };
    in_thousandths(hertz)
}

/// Windows cuts off what comes after the point, so 59 means 59.94. A little more than the
/// screen shows does no harm, but a little less would leave some refreshes without a picture.
fn in_thousandths(hertz: u32) -> u32 {
    match hertz {
        // Whatever the driver takes.
        0 | 1 => rate::USUAL,
        // 59, 119, 143 and 239 are among them.
        cut if cut % 12 == 11 || cut == 74 || cut == 164 => (cut + 1).saturating_mul(1000),
        whole => whole.saturating_mul(1000),
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::UI::WindowsAndMessaging::GetDesktopWindow;

    use super::*;

    #[test]
    fn a_rate_that_was_cut_off_counts_as_the_next_one() {
        for (hertz, expected) in [
            (0, 60),
            (1, 60),
            (59, 60),
            (60, 60),
            (74, 75),
            (75, 75),
            (119, 120),
            (143, 144),
            (144, 144),
            (164, 165),
            (165, 165),
            (239, 240),
            (240, 240),
        ] {
            assert_eq!(in_thousandths(hertz), expected * 1000, "{hertz}");
        }
    }

    #[test]
    fn windows_says_how_fast_a_screen_is() {
        // SAFETY: takes no pointers.
        let window = unsafe { GetDesktopWindow() };
        assert!((20_000..1_000_000).contains(&Refresh::default().of(window)));
    }
}
