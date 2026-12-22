//! Keeps Windows' own notification banners away while the island shows the
//! same ones (`[notifications] only_here`).
//!
//! A banner is a window of Windows' shell experience host at a corner of the
//! screen. It is hidden as it comes, like the volume popup (`osd`): nothing in
//! Windows' settings changes, so once this app ends all is as before. The
//! notification itself stays in Windows' notification centre.

use std::cell::Cell;

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_SHOW, EVENT_OBJECT_UNCLOAKED, FindWindowExW, GetClassNameW, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible,
    OBJID_WINDOW, SW_HIDE, ShowWindowAsync, WINEVENT_OUTOFCONTEXT,
};
use windows::core::{PCWSTR, w};

const CLASS: PCWSTR = w!("Windows.UI.Core.CoreWindow");
const HOST: &str = "ShellExperienceHost.exe";
/// Larger than any banner (DIP). The notification centre, in a window of the
/// same class, takes the screen's whole height.
const MAX_W: i32 = 480;
const MAX_H: i32 = 560;

thread_local! {
    static ON: Cell<bool> = const { Cell::new(false) };
    /// The hooks, and the process they watch.
    static HOOKS: Cell<Option<(u32, [HWINEVENTHOOK; 3])>> = const { Cell::new(None) };
}

/// From now on banners are hidden, or no longer.
pub fn set(on: bool) {
    if ON.replace(on) == on {
        return;
    }
    if on {
        sweep();
    } else {
        unhook();
    }
}

fn unhook() {
    if let Some((_, hooks)) = HOOKS.take() {
        for h in hooks {
            unsafe {
                let _ = UnhookWinEvent(h);
            }
        }
    }
}

/// Whether a window of that class is a banner: small, and not one the user
/// opened, which would be in front.
fn is_banner(w: i32, h: i32, dpi: u32, in_front: bool) -> bool {
    let dip = |v: i32| v * 96 / dpi.max(96) as i32;
    !in_front && w > 0 && h > 0 && dip(w) <= MAX_W && dip(h) <= MAX_H
}

/// A notification came: hides its banner if it is up already, and watches the
/// process that shows them. Windows starts that one only when it needs it.
pub fn sweep() {
    if !ON.get() {
        return;
    }
    let mut at = None;
    // There are a few dozen; the bound only guards against a loop.
    for _ in 0..256 {
        let Ok(h) = (unsafe { FindWindowExW(None, at, CLASS, None) }) else { break };
        at = Some(h);
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
        if watched() != Some(pid) {
            if !crate::taskmgr::sys::exe_path(pid).is_some_and(|p| p.rsplit('\\').next().is_some_and(|n| n.eq_ignore_ascii_case(HOST))) {
                continue;
            }
            watch(pid);
        }
        hide_if_banner(h);
    }
}

fn watched() -> Option<u32> {
    let now = HOOKS.take();
    HOOKS.set(now);
    now.map(|(pid, _)| pid)
}

fn watch(pid: u32) {
    unhook();
    let hook = |event| unsafe { SetWinEventHook(event, event, None, Some(on_show), pid, 0, WINEVENT_OUTOFCONTEXT) };
    // It comes without a height and only then grows. Until it has one it could
    // still be the notification centre, so that moment is waited for.
    HOOKS.set(Some((pid, [hook(EVENT_OBJECT_SHOW), hook(EVENT_OBJECT_UNCLOAKED), hook(EVENT_OBJECT_LOCATIONCHANGE)])));
}

fn hide_if_banner(h: HWND) {
    let mut r = RECT::default();
    unsafe {
        if !IsWindowVisible(h).as_bool() || GetWindowRect(h, &mut r).is_err() {
            return;
        }
        if is_banner(r.right - r.left, r.bottom - r.top, GetDpiForWindow(h), GetForegroundWindow() == h) {
            let _ = ShowWindowAsync(h, SW_HIDE);
        }
    }
}

unsafe extern "system" fn on_show(_hook: HWINEVENTHOOK, _event: u32, hwnd: HWND, object: i32, child: i32, _thread: u32, _time: u32) {
    if object != OBJID_WINDOW.0 || child != 0 || !ON.get() {
        return;
    }
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
    // SAFETY: CLASS is a static string literal.
    if buf[..n.min(buf.len())] == *unsafe { CLASS.as_wide() } {
        hide_if_banner(hwnd);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_banner_is_hidden_but_never_the_notification_centre() {
        assert!(is_banner(495, 190, 120, false));
        assert!(!is_banner(495, 1300, 120, false));
        assert!(!is_banner(495, 190, 120, true), "opened by the user");
        assert!(!is_banner(1920, 1080, 96, false) && !is_banner(495, 0, 120, false), "no height yet: not known");
    }
}
