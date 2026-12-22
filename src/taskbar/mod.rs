//! Our own taskbar, replacing Windows' (see CLAUDE.md, "The dock").
//!
//! A thread-local `Host` on the UI thread owns the bars. `App` calls in
//! with `sync`/`on_event`/`on_foreground`/`on_displays_changed`/`shutdown`;
//! every taskbar window procedure calls `route`.
//!
//! Re-entrancy: Win32 calls the host makes (moving or destroying a window,
//! app-bar messages) can send messages straight back into a bar's window
//! procedure. While the host is busy those go to `DefWindowProc`, and work
//! that must not be lost (a sync, the clock tick) is queued and run once
//! the outer call returns.


pub mod appbar;
mod net;
pub mod badges;
pub mod bar;
mod buttons;
pub mod clock;
mod drag;
pub mod drop;
pub mod explorer;
pub mod flyout;
pub mod geometry;
pub mod hide;
pub mod icons;
pub mod jumplist;
pub mod layout;
pub mod lang;
pub mod lens;
pub mod numkeys;
pub mod peek;
mod peekbar;
mod quick;
pub mod pins;
mod relaunch;
pub mod tasks;
mod tip;
pub mod tray;
mod traybar;
mod tuck;
pub mod startmenu;
pub mod watchdog;
pub mod winwatch;
pub mod workarea;

use std::cell::{Cell, RefCell};

thread_local! {
    /// How long the dock's animations take next to the usual ones (see
    /// `BarSpeed`), for the popups it opens.
    static PACE: Cell<f32> = const { Cell::new(1.0) };
}

/// The dock's animation pace, for a popup's visual.
pub(super) fn pace() -> f32 {
    PACE.with(Cell::get)
}
use std::collections::{HashMap, VecDeque};
use std::time::Instant;

use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Power::{HPOWERNOTIFY, RegisterPowerSettingNotification, UnregisterPowerSettingNotification};
use windows::Win32::System::SystemServices::{GUID_ACDC_POWER_SOURCE, GUID_BATTERY_PERCENTAGE_REMAINING, MK_LBUTTON};
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_HOVER, TME_LEAVE, TRACKMOUSEEVENT, TRACKMOUSEEVENT_FLAGS, TrackMouseEvent, VK_LWIN};

use windows::Win32::UI::WindowsAndMessaging::{
    DEVICE_NOTIFY_WINDOW_HANDLE, HSHELL_GETMINRECT, HWND_BROADCAST, KillTimer, PBT_POWERSETTINGCHANGE, PostMessageW, RegisterWindowMessageW, SPI_SETWORKAREA, SetTimer, WM_CLOSE, WM_SETTINGCHANGE, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_RBUTTONDOWN,
    WM_CAPTURECHANGED, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_POWERBROADCAST, WM_RBUTTONUP, WM_TIMER,
};

use windows::core::w;

use crate::config::{BatteryOpens, Config, TaskbarCfg, Theme};
use crate::controls::system::send_keys;
use crate::events::{AppEvent, EventSender, WM_APP_ANIM_DONE, WM_APP_APPBAR, WM_APP_FRAME, WM_APP_NET, WM_APP_NUMBER, WM_APP_PINS, WM_APP_TASKS};
use windows::Win32::UI::Shell::ABN_POSCHANGED;
use crate::layout::RectI;
use crate::log;
use crate::monitors::{self, MonitorInfo};
use crate::notifications::store::NotifItem;
use crate::render::device::RenderDevice;
use crate::ui::painter::TextCache;
use bar::{Bar, BarHit, BarScene, Mic, Net, Sound};
use geometry::Side;
use hide::Place;
use tasks::{ShellEvent, TaskList};
use explorer::Marker;
use watchdog::Watchdog;

/// Redraws the clock at the top of each minute (on the first bar).
/// Between the dock's strip and Windows' Search moved clear of it.
const SEARCH_GAP_DIP: f32 = 8.0;
const TIMER_CLOCK: usize = 1;
/// Drops flyouts once their closing fade is over.
const TIMER_FADE: usize = 2;
/// After Explorer came back: hides its taskbar again as it finishes starting.
const TIMER_EXPLORER: usize = 5;
/// A second look at the windows; see `look_again`.
const TIMER_LOOK: usize = 8;
/// A work area change the guard held back, tried again (issue #9).
const TIMER_SPACE: usize = 9;
/// Looks for tray icons of an ended app (peekbar has 6 and 10).
const TIMER_DEAD: usize = 11;
/// A look at the keyboard language after switching it from the dock.
const TIMER_LANG: usize = 12;
/// The network button's speed, read again each second while it shows.
const TIMER_NET: usize = 14;
/// A look at the keyboard language each second: Win+Space changes it
/// without a reliable word from Windows (#37).
const TIMER_LANG_WATCH: usize = 15;
const LANG_WATCH_MS: u32 = 300;
const NET_MS: u32 = 1000;
/// Each second, the network's speed that always shows.
const TIMER_NET_LIVE: usize = 16;
/// On the "^" flyout: looks whether an icon's menu is still open.
const TIMER_TRAY_MENU: usize = 17;
const LANG_MS: u32 = 300;
const DEAD_MS: u32 = 1000;
/// How many looks: a big app can take a few seconds to end.
const DEAD_LOOKS: u32 = 4;
const LOOK_MS: u32 = 500;
const EXPLORER_MS: u32 = 500;
const EXPLORER_LOOKS: u32 = 20;
const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_MOUSEHOVER: u32 = 0x02A1;

/// How the taskbar runs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    /// Replaces Windows' taskbar (hides it, reserves screen space).
    Real,
    /// Drawn over Windows' taskbar for a look; changes nothing in Windows.
    Preview,
}

/// `preview` wins over `enabled`, so a look never hides Windows' bar.
/// Whether the dock will take Windows' taskbar's place: then a taskbar left
/// hidden by the last run stays hidden for it, instead of blinking back first.
pub fn takes_over(t: &TaskbarCfg) -> bool {
    mode_of(t) == Some(Mode::Real)
}

fn mode_of(t: &TaskbarCfg) -> Option<Mode> {
    if t.preview {
        Some(Mode::Preview)
    } else if t.enabled {
        Some(Mode::Real)
    } else {
        None
    }
}

/// Whether a config change needs the bars re-created (rather than redrawn).
fn same_bars(a: &TaskbarCfg, b: &TaskbarCfg) -> bool {
    a.monitors == b.monitors && a.shape == b.shape && a.edge == b.edge && a.height_dip() == b.height_dip() && a.gap_dip() == b.gap_dip() && a.icon_scale() == b.icon_scale()
}

/// Work queued while the host was busy.
enum Deferred {
    Sync(Box<Config>, RenderDevice, EventSender),
    Foreground,
    Displays,
    Shutdown,
    Clock,
    /// A dock's resize animation ended (its raw HWND).
    AnimDone(isize),
    /// Windows reported a battery or power source change.
    Battery,
    /// The microphone was muted or unmuted, or is another one now.
    Mic,
    /// The volume changed (level, muted), or the speaker may be another
    /// one (`None`: read it again).
    Sound(Option<(f32, bool)>),
    /// Windows' own taskbar pins changed.
    Pins,
    /// The network connection changed.
    Net,
    /// A shell hook message (code, lParam).
    Shell(usize, isize),
    /// A window was cloaked or uncloaked.
    Window(isize),
    /// A flyout asked to close (its raw HWND).
    Close(isize),
    /// An app added, changed or removed a tray icon.
    Tray,
    /// Explorer made a taskbar (it restarted), or changed the work area.
    Explorer,
    /// Every notification Windows holds.
    Notifications(Vec<NotifItem>),
    /// Win and a digit (the app, and whether for a new window).
    Number(usize, bool),
    /// A VSync dock animation frame beat (`WM_APP_FRAME`).
    Frame,
}

thread_local! {
    static HOST: RefCell<Option<Host>> = const { RefCell::new(None) };
    /// True while the host runs; see the module notes.
    static BUSY: Cell<bool> = const { Cell::new(false) };
    static QUEUE: RefCell<VecDeque<Deferred>> = const { RefCell::new(VecDeque::new()) };
    /// Whether our bar is replacing Windows' (readable while busy).
    static ENABLED: Cell<bool> = const { Cell::new(false) };
    /// Active recovery marker for the current Real-mode host (readable while busy).
    static ACTIVE_MARKER: Cell<Option<Marker>> = const { Cell::new(None) };
    /// True once emergency shutdown restored Windows' taskbar while `HOST` was busy.
    static EMERGENCY_RESTORED: Cell<bool> = const { Cell::new(false) };
    /// Re-entrancy guard while `emergency_shutdown` is running.
    static EMERGENCY_ACTIVE: Cell<bool> = const { Cell::new(false) };
    /// Whether the island is paused, as `App` last said; the dock menu's
    /// "Pause notch" line reads it.
    static PAUSED: Cell<bool> = const { Cell::new(false) };
    /// The shell hook's message id (0 until registered; readable while busy).
    static SHELL_MSG: Cell<u32> = const { Cell::new(0) };
    /// Snapshot of bar-0 task button screen rects and window->group mapping so
    /// synchronous `HSHELL_GETMINRECT` can be serviced while `HOST` is busy.
    static MIN_RECTS: RefCell<buttons::MinRectCache> = RefCell::new(buttons::MinRectCache::default());
    /// The notifications as last reported, for a dock started later.
    static NOTES: RefCell<Vec<NotifItem>> = const { RefCell::new(Vec::new()) };
    /// What Explorer broadcasts when it has made its taskbar.
    static CREATED_MSG: u32 = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
}

/// Win+X: Windows' quick link menu, what its own Start gives on a right-click.
const WIN_X: [u16; 2] = [VK_LWIN.0, b'X' as u16];

/// What a right-click on the dock opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RightMenu {
    WinX,
    Task(usize),
    Tray(usize),
    Nothing,
    Dock,
}

/// Where dock `i` of the docks `before` (their keys, in order) is among
/// those `now`: `None` when it is gone, or never was.
fn reindex(before: &[isize], now: &[isize], i: usize) -> Option<usize> {
    let key = before.get(i)?;
    now.iter().position(|k| k == key)
}

/// The button a waiting aim timer is for, if its dock is still there.
fn live_aim(aim: Option<(usize, usize)>, bars: usize) -> Option<(usize, usize)> {
    aim.filter(|&(b, _)| b < bars)
}

fn right_menu(hit: Option<BarHit>) -> RightMenu {
    match hit {
        Some(BarHit::Start) => RightMenu::WinX,
        Some(BarHit::Task(g)) => RightMenu::Task(g),
        Some(BarHit::Tray(k)) => RightMenu::Tray(k),
        Some(BarHit::More) => RightMenu::Nothing,
        _ => RightMenu::Dock,
    }
}

/// Explorer's taskbar may have changed: it is new, or the space it holds is.
fn is_explorer_news(msg: u32, wp: WPARAM) -> bool {
    (msg != 0 && msg == CREATED_MSG.with(|m| *m))
        || (msg == WM_SETTINGCHANGE && wp.0 as u32 == SPI_SETWORKAREA.0)
        || (msg == WM_APP_APPBAR && wp.0 as u32 == ABN_POSCHANGED)
}

/// Reconciles `current` (`TaskList::active()`) when a foreground or minimize
/// WinEvent arrives, returning the updated active task `Option<isize>`.
///
/// - If `front` is a tracked, non-minimized task window (and not one of ours),
///   it becomes active.
/// - Otherwise (Islet window, popup, overlay, Start/Search, or unrelated
///   foreground window), preserve `current` unless `current` itself is
///   genuinely minimized, in which case clear it to `None`.
fn reconcile_active(
    current: Option<isize>,
    current_minimised: bool,
    front: Option<isize>,
    front_is_ours: bool,
    front_is_task: bool,
    front_minimised: bool,
) -> Option<isize> {
    if let Some(h) = front
        && !front_is_ours
        && front_is_task
        && !front_minimised
    {
        return Some(h);
    }
    if current.is_some() && current_minimised {
        return None;
    }
    current
}

/// Shared VSync-paced `dt` driver for dock animations on `Host`.
#[derive(Default)]
struct DockAnim {
    /// Active `DwmFlush` beat and the bar HWND it posts `WM_APP_FRAME` to.
    frames: Option<(isize, crate::ui::glide::Frames)>,
    /// Timestamp of the previous tick (or animation start).
    last_tick: Option<Instant>,
    /// Diagnostic counters for the current animation run (transition-only logging).
    run_frames: u32,
    run_repaints: u32,
}

impl DockAnim {
    fn start(&mut self, hwnd: isize) {
        if self.frames.as_ref().is_some_and(|(h, _)| *h == hwnd) {
            return;
        }
        self.frames = Some((hwnd, crate::ui::glide::Frames::start(hwnd, WM_APP_FRAME)));
        self.last_tick = Some(Instant::now());
        self.run_frames = 0;
        self.run_repaints = 0;
        log::debug(&format!("dockanim: start frames hwnd=0x{:X}", hwnd as usize));
    }

    fn stop(&mut self) {
        if self.frames.is_some() {
            log::debug(&format!("dockanim: stop frames={} repaints={}", self.run_frames, self.run_repaints));
        }
        self.frames = None;
        self.last_tick = None;
        self.run_frames = 0;
        self.run_repaints = 0;
    }

    fn is_running(&self) -> bool {
        self.frames.is_some()
    }

    fn take_dt(&mut self, now: Instant) -> f32 {
        self.last_tick
            .replace(now)
            .map_or(1.0 / 60.0, |prev| now.saturating_duration_since(prev).as_secs_f32())
            .clamp(0.0, bar::MAX_ANIM_DT)
    }

    fn rebind(&mut self, first_hwnd: Option<isize>) {
        if self.frames.is_none() {
            return;
        }
        match first_hwnd {
            Some(h) if self.frames.as_ref().is_some_and(|(old, _)| *old != h) => {
                self.frames = Some((h, crate::ui::glide::Frames::start(h, WM_APP_FRAME)));
            }
            None => self.stop(),
            _ => {}
        }
    }

    fn on_frame_done(&mut self, keep_running: bool) {
        if keep_running {
            if let Some((_, f)) = &self.frames {
                f.done();
            }
        } else {
            self.stop();
        }
    }
}

struct Host {
    mode: Mode,
    /// Resolved once per start, before Windows' bar is hidden.
    side: Side,
    cfg: TaskbarCfg,
    theme: Theme,
    dev: RenderDevice,
    tx: EventSender,
    text: TextCache,
    bars: Vec<Bar>,
    /// What to put back in Windows (Real mode, once Windows' bar is hidden).
    marker: Option<Marker>,
    /// Keeps Windows' taskbar hidden meanwhile.
    keeper: Option<explorer::Keeper>,
    watchdog: Option<Watchdog>,
    /// Windows' main taskbar window as last hidden: another one means
    /// Explorer restarted.
    explorer: Option<isize>,
    /// Looks left at a restarted Explorer (see `TIMER_EXPLORER`).
    explorer_looks: u32,
    /// Looks left for tray icons of an app End task ended.
    dead_looks: u32,
    work_guard: workarea::Guard,
    /// The strips our docks last kept from maximised windows.
    held: Vec<RectI>,
    /// The strips our docks last kept, so the island hears only of changes.
    kept: Vec<RectI>,
    /// The bar (raw HWND) and part under the pointer.
    hover: Option<(isize, BarHit)>,
    /// Whether the microphone is muted; `None` without one.
    mic: Option<bool>,
    /// The speaker as its button last showed it; `None` without one.
    sound: Option<Sound>,
    /// The keyboard language as last drawn; `None` with only one.
    lang: Option<lang::LangLabel>,
    /// (percent, charging) as last drawn; `None` without a battery.
    battery: Option<(u8, bool)>,
    /// Windows' quick settings had focus as the battery was pressed.
    quick_was_open: bool,
    /// Whether Windows' Search was open when its button was pressed.
    search_was_open: bool,
    /// Start was open when the button went down (that press closed it).
    start_was_open: bool,
    /// The network as its button last showed it.
    net: Net,
    /// The network's speed, while its popup shows.
    speed: Option<net::Speed>,
    /// The speed that always shows, when it is on.
    live: Option<net::Live>,
    /// Battery and power source notifications, on the first bar.
    power: Vec<HPOWERNOTIFY>,
    /// Running windows and pins, grouped into buttons.
    tasks: TaskList,
    /// The window in front when last looked at.
    front: Option<isize>,
    /// The app a language picked on the dock goes to.
    lang_target: isize,
    /// The bar (raw HWND) the shell hook reports to.
    watching: Option<isize>,
    icons: icons::IconCache,
    flyout: Option<buttons::OpenFlyout>,
    /// The last flyout to close, which bar it was on, and when (ms since boot).
    last_close: Option<(flyout::FlyoutKind, usize, u64)>,
    /// When a right click went to an icon in the "^" flyout (ms since boot):
    /// its menu is coming.
    tray_menu: Option<u64>,
    /// Closed flyouts still fading out.
    fading: Vec<flyout::Flyout>,
    /// Receives apps' tray icons while ours replaces Windows' bar.
    tray: Option<tray::host::TrayHost>,
    tray_view: traybar::TrayView,
    /// The label naming what the pointer rests on.
    tip: tip::Tip,
    /// Previews of an app's windows.
    peek: Option<peek::Peek>,
    /// The previews on their way out.
    peek_out: Option<peek::Peek>,
    /// Where the pointer was as it came onto the button it is on (screen px).
    aim: Option<(i32, i32)>,
    /// A button crossed on the way to the previews (bar, group): it shows
    /// its own only if the pointer stays on it.
    aim_wait: Option<(usize, usize)>,
    /// Where the pointer was when that wait began.
    aim_from: (i32, i32),
    badges: badges::Badges,
    /// The screen (monitor id) each window is on.
    screens: HashMap<isize, String>,
    /// A button held down, or dragged.
    press: Option<drag::Press>,
    /// A press on an icon in the "^" flyout.
    flyout_press: Option<drag::FlyoutPress>,
    /// Something dragged over the dock from elsewhere.
    over: drop::DragOver,
    /// Win+1 to 9, while ours replaces Windows' taskbar.
    number_keys: Option<numkeys::NumberKeys>,
    /// Shared VSync-paced animation driver for dock animations.
    dock_anim: DockAnim,
}

/// Runs `f` on the host unless it is already running; `None` when busy.
fn enter<R>(f: impl FnOnce(&mut Option<Host>) -> R) -> Option<R> {
    if BUSY.get() {
        return None;
    }
    BUSY.set(true);
    let r = HOST.with_borrow_mut(f);
    ENABLED.set(HOST.with_borrow(|h| h.as_ref().is_some_and(|h| h.mode == Mode::Real)));
    BUSY.set(false);
    while let Some(job) = QUEUE.with_borrow_mut(|q| q.pop_front()) {
        run(job);
    }
    Some(r)
}

fn run(job: Deferred) {
    if BUSY.get() {
        QUEUE.with_borrow_mut(|q| q.push_back(job));
        return;
    }
    enter(|slot| match job {
        Deferred::Sync(cfg, dev, tx) => sync_slot(slot, &cfg, &dev, &tx),
        Deferred::Foreground => slot.iter_mut().for_each(Host::on_foreground),
        Deferred::Displays => slot.iter_mut().for_each(Host::on_displays_changed),
        Deferred::Shutdown => drop(slot.take()),
        Deferred::Clock => slot.iter_mut().for_each(Host::tick),
        Deferred::AnimDone(key) => slot.iter_mut().for_each(|h| h.on_anim_done(key)),
        Deferred::Battery => slot.iter_mut().for_each(Host::refresh_battery),
        Deferred::Mic => slot.iter_mut().for_each(Host::refresh_mic),
        Deferred::Sound(now) => slot.iter_mut().for_each(|h| h.refresh_sound(now)),
        Deferred::Shell(code, lp) => slot.iter_mut().for_each(|h| h.on_shell(code, lp)),
        Deferred::Window(w) => slot.iter_mut().for_each(|h| h.on_window(w)),
        Deferred::Close(w) => slot.iter_mut().for_each(|h| h.on_close(w)),
        Deferred::Tray => slot.iter_mut().for_each(Host::on_tray_changed),
        Deferred::Explorer => slot.iter_mut().for_each(Host::check_explorer),
        Deferred::Notifications(all) => slot.iter_mut().for_each(|h| h.on_notifications(&all)),
        Deferred::Number(n, new) => slot.iter_mut().for_each(|h| {
            if n == numkeys::WIN_START_SIGNAL {
                h.toggle_start_active();
            } else {
                h.on_number(n, new);
            }
        }),
        Deferred::Pins => slot.iter_mut().for_each(Host::on_windows_pins),
        Deferred::Net => slot.iter_mut().for_each(Host::on_net_changed),
        Deferred::Frame => slot.iter_mut().for_each(Host::on_anim_frame),
    });
}

/// Starts, changes or stops the taskbar to match `cfg.taskbar`.
pub fn sync(cfg: &Config, dev: &RenderDevice, tx: &EventSender) {
    run(Deferred::Sync(Box::new(cfg.clone()), dev.clone(), tx.clone()));
}

fn sync_slot(slot: &mut Option<Host>, cfg: &Config, dev: &RenderDevice, tx: &EventSender) {
    let want = mode_of(&cfg.taskbar);
    if let Some(h) = slot.as_mut()
        && Some(h.mode) == want
        && same_bars(&h.cfg, &cfg.taskbar)
    {
        let pins_changed = h.cfg.pinned != cfg.taskbar.pinned;
        h.cfg = cfg.taskbar.clone();
        PACE.with(|p| p.set(h.cfg.speed.pace()));
        h.bars.iter_mut().for_each(|b| b.visual.set_pace(h.cfg.speed.pace()));
        if pins_changed {
            h.load_pins();
        }
        h.set_theme(cfg.active_theme());
        h.lang = shown_lang(h.cfg.language);
        h.refresh_tray();
        if h.flyout.as_ref().is_some_and(|f| f.flyout.kind == flyout::FlyoutKind::TrayOverflow && !h.bar_has_tray(f.bar)) {
            h.close_flyout();
        }
        h.arm_live_speed();
        h.redraw_all();
        h.keep_space();
        h.refresh_hiding();
        return;
    }
    // Dropping the old host takes its bars down and gives Windows' bar back.
    drop(slot.take());
    *slot = want.and_then(|mode| Host::start(mode, cfg, dev, tx));
}

/// Events the bar reacts to.
pub fn on_event(e: &AppEvent) {
    match e {
        AppEvent::TrayChanged => run(Deferred::Tray),
        AppEvent::MicMuted(_) => run(Deferred::Mic),
        AppEvent::AudioDeviceChanged => {
            run(Deferred::Mic);
            run(Deferred::Sound(None));
        }
        AppEvent::Volume { level, muted } => run(Deferred::Sound(Some((*level, *muted)))),
        AppEvent::Notifications(all) => {
            // An app turned off in Windows gets no badge either.
            use crate::notifications::windows_settings::{Allowed, for_app};
            let all: Vec<NotifItem> = all.iter().filter(|i| for_app(&i.aumid) != Allowed::Nothing).cloned().collect();
            NOTES.with_borrow_mut(|n| *n = all.clone());
            run(Deferred::Notifications(all));
        }
        _ => {}
    }
}

/// The foreground window changed.
pub fn on_foreground() {
    run(Deferred::Foreground);
}

/// Monitors were added, removed, moved or rescaled.
pub fn on_displays_changed() {
    run(Deferred::Displays);
}

/// Takes the bars down and gives Windows' taskbar back.
pub fn shutdown() {
    run(Deferred::Shutdown);
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum EmergencyAction {
    SkipReentrant,
    SyncShutdown,
    DeferredAndRestore(Marker),
    DeferredOnly,
}

fn plan_emergency_shutdown(
    emergency_active: bool,
    busy: bool,
    real_mode_active: bool,
    already_restored: bool,
    marker: Option<Marker>,
) -> EmergencyAction {
    if emergency_active {
        return EmergencyAction::SkipReentrant;
    }
    if !busy {
        return EmergencyAction::SyncShutdown;
    }
    if real_mode_active && !already_restored
        && let Some(m) = marker
    {
        EmergencyAction::DeferredAndRestore(m)
    } else {
        EmergencyAction::DeferredOnly
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum DropRestoreAction {
    None,
    FullRestore(Marker),
    WorkAreaFallbackOnly,
}

fn plan_drop_restore(is_real: bool, already_restored: bool, marker: Option<Marker>, has_held_workarea: bool) -> DropRestoreAction {
    if !is_real {
        return DropRestoreAction::None;
    }
    if already_restored {
        if has_held_workarea { DropRestoreAction::WorkAreaFallbackOnly } else { DropRestoreAction::None }
    } else {
        match marker {
            Some(m) => DropRestoreAction::FullRestore(m),
            None => DropRestoreAction::None,
        }
    }
}

/// Idempotent synchronous recovery for `WM_ENDSESSION` (`ENDSESSION_CLOSEAPP`).
/// Runs full `shutdown()` when idle, or restores Windows' taskbar directly
/// without borrowing `HOST` when `BUSY` is set.
pub fn emergency_shutdown() {
    let active = EMERGENCY_ACTIVE.get();
    let busy = BUSY.get();
    let real_mode_active = ENABLED.get() || ACTIVE_MARKER.get().is_some();
    let already_restored = EMERGENCY_RESTORED.get();
    let marker = if busy && real_mode_active && !already_restored {
        ACTIVE_MARKER.get().or_else(explorer::read_marker)
    } else {
        None
    };
    let action = plan_emergency_shutdown(active, busy, real_mode_active, already_restored, marker);
    if action == EmergencyAction::SkipReentrant {
        return;
    }
    struct ResetActive;
    impl Drop for ResetActive {
        fn drop(&mut self) {
            EMERGENCY_ACTIVE.set(false);
        }
    }
    EMERGENCY_ACTIVE.set(true);
    let _guard = ResetActive;
    match action {
        EmergencyAction::SkipReentrant => {}
        EmergencyAction::SyncShutdown => {
            shutdown();
        }
        EmergencyAction::DeferredAndRestore(m) => {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Shutdown));
            EMERGENCY_RESTORED.set(true);
            ACTIVE_MARKER.set(None);
            explorer::disarm_keeper();
            explorer::restore(&m, &[]);
        }
        EmergencyAction::DeferredOnly => {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Shutdown));
        }
    }
}

/// Whether our bar is replacing Windows' right now (not a preview).
pub fn enabled() -> bool {
    ENABLED.get()
}

/// Tells the dock whether the island is paused (App on the UI thread).
pub fn set_paused(paused: bool) {
    PAUSED.with(|p| p.set(paused));
}

/// Whether the island is paused, as `App` last said.
pub(super) fn paused() -> bool {
    PAUSED.with(|p| p.get())
}

/// Services synchronous `HSHELL_GETMINRECT` while `BUSY == true` using the
/// reentrancy-safe `MIN_RECTS` snapshot without borrowing `HOST`.
fn handle_busy_min_rect(hwnd: HWND, lp: LPARAM) -> Option<LRESULT> {
    let is_bar = MIN_RECTS.with(|cell| cell.try_borrow().map(|c| c.contains_bar(hwnd.0 as isize)));
    match is_bar {
        Ok(false) => return None,
        Ok(true) => {}
        Err(_) => {
            log::debug("restorediag: min_rect(busy_cache) cache borrowed -> LRESULT(0)");
            return Some(LRESULT(0));
        }
    }
    let res = buttons::apply_min_rect(lp.0, "busy_cache", |w| {
        MIN_RECTS.with(|cell| match cell.try_borrow() {
            Ok(cache) => cache.lookup(w),
            Err(_) => buttons::MinRectLookup::NoBars,
        })
    });
    Some(res)
}

/// Window procedure hook for every taskbar window.
pub fn route(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    if BUSY.get() {
        if msg == WM_TIMER && wp.0 == TIMER_CLOCK {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Clock));
            return Some(LRESULT(0));
        }
        if msg == WM_APP_ANIM_DONE {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::AnimDone(hwnd.0 as isize)));
            return Some(LRESULT(0));
        }
        if msg == WM_POWERBROADCAST && wp.0 as u32 == PBT_POWERSETTINGCHANGE {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Battery));
            return Some(LRESULT(0));
        }
        if msg != 0 && msg == SHELL_MSG.get() {
            if wp.0 as u32 == HSHELL_GETMINRECT {
                return handle_busy_min_rect(hwnd, lp);
            }
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Shell(wp.0, lp.0)));
            return Some(LRESULT(0));
        }
        if msg == WM_APP_TASKS {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Window(wp.0 as isize)));
            return Some(LRESULT(0));
        }
        if msg == WM_APP_NET {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Net));
            return Some(LRESULT(0));
        }
        if msg == WM_APP_PINS {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Pins));
            return Some(LRESULT(0));
        }
        if msg == WM_APP_FRAME {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Frame));
            return Some(LRESULT(0));
        }
        if msg == WM_APP_NUMBER {
            if wp.0 == numkeys::WIN_START_SIGNAL {
                log::debug(&format!(
                    "startdiag: t={}ms WIN_START_SIGNAL queued (BUSY=true) {}",
                    flyout::diag_tick(),
                    flyout::diag_fg_summary()
                ));
            }
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Number(wp.0, lp.0 != 0)));
            return Some(LRESULT(0));
        }
        if is_explorer_news(msg, wp) {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Explorer));
            return Some(LRESULT(0));
        }
        if msg == WM_CLOSE {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Close(hwnd.0 as isize)));
            return Some(LRESULT(0));
        }
        return None;
    }
    enter(|slot| slot.as_mut().and_then(|h| h.on_message(hwnd, msg, wp, lp))).flatten()
}

/// Client point from a mouse message's lParam (signed 16-bit halves).
fn point(lp: LPARAM) -> (i32, i32) {
    (i32::from(lp.0 as u16 as i16), i32::from((lp.0 >> 16) as u16 as i16))
}

impl Host {
    /// Builds the bars; in Real mode hides Windows' bar first. `None` (with
    /// Windows' bar given back) when no bar could be made.
    fn start(mode: Mode, cfg: &Config, dev: &RenderDevice, tx: &EventSender) -> Option<Host> {
        PACE.with(|p| p.set(cfg.taskbar.speed.pace()));
        let mut h = Host {
            mode,
            side: geometry::resolve_side(cfg.taskbar.edge, explorer::windows_side()),
            cfg: cfg.taskbar.clone(),
            theme: cfg.active_theme().clone(),
            dev: dev.clone(),
            tx: tx.clone(),
            text: TextCache::default(),
            bars: Vec::new(),
            marker: None,
            keeper: None,
            watchdog: None,
            explorer: None,
            explorer_looks: 0,
            dead_looks: 0,
            work_guard: workarea::Guard::default(),
            held: Vec::new(),
            kept: Vec::new(),
            hover: None,
            mic: mic_muted(),
            sound: speaker(),
            lang: shown_lang(cfg.taskbar.language),
            battery: crate::controls::system::battery(),
            quick_was_open: false,
            search_was_open: false,
            start_was_open: false,
            net: net::link(),
            speed: None,
            live: None,
            power: Vec::new(),
            tasks: TaskList::new(),
            front: None,
            lang_target: 0,
            watching: None,
            icons: icons::IconCache::default(),
            flyout: None,
            last_close: None,
            tray_menu: None,
            fading: Vec::new(),
            tray: None,
            tray_view: traybar::TrayView::default(),
            tip: tip::Tip::default(),
            peek: None,
            peek_out: None,
            aim: None,
            aim_wait: None,
            aim_from: (0, 0),
            badges: badges::Badges::default(),
            screens: HashMap::new(),
            press: None,
            flyout_press: None,
            over: drop::DragOver::default(),
            number_keys: None,
            dock_anim: DockAnim::default(),
        };
        if mode == Mode::Real {
            // The watchdog first: from the moment Windows' bar is hidden,
            // something outside this process can put it back.
            h.watchdog = watchdog::spawn().map_err(|e| log::debug(&format!("taskbar: {e}"))).ok();
            h.marker = explorer::hide().map_err(|e| log::debug(&format!("taskbar: {e}"))).ok();
            ACTIVE_MARKER.set(h.marker);
            // Only with a marker: without one nothing could bring it back.
            h.keeper = h.marker.and_then(|_| explorer::Keeper::start());
        }
        h.explorer = explorer::explorer_main_tray().map(|t| t.0 as isize);
        h.add_bars(geometry::wanted_monitors(&monitors::enumerate(), h.cfg.monitors));
        if h.bars.is_empty() {
            log::debug("taskbar: no bar could be created; leaving Windows' taskbar as it was");
            return None; // Drop gives Windows' bar back.
        }
        h.keep_space();
        h.load_pins();
        h.watch_tasks();
        for w in winwatch::enum_tasks() {
            h.tasks.upsert(w);
        }
        h.tasks.set_active(winwatch::foreground());
        log::debug(&format!("taskbar: watching windows, {} buttons", h.tasks.groups().len()));
        h.log_task_groups("startup");
        // A preview shows the real icons too: everything still reaches
        // Windows' own bar.
        h.start_tray();
        NOTES.with_borrow(|n| h.badges.update(n));
        h.redraw_all();
        h.refresh_hiding();
        h.arm_clock();
        h.arm_live_speed();
        h.watch_power();
        Some(h)
    }

    /// Starts receiving tray icons, then asks running apps to add theirs
    /// again (as when Explorer restarts).
    fn start_tray(&mut self) {
        match tray::host::TrayHost::start(self.tx.clone()) {
            Ok(t) => {
                self.tray = Some(t);
                self.place_tray();
                unsafe {
                    let _ = PostMessageW(Some(HWND_BROADCAST), CREATED_MSG.with(|m| *m), WPARAM(0), LPARAM(0));
                }
                if let Some(t) = &self.tray {
                    t.adopt_missing_later();
                }
            }
            Err(e) => log::debug(&format!("taskbar: no tray icons: {e}")),
        }
    }

    /// Our tray window stands where the primary monitor's bar is.
    fn place_tray(&self) {
        let primary = self.bars.iter().find(|b| b.monitor.primary).or(self.bars.first());
        if let (Some(t), Some(b)) = (&self.tray, primary) {
            t.set_frame(b.on_screen());
        }
    }

    fn on_tray_changed(&mut self) {
        let was = self.mic_button();
        self.refresh_tray();
        self.refresh_overflow();
        if self.mic_button() != was {
            // On every screen's dock.
            return self.redraw_all();
        }
        self.redraw_tray_bars();
    }

    fn add_bars(&mut self, mons: Vec<MonitorInfo>) {
        for m in mons {
            match Bar::new(&self.dev, &m, &self.cfg, self.side) {
                Ok(mut b) => {
                    if let Err(e) = b.visual.set_theme(&self.theme) {
                        log::debug(&format!("taskbar theme failed: {e}"));
                    }
                    self.bars.push(b);
                }
                Err(e) => log::debug(&format!("taskbar bar for {} failed: {e}", m.id)),
            }
        }
    }

    /// Maximised windows get the space Windows' hidden taskbar held, except
    /// the strip of a dock that stays. One that hides leaves them all of it.
    fn keep_space(&mut self) {
        if self.mode != Mode::Real {
            return;
        }
        let stays = self.cfg.keeps_room();
        // Windows keeps a staying dock's strip itself; only if it refuses
        // do we set the work area for that dock (issue #11's flicker).
        for b in &mut self.bars {
            b.appbar = appbar::apply(b.hwnd, b.side, b.appbar, stays.then_some(b.area));
        }
        let ours: Vec<RectI> = self.bars.iter().filter_map(|b| b.appbar).collect();
        let here: Vec<RectI> = self.bars.iter().filter(|b| stays && b.appbar.is_none()).map(|b| b.area).collect();
        let mut gone = explorer::hidden_tray_rects();
        gone.append(&mut self.held);
        let now = buttons::now_ms();
        let held_back = workarea::keep(&gone, &here, &ours, &mut self.work_guard, now);
        let kept: Vec<RectI> = ours.iter().chain(&here).copied().collect();
        self.held = here;
        // The island sits below a dock along the top, so it looks again.
        if kept != self.kept {
            self.kept = kept;
            self.tx.send(AppEvent::WorkArea);
        }
        if held_back && let Some(b) = self.bars.first() {
            let wait = self.work_guard.opens_in(now).max(1).min(u32::MAX as u64) as u32;
            unsafe {
                SetTimer(Some(b.hwnd), TIMER_SPACE, wait, None);
            }
        }
    }

    /// Hides Explorer's taskbar again when it restarted (it then made a new
    /// one), and keeps the space it held free.
    fn check_explorer(&mut self) {
        let now = explorer::explorer_main_tray().map(|t| t.0 as isize);
        if now.is_some() && now != self.explorer {
            log::debug("taskbar: Explorer restarted");
            self.explorer = now;
            self.explorer_looks = EXPLORER_LOOKS;
            // The app bars it kept went with the old one.
            for b in &mut self.bars {
                if b.appbar.take().is_some() {
                    appbar::remove(b.hwnd);
                }
            }
            // The marker on disk still says what to put back.
            if self.mode == Mode::Real {
                let hidden = explorer::hide().map_err(|e| log::debug(&format!("taskbar: {e}"))).ok();
                if hidden.is_some() && self.marker.is_none() {
                    self.marker = hidden;
                }
                if let Some(m) = self.marker.or(hidden) {
                    ACTIVE_MARKER.set(Some(m));
                }
                self.keeper = hidden.and_then(|_| explorer::Keeper::start());
            }
            if let Some(t) = &self.tray {
                t.ensure_first();
                t.adopt_missing_later();
            }
            if let Some(b) = self.bars.first() {
                unsafe {
                    SetTimer(Some(b.hwnd), TIMER_EXPLORER, EXPLORER_MS, None);
                }
            }
        }
        self.keep_space();
    }

    /// Looks for the tray icons of an app End task ended, a few times.
    fn sweep_tray_soon(&mut self, hwnd: HWND) {
        self.dead_looks = DEAD_LOOKS;
        unsafe {
            SetTimer(Some(hwnd), TIMER_DEAD, DEAD_MS, None);
        }
    }

    fn on_dead_timer(&mut self, hwnd: HWND) {
        self.dead_looks = self.dead_looks.saturating_sub(1);
        if self.dead_looks == 0 {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_DEAD);
            }
        }
        self.sweep_tray();
    }

    /// A restarted Explorer shows its taskbar at some point while starting.
    fn on_explorer_timer(&mut self, hwnd: HWND) {
        self.explorer_looks = self.explorer_looks.saturating_sub(1);
        if self.explorer_looks == 0 {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_EXPLORER);
            }
        }
        if self.mode == Mode::Real {
            explorer::rehide();
        }
        if let Some(t) = &self.tray {
            t.ensure_first();
        }
        self.keep_space();
    }

    fn set_theme(&mut self, t: &Theme) {
        self.theme = t.clone();
        for b in &mut self.bars {
            if let Err(e) = b.visual.set_theme(t) {
                log::debug(&format!("taskbar theme failed: {e}"));
            }
        }
    }

    fn scene(&mut self, i: usize) -> BarScene {
        let hwnd = self.bars[i].hwnd;
        let tasks = self.task_cells(i);
        let (tray, chevron) = self.tray_scene(i);
        BarScene {
            clock: self.cfg.clock.then(|| if self.side.is_vertical() { clock::clock_text_short() } else { clock::clock_text() }),
            accent: self.theme.accent,
            hover: self.hover.filter(|(h, _)| *h == hwnd.0 as isize).map(|(_, p)| p),
            search: self.cfg.search,
            mic: self.mic_button(),
            lang: self.lang.clone(),
            start_logo: self.cfg.start_logo,
            start: self.cfg.start,
            battery: self.battery,
            net: self.cfg.network.then_some(self.net),
            net_rates: self.live.as_ref().map(|l| l.rates),
            sound: self.sound.filter(|_| self.cfg.sound),
            quick: self.cfg.quick.shows(self.battery.is_some()),
            tasks,
            tray,
            chevron,
            desktop: self.cfg.desktop,
            desktop_line: self.cfg.desktop_line,
        }
    }

    /// Publishes the latest bar-0 button screen rects and window group map so
    /// synchronous `HSHELL_GETMINRECT` calls can be answered while `BUSY` is set.
    fn sync_min_rect_cache(&self) {
        let cache = self.build_min_rect_cache();
        MIN_RECTS.with(|c| {
            if let Ok(mut slot) = c.try_borrow_mut() {
                *slot = cache;
            }
        });
    }

    /// Draws dock `i`; one that is tucked away is drawn when it comes out.
    pub(super) fn redraw(&mut self, i: usize) {
        if self.bars.get(i).is_none_or(|b| b.hiding.place() != Place::Out) {
            return;
        }
        let scene = self.scene(i);
        self.bars[i].draw(&self.dev, &self.text, &self.theme, scene);
        if i == 0 {
            self.sync_min_rect_cache();
        }
        if self.bars[i].has_animations() {
            self.start_dock_anim();
        }
        if self.main_bar() == Some(i) {
            self.publish_tray_rects_for(Some(i));
        }
    }

    fn redraw_all(&mut self) {
        for i in 0..self.bars.len() {
            self.redraw(i);
        }
        if self.bars.first().is_none_or(|b| b.hiding.place() != Place::Out) {
            self.sync_min_rect_cache();
        }
    }

    /// One-shot timer for the next minute; re-armed on every tick.
    fn arm_clock(&self) {
        if let Some(b) = self.bars.first() {
            unsafe {
                SetTimer(Some(b.hwnd), TIMER_CLOCK, clock::delay_now(), None);
                SetTimer(Some(b.hwnd), TIMER_LANG_WATCH, LANG_WATCH_MS, None);
            }
        }
    }

    /// Battery and power source changes, reported to the first bar.
    fn watch_power(&mut self) {
        self.unwatch_power();
        let Some(b) = self.bars.first() else { return };
        for guid in [&GUID_BATTERY_PERCENTAGE_REMAINING, &GUID_ACDC_POWER_SOURCE] {
            match unsafe { RegisterPowerSettingNotification(HANDLE(b.hwnd.0), guid, DEVICE_NOTIFY_WINDOW_HANDLE) } {
                Ok(h) => self.power.push(h),
                Err(e) => log::debug(&format!("taskbar battery watch failed: {e}")),
            }
        }
    }

    fn unwatch_power(&mut self) {
        for h in self.power.drain(..) {
            unsafe {
                let _ = UnregisterPowerSettingNotification(h);
            }
        }
    }

    /// The microphone's button, when this PC has one and it is on.
    fn mic_button(&self) -> Option<Mic> {
        let muted = self.mic.filter(|_| self.cfg.mic)?;
        Some(Mic { muted, in_use: self.tray_view.mic_use.is_some() })
    }

    fn refresh_mic(&mut self) {
        let now = mic_muted();
        if now != self.mic {
            self.mic = now;
            self.refresh_tray();
            self.redraw_all();
        }
    }

    /// Redraws only when the speaker's glyph would change.
    fn refresh_sound(&mut self, now: Option<(f32, bool)>) {
        self.update_sound_tip(now);
        let now = match now {
            Some((level, muted)) => Some(Sound::of(level, muted)),
            None => speaker(),
        };
        if now != self.sound {
            self.sound = now;
            self.redraw_all();
        }
    }

    /// Redraws only when the battery changed (its cell can come or go).
    fn refresh_battery(&mut self) {
        let now = crate::controls::system::battery();
        if now != self.battery {
            self.battery = now;
            self.redraw_all();
        }
    }

    /// The keyboard language may have changed: draw it again if so.
    fn refresh_lang(&mut self) {
        let now = shown_lang(self.cfg.language);
        if now != self.lang {
            self.lang = now;
            self.redraw_all();
        }
    }

    fn tick(&mut self) {
        // Explorer may have taken its strip back without a word.
        self.keep_space();
        self.battery = crate::controls::system::battery();
        self.lang = shown_lang(self.cfg.language);
        // Signal bars change without a word from Windows.
        self.net = net::link();
        self.redraw_all();
        self.arm_clock();
    }

    fn on_foreground(&mut self) {
        // Explorer can show its bar again (e.g. around the Start menu).
        if self.mode == Mode::Real {
            explorer::rehide();
        }
        if let Some(t) = &self.tray {
            t.ensure_first();
        }
        self.check_explorer();
        self.refresh_hiding();
        self.keep_search_clear();
        // Also called as the front window moves: the rest is only for a new one.
        let front = winwatch::foreground();
        // Reconcile `TaskList::active()` on every foreground/minimize WinEvent
        // so title-bar minimize/restore updates focus animations even when
        // `HSHELL_WINDOWACTIVATED` is delayed or omitted.
        let current = self.tasks.active();
        let front_is_ours = front.is_some_and(|h| self.is_ours(h));
        let front_is_task = !front_is_ours && front.is_some_and(|h| self.tasks.window(h).is_some());
        let front_minimised = front_is_task && front.is_some_and(winwatch::is_minimised);
        let current_minimised = match current {
            Some(a) if Some(a) == front => front_minimised || (!front_is_task && winwatch::is_minimised(a)),
            Some(a) => winwatch::is_minimised(a),
            None => false,
        };
        let next_active = reconcile_active(current, current_minimised, front, front_is_ours, front_is_task, front_minimised);
        if next_active != current {
            self.update_tasks(|t| t.set_active(next_active));
            if next_active.is_some() {
                self.saw_active();
            }
        }
        if front != self.front {
            let prev_front = self.front;
            log::debug(&format!(
                "startdiag: t={}ms on_foreground prev={prev_front:?} new={front:?} start_open={} fading={} {}",
                flyout::diag_tick(),
                self.flyout.as_ref().is_some_and(|f| f.is_start()),
                self.fading.len(),
                flyout::diag_fg_summary()
            ));
            self.front = front;
            let open_kind = self.flyout.as_ref().map(|f| &f.flyout.kind);
            let new_is_ours = front.is_some_and(|h| self.is_ours(h));
            if should_close_start_on_foreground(open_kind, front, new_is_ours) {
                log::debug(&format!(
                    "startdiag: t={}ms on_foreground -> close_flyout {}",
                    flyout::diag_tick(),
                    flyout::diag_fg_summary()
                ));
                self.close_flyout();
            }
            self.bars.iter().for_each(Bar::raise_strip);
            self.recheck_tray_settings();
            // Each app can keep its own language.
            self.refresh_lang();
        } else if !self.fading.is_empty() {
            log::debug(&format!(
                "startdiag: t={}ms on_foreground (unchanged front={front:?}) start_open={} fading={} {}",
                flyout::diag_tick(),
                self.flyout.as_ref().is_some_and(|f| f.is_start()),
                self.fading.len(),
                flyout::diag_fg_summary()
            ));
        }
    }

    /// Windows' Search, placed for Windows' hidden taskbar, would cover the
    /// dock on its screen: it goes just clear of it.
    fn keep_search_clear(&self) {
        winwatch::move_search(|panel| {
            let bar = self.bars.iter().find(|b| {
                let m = b.monitor.rect;
                panel.left < m.right && m.left < panel.right && panel.top < m.bottom && m.top < panel.bottom
            })?;
            let gap = (SEARCH_GAP_DIP * bar.monitor.scale).round() as i32;
            geometry::clear_of(panel, bar.area, bar.side, gap)
        });
    }

    fn on_displays_changed(&mut self) {
        let all = monitors::enumerate();
        let wanted = geometry::wanted_monitors(&all, self.cfg.monitors);
        let ids: Vec<String> = self.bars.iter().map(|b| b.monitor.id.clone()).collect();
        let before = self.bar_keys();
        let (create, remove) = geometry::reconcile(&ids, &wanted);
        self.bars.retain(|b| !remove.contains(&b.monitor.id));
        for b in &mut self.bars {
            if let Some(m) = wanted.iter().find(|m| m.id == b.monitor.id) {
                b.monitor = m.clone();
            }
            if let Err(e) = b.place(&self.dev) {
                log::debug(&format!("taskbar place failed: {e}"));
            }
        }
        self.add_bars(create);
        // Docks went or came: whatever names one by its place in the list is
        // followed to where it is now, or let go if it is gone.
        self.rebind_bars(&before, &self.bar_keys());
        self.keep_space();
        self.hover = None;
        // New scales need new icons, and a flyout may hang from a gone bar.
        self.icons.clear();
        self.flyout = None;
        self.peek = None;
        self.peek_out = None;
        self.fading.clear();
        self.redraw_all();
        self.refresh_hiding();
        self.arm_clock();
        // The first bar may be a new one.
        self.arm_live_speed();
        self.watch_power();
        self.watch_tasks();
        self.place_tray();
    }

    /// Windows' own pins changed: picks up new ones, drops unpinned ones.
    fn on_windows_pins(&mut self) {
        log::debug("taskbar: Windows' pins changed");
        self.load_pins();
        self.redraw_all();
    }

    /// Feeds the pins to the task list. The first time, they're imported
    /// from Windows' own taskbar; after that, apps pinned there since (from
    /// Start, say) join the dock's list (#30), and apps unpinned there leave
    /// it (#38). Both are saved to the config.
    fn load_pins(&mut self) {
        use crate::settings::edit::{save_key, toml_array};
        let windows = pins::import_windows_pins();
        let entries = match &self.cfg.pinned {
            None => windows.clone(),
            Some(list) => {
                let seen = self.cfg.windows_pins.as_deref().unwrap_or(list);
                // Only against what Windows really had, and not on an empty
                // read: that may be a failed one.
                let kept = match &self.cfg.windows_pins {
                    Some(before) if !windows.is_empty() => pins::drop_unpinned(list, &windows, before, pins::same_app),
                    _ => list.clone(),
                };
                pins::merge_new_pins(&kept, &windows, seen, pins::same_app)
            }
        };
        log::debug(&format!(
            "taskbar: pins {} -> {}, Windows has {}, seen {}",
            self.cfg.pinned.as_ref().map_or(0, Vec::len),
            entries.len(),
            windows.len(),
            self.cfg.windows_pins.as_ref().map_or(0, Vec::len)
        ));
        if self.cfg.pinned.as_ref() != Some(&entries) {
            if let Err(e) = save_key("taskbar", "pinned", &toml_array(&entries)) {
                log::debug(&format!("taskbar: {e}"));
            }
            self.cfg.pinned = Some(entries.clone());
        }
        // An empty read may be a failed one; keeping the old list then means
        // pins taken off the dock can't come back.
        if !windows.is_empty() && self.cfg.windows_pins.as_ref() != Some(&windows) {
            if let Err(e) = save_key("taskbar", "windows_pins", &toml_array(&windows)) {
                log::debug(&format!("taskbar: {e}"));
            }
            self.cfg.windows_pins = Some(windows);
        }
        self.tasks.set_pins(entries.iter().map(|e| pins::keys_for(e)).collect());
    }

    /// Window events go to the first bar; moves them when it changes.
    fn watch_tasks(&mut self) {
        let first = self.bars.first().map(|b| b.hwnd.0 as isize);
        if first == self.watching {
            return;
        }
        if let Some(old) = self.watching.take() {
            winwatch::stop(HWND(old as *mut _));
            SHELL_MSG.set(0);
            pins::watch_windows_pins(0);
            net::watch(0);
        }
        if let Some(f) = first {
            SHELL_MSG.set(winwatch::start(HWND(f as *mut _)));
            pins::watch_windows_pins(f);
            net::watch(f);
            self.watching = first;
        }
        self.watch_numbers();
    }

    /// Win+1 to 9 are reported to the first bar too.
    fn watch_numbers(&mut self) {
        let Some(b) = self.bars.first().filter(|_| self.mode == Mode::Real) else { return };
        match &self.number_keys {
            Some(k) => k.report_to(b.hwnd),
            None => self.number_keys = numkeys::NumberKeys::start(b.hwnd).map_err(|e| log::debug(&format!("taskbar: {e}"))).ok(),
        }
    }

    fn on_notifications(&mut self, all: &[NotifItem]) {
        self.badges.update(all);
        self.saw_active();
        self.redraw_all();
    }

    /// The pointer is at `at` (px along dock `i`), or has left it: the icons
    /// grow or shrink. Moving along the dock draws nothing by itself: how large
    /// an icon is depends on which one is under the pointer, not on where.
    fn move_lens(&mut self, i: usize, at: Option<i32>) {
        let b = &mut self.bars[i];
        if b.hiding.place() != Place::Out {
            return;
        }
        let next = match at {
            Some(px) if self.cfg.zoom => lens::Lens { at: px as f32 / b.monitor.scale, on: true, ..b.lens },
            _ => lens::Lens { on: false, ..b.lens },
        };
        if next == b.lens {
            return;
        }
        let turned = next.on != b.lens.on;
        b.lens = next;
        if turned {
            // Come in over a gap between buttons, no part armed the leave
            // message: without it the dock stayed swollen against the
            // windows above it (#37) and kept a stale highlight.
            if next.on {
                track_leave(b.hwnd, TME_LEAVE);
            }
            self.start_dock_anim();
        }
    }

    /// Starts the shared VSync dock animation driver if any visible bar has
    /// active animations. When Windows animations are disabled (reduced motion),
    /// snaps immediately to target and repaints once without starting a loop.
    fn start_dock_anim(&mut self) {
        let any_pending = self.peek_moves() || self.bars.iter().any(|b| b.hiding.place() == Place::Out && b.has_animations());
        if !any_pending {
            log::debug(&format!(
                "dockanim: start_dock_anim skipped (any_pending=false bars={} zoom_cfg={} anim_on={})",
                self.bars.len(),
                self.cfg.zoom,
                crate::ui::hover::animations_on()
            ));
            return;
        }
        if !crate::ui::hover::animations_on() {
            let pace = self.cfg.speed.pace();
            self.step_peek(0.0, pace, false);
            let mut repainted = 0u32;
            for b in &mut self.bars {
                if b.hiding.place() != Place::Out {
                    continue;
                }
                let step = b.step_animations(0.0, pace, false);
                if step.changed {
                    b.draw_lens(&self.dev, &self.text, &self.theme);
                    repainted += 1;
                }
            }
            log::debug(&format!("dockanim: snapped (animations_on=false pace={pace} repainted={repainted})"));
            self.dock_anim.stop();
            return;
        }
        if let Some(first) = self.bars.first() {
            self.dock_anim.start(first.hwnd.0 as isize);
        }
    }

    /// Advances all active dock animations on the shared VSync beat and stops
    /// the driver as soon as every bar has converged.
    fn on_anim_frame(&mut self) {
        if !self.dock_anim.is_running() && !self.peek_moves() && !self.bars.iter().any(|b| b.hiding.place() == Place::Out && b.has_animations()) {
            return;
        }
        let dt = self.dock_anim.take_dt(Instant::now());
        let pace = self.cfg.speed.pace();
        let animate = crate::ui::hover::animations_on();
        self.dock_anim.run_frames = self.dock_anim.run_frames.saturating_add(1);
        let mut any_changed = false;
        let mut any_active = self.step_peek(dt, pace, animate);
        let mut landed = Vec::new();
        for (i, b) in self.bars.iter_mut().enumerate() {
            if b.hiding.place() != Place::Out {
                continue;
            }
            let was_widening = b.widening();
            let step = b.step_animations(dt, pace, animate);
            if was_widening && !b.widening() {
                landed.push(i);
            }
            if step.changed {
                b.draw_lens(&self.dev, &self.text, &self.theme);
                any_changed = true;
                self.dock_anim.run_repaints = self.dock_anim.run_repaints.saturating_add(1);
            }
            any_active |= step.active;
        }
        if self.dock_anim.run_frames == 1 {
            let lens_s = self.bars.first().map_or(0.0, |b| b.lens.strength);
            log::debug(&format!(
                "dockanim: frame#1 dt={:.4}s pace={pace} animate={animate} changed={any_changed} active={any_active} lens_s={lens_s:.3}",
                dt
            ));
        }
        self.dock_anim.on_frame_done(any_active);
        // The highlight and what others know of the buttons' places follow.
        for i in landed {
            self.redraw(i);
        }
    }

    /// Temporary diagnostic dump of current task groups and member window identities.
    fn log_task_groups(&self, reason: &str) {
        let groups = self.tasks.groups();
        log::debug(&format!("groupdiag: --- {reason} ({} groups) ---", groups.len()));
        for (idx, g) in groups.iter().enumerate() {
            log::debug(&format!(
                "groupdiag: [group #{idx}] key={:?} pinned={} windows={}",
                g.key,
                g.pin.is_some(),
                g.windows.len()
            ));
            for &hwnd in &g.windows {
                match self.tasks.window(hwnd) {
                    Some(w) => {
                        let aumid = w.aumid.as_deref().filter(|s| !s.is_empty()).unwrap_or("<none>");
                        let exe = if w.exe.is_empty() { "<empty>" } else { w.exe.as_str() };
                        log::debug(&format!(
                            "groupdiag:   |- hwnd=0x{:X} exe={:?} aumid={:?}",
                            hwnd as usize, exe, aumid
                        ));
                    }
                    None => {
                        log::debug(&format!("groupdiag:   |- hwnd=0x{:X} <missing from TaskList>", hwnd as usize));
                    }
                }
            }
        }
    }

    /// Runs `f` on the task list and redraws when a button changed (a title
    /// alone changes nothing on the dock).
    fn update_tasks(&mut self, f: impl FnOnce(&mut TaskList) -> bool) {
        let (groups, active) = (self.tasks.groups().to_vec(), self.tasks.active());
        if f(&mut self.tasks) && (self.tasks.groups() != groups.as_slice() || self.tasks.active() != active) {
            let groups_changed = self.tasks.groups() != groups.as_slice();
            log::debug(&format!("taskbar: {} buttons", self.tasks.groups().len()));
            if groups_changed {
                self.log_task_groups("groups_changed");
            }
            self.redraw_all();
            self.refresh_flyout();
            self.refresh_peek();
            self.refresh_hiding();
        }
    }

    fn on_shell(&mut self, code: usize, lp: isize) {
        match tasks::shell_event(code, lp) {
            Some(ShellEvent::Created(w)) => {
                self.on_window(w);
                self.look_again();
            }
            Some(ShellEvent::Redraw(w)) => self.on_window(w),
            Some(ShellEvent::Destroyed(w)) => self.update_tasks(|t| t.remove(w)),
            // Our own dock, menus and flyouts coming forward change nothing.
            Some(ShellEvent::Activated(Some(h))) if self.is_ours(h) => {}
            Some(ShellEvent::Activated(w)) => {
                // A window can gain focus before Windows reported it created.
                if let Some(h) = w
                    && self.tasks.window(h).is_none()
                {
                    self.on_window(h);
                }
                self.update_tasks(|t| t.set_active(w));
                self.saw_active();
                self.redraw_all();
                self.look_again();
            }
            Some(ShellEvent::Flash(w)) => self.update_tasks(|t| t.flash(w)),
            Some(ShellEvent::Language) => {
                // The front app may take its new language a moment later.
                self.refresh_lang();
                if let Some(b) = self.bars.first() {
                    unsafe {
                        SetTimer(Some(b.hwnd), TIMER_LANG, LANG_MS, None);
                    }
                }
            }
            None => {}
        }
    }

    /// Re-reads one window: it gains, keeps or loses its button.
    fn on_window(&mut self, w: isize) {
        let task = winwatch::task(HWND(w as *mut _));
        self.update_tasks(|t| match task {
            Some(tw) => t.upsert(tw),
            None => t.remove(w),
        });
    }

    /// Some apps (Discord, when opened from the tray) show a window first and
    /// ask for its button a moment later, which nobody is told about.
    fn look_again(&self) {
        if let Some(b) = self.bars.first() {
            unsafe {
                SetTimer(Some(b.hwnd), TIMER_LOOK, LOOK_MS, None);
            }
        }
    }

    fn on_look_timer(&mut self, hwnd: HWND) {
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_LOOK);
        }
        let (come, gone) = self.tasks.differences(&winwatch::task_handles());
        for w in come.into_iter().chain(gone) {
            self.on_window(w);
        }
    }

    /// The window follows a dock that finished shrinking.
    fn on_anim_done(&mut self, key: isize) {
        let Some(i) = self.bars.iter().position(|b| b.hwnd.0 as isize == key) else { return };
        match self.bars[i].finish_shrink() {
            Ok(true) => self.redraw(i),
            Ok(false) => {}
            Err(e) => log::debug(&format!("taskbar resize failed: {e}")),
        }
    }

    /// Each dock's raw HWND, in order: what tells one from another once the
    /// list changes.
    fn bar_keys(&self) -> Vec<isize> {
        self.bars.iter().map(|b| b.hwnd.0 as isize).collect()
    }

    /// Brings what refers to a dock by its index (`before`: the docks' keys
    /// as it was made) in step with the docks now (`now`). A reference to a
    /// dock that is gone is dropped, so a late timer or mouse message can't
    /// index one that isn't there (a panic aborts the process).
    fn rebind_bars(&mut self, before: &[isize], now: &[isize]) {
        self.aim_wait = self.aim_wait.and_then(|(b, g)| reindex(before, now, b).map(|b| (b, g)));
        self.last_close = self.last_close.take().and_then(|(k, b, t)| reindex(before, now, b).map(|b| (k, b, t)));
        self.press = self.press.take().and_then(|mut p| {
            p.bar = reindex(before, now, p.bar)?;
            Some(p)
        });
        // A press on the "^" flyout and the flyout itself go below.
        self.flyout_press = None;
        if let Some(mut sp) = self.speed.take() {
            // Its timer went with its dock's window when that is gone.
            match reindex(before, now, sp.bar) {
                Some(b) => {
                    sp.bar = b;
                    self.speed = Some(sp);
                }
                None => self.tip.hide(),
            }
        }
        // Timers that sat on the first dock, if another is first now.
        if before.first() != now.first() {
            self.dock_anim.rebind(self.bars.first().map(|b| b.hwnd.0 as isize));
            self.look_again();
            if let Some(b) = self.bars.first() {
                unsafe {
                    if self.explorer_looks > 0 {
                        SetTimer(Some(b.hwnd), TIMER_EXPLORER, EXPLORER_MS, None);
                    }
                    if self.dead_looks > 0 {
                        SetTimer(Some(b.hwnd), TIMER_DEAD, DEAD_MS, None);
                    }
                }
            }
        }
    }

    fn bar_index(&self, hwnd: HWND) -> Option<usize> {
        self.bars.iter().position(|b| b.hwnd == hwnd)
    }

    /// A flyout asked to close (while the host was busy).
    fn on_close(&mut self, w: isize) {
        if self.flyout.as_ref().is_some_and(|f| f.flyout.hwnd.0 as isize == w) {
            self.on_flyout_left();
        }
    }

    fn on_message(&mut self, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        if self.flyout.as_ref().is_some_and(|f| f.flyout.hwnd == hwnd) {
            return self.on_flyout(msg, wp, lp);
        }
        if self.peek.as_ref().is_some_and(|p| p.hwnd == hwnd) {
            return self.on_peek(msg, lp);
        }
        let i = self.bar_index(hwnd)?;
        if msg != 0 && msg == SHELL_MSG.get() {
            if wp.0 as u32 == HSHELL_GETMINRECT {
                return Some(self.min_rect(lp.0));
            }
            self.on_shell(wp.0, lp.0);
            return Some(LRESULT(0));
        }
        if is_explorer_news(msg, wp) {
            self.check_explorer();
            return Some(LRESULT(0));
        }
        // The dock never takes the focus, so an open Start doesn't lose it
        // to a click here and has to be told.
        if matches!(msg, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN) {
            let (x, y) = point(lp);
            let start_open = self.flyout.as_ref().is_some_and(|f| f.is_start());
            self.start_was_open = start_open;
            if press_closes_start(start_open, msg == WM_LBUTTONDOWN, self.bars[i].hit(x, y)) {
                self.close_flyout();
            }
        }
        // A click leaves the previews to what it opens.
        if matches!(msg, WM_LBUTTONUP | WM_MBUTTONUP | WM_RBUTTONUP) {
            self.close_peek();
        }
        match msg {
            WM_TIMER if wp.0 == peekbar::TIMER_PEEK => self.on_peek_timer(i),
            WM_TIMER if wp.0 == peekbar::TIMER_AIM => self.on_aim_timer(i),
            WM_APP_FRAME => self.on_anim_frame(),
            WM_APP_NUMBER if wp.0 == numkeys::WIN_START_SIGNAL => {
                self.toggle_start_active();
            }
WM_APP_NUMBER => self.on_number(wp.0, lp.0 != 0),
            
            WM_APP_PINS => self.on_windows_pins(),
            WM_APP_NET => self.on_net_changed(),
            WM_TIMER if wp.0 == TIMER_NET => self.on_speed_timer(),
            WM_TIMER if wp.0 == TIMER_NET_LIVE => self.on_live_timer(),
            // The end of a drag isn't a click.
            WM_LBUTTONUP if self.end_press() => {}
            WM_CAPTURECHANGED => {
                self.end_press();
            }
            WM_TIMER if wp.0 == TIMER_LOOK => self.on_look_timer(hwnd),
            WM_TIMER if wp.0 == TIMER_EXPLORER => self.on_explorer_timer(hwnd),
            WM_TIMER if wp.0 == TIMER_DEAD => self.on_dead_timer(hwnd),
            WM_TIMER if wp.0 == TIMER_LANG_WATCH => self.refresh_lang(),
            WM_TIMER if wp.0 == TIMER_LANG => {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_LANG);
                }
                self.refresh_lang();
            }
            WM_TIMER if wp.0 == TIMER_SPACE => {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_SPACE);
                }
                self.keep_space();
            }
            WM_TIMER if wp.0 == tuck::TIMER_EDGE => self.on_edge_timer(i),
            WM_TIMER if wp.0 == tuck::TIMER_AWAY => self.on_away_timer(i),
            WM_MOUSEMOVE if self.bars[i].hiding.place() != Place::Out => self.on_edge_touch(i),
            // Clicks on the edge aren't clicks on the tucked dock's buttons.
            WM_LBUTTONUP | WM_LBUTTONDBLCLK | WM_MBUTTONUP | WM_RBUTTONUP if self.bars[i].hiding.place() != Place::Out => {}
            WM_LBUTTONDOWN => {
                let (x, y) = point(lp);
                self.quick_was_open = matches!(self.bars[i].hit(x, y), Some(BarHit::Battery | BarHit::Quick | BarHit::Sound)) && quick::is_open();
                self.search_was_open = self.bars[i].hit(x, y) == Some(BarHit::Search) && winwatch::search_is_open();
                self.on_press(i, x, y);
            }
            WM_MOUSEMOVE => {
                let (x, y) = point(lp);
                // Whatever the pointer is over, its leaving is heard (a part
                // also asks for the hover; this leaves that be).
                track_leave(self.bars[i].hwnd, TME_LEAVE);
                self.move_lens(i, Some(if self.side.is_vertical() { y } else { x }));
                if wp.0 & MK_LBUTTON.0 as usize == 0 {
                    self.press = None;
                } else if self.on_drag(i, x, y) {
                    return Some(LRESULT(0));
                }
                self.set_hover(i, self.bars[i].hit(x, y));
            }
            WM_MOUSELEAVE => self.on_bar_left(i),
            WM_MOUSEHOVER => self.on_bar_hover(i),
            WM_LBUTTONDBLCLK => {
                let (x, y) = point(lp);
                if let Some(BarHit::Tray(k)) = self.bars[i].hit(x, y) {
                    self.click_tray(i, k, msg);
                }
            }
            WM_LBUTTONUP => {
                self.tip.hide();
                let (x, y) = point(lp);
                match self.bars[i].hit(x, y) {
                    Some(BarHit::Start) => self.toggle_start(i),
                    Some(BarHit::Tray(k)) => self.click_tray(i, k, msg),
                    Some(BarHit::Chevron) => self.toggle_overflow(i),
                    Some(BarHit::Task(g)) => {
                        let start_was_open = std::mem::take(&mut self.start_was_open);
                        self.click_task(i, g, start_was_open);
                    }
                    Some(BarHit::More) => self.more_menu(i),
                    Some(BarHit::Lang) => self.lang_menu(i),
                    Some(BarHit::Net) => self.toggle_speed(i),
                    Some(BarHit::Search) if self.search_was_open => winwatch::close_search(),
                    Some(h) => click(h, &self.tx, self.cfg.battery, self.quick_was_open),
                    None => {}
                }
            }
            WM_MBUTTONUP => {
                let (x, y) = point(lp);
                if let Some(BarHit::Task(g)) = self.bars[i].hit(x, y)
                    && let Some(group) = self.bar_groups(i).get(g).cloned()
                {
                    self.launch_group(&group);
                }
            }
            // Over the speaker the wheel always turns the volume, as on Windows' bar.
            WM_MOUSEWHEEL if self.cfg.wheel_volume || self.hover.is_some_and(|(_, p)| p == BarHit::Sound) => turn_volume((wp.0 >> 16) as u16 as i16),
            WM_RBUTTONUP => {
                self.tip.hide();
                let (x, y) = point(lp);
                match right_menu(self.bars[i].hit(x, y)) {
                    RightMenu::WinX => send_keys(&WIN_X),
                    RightMenu::Task(g) => self.task_menu(i, g),
                    RightMenu::Tray(k) => self.click_tray(i, k, msg),
                    RightMenu::Nothing => {}
                    RightMenu::Dock => self.dock_menu(i, x, y),
                }
            }
            WM_TIMER if wp.0 == TIMER_CLOCK => self.tick(),
            WM_TIMER if wp.0 == TIMER_FADE => self.drop_faded(),
            WM_APP_ANIM_DONE => self.on_anim_done(hwnd.0 as isize),
            WM_APP_TASKS => self.on_window(wp.0 as isize),
            WM_POWERBROADCAST if wp.0 as u32 == PBT_POWERSETTINGCHANGE => self.refresh_battery(),

            _ => return None,
        }
        Some(LRESULT(0))
    }

    fn set_hover(&mut self, i: usize, part: Option<BarHit>) {
        let key = self.bars[i].hwnd.0 as isize;
        let new = part.map(|p| (key, p));
        if new == self.hover {
            return;
        }
        self.hover = new;
        self.tip.hide();
        if new.is_some() {
            // Hover tracking ends with each hover: armed again per part.
            track_leave(self.bars[i].hwnd, TME_HOVER | TME_LEAVE);
        }
        self.bars[i].show_hover(part, &self.theme);
        log::debug(&format!(
            "dockanim: set_hover bar={i} part={part:?} zoom_cfg={} place={:?} lens_on={} lens_s={:.2} has_anim={} anim_on={}",
            self.cfg.zoom,
            self.bars[i].hiding.place(),
            self.bars[i].lens.on,
            self.bars[i].lens.strength,
            self.bars[i].has_animations(),
            crate::ui::hover::animations_on()
        ));
        if self.cfg.zoom {
            self.start_dock_anim();
        }
        self.peek_follows(i, part);
    }
}

/// Whether pressing a mouse button on the dock closes an open Start. Its own
/// button does so when a left click ends, so a click there doesn't close it
/// and open it again.
fn press_closes_start(start_open: bool, left: bool, hit: Option<BarHit>) -> bool {
    start_open && !(left && hit == Some(BarHit::Start))
}

/// Asks Windows for `WM_MOUSELEAVE` (and `WM_MOUSEHOVER` with `TME_HOVER`)
/// on dock window `hwnd`.
fn track_leave(hwnd: HWND, flags: TRACKMOUSEEVENT_FLAGS) {
    let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: flags, hwndTrack: hwnd, dwHoverTime: 0 };
    unsafe {
        let _ = TrackMouseEvent(&mut t);
    }
}

/// How much one notch of the wheel turns the volume, as on Windows' own icon.
const VOLUME_PER_NOTCH: f32 = 0.02;
const WHEEL_NOTCH: f32 = 120.0;

/// The speaker level after the wheel turned by `delta`.
fn volume_after_wheel(level: f32, delta: i16) -> f32 {
    (level + f32::from(delta) / WHEEL_NOTCH * VOLUME_PER_NOTCH).clamp(0.0, 1.0)
}

/// The wheel turned over the dock; the island shows the new level.
fn turn_volume(delta: i16) {
    let Ok(audio) = crate::controls::audio::Audio::new() else { return };
    let Some((level, _)) = audio.volume() else { return };
    if let Err(e) = audio.set_volume(volume_after_wheel(level, delta)) {
        log::debug(&format!("taskbar: volume from the wheel failed: {e}"));
    }
}

/// The speaker's level and mute; `None` without one.
fn speaker() -> Option<Sound> {
    let (level, muted) = crate::controls::audio::Audio::new().ok()?.volume()?;
    Some(Sound::of(level, muted))
}

fn mic_muted() -> Option<bool> {
    crate::controls::audio::Audio::new().ok()?.mic_muted()
}

/// Whether an external foreground change should dismiss an open custom Start Menu.
fn should_close_start_on_foreground(open_flyout: Option<&flyout::FlyoutKind>, new_front: Option<isize>, is_ours: bool) -> bool {
    matches!(open_flyout, Some(flyout::FlyoutKind::Start)) && new_front.is_some() && !is_ours
}

/// The keyboard language to show: `None` when off or with only one.
fn shown_lang(on: bool) -> Option<lang::LangLabel> {
    lang::worth_showing(on, lang::layouts()).then(lang::current).flatten()
}

fn click(h: BarHit, tx: &EventSender, battery: BatteryOpens, quick_was_open: bool) {
    let win = VK_LWIN.0;
    match h {
        BarHit::Start => send_keys(&[win]),
        BarHit::Search => winwatch::open_search(),
        BarHit::Clock => tx.send(AppEvent::OpenCalendar),
        BarHit::Desktop => send_keys(&[win, u16::from(b'D')]),
        BarHit::Mic => crate::controls::system::open(tray::MIC_SETTINGS),
        BarHit::Battery | BarHit::Quick | BarHit::Sound => match battery {
            BatteryOpens::Island => tx.send(AppEvent::OpenControls),
            BatteryOpens::Windows => quick::toggle(quick_was_open),
        },
        BarHit::Task(_) | BarHit::More | BarHit::Tray(_) | BarHit::Chevron | BarHit::Lang | BarHit::Net => {}
    }
}

impl Drop for Host {
    /// Takes the bars down; in Real mode gives Windows' bar back, then
    /// ends the watchdog.
    fn drop(&mut self) {
        self.number_keys = None;
        // Apps' icons go back to Windows' bar alone before it returns.
        self.tray = None;
        self.tip.hide();
        self.peek = None;
        self.peek_out = None;
        self.flyout = None;
        self.fading.clear();
        self.unwatch_power();
        if let Some(w) = self.watching.take() {
            winwatch::stop(HWND(w as *mut _));
            SHELL_MSG.set(0);
        }
        self.dock_anim.stop();
        self.bars.clear();
        MIN_RECTS.with(|c| {
            if let Ok(mut slot) = c.try_borrow_mut() {
                *slot = buttons::MinRectCache::default();
            }
        });
        self.keeper = None;
        self.tx.send(AppEvent::WorkArea);
        ACTIVE_MARKER.set(None);
        let already_restored = EMERGENCY_RESTORED.replace(false);
        let marker = if self.mode == Mode::Real && !already_restored {
            self.marker.take().or_else(explorer::read_marker)
        } else {
            self.marker.take();
            None
        };
        match plan_drop_restore(self.mode == Mode::Real, already_restored, marker, !self.held.is_empty()) {
            DropRestoreAction::FullRestore(m) => explorer::restore(&m, &self.held),
            DropRestoreAction::WorkAreaFallbackOnly => workarea::give_back(&self.held, &[]),
            DropRestoreAction::None => {}
        }
        self.watchdog = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_press_anywhere_on_the_dock_closes_start_but_its_own_button_does_so_itself() {
        // The empty dock, an app, the clock: closed at once.
        for hit in [None, Some(BarHit::Task(0)), Some(BarHit::Net), Some(BarHit::Search)] {
            assert!(press_closes_start(true, true, hit), "{hit:?}");
            assert!(!press_closes_start(false, true, hit), "nothing open");
        }
        assert!(!press_closes_start(true, true, Some(BarHit::Start)), "or the release would open it again");
        // A right click there opens Windows' quick links instead.
        assert!(press_closes_start(true, false, Some(BarHit::Start)));
    }

    #[test]
    fn removing_monitor_0_moves_the_others_up_and_drops_its_own() {
        let (before, now) = ([10, 20, 30], [20, 30]);
        assert_eq!(reindex(&before, &now, 0), None);
        assert_eq!(reindex(&before, &now, 1), Some(0));
        assert_eq!(reindex(&before, &now, 2), Some(1));
    }

    #[test]
    fn the_dock_that_was_targeted_is_let_go_when_it_goes_and_followed_when_it_stays() {
        let (before, now) = ([10, 20], [10]);
        assert_eq!(reindex(&before, &now, 1), None, "removed");
        assert_eq!(reindex(&before, &now, 0), Some(0), "kept");
        // A new dock arriving doesn't shift the ones that were there.
        assert_eq!(reindex(&[10, 20], &[10, 20, 30], 1), Some(1));
    }

    #[test]
    fn with_every_monitor_gone_nothing_is_referred_to() {
        for i in 0..3 {
            assert_eq!(reindex(&[10, 20, 30], &[], i), None);
        }
        assert_eq!(live_aim(Some((0, 2)), 0), None);
        // And from nothing to something, nothing was referred to either.
        assert_eq!(reindex(&[], &[10], 0), None);
    }

    #[test]
    fn a_stale_aim_timer_finds_no_dock_that_is_not_there() {
        assert_eq!(live_aim(Some((1, 4)), 2), Some((1, 4)));
        assert_eq!(live_aim(Some((2, 4)), 2), None, "its dock was removed meanwhile");
        assert_eq!(live_aim(None, 2), None);
    }

    #[test]
    fn rapid_display_changes_follow_a_dock_through_each_and_never_point_past_the_end() {
        // A dock (key 30) at index 2: monitors come and go several times.
        let steps: [&[isize]; 5] = [&[10, 20, 30], &[20, 30], &[], &[30], &[30, 40]];
        let mut at = Some(2usize);
        let mut keys: &[isize] = steps[0];
        for next in &steps[1..] {
            at = at.and_then(|i| reindex(keys, next, i));
            assert!(at.is_none_or(|i| i < next.len()));
            keys = next;
        }
        // It was gone at the empty step; a dock with the same key coming
        // back later is a new dock, not the one the timer was for.
        assert_eq!(at, None);
    }

    /// A preview dock goes from edge to edge in every shape (#108). A crash
    /// ends the test run. Run: cargo test live_the_dock_changes_edges -- --ignored
    #[test]
    #[ignore = "shows docks on screen for a while"]
    fn live_the_dock_changes_edges() {
        use crate::config::BarEdge::{Bottom, Left, Right, Top};
        use crate::config::BarShape;
        use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage};
        let pump = |ms| {
            let until = std::time::Instant::now() + std::time::Duration::from_millis(ms);
            let mut m = MSG::default();
            while std::time::Instant::now() < until {
                while unsafe { PeekMessageW(&mut m, None, 0, 0, PM_REMOVE) }.as_bool() {
                    unsafe {
                        let _ = TranslateMessage(&m);
                        DispatchMessageW(&m);
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        let _queue = crate::ui_thread().unwrap();
        let dev = RenderDevice::new().unwrap();
        let (tx, _rx) = EventSender::new(HWND::default());
        let mut cfg = Config::default();
        cfg.taskbar.preview = true;
        for shape in [BarShape::Notch, BarShape::Island] {
            for hide in [false, true] {
                for (n, edge) in [Top, Bottom, Left, Top, Right, Top, Bottom].into_iter().enumerate() {
                    cfg.taskbar = TaskbarCfg { shape, edge, autohide: hide, ..cfg.taskbar.clone() };
                    sync(&cfg, &dev, &tx);
                    // Also changed again before it has settled.
                    pump(if n % 2 == 0 { 40 } else { 500 });
                    assert!(HOST.with_borrow(|h| h.as_ref().is_some_and(|h| !h.bars.is_empty())), "{shape:?} {edge:?}");
                }
            }
        }
        shutdown();
    }

    #[test]
    fn reconcile_active_handles_minimize_restore_popups_and_steady_state() {
        // 1. Active task minimized with no task in front (desktop / None) -> clears to None.
        assert_eq!(reconcile_active(Some(10), true, None, false, false, false), None);
        assert_eq!(reconcile_active(Some(10), true, Some(99), false, false, false), None);

        // 2. Active task minimized while still reported as front -> clears to None.
        assert_eq!(reconcile_active(Some(10), true, Some(10), false, true, true), None);

        // 3. Another tracked non-minimized task becomes foreground -> switches to Some(other).
        assert_eq!(reconcile_active(Some(10), true, Some(20), false, true, false), Some(20));
        assert_eq!(reconcile_active(Some(10), false, Some(20), false, true, false), Some(20));

        // 4. Minimized task restored to foreground -> sets Some(restored).
        assert_eq!(reconcile_active(None, false, Some(10), false, true, false), Some(10));

        // 5. Islet-owned window takes foreground while active task is not minimized -> preserves current.
        assert_eq!(reconcile_active(Some(10), false, Some(500), true, false, false), Some(10));
        assert_eq!(reconcile_active(Some(10), false, Some(500), true, true, false), Some(10));

        // 6. Unrelated popup / overlay / non-task window takes foreground while active task is not minimized -> preserves current.
        assert_eq!(reconcile_active(Some(10), false, Some(777), false, false, false), Some(10));

        // 7. Unchanged active non-minimized task (e.g. LOCATIONCHANGE during drag) -> returns current unchanged.
        assert_eq!(reconcile_active(Some(10), false, Some(10), false, true, false), Some(10));

        // 8. When current == None and a tracked non-minimized application becomes foreground -> becomes active.
        assert_eq!(reconcile_active(None, false, Some(30), false, true, false), Some(30));
    }

    #[test]
    fn external_foreground_change_closes_only_open_start_flyout() {
        let start = flyout::FlyoutKind::Start;
        // Start open + external window becomes foreground -> close.
        assert!(should_close_start_on_foreground(Some(&start), Some(42), false));
        // Start open + Islet-owned window becomes foreground -> keep open.
        assert!(!should_close_start_on_foreground(Some(&start), Some(42), true));
        // Start open + no foreground window -> keep open.
        assert!(!should_close_start_on_foreground(Some(&start), None, false));
        // Start not open -> do not close.
        assert!(!should_close_start_on_foreground(None, Some(42), false));
        // Other flyout types -> do not close.
        assert!(!should_close_start_on_foreground(Some(&flyout::FlyoutKind::TrayOverflow), Some(42), false));
        assert!(!should_close_start_on_foreground(Some(&flyout::FlyoutKind::Windows("app".into())), Some(42), false));
        assert!(!should_close_start_on_foreground(Some(&flyout::FlyoutKind::Menu(flyout::MenuOf::Dock)), Some(42), false));
    }

    #[test]
    fn dock_anim_clamps_dt_and_resets_on_stop() {
        let mut anim = DockAnim::default();
        let t0 = Instant::now();
        // First tick without a prior timestamp falls back to 1/60s.
        let dt0 = anim.take_dt(t0);
        assert!((dt0 - 1.0 / 60.0).abs() < 1e-5);
        // Normal 10 ms tick is preserved.
        let dt1 = anim.take_dt(t0 + std::time::Duration::from_millis(10));
        assert!((dt1 - 0.010).abs() < 1e-4);
        // Large stall is clamped to MAX_ANIM_DT.
        let dt2 = anim.take_dt(t0 + std::time::Duration::from_secs(2));
        assert_eq!(dt2, bar::MAX_ANIM_DT);
        // Stopping clears last_tick so the next animation starts fresh.
        anim.stop();
        assert!(anim.last_tick.is_none());
        assert!(!anim.is_running());
    }

    #[test]
    fn the_dock_timers_never_share_an_id() {
        let ids = [TIMER_CLOCK, TIMER_FADE, TIMER_EXPLORER, TIMER_LOOK, TIMER_SPACE, TIMER_DEAD, TIMER_LANG, TIMER_NET, TIMER_LANG_WATCH, TIMER_NET_LIVE];
        let mut seen = std::collections::HashSet::new();
        assert!(ids.iter().all(|i| seen.insert(*i)), "{ids:?}");
        // Win+Space changes it without a reliable word from Windows (#37),
        // and it should show at once (#60).
        assert!(LANG_WATCH_MS <= 300);
    }

    #[test]
    fn only_a_real_dock_takes_over_at_startup() {
        assert!(takes_over(&TaskbarCfg { enabled: true, ..TaskbarCfg::default() }));
        assert!(!takes_over(&TaskbarCfg { enabled: true, preview: true, ..TaskbarCfg::default() }));
        assert!(!takes_over(&TaskbarCfg::default()));
    }

    #[test]
    fn right_click_on_start_opens_windows_quick_link_menu() {
        assert_eq!(right_menu(Some(BarHit::Start)), RightMenu::WinX);
        assert_eq!(right_menu(Some(BarHit::Task(2))), RightMenu::Task(2));
        assert_eq!(right_menu(Some(BarHit::More)), RightMenu::Nothing);
        assert_eq!(right_menu(None), RightMenu::Dock, "an empty part keeps the dock's menu");
        assert_eq!(right_menu(Some(BarHit::Clock)), RightMenu::Dock);
        assert_eq!(WIN_X, [VK_LWIN.0, b'X' as u16]);
    }

    #[test]
    fn the_wheel_turns_the_volume_two_percent_a_notch() {
        let near = |a: f32, b: f32| (a - b).abs() < 1e-4;
        assert!(near(volume_after_wheel(0.5, 120), 0.52));
        assert!(near(volume_after_wheel(0.5, -240), 0.46));
        // A touchpad's small steps move it as far as the fingers go.
        assert!(near(volume_after_wheel(0.5, 30), 0.505));
        assert_eq!(volume_after_wheel(0.99, 120), 1.0);
        assert_eq!(volume_after_wheel(0.01, -120), 0.0);
    }

    #[test]
    fn preview_never_hides_windows_taskbar() {
        let t = |enabled, preview| TaskbarCfg { enabled, preview, ..TaskbarCfg::default() };
        assert_eq!(mode_of(&t(true, true)), Some(Mode::Preview));
        assert_eq!(mode_of(&t(false, true)), Some(Mode::Preview));
        assert_eq!(mode_of(&t(true, false)), Some(Mode::Real));
        assert_eq!(mode_of(&t(false, false)), None);
    }

    #[test]
    fn pins_redraw_but_size_shape_gap_and_edge_rebuild() {
        use crate::config::BarShape;
        let base = TaskbarCfg::default();
        assert!(same_bars(&base, &TaskbarCfg { pinned: Some(vec![]), ..base.clone() }));
        assert!(!same_bars(&base, &TaskbarCfg { height: 40.0, ..base.clone() }));
        assert!(!same_bars(&base, &TaskbarCfg { shape: BarShape::Island, gap: 0.0, ..base.clone() }));
        // A notch ignores the gap; an island moves with it.
        assert!(same_bars(&base, &TaskbarCfg { gap: 0.0, ..base.clone() }));
        let island = TaskbarCfg { shape: BarShape::Island, ..base.clone() };
        assert!(!same_bars(&island, &TaskbarCfg { gap: 0.0, ..island.clone() }));
        assert!(!same_bars(&base, &TaskbarCfg { edge: crate::config::BarEdge::Left, ..base.clone() }));
        // Turning auto-hide on or off moves windows, not the docks.
        assert!(same_bars(&base, &TaskbarCfg { autohide: false, ..base.clone() }));
    }

    #[test]
    fn emergency_shutdown_plans_for_idle_busy_reentrant_duplicate_and_preview() {
        let m = Marker { autohide_was: false };

        // Idle (BUSY=false): runs full synchronous shutdown.
        assert_eq!(plan_emergency_shutdown(false, false, true, false, Some(m)), EmergencyAction::SyncShutdown);
        assert_eq!(plan_emergency_shutdown(false, false, false, false, None), EmergencyAction::SyncShutdown);

        // Busy (BUSY=true) in Real mode with marker: defers Host drop and restores synchronously.
        assert_eq!(plan_emergency_shutdown(false, true, true, false, Some(m)), EmergencyAction::DeferredAndRestore(m));

        // Re-entrant call while emergency_shutdown is already executing: skipped.
        assert_eq!(plan_emergency_shutdown(true, false, true, false, Some(m)), EmergencyAction::SkipReentrant);
        assert_eq!(plan_emergency_shutdown(true, true, true, false, Some(m)), EmergencyAction::SkipReentrant);

        // Duplicate call after emergency restoration already occurred: defers only, never restores twice.
        assert_eq!(plan_emergency_shutdown(false, true, true, true, Some(m)), EmergencyAction::DeferredOnly);

        // Preview mode or dock disabled (real_mode_active=false): defers only, never touches Explorer.
        assert_eq!(plan_emergency_shutdown(false, true, false, false, Some(m)), EmergencyAction::DeferredOnly);
        assert_eq!(plan_emergency_shutdown(false, true, false, false, None), EmergencyAction::DeferredOnly);
    }

    #[test]
    fn host_drop_avoids_duplicate_restore_while_preserving_workarea_cleanup() {
        let m = Marker { autohide_was: true };

        // Normal Real-mode drop: full restore.
        assert_eq!(plan_drop_restore(true, false, Some(m), true), DropRestoreAction::FullRestore(m));
        assert_eq!(plan_drop_restore(true, false, Some(m), false), DropRestoreAction::FullRestore(m));

        // After emergency restore already ran: skip duplicate Explorer restore,
        // but still free fallback work-area strips if any were held.
        assert_eq!(plan_drop_restore(true, true, Some(m), true), DropRestoreAction::WorkAreaFallbackOnly);
        assert_eq!(plan_drop_restore(true, true, Some(m), false), DropRestoreAction::None);

        // Preview mode: never restores.
        assert_eq!(plan_drop_restore(false, false, Some(m), true), DropRestoreAction::None);
        assert_eq!(plan_drop_restore(false, true, Some(m), true), DropRestoreAction::None);
    }

    #[test]
    fn emergency_shutdown_while_busy_queues_shutdown_without_borrowing_host() {
        // Simulates BUSY=true with Preview/disabled (real_mode_active=false) so no
        // live Explorer call occurs, verifying no RefCell panic and Deferred::Shutdown queued.
        BUSY.set(true);
        ENABLED.set(false);
        ACTIVE_MARKER.set(None);
        EMERGENCY_RESTORED.set(false);
        EMERGENCY_ACTIVE.set(false);
        QUEUE.with_borrow_mut(|q| q.clear());

        emergency_shutdown();

        let queued_shutdown = QUEUE.with_borrow(|q| matches!(q.back(), Some(Deferred::Shutdown)));
        let active_reset = !EMERGENCY_ACTIVE.get();
        QUEUE.with_borrow_mut(|q| q.clear());
        BUSY.set(false);

        assert!(queued_shutdown);
        assert!(active_reset);
    }

    #[test]
    fn busy_route_services_hshell_getminrect_synchronously_without_deferring() {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::UI::WindowsAndMessaging::{HSHELL_WINDOWACTIVATED, SHELLHOOKINFO};

        struct Cleanup;
        impl Drop for Cleanup {
            fn drop(&mut self) {
                BUSY.set(false);
                SHELL_MSG.set(0);
                QUEUE.with_borrow_mut(|q| q.clear());
                MIN_RECTS.with(|c| *c.borrow_mut() = buttons::MinRectCache::default());
            }
        }
        let _cleanup = Cleanup;

        const TEST_SHELL_MSG: u32 = 0xC123;
        let bar_hwnd = HWND(0x1000 as *mut _);
        let other_hwnd = HWND(0x5555 as *mut _);
        let r0 = RectI { left: 100, top: 1030, right: 148, bottom: 1078 };
        let r1 = RectI { left: 156, top: 1030, right: 204, bottom: 1078 };
        let r_more = RectI { left: 900, top: 1030, right: 940, bottom: 1078 };

        let mut window_groups = HashMap::new();
        window_groups.insert(0x2001, 1);
        window_groups.insert(0x2002, 4); // overflows shown_tasks=2 -> BarHit::More
        MIN_RECTS.with(|c| {
            *c.borrow_mut() = buttons::MinRectCache {
                bar_hwnds: vec![bar_hwnd.0 as isize],
                monitor_id: Some("mon0".to_owned()),
                shown_tasks: 2,
                task_rects: vec![Some(r0), Some(r1)],
                more_rect: Some(r_more),
                window_groups,
            };
        });
        SHELL_MSG.set(TEST_SHELL_MSG);
        QUEUE.with_borrow_mut(|q| q.clear());

        // Hold an active mutable borrow of HOST while BUSY is true, proving
        // synchronous HSHELL_GETMINRECT routing never re-borrows HOST.
        HOST.with_borrow_mut(|_host_locked| {
            BUSY.set(true);

            // 1. Matching visible task button -> writes rect and returns LRESULT(1), not queued.
            let mut info = SHELLHOOKINFO {
                hwnd: HWND(0x2001 as *mut _),
                rc: RECT { left: 1, top: 2, right: 3, bottom: 4 },
            };
            let res = route(
                bar_hwnd,
                TEST_SHELL_MSG,
                WPARAM(HSHELL_GETMINRECT as usize),
                LPARAM(&mut info as *mut SHELLHOOKINFO as isize),
            );
            assert_eq!(res, Some(LRESULT(1)));
            assert_eq!((info.rc.left, info.rc.top, info.rc.right, info.rc.bottom), (r1.left, r1.top, r1.right, r1.bottom));
            assert!(QUEUE.with_borrow(|q| q.is_empty()), "HSHELL_GETMINRECT must not be deferred");

            // 2. Overflow task -> falls back to BarHit::More rect and returns LRESULT(1).
            let mut overflow_info = SHELLHOOKINFO {
                hwnd: HWND(0x2002 as *mut _),
                rc: RECT::default(),
            };
            let res = route(
                bar_hwnd,
                TEST_SHELL_MSG,
                WPARAM(HSHELL_GETMINRECT as usize),
                LPARAM(&mut overflow_info as *mut SHELLHOOKINFO as isize),
            );
            assert_eq!(res, Some(LRESULT(1)));
            assert_eq!(
                (overflow_info.rc.left, overflow_info.rc.top, overflow_info.rc.right, overflow_info.rc.bottom),
                (r_more.left, r_more.top, r_more.right, r_more.bottom)
            );
            assert!(QUEUE.with_borrow(|q| q.is_empty()));

            // 3. Unknown window -> returns LRESULT(0), leaves rc intact, not queued.
            let mut unknown_info = SHELLHOOKINFO {
                hwnd: HWND(0x9999 as *mut _),
                rc: RECT { left: 7, top: 8, right: 9, bottom: 10 },
            };
            let res = route(
                bar_hwnd,
                TEST_SHELL_MSG,
                WPARAM(HSHELL_GETMINRECT as usize),
                LPARAM(&mut unknown_info as *mut SHELLHOOKINFO as isize),
            );
            assert_eq!(res, Some(LRESULT(0)));
            assert_eq!((unknown_info.rc.left, unknown_info.rc.top, unknown_info.rc.right, unknown_info.rc.bottom), (7, 8, 9, 10));
            assert!(QUEUE.with_borrow(|q| q.is_empty()));

            // 4. Null SHELLHOOKINFO pointer -> returns LRESULT(0), not queued.
            let res = route(bar_hwnd, TEST_SHELL_MSG, WPARAM(HSHELL_GETMINRECT as usize), LPARAM(0));
            assert_eq!(res, Some(LRESULT(0)));
            assert!(QUEUE.with_borrow(|q| q.is_empty()));

            // 5. Non-bar HWND -> returns None, leaves rc intact, not queued.
            let mut non_bar_info = SHELLHOOKINFO {
                hwnd: HWND(0x2001 as *mut _),
                rc: RECT { left: 11, top: 12, right: 13, bottom: 14 },
            };
            let res = route(
                other_hwnd,
                TEST_SHELL_MSG,
                WPARAM(HSHELL_GETMINRECT as usize),
                LPARAM(&mut non_bar_info as *mut SHELLHOOKINFO as isize),
            );
            assert_eq!(res, None);
            assert_eq!((non_bar_info.rc.left, non_bar_info.rc.top, non_bar_info.rc.right, non_bar_info.rc.bottom), (11, 12, 13, 14));
            assert!(QUEUE.with_borrow(|q| q.is_empty()));

            // 6. Other shell messages while BUSY are still deferred as before.
            let res = route(bar_hwnd, TEST_SHELL_MSG, WPARAM(HSHELL_WINDOWACTIVATED as usize), LPARAM(0x2001));
            assert_eq!(res, Some(LRESULT(0)));
            assert!(QUEUE.with_borrow(|q| matches!(q.back(), Some(Deferred::Shell(c, 0x2001)) if *c == HSHELL_WINDOWACTIVATED as usize)));
        });
    }

    #[test]
    fn min_rect_cache_lookup_handles_missing_bars_groups_and_rects() {
        let empty = buttons::MinRectCache::default();
        assert_eq!(empty.lookup(0x10), buttons::MinRectLookup::NoBars);

        let mut wg = HashMap::new();
        wg.insert(0x10, 0);
        wg.insert(0x20, 2);
        let cache = buttons::MinRectCache {
            bar_hwnds: vec![0x1000],
            monitor_id: Some("mon0".to_owned()),
            shown_tasks: 1,
            task_rects: vec![None],
            more_rect: None,
            window_groups: wg,
        };
        assert_eq!(cache.lookup(0x99), buttons::MinRectLookup::NoGroup);
        assert_eq!(
            cache.lookup(0x10),
            buttons::MinRectLookup::NoRect { mon: "mon0".to_owned(), part: BarHit::Task(0) }
        );
        assert_eq!(
            cache.lookup(0x20),
            buttons::MinRectLookup::NoRect { mon: "mon0".to_owned(), part: BarHit::More }
        );
    }
}
