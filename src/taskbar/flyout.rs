//! A glass popup beside the dock: the windows of an app with several, the
//! dock's menus, and later the hidden tray icons. It springs out of the
//! button that opened it, takes focus, and closes (fading) as soon as it
//! loses focus, or on Esc. The host owns it and draws its content.

use std::fmt;
use std::sync::{Once, OnceLock};
use std::time::Instant;

use windows::Foundation::Numerics::Vector2;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_USE_HOSTBACKDROPBRUSH, DwmSetWindowAttribute};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, CS_DBLCLKS, CreateWindowExW, DefWindowProcW, DestroyWindow, GetForegroundWindow, GetWindowThreadProcessId, HWND_TOPMOST,
    IDC_ARROW, IsHungAppWindow, LoadCursorW, PostMessageW, RegisterClassExW, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetForegroundWindow,
    SetWindowPos, WA_INACTIVE, WM_ACTIVATE, WM_CLOSE, WM_KEYDOWN, WM_NCACTIVATE, WNDCLASSEXW, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{BOOL, PCWSTR, Result, w};

use super::geometry::{self, Side};
use super::tray::parse::TrayId;
use crate::config::{Rgba, Theme};
use crate::layout::{RectF, RectI};
use crate::monitors::MonitorInfo;
use crate::render::device::RenderDevice;
use crate::render::island::IslandVisual;
use crate::ui::painter::{Painter, TextCache, draw_on};

pub const CLASS: PCWSTR = w!("IsletFlyout");

/// Corner radius and the gap from the dock (DIP).
const RADIUS: f32 = 12.0;
const GAP: f32 = 8.0;
/// A second click on the button that opened it, this soon after it
/// closed, means "close", not "open again" (ms).
const REOPEN_MS: u64 = 300;
/// The windows list (DIP): padding, row height and the close button.
pub const PAD: f32 = 6.0;
pub const ROW_H: f32 = 36.0;
pub const CLOSE_W: f32 = 32.0;
pub const LIST_W: f32 = 280.0;
/// How long a closed flyout takes to fade before it is dropped (ms) at normal
/// speed; a little longer than the 180 ms exit animation itself.
pub const FADE_MS: u32 = 240;

/// Destruction delay (ms) for a fading flyout at `pace`, keeping a small
/// compositor-commit margin past the 180 ms exit animation across all speeds.
pub fn fade_ms(pace: f32) -> u32 {
    let anim_ms = (180.0 * pace.max(0.0)).round() as u32;
    anim_ms.saturating_add(60)
}
/// A glass menu (DIP): its width and row heights.
pub const MENU_W: f32 = 220.0;
pub const MENU_TASK_W: f32 = 260.0;
pub const MENU_ROW_H: f32 = 32.0;
pub const MENU_HEADER_H: f32 = 26.0;
pub const MENU_SEP_H: f32 = 9.0;
/// The hover highlight, as on the dock.
const HOVER_RADIUS: f32 = 8.0;
const HOVER_ALPHA: u8 = 0x24;

/// What a flyout shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FlyoutKind {
    /// The windows of the app with this group key.
    Windows(String),
    Menu(MenuOf),
    TrayOverflow,
    Start,
}

/// Which menu a flyout is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuOf {
    /// Right click on the app with this group key.
    Task(String),
    /// The apps that didn't fit.
    More,
    /// Right click on the dock itself.
    Dock,
    /// Right click on a tray icon whose app can't be reached.
    Tray(TrayId),
    /// The keyboard languages.
    Lang,
}

/// Whether a click should open `kind`, given when a flyout last closed.
pub fn should_reopen(last_close: Option<(&FlyoutKind, u64)>, kind: &FlyoutKind, now_ms: u64) -> bool {
    !matches!(last_close, Some((k, t)) if k == kind && now_ms.saturating_sub(t) < REOPEN_MS)
}

/// Whether a Start toggle should open `kind`: mouse clicks keep the `REOPEN_MS`
/// deactivation debounce, while deliberate keyboard toggles bypass it.
pub fn should_reopen_for(last_close: Option<(&FlyoutKind, u64)>, kind: &FlyoutKind, now_ms: u64, debounce: bool) -> bool {
    !debounce || should_reopen(last_close, kind, now_ms)
}

/// Retires superseded `FlyoutKind::Start` entries from a fading list without
/// disturbing other flyout kinds. Returns `true` only when at least one Start
/// entry was removed and the list is now empty (so `TIMER_FADE` can be killed).
pub fn retire_fading_start<T>(fading: &mut Vec<T>, mut kind_of: impl FnMut(&T) -> &FlyoutKind) -> bool {
    let before = fading.len();
    fading.retain(|f| *kind_of(f) != FlyoutKind::Start);
    fading.len() < before && fading.is_empty()
}

/// The rows of a windows list `w` DIP wide.
pub fn row_rects(n: usize, w: f32) -> Vec<RectF> {
    (0..n).map(|i| RectF { x: PAD, y: PAD + i as f32 * ROW_H, w: w - 2.0 * PAD, h: ROW_H }).collect()
}

pub fn list_height(n: usize) -> f32 {
    2.0 * PAD + n as f32 * ROW_H
}

/// Kind of row inside a glass menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuRowKind {
    Item,
    Header,
    Separator,
}

impl MenuRowKind {
    pub fn height(self) -> f32 {
        match self {
            MenuRowKind::Item => MENU_ROW_H,
            MenuRowKind::Header => MENU_HEADER_H,
            MenuRowKind::Separator => MENU_SEP_H,
        }
    }
}

/// The rows of a menu of `n` items.
pub fn menu_rows(n: usize) -> Vec<RectF> {
    (0..n).map(|i| RectF { x: PAD, y: PAD + i as f32 * MENU_ROW_H, w: MENU_W - 2.0 * PAD, h: MENU_ROW_H }).collect()
}

/// A menu's size (DIP).
pub fn menu_size(n: usize) -> (f32, f32) {
    (MENU_W, 2.0 * PAD + n as f32 * MENU_ROW_H)
}

/// Computes row rectangles and total `(width, height)` in DIP for mixed menu rows.
pub fn menu_layout(kinds: &[MenuRowKind], width: f32) -> (Vec<RectF>, (f32, f32)) {
    let mut rects = Vec::with_capacity(kinds.len());
    let mut y = PAD;
    let w = width - 2.0 * PAD;
    for kind in kinds {
        let h = kind.height();
        rects.push(RectF { x: PAD, y, w, h });
        y += h;
    }
    (rects, (width, y + PAD))
}

/// Hit-tests menu rows, ignoring non-interactive headers and separators.
pub fn menu_hit_kinds(rows: &[RectF], kinds: &[MenuRowKind], x: f32, y: f32) -> Option<usize> {
    rows.iter()
        .zip(kinds)
        .position(|(r, k)| *k == MenuRowKind::Item && r.contains(x, y))
}

/// Maximum menu height in DIP between `anchor` and the screen's `monitor` edge
/// along `side`, keeping a `GAP` on both ends.
pub fn menu_max_height(anchor: RectI, monitor: RectI, scale: f32, side: Side) -> f32 {
    let px = match side {
        Side::Bottom => anchor.top - monitor.top,
        Side::Top => monitor.bottom - anchor.bottom,
        Side::Left | Side::Right => monitor.bottom - monitor.top,
    };
    (px as f32 / scale - 2.0 * GAP).max(0.0)
}

/// Trims Jump List `sections` (`(item_count, is_tasks, has_header)`) so the menu fits
/// within `max_h` DIP alongside `fixed_items`. Drops lines from the longest
/// non-Tasks section first, dropping Tasks only when nothing else remains.
pub fn fit_jump_sections(sections: &[(usize, bool, bool)], fixed_items: usize, max_h: f32) -> Vec<usize> {
    let mut keep: Vec<usize> = sections.iter().map(|s| s.0).collect();
    let total_h = |k: &[usize]| -> f32 {
        let mut jump_h = 0.0;
        for (i, &n) in k.iter().enumerate() {
            if n > 0 {
                jump_h += MENU_SEP_H + if sections[i].2 { MENU_HEADER_H } else { 0.0 } + n as f32 * MENU_ROW_H;
            }
        }
        2.0 * PAD + fixed_items as f32 * MENU_ROW_H + jump_h
    };
    while total_h(&keep) > max_h {
        let longest = |tasks: bool| {
            (0..keep.len())
                .filter(|&i| sections[i].1 == tasks && keep[i] > 0)
                .max_by_key(|&i| (keep[i], i))
        };
        let Some(i) = longest(false).or_else(|| longest(true)) else { break };
        keep[i] -= 1;
    }
    keep
}

/// The tray icons kept off the dock: a grid of square cells.
pub const OVERFLOW_CELL: f32 = 40.0;
/// Room around the grid.
const OVERFLOW_PAD: f32 = 8.0;

/// How many icons go in a row: an even block, wider than high, rather than
/// full rows with a few left over below them.
fn overflow_cols(n: usize) -> usize {
    let rows = (1..).find(|r| n <= r * (r + 1) * 2).unwrap_or(1);
    n.div_ceil(rows).max(1)
}

/// The cells of `n` icons under "^", row by row; a shorter last row is
/// centred.
pub fn overflow_cells(n: usize) -> Vec<RectF> {
    let cols = overflow_cols(n);
    let last = n.saturating_sub(1) / cols;
    (0..n)
        .map(|i| {
            let (col, row) = (i % cols, i / cols);
            let missing = if row == last { cols * (last + 1) - n } else { 0 };
            RectF {
                x: OVERFLOW_PAD + (col as f32 + missing as f32 / 2.0) * OVERFLOW_CELL,
                y: OVERFLOW_PAD + row as f32 * OVERFLOW_CELL,
                w: OVERFLOW_CELL,
                h: OVERFLOW_CELL,
            }
        })
        .collect()
}

/// The "^" flyout's size (DIP) for `n` icons.
pub fn overflow_size(n: usize) -> (f32, f32) {
    let cols = overflow_cols(n);
    let rows = n.div_ceil(cols).max(1);
    (2.0 * OVERFLOW_PAD + cols as f32 * OVERFLOW_CELL, 2.0 * OVERFLOW_PAD + rows as f32 * OVERFLOW_CELL)
}

pub fn menu_hit(rows: &[RectF], x: f32, y: f32) -> Option<usize> {
    rows.iter().position(|r| r.contains(x, y))
}

/// Where a flyout grows from (px, from its corner): the middle of the
/// button that opened it, brought onto the flyout's nearest edge.
pub fn pop_origin(flyout: RectI, anchor: RectI) -> (f32, f32) {
    let cx = (anchor.left + anchor.right) as f32 / 2.0 - flyout.left as f32;
    let cy = (anchor.top + anchor.bottom) as f32 / 2.0 - flyout.top as f32;
    (cx.clamp(0.0, flyout.width() as f32), cy.clamp(0.0, flyout.height() as f32))
}

/// A part of a windows-list row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowHit {
    Open(usize),
    Close(usize),
}

pub fn row_hit(rows: &[RectF], x: f32, y: f32) -> Option<RowHit> {
    let i = rows.iter().position(|r| r.contains(x, y))?;
    let r = rows[i];
    Some(if x >= r.x + r.w - CLOSE_W { RowHit::Close(i) } else { RowHit::Open(i) })
}

/// The part of a row a hover lights up.
pub fn hit_rect(rows: &[RectF], h: RowHit) -> Option<RectF> {
    match h {
        RowHit::Open(i) => rows.get(i).map(|r| RectF { w: r.w - CLOSE_W, ..*r }),
        RowHit::Close(i) => rows.get(i).map(|r| RectF { x: r.x + r.w - CLOSE_W, w: CLOSE_W, ..*r }),
    }
}

fn register_class() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        let Ok(instance) = GetModuleHandleW(None) else { return };
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            // Double clicks on tray icons in the "^" flyout.
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    });
}

/// Temporary diagnostic helper: high-resolution monotonic elapsed time (`ms.us`).
pub(super) struct DiagTime(u128);

impl fmt::Display for DiagTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{:03}", self.0 / 1000, self.0 % 1000)
    }
}

pub(super) fn diag_tick() -> DiagTime {
    static START: OnceLock<Instant> = OnceLock::new();
    let origin = START.get_or_init(Instant::now);
    DiagTime(origin.elapsed().as_micros())
}

/// Temporary diagnostic helper: describes the current foreground window
/// (HWND, class, PID, exe basename, and explicit shell-panel marker if Start/Search).
/// Called only at low-frequency lifecycle points.
pub(super) fn diag_fg_summary() -> String {
    let fg = unsafe { GetForegroundWindow() };
    if fg.is_invalid() {
        return "fg=null".into();
    }
    let class = super::winwatch::class_of(fg);
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(fg, Some(&mut pid)) };
    let exe = crate::taskmgr::sys::exe_path(pid)
        .and_then(|p| p.rsplit(['\\', '/']).next().map(str::to_owned))
        .unwrap_or_else(|| "?".into());
    let tag = if exe.eq_ignore_ascii_case("StartMenuExperienceHost.exe") {
        " [SHELL_PANEL=StartMenuExperienceHost]"
    } else if exe.eq_ignore_ascii_case("SearchHost.exe") {
        " [SHELL_PANEL=SearchHost]"
    } else {
        ""
    };
    format!("fg={:?} class={class:?} pid={pid} exe={exe:?}{tag}", fg.0)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ACTIVATE => crate::log::debug(&format!(
            "startdiag: t={}ms flyout.wndproc hwnd={:?} msg=WM_ACTIVATE state={} other={:?} {}",
            diag_tick(),
            hwnd.0,
            wp.0 & 0xFFFF,
            lp.0 as *const std::ffi::c_void,
            diag_fg_summary()
        )),
        WM_NCACTIVATE => crate::log::debug(&format!(
            "startdiag: t={}ms flyout.wndproc hwnd={:?} msg=WM_NCACTIVATE active={} {}",
            diag_tick(),
            hwnd.0,
            wp.0 != 0,
            diag_fg_summary()
        )),
        WM_KEYDOWN if wp.0 as u16 == VK_ESCAPE.0 => crate::log::debug(&format!(
            "startdiag: t={}ms flyout.wndproc hwnd={:?} msg=WM_KEYDOWN(VK_ESCAPE) {}",
            diag_tick(),
            hwnd.0,
            diag_fg_summary()
        )),
        WM_CLOSE => crate::log::debug(&format!(
            "startdiag: t={}ms flyout.wndproc hwnd={:?} msg=WM_CLOSE {}",
            diag_tick(),
            hwnd.0,
            diag_fg_summary()
        )),
        _ => {}
    }
    let close = match msg {
        WM_ACTIVATE => (wp.0 & 0xFFFF) as u32 == WA_INACTIVE,
        WM_KEYDOWN => wp.0 as u16 == VK_ESCAPE.0,
        _ => false,
    };
    if close {
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        return LRESULT(0);
    }
    if let Some(r) = super::route(hwnd, msg, wp, lp) {
        return r;
    }
    // The host owns the window: never let Windows destroy it on its own.
    if msg == WM_CLOSE {
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

pub struct Flyout {
    pub hwnd: HWND,
    pub kind: FlyoutKind,
    visual: IslandVisual,
    scale: f32,
    /// Its size (DIP).
    pub size: (f32, f32),
    /// Where it grows from and shrinks back to (px, from its corner).
    origin: Vector2,
}

/// Pure decision guard for the `AttachThreadInput` foreground fallback.
fn should_try_attach_fallback(
    kind: &FlyoutKind,
    direct_ok: bool,
    fg_valid: bool,
    same_window: bool,
    fg_hung: bool,
    fg_tid: u32,
    cur_tid: u32,
) -> bool {
    *kind == FlyoutKind::Start && !direct_ok && fg_valid && !same_window && !fg_hung && fg_tid != 0 && fg_tid != cur_tid
}

/// RAII guard guaranteeing `AttachThreadInput(..., false)` after a successful attach.
struct ThreadAttachGuard {
    from: u32,
    to: u32,
}

impl Drop for ThreadAttachGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = AttachThreadInput(self.from, self.to, false);
        }
    }
}

/// Activates `hwnd` via direct `SetForegroundWindow`, falling back to a guarded
/// `AttachThreadInput` + `BringWindowToTop` + retry only for `FlyoutKind::Start`.
fn activate_flyout(hwnd: HWND, kind: &FlyoutKind) -> bool {
    let direct_ok = unsafe { SetForegroundWindow(hwnd).as_bool() };
    crate::log::debug(&format!(
        "startdiag: t={}ms flyout.activate direct={direct_ok} hwnd={:?} kind={kind:?} {}",
        diag_tick(),
        hwnd.0,
        diag_fg_summary()
    ));
    if direct_ok || *kind != FlyoutKind::Start {
        return direct_ok;
    }

    let fg = unsafe { GetForegroundWindow() };
    let fg_valid = !fg.is_invalid();
    let same_window = fg_valid && fg == hwnd;
    let fg_hung = fg_valid && unsafe { IsHungAppWindow(fg).as_bool() };
    let fg_tid = if fg_valid { unsafe { GetWindowThreadProcessId(fg, None) } } else { 0 };
    let cur_tid = unsafe { GetCurrentThreadId() };

    if !should_try_attach_fallback(kind, direct_ok, fg_valid, same_window, fg_hung, fg_tid, cur_tid) {
        crate::log::debug(&format!(
            "startdiag: t={}ms flyout.activate fallback=skipped hwnd={:?} fg_valid={fg_valid} same={same_window} hung={fg_hung} fg_tid={fg_tid} cur_tid={cur_tid} {}",
            diag_tick(),
            hwnd.0,
            diag_fg_summary()
        ));
        return false;
    }

    crate::log::debug(&format!(
        "startdiag: t={}ms flyout.activate fallback BEFORE hwnd={:?} cur_tid={cur_tid} fg_tid={fg_tid} {}",
        diag_tick(),
        hwnd.0,
        diag_fg_summary()
    ));
    let attached = unsafe { AttachThreadInput(cur_tid, fg_tid, true).as_bool() };
    if !attached {
        crate::log::debug(&format!(
            "startdiag: t={}ms flyout.activate fallback attach=false hwnd={:?} {}",
            diag_tick(),
            hwnd.0,
            diag_fg_summary()
        ));
        return false;
    }

    let retry_ok = {
        let _guard = ThreadAttachGuard { from: cur_tid, to: fg_tid };
        unsafe {
            let _ = BringWindowToTop(hwnd);
            SetForegroundWindow(hwnd).as_bool()
        }
    };
    crate::log::debug(&format!(
        "startdiag: t={}ms flyout.activate fallback attach=true retry={retry_ok} AFTER hwnd={:?} {}",
        diag_tick(),
        hwnd.0,
        diag_fg_summary()
    ));
    retry_ok
}

impl Flyout {
    /// A hidden flyout beside `anchor` (screen px). `show` puts it up.
    pub fn open(dev: &RenderDevice, theme: &Theme, kind: FlyoutKind, anchor: RectI, mon: &MonitorInfo, side: Side, size_dip: (f32, f32)) -> Result<Flyout> {
        register_class();
        let s = mon.scale;
        let (w, h) = ((size_dip.0 * s).round() as i32, (size_dip.1 * s).round() as i32);
        let gap = (GAP * s).round() as i32;
        // What belongs to one button sits in the middle over it.
        let r = if matches!(kind, FlyoutKind::Menu(MenuOf::Task(_)) | FlyoutKind::TrayOverflow | FlyoutKind::Windows(_)) {
            geometry::beside(anchor, w, h, mon.rect, gap, side)
        } else if matches!(kind, FlyoutKind::Start) {
            let mut r = geometry::flyout_rect(anchor, w, h, mon.rect, gap, side);
            if matches!(side, Side::Bottom | Side::Top) {
                let left = mon.rect.left + (mon.rect.width() - w) / 2;
                r = RectI { left, top: r.top, right: left + w, bottom: r.bottom };
            }
            r
        } else {
            geometry::flyout_rect(anchor, w, h, mon.rect, gap, side)
        };
        let (ox, oy) = if matches!(kind, FlyoutKind::Start) {
    (w as f32 * 0.5, if side == Side::Top { 0.0 } else { h as f32 })
} else {
    pop_origin(r, anchor)
};
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP,
                CLASS,
                w!("Islet flyout"),
                WS_POPUP,
                r.left,
                r.top,
                w,
                h,
                None,
                None,
                Some(GetModuleHandleW(None)?.into()),
                None,
            )?
        };
        // From here, a failure destroys the window.
        let built = (|| {
            let on = BOOL(1);
            unsafe {
                let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_HOSTBACKDROPBRUSH, (&on as *const BOOL).cast(), size_of::<BOOL>() as u32);
            }
            let mut visual = IslandVisual::new(dev, hwnd)?;
            visual.set_pace(super::pace());
            visual.set_theme(theme)?;
            visual.resize_content(dev, w as f32, h as f32)?;
            let size = Vector2 { x: w as f32, y: h as f32 };
            visual.set_shape(size, Vector2 { x: 0.0, y: 0.0 }, RADIUS * s, None, 0.0, false)?;
            Ok(visual)
        })();
        match built {
            Ok(visual) => {
                crate::log::debug(&format!(
                    "startdiag: t={}ms flyout.open hwnd={:?} kind={:?} {}",
                    diag_tick(),
                    hwnd.0,
                    kind,
                    diag_fg_summary()
                ));
                Ok(Flyout { hwnd, kind, visual, scale: s, size: size_dip, origin: Vector2 { x: ox, y: oy } })
            }
            Err(e) => {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                Err(e)
            }
        }
    }

    /// Paints the content (DIP coordinates from the flyout's corner).
    pub fn draw(&self, dev: &RenderDevice, text: &TextCache, theme: &Theme, f: impl FnOnce(&mut Painter)) -> Result<()> {
        draw_on(self.visual.content_surface(), &dev.dwrite, text, theme, self.scale, f)
    }

    pub fn show(&self) {
    let anim = if self.kind == FlyoutKind::Start {
        let slide = if self.origin.y == 0.0 { -22.0 } else { 22.0 } * self.scale;
        self.visual.pop_start(self.origin, slide, true)
    } else {
        self.visual.pop(self.origin, true)
    };
    if let Err(e) = anim {
        crate::log::debug(&format!("taskbar flyout animation failed: {e}"));
    }
    unsafe {
        crate::log::debug(&format!(
            "startdiag: t={}ms flyout.show BEFORE hwnd={:?} kind={:?} {}",
            diag_tick(),
            self.hwnd.0,
            self.kind,
            diag_fg_summary()
        ));
        let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_SHOWWINDOW | SWP_NOMOVE | SWP_NOSIZE);
        let sfw = activate_flyout(self.hwnd, &self.kind);
        crate::log::debug(&format!(
            "startdiag: t={}ms flyout.show AFTER hwnd={:?} kind={:?} SetForegroundWindow={sfw} {}",
            diag_tick(),
            self.hwnd.0,
            self.kind,
            diag_fg_summary()
        ));
    }
}

pub fn fade_out(&self) {
    crate::log::debug(&format!(
        "startdiag: t={}ms flyout.fade_out BEFORE hwnd={:?} kind={:?} {}",
        diag_tick(),
        self.hwnd.0,
        self.kind,
        diag_fg_summary()
    ));
    let anim = if self.kind == FlyoutKind::Start {
        let slide = if self.origin.y == 0.0 { -22.0 } else { 22.0 } * self.scale;
        self.visual.pop_start(self.origin, slide, false)
    } else {
        self.visual.pop(self.origin, false)
    };
    if let Err(e) = anim {
        crate::log::debug(&format!("taskbar flyout animation failed: {e}"));
    }
}

    /// Lights up `r` (DIP), or fades the light out.
    pub fn show_hover(&mut self, r: Option<RectF>, theme: &Theme) {
        let s = self.scale;
        let px = r.map(|r| RectF { x: r.x * s, y: r.y * s, w: r.w * s, h: r.h * s });
        let c = Rgba(theme.text.0, theme.text.1, theme.text.2, HOVER_ALPHA);
        // Like Windows' menus, the row lights up under the pointer at once.
        if let Err(e) = self.visual.set_highlight_now(px, HOVER_RADIUS * s, c) {
            crate::log::debug(&format!("taskbar flyout hover failed: {e}"));
        }
    }

    /// Its monitor's scale.
    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// A client point (physical px) in DIP.
    pub fn to_dip(&self, x: i32, y: i32) -> (f32, f32) {
        (x as f32 / self.scale, y as f32 / self.scale)
    }
}

impl Drop for Flyout {
    fn drop(&mut self) {
        unsafe {
            crate::log::debug(&format!(
                "startdiag: t={}ms flyout.drop BEFORE DestroyWindow hwnd={:?} kind={:?} {}",
                diag_tick(),
                self.hwnd.0,
                self.kind,
                diag_fg_summary()
            ));
            let _ = DestroyWindow(self.hwnd);
            crate::log::debug(&format!(
                "startdiag: t={}ms flyout.drop AFTER DestroyWindow hwnd={:?} kind={:?} {}",
                diag_tick(),
                self.hwnd.0,
                self.kind,
                diag_fg_summary()
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flyout_reopens_only_after_a_real_close() {
        let k = FlyoutKind::TrayOverflow;
        assert!(should_reopen(None, &k, 1_000));
        assert!(!should_reopen(Some((&k, 900)), &k, 1_000));
        assert!(should_reopen(Some((&k, 500)), &k, 1_000));
        assert!(should_reopen(Some((&FlyoutKind::Windows("a".into()), 900)), &k, 1_000));
    }

    #[test]
    fn keyboard_start_toggle_bypasses_debounce_while_mouse_retains_it() {
        let start = FlyoutKind::Start;
        // Closed 100 ms ago (< REOPEN_MS = 300 ms): mouse is debounced, keyboard reopens.
        assert!(!should_reopen_for(Some((&start, 900)), &start, 1_000, true));
        assert!(should_reopen_for(Some((&start, 900)), &start, 1_000, false));
        // After REOPEN_MS, both reopen.
        assert!(should_reopen_for(Some((&start, 600)), &start, 1_000, true));
        assert!(should_reopen_for(Some((&start, 600)), &start, 1_000, false));
    }

    #[test]
    fn retiring_fading_start_preserves_other_kinds_and_kills_timer_only_when_empty() {
        // Only Start fading: retired, list becomes empty -> kill TIMER_FADE.
        let mut only_start = vec![FlyoutKind::Start];
        assert!(retire_fading_start(&mut only_start, |k| k));
        assert!(only_start.is_empty());

        // Mixed Start + other flyout: Start retired, other preserved -> keep TIMER_FADE.
        let mut mixed = vec![FlyoutKind::TrayOverflow, FlyoutKind::Start, FlyoutKind::Windows("app".into())];
        assert!(!retire_fading_start(&mut mixed, |k| k));
        assert_eq!(mixed, vec![FlyoutKind::TrayOverflow, FlyoutKind::Windows("app".into())]);

        // Only other flyout: untouched -> keep TIMER_FADE.
        let mut other = vec![FlyoutKind::Menu(MenuOf::Dock)];
        assert!(!retire_fading_start(&mut other, |k| k));
        assert_eq!(other, vec![FlyoutKind::Menu(MenuOf::Dock)]);

        // Empty list: nothing removed -> do not spuriously kill TIMER_FADE.
        let mut empty: Vec<FlyoutKind> = Vec::new();
        assert!(!retire_fading_start(&mut empty, |k| k));
    }

    #[test]
    fn attach_fallback_runs_only_for_failed_start_with_valid_other_non_hung_thread() {
        let start = FlyoutKind::Start;
        // Start flyout, direct failed, valid non-hung foreign thread -> allowed.
        assert!(should_try_attach_fallback(&start, false, true, false, false, 200, 100));

        // Direct activation succeeded -> never attach.
        assert!(!should_try_attach_fallback(&start, true, true, false, false, 200, 100));

        // Non-Start flyouts -> never attach.
        for other in [FlyoutKind::TrayOverflow, FlyoutKind::Menu(MenuOf::Dock), FlyoutKind::Windows("app".into())] {
            assert!(!should_try_attach_fallback(&other, false, true, false, false, 200, 100));
        }

        // Invalid foreground HWND, same window, hung window, zero TID, or same thread -> never attach.
        assert!(!should_try_attach_fallback(&start, false, false, false, false, 200, 100));
        assert!(!should_try_attach_fallback(&start, false, true, true, false, 200, 100));
        assert!(!should_try_attach_fallback(&start, false, true, false, true, 200, 100));
        assert!(!should_try_attach_fallback(&start, false, true, false, false, 0, 100));
        assert!(!should_try_attach_fallback(&start, false, true, false, false, 100, 100));
    }

    #[test]
    fn menu_rows_stack_inside_the_padding() {
        let rows = menu_rows(2);
        assert_eq!(rows[1], RectF { x: 6.0, y: 38.0, w: 208.0, h: 32.0 });
        assert_eq!(menu_size(2), (220.0, 76.0));
        assert_eq!(menu_hit(&rows, 20.0, 40.0), Some(1));
        assert_eq!(menu_hit(&rows, 2.0, 40.0), None);
        assert_eq!(menu_hit(&rows, 20.0, 71.0), None);
    }

    #[test]
    fn mixed_menu_layout_sizes_and_skips_headers_and_separators_on_hit() {
        let kinds = [MenuRowKind::Header, MenuRowKind::Item, MenuRowKind::Separator, MenuRowKind::Item];
        let (rows, size) = menu_layout(&kinds, MENU_TASK_W);
        assert_eq!(size, (MENU_TASK_W, 6.0 + 26.0 + 32.0 + 9.0 + 32.0 + 6.0));
        assert_eq!(rows[0], RectF { x: 6.0, y: 6.0, w: 248.0, h: 26.0 });
        assert_eq!(rows[1], RectF { x: 6.0, y: 32.0, w: 248.0, h: 32.0 });
        assert_eq!(rows[2], RectF { x: 6.0, y: 64.0, w: 248.0, h: 9.0 });
        assert_eq!(rows[3], RectF { x: 6.0, y: 73.0, w: 248.0, h: 32.0 });
        assert_eq!(menu_hit_kinds(&rows, &kinds, 20.0, 15.0), None, "header ignored");
        assert_eq!(menu_hit_kinds(&rows, &kinds, 20.0, 42.0), Some(1));
        assert_eq!(menu_hit_kinds(&rows, &kinds, 20.0, 68.0), None, "separator ignored");
        assert_eq!(menu_hit_kinds(&rows, &kinds, 20.0, 82.0), Some(3));
    }

    #[test]
    fn menu_max_height_respects_anchor_edge_and_scale() {
        let screen = RectI { left: 0, top: 0, right: 1920, bottom: 1080 };
        let bottom = RectI { left: 900, top: 1032, right: 948, bottom: 1080 };
        assert_eq!(menu_max_height(bottom, screen, 1.0, Side::Bottom), 1016.0);
        assert_eq!(menu_max_height(bottom, screen, 1.5, Side::Bottom), 672.0);
        let top = RectI { left: 900, top: 0, right: 948, bottom: 48 };
        assert_eq!(menu_max_height(top, screen, 1.0, Side::Top), 1016.0);
    }

    #[test]
    fn fit_jump_sections_drops_longest_non_tasks_first_and_tasks_last() {
        let sections = [(5, false, true), (5, false, true), (2, true, true)];
        // Full height: 12 + 3*32 + 3*(26+9) + 12*32 = 12 + 96 + 105 + 384 = 597
        assert_eq!(fit_jump_sections(&sections, 3, 600.0), vec![5, 5, 2], "fits");
        assert_eq!(fit_jump_sections(&sections, 3, 505.0), vec![4, 3, 2], "lower longest non-tasks trimmed first");
        // With 1 section (Tasks=2) + 3 fixed: 12 + 96 + 35 + 64 = 207
        assert_eq!(fit_jump_sections(&sections, 3, 210.0), vec![0, 0, 2], "tasks kept until last");
        assert_eq!(fit_jump_sections(&sections, 3, 180.0), vec![0, 0, 1], "tasks trimmed if still too tall");
        assert_eq!(fit_jump_sections(&sections, 3, 100.0), vec![0, 0, 0], "all trimmed on tiny space");

        // Headerless section omits MENU_HEADER_H (26): 12 + 3*32 + (9 + 2*32) = 181
        let headerless = [(2, false, false)];
        assert_eq!(fit_jump_sections(&headerless, 3, 181.0), vec![2], "headerless height skips header row");
        assert_eq!(fit_jump_sections(&headerless, 3, 180.0), vec![1]);
    }

    #[test]
    fn the_overflow_is_an_even_block_with_its_last_row_centred() {
        assert_eq!([1, 3, 4, 5, 7, 8, 12, 13, 20].map(overflow_cols), [1, 3, 4, 3, 4, 4, 6, 5, 7]);
        let c = overflow_cells(7);
        assert_eq!((c.len(), c[0]), (7, RectF { x: 8.0, y: 8.0, w: 40.0, h: 40.0 }));
        // Three under four: half a cell in from both sides.
        assert_eq!((c[4].x, c[6].x + c[6].w), (28.0, 148.0));
        assert_eq!(overflow_size(7), (176.0, 96.0));
        assert_eq!(overflow_size(3), (136.0, 56.0));
        assert_eq!(menu_hit(&c, 50.0, 60.0), Some(4));
    }

    #[test]
    fn a_flyout_springs_out_of_the_button_that_opened_it() {
        let r = |left, top, right, bottom| RectI { left, top, right, bottom };
        // Left dock: the popup is to the right of the button, so it grows
        // from its left side, level with the button.
        assert_eq!(pop_origin(r(100, 300, 320, 420), r(0, 380, 60, 425)), (0.0, 102.5));
        // Bottom dock: the popup is above, so it grows from its bottom edge.
        assert_eq!(pop_origin(r(400, 880, 620, 1000), r(500, 1020, 545, 1080)), (122.5, 120.0));
    }

    #[test]
    fn window_rows_stack_and_tell_open_from_close() {
        let rows = row_rects(3, 280.0);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[1], RectF { x: 6.0, y: 42.0, w: 268.0, h: 36.0 });
        assert_eq!(list_height(3), 120.0);
        assert_eq!(row_hit(&rows, 20.0, 50.0), Some(RowHit::Open(1)));
        assert_eq!(row_hit(&rows, 260.0, 10.0), Some(RowHit::Close(0)));
        assert_eq!(row_hit(&rows, 2.0, 2.0), None);
        assert_eq!(row_hit(&rows, 20.0, 119.0), None);
        assert_eq!(hit_rect(&rows, RowHit::Close(0)), Some(RectF { x: 242.0, y: 6.0, w: 32.0, h: 36.0 }));
    }
}
