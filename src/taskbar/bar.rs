//! One dock window (one per monitor): a glass dock in the middle of its
//! side, drawn from a `BarScene`, and hit-tested for clicks. As a notch it
//! hangs flush from the edge with curved shoulders at both ends (the window
//! includes them; the buttons sit in the body between); as an island it is
//! a rounded pill floating off the edge.
//!
//! The dock is only as long as its contents. When that length changes it
//! springs to the new one the way the island does: growing moves the window
//! first and grows the glass from where it was; shrinking shrinks the glass
//! inside the window, which follows once the animation ends
//! (`finish_shrink`).

use std::sync::Once;

use std::f32::consts::FRAC_PI_2;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use windows::Foundation::Numerics::Vector2;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::Graphics::Dwm::{DWMWA_USE_HOSTBACKDROPBRUSH, DwmSetWindowAttribute};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CreateWindowExW, DefWindowProcW, DestroyWindow, HWND_TOPMOST, IDC_ARROW, LoadCursorW, MA_NOACTIVATE,
    RegisterClassExW, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetWindowPos, WM_MOUSEACTIVATE, WNDCLASSEXW, WS_EX_NOACTIVATE,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{BOOL, PCWSTR, Result, w};

use super::geometry::{self, Side};
use super::hide::{self, Hiding, Place};
use super::drop;
use crate::ui::battery;
use super::layout::{BUTTON_W, Contents, DOCK_PAD, DockParts, PLATE_END, TRAY_W, clock_len, layout_dock, stretch};
use super::lens::{GROWTH, Lens};
use crate::config::{BarShape, Rgba, StartLogo, TaskbarCfg, Theme};
use crate::layout::{RectF, RectI};
use crate::log;
use windows::Win32::Graphics::Gdi::{CreateRectRgn, SetWindowRgn};
use crate::monitors::MonitorInfo;
use crate::render::device::RenderDevice;
use crate::render::island::IslandVisual;
use crate::render::shoulder::Edge;
use crate::ui::painter::{Align, Painter, TextCache, TextStyle, draw_on};

pub const CLASS: PCWSTR = w!("SkerrinBar");

/// The dock's corner radius (DIP).
const DOCK_RADIUS: f32 = 16.0;
/// A notch dock's curved shoulders where it meets the screen edge (DIP).
const SHOULDER: f32 = 10.0;

/// How much of a tucked dock's window stays on the screen's edge (px).
const STRIP_PX: i32 = 2;

/// `dip` moved to the nearest whole number of pixels at `scale`: two glass
/// pieces that meet there share no half-covered row (a dark seam).
fn whole_px_dip(dip: f32, scale: f32) -> f32 {
    (dip * scale).round() / scale
}
/// The magnifier on the search button (DIP).
const SEARCH_ICON: f32 = 19.0;
/// The Windows logo on the Start button (DIP).
const LOGO: f32 = 17.5;
const LOGO_GAP: f32 = 1.8;
/// The square behind an icon (DIP): its size, the least room left on each
/// side across the dock, and the least gap to the next one.
const HIGHLIGHT: f32 = 30.0;
const HIGHLIGHT_EDGE: f32 = 5.0;
const HIGHLIGHT_APART: f32 = 4.0;
const HIGHLIGHT_RADIUS: f32 = 9.0;
/// The battery's and clock's highlight: this far inside their cell (DIP).
const WIDE_INSET: f32 = 3.0;
const HOVER_ALPHA: u8 = 0x1A;
/// The glass's lit rim, on the side facing the middle of the screen.
const RIM: Rgba = Rgba(0xFF, 0xFF, 0xFF, 0x38);
const LINE_H: f32 = 16.0;
/// The clock starts to show once its cell has grown this far (0 to 1).
const CLOCK_FADE_FROM: f32 = 0.4;
const TEXT_SIZE: f32 = 12.0;
/// The network's speed, always showing: two short lines.
const SPEED_TEXT: f32 = 11.0;
/// The widest the speed gets, "↓ 99.9M", at SPEED_TEXT.
const SPEED_TEXT_MAX: f32 = 40.0;
/// Between the network icon and its speed.
const SPEED_GAP: f32 = 5.0;
const BATTERY_ICON: f32 = battery::WIDTH;
/// Between the battery's icon and its percentage.
const BATTERY_GAP: f32 = 5.0;
/// App icons (DIP).
pub const ICON: f32 = 20.5;
/// Space between a larger icon and the edge of its highlight, together.
const ICON_ROOM: f32 = 6.0;
/// A tray icon (Windows' small icon size) and the "^" arrow.
pub const TRAY_ICON: f32 = 16.0;
const CHEVRON: f32 = 12.0;
/// The running pill (DIP): thickness, and its length for a running app and
/// for the one in front.
const PILL_THICK: f32 = 2.5;
const PILL_RUNNING: f32 = 5.0;
const PILL_ACTIVE: f32 = 14.0;
/// Behind the app in front, and behind one asking for attention.
const ACTIVE_ALPHA: u8 = 0x1E;
const FLASH_ALPHA: u8 = 0x60;
/// An unread badge (DIP): its height, its text, and how far it hangs over
/// the icon's corner.
const BADGE_H: f32 = 13.0;
const BADGE_TEXT: f32 = 9.0;
const BADGE_OVER: f32 = 5.0;
const BADGE_COLOR: Rgba = Rgba(0xE5, 0x39, 0x4B, 0xFF);
/// An icon grown less than this is drawn as it is.
const ZOOM_MIN: f32 = 1.001;
/// Largest `dt` accepted by a single dock animation tick (seconds).
pub(super) const MAX_ANIM_DT: f32 = 0.05;
/// Exponential approach rate (1/s) for per-icon hover zoom at `Normal` pace.
/// Three times this and the icons popped at the pointer instead of rising to it.
const ZOOM_RATE: f32 = 6.5;
/// The square behind an icon comes this much slower than other highlights, in
/// step with the icon.
const HIGHLIGHT_SLOW: f32 = 1.8;
/// Going to the screen's whole width and back, at `Normal` pace (s).
const WIDEN_SECS: f32 = 0.45;
/// Snap threshold for per-icon hover zoom convergence.
const ZOOM_EPSILON: f32 = 0.005;
/// Persistent icon enlargement for the currently focused task (fraction of base size).
const FOCUS_GROWTH: f32 = 0.14;
/// Exponential approach rates (1/s) and snap thresholds for the gliding focus
/// indicator and per-task active background at `Normal` pace.
const FOCUS_POS_RATE: f32 = 22.0;
const FOCUS_LEN_RATE: f32 = 18.0;
const FOCUS_ALPHA_RATE: f32 = 18.0;
const FOCUS_POS_EPSILON: f32 = 0.25;
const FOCUS_LEN_EPSILON: f32 = 0.1;
const FOCUS_EPSILON: f32 = 0.005;
/// App entrance animation parameters (fixed duration at `Normal` pace).
const ENTER_DURATION: f32 = 0.26;
const ENTER_SCALE_MIN: f32 = 0.72;
const ENTER_OFFSET_DIP: f32 = 10.0;
/// App exit animation parameters (reverse of entrance, ~200 ms at `Normal` pace).
const EXIT_DURATION: f32 = 0.20;
const EXIT_SCALE_MIN: f32 = ENTER_SCALE_MIN;
const EXIT_OFFSET_DIP: f32 = ENTER_OFFSET_DIP;
/// Brief removal/reappearance within this window (e.g. Shell refresh/recloak)
/// does not replay the entrance animation.
const REAPPEAR_GRACE: Duration = Duration::from_millis(500);
/// Window during which a same-slot key rename (e.g. `TaskList::rename()` once
/// an app's AUMID arrives) transfers entrance progress without replaying it.
const RENAME_GRACE: Duration = Duration::from_secs(2);

fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// A soft start and a long, quiet end.
fn ease_width(t: f32) -> f32 {
    ease_out_cubic(t.clamp(0.0, 1.0).powf(1.4))
}

/// How far a dock is from fitted to its contents (0) to the screen's whole
/// width (1). Turned round halfway, it goes back from where it is.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Widening {
    from: f32,
    to: f32,
    t: f32,
}

impl Widening {
    fn at(full: bool) -> Widening {
        let to = f32::from(u8::from(full));
        Widening { from: to, to, t: 1.0 }
    }

    fn now(&self) -> f32 {
        if self.running() { self.from + (self.to - self.from) * ease_width(self.t) } else { self.to }
    }

    fn running(&self) -> bool {
        self.t < 1.0
    }

    fn turn(&mut self, full: bool) {
        let to = Widening::at(full).to;
        if to != self.to {
            *self = Widening { from: self.now(), to, t: 0.0 };
        }
    }

    fn step(&mut self, dt: f32, pace: f32, animate: bool) {
        let by = dt.clamp(0.0, MAX_ANIM_DT) / (WIDEN_SECS * pace.max(0.1));
        self.t = if animate { (self.t + by).min(1.0) } else { 1.0 };
    }
}

/// Shifts `r` by `dip` toward the dock's screen edge.
fn shift_towards_edge(r: RectF, side: Side, dip: f32) -> RectF {
    if dip.abs() <= f32::EPSILON {
        return r;
    }
    match side {
        Side::Bottom => RectF { y: r.y + dip, ..r },
        Side::Top => RectF { y: r.y - dip, ..r },
        Side::Left => RectF { x: r.x - dip, ..r },
        Side::Right => RectF { x: r.x + dip, ..r },
    }
}

fn scale_alpha(a: u8, opacity: f32) -> u8 {
    (f32::from(a) * opacity.clamp(0.0, 1.0)).round().clamp(0.0, 255.0) as u8
}

/// Adjusts a window-local cell rect so it stays at the same screen position
/// when the dock HWND's top-left origin moves from `old_rect` to `new_rect`.
fn shift_for_window_move(cell: RectF, old_rect: RectI, new_rect: RectI, scale: f32) -> RectF {
    let dx = (old_rect.left - new_rect.left) as f32 / scale;
    let dy = (old_rect.top - new_rect.top) as f32 / scale;
    RectF { x: cell.x + dx, y: cell.y + dy, ..cell }
}

/// Temporary visual overlay for a task group that was removed from `TaskList`,
/// animating out toward the dock edge without participating in layout or hits.
struct ExitingTask {
    key: String,
    cell: RectF,
    task: TaskCell,
    /// Linear progress `0.0..=1.0` (`0.0` = visible at rest, `1.0` = fully exited).
    progress: f32,
    /// Focus intensity at the moment of removal so any active highlight fades cohesively.
    focus_t: f32,
}

/// Advances active exit overlays with fixed-duration linear time progress in
/// place (zero allocations).
fn step_exiting(exiting: &mut Vec<ExitingTask>, dt: f32, pace: f32, animate: bool) -> AnimStep {
    if exiting.is_empty() {
        return AnimStep::default();
    }
    if !animate {
        exiting.clear();
        return AnimStep { changed: true, active: false };
    }
    let dt = dt.clamp(0.0, MAX_ANIM_DT);
    let dur = (EXIT_DURATION * pace.max(0.1)).max(0.001);
    let mut step = AnimStep::default();
    exiting.retain_mut(|e| {
        let before = e.progress;
        if dt > 0.0 {
            e.progress = (e.progress + dt / dur).min(1.0);
        }
        let done = e.progress >= 1.0 - f32::EPSILON;
        if done {
            e.progress = 1.0;
        }
        step = step.merge(AnimStep { changed: (e.progress - before).abs() > f32::EPSILON, active: !done });
        !done
    });
    step
}

/// Updates `exiting` overlays when a scene changes: cancels exits for keys that
/// reappeared, adjusts surviving exits for any HWND origin shift, and captures
/// genuinely removed tasks when `animate` is true.
fn sync_exiting(
    exiting: &mut Vec<ExitingTask>,
    removed_keys: &[String],
    present_keys: &[&str],
    prev_tasks: Vec<TaskCell>,
    prev_cells: &[RectF],
    focus_levels: &HashMap<String, f32>,
    old_rect: RectI,
    new_rect: RectI,
    scale: f32,
    animate: bool,
) {
    if !animate {
        exiting.clear();
        return;
    }
    // Cancel any active exit if its key reappeared in the live task list.
    exiting.retain(|e| !present_keys.contains(&e.key.as_str()));
    // Keep surviving exits anchored at their original screen coordinates.
    if old_rect.left != new_rect.left || old_rect.top != new_rect.top {
        for e in exiting.iter_mut() {
            e.cell = shift_for_window_move(e.cell, old_rect, new_rect, scale);
        }
    }
    if removed_keys.is_empty() {
        return;
    }
    for (task, &cell) in prev_tasks.into_iter().zip(prev_cells) {
        if !removed_keys.iter().any(|k| k == &task.key) {
            continue;
        }
        // Avoid duplicate exits for the same key during rapid Shell events.
        exiting.retain(|e| e.key != task.key);
        let focus_t = focus_levels.get(&task.key).copied().unwrap_or(if task.active { 1.0 } else { 0.0 });
        let shifted = shift_for_window_move(cell, old_rect, new_rect, scale);
        exiting.push(ExitingTask {
            key: task.key.clone(),
            cell: shifted,
            task,
            progress: 0.0,
            focus_t,
        });
    }
}

/// Tracks newly added task groups on one `Bar` and animates their entrance
/// without replaying on startup, redraws, reordering, or brief Shell refreshes.
#[derive(Clone, Debug, Default)]
pub(super) struct TaskEntrance {
    initialized: bool,
    known: HashSet<String>,
    /// Previous task key order, used to detect in-place `TaskList::rename()`.
    slot_keys: Vec<String>,
    recently_gone: HashMap<String, Instant>,
    recently_entered: HashMap<String, Instant>,
    /// Actively entering task keys (`0.0..1.0`); pruned once settled.
    levels: HashMap<String, f32>,
}

impl TaskEntrance {
    /// Syncs membership against the current scene's task keys and returns the
    /// list of genuinely removed keys (excluding initial draw and in-place
    /// renames). All map/set allocations happen here on scene updates, never
    /// in `step()`.
    pub(super) fn sync_at(&mut self, keys: &[&str], now: Instant) -> Vec<String> {
        if !self.initialized {
            self.initialized = true;
            self.known = keys.iter().map(|&k| k.to_owned()).collect();
            self.slot_keys = keys.iter().map(|&k| k.to_owned()).collect();
            return Vec::new();
        }
        self.recently_gone.retain(|_, at| now.saturating_duration_since(*at) <= REAPPEAR_GRACE);
        self.recently_entered.retain(|_, at| now.saturating_duration_since(*at) <= RENAME_GRACE);

        let present: HashSet<&str> = keys.iter().copied().collect();
        let mut renamed_old: HashSet<String> = HashSet::new();
        let mut renamed_new: HashSet<String> = HashSet::new();

        // Detect in-place key renames (`TaskList::rename()` preserves slot index).
        for (i, &new_key) in keys.iter().enumerate() {
            if self.known.contains(new_key) {
                continue;
            }
            let Some(old_key) = self.slot_keys.get(i) else { continue };
            if present.contains(old_key.as_str()) {
                continue;
            }
            let eligible = old_key.starts_with("hwnd:")
                || self.levels.contains_key(old_key)
                || self.recently_entered.contains_key(old_key);
            if eligible {
                if let Some(v) = self.levels.remove(old_key) {
                    self.levels.insert(new_key.to_owned(), v);
                }
                if let Some(at) = self.recently_entered.remove(old_key) {
                    self.recently_entered.insert(new_key.to_owned(), at);
                } else {
                    self.recently_entered.insert(new_key.to_owned(), now);
                }
                renamed_old.insert(old_key.clone());
                renamed_new.insert(new_key.to_owned());
            }
        }

        // Handle removed keys (not renamed): clean up active entrance & record grace.
        let mut removed = Vec::new();
        for old_key in &self.known {
            if !present.contains(old_key.as_str()) && !renamed_old.contains(old_key) {
                self.levels.remove(old_key);
                self.recently_entered.remove(old_key);
                self.recently_gone.insert(old_key.clone(), now);
                removed.push(old_key.clone());
            }
        }

        // Handle added keys (not renamed): start entrance unless recently gone.
        for &new_key in keys {
            if !self.known.contains(new_key) && !renamed_new.contains(new_key) {
                if self.recently_gone.remove(new_key).is_none() {
                    self.levels.insert(new_key.to_owned(), 0.0);
                    self.recently_entered.insert(new_key.to_owned(), now);
                }
            }
        }

        self.known = keys.iter().map(|&k| k.to_owned()).collect();
        self.slot_keys = keys.iter().map(|&k| k.to_owned()).collect();
        removed
    }

    /// Advances active entrance animations with fixed-duration linear time
    /// progress in place (zero allocations).
    pub(super) fn step(&mut self, dt: f32, pace: f32, animate: bool) -> AnimStep {
        let dt = dt.clamp(0.0, MAX_ANIM_DT);
        let dur = (ENTER_DURATION * pace.max(0.1)).max(0.001);
        let mut step = AnimStep::default();
        self.levels.retain(|_, v| {
            let before = *v;
            if !animate {
                *v = 1.0;
                step = step.merge(AnimStep { changed: (1.0 - before).abs() > f32::EPSILON, active: false });
                return false;
            }
            if dt > 0.0 {
                *v = (*v + dt / dur).min(1.0);
            }
            let done = *v >= 1.0 - f32::EPSILON;
            if done {
                *v = 1.0;
            }
            step = step.merge(AnimStep { changed: (*v - before).abs() > f32::EPSILON, active: !done });
            !done
        });
        step
    }

    pub(super) fn is_settled(&self) -> bool {
        self.levels.is_empty()
    }

    pub(super) fn level(&self, key: &str) -> f32 {
        self.levels.get(key).copied().unwrap_or(1.0)
    }
}

fn lerp_rgba(from: Rgba, to: Rgba, t: f32) -> Rgba {
    let t = t.clamp(0.0, 1.0);
    let ch = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round().clamp(0.0, 255.0) as u8;
    Rgba(ch(from.0, to.0), ch(from.1, to.1), ch(from.2, to.2), ch(from.3, to.3))
}

/// Shared gliding focus indicator state for one dock bar.
#[derive(Clone, Debug, Default)]
pub(super) struct FocusPill {
    /// Current center along the dock axis (DIP).
    pub pos: f32,
    /// Target center along the dock axis (DIP).
    pub target_pos: f32,
    /// Current pill length (DIP).
    pub len: f32,
    /// Target pill length (DIP).
    pub target_len: f32,
    /// Current active intensity (0.0 = resting/hidden, 1.0 = active accent).
    pub alpha: f32,
    /// Target active intensity (0.0 or 1.0).
    pub target_alpha: f32,
    /// Stable key of the currently active task on this bar, if any.
    pub active_key: Option<String>,
    /// True after the first `sync` has snapped to the initial state.
    pub initialized: bool,
}

impl FocusPill {
    /// Updates targets from the current active task (`(key, cell_center_dip)`).
    /// Snaps on first draw and on layout-only shifts while settled so ordinary
    /// redraws never replay focus animations.
    pub(super) fn sync(&mut self, active: Option<(&str, f32)>) {
        if !self.initialized {
            self.initialized = true;
            match active {
                Some((key, center)) => {
                    self.pos = center;
                    self.target_pos = center;
                    self.len = PILL_ACTIVE;
                    self.target_len = PILL_ACTIVE;
                    self.alpha = 1.0;
                    self.target_alpha = 1.0;
                    self.active_key = Some(key.to_owned());
                }
                None => {
                    self.pos = 0.0;
                    self.target_pos = 0.0;
                    self.len = PILL_RUNNING;
                    self.target_len = PILL_RUNNING;
                    self.alpha = 0.0;
                    self.target_alpha = 0.0;
                    self.active_key = None;
                }
            }
            return;
        }
        let next_key = active.map(|(k, _)| k);
        if self.active_key.as_deref() == next_key {
            if let Some((_, center)) = active {
                if self.is_settled() {
                    self.pos = center;
                    self.target_pos = center;
                } else {
                    self.target_pos = center;
                }
            }
            return;
        }
        match active {
            Some((key, center)) => {
                if self.active_key.is_none() && self.alpha <= FOCUS_EPSILON {
                    self.pos = center;
                    self.len = PILL_RUNNING;
                }
                self.target_pos = center;
                self.target_len = PILL_ACTIVE;
                self.target_alpha = 1.0;
                self.active_key = Some(key.to_owned());
            }
            None => {
                self.target_len = PILL_RUNNING;
                self.target_alpha = 0.0;
                self.active_key = None;
            }
        }
    }

    pub(super) fn step(&mut self, dt: f32, pace: f32, animate: bool) -> AnimStep {
        if !self.initialized {
            return AnimStep::default();
        }
        let s_pos = approach(&mut self.pos, self.target_pos, dt, FOCUS_POS_RATE, pace, FOCUS_POS_EPSILON, animate);
        let s_len = approach(&mut self.len, self.target_len, dt, FOCUS_LEN_RATE, pace, FOCUS_LEN_EPSILON, animate);
        let s_alpha = approach(&mut self.alpha, self.target_alpha, dt, FOCUS_ALPHA_RATE, pace, FOCUS_EPSILON, animate);
        s_pos.merge(s_len).merge(s_alpha)
    }

    pub(super) fn is_settled(&self) -> bool {
        !self.initialized
            || ((self.pos - self.target_pos).abs() <= FOCUS_POS_EPSILON
                && (self.len - self.target_len).abs() <= FOCUS_LEN_EPSILON
                && (self.alpha - self.target_alpha).abs() <= FOCUS_EPSILON)
    }
}

/// Syncs per-task active background levels with the current task list.
/// Called on scene updates (not per-frame) so the per-frame path allocates nothing.
fn sync_focus_levels(levels: &mut HashMap<String, f32>, tasks: &[TaskCell], snap_initial: bool) {
    levels.retain(|k, _| tasks.iter().any(|t| t.key == *k));
    if let Some(active) = tasks.iter().find(|t| t.active) {
        if snap_initial {
            levels.insert(active.key.clone(), 1.0);
        } else {
            levels.entry(active.key.clone()).or_insert(0.0);
        }
    }
}

/// Advances per-task active background levels in place with zero allocations.
fn step_focus_levels(levels: &mut HashMap<String, f32>, active_key: Option<&str>, dt: f32, pace: f32, animate: bool) -> AnimStep {
    let mut step = AnimStep::default();
    levels.retain(|key, v| {
        let is_active = active_key == Some(key.as_str());
        let target = if is_active { 1.0 } else { 0.0 };
        step = step.merge(approach(v, target, dt, FOCUS_ALPHA_RATE, pace, FOCUS_EPSILON, animate));
        *v > 0.0 || is_active
    });
    step
}

fn focus_levels_animating(levels: &HashMap<String, f32>, active_key: Option<&str>) -> bool {
    let active_pending = active_key.is_some_and(|k| levels.get(k).copied().unwrap_or(0.0) < 1.0 - FOCUS_EPSILON);
    let any_fading = levels.iter().any(|(k, &v)| active_key != Some(k.as_str()) && v > FOCUS_EPSILON);
    active_pending || any_fading
}

/// Outcome of advancing one or more dock animations by a frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AnimStep {
    /// True if any animated value changed on this tick (bar should repaint).
    pub changed: bool,
    /// True if any animation still has not converged (driver should keep ticking).
    pub active: bool,
}

impl AnimStep {
    pub const fn merge(self, other: Self) -> Self {
        Self { changed: self.changed || other.changed, active: self.active || other.active }
    }
}

/// Frame-rate-independent exponential smoothing toward `target`.
///
/// - `rate` is the convergence speed (1/s) at `pace == 1.0`.
/// - `pace` scales duration (`BarSpeed::pace()`: Quick=0.6, Normal=1.0, Calm=1.5).
/// - `epsilon` is the snap threshold below which `*value` locks onto `target`.
/// - When `animate` is `false` (reduced motion), snaps directly to `target`.
pub(super) fn approach(value: &mut f32, target: f32, dt: f32, rate: f32, pace: f32, epsilon: f32, animate: bool) -> AnimStep {
    let before = *value;
    if !animate || (before - target).abs() <= epsilon {
        *value = target;
        return AnimStep { changed: (before - target).abs() > f32::EPSILON, active: false };
    }
    let dt = dt.clamp(0.0, MAX_ANIM_DT);
    if dt > 0.0 {
        let k = 1.0 - (-(rate / pace.max(0.1)) * dt).exp();
        *value += (target - *value) * k;
    }
    if (*value - target).abs() <= epsilon {
        *value = target;
        AnimStep { changed: (*value - before).abs() > f32::EPSILON, active: false }
    } else {
        AnimStep { changed: (*value - before).abs() > f32::EPSILON, active: true }
    }
}

fn step_zoom_map(zooms: &mut HashMap<BarHit, f32>, active: Option<BarHit>, lens_on: bool, dt: f32, pace: f32, animate: bool) -> AnimStep {
    let active = active.filter(|h| matches!(h, BarHit::Start | BarHit::Search | BarHit::Task(_)));
    if let Some(h) = active && lens_on {
        zooms.entry(h).or_insert(0.0);
    }
    let mut step = AnimStep::default();
    zooms.retain(|&hit, v| {
        let target = if Some(hit) == active && lens_on { 1.0 } else { 0.0 };
        step = step.merge(approach(v, target, dt, ZOOM_RATE, pace, ZOOM_EPSILON, animate));
        *v > 0.0 || (Some(hit) == active && lens_on)
    });
    step
}
/// Segoe Fluent Icons: "more" and a plain app, for one without an icon.
const GLYPH_MIC: char = '\u{E720}';
const GLYPH_MIC_OFF: char = '\u{EC54}';
const MIC_ICON: f32 = 15.0;
const GLYPH_WIFI: char = '\u{E701}';
/// E871 is the one for no signal.
const GLYPH_WIFI_1: char = '\u{E872}';
const GLYPH_WIFI_2: char = '\u{E873}';
const GLYPH_WIFI_3: char = '\u{E874}';
const GLYPH_WIRED: char = '\u{E839}';
/// The speaker with no, one, two and three waves.
const GLYPH_SOUND: [char; 4] = ['\u{E992}', '\u{E993}', '\u{E994}', '\u{E995}'];
const GLYPH_SOUND_MUTED: char = '\u{E74F}';
/// Quick settings: sliders.
const GLYPH_QUICK: char = '\u{E9E9}';
const MUTED: Rgba = Rgba(0xFF, 0x6B, 0x6B, 0xFF);
const GLYPH_MORE: char = '\u{E712}';
const GLYPH_SEARCH: char = '\u{E721}';
const GLYPH_APP: char = '\u{ECAA}';

/// What a point on the dock is.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum BarHit {
    Start,
    Search,
    Task(usize),
    More,
    Tray(usize),
    Chevron,
    Mic,
    /// The keyboard language.
    Lang,
    /// The network; a click shows its speed.
    Net,
    /// The speaker; a click opens the volume, the wheel turns it.
    Sound,
    /// Quick settings, on a PC without a battery.
    Quick,
    Battery,
    Clock,
    /// The strip that shows the desktop.
    Desktop,
}

/// The microphone, as its button shows it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Mic {
    pub muted: bool,
    /// An app is listening.
    pub in_use: bool,
}

/// The network, as its button shows it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Net {
    /// Wi-Fi, with its signal bars (0..=4) when Windows knows them.
    Wifi(Option<u8>),
    Wired,
    Offline,
}

/// The speaker, as its button shows it: only what its glyph can tell
/// apart, so the dock redraws when that changes and not on every step.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Sound {
    pub muted: bool,
    /// 0 (silent) to 3.
    pub waves: u8,
}

impl Sound {
    pub fn of(level: f32, muted: bool) -> Sound {
        let waves = match level {
            l if l < 0.01 => 0,
            l if l < 0.34 => 1,
            l if l < 0.67 => 2,
            _ => 3,
        };
        Sound { muted, waves }
    }

    fn glyph(self) -> char {
        if self.muted { GLYPH_SOUND_MUTED } else { GLYPH_SOUND[usize::from(self.waves.min(3))] }
    }
}

/// Everything a dock shows, built by the host for each draw.
pub struct BarScene {
    /// (time, date), when the dock has a clock.
    pub clock: Option<(String, String)>,
    pub accent: Rgba,
    pub hover: Option<BarHit>,
    /// With the button for Windows' search.
    pub search: bool,
    /// `None` on a PC without one, or when its button is off.
    pub mic: Option<Mic>,
    /// The keyboard language, with more than one to switch between.
    pub lang: Option<super::lang::LangLabel>,
    /// The Start button's colours.
    pub start_logo: StartLogo,
    /// With the Start button (#40).
    pub start: bool,
    /// (percent, charging); `None` on a PC without a battery.
    pub battery: Option<(u8, bool)>,
    /// `None` when its button is off.
    pub net: Option<Net>,
    /// The speed each way (bytes a second), when it always shows.
    pub net_rates: Option<(f64, f64)>,
    /// `None` without a speaker, or when its button is off.
    pub sound: Option<Sound>,
    /// The quick settings button, in the battery's place on a PC.
    pub quick: bool,
    /// Every app, pinned ones first. Those that don't fit go under "more".
    pub tasks: Vec<TaskCell>,
    /// The tray icons kept on the dock (a missing picture leaves a gap).
    pub tray: Vec<Option<ID2D1Bitmap1>>,
    /// The "^" button when icons are kept off the dock: whether its
    /// flyout is open.
    pub chevron: Option<bool>,
    /// With the "Show desktop" strip at the end.
    pub desktop: bool,
    /// Its short line; without it the strip shows only under the pointer.
    pub desktop_line: bool,
}

/// One app's button.
pub struct TaskCell {
    /// Stable task group key (AUMID / program / pin) for animation identity.
    pub key: String,
    pub icon: Option<ID2D1Bitmap1>,
    /// A larger one, for when it grows under the pointer.
    pub large: Option<ID2D1Bitmap1>,
    /// Unread notifications, as its badge says it.
    pub badge: Option<String>,
    pub running: bool,
    /// One of its windows is in front.
    pub active: bool,
    /// One of its windows asks for attention.
    pub flashing: bool,
}

pub struct Bar {
    pub hwnd: HWND,
    pub monitor: MonitorInfo,
    pub visual: IslandVisual,
    /// Every part, in window DIPs.
    pub parts: DockParts,
    pub hits: Vec<(RectF, BarHit)>,
    /// The icons' growth under the pointer.
    pub lens: Lens,
    zooms: HashMap<BarHit, f32>,
    /// Shared gliding focus indicator pill for the active task on this bar.
    focus_pill: FocusPill,
    /// Per-task active background animation level (0..=1), keyed by `TaskCell::key`.
    focus_levels: HashMap<String, f32>,
    /// Entrance animation state for newly added task groups.
    entrance: TaskEntrance,
    /// Temporary visual overlays for recently removed task groups animating out.
    exiting: Vec<ExitingTask>,
    /// What was last drawn, to draw again as the icons grow.
    scene: Option<BarScene>,
    /// The part the highlight is on, to keep it there as the parts move.
    hovered: Option<BarHit>,
    /// The strip the dock has along its edge (physical px).
    pub area: RectI,
    /// The strip Windows holds for this dock as an app bar, if any.
    pub appbar: Option<RectI>,
    /// Where the window is (physical px); longer than `dock` while it shrinks.
    pub rect: RectI,
    /// Where the window was when its parts were laid out: `hits` count from
    /// there, also while the dock is tucked and the window only a strip.
    laid: RectI,
    /// Where the dock is (physical px); `None` until the first draw.
    dock: Option<RectI>,
    /// The same while it isn't swollen under the pointer.
    rest: Option<RectI>,
    /// A shrink is animating; the window follows when it ends.
    shrinking: bool,
    /// Where the window takes the pointer, when not all of it (see `clip`).
    clipped: Option<RectI>,
    /// Whether it makes way for windows (see `hide`).
    pub hiding: Hiding,
    /// Sliding into its edge; the window becomes a strip when it ends.
    tucking: bool,
    /// The pointer is pushing against its edge; `TIMER_EDGE` runs.
    pub edge_touched: bool,
    pub side: Side,
    /// Thickness and gap from the screen edge (DIP).
    thick: f32,
    /// How large the app icons are, as far as the thickness allows.
    icons: f32,
    gap: f32,
    /// The edge a notch dock hangs from; `None` for an island.
    hang: Option<Edge>,
    /// Along the screen's whole edge, fitted to its contents, or on its way.
    wide: Widening,
}

fn register_class() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        let Ok(instance) = GetModuleHandleW(None) else { return };
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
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

fn create_window(r: RectI) -> Result<HWND> {
    register_class();
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP,
            CLASS,
            w!("Skerrin taskbar"),
            WS_POPUP,
            r.left,
            r.top,
            r.width(),
            r.height(),
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        // Opt in to the compositor's blurred host backdrop (the glass).
        let on = BOOL(1);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_HOSTBACKDROPBRUSH,
            (&on as *const BOOL).cast(),
            size_of::<BOOL>() as u32,
        );
        Ok(hwnd)
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    if let Some(r) = super::route(hwnd, msg, wp, lp) {
        return r;
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn size_of_rect(r: RectI) -> Vector2 {
    Vector2 { x: r.width() as f32, y: r.height() as f32 }
}

/// Where `inner` starts inside `outer` (physical px).
fn offset_in(inner: RectI, outer: RectI) -> Vector2 {
    Vector2 { x: (inner.left - outer.left) as f32, y: (inner.top - outer.top) as f32 }
}

fn contains(outer: RectI, inner: RectI) -> bool {
    inner.left >= outer.left && inner.top >= outer.top && inner.right <= outer.right && inner.bottom <= outer.bottom
}

const ZERO: Vector2 = Vector2 { x: 0.0, y: 0.0 };

/// How much taller than its set size the dock always is (DIP): as tall as
/// it grows under the pointer, whose room and corners look better, so it
/// no longer shrinks back once the pointer leaves.
fn rest_swell() -> f32 {
    4.0
}

/// How much more the dock grows under the pointer (DIP), fully in.
const BUMP: f32 = 0.0;

/// The dock's bump for `lens`, in step with its effect.
fn bump(lens: &Lens) -> f32 {
    BUMP * lens.swell() / Lens::full(0.0).swell()
}

/// Whether the dock, gone down to `dock`, stays in its `window`: moving a
/// window and the glass's new place inside it reach the screen a frame
/// apart, and the dock jumped.
fn settles_in(window: RectI, dock: RectI, place: Place) -> bool {
    place == Place::Out && contains(window, dock)
}

/// The gap to the screen's edge and the corners' radius (DIP). Full width
/// (`wide` 1), the dock lies flat on the edge with square corners, like
/// Windows' own taskbar (#37).
fn flat(wide: f32, gap: f32) -> (f32, f32) {
    (gap * (1.0 - wide), DOCK_RADIUS * (1.0 - wide))
}

/// `dock` in the window's own coordinates, for the window's region: the
/// pointer beside the dock goes to what is under it.
fn region_in(dock: RectI, window: RectI) -> RectI {
    RectI { left: dock.left - window.left, top: dock.top - window.top, right: dock.right - window.left, bottom: dock.bottom - window.top }
}

impl Bar {
    /// A dock on `side` of `mon`. It shows on its first draw.
    pub fn new(dev: &RenderDevice, mon: &MonitorInfo, cfg: &TaskbarCfg, side: Side) -> Result<Bar> {
        let (thick, gap) = (cfg.height_dip(), cfg.gap_dip());
        let notch = cfg.shape == BarShape::Notch;
        let hang = notch.then(|| edge_of(side));
        let full = cfg.width == crate::config::BarWidth::Full;
        let wide = Widening::at(full);
        let (edge, _) = flat(wide.now(), gap);
let area = geometry::reserve_rect(mon.rect, mon.scale, thick + rest_swell(), 0.0, side);
let first = geometry::dock_rect(area, mon.scale, thick, edge, thick, side);
        let hwnd = create_window(first)?;
        let visual = match IslandVisual::new(dev, hwnd) {
            Ok(v) => v,
            Err(e) => {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                return Err(e);
            }
        };
        let mut visual = visual;
        visual.set_pace(cfg.speed.pace());
        visual.soften_highlight(HIGHLIGHT_SLOW);
        // From here, Drop destroys the window.
        let mut bar = Bar {
            hwnd,
            monitor: mon.clone(),
            visual,
            parts: DockParts::default(),
            hits: Vec::new(),
            hovered: None,
            lens: Lens::default(),
            zooms: HashMap::new(),
            focus_pill: FocusPill::default(),
            focus_levels: HashMap::new(),
            entrance: TaskEntrance::default(),
            exiting: Vec::new(),
            scene: None,
            area,
            appbar: None,
            rect: first,
            laid: first,
            dock: None,
            rest: None,
            shrinking: false,
            clipped: None,
            hiding: Hiding::default(),
            tucking: false,
            edge_touched: false,
            side,
            thick,
            icons: icon_scale(cfg.icon_scale(), thick),
            gap,
            hang,
            wide,
        };
        bar.place(dev)?;
        drop::accept(hwnd);
        Ok(bar)
    }

    /// Takes the dock's strip on its monitor's edge (again after a monitor
    /// change) and puts a drawn dock back in the middle of it.
    pub fn place(&mut self, dev: &RenderDevice) -> Result<()> {
        let s = self.monitor.scale;
        self.area = geometry::reserve_rect(self.monitor.rect, s, self.thick + rest_swell(), 0.0, self.side);
        // One surface big enough for any size the dock can take.
        let more = (Lens::full(0.0).swell().max(self.gap) * s).ceil();
        let (mw, mh) = if self.side.is_vertical() { (more, 0.0) } else { (0.0, more) };
        self.visual.resize_content(dev, self.area.width() as f32 + mw, self.area.height() as f32 + mh)?;
        if self.dock.is_some() {
            self.lens = Lens::default();
            let dock = self.dock_for(self.parts.len, rest_swell());
            self.rest = Some(dock);
            self.jump_to(dock)?;
        }
        Ok(())
    }

    /// Where a dock with contents `len` long goes, swollen by `swell` (DIP).
    fn dock_for(&self, len: f32, swell: f32) -> RectI {
        geometry::dock_rect(self.area, self.monitor.scale, self.thick + swell, self.edge_gap(), self.dock_len(len), self.side)
    }

    /// Between the dock and the screen's edge (DIP): none while full width.
    fn edge_gap(&self) -> f32 {
        flat(self.wide.now(), self.gap).0
    }

    fn radius_dip(&self) -> f32 {
        flat(self.wide.now(), self.gap).1
    }

    fn radius_px(&self) -> f32 {
        self.radius_dip() * self.monitor.scale
    }

    /// The notch's shoulder width at each end (DIP); 0 for an island, and
    /// for a dock lying flat across the whole edge.
    fn shoulder(&self) -> f32 {
        self.shoulder_at(self.wide.now())
    }

    fn shoulder_at(&self, wide: f32) -> f32 {
        if self.hang.is_some() { whole_px_dip(SHOULDER * (1.0 - wide), self.monitor.scale) } else { 0.0 }
    }

    fn shoulder_px(&self) -> f32 {
        (self.shoulder() * self.monitor.scale).round()
    }

    /// The dock's length (DIP) for contents `len` long: plus the shoulders.
    fn dock_len(&self, len: f32) -> f32 {
        len + 2.0 * self.shoulder()
    }

    /// Where the body (the buttons' strip) starts inside the dock (DIP).
    fn body_start(&self) -> (f32, f32) {
        if self.side.is_vertical() { (0.0, self.shoulder()) } else { (self.shoulder(), 0.0) }
    }

    /// Moves the window to the dock's place `r`: a strip along the screen's
    /// edge while the dock is tucked away, and unseen while it is gone.
    fn set_window(&mut self, r: RectI) -> Result<()> {
        let place = self.hiding.place();
        let r = if place == Place::Tucked { hide::strip_rect(r, self.monitor.rect, STRIP_PX, self.side) } else { r };
        self.rect = r;
        let show = if place == Place::Gone { SWP_HIDEWINDOW } else { SWP_SHOWWINDOW };
        unsafe { SetWindowPos(self.hwnd, Some(HWND_TOPMOST), r.left, r.top, r.width(), r.height(), SWP_NOACTIVATE | show)? };
        self.clip(None);
        Ok(())
    }

    /// Lets the window take the pointer on `dock` only (or on all of it).
    fn clip(&mut self, dock: Option<RectI>) {
        if self.clipped == dock {
            return;
        }
        self.clipped = dock;
        unsafe {
            // The window owns the region from here on.
            let region = dock.map(|d| region_in(d, self.rect)).map(|r| CreateRectRgn(r.left, r.top, r.right, r.bottom));
            if SetWindowRgn(self.hwnd, region, true) == 0 {
                log::debug("taskbar region failed");
            }
        }
    }

    /// Puts the glass on `dock` at once, the window staying where it is when
    /// it has room (see `settles_in`).
    fn settle(&mut self, dock: RectI) -> Result<()> {
        if !settles_in(self.rect, dock, self.hiding.place()) {
            return self.jump_to(dock);
        }
        self.dock = Some(dock);
        self.shrinking = false;
        let (r, sh) = (self.radius_px(), self.shoulder_px());
        self.visual.set_shape(size_of_rect(dock), offset_in(dock, self.rect), r, self.hang, sh, false)?;
        self.clip(Some(dock));
        Ok(())
    }

    /// A tucked dock's strip goes above other topmost windows again: one of
    /// them over it would take the pointer that calls the dock.
    pub fn raise_strip(&self) {
        // Never over a game that holds the screen: it would minimise (#37).
        if self.hiding.place() == Place::Tucked && !crate::monitors::game_holds_screen() {
            unsafe {
                let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
        }
    }

    /// Where the dock is when out and the pointer elsewhere (physical px);
    /// `None` until drawn.
    pub fn dock(&self) -> Option<RectI> {
        self.rest
    }

    /// Where the pointer calls a tucked dock.
    pub fn strip(&self) -> RectI {
        hide::strip_rect(self.dock.unwrap_or(self.rect), self.monitor.rect, STRIP_PX, self.side)
    }

    /// From its place to just past its edge (px).
    fn way_out(&self) -> Vector2 {
        let t = ((self.thick + self.edge_gap()) * self.monitor.scale).ceil();
        match self.side {
            Side::Left => Vector2 { x: -t, y: 0.0 },
            Side::Right => Vector2 { x: t, y: 0.0 },
            Side::Top => Vector2 { x: 0.0, y: -t },
            Side::Bottom => Vector2 { x: 0.0, y: t },
        }
    }

    /// Back to its full window, the dock itself still past the edge. Draw
    /// it, then `slide_in`.
    pub fn open_up(&mut self) -> Result<()> {
        self.tucking = false;
        self.dock.map_or(Ok(()), |d| self.jump_to(d))
    }

    pub fn slide_in(&self) -> Result<()> {
        self.visual.slide(ZERO, 1.0, false)
    }

    /// Off to where `hiding` says, coming from `was`.
    pub fn put_away(&mut self, was: Place) -> Result<()> {
        self.lens = Lens::default();
        self.wide = Widening::at(self.is_full());
        if let Some(rest) = self.rest.filter(|r| self.dock.is_some_and(|d| d != *r)) {
            self.jump_to(rest)?;
        }
        let slides = was == Place::Out && self.hiding.place() == Place::Tucked;
        self.tucking = slides;
        self.visual.slide(self.way_out(), 0.0, slides)?;
        match self.dock {
            Some(d) if !slides => self.set_window(d),
            _ => Ok(()),
        }
    }

    /// Puts the window and the glass on `dock` at once.
    fn jump_to(&mut self, dock: RectI) -> Result<()> {
        self.dock = Some(dock);
        self.shrinking = false;
        self.set_window(dock)?;
        let (r, sh) = (self.radius_px(), self.shoulder_px());
        self.visual.set_shape(size_of_rect(dock), ZERO, r, self.hang, sh, false)
    }

    /// Whether it is, or will be, along the screen's whole edge.
    pub fn is_full(&self) -> bool {
        self.wide.to == 1.0
    }

    pub fn widening(&self) -> bool {
        self.wide.running()
    }

    /// Sets out for the screen's whole edge, or back to fit its contents. A
    /// dock nobody sees is there at once.
    pub fn widen(&mut self, full: bool) {
        self.wide.turn(full);
        if self.hiding.place() != Place::Out || self.dock.is_none() {
            self.wide = Widening::at(full);
        }
        if self.widening()
            && let Err(e) = self.visual.set_highlight(None, 0.0, Rgba(0, 0, 0, 0))
        {
            log::debug(&format!("taskbar highlight failed: {e}"));
        }
    }

    /// The next frame on the way to its new width: the glass and the buttons
    /// are put there together, so neither runs ahead of the other.
    fn step_width(&mut self, dt: f32, pace: f32, animate: bool) -> AnimStep {
        if !self.widening() || self.scene.is_none() {
            return AnimStep::default();
        }
        self.wide.step(dt, pace, animate);
        let first = |b: &Bar| b.parts.tasks.first().map_or((0.0, 0.0), |r| (r.x, r.y));
        let was = first(self);
        self.lay_out_as(true);
        let now = first(self);
        // What glides or fades on the buttons goes along with them.
        let (dx, dy) = (now.0 - was.0, now.1 - was.1);
        let along = if self.side.is_vertical() { dy } else { dx };
        self.focus_pill.pos += along;
        self.focus_pill.target_pos += along;
        for e in &mut self.exiting {
            e.cell = RectF { x: e.cell.x + dx, y: e.cell.y + dy, ..e.cell };
        }
        AnimStep { changed: true, active: self.widening() }
    }

    /// Puts the glass on `dock`, a step of the way to its new width. The
    /// window has room for all of it from the first step and keeps it: moved
    /// with every frame, it would shake.
    fn glass_to(&mut self, dock: RectI) -> Result<()> {
        if !self.widening() {
            return self.settle(dock);
        }
        let (s, len) = (self.monitor.scale, self.edge_len());
        let room = geometry::dock_rect(self.area, s, self.thick + rest_swell() + self.gap, 0.0, len, self.side);
        if contains(self.rect, room) {
            self.clip(None);
        } else {
            self.set_window(room)?;
        }
        self.dock = Some(dock);
        self.shrinking = false;
        let (r, sh) = (self.radius_px(), self.shoulder_px());
        self.visual.set_shape(size_of_rect(dock), offset_in(dock, self.rect), r, self.hang, sh, false)
    }

    /// How long the screen's edge is (DIP).
    fn edge_len(&self) -> f32 {
        let px = if self.side.is_vertical() { self.area.height() } else { self.area.width() };
        px as f32 / self.monitor.scale
    }

    /// Springs the dock to `dock` (see the module notes).
    fn spring_to(&mut self, dock: RectI) -> Result<()> {
        let Some(old) = self.dock else { return self.jump_to(dock) };
        if old == dock {
            return Ok(());
        }
        self.dock = Some(dock);
        let (r, hang, sh) = (self.radius_px(), self.hang, self.shoulder_px());
        if contains(self.rect, dock) {
            self.shrinking = true;
            // Growing back inside a window kept larger: all of it again.
            self.clip(None);
            return self.visual.set_shape(size_of_rect(dock), offset_in(dock, self.rect), r, hang, sh, true);
        }
        // Growing: the glass starts where it was, inside the new window.
        self.shrinking = false;
        self.visual.set_shape(size_of_rect(old), offset_in(old, dock), r, hang, sh, false)?;
        self.set_window(dock)?;
        self.visual.set_shape(size_of_rect(dock), ZERO, r, hang, sh, true)
    }

    /// After a shrink's animation: the window follows the dock. Returns
    /// whether it moved (and so needs a redraw).
    pub fn finish_shrink(&mut self) -> Result<bool> {
        if std::mem::take(&mut self.tucking) {
            self.shrinking = false;
            return self.dock.map_or(Ok(false), |d| self.jump_to(d).map(|_| false));
        }
        if !std::mem::take(&mut self.shrinking) {
            return Ok(false);
        }
        let Some(dock) = self.dock else { return Ok(false) };
        self.settle(dock)?;
        Ok(true)
    }

    /// Only the speed changed: paints it again without laying the dock out
    /// or touching the hover highlight. The speed's width is fixed, so
    /// nothing moves; a full draw each second made the button flicker.
    pub fn set_net_rates(&mut self, dev: &RenderDevice, text: &TextCache, theme: &Theme, rates: (f64, f64)) {
        let Some(scene) = &mut self.scene else { return };
        scene.net_rates = Some(rates);
        self.repaint(dev, text, theme);
    }

    pub fn draw(&mut self, dev: &RenderDevice, text: &TextCache, theme: &Theme, scene: BarScene) {
        let hover = scene.hover;
        let prev_rect = self.rect;
        let prev_scene = self.scene.replace(scene);
        let prev_cells = std::mem::take(&mut self.parts.tasks);
        self.lay_out();
        let prev_tasks = prev_scene.map(|s| s.tasks).unwrap_or_default();
        self.sync_focus_state(prev_tasks, &prev_cells, prev_rect);
        self.repaint(dev, text, theme);
        self.show_hover(hover, theme);
    }

    /// Syncs `focus_pill`, `focus_levels`, `entrance`, and `exiting` to the newly laid-out scene.
    fn sync_focus_state(&mut self, prev_tasks: Vec<TaskCell>, prev_cells: &[RectF], prev_rect: RectI) {
        let Some(scene) = &self.scene else { return };
        let snap_initial = !self.focus_pill.initialized;
        let vertical = self.side.is_vertical();
        let active = scene
            .tasks
            .iter()
            .zip(&self.parts.tasks)
            .find(|(t, _)| t.active)
            .map(|(t, cell)| {
                let center = if vertical { cell.y + cell.h / 2.0 } else { cell.x + cell.w / 2.0 };
                (t.key.as_str(), center)
            });
        let task_keys: Vec<&str> = scene.tasks.iter().map(|t| t.key.as_str()).collect();
        let removed_keys = self.entrance.sync_at(&task_keys, Instant::now());
        sync_exiting(
            &mut self.exiting,
            &removed_keys,
            &task_keys,
            prev_tasks,
            prev_cells,
            &self.focus_levels,
            prev_rect,
            self.rect,
            self.monitor.scale,
            crate::ui::hover::animations_on(),
        );
        self.focus_pill.sync(active);
        sync_focus_levels(&mut self.focus_levels, &scene.tasks, snap_initial);
    }

    /// Advances per-icon zoom easing by `dt` seconds.
    pub fn step_zooms(&mut self, dt: f32, pace: f32, animate: bool) -> AnimStep {
        step_zoom_map(&mut self.zooms, self.hovered, self.lens.on, dt, pace, animate)
    }

    /// Advances all dock animations on this bar by `dt` seconds.
    pub fn step_animations(&mut self, dt: f32, pace: f32, animate: bool) -> AnimStep {
        let wide_step = self.step_width(dt, pace, animate);
        let lens_step = if let Some(next) = self.lens.step_dt(dt, pace, animate) {
            let changed = (next.strength - self.lens.strength).abs() > f32::EPSILON;
            self.lens = next;
            AnimStep { changed, active: !self.lens.is_settled() }
        } else {
            AnimStep::default()
        };
        let zoom_step = self.step_zooms(dt, pace, animate);
        let pill_step = self.focus_pill.step(dt, pace, animate);
        let focus_step = step_focus_levels(&mut self.focus_levels, self.focus_pill.active_key.as_deref(), dt, pace, animate);
        let enter_step = self.entrance.step(dt, pace, animate);
        let exit_step = step_exiting(&mut self.exiting, dt, pace, animate);
        lens_step.merge(zoom_step).merge(pill_step).merge(focus_step).merge(enter_step).merge(exit_step).merge(wide_step)
    }

    /// Whether any animation on this bar still needs to run.
    pub fn has_animations(&self) -> bool {
        self.widening()
            || !self.lens.is_settled()
            || self.zooms_animating()
            || !self.focus_pill.is_settled()
            || focus_levels_animating(&self.focus_levels, self.focus_pill.active_key.as_deref())
            || !self.entrance.is_settled()
            || !self.exiting.is_empty()
    }

    /// True while task `key` still has a non-zero focus enlargement level (e.g.
    /// while smoothly shrinking back to rest after losing focus).
    pub fn has_focus_level(&self, key: &str) -> bool {
        self.focus_levels.get(key).is_some_and(|&v| v > FOCUS_EPSILON)
    }

    /// The next frame of the effect under the pointer.
    pub fn draw_lens(&mut self, dev: &RenderDevice, text: &TextCache, theme: &Theme) {
        self.repaint(dev, text, theme);
    }

    pub fn zooms_animating(&self) -> bool {
        let active = self.hovered.filter(|h| matches!(h, BarHit::Start | BarHit::Search | BarHit::Task(_)));
        let active_pending = active.is_some_and(|h| self.lens.on && self.zooms.get(&h).copied().unwrap_or(0.0) < 1.0);
        let any_shrinking = self.zooms.iter().any(|(&hit, &v)| (Some(hit) != active || !self.lens.on) && v > 0.0);
        active_pending || any_shrinking
    }

    /// Puts the dock and its parts where the scene and the lens want them.
    fn lay_out(&mut self) {
        self.lay_out_as(self.widening());
    }

    /// `stepping`: on the way to another width, the last step included.
    fn lay_out_as(&mut self, stepping: bool) {
        let Some(scene) = &self.scene else { return };
        let s = self.monitor.scale;
        let vertical = self.side.is_vertical();
        let (edge, wide) = (self.edge_len(), self.wide.now());
        // How many apps fit goes by where it is heading.
        let span = edge - 2.0 * self.shoulder_at(self.wide.to);
        let contents = Contents {
            no_start: !scene.start,
            tasks: scene.tasks.len(),
            tray: scene.tray.len(),
            chevron: scene.chevron.is_some(),
            search: scene.search,
            mic: scene.mic.is_some(),
            lang: scene.lang.is_some(),
            net: scene.net.is_some(),
            net_speed: scene.net_rates.is_some(),
            sound: scene.sound.is_some(),
            quick: scene.quick,
            battery: scene.battery.is_some(),
            // Only at full width: the island shows the time until a window
            // is maximised and it makes way.
            clock: scene.clock.is_some() && (self.is_full() || wide > 0.0),
            desktop: scene.desktop,
        };
        let swell = rest_swell();
        let lay = |span, contents| layout_dock(self.thick + swell, span, vertical, contents, BUTTON_W * self.icons);
        let parts = lay(span, contents);
        let parts = if !contents.clock && wide == 0.0 {
            parts
        } else {
            // The clock grows in on the way. As many apps in both, or they
            // couldn't go from one to the other.
            let fit = if contents.clock {
                lay(span - clock_len(vertical), Contents { clock: false, ..contents }).with_clock_to_come(vertical)
            } else {
                parts.clone()
            };
            fit.towards(&stretch(&parts, edge, vertical), wide)
        };
        let dock = self.dock_for(parts.len, swell);
        let rest = self.dock_for(parts.len, rest_swell());
        self.rest = Some(rest);
        let swollen = !self.lens.at_rest() || self.dock.is_some_and(|d| across(d, vertical) != across(rest, vertical));
        let res = if stepping {
            self.glass_to(dock)
        } else if swollen { self.swell_to(dock, parts.len) } else { self.spring_to(dock) };
        if let Err(e) = res {
            log::debug(&format!("taskbar resize failed: {e}"));
        }
        // Into window coordinates: the window can be larger than the dock.
        let at = offset_in(dock, self.rect);
        self.laid = self.rect;
        let (dx, dy) = self.body_start();
        self.parts = parts.moved(at.x / s + dx, at.y / s + dy);
        self.hits = hits_of(&self.parts);
    }

    /// Puts the dock on `dock` at once, in a window with room for all it
    /// may still swell; back to its own size once it has gone down.
    fn swell_to(&mut self, dock: RectI, len: f32) -> Result<()> {
        if self.lens.at_rest() {
            return self.settle(dock);
        }
        let window = self.dock_for(len, rest_swell() + BUMP);
        self.dock = Some(dock);
        self.shrinking = false;
        if !contains(self.rect, window) {
            self.set_window(window)?;
        } else {
            self.clip((self.rect != window).then_some(window));
        }
        let (r, sh) = (self.radius_px(), self.shoulder_px());
        self.visual.set_shape(size_of_rect(dock), offset_in(dock, self.rect), r, self.hang, sh, false)
    }

    /// Paints the last scene again, where everything already is.
    pub fn repaint(&self, dev: &RenderDevice, text: &TextCache, theme: &Theme) {
        let (Some(scene), Some(dock)) = (&self.scene, self.dock) else { return };
        let s = self.monitor.scale;
        let at = offset_in(dock, self.rect);
        let (dx, dy) = self.body_start();
        let body = RectF {
            x: at.x / s + dx,
            y: at.y / s + dy,
            w: dock.width() as f32 / s - 2.0 * dx,
            h: dock.height() as f32 / s - 2.0 * dy,
        };
        let look = Look {
            zooms: &self.zooms,
            focus_pill: &self.focus_pill,
            focus_levels: &self.focus_levels,
            entrance: &self.entrance,
            exiting: &self.exiting,
            theme,
            side: self.side,
            lens: self.lens,
            hair: 1.0 / s,
            icons: self.icons,
            radius: self.radius_dip(),
        };
        let res = draw_on(self.visual.content_surface(), &dev.dwrite, text, theme, s, |p| paint(p, &self.parts, body, scene, &look));
        if let Err(e) = res {
            log::debug(&format!("taskbar draw failed: {e}"));
        }
    }

    /// Glides the glass highlight to the part under the pointer (or fades it).
    pub fn show_hover(&mut self, part: Option<BarHit>, theme: &Theme) {
        self.hovered = part;
        // Under way to another width there is nothing to light: it comes after.
        let part = part.filter(|_| !self.widening());
        let s = self.monitor.scale;
        // Its place and size as the button's own background would have them,
        // straight away as large as the icon is growing to.
        let shape = part.and_then(|hv| self.hits.iter().find(|(_, h)| *h == hv)).map(|(cell, hit)| {
            let front = match hit {
                BarHit::Task(i) => self.scene.as_ref().and_then(|s| s.tasks.get(*i)).is_some_and(|t| t.active),
                _ => false,
            };
            let on = |b: bool| f32::from(u8::from(b));
            let zoom = layered_zoom(self.icons, on(self.lens.on), on(front));
            hover_shape(*cell, *hit, self.side, self.thick, zoom)
        });
        let radius = shape.map_or(HIGHLIGHT_RADIUS, |(_, r)| r);
        let cell = shape.map(|(r, _)| RectF { x: r.x * s, y: r.y * s, w: r.w * s, h: r.h * s });
        let c = Rgba(theme.text.0, theme.text.1, theme.text.2, HOVER_ALPHA);
        if let Err(e) = self.visual.set_highlight(cell, radius * s, c) {
            log::debug(&format!("taskbar hover failed: {e}"));
        }
    }

    /// What is under a client point (physical px).
    pub fn hit(&self, x_px: i32, y_px: i32) -> Option<BarHit> {
        let s = self.monitor.scale;
        hit_at(&self.hits, x_px as f32 / s, y_px as f32 / s)
    }

    /// Where the dock is on screen: its window can be longer.
    pub fn on_screen(&self) -> RectI {
        self.dock.filter(|_| self.hiding.place() == Place::Out).unwrap_or(self.rect)
    }

    /// The icon of the app `key`, the large one where there is one.
    pub fn icon_of(&self, key: &str) -> Option<ID2D1Bitmap1> {
        let t = self.scene.as_ref()?.tasks.iter().find(|t| t.key == key)?;
        t.large.clone().or(t.icon.clone())
    }

    /// Where a part is on screen (physical px).
    pub fn part_on_screen(&self, part: BarHit) -> Option<RectI> {
        let (r, _) = self.hits.iter().find(|(_, h)| *h == part)?;
        Some(cell_on_screen(self.laid, *r, self.monitor.scale))
    }

    /// How many apps have a button; the rest are under "more".
    pub fn shown_tasks(&self) -> usize {
        self.parts.tasks.len()
    }
}

/// The "^" arrow: pointing into the screen, back toward the dock while
/// its flyout is open.
pub fn chevron_glyph(side: Side, open: bool) -> char {
    const UP: char = '\u{E96D}';
    const DOWN: char = '\u{E96E}';
    const LEFT: char = '\u{E96F}';
    const RIGHT: char = '\u{E970}';
    let (into, back) = match side {
        Side::Bottom => (UP, DOWN),
        Side::Top => (DOWN, UP),
        Side::Left => (RIGHT, LEFT),
        Side::Right => (LEFT, RIGHT),
    };
    if open { back } else { into }
}

/// How thick `r` is, across a dock's length (px).
fn across(r: RectI, vertical: bool) -> i32 {
    if vertical { r.width() } else { r.height() }
}

/// A `size` square in the middle of `cell`.
pub fn centred(cell: RectF, size: f32) -> RectF {
    RectF { x: cell.x + (cell.w - size) / 2.0, y: cell.y + (cell.h - size) / 2.0, w: size, h: size }
}

/// The notch edge for a dock on `side`.
fn edge_of(side: Side) -> Edge {
    match side {
        Side::Bottom => Edge::Bottom,
        Side::Top => Edge::Top,
        Side::Left => Edge::Left,
        Side::Right => Edge::Right,
    }
}

/// A cell (window DIPs) on screen (physical px), from the window's corner.
fn cell_on_screen(window: RectI, cell: RectF, scale: f32) -> RectI {
    let px = |v: f32| (v * scale).round() as i32;
    RectI {
        left: window.left + px(cell.x),
        top: window.top + px(cell.y),
        right: window.left + px(cell.x + cell.w),
        bottom: window.top + px(cell.y + cell.h),
    }
}

impl Drop for Bar {
    fn drop(&mut self) {
        if self.appbar.take().is_some() {
            super::appbar::remove(self.hwnd);
        }
        drop::refuse(self.hwnd);
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// The "Show desktop" strip with the dock's end after it: the pointer pushed
/// into the corner is on it (#108).
fn to_the_end(strip: RectF) -> RectF {
    if strip.w > strip.h { RectF { h: strip.h + DOCK_PAD, ..strip } } else { RectF { w: strip.w + DOCK_PAD, ..strip } }
}

/// Every clickable part, in DIPs.
fn hits_of(p: &DockParts) -> Vec<(RectF, BarHit)> {
    let mut v: Vec<(RectF, BarHit)> = has_room(p.start).then_some((p.start, BarHit::Start)).into_iter().collect();
    v.extend(p.search.map(|r| (r, BarHit::Search)));
    v.extend(p.tasks.iter().enumerate().map(|(i, r)| (*r, BarHit::Task(i))));
    v.extend(p.more.map(|r| (r, BarHit::More)));
    v.extend(p.chevron.map(|r| (r, BarHit::Chevron)));
    v.extend(p.tray.iter().enumerate().map(|(i, r)| (*r, BarHit::Tray(i))));
    v.extend(p.mic.map(|r| (r, BarHit::Mic)));
    v.extend(p.net.map(|r| (r, BarHit::Net)));
    v.extend(p.sound.map(|r| (r, BarHit::Sound)));
    v.extend(p.quick.map(|r| (r, BarHit::Quick)));
    v.extend(p.lang.map(|r| (r, BarHit::Lang)));
    v.extend(p.battery.map(|r| (r, BarHit::Battery)));
    v.extend(p.clock.map(|r| (r, BarHit::Clock)));
    v.extend(p.desktop.map(|r| (to_the_end(r), BarHit::Desktop)));
    v
}

/// Whether a part takes any room (Start can be switched off).
fn has_room(r: RectF) -> bool {
    r.w > 0.0 && r.h > 0.0
}

fn hit_at(hits: &[(RectF, BarHit)], x: f32, y: f32) -> Option<BarHit> {
    hits.iter().find(|(r, _)| x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h).map(|(_, h)| *h)
}

/// The lit rim's line, `inset` inside the glass: round one corner, along the
/// side facing the middle of the screen, and round the other.
fn rim_path(body: RectF, radius: f32, inset: f32, side: Side) -> Vec<Vector2> {
    const ARC_STEPS: usize = 16;
    let len = if side.is_vertical() { body.h } else { body.w };
    let r = radius - inset;
    // One corner: from deep inside up to the lit side.
    let corner = |i: usize| {
        let t = FRAC_PI_2 * i as f32 / ARC_STEPS as f32;
        (radius - r * t.sin(), radius - r * t.cos())
    };
    let start = (0..=ARC_STEPS).map(corner);
    let end = (0..=ARC_STEPS).rev().map(corner).map(|(d, a)| (d, len - a));
    start.chain(end).map(|(d, a)| rim_point(body, d, a, side)).collect()
}

/// The point `depth` below the lit side and `along` it.
fn rim_point(body: RectF, depth: f32, along: f32, side: Side) -> Vector2 {
    match side {
        Side::Left => Vector2 { x: body.x + body.w - depth, y: body.y + along },
        Side::Right => Vector2 { x: body.x + depth, y: body.y + along },
        Side::Top => Vector2 { x: body.x + along, y: body.y + body.h - depth },
        Side::Bottom => Vector2 { x: body.x + along, y: body.y + depth },
    }
}

/// How the dock is drawn; `hair` is one physical pixel (DIP).
struct Look<'a> {
    zooms: &'a HashMap<BarHit, f32>,
    focus_pill: &'a FocusPill,
    focus_levels: &'a HashMap<String, f32>,
    entrance: &'a TaskEntrance,
    exiting: &'a [ExitingTask],
    theme: &'a Theme,
    side: Side,
    lens: Lens,
    hair: f32,
    /// The icon size chosen (see `icon_scale`).
    icons: f32,
    /// Its corners (DIP): square while it lies flat.
    radius: f32,
}

/// Smoothly layers persistent focused-icon enlargement with independent hover
/// zoom, keeping the combined multiplier within `icons * (1.0 + GROWTH)`.
fn layered_zoom(icons: f32, hover_t: f32, focus_t: f32) -> f32 {
    let ease = |t: f32| {
        let t = t.clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    let hover = ease(hover_t);
    let focus = ease(focus_t);
    let focus_extra = FOCUS_GROWTH * focus;
    let extra = (focus_extra + (GROWTH - focus_extra) * hover).min(GROWTH);
    icons * (1.0 + extra)
}

impl Look<'_> {
    fn zoom_hit(&self, hit: BarHit) -> f32 {
        let t = self.zooms.get(&hit).copied().unwrap_or(0.0);
        layered_zoom(self.icons, t, 0.0)
    }

    fn task_zoom(&self, hit: BarHit, focus_t: f32) -> f32 {
        let hover_t = self.zooms.get(&hit).copied().unwrap_or(0.0);
        layered_zoom(self.icons, hover_t, focus_t)
    }

    fn focus_level(&self, key: &str, active: bool) -> f32 {
        if !self.focus_pill.initialized {
            return if active { 1.0 } else { 0.0 };
        }
        self.focus_levels.get(key).copied().unwrap_or(0.0)
    }

    fn enter_level(&self, key: &str) -> f32 {
        self.entrance.level(key)
    }
}
fn tray_pill_rect(parts: &DockParts, side: Side) -> Option<RectF> {
    let mut iter = parts
        .chevron
        .into_iter()
        .chain(parts.tray.iter().copied())
        .chain(parts.mic)
        .chain(parts.lang)
        .chain(parts.net)
        .chain(parts.sound)
        .chain(parts.quick)
        .chain(parts.battery)
        .chain(parts.clock);
    let first = iter.next()?;
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (first.x, first.y, first.x + first.w, first.y + first.h);
    for r in iter {
        min_x = min_x.min(r.x);
        min_y = min_y.min(r.y);
        max_x = max_x.max(r.x + r.w);
        max_y = max_y.max(r.y + r.h);
    }
    let pad = HIGHLIGHT_EDGE;
    if side.is_vertical() {
        Some(RectF { x: min_x + pad, y: min_y - PLATE_END, w: (max_x - min_x - 2.0 * pad).max(0.0), h: max_y - min_y + 2.0 * PLATE_END })
    } else {
        Some(RectF { x: min_x - PLATE_END, y: min_y + pad, w: max_x - min_x + 2.0 * PLATE_END, h: (max_y - min_y - 2.0 * pad).max(0.0) })
    }
}

fn paint(p: &mut Painter, parts: &DockParts, body: RectF, scene: &BarScene, look: &Look) {
    let (theme, side, hair) = (look.theme, look.side, look.hair);

    // Neutralize muddy wallpaper bleed-through on dark themes while keeping the blur.
    if theme.text.0 > 0x80 {
        p.round_rect(body, look.radius, Rgba(0x0A, 0x0C, 0x12, 0x48));
    }
    let (lit, dark) = (rim_point(body, 0.0, 0.0, side), rim_point(body, look.radius, 0.0, side));
    p.fading_stroke(&rim_path(body, look.radius, hair / 2.0, side), hair, RIM, lit, dark);
    if look.radius > 0.0 {
        // Both fade as it goes flat.
        let up = look.radius / DOCK_RADIUS;
        p.sheen(body, look.radius, Rgba(0xFF, 0xFF, 0xFF, 0xFF), scale_alpha(18, up));
        p.round_rect_stroke(body, look.radius, hair, Rgba(0xFF, 0xFF, 0xFF, scale_alpha(0x2A, up)));
    }

    if has_room(parts.start) {
        windows_logo(p, parts.start, logo_colours(scene.start_logo, scene.accent), look.zoom_hit(BarHit::Start));
    }
    if let Some(cell) = parts.search {
        p.icon(GLYPH_SEARCH, cell, SEARCH_ICON * look.zoom_hit(BarHit::Search), theme.text);
    }
    for (idx, (cell, t)) in parts.tasks.iter().zip(&scene.tasks).enumerate() {
        task(p, *cell, t, scene.accent, look, BarHit::Task(idx));
    }
    for e in look.exiting {
        paint_exiting_task(p, e, scene.accent, look);
    }
    if let Some(ref_cell) = parts.tasks.first().copied()
        && look.focus_pill.initialized
        && look.focus_pill.alpha > FOCUS_EPSILON
    {
        let pill = gliding_pill_rect(ref_cell, side, look.focus_pill.pos, look.focus_pill.len, look.icons);
        let mut color = lerp_rgba(theme.subtext, scene.accent, look.focus_pill.alpha);
        color.3 = (f32::from(color.3) * look.focus_pill.alpha.clamp(0.0, 1.0)).round().clamp(0.0, 255.0) as u8;
        if color.3 > 0 {
            p.round_rect(pill, PILL_THICK / 2.0, color);
        }
    }
    if let Some(more) = parts.more {
        p.icon(GLYPH_MORE, more, ICON * 0.75 * look.icons, theme.text);
    }

    let faint = Rgba(theme.text.0, theme.text.1, theme.text.2, 0x28);
    let d = parts.divider;
    let line = if side.is_vertical() {
        RectF { x: d.x + d.w * 0.3, y: d.y + d.h / 2.0, w: d.w * 0.4, h: 1.0 }
    } else {
        RectF { x: d.x + d.w / 2.0, y: d.y + d.h * 0.3, w: 1.0, h: d.h * 0.4 }
    };
    if d.w > 0.0 && d.h > 0.0 {
        p.round_rect(line, 0.5, faint);
    }
    if let Some(pill) = tray_pill_rect(parts, side) {
        let r = (HIGHLIGHT_RADIUS + 2.0).min(pill.w.min(pill.h) * 0.5);
        p.round_rect(pill, r, Rgba(theme.text.0, theme.text.1, theme.text.2, 0x0E));
        p.round_rect_stroke(pill, r, hair, Rgba(0xFF, 0xFF, 0xFF, 0x16));
    }
    if let (Some(cell), Some(open)) = (parts.chevron, scene.chevron) {
        p.icon(chevron_glyph(side, open), cell, CHEVRON, theme.text);
    }
    for (cell, bmp) in parts.tray.iter().zip(&scene.tray) {
        if let Some(bmp) = bmp {
            p.crisp_image(bmp, centred(*cell, TRAY_ICON));
        }
    }
    if let (Some(cell), Some(m)) = (parts.mic, scene.mic) {
        let (glyph, color) = mic_look(m, scene.accent, theme);
        p.icon(glyph, cell, MIC_ICON, color);
    }
    if let (Some(cell), Some(l)) = (parts.lang, &scene.lang) {
        language(p, cell, theme, l, side.is_vertical());
    }
    if let Some(cell) = parts.net {
        let icon = scene.net.map(|n| net_look(n, theme));
        match (icon, scene.net_rates) {
            (_, Some(rates)) => net_speed(p, cell, icon, rates, theme, side.is_vertical()),
            (Some((glyph, color)), None) => p.icon(glyph, cell, MIC_ICON, color),
            (None, None) => {}
        }
    }
    if let (Some(cell), Some(s)) = (parts.sound, scene.sound) {
        p.icon(s.glyph(), cell, MIC_ICON, theme.text);
    }
    if let Some(cell) = parts.quick.filter(|_| scene.quick) {
        p.icon(GLYPH_QUICK, cell, MIC_ICON, theme.text);
    }
    if let (Some(cell), Some(level)) = (parts.battery, scene.battery) {
        battery_cell(p, cell, level, theme, side.is_vertical());
    }
    if let (Some(cell), Some(now)) = (parts.clock, &scene.clock) {
        clock(p, cell, theme, now, side.is_vertical());
    }
    if let Some(cell) = parts.desktop.filter(|_| scene.desktop_line) {
        p.round_rect(desktop_mark(cell, side), 1.0, faint);
    }
}

/// The "Show desktop" strip's short line across the dock, like the divider.
fn desktop_mark(cell: RectF, side: Side) -> RectF {
    const W: f32 = 2.0;
    if side.is_vertical() {
        RectF { x: cell.x + cell.w * 0.35, y: cell.y + (cell.h - W) / 2.0, w: cell.w * 0.3, h: W }
    } else {
        RectF { x: cell.x + (cell.w - W) / 2.0, y: cell.y + cell.h * 0.35, w: W, h: cell.h * 0.3 }
    }
}

/// One app's button: its background when in front or flashing, its icon
/// (or a plain app glyph), and the running pill.
fn task(p: &mut Painter, cell: RectF, t: &TaskCell, accent: Rgba, look: &Look, hit: BarHit) {
    let (theme, side) = (look.theme, look.side);
    let focus_t = look.focus_level(&t.key, t.active);
    let zoom = look.task_zoom(hit, focus_t);
    let enter_t = look.enter_level(&t.key);
    let (opacity, enter_scale, draw_cell) = if enter_t < 1.0 - f32::EPSILON {
        let ease = ease_out_cubic(enter_t);
        let opacity = ease_out_cubic((enter_t * 1.15).min(1.0));
        let scale = ENTER_SCALE_MIN + (1.0 - ENTER_SCALE_MIN) * ease;
        let offset = ENTER_OFFSET_DIP * (1.0 - ease);
        (opacity, scale, shift_towards_edge(cell, side, offset))
    } else {
        (1.0, 1.0, cell)
    };
    let draw_zoom = zoom * enter_scale;
    if t.flashing {
        let hr = highlight_rect(draw_cell, side, draw_zoom);
        let r = HIGHLIGHT_RADIUS * draw_zoom;
        p.round_rect(hr, r, Rgba(accent.0, accent.1, accent.2, scale_alpha(FLASH_ALPHA, opacity)));
    } else if focus_t > FOCUS_EPSILON {
        let hr = highlight_rect(draw_cell, side, draw_zoom);
        let r = HIGHLIGHT_RADIUS * draw_zoom;
        let bg_alpha = scale_alpha(ACTIVE_ALPHA, focus_t * opacity);
        let sheen_alpha = scale_alpha(20, focus_t * opacity);
        let stroke_alpha = scale_alpha(0x22, focus_t * opacity);
        p.round_rect(hr, r, Rgba(theme.text.0, theme.text.1, theme.text.2, bg_alpha));
        p.sheen(hr, r, Rgba(0xFF, 0xFF, 0xFF, 0xFF), sheen_alpha);
        p.round_rect_stroke(hr, r, look.hair, Rgba(0xFF, 0xFF, 0xFF, stroke_alpha));
    }
    let icon = centred(draw_cell, ICON * draw_zoom);
    match (&t.icon, &t.large) {
        (_, Some(large)) => p.scaled_image_alpha(large, icon, opacity),
        (Some(bmp), None) => p.scaled_image_alpha(bmp, icon, opacity),
        (None, None) => {
            let glyph_col = Rgba(theme.subtext.0, theme.subtext.1, theme.subtext.2, scale_alpha(theme.subtext.3, opacity));
            p.icon(GLYPH_APP, icon, ICON * 0.8 * draw_zoom, glyph_col);
        }
    }
    if let Some(n) = &t.badge {
        let text_a = scale_alpha(0xFF, opacity);
        let bg_a = scale_alpha(BADGE_COLOR.3, opacity);
        let st = TextStyle { size: BADGE_TEXT, weight: 700, color: Rgba(0xFF, 0xFF, 0xFF, text_a), align: Align::Center, ..TextStyle::default() };
        let r = badge_rect(icon, p.text_width(n, &st));
        p.round_rect(r, BADGE_H / 2.0, Rgba(BADGE_COLOR.0, BADGE_COLOR.1, BADGE_COLOR.2, bg_a));
        p.text(n, r, &st);
    }
    if t.running {
        if !look.focus_pill.initialized {
            let c = if t.active { accent } else { theme.subtext };
            let c = Rgba(c.0, c.1, c.2, scale_alpha(c.3, opacity));
            let pill = pill_rect(draw_cell, side, t.active, draw_zoom);
            p.round_rect(pill, PILL_THICK / 2.0, c);
        } else {
            let rest_alpha = scale_alpha(theme.subtext.3, (1.0 - focus_t).clamp(0.0, 1.0) * opacity);
            if rest_alpha > 0 {
                let c = Rgba(theme.subtext.0, theme.subtext.1, theme.subtext.2, rest_alpha);
                let pill = pill_rect(draw_cell, side, false, draw_zoom);
                p.round_rect(pill, PILL_THICK / 2.0, c);
            }
        }
    }
}

/// Renders a recently removed task animating out toward the dock edge (mirror of entrance).
fn paint_exiting_task(p: &mut Painter, e: &ExitingTask, accent: Rgba, look: &Look) {
    let (theme, side) = (look.theme, look.side);
    let ease = ease_out_cubic(e.progress);
    let opacity = (1.0 - ease).clamp(0.0, 1.0);
    if opacity <= f32::EPSILON {
        return;
    }
    let scale = 1.0 - (1.0 - EXIT_SCALE_MIN) * ease;
    let offset = EXIT_OFFSET_DIP * ease;
    let draw_cell = shift_towards_edge(e.cell, side, offset);
    let draw_zoom = look.icons * scale;
    let t = &e.task;
    if t.flashing {
        let hr = highlight_rect(draw_cell, side, draw_zoom);
        let r = HIGHLIGHT_RADIUS * draw_zoom;
        p.round_rect(hr, r, Rgba(accent.0, accent.1, accent.2, scale_alpha(FLASH_ALPHA, opacity)));
    } else if e.focus_t > FOCUS_EPSILON {
        let hr = highlight_rect(draw_cell, side, draw_zoom);
        let r = HIGHLIGHT_RADIUS * draw_zoom;
        let bg_alpha = scale_alpha(ACTIVE_ALPHA, e.focus_t * opacity);
        let sheen_alpha = scale_alpha(20, e.focus_t * opacity);
        let stroke_alpha = scale_alpha(0x22, e.focus_t * opacity);
        p.round_rect(hr, r, Rgba(theme.text.0, theme.text.1, theme.text.2, bg_alpha));
        p.sheen(hr, r, Rgba(0xFF, 0xFF, 0xFF, 0xFF), sheen_alpha);
        p.round_rect_stroke(hr, r, look.hair, Rgba(0xFF, 0xFF, 0xFF, stroke_alpha));
    }
    let icon = centred(draw_cell, ICON * draw_zoom);
    match (&t.icon, &t.large) {
        (_, Some(large)) => p.scaled_image_alpha(large, icon, opacity),
        (Some(bmp), None) => p.scaled_image_alpha(bmp, icon, opacity),
        (None, None) => {
            let glyph_col = Rgba(theme.subtext.0, theme.subtext.1, theme.subtext.2, scale_alpha(theme.subtext.3, opacity));
            p.icon(GLYPH_APP, icon, ICON * 0.8 * draw_zoom, glyph_col);
        }
    }
    if let Some(n) = &t.badge {
        let text_a = scale_alpha(0xFF, opacity);
        let bg_a = scale_alpha(BADGE_COLOR.3, opacity);
        let st = TextStyle { size: BADGE_TEXT, weight: 700, color: Rgba(0xFF, 0xFF, 0xFF, text_a), align: Align::Center, ..TextStyle::default() };
        let r = badge_rect(icon, p.text_width(n, &st));
        p.round_rect(r, BADGE_H / 2.0, Rgba(BADGE_COLOR.0, BADGE_COLOR.1, BADGE_COLOR.2, bg_a));
        p.text(n, r, &st);
    }
    if t.running {
        let rest_alpha = scale_alpha(theme.subtext.3, opacity);
        if rest_alpha > 0 {
            let c = Rgba(theme.subtext.0, theme.subtext.1, theme.subtext.2, rest_alpha);
            let pill = pill_rect(draw_cell, side, false, draw_zoom);
            p.round_rect(pill, PILL_THICK / 2.0, c);
        }
    }
}

/// A badge with text `w` wide, on the top right corner of `icon`.
fn badge_rect(icon: RectF, w: f32) -> RectF {
    let w = (w + 6.0).max(BADGE_H);
    RectF { x: icon.x + icon.w + BADGE_OVER - w, y: icon.y - BADGE_OVER, w, h: BADGE_H }
}

/// The highlight of the part `hit` in `cell`, and its corners' radius (DIP),
/// on a dock `thick` thick; `zoom` is how large an app's icon gets. In the
/// cell's own place: the dock doesn't start at its window's corner.
fn hover_shape(cell: RectF, hit: BarHit, side: Side, thick: f32, zoom: f32) -> (RectF, f32) {
    let (along, across) = if side.is_vertical() { (cell.h, cell.w) } else { (cell.w, cell.h) };
    let two_lines = || wide_highlight(cell, side, two_line_across(thick, across));
    let r = match hit {
        BarHit::Start | BarHit::Search | BarHit::Task(_) => return (highlight_rect(cell, side, zoom), HIGHLIGHT_RADIUS * zoom),
        BarHit::Battery if !side.is_vertical() => wide_highlight(cell, side, HIGHLIGHT),
        BarHit::Clock | BarHit::Lang => two_lines(),
        // With its speed beside it, it is as wide as the clock.
        BarHit::Net if along > TRAY_W + 0.5 => two_lines(),
        BarHit::Battery | BarHit::Desktop => wide_highlight(cell, side, thick - 2.0 * WIDE_INSET),
        _ => highlight_rect(cell, side, 1.0),
    };
    (r, HIGHLIGHT_RADIUS)
}

/// The square behind an icon (hovered, or its app in front): centred on it,
/// with room for the running pill beside it. It grows with its icon.
fn highlight_rect(cell: RectF, side: Side, zoom: f32) -> RectF {
    let (across, along) = if side.is_vertical() { (cell.w, cell.h) } else { (cell.h, cell.w) };
    let size = HIGHLIGHT.min(along - HIGHLIGHT_APART) * zoom;
    centred(cell, size.min(across - 2.0 * HIGHLIGHT_EDGE))
}

/// The highlight of a part that is longer than its neighbours: nearly the
/// cell's whole length, but only `thick` across, however much the dock swells.
fn wide_highlight(cell: RectF, side: Side, thick: f32) -> RectF {
    if side.is_vertical() {
        RectF { x: cell.x + (cell.w - thick) / 2.0, y: cell.y + WIDE_INSET, w: thick, h: cell.h - 2.0 * WIDE_INSET }
    } else {
        RectF { x: cell.x + WIDE_INSET, y: cell.y + (cell.h - thick) / 2.0, w: cell.w - 2.0 * WIDE_INSET, h: thick }
    }
}

/// How thick the highlight of a two-line part (clock, language) is on a
/// dock `thick` DIP thick with `room` across: never shorter than its text.
fn two_line_across(thick: f32, room: f32) -> f32 {
    (thick - 2.0 * WIDE_INSET).max(2.0 * LINE_H + 2.0).min(room)
}

/// The battery's icon and the start of its percentage, centred together.
fn battery_spots(cell: RectF, text_w: f32) -> (RectF, f32) {
    let x = cell.x + (cell.w - BATTERY_ICON - BATTERY_GAP - text_w) / 2.0;
    (RectF { x, w: BATTERY_ICON, ..cell }, x + BATTERY_ICON + BATTERY_GAP)
}

/// The network icon (if it shows) and the start of its speed, centred
/// together.
fn speed_spots(cell: RectF, icon: bool, text_w: f32) -> (RectF, f32) {
    let icon_w = if icon { MIC_ICON + SPEED_GAP } else { 0.0 };
    let x = cell.x + (cell.w - icon_w - text_w) / 2.0;
    (RectF { x, w: MIC_ICON, ..cell }, x + icon_w)
}

/// The icon size chosen, made smaller where the dock is too thin for it:
/// the grown icon keeps a little space inside its highlight.
fn icon_scale(chosen: f32, thick: f32) -> f32 {
    let room = (thick - 2.0 * HIGHLIGHT_EDGE - ICON_ROOM) / ICON;
    chosen.min(room).max(1.0)
}

/// The running pill: centred along the cell, midway between the screen-edge
/// side and the highlight; longer for the app in front.
fn pill_rect(cell: RectF, side: Side, active: bool, zoom: f32) -> RectF {
    let len = if active { PILL_ACTIVE } else { PILL_RUNNING };
    let center = if side.is_vertical() { cell.y + cell.h / 2.0 } else { cell.x + cell.w / 2.0 };
    gliding_pill_rect(cell, side, center, len, zoom)
}

/// Shared gliding focus indicator pill positioned at `center` along the dock
/// axis with length `len`, aligned to `ref_cell`'s cross-axis edge.
fn gliding_pill_rect(ref_cell: RectF, side: Side, center: f32, len: f32, zoom: f32) -> RectF {
    let across = if side.is_vertical() { ref_cell.w } else { ref_cell.h };
    let inset = ((across - highlight_rect(ref_cell, side, zoom).w) / 2.0 - PILL_THICK) / 2.0;
    if side.is_vertical() {
        let x = if side == Side::Left { ref_cell.x + inset } else { ref_cell.x + ref_cell.w - inset - PILL_THICK };
        RectF { x, y: center - len / 2.0, w: PILL_THICK, h: len }
    } else {
        let y = if side == Side::Top { ref_cell.y + inset } else { ref_cell.y + ref_cell.h - inset - PILL_THICK };
        RectF { x: center - len / 2.0, y, w: len, h: PILL_THICK }
    }
}

/// The Start squares' colours: top left, top right, bottom left, bottom right.
fn logo_colours(logo: StartLogo, accent: Rgba) -> [Rgba; 4] {
    match logo {
        StartLogo::Accent => [accent; 4],
        // Windows' blue, light at the top left and deepest at the bottom right.
        StartLogo::Windows => [Rgba(0x4C, 0xC2, 0xFF, 0xFF), Rgba(0x2B, 0xA4, 0xF5, 0xFF), Rgba(0x1A, 0x92, 0xEC, 0xFF), Rgba(0x00, 0x78, 0xD4, 0xFF)],
    }
}

/// Four squares, centred in the Start cell.
fn windows_logo(p: &mut Painter, cell: RectF, colours: [Rgba; 4], zoom: f32) {
    let size = LOGO * zoom;
    let sq = (size - LOGO_GAP) / 2.0;
    let x0 = cell.x + (cell.w - size) / 2.0;
    let y0 = cell.y + (cell.h - size) / 2.0;
    for ((dx, dy), c) in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)].into_iter().zip(colours) {
        let r = RectF { x: x0 + dx * (sq + LOGO_GAP), y: y0 + dy * (sq + LOGO_GAP), w: sq, h: sq };
        p.round_rect(r, 2.0, c);
    }
}

/// Wi-Fi by its bars, a cable when wired, a faint Wi-Fi when offline.
fn net_look(n: Net, theme: &Theme) -> (char, Rgba) {
    match n {
        Net::Wifi(Some(0 | 1)) => (GLYPH_WIFI_1, theme.text),
        Net::Wifi(Some(2)) => (GLYPH_WIFI_2, theme.text),
        Net::Wifi(Some(3)) => (GLYPH_WIFI_3, theme.text),
        Net::Wifi(_) => (GLYPH_WIFI, theme.text),
        Net::Wired => (GLYPH_WIRED, theme.text),
        Net::Offline => (GLYPH_WIFI, theme.subtext),
    }
}

/// Red while muted, the accent while an app listens.
fn mic_look(m: Mic, accent: Rgba, theme: &Theme) -> (char, Rgba) {
    match m {
        Mic { muted: true, .. } => (GLYPH_MIC_OFF, MUTED),
        Mic { in_use: true, .. } => (GLYPH_MIC, accent),
        _ => (GLYPH_MIC, theme.text),
    }
}

/// The battery and its percentage: side by side,
/// or the icon over the percentage on a narrow dock.
fn battery_cell(p: &mut Painter, cell: RectF, (pct, charging): (u8, bool), theme: &Theme, narrow: bool) {
    let label = format!("{pct}%");
    let mid = cell.y + cell.h / 2.0;
    if narrow {
        let st = TextStyle { size: TEXT_SIZE, color: theme.text, align: Align::Center, ..TextStyle::default() };
        battery::draw(p, RectF { y: mid - LINE_H, h: LINE_H, ..cell }, pct, charging);
        p.text(&label, RectF { y: mid, h: LINE_H, ..cell }, &st);
    } else {
        let st = TextStyle { size: TEXT_SIZE, color: theme.text, align: Align::Left, ..TextStyle::default() };
        let (icon, x) = battery_spots(cell, p.text_width(&label, &st));
        battery::draw(p, icon, pct, charging);
        p.text(&label, RectF { x, y: mid - LINE_H / 2.0, w: cell.x + cell.w - x, h: LINE_H }, &st);
    }
}

/// Time over date, centred in its cell.
/// The language over its region, like the clock; just the language down a side.
fn language(p: &mut Painter, cell: RectF, theme: &Theme, l: &super::lang::LangLabel, vertical: bool) {
    let st = TextStyle { size: TEXT_SIZE, color: theme.text, align: Align::Center, ..TextStyle::default() };
    let mid = cell.y + cell.h / 2.0;
    if vertical || l.region.is_empty() {
        p.text(&l.lang, RectF { y: mid - LINE_H / 2.0, h: LINE_H, ..cell }, &st);
        return;
    }
    let sub = TextStyle { color: theme.subtext, ..st.clone() };
    p.text(&l.lang, RectF { y: mid - LINE_H, h: LINE_H, ..cell }, &st);
    p.text(&l.region, RectF { y: mid, h: LINE_H, ..cell }, &sub);
}

/// The network's speed down and up, beside its icon (under it down a side),
/// or alone when the icon is off.
fn net_speed(p: &mut Painter, cell: RectF, icon: Option<(char, Rgba)>, rates: (f64, f64), theme: &Theme, vertical: bool) {
    let (down, up) = super::net::speed_lines(rates);
    let (spot, rest, align) = if vertical {
        let top = if icon.is_some() { TRAY_W } else { 0.0 };
        (RectF { h: TRAY_W, ..cell }, RectF { y: cell.y + top, h: cell.h - top, ..cell }, Align::Center)
    } else {
        // Icon and lines centred together, the arrows lined up.
        let st = TextStyle { size: SPEED_TEXT, ..TextStyle::default() };
        let text_w = p.text_width(&down, &st).max(p.text_width(&up, &st)).ceil();
        let (spot, x) = speed_spots(cell, icon.is_some(), text_w);
        (spot, RectF { x, w: text_w + 1.0, ..cell }, Align::Left)
    };
    if let Some((glyph, color)) = icon {
        p.icon(glyph, spot, MIC_ICON, color);
    }
    let st = TextStyle { size: SPEED_TEXT, color: theme.text, align, ..TextStyle::default() };
    let (mid, line) = (rest.y + rest.h / 2.0, SPEED_TEXT + 3.0);
    p.text(&down, RectF { y: mid - line, h: line, ..rest }, &st);
    p.text(&up, RectF { y: mid, h: line, ..rest }, &TextStyle { color: theme.subtext, ..st.clone() });
}

/// The time over the date. While its cell still grows, it is written at its
/// full length and fades in.
fn clock(p: &mut Painter, cell: RectF, theme: &Theme, (time, date): &(String, String), vertical: bool) {
    let len = clock_len(vertical);
    let (seen, cell) = if vertical {
        (cell.h / len, cell)
    } else {
        (cell.w / len, RectF { x: cell.x + (cell.w - len) / 2.0, w: len, ..cell })
    };
    let seen = ((seen - CLOCK_FADE_FROM) / (1.0 - CLOCK_FADE_FROM)).clamp(0.0, 1.0);
    if seen <= 0.0 {
        return;
    }
    let faded = |c: Rgba| Rgba(c.0, c.1, c.2, scale_alpha(c.3, seen));
    let st = TextStyle { size: TEXT_SIZE, color: faded(theme.text), align: Align::Center, ..TextStyle::default() };
    let sub = TextStyle { color: faded(theme.subtext), ..st.clone() };
    let mid = cell.y + cell.h / 2.0;
    p.text(time, RectF { y: mid - LINE_H, h: LINE_H, ..cell }, &TextStyle { weight: 600, ..st });
    p.text(date, RectF { y: mid, h: LINE_H, ..cell }, &sub);
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIC_TEST_ACCENT: Rgba = Rgba(1, 2, 3, 0xFF);

    #[test]
    fn the_network_button_shows_its_signal() {
        let t = Theme::default();
        assert_eq!(net_look(Net::Wifi(Some(4)), &t).0, GLYPH_WIFI);
        assert_eq!(net_look(Net::Wifi(None), &t).0, GLYPH_WIFI);
        assert_eq!(net_look(Net::Wifi(Some(1)), &t).0, GLYPH_WIFI_1);
        assert_eq!(net_look(Net::Wifi(Some(3)), &t).0, GLYPH_WIFI_3);
        // The same as in Quick Controls' list (`WIFI_BARS`).
        assert_eq!([GLYPH_WIFI_1, GLYPH_WIFI_2, GLYPH_WIFI_3], ['\u{E872}', '\u{E873}', '\u{E874}']);
        assert_eq!(net_look(Net::Wired, &t), (GLYPH_WIRED, t.text));
        assert_eq!(net_look(Net::Offline, &t), (GLYPH_WIFI, t.subtext));
    }

    #[test]
    fn the_highlight_is_centred_on_its_button_wherever_the_dock_is_in_its_window() {
        let mid = |r: RectF| (r.x + r.w / 2.0, r.y + r.h / 2.0);
        for (side, at) in [(Side::Bottom, (0.0, 9.0)), (Side::Top, (0.0, 0.0)), (Side::Right, (9.0, 0.0)), (Side::Left, (0.0, 0.0))] {
            let all = Contents { search: true, tasks: 3, mic: true, net: true, sound: true, battery: true, clock: true, ..Contents::default() };
            let parts = layout_dock(52.0, 1200.0, side.is_vertical(), all, BUTTON_W).moved(at.0, at.1);
            for (cell, hit) in hits_of(&parts) {
                let (r, _) = hover_shape(cell, hit, side, 48.0, 1.0 + GROWTH);
                let ((x, y), (cx, cy)) = (mid(r), mid(cell));
                assert!((x - cx).abs() < 0.01 && (y - cy).abs() < 0.01, "{side:?} {hit:?}: {r:?} in {cell:?}");
            }
        }
    }

    #[test]
    fn the_highlight_covers_the_background_of_the_app_in_front() {
        let cell = RectF { x: 100.0, y: 6.0, w: BUTTON_W, h: 52.0 };
        // Hovered and in front: as `task` draws its background.
        let zoom = layered_zoom(1.0, 1.0, 1.0);
        let (r, radius) = hover_shape(cell, BarHit::Task(0), Side::Bottom, 48.0, zoom);
        assert_eq!((r, radius), (highlight_rect(cell, Side::Bottom, zoom), HIGHLIGHT_RADIUS * zoom));
    }

    #[test]
    fn a_dock_turned_round_halfway_goes_back_from_where_it_is() {
        let mut w = Widening::at(false);
        w.turn(true);
        let mut seen = vec![w.now()];
        for _ in 0..12 {
            w.step(0.016, 1.0, true);
            seen.push(w.now());
        }
        assert!(seen.windows(2).all(|p| p[1] > p[0] && p[1] - p[0] < 0.12), "{seen:?}");
        let there = w.now();
        w.turn(false);
        assert_eq!(w.now(), there);
        // The same again changes nothing.
        w.turn(false);
        while w.running() {
            w.step(0.016, 1.0, true);
        }
        assert_eq!(w, Widening { t: 1.0, from: there, to: 0.0 });
        assert_eq!(w.now(), 0.0);
        // With Windows' animations off it is there at once.
        w.turn(true);
        w.step(0.0, 1.0, false);
        assert_eq!((w.now(), w.running()), (1.0, false));
    }

    #[test]
    fn a_full_width_dock_lies_flat_on_the_edge_with_square_corners() {
        assert_eq!(flat(1.0, 8.0), (0.0, 0.0), "like Windows' own taskbar (#37)");
        assert_eq!(flat(0.0, 8.0), (8.0, DOCK_RADIUS));
    }

    #[test]
    fn the_speaker_shows_the_level_in_waves_and_a_cross_when_muted() {
        let at = |level, muted| Sound::of(level, muted).glyph();
        assert_eq!(at(0.5, true), GLYPH_SOUND_MUTED);
        assert_eq!(at(0.0, false), GLYPH_SOUND[0]);
        assert_eq!(at(0.2, false), GLYPH_SOUND[1]);
        assert_eq!(at(0.5, false), GLYPH_SOUND[2]);
        assert_eq!(at(1.0, false), GLYPH_SOUND[3]);
        // A level the glyph can't show doesn't count as a change.
        assert_eq!(Sound::of(0.50, false), Sound::of(0.52, false));
        assert_ne!(Sound::of(0.50, false), Sound::of(0.50, true));
    }

    #[test]
    fn a_two_line_highlight_is_never_shorter_than_its_text() {
        // A thin dock (32): the two lines (32) still fit, with a little room.
        assert_eq!(two_line_across(32.0, 40.0), 2.0 * LINE_H + 2.0);
        // A thick dock keeps the usual inset.
        assert_eq!(two_line_across(48.0, 60.0), 48.0 - 2.0 * WIDE_INSET);
        // Never past the dock's own thickness.
        assert_eq!(two_line_across(32.0, 30.0), 30.0);
    }

    #[test]
    fn the_start_logo_takes_the_accent_or_windows_blue() {
        assert_eq!(logo_colours(StartLogo::Accent, MIC_TEST_ACCENT), [MIC_TEST_ACCENT; 4]);
        let blue = logo_colours(StartLogo::Windows, MIC_TEST_ACCENT);
        // Light at the top left, darkest at the bottom right, all blue.
        assert!(blue[0].2 >= blue[1].2 && blue[1].2 >= blue[3].2);
        assert!(blue[0].1 > blue[3].1);
        assert!(blue.iter().all(|c| c.2 > c.0 && c.3 == 0xFF));
    }

    #[test]
    fn the_rim_runs_round_both_corners_without_a_gap() {
        let body = RectF { x: 2.0, y: 10.0, w: 40.0, h: 200.0 };
        for side in [Side::Left, Side::Right, Side::Top, Side::Bottom] {
            let pts = rim_path(body, 14.0, 0.5, side);
            // Depth below the lit side, and distance along it.
            let at = |v: &Vector2| match side {
                Side::Left => (42.0 - v.x, v.y - 10.0, 200.0),
                Side::Right => (v.x - 2.0, v.y - 10.0, 200.0),
                Side::Top => (210.0 - v.y, v.x - 2.0, 40.0),
                Side::Bottom => (v.y - 10.0, v.x - 2.0, 40.0),
            };
            let (first, last) = (at(&pts[0]), at(&pts[pts.len() - 1]));
            let near = |a: f32, b: f32| (a - b).abs() < 1e-3;
            assert!(near(first.0, 14.0) && near(first.1, 0.5), "{side:?} {first:?}");
            assert!(near(last.0, 14.0) && near(last.1, last.2 - 0.5), "{side:?} {last:?}");
            assert!(pts.iter().map(at).any(|(d, a, _)| near(d, 0.5) && near(a, 14.0)), "{side:?}");
            // Every point stays inside the glass's rounded corners.
            for (d, a, len) in pts.iter().map(at) {
                let into = a.min(len - a);
                if d < 14.0 && into < 14.0 {
                    let r = ((14.0 - d).powi(2) + (14.0 - into).powi(2)).sqrt();
                    assert!((r - 13.5).abs() < 1e-3, "{side:?} {r}");
                }
            }
        }
    }

    #[test]
    fn shoulders_meet_the_body_on_a_whole_pixel_at_every_scale() {
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0, 2.25] {
            let px = whole_px_dip(SHOULDER, scale) * scale;
            assert!((px - px.round()).abs() < 1e-3, "{scale}: {px}");
            assert!((px - SHOULDER * scale).abs() <= 0.51, "{scale}: {px}");
        }
    }

    #[test]
    fn the_chevron_points_into_the_screen_and_back_when_open() {
        let (up, down, left, right) = ('\u{E96D}', '\u{E96E}', '\u{E96F}', '\u{E970}');
        assert_eq!(chevron_glyph(Side::Bottom, false), up);
        assert_eq!(chevron_glyph(Side::Bottom, true), down);
        assert_eq!(chevron_glyph(Side::Top, false), down);
        assert_eq!(chevron_glyph(Side::Left, false), right);
        assert_eq!(chevron_glyph(Side::Left, true), left);
        assert_eq!(chevron_glyph(Side::Right, false), left);
    }

    #[test]
    fn hits_find_the_part_under_the_pointer() {
        let parts = layout_dock(48.0, 1536.0, false, Contents { battery: true, clock: true, ..Contents::default() }, BUTTON_W);
        let hits = hits_of(&parts);
        assert_eq!(hit_at(&hits, parts.start.x + 1.0, 24.0), Some(BarHit::Start));
        assert_eq!(hit_at(&hits, parts.battery.unwrap().x + 1.0, 24.0), Some(BarHit::Battery));
        assert_eq!(parts.mic, None);
        let theme = Theme::default();
        let look = |muted, in_use| mic_look(Mic { muted, in_use }, MIC_TEST_ACCENT, &theme);
        assert_eq!((look(true, true), look(false, true)), ((GLYPH_MIC_OFF, MUTED), (GLYPH_MIC, MIC_TEST_ACCENT)));
        assert_eq!(look(false, false), (GLYPH_MIC, theme.text));
        assert_eq!(hit_at(&hits, parts.clock.unwrap().x + 1.0, 24.0), Some(BarHit::Clock));
        assert_eq!(hit_at(&hits, parts.divider.x + 1.0, 24.0), None);
        assert_eq!(hit_at(&hits, 1.0, 24.0), None);
        let parts = layout_dock(48.0, 1536.0, false, Contents { desktop: true, ..Contents::default() }, BUTTON_W);
        assert_eq!(hit_at(&hits_of(&parts), parts.desktop.unwrap().x + 1.0, 24.0), Some(BarHit::Desktop));
        assert_eq!(hit_at(&hits_of(&parts), parts.len - 0.5, 24.0), Some(BarHit::Desktop), "to the very end");
    }

    #[test]
    fn a_grown_icon_stays_inside_its_highlight_and_both_inside_the_dock() {
        for thick in [32.0, 36.0, 48.0, 72.0] {
            // The dock is always `rest_swell()` thicker than its set size.
            let cell = RectF { x: 0.0, y: 100.0, w: thick + rest_swell(), h: 36.0 };
            let hl = highlight_rect(cell, Side::Left, 1.0 + GROWTH);
            let icon = centred(cell, ICON * (1.0 + GROWTH));
            assert!(hl.x >= cell.x + HIGHLIGHT_EDGE && hl.x + hl.w <= cell.x + cell.w - HIGHLIGHT_EDGE, "{thick}");
            // Only from 40 DIP up is there room left for a margin around the grown icon.
            if thick >= 40.0 {
                assert!(icon.x >= hl.x + 3.0 && icon.y >= hl.y + 3.0, "{thick}");
            }
        }
    }

    #[test]
    fn the_highlight_is_a_square_around_the_icon_clear_of_the_pill() {
        // Every thickness Settings offers, on every side.
        for thick in [32.0, 40.0, 48.0, 72.0] {
            for side in [Side::Left, Side::Right, Side::Top, Side::Bottom] {
                let cell = if side.is_vertical() { RectF { x: 0.0, y: 100.0, w: thick, h: 36.0 } } else { RectF { x: 100.0, y: 0.0, w: 36.0, h: thick } };
                let (hl, icon) = (highlight_rect(cell, side, 1.0), centred(cell, ICON));
                let mid = |r: RectF| (r.x + r.w / 2.0, r.y + r.h / 2.0);
                assert_eq!((hl.w, mid(hl)), (hl.h, mid(icon)), "{thick} {side:?}");
                // Some room around the icon; the thinnest dock keeps less of it.
                assert!(hl.w >= ICON + if thick >= 40.0 { 4.0 } else { 1.0 }, "{thick} {side:?}: {hl:?}");
                let pill = pill_rect(cell, side, true, 1.0);
                let apart = pill.x + pill.w <= hl.x || hl.x + hl.w <= pill.x || pill.y + pill.h <= hl.y || hl.y + hl.h <= pill.y;
                assert!(apart, "{thick} {side:?}: {pill:?} {hl:?}");
                assert!(pill.x >= cell.x && pill.y >= cell.y && pill.x + pill.w <= cell.x + cell.w && pill.y + pill.h <= cell.y + cell.h);
            }
        }
        // Narrow tray cells keep a gap between neighbours.
        assert_eq!(highlight_rect(RectF { x: 0.0, y: 0.0, w: 40.0, h: 30.0 }, Side::Left, 1.0).w, 26.0);
    }

    #[test]
    fn larger_icons_fit_in_the_dock_and_their_highlight() {
        assert_eq!(icon_scale(1.0, 48.0), 1.0);
        assert_eq!(icon_scale(1.3, 48.0), 1.3);
        // A thin dock has no room for them; never smaller than usual.
        assert_eq!(icon_scale(1.5, 32.0), 1.0);
        for thick in [32.0, 40.0, 48.0, 72.0] {
            for chosen in [1.0, 1.2, 1.5] {
                let k = icon_scale(chosen, thick);
                let cell = RectF { x: 100.0, y: 0.0, w: BUTTON_W * k, h: thick };
                let (hl, icon) = (highlight_rect(cell, Side::Bottom, k), centred(cell, ICON * k));
                assert!(hl.y >= HIGHLIGHT_EDGE && hl.y + hl.h <= thick - HIGHLIGHT_EDGE, "{thick} {chosen}");
                if k > 1.0 {
                    assert!(icon.x >= hl.x + 2.9 && icon.y >= hl.y + 2.9, "{thick} {chosen}: {hl:?} {icon:?}");
                }
            }
        }
    }

    #[test]
    fn the_speed_sits_in_the_middle_of_its_cell_with_even_sides() {
        use super::super::layout::{SPEED_LEN, TRAY_W};
        let cell = RectF { x: 200.0, y: 0.0, w: TRAY_W + SPEED_LEN, h: 48.0 };
        // "↓ 2K", "↓ 640K", "↓ 99.9M".
        for text_w in [22.0, 32.0, SPEED_TEXT_MAX] {
            let (icon, text) = speed_spots(cell, true, text_w);
            let (before, after) = (icon.x - cell.x, cell.x + cell.w - text - text_w);
            assert!((before - after).abs() < 0.01, "{text_w}: {before} {after}");
            assert!(before >= WIDE_INSET + 4.0, "{text_w}: room inside the highlight, {before}");
            assert_eq!(text - (icon.x + icon.w), SPEED_GAP);
        }
        // Without the icon the lines alone sit in the middle.
        use super::super::layout::SPEED_ALONE_LEN;
        let cell = RectF { w: SPEED_ALONE_LEN, ..cell };
        for text_w in [22.0, SPEED_TEXT_MAX] {
            let (_, text) = speed_spots(cell, false, text_w);
            let (before, after) = (text - cell.x, cell.x + cell.w - text - text_w);
            assert!((before - after).abs() < 0.01 && before >= WIDE_INSET + 3.0, "{text_w}: {before} {after}");
        }
    }

    #[test]
    fn the_battery_sits_in_the_middle_of_its_highlight() {
        for thick in [32.0, 36.0, 48.0, 72.0] {
            let swollen = thick + rest_swell();
            let cell = RectF { x: 100.0, y: 0.0, w: super::super::layout::BATTERY_LEN, h: swollen };
            let hl = wide_highlight(cell, Side::Bottom, HIGHLIGHT);
            // As tall as the arrow's and the microphone's, at the same height.
            let next = highlight_rect(RectF { w: 36.0, ..cell }, Side::Bottom, 1.0);
            // (On the thinnest dock the neighbours' highlight is held back by HIGHLIGHT_EDGE.)
            if swollen - 2.0 * HIGHLIGHT_EDGE >= HIGHLIGHT {
                assert_eq!((hl.y, hl.h), (next.y, next.h), "{thick}");
            }
            // "7%", "78%", "100%".
            for text_w in [17.0, 24.0, 31.0] {
                let (icon, text) = battery_spots(cell, text_w);
                let (before, after) = (icon.x - hl.x, hl.x + hl.w - text - text_w);
                // Always centred; the shorter percentages also keep a margin
                // ("100%" fills the narrower cell edge to edge).
                assert!((before - after).abs() < 0.01 && (before >= 2.0 || text_w > 24.0), "{thick} {text_w}: {before} {after}");
            }
        }
        // On a dock at the side the highlight doesn't swell either.
        let cell = RectF { x: 0.0, y: 100.0, w: 46.0, h: 40.0 };
        assert_eq!(wide_highlight(cell, Side::Left, 30.0), RectF { x: 8.0, y: 103.0, w: 30.0, h: 34.0 });
    }

    #[test]
    fn the_running_pill_faces_the_screen_edge_and_grows_when_active() {
        let v = RectF { x: 0.0, y: 100.0, w: 40.0, h: 36.0 };
        assert_eq!(pill_rect(v, Side::Left, true, 1.0), RectF { x: 1.25, y: 111.0, w: PILL_THICK, h: PILL_ACTIVE });
        assert_eq!(pill_rect(v, Side::Right, false, 1.0), RectF { x: 36.25, y: 115.5, w: PILL_THICK, h: PILL_RUNNING });
        let h = RectF { x: 100.0, y: 0.0, w: 36.0, h: 40.0 };
        assert_eq!(pill_rect(h, Side::Bottom, false, 1.0), RectF { x: 115.5, y: 36.25, w: PILL_RUNNING, h: PILL_THICK });
        assert_eq!(pill_rect(h, Side::Top, true, 1.0), RectF { x: 111.0, y: 1.25, w: PILL_ACTIVE, h: PILL_THICK });
    }

    #[test]
    fn a_cell_maps_to_screen_pixels_from_the_window_corner() {
        let win = RectI { left: 10, top: 447, right: 70, bottom: 633 };
        let cell = RectF { x: 0.0, y: 50.0, w: 48.0, h: 44.0 };
        assert_eq!(cell_on_screen(win, cell, 1.25), RectI { left: 10, top: 510, right: 70, bottom: 565 });
    }

    #[test]
    fn a_dock_gone_down_stays_in_its_window_while_out() {
        let window = RectI { left: 700, top: 1010, right: 1220, bottom: 1070 };
        let rest = RectI { left: 760, top: 1016, right: 1160, bottom: 1070 };
        assert!(settles_in(window, rest, Place::Out), "no window move: no jump");
        assert!(!settles_in(rest, window, Place::Out), "bigger: the window must grow");
        assert!(!settles_in(window, rest, Place::Tucked) && !settles_in(window, rest, Place::Gone));
        assert_eq!(region_in(rest, window), RectI { left: 60, top: 6, right: 460, bottom: 60 });
    }

    #[test]
    fn approach_is_frame_rate_independent_and_respects_pace_and_reduced_motion() {
        // Two 8 ms ticks produce the same value as one 16 ms tick.
        let mut a = 0.0_f32;
        let sa = approach(&mut a, 1.0, 0.016, ZOOM_RATE, 1.0, ZOOM_EPSILON, true);
        let mut b = 0.0_f32;
        let _ = approach(&mut b, 1.0, 0.008, ZOOM_RATE, 1.0, ZOOM_EPSILON, true);
        let sb = approach(&mut b, 1.0, 0.008, ZOOM_RATE, 1.0, ZOOM_EPSILON, true);
        assert!(sa.changed && sa.active && sb.changed && sb.active);
        assert!((a - b).abs() < 1e-5, "{a} vs {b}");

        // Quick (0.6) converges faster than Normal (1.0), which converges faster than Calm (1.5).
        let steps_to_converge = |pace: f32| {
            let mut v = 0.0_f32;
            let mut n = 0;
            loop {
                n += 1;
                let s = approach(&mut v, 1.0, 1.0 / 60.0, ZOOM_RATE, pace, ZOOM_EPSILON, true);
                if !s.active {
                    assert_eq!(v, 1.0);
                    assert!(s.changed);
                    return n;
                }
                assert!(n < 200, "failed to converge at pace {pace}");
            }
        };
        let quick = steps_to_converge(0.6);
        let normal = steps_to_converge(1.0);
        let calm = steps_to_converge(1.5);
        assert!(quick < normal && normal < calm, "{quick} < {normal} < {calm}");

        // Reduced motion snaps straight to target in one step and reports inactive.
        let mut r = 0.0_f32;
        let sr = approach(&mut r, 1.0, 0.0, ZOOM_RATE, 1.0, ZOOM_EPSILON, false);
        assert_eq!(r, 1.0);
        assert_eq!(sr, AnimStep { changed: true, active: false });

        // Already at target: neither changed nor active.
        let idle = approach(&mut r, 1.0, 0.016, ZOOM_RATE, 1.0, ZOOM_EPSILON, true);
        assert_eq!(idle, AnimStep { changed: false, active: false });

        // Zero dt while not at target: no repaint, still active.
        let mut z = 0.0_f32;
        let sz = approach(&mut z, 1.0, 0.0, ZOOM_RATE, 1.0, ZOOM_EPSILON, true);
        assert_eq!(sz, AnimStep { changed: false, active: true });
    }

    #[test]
    fn zoom_map_grows_converges_and_clears_on_leave() {
        let mut zooms = HashMap::new();
        let hit = BarHit::Task(0);

        // Hovering grows smoothly to 1.0 and stops requesting frames.
        let mut frames = 0;
        loop {
            frames += 1;
            let s = step_zoom_map(&mut zooms, Some(hit), true, 1.0 / 60.0, 1.0, true);
            if !s.active {
                break;
            }
            assert!(frames < 100);
        }
        assert_eq!(zooms.get(&hit).copied(), Some(1.0));
        // Subsequent idle step does nothing.
        assert_eq!(
            step_zoom_map(&mut zooms, Some(hit), true, 1.0 / 60.0, 1.0, true),
            AnimStep { changed: false, active: false }
        );

        // Leaving decays back to 0.0 and removes the entry so the map is empty at rest.
        frames = 0;
        loop {
            frames += 1;
            let s = step_zoom_map(&mut zooms, None, false, 1.0 / 60.0, 1.0, true);
            if !s.active {
                break;
            }
            assert!(frames < 100);
        }
        assert!(zooms.is_empty());

        // Reduced motion snaps on hover and clears on leave in one step each.
        let s_in = step_zoom_map(&mut zooms, Some(hit), true, 0.0, 1.0, false);
        assert_eq!(s_in, AnimStep { changed: true, active: false });
        assert_eq!(zooms.get(&hit).copied(), Some(1.0));
        let s_out = step_zoom_map(&mut zooms, None, false, 0.0, 1.0, false);
        assert_eq!(s_out, AnimStep { changed: true, active: false });
        assert!(zooms.is_empty());
    }

    #[test]
    fn dock_leave_zooms_out_smoothly_over_multiple_frames_then_stops() {
        let mut zooms = HashMap::new();
        let a = BarHit::Task(0);
        let b = BarHit::Task(1);

        // 1. Hover over A until settled.
        while step_zoom_map(&mut zooms, Some(a), true, 1.0 / 60.0, 1.0, true).active {}
        assert_eq!(zooms.get(&a).copied(), Some(1.0));

        // 2. Transfer hover from A to B until settled.
        while step_zoom_map(&mut zooms, Some(b), true, 1.0 / 60.0, 1.0, true).active {}
        assert_eq!(zooms.get(&a), None);
        assert_eq!(zooms.get(&b).copied(), Some(1.0));

        // 3. Leave the entire dock (active = None, lens_on = false).
        // First frame must animate smoothly rather than snapping to 0.
        let first = step_zoom_map(&mut zooms, None, false, 1.0 / 60.0, 1.0, true);
        assert_eq!(first, AnimStep { changed: true, active: true });
        let after_first = zooms.get(&b).copied().unwrap_or(0.0);
        assert!(after_first > 0.5 && after_first < 1.0, "unexpected jump on frame 1: {after_first}");

        // Continue stepping until convergence without pointer inside dock.
        let mut frames = 1;
        let mut prev = after_first;
        loop {
            let s = step_zoom_map(&mut zooms, None, false, 1.0 / 60.0, 1.0, true);
            frames += 1;
            let cur = zooms.get(&b).copied().unwrap_or(0.0);
            assert!(cur < prev, "zoom must strictly decrease: {cur} < {prev}");
            prev = cur;
            if !s.active {
                assert!(s.changed);
                break;
            }
            assert!(frames < 100);
        }
        assert!(frames >= 5, "zoom-out should span multiple frames, got {frames}");
        assert!(zooms.is_empty());

        // Subsequent idle ticks do nothing.
        assert_eq!(
            step_zoom_map(&mut zooms, None, false, 1.0 / 60.0, 1.0, true),
            AnimStep { changed: false, active: false }
        );
    }

    #[test]
    fn focus_pill_glides_monotonically_and_settles_on_same_bar_switch() {
        let mut pill = FocusPill::default();
        // Initial draw snaps directly to App A at center 100.
        pill.sync(Some(("app_a", 100.0)));
        assert!(pill.is_settled());
        assert_eq!(pill.pos, 100.0);
        assert_eq!(pill.len, PILL_ACTIVE);
        assert_eq!(pill.alpha, 1.0);

        // Switch focus to App B at center 220.
        pill.sync(Some(("app_b", 220.0)));
        assert!(!pill.is_settled());
        let mut prev = pill.pos;
        let mut frames = 0;
        loop {
            let s = pill.step(1.0 / 60.0, 1.0, true);
            frames += 1;
            assert!(pill.pos > prev, "pos must glide monotonically: {} > {}", pill.pos, prev);
            prev = pill.pos;
            if !s.active {
                assert!(s.changed);
                break;
            }
            assert!(frames < 120);
        }
        assert!(frames >= 5);
        assert_eq!(pill.pos, 220.0);
        assert!(pill.is_settled());
    }

    #[test]
    fn focus_pill_transitions_between_none_and_active() {
        let mut pill = FocusPill::default();
        // Initial draw with no active task snaps to hidden/resting.
        pill.sync(None);
        assert!(pill.is_settled());
        assert_eq!(pill.alpha, 0.0);
        assert_eq!(pill.len, PILL_RUNNING);

        // None -> active snaps pos to target center, then grows len & fades alpha in.
        pill.sync(Some(("app_a", 150.0)));
        assert_eq!(pill.pos, 150.0);
        assert_eq!(pill.len, PILL_RUNNING);
        assert_eq!(pill.alpha, 0.0);
        assert!(!pill.is_settled());
        let first = pill.step(1.0 / 60.0, 1.0, true);
        assert_eq!(first, AnimStep { changed: true, active: true });
        assert!(pill.len > PILL_RUNNING && pill.len < PILL_ACTIVE);
        assert!(pill.alpha > 0.0 && pill.alpha < 1.0);
        while pill.step(1.0 / 60.0, 1.0, true).active {}
        assert_eq!(pill.len, PILL_ACTIVE);
        assert_eq!(pill.alpha, 1.0);

        // Active -> None shrinks len & fades alpha out at the same pos.
        pill.sync(None);
        assert!(!pill.is_settled());
        while pill.step(1.0 / 60.0, 1.0, true).active {}
        assert_eq!(pill.pos, 150.0);
        assert_eq!(pill.len, PILL_RUNNING);
        assert_eq!(pill.alpha, 0.0);
        assert!(pill.is_settled());
    }

    #[test]
    fn focus_pill_ignores_ordinary_redraws_and_layout_only_shifts() {
        let mut pill = FocusPill::default();
        pill.sync(Some(("app_a", 100.0)));
        assert!(pill.is_settled());

        // Ordinary redraw with same key and same center -> stays settled.
        pill.sync(Some(("app_a", 100.0)));
        assert!(pill.is_settled());

        // Layout-only shift (e.g. dock resized due to clock/new app) while settled -> snaps cleanly.
        pill.sync(Some(("app_a", 118.0)));
        assert!(pill.is_settled());
        assert_eq!(pill.pos, 118.0);
    }

    #[test]
    fn focus_levels_survive_reordering_and_respect_reduced_motion() {
        let make = |key: &str, active: bool| TaskCell {
            key: key.to_owned(),
            icon: None,
            large: None,
            badge: None,
            running: true,
            active,
            flashing: false,
        };
        let mut levels = HashMap::new();
        let initial = vec![make("a", true), make("b", false)];
        sync_focus_levels(&mut levels, &initial, true);
        assert_eq!(levels.get("a").copied(), Some(1.0));
        assert!(!focus_levels_animating(&levels, Some("a")));

        // Reorder [b, a] while "a" stays active: state follows key "a" with zero animation.
        let reordered = vec![make("b", false), make("a", true)];
        sync_focus_levels(&mut levels, &reordered, false);
        assert_eq!(levels.get("a").copied(), Some(1.0));
        assert!(!focus_levels_animating(&levels, Some("a")));

        // Switch focus to "b": "a" fades out and "b" fades in smoothly.
        let switched = vec![make("b", true), make("a", false)];
        sync_focus_levels(&mut levels, &switched, false);
        assert!(focus_levels_animating(&levels, Some("b")));
        let s1 = step_focus_levels(&mut levels, Some("b"), 1.0 / 60.0, 1.0, true);
        assert_eq!(s1, AnimStep { changed: true, active: true });
        assert!(levels["a"] > 0.0 && levels["a"] < 1.0);
        assert!(levels["b"] > 0.0 && levels["b"] < 1.0);

        // Reduced motion snaps both immediately and prunes "a".
        let s2 = step_focus_levels(&mut levels, Some("b"), 0.0, 1.0, false);
        assert_eq!(s2, AnimStep { changed: true, active: false });
        assert_eq!(levels.get("b").copied(), Some(1.0));
        assert!(!levels.contains_key("a"));
        assert!(!focus_levels_animating(&levels, Some("b")));

        // Reduced motion also snaps FocusPill in one step.
        let mut pill = FocusPill::default();
        pill.sync(Some(("a", 100.0)));
        pill.sync(Some(("b", 220.0)));
        let sp = pill.step(0.0, 1.0, false);
        assert_eq!(sp, AnimStep { changed: true, active: false });
        assert_eq!(pill.pos, 220.0);
        assert!(pill.is_settled());
    }

    #[test]
    fn gliding_pill_supports_horizontal_and_vertical_docks() {
        let h_cell = RectF { x: 40.0, y: 0.0, w: 36.0, h: 48.0 };
        let hp = gliding_pill_rect(h_cell, Side::Bottom, 120.0, PILL_ACTIVE, 1.0);
        assert!((hp.x + hp.w / 2.0 - 120.0).abs() < 1e-4);
        assert_eq!(hp.w, PILL_ACTIVE);
        assert_eq!(hp.h, PILL_THICK);

        let v_cell = RectF { x: 0.0, y: 40.0, w: 48.0, h: 36.0 };
        let vp = gliding_pill_rect(v_cell, Side::Left, 120.0, PILL_ACTIVE, 1.0);
        assert!((vp.y + vp.h / 2.0 - 120.0).abs() < 1e-4);
        assert_eq!(vp.w, PILL_THICK);
        assert_eq!(vp.h, PILL_ACTIVE);
    }

    #[test]
    fn focused_icon_retains_persistent_enlargement_without_hover() {
        // With hover == 0 (pointer outside dock or hover zoom disabled), a focused
        // icon retains 1.0 + FOCUS_GROWTH while unfocused icons remain at 1.0.
        assert!((layered_zoom(1.0, 0.0, 1.0) - (1.0 + FOCUS_GROWTH)).abs() < 1e-5);
        assert!((layered_zoom(1.0, 0.0, 0.0) - 1.0).abs() < 1e-5);
        // Base icon scale multiplies cleanly.
        assert!((layered_zoom(1.2, 0.0, 1.0) - 1.2 * (1.0 + FOCUS_GROWTH)).abs() < 1e-5);
    }

    #[test]
    fn focus_switch_smoothly_shrinks_old_and_grows_new_icon() {
        let make = |key: &str, active: bool| TaskCell {
            key: key.to_owned(),
            icon: None,
            large: None,
            badge: None,
            running: true,
            active,
            flashing: false,
        };
        let mut levels = HashMap::new();
        sync_focus_levels(&mut levels, &[make("a", true), make("b", false)], true);
        assert!((layered_zoom(1.0, 0.0, levels["a"]) - (1.0 + FOCUS_GROWTH)).abs() < 1e-5);

        // Switch focus from "a" to "b" with pointer completely outside dock (hover = 0).
        sync_focus_levels(&mut levels, &[make("a", false), make("b", true)], false);
        let mut prev_a = layered_zoom(1.0, 0.0, levels["a"]);
        let mut prev_b = layered_zoom(1.0, 0.0, levels["b"]);
        let mut frames = 0;
        loop {
            let s = step_focus_levels(&mut levels, Some("b"), 1.0 / 60.0, 1.0, true);
            frames += 1;
            let cur_a = layered_zoom(1.0, 0.0, levels.get("a").copied().unwrap_or(0.0));
            let cur_b = layered_zoom(1.0, 0.0, levels.get("b").copied().unwrap_or(0.0));
            assert!(cur_a < prev_a, "old icon must shrink smoothly: {cur_a} < {prev_a}");
            assert!(cur_b > prev_b, "new icon must grow smoothly: {cur_b} > {prev_b}");
            prev_a = cur_a;
            prev_b = cur_b;
            if !s.active {
                break;
            }
            assert!(frames < 120);
        }
        assert!(frames >= 5);
        assert!((prev_a - 1.0).abs() < 1e-5);
        assert!((prev_b - (1.0 + FOCUS_GROWTH)).abs() < 1e-5);
    }

    #[test]
    fn hover_over_focused_icon_layers_smoothly_and_dock_leave_preserves_focus_size() {
        let hit = BarHit::Task(0);
        let mut zooms = HashMap::new();
        let focus_t = 1.0_f32;
        let max_zoom = 1.0 + GROWTH;
        let focused_rest = 1.0 + FOCUS_GROWTH;

        // Hovering a focused icon smoothly increases scale without exceeding 1.0 + GROWTH.
        let mut prev = layered_zoom(1.0, 0.0, focus_t);
        assert!((prev - focused_rest).abs() < 1e-5);
        loop {
            let s = step_zoom_map(&mut zooms, Some(hit), true, 1.0 / 60.0, 1.0, true);
            let cur = layered_zoom(1.0, zooms.get(&hit).copied().unwrap_or(0.0), focus_t);
            assert!(cur > prev, "hover on focused icon must grow monotonically: {cur} > {prev}");
            assert!(cur <= max_zoom + 1e-5, "combined scale must never exceed 1.0 + GROWTH: {cur}");
            prev = cur;
            if !s.active {
                break;
            }
        }
        assert!((prev - max_zoom).abs() < 1e-5);

        // Leaving the dock decays hover zoom back to 0 while preserving focus_t == 1.0,
        // returning smoothly to 1.0 + FOCUS_GROWTH rather than 1.0.
        loop {
            let s = step_zoom_map(&mut zooms, None, false, 1.0 / 60.0, 1.0, true);
            let cur = layered_zoom(1.0, zooms.get(&hit).copied().unwrap_or(0.0), focus_t);
            assert!(cur < prev, "leaving dock must shrink monotonically: {cur} < {prev}");
            assert!(cur >= focused_rest - 1e-5, "focused icon must never drop below 1.0 + FOCUS_GROWTH: {cur}");
            prev = cur;
            if !s.active {
                break;
            }
        }
        assert!(zooms.is_empty());
        assert!((prev - focused_rest).abs() < 1e-5);
    }

    #[test]
    fn entrance_initial_population_reordering_and_existing_groups_do_not_animate() {
        let t0 = Instant::now();
        let mut ent = TaskEntrance::default();
        // 1. Initial task population produces no entrance animations.
        ent.sync_at(&["a", "b", "c"], t0);
        assert!(ent.is_settled());
        assert_eq!(ent.level("a"), 1.0);
        assert_eq!(ent.level("b"), 1.0);

        // 2. Ordinary redraw / existing group update produces no entrance animations.
        ent.sync_at(&["a", "b", "c"], t0 + Duration::from_millis(50));
        assert!(ent.is_settled());

        // 3. Reordering existing keys produces no entrance animations.
        ent.sync_at(&["c", "a", "b"], t0 + Duration::from_millis(100));
        assert!(ent.is_settled());
    }

    #[test]
    fn entrance_new_key_animates_linearly_with_cubic_ease_out_and_reduced_motion_snaps() {
        let t0 = Instant::now();
        let mut ent = TaskEntrance::default();
        ent.sync_at(&["a", "b"], t0);

        // Genuinely new key "c" starts at 0.0 and advances linearly by dt / (ENTER_DURATION * pace).
        ent.sync_at(&["a", "b", "c"], t0 + Duration::from_millis(100));
        assert!(!ent.is_settled());
        assert_eq!(ent.level("c"), 0.0);

        let dt = 1.0 / 60.0;
        let first = ent.step(dt, 1.0, true);
        assert_eq!(first, AnimStep { changed: true, active: true });
        let t1 = ent.level("c");
        assert!((t1 - dt / ENTER_DURATION).abs() < 1e-5, "expected linear progress, got {t1}");
        // First-frame eased value is modest (no abrupt ~40% jump).
        let ease1 = ease_out_cubic(t1);
        assert!(ease1 > 0.0 && ease1 < 0.25, "unexpected abrupt first frame: {ease1}");

        let mut prev_t = t1;
        let mut prev_ease = ease1;
        let mut elapsed = dt;
        loop {
            let s = ent.step(dt, 1.0, true);
            elapsed += dt;
            let cur_t = ent.level("c");
            let cur_ease = ease_out_cubic(cur_t);
            assert!(cur_t > prev_t && cur_ease > prev_ease);
            prev_t = cur_t;
            prev_ease = cur_ease;
            if !s.active {
                assert!(s.changed);
                break;
            }
            assert!(elapsed < 1.0);
        }
        // Completes right at ENTER_DURATION (within one frame step).
        assert!(elapsed >= ENTER_DURATION && elapsed < ENTER_DURATION + dt + 1e-4, "elapsed={elapsed}");
        assert!(ent.is_settled());
        assert_eq!(ent.level("c"), 1.0);

        // Pace scaling: Quick (0.6) completes faster than Normal (1.0), Calm (1.5) slower.
        let steps_for = |pace: f32| {
            let mut e = TaskEntrance::default();
            e.sync_at(&["a"], t0);
            e.sync_at(&["a", "x"], t0 + Duration::from_millis(50));
            let mut n = 0;
            while e.step(dt, pace, true).active {
                n += 1;
            }
            n
        };
        assert!(steps_for(0.6) < steps_for(1.0) && steps_for(1.0) < steps_for(1.5));

        // Reduced motion snaps a newly added key immediately in one step.
        ent.sync_at(&["a", "b", "c", "d"], t0 + Duration::from_secs(1));
        assert!(!ent.is_settled());
        let snap = ent.step(0.0, 1.0, false);
        assert_eq!(snap, AnimStep { changed: true, active: false });
        assert!(ent.is_settled());
        assert_eq!(ent.level("d"), 1.0);
    }

    #[test]
    fn entrance_grace_period_distinguishes_brief_refresh_from_relaunch() {
        let t0 = Instant::now();
        let mut ent = TaskEntrance::default();
        ent.sync_at(&["a", "b"], t0);

        // Brief removal and reappearance within REAPPEAR_GRACE does not replay entrance.
        ent.sync_at(&["a"], t0 + Duration::from_millis(100));
        ent.sync_at(&["a", "b"], t0 + Duration::from_millis(300));
        assert!(ent.is_settled());
        assert_eq!(ent.level("b"), 1.0);

        // Removal and reappearance AFTER REAPPEAR_GRACE triggers a fresh entrance.
        ent.sync_at(&["a"], t0 + Duration::from_millis(400));
        ent.sync_at(&["a", "b"], t0 + Duration::from_millis(400) + REAPPEAR_GRACE + Duration::from_millis(50));
        assert!(!ent.is_settled());
        assert_eq!(ent.level("b"), 0.0);
    }

    #[test]
    fn entrance_removal_during_animation_cleans_up_state() {
        let t0 = Instant::now();
        let mut ent = TaskEntrance::default();
        ent.sync_at(&["a"], t0);
        ent.sync_at(&["a", "b"], t0 + Duration::from_millis(50));
        let _ = ent.step(1.0 / 60.0, 1.0, true);
        assert!(!ent.is_settled());

        // Removing "b" mid-entrance cleans up its animation state immediately.
        ent.sync_at(&["a"], t0 + Duration::from_millis(70));
        assert!(ent.is_settled());
        assert_eq!(ent.step(1.0 / 60.0, 1.0, true), AnimStep { changed: false, active: false });
    }

    #[test]
    fn entrance_key_rename_shortly_after_launch_does_not_replay() {
        let t0 = Instant::now();
        let mut ent = TaskEntrance::default();
        ent.sync_at(&["a"], t0);

        // New window initially arrives with temporary hwnd key and starts entering.
        ent.sync_at(&["a", "hwnd:999"], t0 + Duration::from_millis(50));
        let _ = ent.step(0.05, 1.0, true);
        let mid = ent.level("hwnd:999");
        assert!(mid > 0.0 && mid < 1.0);

        // TaskList::rename() replaces "hwnd:999" with its AUMID in-place: progress transfers, no reset to 0.
        ent.sync_at(&["a", "com.example.app"], t0 + Duration::from_millis(100));
        assert_eq!(ent.level("com.example.app"), mid);
        while ent.step(1.0 / 60.0, 1.0, true).active {}
        assert!(ent.is_settled());

        // Even if rename happens right after entrance settled (within RENAME_GRACE), no replay occurs.
        ent.sync_at(&["a", "com.example.app.v2"], t0 + Duration::from_millis(400));
        assert!(ent.is_settled());
        assert_eq!(ent.level("com.example.app.v2"), 1.0);
    }

    #[test]
    fn entrance_offset_and_centered_scaling_work_for_all_four_orientations() {
        let r = RectF { x: 100.0, y: 100.0, w: 36.0, h: 48.0 };
        for (side, dx, dy) in [
            (Side::Bottom, 0.0, ENTER_OFFSET_DIP),
            (Side::Top, 0.0, -ENTER_OFFSET_DIP),
            (Side::Left, -ENTER_OFFSET_DIP, 0.0),
            (Side::Right, ENTER_OFFSET_DIP, 0.0),
        ] {
            let shifted = shift_towards_edge(r, side, ENTER_OFFSET_DIP);
            assert_eq!(shifted.x, r.x + dx);
            assert_eq!(shifted.y, r.y + dy);
            // Icon scaled to ENTER_SCALE_MIN remains symmetrically centered inside `shifted`.
            let icon = centred(shifted, ICON * ENTER_SCALE_MIN);
            let cx = icon.x + icon.w / 2.0;
            let cy = icon.y + icon.h / 2.0;
            assert!((cx - (shifted.x + shifted.w / 2.0)).abs() < 1e-4);
            assert!((cy - (shifted.y + shifted.h / 2.0)).abs() < 1e-4);
        }
    }

    #[test]
    fn exiting_task_animates_out_smoothly_and_completes_at_duration() {
        let make = |key: &str| TaskCell {
            key: key.to_owned(),
            icon: None,
            large: None,
            badge: None,
            running: true,
            active: false,
            flashing: false,
        };
        let t0 = Instant::now();
        let mut ent = TaskEntrance::default();
        let mut exiting = Vec::new();
        let focus = HashMap::new();
        let rect = RectI { left: 100, top: 1000, right: 500, bottom: 1060 };
        let cells = [RectF { x: 10.0, y: 0.0, w: 36.0, h: 48.0 }, RectF { x: 46.0, y: 0.0, w: 36.0, h: 48.0 }];

        // Initial draw produces no exits.
        let r0 = ent.sync_at(&["a", "b"], t0);
        sync_exiting(&mut exiting, &r0, &["a", "b"], vec![], &[], &focus, rect, rect, 1.0, true);
        assert!(exiting.is_empty());

        // Removing "b" spawns one ExitingTask at "b"'s cell.
        let r1 = ent.sync_at(&["a"], t0 + Duration::from_millis(50));
        assert_eq!(r1, vec!["b".to_owned()]);
        sync_exiting(&mut exiting, &r1, &["a"], vec![make("a"), make("b")], &cells, &focus, rect, rect, 1.0, true);
        assert_eq!(exiting.len(), 1);
        assert_eq!(exiting[0].key, "b");
        assert_eq!(exiting[0].cell, cells[1]);

        // Advances smoothly and completes at EXIT_DURATION.
        let dt = 1.0 / 60.0;
        let mut prev = 0.0;
        let mut elapsed = 0.0;
        loop {
            let s = step_exiting(&mut exiting, dt, 1.0, true);
            elapsed += dt;
            if let Some(e) = exiting.first() {
                assert!(e.progress > prev);
                prev = e.progress;
            }
            if !s.active {
                assert!(s.changed);
                break;
            }
            assert!(elapsed < 1.0);
        }
        assert!(elapsed >= EXIT_DURATION && elapsed < EXIT_DURATION + dt + 1e-4, "elapsed={elapsed}");
        assert!(exiting.is_empty());
    }

    #[test]
    fn exiting_task_cancelled_on_reappear_skipped_on_rename_and_reduced_motion() {
        let make = |key: &str| TaskCell {
            key: key.to_owned(),
            icon: None,
            large: None,
            badge: None,
            running: true,
            active: false,
            flashing: false,
        };
        let t0 = Instant::now();
        let rect = RectI { left: 100, top: 1000, right: 500, bottom: 1060 };
        let cells = [RectF { x: 10.0, y: 0.0, w: 36.0, h: 48.0 }, RectF { x: 46.0, y: 0.0, w: 36.0, h: 48.0 }];
        let focus = HashMap::new();

        // 1. Reappearing key cancels active exit.
        let mut ent = TaskEntrance::default();
        let mut exiting = Vec::new();
        ent.sync_at(&["a", "b"], t0);
        let r = ent.sync_at(&["a"], t0 + Duration::from_millis(50));
        sync_exiting(&mut exiting, &r, &["a"], vec![make("a"), make("b")], &cells, &focus, rect, rect, 1.0, true);
        assert_eq!(exiting.len(), 1);
        let r2 = ent.sync_at(&["a", "b"], t0 + Duration::from_millis(80));
        sync_exiting(&mut exiting, &r2, &["a", "b"], vec![make("a")], &cells[..1], &focus, rect, rect, 1.0, true);
        assert!(exiting.is_empty());

        // 2. Key rename does NOT create a false exit.
        let mut ent2 = TaskEntrance::default();
        let mut exiting2 = Vec::new();
        ent2.sync_at(&["a"], t0);
        ent2.sync_at(&["a", "hwnd:77"], t0 + Duration::from_millis(20));
        let r_ren = ent2.sync_at(&["a", "com.app.real"], t0 + Duration::from_millis(40));
        assert!(r_ren.is_empty());
        sync_exiting(&mut exiting2, &r_ren, &["a", "com.app.real"], vec![make("a"), make("hwnd:77")], &cells, &focus, rect, rect, 1.0, true);
        assert!(exiting2.is_empty());

        // 3. Reduced motion skips creating exits and clears any existing exit immediately.
        let mut exiting3 = Vec::new();
        sync_exiting(&mut exiting3, &["b".to_owned()], &["a"], vec![make("a"), make("b")], &cells, &focus, rect, rect, 1.0, false);
        assert!(exiting3.is_empty());
    }

    #[test]
    fn exiting_task_preserves_screen_position_on_window_move_and_never_hits() {
        let make = |key: &str| TaskCell {
            key: key.to_owned(),
            icon: None,
            large: None,
            badge: None,
            running: true,
            active: false,
            flashing: false,
        };
        let old_rect = RectI { left: 400, top: 1000, right: 800, bottom: 1060 };
        let new_rect = RectI { left: 420, top: 1000, right: 780, bottom: 1060 };
        let scale = 1.25_f32;
        let cell = RectF { x: 100.0, y: 0.0, w: 36.0, h: 48.0 };
        let mut exiting = Vec::new();
        sync_exiting(&mut exiting, &["b".to_owned()], &["a"], vec![make("b")], &[cell], &HashMap::new(), old_rect, new_rect, scale, true);
        assert_eq!(exiting.len(), 1);
        // Screen X of the cell before and after the window move must match identically.
        let screen_x_before = old_rect.left as f32 + cell.x * scale;
        let screen_x_after = new_rect.left as f32 + exiting[0].cell.x * scale;
        assert!((screen_x_before - screen_x_after).abs() < 1e-4, "{screen_x_before} vs {screen_x_after}");

        // Hit-testing uses only `parts.tasks` (live tasks), never `exiting`.
        let mut parts = DockParts::default();
        parts.tasks = vec![RectF { x: 10.0, y: 0.0, w: 36.0, h: 48.0 }];
        let hits = hits_of(&parts);
        assert_eq!(hit_at(&hits, exiting[0].cell.x + 10.0, 20.0), None);
        assert_eq!(hit_at(&hits, 20.0, 20.0), Some(BarHit::Task(0)));
    }

    #[test]
    fn growing_and_shrinking_tell_apart() {
        let big = RectI { left: 700, top: 1010, right: 1220, bottom: 1070 };
        let small = RectI { left: 760, top: 1010, right: 1160, bottom: 1070 };
        assert!(contains(big, small) && !contains(small, big) && contains(big, big));
        assert_eq!(offset_in(small, big), Vector2 { x: 60.0, y: 0.0 });
    }

    const THICK: f32 = 48.0;

    /// The dock with made-up apps, at the bottom of `h` DIP. The icons in
    /// `zooms` grow and shrink as 20 ms make them.
    fn picture(name: &str, h: f32, zooms: &mut HashMap<BarHit, f32>, lens: impl Fn(f32) -> Lens) {
        use crate::ui::painter::shot;
        let app = |p: &mut Painter, glyph, c, (running, active), badge: Option<&str>| TaskCell {
            key: format!("app_{:x}", glyph as u32),
            icon: Some(shot::app_icon(p, 40, glyph, c)),
            large: Some(shot::app_icon(p, 80, glyph, c)),
            badge: badge.map(Into::into),
            running,
            active,
            flashing: false,
        };
        let contents = Contents { no_start: false, search: true, tasks: 8, tray: 0, chevron: true, mic: true, lang: true, net: true, sound: false, net_speed: true, quick: false, battery: true, clock: true, desktop: true };
        let w = layout_dock(THICK, 1200.0, false, contents, BUTTON_W).len.ceil();
        let lens = lens(w);
        let thick = THICK + lens.swell();
        let parts = layout_dock(thick, 1200.0, false, contents, BUTTON_W).moved(0.0, h - thick);
        let cells = std::iter::once((parts.start, BarHit::Start)).chain(parts.search.map(|r| (r, BarHit::Search))).chain(parts.tasks.iter().enumerate().map(|(i, r)| (*r, BarHit::Task(i))));
        let under = cells.filter(|(r, _)| lens.on && lens.at >= r.x && lens.at < r.x + r.w).map(|(_, hit)| hit).next();
        step_zoom_map(zooms, under, lens.on, 0.02, 1.0, true);
        shot::clear(name, w as u32, h as u32, |p| {
            let tasks = vec![
                app(p, '\u{E8B7}', Rgba(0xEA, 0xB3, 0x08, 0xFF), (true, false), None),
                app(p, '\u{E774}', Rgba(0x3B, 0x82, 0xF6, 0xFF), (true, true), None),
                app(p, '\u{E715}', Rgba(0x0E, 0xA5, 0xA5, 0xFF), (true, false), Some("3")),
                app(p, '\u{E8D6}', Rgba(0xF9, 0x73, 0x55, 0xFF), (true, false), None),
                app(p, '\u{E91B}', Rgba(0xA8, 0x55, 0xF7, 0xFF), (false, false), None),
                app(p, '\u{E70B}', Rgba(0x64, 0x74, 0x8B, 0xFF), (false, false), None),
                app(p, '\u{E756}', Rgba(0x22, 0x2A, 0x3A, 0xFF), (true, false), None),
                app(p, '\u{E7FC}', Rgba(0x22, 0xC5, 0x5E, 0xFF), (false, false), None),
            ];
            let theme = Theme::default();
            let scene = BarScene {
                clock: Some(super::super::clock::clock_text()),
                accent: theme.accent,
                hover: None,
                search: true,
                mic: Some(Mic { muted: false, in_use: false }),
                lang: Some(super::super::lang::LangLabel { lang: "ENG".into(), region: "IN".into() }),
                start_logo: StartLogo::Accent,
                start: true,
                battery: Some((84, false)),
                net: Some(Net::Wifi(Some(4))),
                net_rates: Some((250.0, 125.0)),
                sound: Some(Sound::of(0.5, false)),
                quick: false,
                tasks,
                tray: Vec::new(),
                chevron: Some(false),
                desktop: true,
                desktop_line: true,
            };
            let focus_pill = FocusPill::default();
            let focus_levels = HashMap::new();
            let entrance = TaskEntrance::default();
            let look = Look {
                theme: &theme,
                side: Side::Bottom,
                lens,
                hair: 0.5,
                icons: 1.0,
                radius: DOCK_RADIUS,
                zooms,
                focus_pill: &focus_pill,
                focus_levels: &focus_levels,
                entrance: &entrance,
                exiting: &[],
            };
            paint(p, &parts, RectF { x: 0.0, y: h - thick, w, h: thick }, &scene, &look);
        });
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_dock() {
        picture("dock", THICK, &mut HashMap::new(), |_| Lens::default());
    }

    /// The pointer going along the dock, from 0.68 of it to the Start button
    /// (100 pictures), and leaving it there (5).
    #[test]
    #[ignore = "for scripts/film.py"]
    fn film_dock() {
        let mut zooms = HashMap::new();
        for i in 0..105 {
            let (gone, strength) = if i < 100 { (i as f32 / 99.0, (i as f32 / 5.0).min(1.0)) } else { (1.0, (104 - i) as f32 / 5.0) };
            // Gently off and gently to a stop.
            let gone = gone * gone * (3.0 - 2.0 * gone);
            picture(&format!("film-dock-{i:03}"), THICK + 10.0, &mut zooms, |w| Lens { at: w * (0.68 - 0.65 * gone), strength, on: i < 100 });
        }
    }

    /// A dock on a made-up screen in the middle of the real one goes to its
    /// whole width and back, and is turned round halfway.
    #[test]
    #[ignore = "shows a window and reads its pixels"]
    fn live_the_dock_grows_and_shrinks_without_a_jump() {
        use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW};
        let wait = |ms: u64| {
            let end = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < end {
                let mut m = MSG::default();
                while unsafe { PeekMessageW(&mut m, None, 0, 0, PM_REMOVE) }.as_bool() {
                    unsafe { DispatchMessageW(&m) };
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        let _queue = crate::ui_thread().unwrap();
        let dev = RenderDevice::new().unwrap();
        let mut mon = crate::monitors::enumerate().into_iter().find(|m| m.primary).unwrap();
        let (x, y) = ((mon.rect.left + mon.rect.right) / 2, (mon.rect.top + mon.rect.bottom) / 2);
        mon.rect = RectI { left: x - 600, right: x + 600, top: y - 200, bottom: y + 200 };
        let cfg = TaskbarCfg { gap: 6.0, ..TaskbarCfg::default() };
        let mut bar = Bar::new(&dev, &mon, &cfg, Side::Bottom).unwrap();
        let text = TextCache::default();
        let red = Rgba(255, 0, 0, 255);
        let theme = Theme { backdrop: crate::config::Backdrop::Solid, tint: red, text: Rgba(0, 0, 0, 255), ..Theme::default() };
        let cell = |k: &str| TaskCell { key: k.into(), icon: None, large: None, badge: None, running: false, active: false, flashing: false };
        let scene = || BarScene {
            clock: Some(("1:23".into(), "4/5".into())),
            accent: theme.accent,
            hover: None,
            search: false,
            mic: None,
            lang: None,
            start_logo: StartLogo::Accent,
            start: true,
            battery: None,
            net: None,
            net_rates: None,
            sound: None,
            quick: false,
            tasks: vec![cell("a"), cell("b"), cell("c")],
            tray: Vec::new(),
            chevron: None,
            desktop: false,
            desktop_line: false,
        };
        bar.visual.set_theme(&theme).unwrap();
        bar.draw(&dev, &text, &theme, scene());
        wait(400);
        // The glass's ends on a line through its lowest third, where nothing is drawn.
        let strip = bar.area;
        let ends = || {
            let shot = crate::tools::capture::grab(strip).unwrap();
            let y = strip.height() - (cfg.gap + 3.0).mul_add(mon.scale, 0.0) as i32;
            let row = &shot.px[(y * strip.width() * 4) as usize..((y + 1) * strip.width() * 4) as usize];
            let lit: Vec<usize> = row.chunks_exact(4).enumerate().filter(|(_, p)| p[2] > 120 && p[1] < 60 && p[0] < 60).map(|(i, _)| i).collect();
            (lit.first().copied().unwrap_or(0) as i32, lit.last().copied().unwrap_or(0) as i32)
        };
        let run = |bar: &mut Bar, full: bool, most: u64| {
            bar.widen(full);
            let start = Instant::now();
            let mut at = start;
            let mut seen = Vec::new();
            while start.elapsed() < Duration::from_millis(most) {
                let dt = at.elapsed().as_secs_f32();
                at = Instant::now();
                if bar.step_animations(dt, 1.0, true).changed {
                    bar.draw_lens(&dev, &text, &theme);
                }
                wait(7);
                seen.push((start.elapsed().as_millis() as i32, ends()));
            }
            seen
        };
        let fit = ends();
        let grow = run(&mut bar, true, 700);
        let full = ends();
        if let Ok(dir) = std::env::var("NP_SHOTS") {
            let shot = crate::tools::capture::grab(strip).unwrap();
            std::fs::write(format!("{dir}/live-dock-{}x{}.raw", strip.width(), strip.height()), &shot.px).unwrap();
        }
        // The highlight sits in the middle of its button, here too, where the
        // window is larger than the dock. (What it changed, top to bottom.)
        let off_centre = |bar: &mut Bar| {
            let (s, w) = (mon.scale, strip.width());
            let cell = bar.part_on_screen(BarHit::Task(1)).unwrap();
            let before = crate::tools::capture::grab(strip).unwrap();
            bar.show_hover(Some(BarHit::Task(1)), &theme);
            wait(900);
            let after = crate::tools::capture::grab(strip).unwrap();
            bar.show_hover(None, &theme);
            wait(400);
            // Beside the icon, inside the highlight.
            let x = cell.left - strip.left + (6.0 * s) as i32;
            let at = |shot: &[u8], y: i32| i32::from(shot[((y * w + x) * 4 + 2) as usize]);
            let lit: Vec<i32> = (0..strip.height()).filter(|&y| (at(&before.px, y) - at(&after.px, y)).abs() > 8).collect();
            let (first, last) = (lit[0], lit[lit.len() - 1]);
            assert!(last - first > (20.0 * s) as i32, "{first} to {last}");
            ((first + last + 1) - (cell.top + cell.bottom - 2 * strip.top)) as f32 / 2.0
        };
        let off = off_centre(&mut bar);
        assert!(off.abs() <= 1.0, "off by {off} px at full width");
        assert!(bar.parts.clock.is_some(), "the clock is there at full width");
        let shrink = run(&mut bar, false, 700);
        let back = ends();
        assert!(bar.parts.clock.is_none(), "and gone with it");
        let off = off_centre(&mut bar);
        assert!(off.abs() <= 1.0, "off by {off} px fitted");
        let half = run(&mut bar, true, 180);
        let turned = run(&mut bar, false, 700);
        println!("fit {fit:?} full {full:?} back {back:?}\ngrow {grow:?}\nshrink {shrink:?}\nhalf {half:?}\nturned {turned:?}");
        assert!(full.0 <= 1 && full.1 >= strip.width() - 2 && fit.0 > 200);
        assert_eq!((back, ends()), (fit, fit));
        for (name, way, sign) in [("grow", &grow, 1), ("shrink", &shrink, -1), ("turned", &turned, -1)] {
            for p in way.windows(2) {
                let ((_, a), (_, b)) = (p[0], p[1]);
                assert!((a.0 - b.0) * sign >= -1 && (b.1 - a.1) * sign >= -1, "{name} went backwards: {p:?}");
                // It stays in the middle.
                assert!((b.0 - (strip.width() - 1 - b.1)).abs() <= 3, "{name} is lopsided: {p:?}");
            }
        }
    }
}
