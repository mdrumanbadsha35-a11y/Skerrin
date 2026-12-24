//! Hiding and restoring Windows' own taskbar.
//!
//! While ours runs, Windows' bar is switched to auto-hide (so the screen
//! space it reserves is freed) and its windows are hidden. Its original
//! auto-hide setting is written to a marker file *before* anything changes,
//! so every restore path (quit, the watchdog, the next start) can put it
//! back exactly.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Shell::{ABM_GETSTATE, ABM_GETTASKBARPOS, ABM_SETSTATE, ABS_AUTOHIDE, APPBARDATA, SHAppBarMessage};
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_OBJECT_SHOW, FindWindowExW, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible, OBJID_WINDOW, SW_HIDE, SW_SHOWNA, ShowWindow,
    WINEVENT_OUTOFCONTEXT,
};
use windows::core::{PCWSTR, w};

use super::geometry::{Side, side_from_abe};
use super::{winwatch, workarea};
use crate::layout::RectI;
use crate::log;

/// What to put back when Windows' bar is restored.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Marker {
    pub autohide_was: bool,
}

impl Marker {
    pub fn to_text(&self) -> String {
        format!("autohide_was={}\n", u8::from(self.autohide_was))
    }

    pub fn parse(s: &str) -> Option<Marker> {
        match s.trim().strip_prefix("autohide_was=")? {
            "1" => Some(Marker { autohide_was: true }),
            "0" => Some(Marker { autohide_was: false }),
            _ => None,
        }
    }
}

/// The marker as found on disk: no file means nothing to restore; a file we
/// can't read still means Windows' bar may be hidden, so restore it with
/// auto-hide off (Windows' default).
pub fn marker_from_file(text: Option<&str>) -> Option<Marker> {
    text.map(|t| Marker::parse(t).unwrap_or(Marker { autohide_was: false }))
}

pub fn marker_path() -> PathBuf {
    crate::config::data_dir().join("taskbar-hidden.txt")
}

/// Writes the marker atomically (temp file, then rename).
pub fn write_marker(m: &Marker) -> std::io::Result<()> {
    let path = marker_path();
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, m.to_text())?;
    std::fs::rename(&tmp, &path)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum MarkerFile {
    Missing,
    Present(Marker),
    Unreadable,
}

impl MarkerFile {
    fn into_recovery_marker(self) -> Option<Marker> {
        match self {
            MarkerFile::Missing => None,
            MarkerFile::Present(m) => Some(m),
            MarkerFile::Unreadable => Some(Marker { autohide_was: false }),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum HideMarkerAction {
    KeepExisting(Marker),
    CreateNew,
    AbortUnreadable,
}

fn hide_marker_action(state: MarkerFile) -> HideMarkerAction {
    match state {
        MarkerFile::Present(m) => HideMarkerAction::KeepExisting(m),
        MarkerFile::Missing => HideMarkerAction::CreateNew,
        MarkerFile::Unreadable => HideMarkerAction::AbortUnreadable,
    }
}

fn marker_file_from_read(res: std::io::Result<Vec<u8>>) -> MarkerFile {
    match res {
        Ok(bytes) => {
            let text = String::from_utf8_lossy(&bytes);
            MarkerFile::Present(marker_from_file(Some(&text)).unwrap_or(Marker { autohide_was: false }))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => MarkerFile::Missing,
        Err(e) => {
            log::debug(&format!("taskbar marker could not be read: {e}"));
            MarkerFile::Unreadable
        }
    }
}

fn read_marker_file(path: &Path) -> MarkerFile {
    marker_file_from_read(std::fs::read(path))
}

pub fn read_marker() -> Option<Marker> {
    read_marker_file(&marker_path()).into_recovery_marker()
}

pub fn clear_marker() {
    let path = marker_path();
    if path.exists()
        && let Err(e) = std::fs::remove_file(&path)
    {
        log::debug(&format!("taskbar marker not removed: {e}"));
    }
}

fn windows_of_class(class: PCWSTR) -> Vec<HWND> {
    let me = std::process::id();
    let mut out = Vec::new();
    let mut after: Option<HWND> = None;
    unsafe {
        while let Ok(h) = FindWindowExW(None, after, class, None) {
            if h.is_invalid() {
                break;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pid != me {
                out.push(h);
            }
            after = Some(h);
        }
    }
    out
}

/// Windows' taskbar windows (main and per-monitor), never ours.
pub fn explorer_trays() -> Vec<HWND> {
    let mut all = windows_of_class(w!("Shell_TrayWnd"));
    all.extend(windows_of_class(w!("Shell_SecondaryTrayWnd")));
    all
}

/// Where Windows' taskbars are (screen px), only those shown or hidden.
fn tray_rects(shown: bool) -> Vec<RectI> {
    explorer_trays()
        .into_iter()
        .filter(|h| unsafe { IsWindowVisible(*h).as_bool() } == shown)
        .filter_map(|h| {
            let mut r = RECT::default();
            unsafe { GetWindowRect(h, &mut r) }.ok()?;
            Some(RectI { left: r.left, top: r.top, right: r.right, bottom: r.bottom })
        })
        .collect()
}

/// Where Windows' taskbars are while hidden: space Windows may still count
/// as taken.
pub fn hidden_tray_rects() -> Vec<RectI> {
    tray_rects(false)
}

/// Windows' main taskbar window (Explorer's `Shell_TrayWnd`), never ours.
pub fn explorer_main_tray() -> Option<HWND> {
    windows_of_class(w!("Shell_TrayWnd")).into_iter().next()
}

fn appbar_data(hwnd: HWND, lparam: isize) -> APPBARDATA {
    APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: hwnd, lParam: LPARAM(lparam), ..Default::default() }
}

fn autohide_on(main: HWND) -> bool {
    let mut d = appbar_data(main, 0);
    let state = unsafe { SHAppBarMessage(ABM_GETSTATE, &mut d) } as u32;
    state & ABS_AUTOHIDE != 0
}

fn set_autohide(main: HWND, on: bool) -> bool {
    let mut d = appbar_data(main, if on { ABS_AUTOHIDE as isize } else { 0 });
    unsafe { SHAppBarMessage(ABM_SETSTATE, &mut d) != 0 }
}

/// The edge Windows' own taskbar is on; `None` when Windows can't say.
pub fn windows_side() -> Option<Side> {
    let mut d = appbar_data(HWND::default(), 0);
    let ok = unsafe { SHAppBarMessage(ABM_GETTASKBARPOS, &mut d) } != 0;
    if ok { side_from_abe(d.uEdge) } else { None }
}

/// Hides Windows' taskbar, saving what to restore first. An existing
/// marker (a restore that didn't finish) is kept, so the original setting
/// is never overwritten by our own auto-hide.
pub fn hide() -> Result<Marker, String> {
    let main = explorer_main_tray().ok_or("Windows' taskbar was not found")?;
    let m = match hide_marker_action(read_marker_file(&marker_path())) {
        HideMarkerAction::KeepExisting(m) => m,
        HideMarkerAction::AbortUnreadable => {
            return Err("can't read the existing taskbar marker".into());
        }
        HideMarkerAction::CreateNew => {
            let m = Marker { autohide_was: autohide_on(main) };
            write_marker(&m).map_err(|e| format!("can't save the taskbar marker: {e}"))?;
            m
        }
    };
    let _ = set_autohide(main, true);
    rehide();
    Ok(m)
}

/// Hides Windows' taskbar windows again (Explorer may re-show them).
pub fn rehide() {
    for h in explorer_trays() {
        unsafe {
            let _ = ShowWindow(h, SW_HIDE);
        }
    }
}

/// Whether a window of that class is a taskbar of Windows'.
fn is_tray_class(class: &str) -> bool {
    matches!(class, "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
}

/// Hides Windows' taskbar the moment Explorer shows it, for as long as this
/// lives: Explorer does so on its own now and then (an app asking for
/// attention, a screen coming or going), without any window coming to the
/// front, and its bar would stay beside ours until the next click.
pub struct Keeper(HWINEVENTHOOK);

static KEEPER_DISARMED: AtomicBool = AtomicBool::new(false);

/// Prevents `Keeper::on_show` from re-hiding Windows' taskbar after emergency
/// restoration when `Keeper` cannot be dropped immediately.
pub fn disarm_keeper() {
    KEEPER_DISARMED.store(true, Ordering::SeqCst);
}

fn keeper_should_hide(disarmed: bool, object: i32, child: i32, class: &str) -> bool {
    !disarmed && object == OBJID_WINDOW.0 && child == 0 && is_tray_class(class)
}

impl Keeper {
    /// Watches the Explorer that runs now; `None` without one.
    pub fn start() -> Option<Keeper> {
        let mut pid = 0;
        unsafe {
            GetWindowThreadProcessId(explorer_main_tray()?, Some(&mut pid));
            // 0 would mean every process.
            if pid == 0 {
                return None;
            }
            KEEPER_DISARMED.store(false, Ordering::SeqCst);
            let hook = SetWinEventHook(EVENT_OBJECT_SHOW, EVENT_OBJECT_SHOW, None, Some(on_show), pid, 0, WINEVENT_OUTOFCONTEXT);
            (!hook.is_invalid()).then_some(Keeper(hook))
        }
    }
}

impl Drop for Keeper {
    fn drop(&mut self) {
        unsafe {
            let _ = UnhookWinEvent(self.0);
        }
    }
}

unsafe extern "system" fn on_show(_hook: HWINEVENTHOOK, _event: u32, hwnd: HWND, object: i32, child: i32, _thread: u32, _time: u32) {
    if KEEPER_DISARMED.load(Ordering::SeqCst) {
        return;
    }
    if keeper_should_hide(false, object, child, &winwatch::class_of(hwnd)) {
        // Not `ShowWindowAsync`: a hide still on its way could overtake
        // `restore`.
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
}

/// Clears the marker only when Explorer's taskbar was found and its original
/// auto-hide state was actually restored.
fn should_clear_marker(explorer_found: bool, autohide_restored: bool) -> bool {
    explorer_found && autohide_restored
}

/// Shows Windows' taskbar again with its original auto-hide setting and
/// removes the marker once restoration succeeds. `docks`: the strips our
/// docks held.
pub fn restore(m: &Marker, docks: &[RectI]) {
    for h in explorer_trays() {
        unsafe {
            let _ = ShowWindow(h, SW_SHOWNA);
        }
    }
    let (explorer_found, autohide_restored) = match explorer_main_tray() {
        Some(main) => {
            let ok = set_autohide(main, m.autohide_was);
            if !ok {
                log::debug("restore: failed to restore Windows' taskbar auto-hide state");
            }
            (true, ok)
        }
        None => {
            log::debug("restore: Windows' taskbar was not found");
            (false, false)
        }
    };
    let restored_trays = if explorer_found && !m.autohide_was { tray_rects(true) } else { Vec::new() };
    workarea::give_back(docks, &restored_trays);
    if should_clear_marker(explorer_found, autohide_restored) {
        clear_marker();
    } else {
        log::debug("restore: keeping taskbar marker because Windows' taskbar was not restored");
    }
}

/// At start: a marker left by a run that didn't end cleanly means Windows'
/// bar may still be hidden; put it back before anything else.
pub fn recover_at_startup() {
    if let Some(m) = read_marker() {
        log::debug("taskbar: restoring Windows' taskbar left hidden by an earlier run");
        restore(&m, &[]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_round_trips() {
        for v in [true, false] {
            assert_eq!(Marker::parse(&Marker { autohide_was: v }.to_text()), Some(Marker { autohide_was: v }));
        }
    }

    #[test]
    fn only_windows_taskbars_are_kept_hidden() {
        assert!(is_tray_class("Shell_TrayWnd") && is_tray_class("Shell_SecondaryTrayWnd"));
        // The desktop, File Explorer, Start's and Alt+Tab's window.
        for other in ["Progman", "WorkerW", "CabinetWClass", "XamlExplorerHostIslandWindow", ""] {
            assert!(!is_tray_class(other), "{other}");
        }
    }

    #[test]
    fn unreadable_marker_still_restores_with_autohide_off() {
        assert_eq!(marker_from_file(None), None);
        assert_eq!(marker_from_file(Some("garbage")), Some(Marker { autohide_was: false }));
        assert_eq!(marker_from_file(Some("autohide_was=1\n")), Some(Marker { autohide_was: true }));
    }

    #[test]
    fn marker_read_distinguishes_missing_from_io_error() {
        let missing = marker_file_from_read(Err(std::io::Error::new(std::io::ErrorKind::NotFound, "gone")));
        assert_eq!(missing, MarkerFile::Missing);
        assert_eq!(missing.into_recovery_marker(), None);

        let denied = marker_file_from_read(Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "locked")));
        assert_eq!(denied, MarkerFile::Unreadable);
        assert_eq!(denied.into_recovery_marker(), Some(Marker { autohide_was: false }));

        let present_true = marker_file_from_read(Ok(b"autohide_was=1\n".to_vec()));
        assert_eq!(present_true, MarkerFile::Present(Marker { autohide_was: true }));
        assert_eq!(present_true.into_recovery_marker(), Some(Marker { autohide_was: true }));

        let corrupt = marker_file_from_read(Ok(b"not-valid".to_vec()));
        assert_eq!(corrupt, MarkerFile::Present(Marker { autohide_was: false }));
        assert_eq!(corrupt.into_recovery_marker(), Some(Marker { autohide_was: false }));
    }

    #[test]
    fn hide_never_overwrites_unreadable_or_existing_marker() {
        assert_eq!(hide_marker_action(MarkerFile::Missing), HideMarkerAction::CreateNew);
        assert_eq!(
            hide_marker_action(MarkerFile::Present(Marker { autohide_was: false })),
            HideMarkerAction::KeepExisting(Marker { autohide_was: false })
        );
        assert_eq!(
            hide_marker_action(MarkerFile::Present(Marker { autohide_was: true })),
            HideMarkerAction::KeepExisting(Marker { autohide_was: true })
        );
        assert_eq!(hide_marker_action(MarkerFile::Unreadable), HideMarkerAction::AbortUnreadable);
    }

    #[test]
    fn restore_clears_marker_only_when_explorer_restored() {
        assert!(should_clear_marker(true, true));
        assert!(!should_clear_marker(false, false));
        assert!(!should_clear_marker(true, false));
        assert!(!should_clear_marker(false, true));
    }

    #[test]
    fn read_marker_file_handles_missing_valid_and_unreadable_paths() {
        let dir = std::env::temp_dir().join(format!("skerrin-marker-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let missing = dir.join("missing.txt");
        assert_eq!(read_marker_file(&missing), MarkerFile::Missing);

        let valid = dir.join("valid.txt");
        std::fs::write(&valid, Marker { autohide_was: true }.to_text()).unwrap();
        assert_eq!(read_marker_file(&valid), MarkerFile::Present(Marker { autohide_was: true }));

        // Reading a directory triggers a non-NotFound I/O error on Windows.
        assert_eq!(read_marker_file(&dir), MarkerFile::Unreadable);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn disarmed_keeper_never_rehides_windows_taskbars() {
        assert!(keeper_should_hide(false, OBJID_WINDOW.0, 0, "Shell_TrayWnd"));
        assert!(keeper_should_hide(false, OBJID_WINDOW.0, 0, "Shell_SecondaryTrayWnd"));
        assert!(!keeper_should_hide(true, OBJID_WINDOW.0, 0, "Shell_TrayWnd"));
        assert!(!keeper_should_hide(true, OBJID_WINDOW.0, 0, "Shell_SecondaryTrayWnd"));
        assert!(!keeper_should_hide(false, OBJID_WINDOW.0, 1, "Shell_TrayWnd"));
    }
}
