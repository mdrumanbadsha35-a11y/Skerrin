//! Says when the battery starts to charge, and when it runs low.

use windows::Win32::Foundation::{HANDLE, HWND};
use windows::Win32::System::Power::{HPOWERNOTIFY, RegisterPowerSettingNotification, UnregisterPowerSettingNotification};
use windows::Win32::System::SystemServices::{GUID_ACDC_POWER_SOURCE, GUID_BATTERY_PERCENTAGE_REMAINING};
use windows::Win32::UI::WindowsAndMessaging::DEVICE_NOTIFY_WINDOW_HANDLE;

use super::PopupKind;
use crate::log;

/// Each is said once on the way down (per cent).
const LOW: [u8; 2] = [20, 10];

/// Windows tells `hwnd` of every change (`WM_POWERBROADCAST`) while this lives.
pub struct BatteryWatch {
    told: Vec<HPOWERNOTIFY>,
    seen: Seen,
}

impl BatteryWatch {
    pub fn new(hwnd: HWND) -> BatteryWatch {
        let ask = |what| unsafe { RegisterPowerSettingNotification(HANDLE(hwnd.0), what, DEVICE_NOTIFY_WINDOW_HANDLE) };
        let told = [&GUID_ACDC_POWER_SOURCE, &GUID_BATTERY_PERCENTAGE_REMAINING].into_iter().filter_map(|g| ask(g).inspect_err(|e| log::debug(&format!("battery watch failed: {e}"))).ok()).collect();
        let mut seen = Seen::default();
        // How it is now is no news.
        seen.look(crate::controls::system::battery());
        BatteryWatch { told, seen }
    }

    /// Something about the power has changed: what there is to say of it.
    pub fn look(&mut self) -> Option<PopupKind> {
        self.seen.look(crate::controls::system::battery())
    }
}

impl Drop for BatteryWatch {
    fn drop(&mut self) {
        for h in self.told.drain(..) {
            let _ = unsafe { UnregisterPowerSettingNotification(h) };
        }
    }
}

#[derive(Default)]
struct Seen {
    /// Whether it was on the mains; None before the first look.
    plugged: Option<bool>,
    /// The lowest of `LOW` said since it was.
    said: Option<u8>,
}

impl Seen {
    fn look(&mut self, now: Option<(u8, bool)>) -> Option<PopupKind> {
        let (percent, plugged) = now?;
        let was = self.plugged.replace(plugged);
        if plugged {
            self.said = None;
            return (was == Some(false)).then_some(PopupKind::Battery { percent, plugged });
        }
        let level = LOW.into_iter().filter(|l| percent <= *l).min()?;
        let news = self.said.is_none_or(|s| level < s);
        self.said = Some(self.said.map_or(level, |s| s.min(level)));
        (news && was.is_some()).then_some(PopupKind::Battery { percent, plugged })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugging_in_is_said_and_each_low_level_once_on_the_way_down() {
        let mut s = Seen::default();
        let mut at = |percent, plugged| matches!(s.look(Some((percent, plugged))), Some(PopupKind::Battery { .. }));
        assert!(!at(50, true), "as it was at the start");
        assert!(!at(50, false), "unplugging needs no words");
        assert!(at(50, true) && !at(51, true));
        assert!(!at(21, false) && at(20, false) && !at(19, false));
        assert!(!at(21, false) && !at(20, false), "it goes up and down by one");
        assert!(at(10, false) && !at(9, false) && !at(12, false) && !at(10, false));
        assert!(at(12, true) && at(12, false), "unplugged again too soon");
    }

    #[test]
    fn a_pc_without_a_battery_and_one_started_low_say_nothing() {
        let mut s = Seen::default();
        assert!(s.look(None).is_none());
        assert!(s.look(Some((15, false))).is_none() && s.look(Some((14, false))).is_none());
        assert!(s.look(Some((10, false))).is_some());
    }
}
