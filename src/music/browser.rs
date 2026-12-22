//! "Previous" for a video in a browser that offers none (YouTube).
//!
//! Windows' media controls can only send such a video to its start. Every
//! browser knows the "back" key of a keyboard, though, and that leads to the
//! video before. It goes to the browser's window as Windows itself sends it,
//! and only while the tab in front there is the one that plays: another tab
//! must not go back instead.

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetClassNameW, GetWindowTextW, IsWindowVisible, PostMessageW, WM_APPCOMMAND};
use windows::core::BOOL;

const BACKWARD: isize = 1;
/// The windows of Chrome, Edge, Brave, Opera and Vivaldi, and of Firefox.
const CLASSES: [&str; 2] = ["Chrome_WidgetWin_1", "MozillaWindowClass"];

/// Whether a window of class `class`, called `window`, has the tab with the
/// video `title` in front.
fn shows(class: &str, window: &str, title: &str) -> bool {
    let title = title.trim();
    !title.is_empty() && CLASSES.contains(&class) && window.contains(title)
}

/// Sends the browser that plays `title` back a page. False when no window has
/// that tab in front.
pub fn back(title: &str) -> bool {
    struct Look<'a> {
        title: &'a str,
        found: Option<HWND>,
    }
    unsafe extern "system" fn each(h: HWND, l: LPARAM) -> BOOL {
        let look = unsafe { &mut *(l.0 as *mut Look) };
        let (mut class, mut name) = ([0u16; 64], [0u16; 1024]);
        let (c, n) = unsafe { (GetClassNameW(h, &mut class) as usize, GetWindowTextW(h, &mut name) as usize) };
        let text = |b: &[u16], n: usize| String::from_utf16_lossy(&b[..n.min(b.len())]);
        if unsafe { IsWindowVisible(h) }.as_bool() && shows(&text(&class, c), &text(&name, n), look.title) {
            look.found = Some(h);
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut look = Look { title, found: None };
    unsafe {
        // Stopping at the find reads as an error; what was found counts.
        let _ = EnumWindows(Some(each), LPARAM(&raw mut look as isize));
        look.found.is_some_and(|h| PostMessageW(Some(h), WM_APPCOMMAND, WPARAM(h.0 as usize), LPARAM(BACKWARD << 16)).is_ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_browser_with_that_video_in_front_goes_back() {
        assert!(shows("Chrome_WidgetWin_1", "(3) Paper lanterns - YouTube - Work - Browser", "Paper lanterns"));
        assert!(!shows("Chrome_WidgetWin_1", "Mail - Browser", "Paper lanterns"));
        assert!(!shows("Notepad", "Paper lanterns", "Paper lanterns"));
        assert!(!shows("Chrome_WidgetWin_1", "Anything", " "));
    }
}
