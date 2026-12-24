//! The overlay window: class registration, styles and the window procedure.
//!
//! The window is a borderless, topmost tool window that never activates on
//! click. Its rectangle always matches the island (see `App::place`), so
//! clicks anywhere else go straight to the windows underneath.

use std::cell::Cell;

use windows::Win32::Graphics::Gdi::{CreateRectRgn, DeleteObject, SetWindowRgn};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::StationsAndDesktops::{CloseDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS, OpenInputDesktop};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, GWLP_USERDATA, GetWindowLongPtrW, IDC_ARROW, LoadCursorW,
    DestroyWindow, ENDSESSION_CLOSEAPP, EndMenu, MA_NOACTIVATE, PostQuitMessage, RegisterClassExW, SetWindowLongPtrW, WM_CLOSE, WM_DESTROY, WM_ENDSESSION, WM_MOUSEACTIVATE, WNDCLASSEXW,
    WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_EX_LAYERED, WS_EX_TRANSPARENT,
    GWL_EXSTYLE, LWA_ALPHA, SetLayeredWindowAttributes, WM_DISPLAYCHANGE, WM_POWERBROADCAST, WM_QUERYENDSESSION, WM_SETTINGCHANGE,
};
use windows::core::{PCWSTR, Result, w};

use crate::app::App;
use crate::events::{WM_APP_EVENT, WM_APP_QUIT};

pub const CLASS_NAME: PCWSTR = w!("SkerrinOverlay");

thread_local! {
    /// True while `App::handle_message` runs. Modal loops (tray menu) can
    /// re-enter the window procedure; we must not hand out a second `&mut App`.
    static BUSY: Cell<bool> = const { Cell::new(false) };
    /// Events arrived while busy; drain them once the outer call returns.
    static PENDING_DRAIN: Cell<bool> = const { Cell::new(false) };
    /// Asked to quit while busy: destroying the window frees the `App`.
    static PENDING_QUIT: Cell<bool> = const { Cell::new(false) };
    /// The app's own window. Only its end is the app's.
    static MAIN: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
}

pub fn create() -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        // Layered (fully opaque) so WS_EX_TRANSPARENT can make the closed
        // island click-through; see `set_click_through`.
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP | WS_EX_LAYERED,
            CLASS_NAME,
            w!("Skerrin"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA)?;
        // Desktop windows must opt in before the compositor's host-backdrop
        // (blurred glass) brush shows anything but its flat fallback colour.
        let on = windows::core::BOOL(1);
        let _ = windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
            hwnd,
            windows::Win32::Graphics::Dwm::DWMWA_USE_HOSTBACKDROPBRUSH,
            (&on as *const windows::core::BOOL).cast(),
            size_of::<windows::core::BOOL>() as u32,
        );
        Ok(hwnd)
    }
}

/// Hands the app to the window procedure. The box is leaked for the life of
/// the process; it is reclaimed in `WM_DESTROY`.
pub fn attach(hwnd: HWND, app: Box<App>) {
    unsafe {
        MAIN.set(hwnd);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(app) as isize);
    }
}

/// `face` shows the island from now on: what happens to it goes to the app of
/// `main` too.
pub fn attach_face(main: HWND, face: HWND) {
    unsafe {
        SetWindowLongPtrW(face, GWLP_USERDATA, GetWindowLongPtrW(main, GWLP_USERDATA));
    }
}

/// Ends such a window; nothing of its end reaches the app.
pub fn destroy_face(face: HWND) {
    unsafe {
        SetWindowLongPtrW(face, GWLP_USERDATA, 0);
        let _ = DestroyWindow(face);
    }
}

/// Whether the desktop is what the screen shows, not Windows' sign-in screen,
/// which has a desktop of its own that isn't ours to open.
pub fn desktop_shows() -> bool {
    unsafe { OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS).map(|d| CloseDesktop(d)).is_ok() }
}

/// What Windows tells every window: the app hears it from its own already.
fn told_to_all(msg: u32) -> bool {
    /// Messages registered by name, such as "TaskbarCreated".
    const REGISTERED: u32 = 0xC000;
    matches!(msg, WM_SETTINGCHANGE | WM_DISPLAYCHANGE | WM_POWERBROADCAST | WM_QUERYENDSESSION | WM_ENDSESSION) || msg >= REGISTERED
}

/// Windows is about to replace or remove the app and will end it next. This
/// is the moment to give Windows' taskbar back. Signing out is left alone.
fn is_being_closed(msg: u32, wparam: WPARAM, lparam: LPARAM) -> bool {
    msg == WM_ENDSESSION && wparam.0 != 0 && lparam.0 as u32 & ENDSESSION_CLOSEAPP != 0
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CloseAction {
    Ignore,
    DestroyNow,
    DeferQuit,
    EmergencyAndDestroy,
    EmergencyDeferAndEndMenu,
}

fn plan_close_action(msg: u32, wparam: WPARAM, lparam: LPARAM, busy: bool) -> CloseAction {
    if is_being_closed(msg, wparam, lparam) {
        if busy { CloseAction::EmergencyDeferAndEndMenu } else { CloseAction::EmergencyAndDestroy }
    } else if msg == WM_APP_QUIT {
        if busy { CloseAction::DeferQuit } else { CloseAction::DestroyNow }
    } else {
        CloseAction::Ignore
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        let app = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;

        let main = MAIN.get();
        let is_face = !main.is_invalid() && hwnd != main;
        if is_face && (msg == WM_DESTROY || told_to_all(msg)) {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        if msg == WM_DESTROY {
            // Gives back any room Windows kept for the island (#28).
            crate::taskbar::appbar::remove(hwnd);
            if !app.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Box::from_raw(app));
            }
            PostQuitMessage(0);
            return LRESULT(0);
        }
        if msg == WM_MOUSEACTIVATE {
            return LRESULT(MA_NOACTIVATE as isize);
        }

        match plan_close_action(msg, wparam, lparam, BUSY.get()) {
            CloseAction::Ignore => {}
            CloseAction::DestroyNow => {
                let _ = DestroyWindow(if is_face { main } else { hwnd });
                return LRESULT(0);
            }
            CloseAction::DeferQuit => {
                PENDING_QUIT.set(true);
                return LRESULT(0);
            }
            CloseAction::EmergencyAndDestroy => {
                crate::taskbar::appbar::remove(hwnd);
                crate::taskbar::emergency_shutdown();
                let _ = DestroyWindow(hwnd);
                return LRESULT(0);
            }
            CloseAction::EmergencyDeferAndEndMenu => {
                crate::taskbar::appbar::remove(hwnd);
                crate::taskbar::emergency_shutdown();
                PENDING_QUIT.set(true);
                let _ = EndMenu();
                return LRESULT(0);
            }
        }

        if !app.is_null() {
            if BUSY.get() {
                if msg == WM_APP_EVENT {
                    PENDING_DRAIN.set(true);
                    return LRESULT(0);
                }
            } else {
                BUSY.set(true);
                let handled = (*app).handle_message(msg, wparam, lparam);
                while PENDING_DRAIN.replace(false) {
                    (*app).handle_message(WM_APP_EVENT, WPARAM(0), LPARAM(0));
                }
                BUSY.set(false);
                if PENDING_QUIT.replace(false) {
                    let _ = DestroyWindow(if is_face { main } else { hwnd });
                    return handled.unwrap_or_default();
                }
                if let Some(r) = handled {
                    return r;
                }
            }
        }
        // Alt+F4 in the search field closes the island, never the app.
        if msg == WM_CLOSE {
            return LRESULT(0);
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

pub fn is_click_through(hwnd: HWND) -> bool {
    unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & WS_EX_TRANSPARENT.0 as isize != 0 }
}

/// Lets mouse input pass through the window to whatever is underneath
/// (closed island) or catches it again (open island).
/// Leaves only `part` (px, from the window's corner) of the window, to be seen
/// and clicked; None: all of it.
pub fn set_part(hwnd: HWND, part: Option<crate::layout::RectI>) {
    unsafe {
        let region = part.map(|r| CreateRectRgn(r.left, r.top, r.right, r.bottom));
        // Windows owns the region once it has taken it.
        if SetWindowRgn(hwnd, region, false) == 0
            && let Some(r) = region
        {
            let _ = DeleteObject(r.into());
        }
    }
}

pub fn set_click_through(hwnd: HWND, on: bool) {
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let t = WS_EX_TRANSPARENT.0 as isize;
        let new = if on { ex | t } else { ex & !t };
        if new != ex {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_islands_new_window_passes_on_only_what_is_meant_for_it() {
        use windows::Win32::UI::WindowsAndMessaging::{WM_CHAR, WM_LBUTTONDOWN, WM_MOUSEMOVE};
        assert!([WM_SETTINGCHANGE, WM_DISPLAYCHANGE, WM_ENDSESSION, 0xC123].into_iter().all(told_to_all), "the app would do it twice");
        assert!(![WM_MOUSEMOVE, WM_LBUTTONDOWN, WM_CHAR, WM_APP_QUIT].into_iter().any(told_to_all));
    }

    #[test]
    fn an_uninstall_closes_the_app_but_signing_out_does_not() {
        let closed = |msg, w, l| is_being_closed(msg, WPARAM(w), LPARAM(l));
        assert!(closed(WM_ENDSESSION, 1, 1));
        // Signing out, and an uninstall that was called off.
        assert!(!closed(WM_ENDSESSION, 1, 0x8000_0000));
        assert!(!closed(WM_ENDSESSION, 0, 1));
        assert!(!closed(WM_CLOSE, 1, 1));
    }

    #[test]
    fn close_action_restores_synchronously_on_closeapp_and_preserves_other_paths() {
        // ENDSESSION_CLOSEAPP: emergency shutdown in both BUSY states, never destroying while BUSY.
        assert_eq!(plan_close_action(WM_ENDSESSION, WPARAM(1), LPARAM(1), false), CloseAction::EmergencyAndDestroy);
        assert_eq!(plan_close_action(WM_ENDSESSION, WPARAM(1), LPARAM(1), true), CloseAction::EmergencyDeferAndEndMenu);

        // ENDSESSION_LOGOFF, normal Windows shutdown (lparam=0), and cancelled WM_ENDSESSION (wparam=0): untouched.
        assert_eq!(plan_close_action(WM_ENDSESSION, WPARAM(1), LPARAM(0x8000_0000usize as isize), false), CloseAction::Ignore);
        assert_eq!(plan_close_action(WM_ENDSESSION, WPARAM(1), LPARAM(0x8000_0000usize as isize), true), CloseAction::Ignore);
        assert_eq!(plan_close_action(WM_ENDSESSION, WPARAM(1), LPARAM(0), false), CloseAction::Ignore);
        assert_eq!(plan_close_action(WM_ENDSESSION, WPARAM(1), LPARAM(0), true), CloseAction::Ignore);
        assert_eq!(plan_close_action(WM_ENDSESSION, WPARAM(0), LPARAM(1), false), CloseAction::Ignore);
        assert_eq!(plan_close_action(WM_ENDSESSION, WPARAM(0), LPARAM(1), true), CloseAction::Ignore);

        // Normal WM_APP_QUIT: destroys immediately when idle, defers without emergency path while modal menu is open.
        assert_eq!(plan_close_action(WM_APP_QUIT, WPARAM(0), LPARAM(0), false), CloseAction::DestroyNow);
        assert_eq!(plan_close_action(WM_APP_QUIT, WPARAM(0), LPARAM(0), true), CloseAction::DeferQuit);
    }
}
