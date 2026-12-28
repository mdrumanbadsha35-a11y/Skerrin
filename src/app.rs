//! App: owns config, devices, the island visual, panels and the tray; reacts
//! to window messages and `AppEvent`s on the UI thread.
//!
//! The closed island (collapsed pill or slim line) is click-through: a 100 ms
//! poll watches the cursor and opens the island after it rests there for
//! `hover_delay_ms`. The open island takes mouse input normally.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;

use windows::Foundation::Numerics::Vector2;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::Input::Ime::{GCS_COMPSTR, GCS_RESULTSTR, IME_COMPOSITION_STRING, ISC_SHOWUICOMPOSITIONWINDOW, ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VIRTUAL_KEY, VK_BACK, VK_LWIN};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, HWND_TOPMOST, KillTimer, PostMessageW, RegisterWindowMessageW, SW_HIDE, SW_SHOWNOACTIVATE,
    SPI_SETDESKWALLPAPER, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetTimer, SetWindowPos, ShowWindow, WM_CAPTURECHANGED, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_SETTINGCHANGE, WM_LBUTTONDOWN,
    WM_LBUTTONUP,
    DefWindowProcW, WM_CHAR, WM_CLIPBOARDUPDATE, WM_IME_COMPOSITION, WM_IME_ENDCOMPOSITION, WM_IME_SETCONTEXT, WM_IME_STARTCOMPOSITION, WM_CLOSE, WM_HOTKEY, WM_KEYDOWN, WM_MOUSEMOVE, WM_SYSCHAR, WM_SYSKEYUP, WM_MOUSEWHEEL, WM_MOUSEHWHEEL, WM_RBUTTONUP, WM_TIMER,
};
use windows::core::{HSTRING, Result, w};

use crate::i18n::{tr, trf};
use crate::config::{self, Config, ConfigHolder, Dodge, FollowMode};
use crate::events::{
    AppEvent, EventSender, WM_APP_ANIM_DONE, WM_APP_CAPS_LOCK, WM_APP_EVENT, WM_APP_FOREGROUND, WM_APP_FRAME, WM_APP_PICKER, WM_APP_PREVIEW,
    WM_APP_QUIT, WM_APP_SHOW, WM_APP_TRAY,
};
use crate::layout::{RectF, RectI, SizeClass, closed_island_rect, closed_size_dip, corner_radius, frame_rect, island_size_dip};
use crate::log;
use crate::monitors::{self, MonitorInfo};

use crate::music::panel::MusicPanel;
use crate::notifications::answer::News as MessageNews;
use crate::notifications::panel::NotifAction;
use crate::notifications::toast::Does;
use crate::calendar::panel::CalAction;
use crate::guide::{self, GuidePanel, Kind};
use crate::music::hear::Hearing;
use crate::panels::{Ctx, Panel, PanelId, panel_order};
use crate::popups::sources::{self, AudioWatch, BluetoothWatch, WifiWatch};
use crate::popups::volume_keys::{self, VolumeKeys};
use crate::setup::identity::Outcome;
use crate::popups::{self as popup, PopupKind, PopupQueue};
use crate::preview::{Preview, Signal};
use crate::presence::{HoverDwell, Presence, catch_zone, hover_zone, presence, rest_size, unseen};
use crate::render::device::RenderDevice;
use crate::render::island::IslandVisual;
use crate::search::panel::SearchAction;
use crate::taskbar::{self, clock};
use crate::tools::{self, News, capture, picker::{self, Picked, Picker}};
use crate::ui::hit::{Action, HitRegion, drag_action, drag_out, hit_test};
use crate::ui::painter::{Align, Painter, TextCache, TextStyle, draw_on};
use crate::ui::tabs::{TAB_ROW_HEIGHT, TIP_H, TIP_ROOM, TIP_Y, TabSlide, TabWheel, draw_tabs_with_press, draw_tip, draw_update, step_tab};
use crate::ui::touch::{self, Lift, TouchDrag};
use crate::update::{self, Finished, Status};
use crate::window::tray::{Tray, TrayCommand};
use crate::window::hotkeys::{Hotkeys, JOBS, Job, Refused};
use crate::window::{foreground, overlay};

/// How strong the highlight under the pointer is (alpha of the text colour).
const HOVER_ALPHA: u8 = 0x1C;
/// Scroll velocity (DIP/s) and distance (DIP) above which transient hover
/// activations under a stationary pointer are suppressed.
const SCROLL_SUPPRESS_SPEED: f32 = 150.0;
const SCROLL_SUPPRESS_REM: f32 = 18.0;
/// Velocity and remaining distance below which hover smoothly blooms onto the
/// destination control as scrolling settles.
const SCROLL_RELEASE_SPEED: f32 = 90.0;
const SCROLL_RELEASE_REM: f32 = 10.0;
/// Deliberate mouse movement (DIP) during scrolling immediately restores hover.
const POINTER_WAKE_DIP: f32 = 2.5;

const TIMER_COLLAPSE: usize = 1;
const TIMER_POLL: usize = 2;
const TIMER_POPUP: usize = 3;
/// Twice a second while the open panel shows something that moves (seek bar, lyrics).
const TIMER_TICK: usize = 4;
/// Waits after a clipboard change before reading it, so the copying app
/// can finish writing (reading at once makes its write fail).
const TIMER_CLIP: usize = 5;
const CLIP_SETTLE_MS: u32 = 150;
/// Windows' volume popup can come a little after ours.
const OSD_AWAY_MS: u64 = 2500;
/// The idle island's clock moves on.
const TIMER_IDLE: usize = 6;
/// Now and then, with "Change every day" on: is there a new wallpaper?
const TIMER_DAILY: usize = 7;
/// The file preview follows the selection.
const TIMER_PREVIEW: usize = 8;
/// The island closes before a screenshot asked for in it.
const TIMER_SHOT: usize = 9;
const SHOT_WAIT_MS: u32 = 450;
const GLYPH_UPDATE: char = '\u{E896}';
const GLYPH_CRASH: char = '\u{E7BA}';
const GLYPH_BELL_OFF: char = '\u{E7ED}';
/// Windows have settled after another one came to the front.
const TIMER_SETTLE: usize = 11;
const SETTLE_MS: u32 = 400;
/// A browser can finish going fullscreen late: look again a few times after
/// each window event, then rest.
const TIMER_RECHECK: usize = 12;
const RECHECK_MS: u32 = 500;
const RECHECK_LOOKS: u32 = 6;
/// Asks again for keys another program had.
const TIMER_KEYS: usize = 10;
/// A second look at the work area: Windows can finish moving it a little later.
const TIMER_AREA: usize = 13;
/// Windows has changed its colours: a look at the accent once they have settled.
const TIMER_ACCENT: usize = 15;
const ACCENT_WAIT_MS: u32 = 300;
const TIMER_HOVER_TAB: usize = 16;
const HOVER_TAB_MS: u32 = 90;
/// Draws a clicked button while it moves.
const TIMER_PRESS: usize = 24;
const PRESS_STEP_MS: u32 = 10;
/// Initial guard period (ms) after opening before hover-to-switch-tab can arm.
const OPEN_HOVER_GUARD_MS: u64 = 220;
/// Deliberate pointer travel (DIP) from the opening anchor required to arm
/// hover-to-switch-tab after the guard period settles.
const OPEN_HOVER_MOVE_DIP: f32 = 9.0;
/// Reveals closed content once a shrink spring has mostly settled (ms).
const TIMER_REVEAL: usize = 17;
const REVEAL_DELAY_MS: u32 = 155;
/// Collapses the closed-island track-title preview back to compact mode (~6 s).
const TIMER_TITLE_PREVIEW: usize = 18;
const TITLE_PREVIEW_MS: u64 = 6_000;
/// Advances the closed-island title marquee only while an overflowing title scrolls.
const TIMER_TITLE_MARQUEE: usize = 19;
/// One-shot staged startup timer that fires after the first compositor frame commits.
const TIMER_STARTUP: usize = 20;
/// Looks for Explorer's taskbar at sign-in, before the dock comes.
const TIMER_DOCK: usize = 21;
const DOCK_LOOK_MS: u32 = 50;
/// Looks for the end of the sign-in screen, until it has come.
const TIMER_FACE: usize = 22;
/// Every second of a call.
const TIMER_TALK: usize = 23;
const FACE_LOOK_MS: u32 = 50;
/// When a window is sure to get the glass. Measured: those made up to 0.7
/// seconds after the start didn't, later ones all did, seen or not.
const FACE_GOOD_AFTER: std::time::Duration = std::time::Duration::from_millis(1500);

/// Which new windows the island has had since signing in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Moves {
    None,
    /// One made while Windows' sign-in screen still covers it, so that it is
    /// there, with its glass, when that goes.
    First,
    /// One made since, in case the first was too early on this PC.
    Last,
}

fn next_move(now: Moves, desktop_shows: bool, running: std::time::Duration) -> Moves {
    match (now, desktop_shows, running >= FACE_GOOD_AFTER) {
        (_, true, true) => Moves::Last,
        // Signed in to a desktop that was ready: shown now, renewed later.
        (Moves::None, true, false) | (Moves::None, false, true) => Moves::First,
        _ => now,
    }
}
const DOCK_WAIT_MOST: std::time::Duration = std::time::Duration::from_secs(60);
const STARTUP_STAGE_DELAY_MS: u32 = 16;
/// The pointer moving over a scrolling tab wakes its bar this often at most (ms).
const BAR_WAKE_MS: u64 = 500;
const AREA_AGAIN_MS: u32 = 400;
/// Room between a bar along the top and the island below it (DIP): more
/// than a dock grows under the pointer.
const BAR_CLEAR_DIP: f32 = 6.0;
/// How far below such a bar the closed island catches the pointer (DIP).
const BAR_CATCH_DIP: f32 = 30.0;
const DAILY_MS: u32 = 30 * 60_000;
/// The idle island while a timer runs.
const COUNTDOWN_MS: u32 = 1000;
/// The idle island's text (DIP), and the gap between time and day.
const IDLE_TEXT: f32 = 12.5;
const IDLE_GAP: f32 = 8.0;
/// Room kept at each end of the closed clock.
const IDLE_PAD: f32 = 8.0;
/// The clock gets this much smaller at most before the day is left out.
const IDLE_MIN_SCALE: f32 = 0.82;
/// Pointer travel (DIP) with the button down that turns a click into a drag.
const DRAG_START_DIP: f32 = 6.0;
/// Live activity on the closed island: art at the left, bars at the right (DIP).
const LIVE_ART: f32 = 22.0;
const LIVE_BARS_W: f32 = 19.5;
const LIVE_BARS_H: f32 = 14.0;
const LIVE_PAD: f32 = 7.0;
const WM_POWERBROADCAST: u32 = 0x0218;
/// Cursor poll while the island is visible: hover dwell and monitor follow.
const POLL_MS: u32 = 100;
/// Faster poll used only while the cursor is near or inside the closed island's
/// hot zone so hover-to-open latency stays crisp and consistent.
const POLL_FAST_MS: u32 = 25;
/// Approach margin (DIP) around the closed hot zone that arms fast polling.
const POLL_NEAR_DIP: f32 = 24.0;
/// From Win32_UI_Controls; defined here to avoid pulling in that whole feature.
const WM_MOUSELEAVE: u32 = 0x02A3;
/// One wheel notch: a finger's swipe turns the tabs by this much.
const WHEEL_NOTCH: i32 = 120;
/// Content fades: out fast when closing, in once the shape has mostly grown.
const FADE_OUT_MS: i64 = 70;
/// A message (a notification, a reminder) unfolds and folds away at its own,
/// calmer pace: it comes by itself, so nobody waits for it, and at the pace of
/// the open island it was over before the eye got there. Levels stay quick.
const MESSAGE_EASE: f32 = 2.0;
/// How far its spring and its rim may go over a message's own size.
const POPUP_ROOM_DIP: f32 = 4.0;
const MESSAGE_IN_MS: i64 = 260;
const MESSAGE_IN_DELAY_MS: i64 = 90;
const MESSAGE_OUT_MS: i64 = 130;
/// How far its words come down, and go up again (DIP).
const MESSAGE_IN_DIP: f32 = -9.0;
const MESSAGE_OUT_DIP: f32 = -6.0;
/// How soon after pointing at a message a click still means the small one.
const MEANT_MS: u64 = 700;
const FADE_IN_MS: i64 = 140;
const FADE_IN_DELAY_MS: i64 = 35;

pub struct App {
    pub cfg: ConfigHolder,
    config_text: String,
    tx: EventSender,
    rx: Receiver<AppEvent>,
    dev: RenderDevice,
    visual: IslandVisual,
    /// The music's colour the island is tinted with, while it plays.
    tinted: Option<crate::config::Rgba>,
    /// Whether the island is solid now (see `solid_closed`).
    solid_now: bool,
    text: TextCache,
    monitor: MonitorInfo,
    monitor_count: usize,
    size: SizeClass,
    presence: Presence,
    dwell: HoverDwell,
    /// When pointing at a message opened it (`GetTickCount64`), and which.
    peeked_at: Option<(u64, u32)>,
    /// The press now down was a click on the small message.
    click_spent: bool,
    /// The next change of its shape is a slow one.
    calm: bool,
    /// What there is of its window (see `overlay::set_part`).
    part: Option<RectI>,
    /// The call that is being hung up, should that fail.
    hung_up: Option<Talking>,
    /// The music being listened to for its bars, and a player that can't be.
    hearing: Option<Hearing>,
    deaf: Option<String>,
    /// The tour or the news still to be shown, and the tab there was before.
    guide_due: Option<Kind>,
    before_guide: Option<PanelId>,
    /// Where the window currently is (physical px).
    window_rect: RectI,
    /// Where the island is heading (physical px).
    target_rect: RectI,
    /// Where the island may sit: the screen less any bar along its top.
    area: RectI,
    /// The strip Windows keeps free for the island, when it does (#28).
    reserved: Option<RectI>,
    paused: bool,
    polling: bool,
    poll_fast: bool,
    tracking_leave: bool,
    collapse_pending: bool,
    panels: Vec<Box<dyn Panel>>,
    active: usize,
    hits: Vec<HitRegion>,
    /// Cached expanded-mode tab strip & panel hits/shapes so tab-only or
    /// panel-only VSync frames avoid redundant redraws on the other surface.
    tab_hits: Vec<HitRegion>,
    tab_shapes: Vec<crate::ui::hover::Shape>,
    panel_hits: Vec<HitRegion>,
    panel_shapes: Vec<crate::ui::hover::Shape>,
    panel_area: RectF,
    /// What the pointer is over in the open island, lit by the compositor.
    hover: crate::ui::hover::Hover,
    /// Suppresses transient hover activations while controls rapidly pass
    /// beneath a stationary pointer during scrolling.
    scroll_hover_suppressed: bool,
    scroll_anchor_pt: Option<(f32, f32)>,
    /// Cached timer states so `update_tick` avoids redundant Win32 timer calls
    /// on every scroll frame.
    tick_armed: Option<u32>,
    idle_armed: bool,
    /// Lightweight per-glide frame interval telemetry: `(frames, sum_ms, max_ms, slow_gt_20ms)`.
    glide_stats: (u32, f32, f32, u32),
    /// Where the wheel is taking the open tab's scroll, and the display's beat
    /// that moves it (only while it moves).
    glide: crate::ui::glide::Glide,
    frames: Option<crate::ui::glide::Frames>,
    last_frame: Option<std::time::Instant>,
    /// Where the glide was when the tab was last drawn.
    glide_drawn: f32,
    /// How the open tab scrolls, from its last drawing, and where its bar is.
    scroll: Option<crate::ui::scroll::ScrollInfo>,
    /// The bar being dragged: how far into the thumb it was taken.
    bar_drag: Option<f32>,
    bar_shown: Option<RectF>,
    /// When the bar last woke (ms): moving over the tab wakes it at most this often.
    bar_woke: u64,
    /// The seek bar being dragged (DIP rect), while the button is down.
    /// A slider or seek bar being dragged: its rect and its action.
    dragging: Option<(RectF, Action)>,
    /// Looks left before the re-check timer stops.
    recheck_looks: u32,
    /// A tab pressed in the top row: which, where, and whether it has moved.
    tab_drag: Option<(PanelId, f32, bool)>,
    hover_tab: Option<PanelId>,
    /// The tab whose name shows, or was shown last while it is pointed at.
    named_tab: Option<PanelId>,
    /// Suppresses hover-to-switch-tab right after opening until the entrance
    /// settles and the pointer deliberately moves.
    open_hover_guard: Option<OpenHoverGuard>,
    /// Animation generation awaiting closed-content reveal after a shrink.
    pending_reveal: Option<u64>,
    /// Brief closed-island track-title preview state (`[island] music_title`).
    title_preview: TitlePreview,
    /// Armed interval (ms) for `TIMER_TITLE_MARQUEE`, to avoid redundant timer calls.
    title_marquee_armed: Option<u32>,
    /// True once the user has viewed the expanded Music panel during the current
    /// open session, so collapsing back to the closed island queues a fresh preview.
    visited_music_while_open: bool,
    /// Something that can be dragged out is pressed (DIP point): moving
    /// 6 DIP does this.
    press: Option<(f32, f32, Action)>,
    /// True once a press-and-drag gesture actually started a drag-out so the
    /// following button-up is never treated as a click.
    dragged_out: bool,
    /// The wheel over the tabs (or sideways) going from tab to tab.
    tab_wheel: TabWheel,
    tab_slide: TabSlide,
    /// A finger on the open island, from touch-down to lift.
    touch: Option<TouchDrag>,
    /// The active panel follows the pointer until the button is up.
    pressed_in: bool,
    /// The first half of a character that comes in two.
    half_char: Option<u16>,
    /// What a keyboard that composes (Vietnamese Telex, Chinese, Japanese) is
    /// still putting together, as typed into the field so far.
    ime_typed: String,
    popups: PopupQueue,
    /// Popups that wait until the island can show them.
    waiting: Vec<PopupKind>,
    audio: Option<AudioWatch>,
    bluetooth: Option<BluetoothWatch>,
    /// Wi-Fi networks joined and left, while their popup is on (#74).
    wifi: Option<WifiWatch>,
    /// Holds the volume keys so only the notch shows the volume popup.
    volume_keys: Option<VolumeKeys>,
    /// Opened from the dock: stays open until this tick (ms) or until the
    /// pointer arrives, as it starts far from the island.
    held_until: Option<u64>,
    brightness: Option<windows::Win32::System::Power::HPOWERNOTIFY>,
    /// The first brightness broadcast after registering is the current value.
    brightness_primed: bool,
    battery: Option<popup::battery::BatteryWatch>,
    caps_registered: bool,
    hotkeys: Hotkeys,
    refused: Refused,
    preview: Option<Preview>,
    picker: Option<Picker>,
    /// The screenshot waiting for the island to close is of the whole screen.
    shot_whole: bool,
    /// The wallpaper section a new picture comes from every day.
    daily_from: Option<crate::wallpaper::sources::Section>,
    tray: Tray,
    taskbar_created: u32,
    /// Staged post-first-frame startup phase (each stage runs at most once).
    startup_stage: StartupStage,
    /// Prevents redundant `taskbar::sync` if `apply_config` ran before Stage A.
    taskbar_synced: bool,
    /// The window the island is seen and used in: the app's own (`hwnd`), or
    /// the one that took its place after signing in (`renew_window`).
    face: HWND,
    /// How far that has got: until its first new window, the island isn't shown.
    moves: Moves,
    /// The popup whose words are on the island.
    popup_shown: Option<PopupKind>,
    talk: Option<Talking>,
    /// Since when the pointer is off the call's card.
    talk_left: Option<u64>,
    /// Windows lets us read notifications.
    reads_notifications: bool,
    /// Process start timestamp for lightweight `log::debug` startup timing diagnostics.
    started_at: std::time::Instant,
}

static RESTART_REQUESTED: AtomicBool = AtomicBool::new(false);

pub(crate) fn request_restart() {
    RESTART_REQUESTED.store(true, Ordering::SeqCst);
}

/// Returns whether a restart was requested before shutdown, clearing the flag.
pub fn take_restart_requested() -> bool {
    RESTART_REQUESTED.swap(false, Ordering::SeqCst)
}

/// Corner radius (px), whether the top is flush with the screen edge, and
/// shoulder width (px) for a state.
/// Whether an event that changed the panels needs the island redrawn. The slim
/// line only shows the music colour, so it redraws just when that changes.
fn needs_redraw(size: SizeClass, changed: bool, before: Option<crate::config::Rgba>, after: Option<crate::config::Rgba>) -> bool {
    changed && (size != SizeClass::Slim || before != after)
}

fn shape_of(island: &crate::config::IslandCfg, size: SizeClass, scale: f32) -> (f32, Option<crate::render::shoulder::Edge>, f32) {
    let hang = island.shape == crate::config::Shape::Hanging || size == SizeClass::Slim;
    let edge = hang.then_some(crate::render::shoulder::Edge::Top);
    (corner_radius(island, size, scale), edge, crate::layout::shoulder_dip(island, size) * scale)
}

/// How much slower than usual the island goes from one size to another.
fn ease_between(from: SizeClass, to: SizeClass) -> f32 {
    // Opened by hand, it always answers at once.
    let message = to.is_message() || (from.is_message() && to != SizeClass::Expanded);
    if message { MESSAGE_EASE } else { 1.0 }
}

/// Whether the island brings its window in front of other topmost windows
/// at `size`: open or with a popup, a top bar shown since (a dock sliding
/// out, Windows' taskbar) would cover it, but never over a game (#37).
fn comes_to_front(size: SizeClass, game_holds_screen: bool) -> bool {
    !game_holds_screen && (size == SizeClass::Expanded || size.is_popup())
}

/// A call going on, as the closed island shows it.
struct Talking {
    id: u32,
    who: String,
    face: Option<windows::Win32::Graphics::Direct2D::ID2D1Bitmap1>,
    /// On the app's clock (`now_ms`).
    since: u64,
    muted: bool,
    /// How loud the other one was a moment ago: it falls slower than it rises.
    voice: f32,
}

/// The green of a call.
const TALK: crate::config::Rgba = crate::config::Rgba(0x30, 0xD1, 0x58, 0xFF);
/// The bars reach the next height just as the next measure comes.
const VOICE_STEP_MS: i64 = 70;
/// The same for the bars of the music, which come thirty times a second, and how
/// high they stand in silence.
const BEAT_STEP_MS: i64 = 50;
const BAR_REST: f32 = 0.18;
/// How long the pointer may be off the card of a call before it folds away.
const TALK_LEFT_MS: u64 = 350;

/// What fills the closed island between the cover and the bars while
/// something plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LiveMiddle {
    Title,
    Clock,
    Empty,
}

/// How long the call has lasted, and whether the microphone is off.
fn draw_talk_time(p: &mut Painter, area: RectF, time: &str, muted: bool) {
    let st = TextStyle { size: IDLE_TEXT, weight: 600, color: TALK, align: Align::Center, ..TextStyle::default() };
    let mark = if muted { 16.0 } else { 0.0 };
    // By the width of its figures: it doesn't shake with every second.
    let w = widest(p, time, &st) + 2.0;
    let x = area.x + (area.w - w - mark) / 2.0;
    if muted {
        let color = p.theme.subtext;
        p.icon('\u{EC54}', RectF { x, w: 12.0, ..area }, 11.0, color);
    }
    p.text(time, RectF { x: x + mark, w, ..area }, &st);
}

/// The wider island shows the song; the narrow one the time, if chosen (#57).
fn live_middle(size: SizeClass, clock: bool) -> LiveMiddle {
    match (size, clock) {
        (SizeClass::Music, _) => LiveMiddle::Title,
        (_, true) => LiveMiddle::Clock,
        (_, false) => LiveMiddle::Empty,
    }
}

/// Between the cover and the moving bars: where the song's title goes.
fn live_title_area(full: RectF) -> RectF {
    const GAP: f32 = 9.0;
    let x = full.x + LIVE_PAD + LIVE_ART + GAP;
    let end = full.x + full.w - LIVE_PAD - 4.0 - LIVE_BARS_W - GAP;
    RectF { x, w: (end - x).max(0.0), ..full }
}

/// The song's title over its artist. Long titles smoothly scroll inside their
/// clipped region during the closed-island preview without ellipsis truncation.
/// Returns when to draw it again, and how long it takes to show it all.
fn draw_live_title(
    p: &mut Painter,
    area: RectF,
    l: &crate::panels::Live,
    theme: &crate::config::Theme,
    animate: bool,
) -> u64 {
    let mid = area.y + area.h / 2.0;
    let title = TextStyle { size: 12.0, weight: 600, color: theme.text, ..TextStyle::default() };
    let title_rect = if l.artist.is_empty() {
        RectF { y: mid - 8.0, h: 16.0, ..area }
    } else {
        RectF { y: mid - 14.5, h: 15.0, ..area }
    };
    let needs_ms = crate::ui::ticker::title(p, &l.title, title_rect, &title, crate::ui::ticker::Way::Once, animate).max(TITLE_PREVIEW_MS);
    if !l.artist.is_empty() {
        let artist = TextStyle { size: 11.0, color: theme.subtext, ..TextStyle::default() };
        p.text(&l.artist, RectF { y: mid + 0.5, h: 14.0, ..area }, &artist);
    }
    needs_ms
}

/// The line being sung, on one or two lines; a new one rises into its place.
/// Returns when to draw it again for that.
fn draw_sung(p: &mut Painter, area: RectF, sung: &crate::panels::Sung, theme: &crate::config::Theme, animate: bool) -> Option<u32> {
    const RISE: f32 = 6.0;
    let k = crate::music::panel::line_in(sung.age_ms, animate);
    let st = TextStyle { size: 11.5, weight: 600, color: theme.text, ..TextStyle::default() };
    if let Some(text) = p.label(&sung.line, area.w, area.h - 3.0, &st) {
        let y = area.y + (area.h - Painter::lines_height(&text)) / 2.0;
        let crate::config::Rgba(r, g, b, a) = theme.text;
        let c = crate::config::Rgba(r, g, b, (f32::from(a) * k) as u8);
        if k < 1.0 {
            p.draw_lines_smooth(&text, area.x, y + RISE * (1.0 - k), c);
        } else {
            p.draw_lines(&text, area.x, y.round(), c);
        }
    }
    (k < 1.0).then_some(crate::music::MARQUEE_FRAME_MS)
}

/// The unread count on the closed island (#73): small, in the accent colour.
const STRIP_BADGE_H: f32 = 13.0;
const STRIP_BADGE_TEXT: f32 = 8.5;
/// Dark text on the accent, as on the island's accent buttons.
const STRIP_BADGE_INK: crate::config::Rgba = crate::config::Rgba(0x10, 0x10, 0x12, 0xFF);

/// A badge whose text is `text_w` wide, from `x`, centred on the line at `mid`.
fn strip_badge_rect(x: f32, mid: f32, text_w: f32) -> RectF {
    let w = (text_w + 6.0).max(STRIP_BADGE_H);
    RectF { x, y: mid - STRIP_BADGE_H / 2.0, w, h: STRIP_BADGE_H }
}

fn strip_badge_style() -> TextStyle {
    TextStyle { size: STRIP_BADGE_TEXT, weight: 700, color: STRIP_BADGE_INK, align: Align::Center, ..TextStyle::default() }
}

/// How wide an indicator is drawn: `glyph_w` for a glyph, else its badge.
fn indicator_width(p: &mut Painter, ind: &crate::panels::StripIndicator, glyph_w: f32) -> f32 {
    match &ind.badge {
        Some(n) => strip_badge_rect(0.0, 0.0, p.text_width(n, &strip_badge_style()).ceil()).w,
        None => glyph_w,
    }
}

/// An indicator in `slot`: its glyph at `size`, or its count as a badge.
fn draw_indicator(p: &mut Painter, ind: &crate::panels::StripIndicator, slot: RectF, size: f32, accent: crate::config::Rgba) {
    match &ind.badge {
        Some(n) => {
            let st = strip_badge_style();
            let r = strip_badge_rect(slot.x, slot.y + slot.h / 2.0, p.text_width(n, &st).ceil());
            p.round_rect(r, STRIP_BADGE_H / 2.0, accent);
            p.text(n, r, &st);
        }
        None => p.icon(ind.glyph, slot, size, ind.color),
    }
}

/// How wide `s` can get with other digits in it, so that ticking seconds don't
/// move what is beside them. Which digit is the widest is up to the font.
fn widest(p: &Painter, s: &str, st: &TextStyle) -> f32 {
    let with = |d: char| s.chars().map(|c| if c.is_ascii_digit() { d } else { c }).collect::<String>();
    ('0'..='9').map(|d| p.text_width(&with(d), st)).fold(0.0, f32::max).ceil()
}

/// The closed island with nothing going on: the time, the day (or what is
/// left of a running timer), and a dot for unread notifications.
fn draw_idle(p: &mut Painter, area: RectF, theme: &crate::config::Theme, dot: Option<crate::panels::StripIndicator>, countdown: Option<String>) {
    let timed = countdown.is_some();
    draw_idle_words(p, area, theme, dot, &clock::clock_text().0, &countdown.unwrap_or_else(clock::day_text), timed);
}

/// The time, and the day or (`has_countdown`) what is left of a timer.
fn draw_idle_words(p: &mut Painter, area: RectF, theme: &crate::config::Theme, dot: Option<crate::panels::StripIndicator>, time: &str, day: &str, has_countdown: bool) {
    let soft_color = if has_countdown { theme.accent } else { theme.subtext };
    let bold = TextStyle { size: IDLE_TEXT, weight: 600, color: theme.text, ..TextStyle::default() };
    let soft = TextStyle { size: IDLE_TEXT, weight: if has_countdown { 600 } else { 500 }, color: soft_color, ..TextStyle::default() };
    let mark = match &dot {
        Some(d) => indicator_width(p, d, 12.0) + 4.0,
        None => 0.0,
    };
    let width = |p: &mut Painter, s: &str, st: &TextStyle| p.text_width(s, st).ceil() + 1.0;
    let stable_w = |p: &mut Painter, s: &str, st: &TextStyle| widest(p, s, st) + 1.0;
    let tw0 = stable_w(p, time, &bold);
    let dw0 = if has_countdown { stable_w(p, day, &soft) } else { width(p, day, &soft) };
    // Longer words in some languages: smaller, then without the day (#47).
    let (k, show_day) = idle_fit(area.w, tw0, dw0, mark);
    let (bold, soft) = (TextStyle { size: IDLE_TEXT * k, ..bold }, TextStyle { size: IDLE_TEXT * k, ..soft });
    // Placed by the time as it is, not by the widest digits: "11:14" sat too far
    // to the right. It moves with the minute, which nobody sees; a timer would
    // with every second, so that keeps its room.
    let tw = width(p, time, &bold);
    let (gap, dw) = if show_day {
        let d = if has_countdown { stable_w(p, day, &soft) } else { width(p, day, &soft) };
        (IDLE_GAP * k, d)
    } else {
        (0.0, 0.0)
    };
    let x = area.x + ((area.w - tw - gap - dw - mark) / 2.0).max(IDLE_PAD);
    let time_style = TextStyle { align: if show_day { Align::Right } else { Align::Center }, ..bold };
    p.text(time, RectF { x, y: area.y, w: tw, h: area.h }, &time_style);
    if show_day {
        // Subtle pixel-centred separator dot between time and day/countdown.
        let sep_col = crate::config::Rgba(theme.subtext.0, theme.subtext.1, theme.subtext.2, 0x80);
        p.circle(x + tw + gap * 0.5, area.y + area.h * 0.5, (1.15 * k).max(0.9), sep_col);
        p.text(day, RectF { x: x + tw + gap, y: area.y, w: dw, h: area.h }, &soft);
    }
    if let Some(d) = dot {
        draw_indicator(p, &d, RectF { x: x + tw + gap + dw + 4.0, y: area.y, w: mark - 4.0, h: area.h }, 9.0, theme.accent);
    }
}

/// How the closed clock fits in `w`: the text's scale, and whether the day
/// still shows. `tw` and `dw` are the time's and day's widths at full size.
fn idle_fit(w: f32, tw: f32, dw: f32, mark: f32) -> (f32, bool) {
    let room = w - 2.0 * IDLE_PAD;
    let all = tw + IDLE_GAP + dw + mark;
    if all <= room {
        return (1.0, true);
    }
    let k = room / all;
    if k >= IDLE_MIN_SCALE {
        return (k, true);
    }
    ((room / (tw + mark)).min(1.0), false)
}

fn make_panel(id: PanelId, tx: &EventSender, cfg: &Config) -> Box<dyn Panel> {
    match id {
        PanelId::Music => Box::new(MusicPanel::new(tx.clone())),
        PanelId::Ai => Box::new(crate::ai::panel::AiPanel::default()),
        PanelId::Calendar => Box::new(crate::calendar::panel::CalendarPanel::new(tx)),
        PanelId::Todo => Box::new(crate::todo::panel::TodoPanel::new()),
        PanelId::Notes => Box::new(crate::notes::panel::NotesPanel::new()),
        PanelId::Shelf => Box::new(crate::shelf::panel::ShelfPanel::new()),
        PanelId::ScreenTime => Box::new(crate::screentime::panel::TimePanel::new(tx.clone())),
        PanelId::Widgets => Box::new(crate::widgets::panel::WidgetsPanel::new()),
        PanelId::Wallpapers => Box::new(crate::wallpaper::panel::WallPanel::new()),
        PanelId::Search => Box::new(crate::search::panel::SearchPanel::new()),
        PanelId::Tools => Box::new(tools::panel::ToolsPanel::new()),
        PanelId::TaskMgr => Box::new(crate::taskmgr::panel::TaskPanel::new()),
        PanelId::Clipboard => Box::new(crate::clipboard::panel::ClipPanel::new(tx.clone(), cfg.clipboard.max_items)),
        PanelId::Notifications => Box::new(crate::notifications::panel::NotifPanel::new(tx)),
        PanelId::Controls => Box::new(crate::controls::panel::ControlsPanel::new()),
        PanelId::Guide => Box::new(GuidePanel::new(Kind::Tour, cfg)),
    }
}

/// Whether a click comes so soon after pointing at a message opened it that it
/// was meant for the small one. A button to call somebody may be under it now.
fn meant_for_popup(opened: u64, now: u64) -> bool {
    now.saturating_sub(opened) < MEANT_MS
}

/// The notification a click on `popup` opens.
fn notification_of(popup: Option<&PopupKind>) -> Option<u32> {
    match popup {
        Some(PopupKind::Notification { id, .. } | PopupKind::Call { id, .. } | PopupKind::Talk { id, .. }) => Some(*id),
        _ => None,
    }
}

fn panel_ids(cfg: &Config) -> Vec<PanelId> {
    // The dock's battery opens Windows' quick settings instead.
    let windows_quick = cfg.taskbar.enabled && cfg.taskbar.battery == crate::config::BatteryOpens::Windows;
    let order: Vec<PanelId> = panel_order(&cfg.panels).into_iter().filter(|id| !(windows_quick && *id == PanelId::Controls)).collect();
    if order.is_empty() { vec![PanelId::Music] } else { order }
}

/// Whether the tray icon shows: the setting, or the dock is off. With the
/// dock off there is no other menu, so the icon is the way to Settings,
/// Pause, Restart and Quit. A preview dock counts as on: its menu is there.
/// Without it, a right-click on the island (or the dock) has its menu.
fn tray_visible(cfg: &Config) -> bool {
    cfg.general.show_tray_icon
}

/// Builds panels in config order, reusing existing ones (they keep their
/// state and background services).
fn arrange_panels(ids: &[PanelId], mut old: Vec<Box<dyn Panel>>, tx: &EventSender, cfg: &Config) -> Vec<Box<dyn Panel>> {
    ids.iter()
        .map(|id| match old.iter().position(|p| p.id() == *id) {
            Some(i) => old.swap_remove(i),
            None => make_panel(*id, tx, cfg),
        })
        .collect()
}

fn read_config_text() -> String {
    std::fs::read_to_string(config::config_path()).unwrap_or_default()
}

/// What the island's window shows, still empty.
fn island_visual(dev: &RenderDevice, hwnd: HWND) -> Result<IslandVisual> {
    let mut visual = IslandVisual::new(dev, hwnd)?;
    visual.content_from_island();
    visual.enable_glass_shell();
    Ok(visual)
}

impl App {
    pub fn new(
        cfg: Config,
        config_text: String,
        tx: EventSender,
        rx: Receiver<AppEvent>,
        signing_in: bool,
        started_at: std::time::Instant,
    ) -> Result<Self> {
        let hwnd = tx.hwnd();
        let t_dev = std::time::Instant::now();
        let dev = RenderDevice::new()?;
        let mut visual = island_visual(&dev, hwnd)?;
        visual.set_theme(cfg.active_theme())?;
        log::debug(&format!(
            "startup: render device ready at {} ms (+{} ms)",
            started_at.elapsed().as_millis(),
            t_dev.elapsed().as_millis()
        ));
        let mons = monitors::enumerate();
        let monitor_count = mons.len();
        let monitor = choose_monitor_from(&cfg, &mons).unwrap_or(MonitorInfo {
            id: String::new(),
            rect: RectI { left: 0, top: 0, right: 1920, bottom: 1080 },
            scale: 1.0,
            primary: true,
        });
        let tray = Tray::deferred(hwnd);
        let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        crate::calendar::feeds::set_notes(cfg.calendar.notes);
        crate::music::session::set_player(&cfg.music.player);
        let t_panels = std::time::Instant::now();
        let panels = arrange_panels(&panel_ids(&cfg), Vec::new(), &tx, &cfg);
        let active = load_last_tab(&last_tab_path())
            .and_then(|id| panels.iter().position(|p| p.id() == id))
            .unwrap_or(0);
        log::debug(&format!(
            "startup: panels ready at {} ms (+{} ms)",
            started_at.elapsed().as_millis(),
            t_panels.elapsed().as_millis()
        ));
        let mut app = App {
            cfg: ConfigHolder { current: cfg },
            config_text,
            tx,
            rx,
            dev,
            visual,
            tinted: None,
            solid_now: false,
            text: TextCache::default(),
            monitor,
            monitor_count,
            size: SizeClass::Collapsed,
            presence: Presence::Normal,
            dwell: HoverDwell::default(),
            peeked_at: None,
            click_spent: false,
            calm: false,
            part: None,
            hung_up: None,
            hearing: None,
            deaf: None,
            guide_due: None,
            before_guide: None,
            window_rect: RectI::default(),
            target_rect: RectI::default(),
            area: RectI::default(),
            reserved: None,
            paused: false,
            polling: false,
            poll_fast: false,
            tracking_leave: false,
            collapse_pending: false,
            panels,
            active,
            hits: Vec::new(),
            tab_hits: Vec::new(),
            tab_shapes: Vec::new(),
            panel_hits: Vec::new(),
            panel_shapes: Vec::new(),
            panel_area: RectF::default(),
            hover: Default::default(),
            scroll_hover_suppressed: false,
            scroll_anchor_pt: None,
            tick_armed: None,
            idle_armed: false,
            glide_stats: (0, 0.0, 0.0, 0),
            glide: Default::default(),
            frames: None,
            last_frame: None,
            glide_drawn: 0.0,
            scroll: None,
            bar_drag: None,
            bar_shown: None,
            bar_woke: 0,
            dragging: None,
            recheck_looks: 0,
            tab_drag: None,
            hover_tab: None,
            named_tab: None,
            open_hover_guard: None,
            pending_reveal: None,
            title_preview: TitlePreview::default(),
            title_marquee_armed: None,
            visited_music_while_open: false,
            press: None,
            dragged_out: false,
            tab_wheel: TabWheel::default(),
            tab_slide: TabSlide::default(),
            touch: None,
            pressed_in: false,
            half_char: None,
            ime_typed: String::new(),
            popups: PopupQueue::default(),
            waiting: Vec::new(),
            audio: None,
            bluetooth: None,
            wifi: None,
            volume_keys: None,
            held_until: None,
            brightness: None,
            brightness_primed: false,
            battery: None,
            caps_registered: false,
            hotkeys: Hotkeys::default(),
            refused: Refused::default(),
            preview: None,
            picker: None,
            shot_whole: false,
            daily_from: None,
            tray,
            taskbar_created,
            startup_stage: StartupStage::PendingCore,
            taskbar_synced: false,
            face: hwnd,
            moves: if signing_in { Moves::None } else { Moves::Last },
            popup_shown: None,
            talk: None,
            talk_left: None,
            reads_notifications: false,
            started_at,
        };
        crate::ui::ticker::serve();
        let t_frame = std::time::Instant::now();
        app.resize_content()?;
        overlay::set_click_through(hwnd, true);
        app.update_foreground_watch();
        app.presence = app.compute_presence();
        app.place(app.rest_size(), false)?;
        app.redraw();
        app.apply_visibility();
        app.tell_tabs();
        log::debug(&format!(
            "startup: first frame prepared at {} ms (+{} ms)",
            app.started_at.elapsed().as_millis(),
            t_frame.elapsed().as_millis()
        ));
        app.schedule_startup_stage();
        if signing_in {
            unsafe {
                SetTimer(Some(hwnd), TIMER_FACE, FACE_LOOK_MS, None);
            }
        }
        Ok(app)
    }

    /// Gives the island a new window after signing in. In the first moments
    /// after Windows has started, a window never gets the glass: it stays black
    /// as long as it lives, whatever is put into it later. The app's own stays,
    /// hidden, for messages and timers; so many hang on it.
    fn renew_window(&mut self) {
        let next = next_move(self.moves, overlay::desktop_shows(), self.started_at.elapsed());
        if next == self.moves || self.size == SizeClass::Expanded {
            return;
        }
        let before = std::mem::replace(&mut self.moves, next);
        if next == Moves::Last {
            unsafe {
                let _ = KillTimer(Some(self.hwnd()), TIMER_FACE);
            }
        }
        if let Err(e) = self.move_to_new_window() {
            log::debug(&format!("new island window failed after {before:?}: {e}"));
            // Better the old one than none.
            self.apply_visibility();
        }
    }

    fn move_to_new_window(&mut self) -> Result<()> {
        let face = overlay::create()?;
        let visual = match island_visual(&self.dev, face) {
            Ok(v) => v,
            Err(e) => {
                overlay::destroy_face(face);
                return Err(e);
            }
        };
        overlay::set_click_through(face, overlay::is_click_through(self.face));
        overlay::attach_face(self.hwnd(), face);
        let before = std::mem::replace(&mut self.face, face);
        let old = std::mem::replace(&mut self.visual, visual);
        self.set_island_theme();
        self.resize_content()?;
        // A new one is whole, whatever the old one was.
        self.part = None;
        // Not where it is yet, so `place` moves it.
        self.window_rect = RectI::default();
        self.place(self.size, false)?;
        self.redraw();
        self.apply_visibility();
        self.update_bars();
        crate::shelf::drop::accept(face, self.tx.clone());
        unsafe {
            // On screen before the old one goes.
            let _ = windows::Win32::Graphics::Dwm::DwmFlush();
            let _ = ShowWindow(before, SW_HIDE);
        }
        drop(old);
        if before != self.hwnd() {
            crate::shelf::drop::refuse(before);
            overlay::destroy_face(before);
        }
        Ok(())
    }

    /// Arms the low-priority one-shot startup timer so the message loop commits
    /// the first compositor frame before deferred shell and background services run.
    fn schedule_startup_stage(&self) {
        if self.startup_stage != StartupStage::Done {
            unsafe {
                SetTimer(Some(self.hwnd()), TIMER_STARTUP, STARTUP_STAGE_DELAY_MS, None);
            }
        }
    }

    /// Executes the next deferred post-first-frame startup stage at most once.
    fn run_startup_stage(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_STARTUP);
        }
        let Some(stage) = self.startup_stage.take_next() else { return };
        let t_stage = std::time::Instant::now();
        match stage {
            StartupStage::PendingCore => {
                self.tray.set_visible(tray_visible(&self.cfg.current));
                config::watch::spawn(config::data_dir(), self.tx.clone());
                if !self.taskbar_synced {
                    self.sync_taskbar_at_start();
                }
                // Re-evaluate foreground hook now that `taskbar::enabled()` reflects synced state.
                self.update_foreground_watch();
                popup::osd::watch();
                crate::shelf::drop::accept(self.face, self.tx.clone());
                if let Err(e) = crate::clipboard::watch::listen(self.hwnd()) {
                    log::debug(&format!("clipboard listener failed: {e}"));
                }
                log::debug(&format!(
                    "startup: stage A (tray/taskbar/shell) done at {} ms (+{} ms)",
                    self.started_at.elapsed().as_millis(),
                    t_stage.elapsed().as_millis()
                ));
                self.schedule_startup_stage();
            }
            StartupStage::PendingServices => {
                self.update_sources();
                self.apply_autostart();
                self.look_at_wallpaper(false);
                match update::finish() {
                    Some(Finished::New(from)) if guide::has_news(from) => self.push_popup(PopupKind::Tell {
                        glyph: GLYPH_UPDATE,
                        title: trf("This is Skerrin {}", &[&env!("CARGO_PKG_VERSION")]),
                        detail: tr("Click to see what's new").into(),
                        opens: popup::Opens::News(from),
                    }),
                    Some(Finished::New(_)) => self.note(GLYPH_UPDATE, tr("Updated"), &trf("This is Skerrin {}", &[&env!("CARGO_PKG_VERSION")])),
                    Some(Finished::Not) => self.push_popup(PopupKind::Error(tr("The update couldn't be put in place. Nothing has changed.").into())),
                    None => {}
                }
                if crate::crash::left_one() {
                    self.push_popup(PopupKind::Tell {
                        glyph: GLYPH_CRASH,
                        title: tr("Skerrin stopped unexpectedly").into(),
                        detail: tr("There is a note in Settings, Data & about").into(),
                        opens: popup::Opens::Settings,
                    });
                }
                log::debug(&format!(
                    "startup: stage B (sources/watchers) done at {} ms (+{} ms)",
                    self.started_at.elapsed().as_millis(),
                    t_stage.elapsed().as_millis()
                ));
            }
            StartupStage::Done => {}
        }
    }

    /// The dock takes Explorer's place, so at sign-in it waits until Explorer
    /// has made its taskbar: then that never shows, and tray icons find ours.
    fn sync_taskbar_at_start(&mut self) {
        let cfg = &self.cfg.current;
        let wait = taskbar::takes_over(&cfg.taskbar) && taskbar::explorer::explorer_main_tray().is_none() && self.started_at.elapsed() < DOCK_WAIT_MOST;
        unsafe {
            if wait {
                SetTimer(Some(self.hwnd()), TIMER_DOCK, DOCK_LOOK_MS, None);
                return;
            }
            let _ = KillTimer(Some(self.hwnd()), TIMER_DOCK);
        }
        self.taskbar_synced = true;
        taskbar::sync(cfg, &self.dev, &self.tx);
        self.update_foreground_watch();
    }

    /// Windows' banners are only kept away while the island really shows what
    /// they say.
    fn sync_banners(&self) {
        let c = &self.cfg.current;
        let listens = !self.paused && c.notifications.enabled && c.popups.notifications;
        popup::calls::set(listens && !c.notifications.muted_apps.iter().any(|a| a == popup::calls::APP), &self.tx);
        popup::banners::set(self.reads_notifications && !self.paused && c.notifications.enabled && c.notifications.only_here && c.popups.notifications, &self.tx);
    }

    /// Starts/stops popup sources to match `popups.*` flags.
    fn update_sources(&mut self) {
        self.sync_banners();
        let p = self.cfg.current.popups.clone();
        let hwnd = self.hwnd();
        let t = &self.cfg.current.taskbar;
        if p.volume || p.mic || (t.enabled && t.mic) {
            if self.audio.is_none() {
                self.audio = AudioWatch::new(self.tx.clone())
                    .inspect_err(|e| log::debug(&format!("audio watch failed: {e}")))
                    .ok();
            }
        } else {
            self.audio = None;
        }
        if p.caps_lock != self.caps_registered {
            if p.caps_lock {
                sources::register_caps_lock(hwnd);
                self.caps_registered = true;
            } else {
                sources::unregister_caps_lock();
                self.caps_registered = false;
            }
        }
        if p.brightness && self.brightness.is_none() {
            self.brightness_primed = false;
            self.brightness = sources::register_brightness(hwnd);
        } else if !p.brightness {
            if let Some(h) = self.brightness.take() {
                sources::unregister_brightness(h);
            }
        }
        if !p.battery {
            self.battery = None;
        } else if self.battery.is_none() {
            self.battery = Some(popup::battery::BatteryWatch::new(hwnd));
        }
        if p.bluetooth || p.bluetooth_gone {
            if self.bluetooth.is_none() {
                self.bluetooth = BluetoothWatch::new(self.tx.clone())
                    .inspect_err(|e| log::debug(&format!("bluetooth watch failed: {e}")))
                    .ok();
            }
        } else {
            self.bluetooth = None;
        }
        if p.wifi {
            if self.wifi.is_none() {
                self.wifi = WifiWatch::new(self.tx.clone()).inspect_err(|e| log::debug(&format!("wifi watch failed: {e}"))).ok();
            }
        } else {
            self.wifi = None;
        }
        if p.volume {
            if self.volume_keys.is_none() {
                self.volume_keys = VolumeKeys::start().inspect_err(|e| log::debug(e)).ok();
            }
        } else {
            self.volume_keys = None;
        }
        self.update_volume_keys();
        self.update_daily();
        update::sync(self.cfg.current.general.updates, &self.tx);
        self.update_hotkeys();
        if !self.cfg.current.preview.enabled {
            self.preview = None;
        } else if self.preview.is_none() {
            self.preview = Some(Preview::start(self.tx.clone(), TIMER_PREVIEW));
        }
    }

    /// Asks Windows for the keys in the settings.
    fn update_hotkeys(&mut self) {
        let hwnd = self.hwnd();
        let mut refused = Vec::new();
        for job in JOBS {
            let has = |id| self.panels.iter().any(|p| p.id() == id);
            let key = match job {
                Job::Search if has(PanelId::Search) => self.cfg.current.search.key,
                Job::Screenshot if has(PanelId::Tools) => self.cfg.current.screenshots.key,
                _ => Default::default(),
            };
            if !self.hotkeys.set(hwnd, job, key) {
                refused.push(key);
            }
        }
        for key in self.refused.note(&refused) {
            self.push_popup(PopupKind::Error(trf("{} is taken by another app. Pick other keys in Settings, Tabs.", &[&key])));
        }
        unsafe {
            match self.refused.wait() {
                Some(ms) => {
                    SetTimer(Some(hwnd), TIMER_KEYS, ms, None);
                }
                None => {
                    let _ = KillTimer(Some(hwnd), TIMER_KEYS);
                }
            }
        }
    }

    /// The search key: opens the Search tab ready to type, or closes it.
    fn toggle_search(&mut self) {
        let Some(idx) = self.panels.iter().position(|p| p.id() == PanelId::Search) else { return };
        if self.size == SizeClass::Expanded && self.active == idx && self.panels[idx].holds_open() {
            self.collapse();
            return;
        }
        if self.show_tab(PanelId::Search) {
            self.panel_action(&Action::Search(SearchAction::Focus));
        }
    }

    /// The screenshot key, or the Tools tab once the island has closed.
    fn take_shot(&mut self, whole: bool) {
        // Pressed again: never mind.
        if self.picker.take().is_some() {
            return;
        }
        let at = if whole { self.monitor.rect } else { capture::whole() };
        let grabbed = capture::grab(at).and_then(|shot| {
            if whole {
                capture::save(shot, self.tx.clone());
            } else {
                self.picker = Some(Picker::open(shot, self.hwnd(), &self.dev, &self.text, self.cfg.current.active_theme())?);
            }
            Ok(())
        });
        if let Err(e) = grabbed {
            log::debug(&format!("screenshot failed: {e}"));
            self.note(tools::panel::GLYPH_TROUBLE, tr("No screenshot"), tr("Windows didn't allow it just now"));
        }
    }

    fn on_picker(&mut self, s: picker::Signal, lparam: LPARAM) {
        let Some(p) = &mut self.picker else { return };
        let Some(end) = p.on_signal(s, lparam, &self.dev, &self.text, self.cfg.current.active_theme()) else { return };
        self.picker = None;
        if let Picked::Part(shot) = end {
            capture::save(shot, self.tx.clone());
        }
    }

    fn note(&mut self, glyph: char, title: &str, detail: &str) {
        self.push_popup(PopupKind::Note { glyph, title: title.into(), detail: detail.into() });
    }

    /// News for the Tools tab: what the island itself does about it.
    fn on_tool(&mut self, n: &News) {
        match n {
            News::DragIn => {
                self.select_tab(PanelId::Tools);
            }
            News::Files(_) => {
                if self.show_tab(PanelId::Tools) {
                    self.held_until = Some(Self::now_ms() + DOCK_HOLD_MS);
                }
            }
            News::Shot(Ok(s)) => {
                use crate::clipboard::watch::{Payload, write};
                let copied = self.cfg.current.screenshots.copy
                    && write(self.hwnd(), Payload::Image { png: &s.png, dib: &s.dib }).inspect_err(|e| log::debug(&format!("screenshot copy failed: {e}"))).is_ok();
                let detail = if copied { tr("Copied, and kept in the Tools tab") } else { tr("Kept in the Tools tab") };
                self.note(tools::panel::GLYPH_SHOT, tr("Screenshot taken"), detail);
            }
            News::Shot(Err(e)) => {
                log::debug(&format!("screenshot not kept: {e}"));
                self.note(tools::panel::GLYPH_TROUBLE, tr("No screenshot"), tr("It couldn't be saved"));
            }
            News::Shots(_) | News::Progress { .. } | News::Converted { .. } => {}
        }
    }

    /// Files dragged over the island: the shelf shows where to drop them.
    fn on_shelf(&mut self, n: &crate::shelf::News) {
        use crate::shelf::News;
        let (News::Over { x, y, .. } | News::Dropped { x, y, .. }) = n else { return };
        if !self.show_tab(PanelId::Shelf) {
            return;
        }
        if matches!(n, News::Dropped { .. }) {
            self.held_until = Some(Self::now_ms() + DOCK_HOLD_MS);
        }
        let s = self.monitor.scale;
        let (x, y) = ((x - self.target_rect.left) as f32 / s, (y - self.target_rect.top) as f32 / s);
        self.with_active(|p, _| p.on_hover(x, y));
    }

    /// Opens the island on a tab; false when it can't open now.
    fn show_tab(&mut self, id: PanelId) -> bool {
        if self.size == SizeClass::Expanded {
            self.select_tab(id);
        } else if let Some(idx) = self.panels.iter().position(|p| p.id() == id) {
            // Straight onto the tab (expanding opens it).
            self.active = idx;
            save_last_tab(&last_tab_path(), id);
            self.expand();
        }
        self.size == SizeClass::Expanded && self.panels[self.active].id() == id
    }

    /// Looks for the picture of the day now and then while that is on.
    fn update_daily(&mut self) {
        let from = self.cfg.current.wallpapers.section();
        if from == self.daily_from {
            return;
        }
        self.daily_from = from;
        unsafe {
            if from.is_some() {
                SetTimer(Some(self.hwnd()), TIMER_DAILY, DAILY_MS, None);
                self.tx.send(AppEvent::DailyWallpaper);
            } else {
                let _ = KillTimer(Some(self.hwnd()), TIMER_DAILY);
            }
        }
    }

    /// The volume keys are ours exactly while the notch would show their
    /// popup; otherwise Windows handles them and shows its own.
    fn update_volume_keys(&self) {
        let shows = self.cfg.current.popups.volume
            && !self.paused
            && self.presence != Presence::Hidden
            && self.size != SizeClass::Expanded;
        volume_keys::set_taking(shows && self.volume_keys.is_some());
    }

    fn now_ms() -> u64 {
        crate::ui::glide::ticks_ms()
    }

    /// Queues a popup and shows it unless the island is open, hidden or paused.
    fn push_popup(&mut self, k: PopupKind) {
        if self.paused || self.presence == Presence::Hidden || self.size == SizeClass::Expanded {
            if k.can_wait() {
                let calls = matches!(k, PopupKind::Call { .. });
                self.waiting.push(k);
                // Nobody waits on the line until the island is closed, except
                // while something is being written in it.
                if calls && self.size == SizeClass::Expanded && !self.panels[self.active].holds_open() {
                    self.collapse();
                }
            } else if self.size == SizeClass::Expanded && matches!(k, PopupKind::Notification { .. }) {
                // Windows' own banner may be hidden for it. Only the newest:
                // the others are counted and listed.
                self.waiting.retain(|w| !matches!(w, PopupKind::Notification { .. }));
                self.waiting.push(k);
            }
            return;
        }
        let dur = self.cfg.current.popups.duration_ms as u64;
        if k.doubles_windows() {
            popup::osd::keep_away(dur.max(OSD_AWAY_MS));
        }
        self.popups.push(k, Self::now_ms(), dur);
        self.show_current_popup();
    }

    /// The island can be seen again, closed: what has waited for that.
    fn show_waiting(&mut self) {
        let listed = self.panels[self.active].id() == PanelId::Notifications;
        for k in std::mem::take(&mut self.waiting) {
            // Seen in the tab that was open.
            if listed && matches!(k, PopupKind::Notification { .. }) {
                continue;
            }
            self.push_popup(k);
        }
    }

    /// Shows the current popup (growing into popup size if needed) or, when
    /// none is left, returns to the closed island (or opens it if hovered).
    fn show_current_popup(&mut self) {
        let now = Self::now_ms();
        if self.size.is_popup() && self.cursor_inside() {
            self.popups.hold(now);
        } else {
            self.popups.let_go();
        }
        let current = self.popups.current(now);
        // A notification can be clicked to open its app; the rest let
        // clicks through to what is under them.
        let clickable = current.is_some_and(PopupKind::takes_clicks);
        let another = current.is_some() && current != self.popup_shown.as_ref();
        let before = self.popup_shown.clone();
        if another && let Some(PopupKind::Call { id, .. }) = current {
            popup::calls::put_away(*id);
        }
        self.popup_shown = current.cloned();
        let showing = current.map(PopupKind::size);
        if self.size != SizeClass::Expanded {
            overlay::set_click_through(self.face, !clickable);
        }
        let Some(size) = showing else {
            unsafe {
                let _ = KillTimer(Some(self.hwnd()), TIMER_POPUP);
            }
            if self.size.is_popup() {
                if before.as_ref().is_some_and(PopupKind::takes_clicks) {
                    // The pointer is still where the button was, or was only
                    // left there.
                    self.dwell.block_until_leave();
                    self.close_popup();
                } else if self.cursor_inside() {
                    self.expand();
                } else {
                    self.close_popup();
                }
            }
            return;
        };
        // It came under a pointer that was there already: nobody points at it.
        let came = another && matches!(self.popup_shown, Some(PopupKind::Notification { .. }));
        if self.size != size {
            let anim = self.anim_on();
            let _ = self.visual.set_content_opacity(0.0);
            let _ = self.visual.set_bars_fading(None, anim);
            // A shrink (from the music's wider island) would show the popup at
            // its old place, on the left, until the shape settled.
            self.visual.snap_content_next_shape();
            if let Err(e) = self.place(size, true) {
                log::debug(&format!("popup place failed: {e}"));
                return;
            }
            self.redraw();
            if anim {
                let message = size.is_message();
                let (dy, ms, delay) = if message { (MESSAGE_IN_DIP, MESSAGE_IN_MS, MESSAGE_IN_DELAY_MS) } else { (-3.5, FADE_IN_MS, FADE_IN_DELAY_MS) };
                let _ = self.visual.animate_content_enter(dy, self.monitor.scale, true);
                let _ = self.visual.fade_content(1.0, ms, delay);
            } else {
                let _ = self.visual.reset_content_motion();
                let _ = self.visual.set_content_opacity(1.0);
            }
        } else if another && size.is_message() && self.anim_on() {
            // The next message in the same place: its words come in anew.
            let _ = self.visual.set_content_opacity(0.0);
            self.redraw();
            let _ = self.visual.animate_content_enter(MESSAGE_IN_DIP, self.monitor.scale, true);
            let _ = self.visual.fade_content(1.0, MESSAGE_IN_MS, 0);
        } else {
            self.redraw();
        }
        if came && self.cursor_inside() {
            self.dwell.block_until_leave();
        }
        if let Some(deadline) = self.popups.deadline() {
            let wait = deadline.saturating_sub(now).max(1) as u32;
            unsafe {
                SetTimer(Some(self.hwnd()), TIMER_POPUP, wait, None);
            }
        }
    }

    fn anim_on(&self) -> bool {
        crate::ui::hover::animations_on()
    }

    /// Back to the closed island from a popup.
    fn close_popup(&mut self) {
        self.popup_shown = None;
        if self.anim_on() {
            if self.size.is_message() {
                let _ = self.visual.animate_content_leave(MESSAGE_OUT_DIP, self.monitor.scale, MESSAGE_OUT_MS);
                let _ = self.visual.fade_content(0.0, MESSAGE_OUT_MS, 0);
            } else {
                let _ = self.visual.fade_content(0.0, FADE_OUT_MS, 0);
            }
        }
        self.activate_pending_title_preview(true);
        if let Err(e) = self.place(self.rest_size(), true) {
            log::debug(&format!("popup close failed: {e}"));
        } else {
            self.schedule_reveal();
        }
    }

    /// The banner of a call goes before the ringing does: nobody may miss it.
    fn leave_ringing_to_its_window(&self) {
        if let Some(PopupKind::Call { id, .. }) = &self.popup_shown {
            popup::calls::bring_back(*id);
        }
    }

    fn hwnd(&self) -> HWND {
        self.tx.hwnd()
    }

    /// Whether something (music) is going on.
    fn is_live(&self) -> bool {
        self.live().is_some()
    }

    /// What goes on, for the closed island: a call before music.
    fn live(&self) -> Option<crate::panels::Live> {
        match &self.talk {
            Some(t) => Some(crate::panels::Live { art: t.face.clone(), color: TALK, playing: true, title: t.who.clone(), artist: String::new(), sung: None }),
            None => self.panels.iter().find_map(|p| p.live()),
        }
    }

    /// A call begins or is over: the closed island grows or shrinks for it.
    fn set_talk(&mut self, talk: Option<Talking>) {
        self.talk = talk;
        self.talk_left = None;
        unsafe {
            if self.talk.is_some() {
                SetTimer(Some(self.hwnd()), TIMER_TALK, 1000, None);
            } else {
                let _ = KillTimer(Some(self.hwnd()), TIMER_TALK);
            }
        }
        self.show_talk_card(false);
        if !self.size.is_popup() && self.size != SizeClass::Expanded {
            self.refresh_rest();
            self.redraw();
        }
        self.update_bars();
    }

    /// The card with the call's buttons, or folds it away.
    fn show_talk_card(&mut self, on: bool) {
        self.talk_left = None;
        match &self.talk {
            Some(t) if on => {
                let k = PopupKind::Talk { id: t.id, who: t.who.clone(), face: t.face.clone(), since: t.since, muted: t.muted };
                self.push_popup(k);
            }
            _ => {
                self.popups.end_talk(Self::now_ms());
                if self.popup_shown.as_ref().is_some_and(PopupKind::is_talk) && self.size.is_popup() {
                    self.show_current_popup();
                }
            }
        }
    }

    fn talk_does(&mut self, does: popup::TalkDoes) {
        let Some(id) = self.talk.as_ref().map(|t| t.id) else { return };
        match does {
            popup::TalkDoes::HangUp => {
                popup::calls::hang_up(id, self.tx.clone());
                // Over at once for who hangs up; WhatsApp takes a moment.
                self.hung_up = self.talk.take();
                self.set_talk(None);
            }
            popup::TalkDoes::Mute => {
                // Shown at once; the window tells a moment later how it is.
                let Some(t) = &mut self.talk else { return };
                t.muted = !t.muted;
                popup::calls::mute(id, t.muted, self.tx.clone());
                self.show_talk_card(true);
            }
            popup::TalkDoes::Window => {
                popup::calls::show(id);
                self.show_talk_card(false);
            }
        }
    }

    /// Whether `SizeClass::Collapsed` uses the compact live-music pill width
    /// (artwork + equaliser bars only, without a clock filling the middle).
    fn compact_music(&self) -> bool {
        self.talk.is_none() && self.is_live() && !self.cfg.current.music.clock
    }

    /// Current target dimensions (DIP) for `size`, matching `rect_for`.
    fn size_dip(&self, size: SizeClass) -> (f32, f32) {
        closed_size_dip(&self.cfg.current.island, size, self.compact_music())
    }

    /// Screen rectangle (physical px) for `size` within `area`.
    fn rect_for(&self, area: RectI, size: SizeClass) -> RectI {
        closed_island_rect(area, self.monitor.scale, &self.cfg.current.island, size, self.compact_music())
    }

    /// The size the island takes while closed.
    fn rest_size(&self) -> SizeClass {
        if self.talk.is_some() {
            // Also over a maximised window: a call is worth more than a line.
            return SizeClass::Collapsed;
        }
        let island = &self.cfg.current.island;
        let show_title = island.music_title && self.title_preview.is_active(Self::now_ms()) || self.sings();
        rest_size(self.presence, self.is_live(), island.idle, island.music_line, show_title)
    }

    /// Whether the closed island shows the lyrics of what plays. Between two
    /// verses too: it doesn't shrink and grow with them.
    fn sings(&self) -> bool {
        self.live().is_some_and(|l| l.sung.is_some())
    }

    /// Whether the title or the lyrics on the closed island still move.
    fn title_moves(&self) -> bool {
        self.size == SizeClass::Music
            && !self.paused
            && self.presence != Presence::Hidden
            && (self.title_preview.is_active(Self::now_ms()) || self.sings())
    }

    /// The next look of the closed island's title or lyrics.
    fn title_tick(&mut self) {
        if self.title_moves() {
            self.redraw();
        } else {
            self.arm_title_marquee(None);
            if self.title_preview.expire(Self::now_ms()) {
                self.refresh_rest();
            }
        }
    }

    /// When the closed island's title or lyrics are drawn again: with the
    /// display's frames while they move, else by a timer. (A timer alone
    /// comes after 16 or 31 ms, and the title stumbled along.)
    fn arm_title_marquee(&mut self, next_ms: Option<u32>) {
        let closed = self.size != SizeClass::Expanded;
        let beat = closed && next_ms.is_some_and(|ms| ms <= crate::music::MARQUEE_FRAME_MS);
        if next_ms == self.title_marquee_armed && (!beat || self.frames.is_some()) {
            return;
        }
        self.title_marquee_armed = next_ms;
        if beat {
            unsafe {
                let _ = KillTimer(Some(self.hwnd()), TIMER_TITLE_MARQUEE);
            }
            return self.start_glide();
        }
        if closed && self.frames.is_some() {
            self.stop_glide();
        }
        unsafe {
            match next_ms {
                Some(ms) => {
                    SetTimer(Some(self.hwnd()), TIMER_TITLE_MARQUEE, ms.max(16), None);
                }
                None => {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_TITLE_MARQUEE);
                }
            }
        }
    }

    /// Whether the closed island can visibly show the track-title preview right
    /// now. `leaving_overlay` is `true` while transitioning out of `Expanded` or
    /// a popup back to the closed island.
    fn can_show_title_preview(&self, leaving_overlay: bool) -> bool {
        let island = &self.cfg.current.island;
        !self.paused
            && self.presence == Presence::Normal
            && island.music_title
            && !island.music_line
            && (leaving_overlay || (self.size != SizeClass::Expanded && !self.size.is_popup()))
    }

    /// Queues a fresh closed-island title preview when leaving the expanded
    /// Music player while a track is actively playing (deferred if the closed
    /// island is currently `Slim`, `Hidden`, `paused`, or showing a popup).
    fn queue_music_return_preview(&mut self) {
        let live = self.panels.iter().find_map(|p| p.live());
        let key = live.as_ref().map(|l| (l.title.as_str(), l.artist.as_str()));
        let enabled = self.cfg.current.island.music_title && !self.cfg.current.island.music_line;
        self.title_preview.queue_preview(key, enabled);
        if self.title_preview.pending {
            self.arm_title_marquee(None);
            unsafe {
                let _ = KillTimer(Some(self.hwnd()), TIMER_TITLE_PREVIEW);
            }
        }
    }

    /// Promotes a deferred title preview once the closed island becomes visible
    /// in `Presence::Normal` (e.g., leaving a maximized window or collapsing).
    fn activate_pending_title_preview(&mut self, leaving_overlay: bool) {
        if !self.can_show_title_preview(leaving_overlay) {
            return;
        }
        let now = Self::now_ms();
        if let Some(delay) = self.title_preview.activate_pending(now) {
            self.arm_title_marquee(None);
            unsafe {
                SetTimer(Some(self.hwnd()), TIMER_TITLE_PREVIEW, delay, None);
            }
        }
    }

    /// Updates the closed-island 6-second title preview from current playback state.
    /// Does not restart the timer on unrelated updates for the same playing track.
    fn sync_title_preview(&mut self) {
        let live = self.panels.iter().find_map(|p| p.live());
        let key = live.as_ref().map(|l| (l.title.as_str(), l.artist.as_str()));
        let enabled = self.cfg.current.island.music_title && !self.cfg.current.island.music_line;
        let visible_now = self.can_show_title_preview(false);
        let now = Self::now_ms();
        if let Some(delay) = self.title_preview.sync(key, now, enabled, visible_now) {
            self.arm_title_marquee(None);
            unsafe {
                SetTimer(Some(self.hwnd()), TIMER_TITLE_PREVIEW, delay, None);
            }
        } else if !self.title_preview.is_active(now) {
            self.arm_title_marquee(None);
            unsafe {
                let _ = KillTimer(Some(self.hwnd()), TIMER_TITLE_PREVIEW);
            }
        }
    }

    /// Starts a fresh 6-second title preview right away if music is playing
    /// (used when `[island] music_title` is newly switched on in Settings).
    fn trigger_title_preview(&mut self) {
        let live = self.panels.iter().find_map(|p| p.live());
        let key = live.as_ref().map(|l| (l.title.as_str(), l.artist.as_str()));
        let visible_now = self.can_show_title_preview(false);
        let now = Self::now_ms();
        if let Some(delay) = self.title_preview.trigger_now(key, now, visible_now) {
            self.arm_title_marquee(None);
            unsafe {
                SetTimer(Some(self.hwnd()), TIMER_TITLE_PREVIEW, delay, None);
            }
        }
    }

    /// Whether music started or ended while closed, for another size, or to
    /// be seen or not at the same one.
    fn rest_changed(&self) -> bool {
        let closed = self.size != SizeClass::Expanded && !self.size.is_popup();
        let rest = self.rest_size();
        let seen = !unseen(rest, self.is_live(), self.cfg.current.island.idle);
        let target = self.rect_for(self.island_area(), rest);
        closed && !self.paused && self.presence != Presence::Hidden && (self.size != rest || self.target_rect != target || self.visual.is_seen() != seen)
    }

    /// Transitions between closed island states (`Slim` <-> `Idle` <-> `Collapsed` <-> `Music`),
    /// avoiding sideways clock jumps when growing and settling cleanly when shrinking.
    fn transition_rest(&mut self, rest: SizeClass, animate: bool) {
        let anim = animate && self.anim_on();
        let (ow, oh) = self.island_draw_dip(self.size);
        let (nw, nh) = self.size_dip(rest);
        let growing = nw * nh >= ow * oh;
        if !anim {
            let _ = self.visual.set_bars_fading(None, false);
            if let Err(e) = self.place(rest, false) {
                log::debug(&format!("rest size failed: {e}"));
                return;
            }
            let _ = self.visual.settle_content();
            let _ = self.visual.reset_content_motion();
            self.redraw();
            let _ = self.visual.set_content_opacity(1.0);
            self.update_bars();
            let _ = self.visual.settle_shoulders();
            return;
        }
        if growing {
            let _ = self.visual.set_content_opacity(0.0);
            let _ = self.visual.set_bars_fading(None, false);
            if let Err(e) = self.place(rest, true) {
                log::debug(&format!("rest size failed: {e}"));
                return;
            }
            self.redraw();
            let _ = self.visual.animate_content_enter(-3.0, self.monitor.scale, true);
            let _ = self.visual.fade_content(1.0, FADE_IN_MS, FADE_IN_DELAY_MS);
            self.update_bars();
        } else {
            let _ = self.visual.fade_content(0.0, FADE_OUT_MS, 0);
            let _ = self.visual.set_bars_fading(None, true);
            if let Err(e) = self.place(rest, true) {
                log::debug(&format!("rest size failed: {e}"));
            } else {
                self.schedule_reveal();
            }
        }
    }

    /// The closed island takes its new size.
    fn refresh_rest(&mut self) {
        if !self.rest_changed() {
            return;
        }
        self.transition_rest(self.rest_size(), true);
    }

    /// The content surface is always expanded-size; the island clip reveals part of it.
    fn resize_content(&mut self) -> Result<()> {
        let (w, h) = island_size_dip(&self.cfg.current.island, SizeClass::Expanded);
        let s = self.monitor.scale;
        self.visual.resize_content(&self.dev, (w * s).ceil(), (h * s).ceil())
    }

    /// Moves/resizes the island to `size` on the current monitor.
    ///
    /// The window stays where it is (`frame_rect`, room for every size) and
    /// the island springs to its new size and place inside it. The window
    /// moves only for another monitor or island settings.
    pub fn place(&mut self, size: SizeClass, animate: bool) -> Result<()> {
        self.cancel_reveal();
        let island = &self.cfg.current.island;
        let scale = self.monitor.scale;
        let area = self.island_area();
        let target = self.rect_for(area, size);
        let (radius, hang, shoulder) = shape_of(island, size, scale);
        let seen = !unseen(size, self.is_live(), island.idle);
        let tsize = Vector2 { x: target.width() as f32, y: target.height() as f32 };
        let frame = frame_rect(area, scale, island);
        let moved = self.window_rect != frame;
        let calm = std::mem::take(&mut self.calm);
        self.visual.set_ease(if calm { MESSAGE_EASE } else { ease_between(self.size, size) });
        if moved {
            self.move_window(frame)?;
        } else if comes_to_front(size, crate::monitors::game_holds_screen()) {
            self.come_to_front();
        }
        let offset = Vector2 { x: (target.left - frame.left) as f32, y: (target.top - frame.top) as f32 };
        let anim = animate && !moved && self.anim_on();
        self.visual.set_shape(tsize, offset, radius, hang, shoulder, anim)?;
        self.visual.set_shell_frame(size != SizeClass::Slim, anim)?;
        self.visual.set_seen(seen, anim)?;
        // The window is as large as the open island: a message leaves the rest
        // of it to what is behind.
        let part = size.is_message().then(|| crate::layout::popup_part(frame, target, self.target_rect, (POPUP_ROOM_DIP * scale).round() as i32));
        if self.part != part {
            overlay::set_part(self.face, part);
            self.part = part;
        }
        self.size = size;
        self.target_rect = target;
        self.area = area;
        self.keep_room();
        self.update_volume_keys();
        Ok(())
    }

    /// The screen less any bar along its top (#18).
    fn island_area(&self) -> RectI {
        let screen = self.monitor.rect;
        let clear = (BAR_CLEAR_DIP * self.monitor.scale).round() as i32;
        crate::layout::island_space(screen, crate::monitors::work_area(screen), clear, self.cfg.current.island.reserve)
    }

    /// Has Windows keep the strip above the closed island free, or stop (#28).
    fn keep_room(&mut self) {
        let island = &self.cfg.current.island;
        let want = island.reserve.then(|| crate::layout::reserved_strip(self.monitor.rect, self.monitor.scale, island));
        self.reserved = taskbar::appbar::apply(self.hwnd(), taskbar::geometry::Side::Top, self.reserved, want);
        if want.is_some() && self.reserved.is_none() {
            log::debug("island: Windows wouldn't keep room for it");
        }
    }

    /// A bar came, went or moved: the island goes below it, or back up.
    fn follow_work_area(&mut self) {
        let frame = frame_rect(self.island_area(), self.monitor.scale, &self.cfg.current.island);
        if frame != self.window_rect
            && let Err(e) = self.place(self.size, false)
        {
            log::debug(&format!("place after work area change failed: {e}"));
        }
    }

    /// In front of other topmost windows, where it is.
    fn come_to_front(&self) {
        unsafe {
            let _ = SetWindowPos(self.face, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }

    fn move_window(&mut self, r: RectI) -> Result<()> {
        unsafe {
            SetWindowPos(self.face, Some(HWND_TOPMOST), r.left, r.top, r.width(), r.height(), SWP_NOACTIVATE)?;
        }
        self.window_rect = r;
        Ok(())
    }

    /// Schedules revealing the closed island's content once the shrink spring
    /// has mostly arrived, instead of waiting for the full spring tail.
    /// When Windows animations are disabled, reveals immediately.
    fn schedule_reveal(&mut self) {
        if !self.anim_on() {
            self.cancel_reveal();
            let _ = self.visual.settle_content();
            let _ = self.visual.reset_content_motion();
            if self.size != SizeClass::Expanded {
                self.redraw();
                let _ = self.visual.set_content_opacity(1.0);
            }
            self.update_bars();
            let _ = self.visual.settle_shoulders();
            return;
        }
        let seq = self.visual.anim_gen();
        self.pending_reveal = Some(seq);
        let delay = ((REVEAL_DELAY_MS as f32 * self.visual.shape_pace()).round() as u32).max(1);
        unsafe {
            SetTimer(Some(self.hwnd()), TIMER_REVEAL, delay, None);
        }
    }

    fn cancel_reveal(&mut self) {
        if self.pending_reveal.take().is_some() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd()), TIMER_REVEAL);
            }
        }
    }

    /// Settles content to the closed island's corner and fades it in once per
    /// shrink animation generation (never double-redraws).
    fn reveal_closed_content(&mut self, seq: u64) {
        if self.pending_reveal != Some(seq) {
            return;
        }
        self.cancel_reveal();
        if let Err(e) = self.visual.settle_content() {
            log::debug(&format!("content settle failed: {e}"));
        }
        let _ = self.visual.reset_content_motion();
        if self.size != SizeClass::Expanded {
            self.redraw();
            if self.anim_on() {
                let _ = self.visual.fade_content(1.0, FADE_IN_MS, 0);
            } else {
                let _ = self.visual.set_content_opacity(1.0);
            }
        }
        self.update_bars();
    }

    /// A shape animation finished: ensure closed content is revealed and hide
    /// any shoulders that faded out.
    fn finish_shrink(&mut self, seq: u64) {
        self.reveal_closed_content(seq);
        if let Err(e) = self.visual.settle_shoulders() {
            log::debug(&format!("shoulder settle failed: {e}"));
        }
    }

    /// Where the island's top-left is in the window (pixels): the window has
    /// room for every size.
    fn island_origin(&self) -> (i32, i32) {
        (self.target_rect.left - self.window_rect.left, self.target_rect.top - self.window_rect.top)
    }

    /// Combines cached tab-strip and panel hit regions + hover shapes and
    /// syncs the compositor hover highlight.
    fn sync_expanded_hits(&mut self) {
        self.hits.clear();
        self.hits.reserve(self.tab_hits.len() + self.panel_hits.len());
        self.hits.extend_from_slice(&self.tab_hits);
        self.hits.extend_from_slice(&self.panel_hits);
        let mut shapes = Vec::with_capacity(self.tab_shapes.len() + self.panel_shapes.len());
        shapes.extend_from_slice(&self.tab_shapes);
        shapes.extend_from_slice(&self.panel_shapes);
        self.hover.set_shapes(shapes);
        self.apply_hover();
    }

    /// Current island dimensions in DIPs, matching `place()`'s rounded physical
    /// pixels so fractional DPI scales (125%, 150%, 175%) never drift by 0.5 px.
    fn island_draw_dip(&self, size: SizeClass) -> (f32, f32) {
        let s = self.monitor.scale;
        if size == self.size && self.target_rect.width() > 0 && self.target_rect.height() > 0 && s > 0.0 {
            (self.target_rect.width() as f32 / s, self.target_rect.height() as f32 / s)
        } else {
            self.size_dip(size)
        }
    }

    fn pressed_tab(&self) -> Option<PanelId> {
        self.tab_drag.and_then(|(id, _, moved)| (!moved).then_some(id))
    }

    /// Lightweight VSync redraw for the tab strip alone while `TabSlide` runs,
    /// leaving the active panel untouched on its GPU-animated layer.
    fn redraw_tabs(&mut self) {
        if self.size != SizeClass::Expanded || self.panels[self.active].full_island() {
            return;
        }
        let theme = self.cfg.current.active_theme().clone();
        let (cw, ch) = self.island_draw_dip(SizeClass::Expanded);
        let sh = crate::layout::shoulder_dip(&self.cfg.current.island, SizeClass::Expanded);
        let full = RectF { x: sh, y: 0.0, w: cw - 2.0 * sh, h: ch };
        let marker = self.tab_slide.frame(std::time::Instant::now());
        let news = self.tabs_with_news();
        let order: Vec<PanelId> = self.panels.iter().map(|p| p.id()).collect();
        let active = self.active;
        let pressed = self.pressed_tab();
        let update_ready = matches!(update::status(), Status::Ready(_));
        let mut tab_hits = Vec::new();
        let mut tab_shapes = Vec::new();
        let res = draw_on(self.visual.content_surface(), &self.dev.dwrite, &self.text, &theme, self.monitor.scale, |p| {
            p.keep_shapes();
            draw_tabs_with_press(p, full, &order, order[active], marker, pressed, &news, &mut tab_hits);
            if update_ready {
                draw_update(p, full, order.len(), &mut tab_hits);
            }
            tab_shapes = p.take_shapes();
        });
        if let Err(e) = res {
            log::debug(&format!("tab redraw failed: {e}"));
        }
        self.tab_hits = tab_hits;
        self.tab_shapes = tab_shapes;
        self.sync_expanded_hits();
    }

    /// Lightweight VSync redraw for the active panel alone while scrolling or
    /// animating inside a tab, avoiding redundant tab-strip redraws.
    fn redraw_panel(&mut self) {
        if self.size != SizeClass::Expanded
            || self.panels[self.active].full_island()
            || self.tab_hits.is_empty()
            || self.visual.panel_surface().is_none()
        {
            return self.redraw();
        }
        let theme = self.cfg.current.active_theme().clone();
        let active = self.active;
        let area = self.panel_area;
        let panels = &mut self.panels;
        let mut panel_hits = Vec::new();
        let mut panel_shapes = Vec::new();
        let surface = self.visual.panel_surface().unwrap();
        let res = draw_on(surface, &self.dev.dwrite, &self.text, &theme, self.monitor.scale, |p| {
            p.keep_shapes();
            panels[active].draw(p, area, &mut panel_hits);
            panel_shapes = p.take_shapes();
        });
        if let Err(e) = res {
            log::debug(&format!("panel redraw failed: {e}"));
        }
        self.show_ticker(true);
        let seen = crate::ui::scroll::take();
        self.panel_hits = panel_hits;
        self.panel_shapes = panel_shapes;
        self.sync_expanded_hits();
        self.sync_scrollbar(seen, false);
        if let Some(i) = seen {
            self.glide.limit(i.max());
            if !self.glide.moving() {
                self.glide.jump(i.offset);
            }
        }
        if self.panels[self.active].tick_ms() == Some(8) {
            self.start_glide();
        }
        self.update_tick();
    }

    /// Gives the long title the last drawing asked for to the compositor.
    fn show_ticker(&mut self, on_page: bool) {
        let want = crate::ui::ticker::take();
        if let Err(e) = self.visual.set_ticker(&self.dev, &self.text, want, on_page, self.monitor.scale) {
            log::debug(&format!("sliding title failed: {e}"));
        }
    }

    /// Redraws the content surface for the current state.
    fn redraw(&mut self) {
        // While a shrink is fading out previous content, wait for its reveal so
        // a background event cannot overwrite the fading frame mid-collapse.
        if self.pending_reveal.is_some() && self.size != SizeClass::Expanded && !self.size.is_popup() {
            return;
        }
        let theme = self.cfg.current.active_theme().clone();
        let (cw, ch) = self.island_draw_dip(self.size);
        // Draw inside the body: a hanging notch's shoulders take the outer columns.
        let sh = crate::layout::shoulder_dip(&self.cfg.current.island, self.size);
        let full = RectF { x: sh, y: 0.0, w: cw - 2.0 * sh, h: ch };
        let size = self.size;
        let active = self.active;
        let pressed = self.pressed_tab();
        let update_ready = size == SizeClass::Expanded && matches!(update::status(), Status::Ready(_));
        let marker = self.tab_slide.frame(std::time::Instant::now());
        let news = self.tabs_with_news();
        let order: Vec<PanelId> = if size == SizeClass::Expanded {
            self.panels.iter().map(|p| p.id()).collect()
        } else {
            Vec::new()
        };
        let popup_kind = if size.is_popup() {
            self.popups.current(Self::now_ms()).cloned()
        } else {
            None
        };
        let need_live = size != SizeClass::Expanded || self.cfg.current.music.tint;
        let live = if need_live { self.live() } else { None };
        let talk = self.talk.as_ref().map(|t| (popup::lasted(Self::now_ms().saturating_sub(t.since)), t.muted));
        let now = Self::now_ms();
        let glow = if size == SizeClass::Slim {
            slim_glow(live.as_ref().map(|l| l.color), self.cfg.current.music.tint)
        } else {
            None
        };
        // Without a picture there is no colour of its own to take.
        if need_live {
            self.follow_music_colour(live.as_ref().filter(|l| l.art.is_some() && talk.is_none()).map(|l| l.color));
        } else {
            self.follow_music_colour(None);
        }
        let clock_on = self.cfg.current.music.clock;
        let full_island = size == SizeClass::Expanded && self.panels[active].full_island();
        if size == SizeClass::Expanded && !full_island && self.visual.panel_surface().is_some() {
            let s = self.monitor.scale;
            let clip_px = RectF { x: sh * s, y: TAB_ROW_HEIGHT * s, w: (cw - 2.0 * sh) * s, h: (ch - TAB_ROW_HEIGHT) * s };
            if let Err(e) = self.visual.set_panel_layer(Some(clip_px)) {
                log::debug(&format!("panel clip failed: {e}"));
            }
            let mut tab_hits = Vec::new();
            let mut tab_shapes = Vec::new();
            let mut area = RectF::default();
            let tab_res = draw_on(self.visual.content_surface(), &self.dev.dwrite, &self.text, &theme, s, |p| {
                p.keep_shapes();
                area = draw_tabs_with_press(p, full, &order, order[active], marker, pressed, &news, &mut tab_hits);
                if update_ready {
                    draw_update(p, full, order.len(), &mut tab_hits);
                }
                tab_shapes = p.take_shapes();
            });
            if let Err(e) = tab_res {
                log::debug(&format!("tab redraw failed: {e}"));
            }
            let panels = &mut self.panels;
            let mut panel_hits = Vec::new();
            let mut panel_shapes = Vec::new();
            let panel_surface = self.visual.panel_surface().unwrap();
            let panel_res = draw_on(panel_surface, &self.dev.dwrite, &self.text, &theme, s, |p| {
                p.keep_shapes();
                panels[active].draw(p, area, &mut panel_hits);
                panel_shapes = p.take_shapes();
            });
            if let Err(e) = panel_res {
                log::debug(&format!("panel redraw failed: {e}"));
            }
            self.show_ticker(true);
            let seen = crate::ui::scroll::take();
            self.tab_hits = tab_hits;
            self.tab_shapes = tab_shapes;
            self.panel_hits = panel_hits;
            self.panel_shapes = panel_shapes;
            self.panel_area = area;
            self.sync_expanded_hits();
            self.sync_scrollbar(seen, false);
            if let Some(i) = seen {
                self.glide.limit(i.max());
                if !self.glide.moving() {
                    self.glide.jump(i.offset);
                }
            }
            if self.panels[self.active].tick_ms() == Some(8) {
                self.start_glide();
            }
            self.arm_title_marquee(None);
            self.update_tick();
            return;
        }
        let _ = self.visual.set_panel_layer(None);
        self.tab_hits.clear();
        self.tab_shapes.clear();
        self.panel_hits.clear();
        self.panel_shapes.clear();
        let title_new = self.title_preview.is_active(Self::now_ms());
        let mut title_needs = 0;
        let anim_on = self.anim_on();
        let mut title_marquee_next: Option<u32> = None;
        let panels = &mut self.panels;
        let mut hits = Vec::new();
        let mut shapes = Vec::new();
        let res = draw_on(self.visual.content_surface(), &self.dev.dwrite, &self.text, &theme, self.monitor.scale, |p| {
            match size {
                SizeClass::Expanded if full_island => {
                    p.keep_shapes();
                    panels[active].draw(p, full, &mut hits);
                    shapes = p.take_shapes();
                }
                SizeClass::Expanded => {
                    p.keep_shapes();
                    let area = draw_tabs_with_press(p, full, &order, order[active], marker, pressed, &news, &mut hits);
                    if update_ready {
                        draw_update(p, full, order.len(), &mut hits);
                    }
                    panels[active].draw(p, area, &mut hits);
                    shapes = p.take_shapes();
                }
                SizeClass::Slim => {
                    // No room for art here: the line may glow in the music's colour.
                    if let Some(c) = glow {
                        p.round_rect(full, full.h / 2.0, c);
                    }
                }
                SizeClass::Idle => {
                    let dot = panels.iter().find_map(|p| p.strip_indicator());
                    draw_idle(p, full, &theme, dot, panels.iter().find_map(|p| p.countdown()));
                }
                SizeClass::Level | SizeClass::Popup | SizeClass::Call | SizeClass::Question | SizeClass::Choices if popup_kind.is_some() => {
                    if let Some(k) = &popup_kind {
                        popup::draw(p, full, k, now, &mut hits);
                    }
                }
                SizeClass::Collapsed | SizeClass::Music if live.is_some() => {
                    if let Some(l) = &live {
                        let r = RectF { x: full.x + LIVE_PAD, y: (full.h - LIVE_ART) / 2.0, w: LIVE_ART, h: LIVE_ART };
                        match &l.art {
                            Some(bmp) => {
                                let round = if talk.is_some() { LIVE_ART / 2.0 } else { 7.0 };
                                p.image(bmp, r, round);
                                let ring = if p.is_dark() {
                                    crate::config::Rgba(0xFF, 0xFF, 0xFF, 0x26)
                                } else {
                                    crate::config::Rgba(0x00, 0x00, 0x00, 0x1A)
                                };
                                p.round_rect_stroke(r, round, p.hairline(), ring);
                            }
                            None => p.icon(if talk.is_some() { '\u{E717}' } else { '\u{E8D6}' }, r, 13.0, l.color),
                        }
                        if let Some((time, muted)) = &talk {
                            draw_talk_time(p, live_title_area(full), time, *muted);
                            return;
                        }
                        match live_middle(size, clock_on) {
                            LiveMiddle::Title => {
                                // The song's name first, then what is sung.
                                let area = live_title_area(full);
                                let next = match l.sung.as_ref().filter(|s| !title_new && !s.line.is_empty()) {
                                    Some(s) => draw_sung(p, area, s, &theme, anim_on),
                                    None => {
                                        title_needs = draw_live_title(p, area, l, &theme, anim_on && title_new);
                                        None
                                    }
                                };
                                title_marquee_next = next.into_iter().chain(l.sung.as_ref().and_then(|s| s.next_ms)).min();
                            }
                            LiveMiddle::Clock => {
                                let dot = panels.iter().find_map(|p| p.strip_indicator());
                                draw_idle(p, live_title_area(full), &theme, dot, panels.iter().find_map(|p| p.countdown()));
                            }
                            LiveMiddle::Empty => {}
                        }
                    }
                }
                // A popup on its way out has nothing left to show.
                SizeClass::Level | SizeClass::Popup | SizeClass::Call | SizeClass::Question | SizeClass::Choices => {}
                SizeClass::Collapsed | SizeClass::Music => {
                    let indicators: Vec<_> = panels.iter().filter_map(|p| p.strip_indicator()).collect();
                    let widths: Vec<f32> = indicators.iter().map(|i| indicator_width(p, i, 16.0).max(16.0)).collect();
                    let mut x = full.x + full.w - 14.0 - widths.iter().sum::<f32>();
                    for (ind, w) in indicators.iter().zip(widths) {
                        draw_indicator(p, ind, RectF { x, y: 0.0, w, h: full.h }, 11.0, theme.accent);
                        x += w;
                    }
                }
            }
        });
        if let Err(e) = res {
            log::debug(&format!("redraw failed: {e}"));
        }
        self.show_ticker(false);
        let seen = crate::ui::scroll::take();
        self.hits = hits;
        self.hover.set_shapes(shapes);
        // What is under a pointer that stands still may have changed (including
        // while scrolling so the highlight tracks moving tiles frame-for-frame).
        self.apply_hover();
        self.sync_scrollbar(seen, false);
        if let Some(i) = seen {
            self.glide.limit(i.max());
            if !self.glide.moving() {
                self.glide.jump(i.offset);
            }
        }
        if self.size == SizeClass::Expanded && self.panels[self.active].tick_ms() == Some(8) {
            self.start_glide();
        }
        self.arm_title_marquee(title_marquee_next);
        if title_new && let Some(left) = self.title_preview.extend(title_needs, Self::now_ms()) {
            unsafe {
                SetTimer(Some(self.hwnd()), TIMER_TITLE_PREVIEW, left, None);
            }
        }
        self.update_tick();
    }

    /// Moves the scrollbar to the tab's thumb. It shows when the tab has been
    /// scrolled (by anything), or the pointer is over the part that scrolls.
    fn sync_scrollbar(&mut self, now: Option<crate::ui::scroll::ScrollInfo>, hovered: bool) {
        let before = self.scroll;
        self.scroll = now;
        let thumb = now.and_then(|i| i.thumb());
        let moved = before.zip(now).is_some_and(|(a, b)| a.offset != b.offset || a.view != b.view);
        let near = now.zip(self.hover.pointer()).is_some_and(|(i, (x, y))| i.over(x, y));
        let now_ms = Self::now_ms();
        let wake = thumb.is_some()
            && (hovered || near || self.bar_drag.is_some() || (moved && now_ms.saturating_sub(self.bar_woke) > BAR_WAKE_MS));
        if thumb == self.bar_shown && !wake {
            return;
        }
        if wake {
            self.bar_woke = now_ms;
        }
        self.bar_shown = thumb;
        let s = self.monitor.scale;
        let px = thumb.map(|t| RectF { x: t.x * s, y: t.y * s, w: t.w * s, h: t.h * s });
        let text = self.cfg.current.active_theme().text;
        let alpha = if self.bar_drag.is_some() {
            0x96
        } else if now.is_some_and(|i| i.horizontal) {
            0x5A
        } else {
            0x8C
        };
        let col = crate::config::Rgba(text.0, text.1, text.2, alpha);
        if let Err(e) = self.visual.set_scrollbar(px, crate::ui::scroll::THICK / 2.0 * s, col, wake, crate::ui::hover::animations_on()) {
            log::debug(&format!("scrollbar failed: {e}"));
        }
    }

    /// The display's beat starts, if it isn't running: the glide moves on each frame.
    fn start_glide(&mut self) {
        if self.frames.is_none() {
            self.glide_drawn = self.glide.pos();
            self.last_frame = Some(std::time::Instant::now());
            self.glide_stats = (0, 0.0, 0.0, 0);
            self.frames = Some(crate::ui::glide::Frames::start(self.hwnd().0 as isize, WM_APP_FRAME));
        }
    }

    /// Nothing glides any more (or the tab changed): the beat ends.
    fn stop_glide(&mut self) {
        let (n, sum, max, slow) = self.glide_stats;
        if n > 2 {
            log::debug(&format!("glide: {n} frames, avg {:.2} ms, max {:.2} ms, >20ms: {slow}", sum / n as f32, max));
        }
        self.glide_stats = (0, 0.0, 0.0, 0);
        self.frames = None;
        self.last_frame = None;
    }

    /// Suppresses transient hover activations when fast scrolling moves
    /// controls beneath a stationary pointer.
    fn maybe_suppress_scroll_hover(&mut self) {
        if !self.glide.moving() {
            return;
        }
        if self.glide.speed().abs() > SCROLL_SUPPRESS_SPEED || self.glide.remaining() > SCROLL_SUPPRESS_REM {
            if !self.scroll_hover_suppressed {
                self.scroll_hover_suppressed = true;
                self.scroll_anchor_pt = self.hover.pointer();
            }
            if self.hover.clear_lit() {
                let text = self.cfg.current.active_theme().text;
                let fade_ms = if crate::ui::hover::animations_on() { 70 } else { 1 };
                let _ = self.visual.set_hover_smooth(None, 0.0, crate::config::Rgba(text.0, text.1, text.2, HOVER_ALPHA), false, fade_ms);
            }
        }
    }

    /// One frame of the display-synced beat: advances scroll glide and/or tab slide.
    fn glide_frame(&mut self) {
        // Acknowledge immediately so the next VBlank can post without a double-VBlank
        // skip if `redraw()` overlaps the next vsync edge.
        if let Some(f) = &self.frames {
            f.ack();
        }
        let now = std::time::Instant::now();
        let dt = self.last_frame.map_or(0.016, |t| now.duration_since(t).as_secs_f32());
        self.last_frame = Some(now);
        let dt_ms = dt * 1000.0;
        self.glide_stats.0 += 1;
        self.glide_stats.1 += dt_ms;
        if dt_ms > self.glide_stats.2 {
            self.glide_stats.2 = dt_ms;
        }
        if dt_ms > 20.0 {
            self.glide_stats.3 += 1;
        }
        let gliding = self.glide.moving();
        let sliding = self.tab_slide.running();
        let panel_anim = self.panels[self.active].tick_ms() == Some(8);
        if self.size != SizeClass::Expanded {
            self.glide = Default::default();
            self.scroll_hover_suppressed = false;
            self.scroll_anchor_pt = None;
            if self.title_marquee_armed.is_some_and(|ms| ms <= crate::music::MARQUEE_FRAME_MS) {
                return self.title_tick();
            }
            return self.stop_glide();
        }
        if !gliding && !sliding && !panel_anim {
            if self.scroll_hover_suppressed {
                self.scroll_hover_suppressed = false;
                self.scroll_anchor_pt = None;
                self.apply_hover();
            }
            return self.stop_glide();
        }
        let mut need_panel = panel_anim;
        let mut released_hover = false;
        if gliding {
            let at = self.glide.step(dt);
            if self.scroll_hover_suppressed
                && (!self.glide.moving()
                    || (self.glide.speed().abs() < SCROLL_RELEASE_SPEED && self.glide.remaining() < SCROLL_RELEASE_REM))
            {
                self.scroll_hover_suppressed = false;
                self.scroll_anchor_pt = None;
                released_hover = true;
            }
            if !self.glide.moving() || (at - self.glide_drawn).abs() * self.monitor.scale >= 0.05 {
                self.glide_drawn = at;
                self.panels[self.active].set_scroll(at);
                need_panel = true;
            }
        }
        match (sliding, need_panel) {
            (true, true) => self.redraw(),
            (true, false) => self.redraw_tabs(),
            (false, true) => self.redraw_panel(),
            (false, false) => {
                if released_hover {
                    self.apply_hover();
                }
            }
        }
        if !(self.glide.moving() || self.tab_slide.running() || self.panels[self.active].tick_ms() == Some(8)) {
            self.stop_glide();
        }
    }

    /// A press on the scrollbar's thumb starts dragging it.
    fn grab_bar(&mut self, lparam: LPARAM) -> bool {
        let (x, y) = self.dip_from_lparam(lparam);
        let Some(info) = self.scroll.filter(|i| i.grabs(x, y)) else { return false };
        self.bar_drag = Some(info.along(x, y) - info.thumb_start());
        self.press = None;
        self.touch = None;
        unsafe {
            SetCapture(self.face);
        }
        true
    }

    /// The thumb follows the pointer, and so does the tab.
    fn drag_bar(&mut self, x: f32, y: f32) {
        let (Some(info), Some(into)) = (self.scroll, self.bar_drag) else { return };
        let to = info.offset_for(info.along(x, y) - into);
        self.panels[self.active].set_scroll(to);
        self.glide.jump(to);
        self.redraw();
    }

    /// Lights what the pointer is over (or puts the light out), from the hit
    /// regions of the last drawing.
    fn apply_hover(&mut self) {
        use crate::ui::hover::HoverChange;
        if self.size != SizeClass::Expanded {
            self.hover.set_pointer(None);
            self.scroll_hover_suppressed = false;
            self.scroll_anchor_pt = None;
        }
        if self.scroll_hover_suppressed {
            return;
        }
        let (cw, ch) = self.size_dip(self.size);
        self.hover.set_area(RectF { x: 0.0, y: 0.0, w: cw, h: ch });
        let change = self.hover.sync_change(&self.hits);
        if change == HoverChange::Unchanged {
            return;
        }
        let s = self.monitor.scale;
        let text = self.cfg.current.active_theme().text;
        let lit = self.hover.lit().map(|(r, radius)| (RectF { x: r.x * s, y: r.y * s, w: r.w * s, h: r.h * s }, radius * s));
        let (r, radius) = lit.unzip();
        let anim = crate::ui::hover::animations_on();
        let glide = anim && matches!(change, HoverChange::Switched { adjacent: true });
        let fade_ms = if !anim { 1 } else { 115 };
        if let Err(e) = self.visual.set_hover_smooth(r, radius.unwrap_or(0.0), crate::config::Rgba(text.0, text.1, text.2, HOVER_ALPHA), glide, fade_ms) {
            log::debug(&format!("hover failed: {e}"));
        }
    }

    /// Whether the closed island shows the time, which then moves on each
    /// minute: when idle, or beside the music (#57).
    fn shows_clock(&self) -> bool {
        let live = self.talk.is_none() && self.is_live();
        self.size == SizeClass::Idle
            || (matches!(self.size, SizeClass::Collapsed | SizeClass::Music) && live && live_middle(self.size, self.cfg.current.music.clock) == LiveMiddle::Clock)
    }

    /// Use the panel rate again as soon as the tab marker settles.
    fn update_tick(&mut self) {
        let want = if self.size == SizeClass::Expanded {
            self.panels[self.active].tick_ms().filter(|&ms| ms > 8)
        } else {
            None
        };
        if want != self.tick_armed {
            self.tick_armed = want;
            unsafe {
                if let Some(ms) = want {
                    SetTimer(Some(self.hwnd()), TIMER_TICK, ms, None);
                } else {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_TICK);
                }
            }
        }
        let clock = self.shows_clock();
        if clock {
            self.idle_armed = true;
            let counting = self.panels.iter().any(|p| p.countdown().is_some());
            unsafe {
                SetTimer(Some(self.hwnd()), TIMER_IDLE, if counting { COUNTDOWN_MS } else { clock::delay_now() }, None);
            }
        } else if self.idle_armed {
            self.idle_armed = false;
            unsafe {
                let _ = KillTimer(Some(self.hwnd()), TIMER_IDLE);
            }
        }
    }

    /// Equaliser bars on the closed pill while something plays.
    /// Before it runs: `first`, this is the very first start.
    pub fn greet(mut self, first: bool) -> Self {
        guide::set_app(&self.tx);
        self.guide_due = first.then_some(Kind::Tour);
        self
    }

    /// Fills the island with the tour or the news: a panel behind the tabs,
    /// which goes when the island closes or another tab is opened.
    fn show_guide(&mut self, kind: Kind) {
        if self.paused || self.presence == Presence::Hidden {
            // Once it can be seen.
            self.guide_due = Some(kind);
            return;
        }
        let open = self.size == SizeClass::Expanded;
        let was_full = self.panels[self.active].full_island();
        if open {
            self.cancel_hover_tab();
            self.name_tab(None);
            self.with_active(|p, ctx| p.on_close(ctx));
        }
        self.drop_guide();
        self.before_guide = Some(self.panels[self.active].id());
        self.panels.push(Box::new(GuidePanel::new(kind, &self.cfg.current)));
        self.active = self.panels.len() - 1;
        self.tab_slide = TabSlide::default();
        if open {
            self.after_fill(was_full);
            self.held_until = Some(Self::now_ms() + DOCK_HOLD_MS);
            self.redraw();
        } else {
            self.expand();
            if self.size == SizeClass::Expanded {
                // The pointer isn't there yet: it was clicked elsewhere.
                self.held_until = Some(Self::now_ms() + DOCK_HOLD_MS);
            }
        }
        // Not once more at the next start, should nothing else be kept.
        if let Err(e) = crate::kept::save(&config::data_dir().join("tour.json"), &true) {
            log::debug(&format!("the tour isn't remembered: {e}"));
        }
    }

    /// Takes it out again, and goes back to the tab there was before.
    fn drop_guide(&mut self) {
        let Some(i) = self.panels.iter().position(|p| p.id() == PanelId::Guide) else { return };
        self.panels.remove(i);
        if self.active >= i {
            let before = self.before_guide.take();
            self.active = before.and_then(|id| self.panels.iter().position(|p| p.id() == id)).unwrap_or(0);
        }
    }

    /// Listens to the music while its bars can be seen, and only then.
    fn sync_hearing(&mut self) {
        let closed = matches!(self.size, SizeClass::Collapsed | SizeClass::Music) && self.pending_reveal.is_none();
        let tab = self.size == SizeClass::Expanded && self.panels[self.active].id() == PanelId::Music;
        let seen = (closed || tab) && !self.paused && self.presence != Presence::Hidden && self.talk.is_none() && self.anim_on();
        let player = if seen { self.panels.iter().find_map(|p| p.plays()) } else { None };
        let player = player.filter(|p| self.deaf.as_deref() != Some(*p));
        if self.hearing.as_ref().map(|h| h.player.as_str()) != player {
            let player = player.map(str::to_string);
            // The one before ends as it is dropped.
            self.hearing = player.map(|p| Hearing::start(p, self.tx.clone()));
        }
    }

    fn update_bars(&mut self) {
        self.sync_hearing();
        let live = self.live();
        let show = matches!(self.size, SizeClass::Collapsed | SizeClass::Music)
            && !self.paused
            && self.presence != Presence::Hidden
            && self.pending_reveal.is_none();
        self.visual.bars_follow_voice(self.talk.is_some() || self.hearing.is_some());
        popup::calls::island_shows(!self.paused && self.presence != Presence::Hidden);
        popup::calls::voice_is_seen(show && self.talk.is_some() && self.anim_on());
        let place = match (show, live) {
            (true, Some(l)) => {
                let (w, h) = self.island_draw_dip(self.size);
                let sh = crate::layout::shoulder_dip(&self.cfg.current.island, self.size);
                let s = self.monitor.scale;
                Some(((w - sh - LIVE_PAD - 4.0 - LIVE_BARS_W) * s, (h - LIVE_BARS_H) / 2.0 * s, LIVE_BARS_H * s, s, l.color))
            }
            _ => None,
        };
        if let Err(e) = self.visual.set_bars_fading(place, self.anim_on()) {
            log::debug(&format!("bars failed: {e}"));
        }
    }

    /// Gives an event to every panel; redraws if any of them changed.
    fn route_to_panels(&mut self, e: &AppEvent) {
        let hwnd = self.face;
        let before = self.panels.iter().find_map(|p| p.live()).map(|l| l.color);
        let mut changed = false;
        for p in self.panels.iter_mut() {
            let mut ctx = Ctx { cfg: &self.cfg.current, tx: &self.tx, hwnd, dev: &self.dev };
            changed |= p.on_event(e, &mut ctx);
        }
        let after = self.panels.iter().find_map(|p| p.live()).map(|l| l.color);
        if matches!(e, AppEvent::Media(_)) {
            self.sync_title_preview();
        }
        // About to change size: drawn again once it has.
        if !self.rest_changed() {
            if needs_redraw(self.size, changed, before, after) {
                self.redraw();
            }
            self.update_bars();
        }
        self.refresh_rest();
        let popups: Vec<PopupKind> = self.panels.iter_mut().flat_map(|p| p.take_popups()).collect();
        for k in popups {
            self.push_popup(k);
        }
    }

    fn expand(&mut self) {
        if self.paused || self.presence == Presence::Hidden || self.size == SizeClass::Expanded {
            return;
        }
        self.set_poll_fast(false);
        self.cancel_hover_tab();
        self.arm_title_marquee(None);
        self.tab_slide = TabSlide::default();
        // Reminders behind the one showing come once it is closed again.
        self.waiting.extend(self.popups.clear());
        self.leave_ringing_to_its_window();
        self.popup_shown = None;
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_POPUP);
        }
        let anim = self.anim_on();
        overlay::set_click_through(self.face, false);
        let _ = self.visual.set_content_opacity(0.0);
        let _ = self.visual.reset_panel_motion();
        let _ = self.visual.set_bars_fading(None, anim);
        if let Err(e) = self.place(SizeClass::Expanded, true) {
            log::debug(&format!("expand failed: {e}"));
            return;
        }
        self.open_hover_guard = Some(OpenHoverGuard::new(Self::now_ms(), self.cursor_dip()));
        self.visited_music_while_open = self.panels[self.active].id() == PanelId::Music;
        self.with_active(|p, ctx| p.on_open(ctx));
        self.redraw();
        self.look_at_wallpaper(false);
        if anim {
            let _ = self.visual.animate_content_enter(-5.0, self.monitor.scale, true);
            let _ = self.visual.fade_content(1.0, FADE_IN_MS, FADE_IN_DELAY_MS);
        } else {
            let _ = self.visual.reset_content_motion();
            let _ = self.visual.set_content_opacity(1.0);
        }
    }

    fn collapse(&mut self) {
        self.collapse_pending = false;
        self.held_until = None;
        if self.size != SizeClass::Expanded {
            return;
        }
        overlay::set_click_through(self.face, true);
        self.dwell.block_until_leave();
        self.end_tab_drag();
        self.cancel_hover_tab();
        self.name_tab(None);
        self.open_hover_guard = None;
        self.dragging = None;
        self.bar_drag = None;
        self.glide = Default::default();
        self.scroll_hover_suppressed = false;
        self.scroll_anchor_pt = None;
        self.stop_glide();
        self.press = None;
        self.dragged_out = false;
        self.pressed_in = false;
        self.tick_armed = None;
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_TICK);
            let _ = KillTimer(Some(self.hwnd()), TIMER_COLLAPSE);
        }
        // Clear any active hover pill and scrollbar so keyboard/hotkey/dock
        // collapses never leave orphaned highlights inside the shrinking shell.
        self.hover.set_pointer(None);
        self.apply_hover();
        self.sync_scrollbar(None, false);
        let _ = self.visual.reset_content_motion();
        // Search is closed by a key, with the eyes on it: at the pace of the
        // others, which a pointer has left, it was gone at once.
        let calm = self.panels[self.active].id() == PanelId::Search;
        if self.anim_on() {
            if calm {
                let _ = self.visual.animate_content_leave(MESSAGE_OUT_DIP, self.monitor.scale, MESSAGE_OUT_MS);
            }
            let _ = self.visual.fade_content(0.0, if calm { MESSAGE_OUT_MS } else { FADE_OUT_MS }, 0);
        }
        self.with_active(|p, ctx| p.on_close(ctx));
        self.drop_guide();
        self.calm = calm;
        if std::mem::take(&mut self.visited_music_while_open) {
            self.queue_music_return_preview();
        }
        self.activate_pending_title_preview(true);
        if let Err(e) = self.place(self.rest_size(), true) {
            log::debug(&format!("collapse failed: {e}"));
        } else {
            self.schedule_reveal();
        }
    }

    /// Runs `f` on the active panel with a context.
    fn with_active<R>(&mut self, f: impl FnOnce(&mut dyn Panel, &mut Ctx) -> R) -> R {
        let hwnd = self.face;
        let mut ctx = Ctx { cfg: &self.cfg.current, tx: &self.tx, hwnd, dev: &self.dev };
        f(self.panels[self.active].as_mut(), &mut ctx)
    }

    /// The dock's battery or clock was clicked: the notch's tab for it (Quick
    /// Controls, Calendar), or Windows' own flyout (Win and `key`) when the
    /// notch can't show it.
    fn open_from_dock(&mut self, id: PanelId, key: u16) {
        let tab = self.panels.iter().position(|p| p.id() == id);
        let can = tab.is_some() && !self.paused && self.presence != Presence::Hidden;
        let open = self.size == SizeClass::Expanded;
        match (dock_opens(can), tab) {
            // A second click closes it, like Windows' own flyouts.
            (DockOpens::Notch, Some(idx)) if open && self.active == idx => self.collapse(),
            (DockOpens::Notch, Some(_)) if open => self.select_tab(id),
            (DockOpens::Notch, Some(idx)) => {
                // Collapsed: open straight onto the tab (expand opens it).
                self.active = idx;
                save_last_tab(&last_tab_path(), id);
                self.expand();
                if self.size == SizeClass::Expanded {
                    self.held_until = Some(unsafe { GetTickCount64() } + DOCK_HOLD_MS);
                }
            }
            _ => crate::controls::system::send_keys(&[VK_LWIN.0, key]),
        }
    }

    /// Current cursor position in island-local DIPs, for the opening hover guard.
    fn cursor_dip(&self) -> Option<(f32, f32)> {
        let mut pt = POINT::default();
        unsafe { GetCursorPos(&mut pt) }.ok()?;
        let s = self.monitor.scale;
        Some(((pt.x - self.target_rect.left) as f32 / s, (pt.y - self.target_rect.top) as f32 / s))
    }

    /// Wheel steps towards the next tab (`delta` > 0) or the one before.
    fn turn_tabs(&mut self, delta: i32) {
        let step = self.tab_wheel.turn(delta);
        let to = step_tab(self.active, self.panels.len(), step);
        if to != self.active {
            self.select_tab(self.panels[to].id());
        }
    }

    /// Shows the name of the tab pointed at under it, for a moment.
    fn name_tab(&mut self, id: Option<PanelId>) {
        if self.named_tab == id {
            return;
        }
        self.named_tab = id;
        let tab = id.and_then(|id| self.hits.iter().find(|h| h.action == Action::SelectTab(id)).map(|h| (id, h.rect)));
        let (theme, s, w) = (self.cfg.current.active_theme().clone(), self.monitor.scale, self.size_dip(SizeClass::Expanded).0);
        let (dev, text) = (&self.dev, &self.text);
        let tip = tab.map(|(id, r)| {
            // At a whole pixel, or its letters blur.
            let left = ((r.x + r.w / 2.0 - TIP_ROOM / 2.0) * s).round() / s;
            let place = RectF { x: left * s, y: (TIP_Y * s).round(), w: (TIP_ROOM * s).ceil(), h: (TIP_H * s).ceil() };
            (place, move |to: &_| draw_on(to, &dev.dwrite, text, &theme, s, |p| draw_tip(p, r, left, w, id.title())))
        });
        if let Err(e) = self.visual.set_tip(dev, tip, crate::ui::hover::animations_on()) {
            log::debug(&format!("the name of a tab failed: {e}"));
        }
    }

    /// Cancels any pending hover-to-switch tab timer so clicks, drags, or
    /// manual tab switches are never overridden by a stale hover event.
    fn cancel_hover_tab(&mut self) {
        if self.hover_tab.take().is_some() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd()), TIMER_HOVER_TAB);
            }
        }
    }

    fn tabs_with_news(&self) -> Vec<PanelId> {
        self.panels.iter().filter(|p| p.has_news()).map(|p| p.id()).collect()
    }

    /// A tab that begins or stops filling the island has another scroll place.
    fn after_fill(&mut self, was_full: bool) {
        if self.panels[self.active].full_island() != was_full {
            self.glide = Default::default();
            self.glide_drawn = 0.0;
        }
    }

    fn select_tab(&mut self, id: PanelId) {
        self.cancel_hover_tab();
        let Some(idx) = self.panels.iter().position(|p| p.id() == id) else { return };
        if idx == self.active {
            return;
        }
        let old = self.active;
        let dir = if idx > old { 1.0 } else { -1.0 };
        self.with_active(|p, ctx| p.on_close(ctx));
        self.glide = Default::default();
        self.glide_drawn = 0.0;
        self.scroll_hover_suppressed = false;
        self.scroll_anchor_pt = None;
        let dragging_tab = matches!(self.tab_drag, Some((_, _, true)));
        let animate = !dragging_tab && crate::ui::hover::animations_on();
        if animate {
            self.tab_slide.start(old, idx, std::time::Instant::now(), self.visual.pace());
            // Reuse the running Frames thread instead of tearing it down on every switch.
            self.start_glide();
        } else {
            self.tab_slide = TabSlide::default();
            if self.panels[idx].tick_ms() != Some(8) {
                self.stop_glide();
            }
        }
        self.active = idx;
        if !dragging_tab {
            save_last_tab(&last_tab_path(), id);
        }
        if self.size == SizeClass::Expanded && id == PanelId::Music {
            self.visited_music_while_open = true;
        }
        self.with_active(|p, ctx| p.on_open(ctx));
        // A tab that fills the island isn't on the page layer: nothing to leave.
        if animate && !self.panels[old].full_island() && let Err(e) = self.visual.turn_panel(&self.dev) {
            log::debug(&format!("turning the page failed: {e}"));
        }
        // Always behind the tabs, so the others keep their places.
        self.drop_guide();
        self.redraw();
        if let Err(e) = self.visual.animate_panel_enter(dir, self.monitor.scale, animate) {
            log::debug(&format!("panel enter animation failed: {e}"));
        }
    }

    /// Moves the pressed tab to the place under the pointer.
    fn drag_tab(&mut self, x: f32) {
        let Some((id, start, moved)) = self.tab_drag else { return };
        // A shaky click is still a click.
        if !moved && (x - start).abs() < 6.0 {
            return;
        }
        self.cancel_hover_tab();
        self.tab_drag = Some((id, start, true));
        self.tab_slide = TabSlide::default();
        let _ = self.visual.reset_panel_motion();
        // The dragged tab is the open one, so the island comes back to it.
        if !moved {
            self.select_tab(id);
        }
        let under = self.hits.iter().find_map(|h| match h.action {
            Action::SelectTab(t) if x >= h.rect.x && x < h.rect.x + h.rect.w => Some(t),
            _ => None,
        });
        let at = |t| self.panels.iter().position(|p| p.id() == t);
        let (Some(from), Some(to)) = (at(id), under.and_then(at)) else { return };
        if from == to {
            return;
        }
        let active = self.panels[self.active].id();
        let panel = self.panels.remove(from);
        self.panels.insert(to, panel);
        self.active = self.panels.iter().position(|p| p.id() == active).unwrap_or(0);
        self.redraw();
    }

    /// Lets go of a tab and saves the new order; whether it had been dragged.
    fn end_tab_drag(&mut self) -> bool {
        let Some((_, _, moved)) = self.tab_drag.take() else { return false };
        if moved {
            let shown: Vec<PanelId> = self.panels.iter().map(|p| p.id()).collect();
            let list = crate::panels::reordered(&self.cfg.current.panels, &shown);
            let toml = crate::settings::edit::toml_array(&list);
            let version = config::PANELS_VERSION.to_string();
            match crate::settings::edit::save_keys("", &[("panels", &toml), ("panels_version", &version)]) {
                Ok(_) => {
                    self.cfg.current.panels = list;
                    crate::settings::window::reread();
                }
                Err(e) => log::debug(&e),
            }
        }
        moved
    }

    /// A mouse message's point, from the island's top-left (pixels).
    fn island_px(&self, lparam: LPARAM) -> (i32, i32) {
        let (ox, oy) = self.island_origin();
        ((lparam.0 & 0xFFFF) as i16 as i32 - ox, ((lparam.0 >> 16) & 0xFFFF) as i16 as i32 - oy)
    }

    fn dip_from_lparam(&self, lparam: LPARAM) -> (f32, f32) {
        let (x, y) = self.island_px(lparam);
        (x as f32 / self.monitor.scale, y as f32 / self.monitor.scale)
    }

    fn drag_to(&mut self, x: f32, done: bool) {
        let Some((r, base)) = &self.dragging else { return };
        let f = ((x - r.x) / r.w).clamp(0.0, 1.0);
        let a = drag_action(base, f, done);
        let moves = matches!(a, Action::SeekPreview(_));
        if !moves {
            return self.panel_action(&a);
        }
        // The thumb goes along with the display's frames while they run; the
        // mouse can report ten times as often.
        if self.with_active(|p, ctx| p.on_action(&a, ctx)) && self.frames.is_none() {
            self.redraw_panel();
        }
    }

    fn panel_action(&mut self, a: &Action) {
        let was_full = self.panels[self.active].full_island();
        if self.with_active(|p, ctx| p.on_action(a, ctx)) {
            self.after_fill(was_full);
            self.redraw();
        }
        self.glide_request();
    }

    /// A click or fallback wheel that scrolls glides there.
    fn glide_request(&mut self) {
        use crate::ui::glide::Request;
        match self.panels[self.active].glide_request() {
            Some(Request::By(by)) => {
                let Some(info) = self.scroll else { return };
                if !self.glide.moving() {
                    self.glide.jump(info.offset);
                }
                self.glide.shift(by, info.max());
                if self.glide.moving() {
                    self.maybe_suppress_scroll_hover();
                    self.start_glide();
                }
            }
            Some(Request::To(to)) => {
                let Some(info) = self.scroll else { return };
                if !self.glide.moving() {
                    self.glide.jump(info.offset);
                }
                self.glide.go_to(to, info.max());
                if self.glide.moving() {
                    self.maybe_suppress_scroll_hover();
                    self.start_glide();
                }
            }
            Some(Request::Wheel(delta)) => {
                let Some(info) = self.scroll else { return };
                if !self.glide.moving() {
                    self.glide.jump(info.offset);
                }
                self.glide.wheel(delta, info.step * crate::ui::glide::BOOST, info.max());
                if self.glide.moving() {
                    self.maybe_suppress_scroll_hover();
                    self.start_glide();
                }
            }
            Some(Request::WheelPage(delta)) => {
                let Some(info) = self.scroll else { return };
                if !self.glide.moving() {
                    self.glide.jump(info.offset);
                }
                self.glide.wheel_pages(delta, info.step, info.max(), crate::ui::glide::now_ms());
                if self.glide.moving() {
                    self.maybe_suppress_scroll_hover();
                    self.start_glide();
                }
            }
            Some(Request::Stop) => self.glide = Default::default(),
            None => {}
        }
    }

    fn on_click(&mut self, x_px: i32, y_px: i32) {
        let s = self.monitor.scale;
        let Some(hit) = hit_test(&self.hits, x_px as f32 / s, y_px as f32 / s).cloned() else { return };
        let redraw = match &hit.action {
            Action::SelectTab(id) => {
                self.select_tab(*id);
                // Clicked to search: type at once.
                *id == PanelId::Search && self.with_active(|p, ctx| p.on_action(&Action::Search(SearchAction::Focus), ctx))
            }
            Action::Update => {
                self.install_update();
                false
            }
            #[allow(unreachable_patterns)]
            a => {
                let was_full = self.panels[self.active].full_island();
                let redraw = self.with_active(|p, ctx| p.on_action(a, ctx));
                self.after_fill(was_full);
                redraw
            }
        };
        if redraw {
            self.redraw();
        }
        self.glide_request();
    }

    pub fn on_event(&mut self, e: AppEvent) {
        taskbar::on_event(&e);
        // The Quick Controls tab shows these too.
        if matches!(e, AppEvent::Volume { .. } | AppEvent::MicMuted(_) | AppEvent::Brightness(_)) {
            self.route_to_panels(&e);
        }
        match e {
            AppEvent::ConfigChanged => self.reload_config(),
            AppEvent::WorkArea => {
                self.follow_work_area();
                unsafe {
                    SetTimer(Some(self.hwnd()), TIMER_AREA, AREA_AGAIN_MS, None);
                }
            }
            AppEvent::Run(cmd) => self.run_tray(cmd),
            AppEvent::OpenControls => self.open_from_dock(PanelId::Controls, u16::from(b'A')),
            AppEvent::OpenCalendar => self.open_from_dock(PanelId::Calendar, u16::from(b'N')),
            AppEvent::CloseIsland => self.collapse(),
            AppEvent::Tool(n) => {
                self.on_tool(&n);
                self.route_to_panels(&AppEvent::Tool(n));
            }
            AppEvent::Notif(MessageNews::Told { id, ok: true }) => {
                self.route_to_panels(&e);
                if self.popups.said(id, Self::now_ms()) && self.size.is_popup() {
                    self.press_moves();
                }
            }
            AppEvent::Notif(MessageNews::Told { id, ok: false } | MessageNews::Elsewhere { id }) => {
                self.popups.end_message(id, Self::now_ms());
                self.route_to_panels(&e);
                if self.size.is_popup() {
                    self.show_current_popup();
                }
            }
            AppEvent::Notif(MessageNews::Looks { id, ref face, answers, ref buttons, .. }) => {
                let who = crate::notifications::detail::ready(face, &self.dev);
                let asks: Vec<String> = buttons.iter().map(|b| b.label.clone()).collect();
                self.waiting.iter_mut().for_each(|k| _ = k.dress(id, &who, answers, &asks));
                if self.popups.dress(id, &who, answers, &asks) && self.size.is_popup() {
                    // The same message, better known: it doesn't come in anew,
                    // but it may need more room.
                    self.popup_shown = self.popups.current(Self::now_ms()).cloned();
                    if self.popup_shown.as_ref().is_some_and(|k| k.size() != self.size) {
                        self.show_current_popup();
                    } else {
                        self.redraw();
                    }
                }
                self.route_to_panels(&e);
            }
            AppEvent::Shelf(n) => {
                self.on_shelf(&n);
                self.route_to_panels(&AppEvent::Shelf(n));
            }
            AppEvent::Screenshot { whole } => {
                self.collapse();
                self.shot_whole = whole;
                unsafe {
                    SetTimer(Some(self.hwnd()), TIMER_SHOT, SHOT_WAIT_MS, None);
                }
            }
            AppEvent::Preview(n) => {
                if let Some(p) = &mut self.preview {
                    p.on_news(n, &self.dev, self.cfg.current.active_theme());
                }
            }
            AppEvent::WallpaperColours => self.on_wallpaper_colours(),
            AppEvent::AppIcon { aumid, size, pixels } => {
                crate::ui::app_icons::add(&self.dev, aumid, size, &pixels);
                self.redraw();
            }
            AppEvent::Update(s) => self.on_update(s),
            AppEvent::Identity(ref how) => {
                self.on_identity(how);
                self.route_to_panels(&e);
            }
            AppEvent::ShowRequested => self.set_paused(false),
            AppEvent::ConfigError(e) => {
                log::debug(&format!("config.toml: {e}"));
                self.push_popup(PopupKind::Error(e.to_string()));
            }
            AppEvent::AudioDeviceChanged => {
                if let Some(a) = &mut self.audio {
                    a.rebind();
                }
            }
            AppEvent::Volume { level, muted } if self.cfg.current.popups.volume => {
                self.push_popup(PopupKind::Volume { level, muted });
            }
            AppEvent::MicMuted(m) if self.cfg.current.popups.mic => self.push_popup(PopupKind::Mic(m)),
            AppEvent::CapsLock(on) if self.cfg.current.popups.caps_lock => self.push_popup(PopupKind::Caps(on)),
            AppEvent::Brightness(b) if self.cfg.current.popups.brightness => {
                self.push_popup(PopupKind::Brightness(b));
            }
            AppEvent::BluetoothConnected { name, battery } if self.cfg.current.popups.bluetooth => {
                self.push_popup(PopupKind::Bluetooth { name, battery });
            }
            AppEvent::BluetoothDisconnected { name } if self.cfg.current.popups.bluetooth_gone => {
                self.push_popup(PopupKind::BluetoothGone { name });
            }
            AppEvent::WifiChanged { name, connected } if self.cfg.current.popups.wifi => {
                self.push_popup(PopupKind::Wifi { name, connected });
            }
            AppEvent::WindowCall(call) => {
                let popup::calls::WindowCall { id, who, video, face } = *call;
                let answer = if video { Does::AnswerVideo } else { Does::Answer };
                self.push_popup(PopupKind::Call {
                    id,
                    app: popup::calls::APP.into(),
                    who,
                    aumid: popup::calls::APP_ID.into(),
                    face: crate::notifications::detail::ready(&face, &self.dev),
                    buttons: vec![(0, answer), (1, Does::Decline)],
                });
            }
            AppEvent::CallNotTaken(id) => {
                // Not hung up after all: it goes on.
                if let Some(t) = self.hung_up.take_if(|t| t.id == id && popup::calls::talks(id)) {
                    self.set_talk(Some(t));
                }
                // It still rings, in its own window.
                if self.talk.as_ref().is_some_and(|t| t.id == id && !popup::calls::talks(id)) {
                    self.set_talk(None);
                }
                // Said now, not when the pointer has left.
                self.show_talk_card(false);
                self.push_popup(PopupKind::not_taken(popup::calls::APP));
            }
            AppEvent::TalkBegan(t) => {
                let popup::calls::Talk { id, who, face, secs } = *t;
                let muted = self.talk.as_ref().is_some_and(|t| t.id == id && t.muted);
                let since = Self::now_ms().saturating_sub(secs * 1000);
                let face = crate::notifications::detail::ready(&face, &self.dev);
                self.set_talk(Some(Talking { id, who, face, since, muted, voice: 0.0 }));
            }
            AppEvent::TalkOver(id) => {
                self.hung_up = None;
                if self.talk.as_ref().is_some_and(|t| t.id == id) {
                    self.set_talk(None);
                }
            }
            AppEvent::TalkMuted(id, muted) => {
                if let Some(t) = self.talk.as_mut().filter(|t| t.id == id) {
                    if std::mem::replace(&mut t.muted, muted) == muted {
                        return;
                    }
                    if self.popup_shown.as_ref().is_some_and(PopupKind::is_talk) {
                        self.show_talk_card(true);
                    } else {
                        self.redraw();
                    }
                }
            }
            AppEvent::Voice(level) => {
                let Some(t) = &mut self.talk else { return };
                t.voice = level.max(t.voice * 0.82);
                let heights = popup::calls::dance(t.voice, (Self::now_ms() % 3_600_000) as f32 / 1000.0);
                let _ = self.visual.set_voice(heights, VOICE_STEP_MS);
            }
            AppEvent::Beat(beat) => {
                if self.hearing.is_none() || self.talk.is_some() {
                    return;
                }
                if self.size == SizeClass::Expanded {
                    // Only noted there: that tab is drawn with every frame anyway.
                    let ctx = &mut Ctx { cfg: &self.cfg.current, tx: &self.tx, hwnd: self.face, dev: &self.dev };
                    self.panels[self.active].on_event(&e, ctx);
                } else {
                    let _ = self.visual.set_voice(beat.map(|b| BAR_REST + (1.0 - BAR_REST) * b), BEAT_STEP_MS);
                }
            }
            AppEvent::Deaf(ref player) => {
                self.deaf = Some(player.clone());
                self.route_to_panels(&e);
                self.update_bars();
            }
            AppEvent::Guide(kind) => self.show_guide(kind),
            AppEvent::CallOver(id) => {
                self.waiting.retain(|k| !k.is_call_of(id));
                self.popups.end_call(id, Self::now_ms());
                if self.size.is_popup() {
                    self.show_current_popup();
                }
            }
            AppEvent::Media(_)
            | AppEvent::Lyrics { .. }
            | AppEvent::Captions(_)
            | AppEvent::Said(_)
            | AppEvent::Weather { .. }
            | AppEvent::TimerEnded(_)
            | AppEvent::ReminderDue
            | AppEvent::RemindersLoaded(_)
            | AppEvent::CalendarsChanged
            | AppEvent::EventSoon { .. }
            | AppEvent::Wallpaper(_)
            | AppEvent::DailyWallpaper
            | AppEvent::Search(_)
            | AppEvent::TaskSample(_)
            | AppEvent::ScreenTimeLoaded
            | AppEvent::ClipboardChanged
            | AppEvent::ClipboardLoaded(_)
            | AppEvent::Notif(_)
            | AppEvent::CalledYou(_)
            | AppEvent::WifiStep { .. }
            | AppEvent::WifiJoined { .. }
            | AppEvent::Controls(_) => self.route_to_panels(&e),
            AppEvent::NotificationAccess(ok) => {
                self.reads_notifications = ok;
                self.sync_banners();
                self.route_to_panels(&e);
            }
            AppEvent::Notifications(_) | AppEvent::BannerCame => {
                popup::banners::sweep();
                self.route_to_panels(&e);
            }
            AppEvent::Volume { .. }
            | AppEvent::MicMuted(_)
            | AppEvent::CapsLock(_)
            | AppEvent::Brightness(_)
            | AppEvent::BluetoothConnected { .. }
            | AppEvent::BluetoothDisconnected { .. }
            | AppEvent::WifiChanged { .. }
            | AppEvent::TogglePin(_)
            | AppEvent::TrayChanged => {}
        }
    }

    /// Re-reads config.toml; on a parse error the last good config stays.
    fn reload_config(&mut self) {
        let text = read_config_text();
        if text == self.config_text {
            return;
        }
        self.config_text = text;
        let had_music_title = self.cfg.current.island.music_title;
        if let Err(e) = self.cfg.reload(&self.config_text) {
            self.on_event(AppEvent::ConfigError(e));
            return;
        }
        if !had_music_title && self.cfg.current.island.music_title {
            self.trigger_title_preview();
        } else if had_music_title && !self.cfg.current.island.music_title {
            self.sync_title_preview();
        }
        self.apply_config();
        self.apply_autostart();
        self.look_at_wallpaper(false);
    }

    /// The desktop's picture has other colours: the config means them now.
    fn on_wallpaper_colours(&mut self) {
        if self.cfg.reload(&self.config_text).is_ok() && self.cfg.current.theme == config::WALLPAPER_THEME {
            self.apply_config();
        }
        crate::settings::window::reread();
    }

    /// Windows' accent colour may have changed: the themes that follow it get
    /// the new one, with no restart.
    fn follow_windows_accent(&mut self) {
        if !self.cfg.current.general.windows_accent || !config::accent::set(config::accent::read()) {
            return;
        }
        if self.cfg.reload(&self.config_text).is_ok() {
            self.apply_config();
            self.redraw();
        }
        crate::settings::window::reread();
    }

    /// Looks whether the island's colours still are the desktop's.
    fn look_at_wallpaper(&self, changed: bool) {
        if self.cfg.current.theme == config::WALLPAPER_THEME {
            crate::wallpaper::colours::look(changed, self.tx.clone());
        }
    }

    fn apply_autostart(&self) {
        let on = self.cfg.current.general.start_with_windows;
        // Task Scheduler takes its time to answer.
        crate::net::spawn("autostart", move || {
            if let Err(e) = crate::autostart::apply(on) {
                log::debug(&format!("start with windows failed: {e}"));
            }
        });
    }

    /// The island's theme, its tint leaning towards the music's colour
    /// while it plays (with that option on).
    fn island_theme(&self) -> crate::config::Theme {
        let theme = self.cfg.current.active_theme().clone();
        let theme = match self.tinted {
            Some(c) => crate::config::Theme { tint: crate::render::music_tint(theme.tint, c), ..theme },
            None => theme,
        };
        if self.solid_now { solid_of(theme) } else { theme }
    }

    fn set_island_theme(&mut self) {
        if let Err(e) = self.visual.set_theme(&self.island_theme()) {
            log::debug(&format!("theme failed: {e}"));
        }
    }

    /// Tints the island with the playing music's colour, or stops.
    fn follow_music_colour(&mut self, live: Option<crate::config::Rgba>) {
        let want = music_colour(live, self.cfg.current.music.tint, self.size);
        let solid = solid_closed(self.cfg.current.island.solid, self.size);
        if want != self.tinted || solid != self.solid_now {
            self.tinted = want;
            self.solid_now = solid;
            self.set_island_theme();
        }
    }

    fn apply_config(&mut self) {
        // Settings may have switched it already; the words are drawn again below.
        if crate::i18n::apply(&self.cfg.current.general.language) {
            // Changed in the file: an open Settings window follows too.
            crate::settings::window::reread();
        }
        self.set_island_theme();
        crate::calendar::feeds::set_notes(self.cfg.current.calendar.notes);
        crate::music::session::set_player(&self.cfg.current.music.player);
        self.tray.set_visible(tray_visible(&self.cfg.current));
        let cfg = &self.cfg.current;
        self.taskbar_synced = true;
        taskbar::sync(cfg, &self.dev, &self.tx);
        let mut new_order = panel_ids(cfg);
        let old_order: Vec<PanelId> = self.panels.iter().map(|p| p.id()).collect();
        // It stays while something is changed in Settings.
        new_order.extend(old_order.contains(&PanelId::Guide).then_some(PanelId::Guide));
        if new_order != old_order {
            self.tab_slide = TabSlide::default();
            let active_id = old_order.get(self.active).copied();
            let old = std::mem::take(&mut self.panels);
            self.panels = arrange_panels(&new_order, old, &self.tx, &self.cfg.current);
            self.active = active_id.and_then(|id| self.panels.iter().position(|p| p.id() == id)).unwrap_or(0);
        }
        self.update_foreground_watch();
        self.tell_tabs();
        self.presence = self.compute_presence();
        if self.size != SizeClass::Expanded {
            self.size = self.rest_size();
        }
        self.refresh_monitor();
        self.apply_visibility();
        self.update_sources();
        self.redraw();
    }

    fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        self.sync_banners();
        taskbar::set_paused(paused);
        if paused {
            self.collapse();
            self.cancel_reveal();
            self.arm_title_marquee(None);
            let _ = self.visual.set_bars_fading(None, false);
        }
        self.apply_visibility();
        if !paused {
            self.activate_pending_title_preview(false);
        }
        self.refresh_rest();
        if !paused {
            self.update_bars();
        }
    }

    /// Shows/hides the window for pause and fullscreen, and runs the poll only
    /// while the island is visible.
    fn apply_visibility(&mut self) {
        let show = !self.paused && self.presence != Presence::Hidden;
        self.update_volume_keys();
        let _ = self.visual.set_visible(show);
        unsafe {
            let _ = ShowWindow(self.face, if show && self.moves != Moves::None { SW_SHOWNOACTIVATE } else { SW_HIDE });
        }
        let follow = self.cfg.current.general.follow == FollowMode::Follow;
        self.set_polling(polls(show, self.paused, self.presence, follow, self.monitor_count));
        for p in self.panels.iter_mut() {
            p.on_visibility(show);
        }
    }

    fn set_polling(&mut self, on: bool) {
        if on == self.polling {
            return;
        }
        self.polling = on;
        self.poll_fast = false;
        unsafe {
            if on {
                SetTimer(Some(self.hwnd()), TIMER_POLL, POLL_MS, None);
            } else {
                let _ = KillTimer(Some(self.hwnd()), TIMER_POLL);
            }
        }
    }

    /// Switches cursor polling between 25 ms (only while approaching or resting
    /// on the closed island hot zone) and the normal 100 ms idle cadence.
    fn set_poll_fast(&mut self, fast: bool) {
        if !self.polling || fast == self.poll_fast {
            return;
        }
        self.poll_fast = fast;
        unsafe {
            SetTimer(Some(self.hwnd()), TIMER_POLL, if fast { POLL_FAST_MS } else { POLL_MS }, None);
        }
    }

    fn refresh_monitor(&mut self) {
        let mons = monitors::enumerate();
        self.monitor_count = mons.len();
        if let Some(m) = choose_monitor_from(&self.cfg.current, &mons) {
            self.monitor = m;
        }
        if let Err(e) = self.resize_content().and_then(|_| self.place(self.size, false)) {
            log::debug(&format!("place failed: {e}"));
        }
        self.redraw();
    }

    /// Dragged files go to the tabs there are.
    fn tell_tabs(&self) {
        let has = |id| self.panels.iter().any(|p| p.id() == id);
        crate::shelf::drop::set_tabs(has(PanelId::Shelf), has(PanelId::Tools));
    }

    /// Foreground hooks run only when something depends on them.
    fn update_foreground_watch(&self) {
        let i = &self.cfg.current.island;
        if i.hide_in_fullscreen || i.dodge != Dodge::Off || taskbar::enabled() {
            foreground::start(self.hwnd());
        } else {
            foreground::stop();
        }
    }

    fn compute_presence(&self) -> Presence {
        let cfg = &self.cfg.current.island;
        let screen = self.monitor.rect;
        let (fullscreen, maximized) = foreground::screen_state(&foreground::app_windows(screen), screen);
        presence(fullscreen, maximized, cfg)
    }

    fn on_foreground(&mut self) {
        let new = self.compute_presence();
        if new == self.presence {
            return;
        }
        let was_hidden = self.presence == Presence::Hidden;
        self.presence = new;
        if new == Presence::Hidden {
            self.leave_ringing_to_its_window();
            self.collapse();
            // Do not let a shrink reveal timer or equaliser loop run while hidden.
            self.cancel_reveal();
            self.arm_title_marquee(None);
            self.set_poll_fast(false);
            let _ = self.visual.set_bars_fading(None, false);
        } else if self.size != SizeClass::Expanded {
            // Coming back from fullscreen or a maximised window: promote any
            // deferred title preview before sizing the closed island.
            self.activate_pending_title_preview(false);
            self.transition_rest(self.rest_size(), !was_hidden);
        }
        self.apply_visibility();
    }

    fn point_at_answer(&mut self, n: Option<usize>) {
        let new = match &self.popup_shown {
            Some(PopupKind::Notification { id, .. }) => self.popups.point(*id, n),
            Some(PopupKind::Reminder { .. }) => self.popups.point_reminder(n),
            _ => false,
        };
        if new {
            self.same_popup();
        }
    }

    /// The popup showing looks different now, and isn't another one.
    fn same_popup(&mut self) {
        self.popup_shown = self.popups.current(Self::now_ms()).cloned();
        self.redraw();
        if let Some(until) = self.popups.deadline() {
            unsafe {
                SetTimer(Some(self.hwnd()), TIMER_POPUP, until.saturating_sub(Self::now_ms()).max(1) as u32, None);
            }
        }
    }

    /// A button of a question was clicked, or its answer has arrived.
    fn press_moves(&mut self) {
        self.same_popup();
        unsafe {
            SetTimer(Some(self.hwnd()), TIMER_PRESS, PRESS_STEP_MS, None);
        }
    }

    /// Opens the island at the message that popped up, which ends the popup.
    fn open_message(&mut self, how: NotifAction) {
        if self.show_tab(PanelId::Notifications) {
            self.panel_action(&Action::Notif(how));
        }
    }

    /// Cursor poll: hover dwell opens the island; follows the cursor across
    /// monitors while closed; collapses if the cursor left without a leave event.
    fn on_poll(&mut self) {
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_err() {
            return;
        }
        // Opened, hidden or on another tab: the bars may be gone, or there.
        let heard = self.hearing.is_some();
        self.sync_hearing();
        if self.hearing.is_some() != heard && matches!(self.size, SizeClass::Collapsed | SizeClass::Music) {
            self.update_bars();
        }
        if self.presence == Presence::Hidden {
            self.set_poll_fast(false);
            // Hidden for a fullscreen app: only follow the cursor to a screen without one.
            self.follow_cursor();
            return;
        }
        if self.dragging.is_some() || self.bar_drag.is_some() || self.tab_drag.is_some() || self.pressed_in || self.picker.is_some() {
            self.set_poll_fast(false);
            return;
        }
        let inside = self.hot_zone().contains(pt.x, pt.y);
        let now = unsafe { GetTickCount64() };
        let delay = self.cfg.current.island.hover_delay_ms;
        if self.size == SizeClass::Expanded {
            self.set_poll_fast(false);
            self.dwell.update(inside, now, delay);
            if inside {
                self.held_until = None;
            }
            if !inside && !self.collapse_pending && !held_open(self.held_until, now) && !self.panels[self.active].holds_open() {
                self.schedule_collapse();
            }
            return;
        }
        self.set_poll_fast(inside || self.near_hot_zone(pt.x, pt.y));
        // The pointer on its way to answer a call doesn't open the island: the
        // click would land on a tab that has come under it. A message opens in
        // full, and a click meant for the small one is taken as that (`peeked_at`).
        let to_click = self.size.is_popup() && self.popup_shown.as_ref().is_some_and(PopupKind::takes_clicks);
        if self.size.is_popup() && self.popup_shown.as_ref().is_some_and(PopupKind::is_talk) {
            if inside {
                self.talk_left = None;
            } else if now.saturating_sub(*self.talk_left.get_or_insert(now)) > TALK_LEFT_MS {
                self.show_talk_card(false);
            }
        }
        let message = match &self.popup_shown {
            // A question has buttons to go to, as a call has.
            Some(PopupKind::Notification { id, buttons, .. }) if self.size.is_popup() && buttons.is_empty() => Some(*id),
            _ => None,
        };
        if (!to_click || message.is_some()) && self.dwell.update(inside, now, delay) {
            self.set_poll_fast(false);
            if let Some(id) = message {
                self.open_message(NotifAction::Peek(id));
                if self.size == SizeClass::Expanded {
                    self.peeked_at = Some((now, id));
                }
                return;
            }
            if self.talk.is_some() {
                // Its buttons first; a click beside them opens the island.
                self.show_talk_card(true);
                return;
            }
            self.expand();
            return;
        }
        if !self.waiting.is_empty() {
            self.show_waiting();
        }
        if !self.size.is_popup()
            && let Some(kind) = self.guide_due.take()
        {
            self.show_guide(kind);
            return;
        }
        if !inside {
            self.follow_cursor();
        }
    }

    /// Moves the island to the cursor's monitor when it follows the cursor.
    fn follow_cursor(&mut self) {
        let follow = self.cfg.current.general.follow == FollowMode::Follow;
        if follow && self.monitor_count > 1 {
            if let Some(m) = monitors::cursor_monitor() {
                if m.id != self.monitor.id {
                    self.refresh_monitor();
                    self.on_foreground();
                }
            }
        }
    }

    fn schedule_collapse(&mut self) {
        self.collapse_pending = true;
        let delay = self.cfg.current.island.collapse_delay_ms;
        unsafe {
            SetTimer(Some(self.hwnd()), TIMER_COLLAPSE, delay, None);
        }
    }

    fn open_settings(&self) {
        crate::settings::window::open(&self.dev);
        // For the card of the theme made from it.
        crate::wallpaper::colours::look(false, self.tx.clone());
    }

    fn run_tray(&mut self, cmd: TrayCommand) {
        match cmd {
            TrayCommand::OpenSettings => self.open_settings(),
            TrayCommand::TogglePause => self.set_paused(!self.paused),
            TrayCommand::Restart => {
                request_restart();
                self.quit();
            }
            TrayCommand::Quit => self.quit(),
            TrayCommand::Update => self.install_update(),
            TrayCommand::ShowWindowsTaskbar => match crate::settings::edit::save_key("taskbar", "enabled", "false") {
                // Act at once; the config watcher's reload then finds nothing to change.
                Ok(cfg) => taskbar::sync(&cfg, &self.dev, &self.tx),
                Err(e) => {
                    log::debug(&format!("taskbar off failed: {e}"));
                    self.push_popup(PopupKind::Error(e));
                }
            },
        }
    }

    /// The setup takes over, and starts the new version.
    fn install_update(&mut self) {
        match update::install() {
            Ok(()) => self.quit(),
            Err(e) => self.push_popup(PopupKind::Error(e)),
        }
    }

    fn on_update(&mut self, s: Status) {
        let version = match &s {
            Status::Ready(o) => o.version.clone(),
            _ => String::new(),
        };
        if update::note(s) {
            self.note(GLYPH_UPDATE, tr("Update ready"), &trf("{}: open the island and click Update", &[&version]));
        }
        crate::settings::window::refresh();
        self.redraw();
    }

    /// Notifications were set up, or not.
    fn on_identity(&mut self, how: &Outcome) {
        match how {
            // It counts from the next start on.
            Outcome::Done => self.run_tray(TrayCommand::Restart),
            Outcome::Declined => self.note(GLYPH_BELL_OFF, tr("Not set up"), tr("Permission wasn't given")),
            Outcome::Failed(e) => self.push_popup(PopupKind::Error(trf("Notifications couldn't be set up: {}", &[e]))),
        }
    }

    /// Not at once: destroying the window frees what is running here.
    fn quit(&self) {
        popup::calls::let_go();
        unsafe {
            let _ = PostMessageW(Some(self.hwnd()), WM_APP_QUIT, WPARAM(0), LPARAM(0));
        }
    }

    /// The tray icon's menu, at the cursor.
    fn show_app_menu(&mut self) {
        if let Some(cmd) = self.tray.show_menu(self.face, self.paused, taskbar::enabled(), matches!(update::status(), Status::Ready(_)), crate::window::tray::wants_dark_menu(self.cfg.current.active_theme())) {
            self.run_tray(cmd);
        }
    }

    fn track_leave(&mut self) {
        if self.tracking_leave {
            return;
        }
        let mut tme = TRACKMOUSEEVENT {
            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: self.face,
            dwHoverTime: 0,
        };
        self.tracking_leave = unsafe { TrackMouseEvent(&mut tme).is_ok() };
    }

    /// The area that counts as "on the island" right now.
    fn hot_zone(&self) -> RectI {
        if self.size == SizeClass::Expanded {
            hover_zone(self.target_rect, self.area.top)
        } else {
            let px = |d: f32| (d * self.monitor.scale).round() as i32;
            catch_zone(self.target_rect, self.area.top, self.monitor.rect.top, px(BAR_CLEAR_DIP), px(BAR_CATCH_DIP))
        }
    }

    /// Small approach band around the closed hot zone used to switch cursor
    /// polling from 100 ms to 25 ms just before hover dwell begins.
    fn near_hot_zone(&self, x: i32, y: i32) -> bool {
        if self.size == SizeClass::Expanded || self.presence == Presence::Hidden {
            return false;
        }
        let pad = (POLL_NEAR_DIP * self.monitor.scale).round() as i32;
        let hz = self.hot_zone();
        let near = RectI {
            left: hz.left - pad,
            top: (hz.top - pad).max(self.monitor.rect.top),
            right: hz.right + pad,
            bottom: hz.bottom + pad,
        };
        near.contains(x, y)
    }

    fn cursor_inside(&self) -> bool {
        let mut pt = POINT::default();
        unsafe { GetCursorPos(&mut pt).is_ok() && self.hot_zone().contains(pt.x, pt.y) }
    }

    /// Returns `Some` when the message was fully handled.
    /// Makes the field show `want` where the composition was: Backspace
    /// over the part that changed, then the rest typed, as keys would.
    fn ime_retype(&mut self, want: &str) {
        let (back, add) = ime_steps(&self.ime_typed, want);
        let mut changed = false;
        for _ in 0..back {
            changed |= self.with_active(|p, ctx| p.on_key(VK_BACK, ctx));
            changed |= self.with_active(|p, ctx| p.on_char('\u{8}', ctx));
        }
        for c in add.chars() {
            changed |= self.with_active(|p, ctx| p.on_char(c, ctx));
        }
        self.ime_typed = want.to_string();
        if changed {
            self.redraw();
        }
    }

    pub fn handle_message(&mut self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_APP_EVENT => {
                while let Ok(e) = self.rx.try_recv() {
                    self.on_event(e);
                }
                Some(LRESULT(0))
            }
            WM_SETTINGCHANGE => {
                crate::ui::hover::refresh_animations();
                // Transparency effects switched on/off: glass or dense tint.
                self.set_island_theme();
                // The colours changed (the accent too): look again in a moment.
                if colours_changed(lparam) {
                    if self.cfg.current.general.windows_accent {
                        unsafe {
                            SetTimer(Some(self.hwnd()), TIMER_ACCENT, ACCENT_WAIT_MS, None);
                        }
                    } else {
                        // Forgotten, so switching the option on later reads the new one.
                        config::accent::set(None);
                    }
                }
                if wparam.0 == SPI_SETDESKWALLPAPER.0 as usize {
                    self.look_at_wallpaper(true);
                }
                // A bar along the top came, went or moved: the island goes below it.
                if wparam.0 == windows::Win32::UI::WindowsAndMessaging::SPI_SETWORKAREA.0 as usize {
                    self.follow_work_area();
                }
                None
            }
            WM_APP_SHOW => {
                self.set_paused(false);
                if wparam.0 == 1 {
                    self.open_settings();
                }
                Some(LRESULT(0))
            }
            WM_APP_ANIM_DONE => {
                if self.visual.is_current_anim(wparam) {
                    self.finish_shrink(wparam.0 as u64);
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_STARTUP => {
                self.run_startup_stage();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_TALK => {
                let card = self.popup_shown.as_ref().is_some_and(PopupKind::is_talk);
                if self.talk.is_none() {
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd()), TIMER_TALK);
                    }
                } else if card || self.size == SizeClass::Collapsed {
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_FACE => {
                self.renew_window();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_DOCK => {
                if !self.taskbar_synced {
                    self.sync_taskbar_at_start();
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_REVEAL => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_REVEAL);
                }
                if let Some(seq) = self.pending_reveal {
                    self.reveal_closed_content(seq);
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_TITLE_PREVIEW => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_TITLE_PREVIEW);
                }
                let now = Self::now_ms();
                if self.title_preview.expire(now) {
                    self.arm_title_marquee(None);
                    self.refresh_rest();
                    // It stays for the lyrics, which now take the title's place.
                    if self.title_moves() {
                        self.redraw();
                    }
                } else if let Some(rem) = self.title_preview.remaining_ms(now) {
                    unsafe {
                        SetTimer(Some(self.hwnd()), TIMER_TITLE_PREVIEW, rem, None);
                    }
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_TITLE_MARQUEE => {
                self.title_tick();
                Some(LRESULT(0))
            }
            WM_APP_FOREGROUND => {
                // Once more in a moment: some change after they have said so.
                self.recheck_looks = RECHECK_LOOKS;
                unsafe {
                    SetTimer(Some(self.hwnd()), TIMER_SETTLE, SETTLE_MS, None);
                    SetTimer(Some(self.hwnd()), TIMER_RECHECK, RECHECK_MS, None);
                }
                self.on_foreground();
                taskbar::on_foreground();
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN if self.peeked_at.is_some_and(|(at, _)| meant_for_popup(at, unsafe { GetTickCount64() })) => {
                self.click_spent = true;
                // It does what a click on the small one does.
                if let Some((_, id)) = self.peeked_at.take() {
                    self.panel_action(&Action::Notif(NotifAction::Show(id)));
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONUP if std::mem::take(&mut self.click_spent) => Some(LRESULT(0)),
            WM_LBUTTONDOWN if self.size == SizeClass::Expanded && self.grab_bar(lparam) => Some(LRESULT(0)),
            WM_MOUSEMOVE if self.bar_drag.is_some() => {
                let (x, y) = self.dip_from_lparam(lparam);
                self.drag_bar(x, y);
                Some(LRESULT(0))
            }
            WM_LBUTTONUP if self.bar_drag.is_some() => {
                self.bar_drag = None;
                unsafe {
                    let _ = ReleaseCapture();
                }
                if !self.cursor_inside() {
                    self.schedule_collapse();
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN => {
                self.cancel_hover_tab();
                self.dragged_out = false;
                let (x, y) = self.dip_from_lparam(lparam);
                // A mouse may drag a tab; a finger swipes between them.
                if self.size == SizeClass::Expanded && !self.panels[self.active].full_island() && y < TAB_ROW_HEIGHT && !touch::from_finger() {
                    if let Some(Action::SelectTab(id)) = hit_test(&self.hits, x, y).map(|h| h.action.clone()) {
                        self.tab_drag = Some((id, x, false));
                        self.press = None;
                        self.touch = None;
                        self.redraw_tabs();
                        unsafe {
                            SetCapture(self.face);
                        }
                        return Some(LRESULT(0));
                    }
                }
                if let Some(h) = hit_test(&self.hits, x, y).filter(|h| h.drag).cloned() {
                    unsafe {
                        SetCapture(self.face);
                    }
                    self.dragging = Some((h.rect, h.action.clone()));
                    self.drag_to(x, false);
                }
                self.press = hit_test(&self.hits, x, y).and_then(|h| drag_out(&h.action)).map(|a| (x, y, a));
                if self.dragging.is_none() && self.size == SizeClass::Expanded && self.with_active(|p, ctx| p.on_press(x, y, ctx)) {
                    unsafe {
                        SetCapture(self.face);
                    }
                    self.pressed_in = true;
                    self.redraw();
                }
                self.touch = None;
                // A finger may swipe or scroll: it doesn't drag items out.
                if self.size == SizeClass::Expanded && self.dragging.is_none() && !self.pressed_in && touch::from_finger() {
                    self.press = None;
                    self.touch = Some(TouchDrag::new(x, y, y < TAB_ROW_HEIGHT));
                    unsafe {
                        SetCapture(self.face);
                    }
                }
                Some(LRESULT(0))
            }
            WM_CLIPBOARDUPDATE => {
                unsafe {
                    SetTimer(Some(self.hwnd()), TIMER_CLIP, CLIP_SETTLE_MS, None);
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_ACCENT => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_ACCENT);
                }
                self.follow_windows_accent();
                Some(LRESULT(0))
            }
            WM_APP_FRAME => {
                self.glide_frame();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_AREA => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_AREA);
                }
                self.follow_work_area();
                None
            }
            WM_TIMER if wparam.0 == TIMER_IDLE => {
                // The next minute (redrawing sets the timer again).
                self.redraw();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_RECHECK => {
                self.recheck_looks = self.recheck_looks.saturating_sub(1);
                if self.recheck_looks == 0 {
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd()), TIMER_RECHECK);
                    }
                }
                self.on_foreground();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_SETTLE => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_SETTLE);
                }
                self.on_foreground();
                taskbar::on_foreground();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_DAILY => {
                self.route_to_panels(&AppEvent::DailyWallpaper);
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_CLIP => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_CLIP);
                }
                self.route_to_panels(&AppEvent::ClipboardChanged);
                Some(LRESULT(0))
            }
            WM_CHAR if self.size == SizeClass::Expanded => {
                let c = joined(&mut self.half_char, wparam.0 as u16);
                if c.is_some_and(|c| self.with_active(|p, ctx| p.on_char(c, ctx))) {
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            // A keyboard that composes shows what it puts together in a box of
            // its own, away from our drawn field. The box is turned off and
            // the composition is typed into the field as it changes.
            WM_IME_SETCONTEXT => {
                let lp = LPARAM(lparam.0 & !(ISC_SHOWUICOMPOSITIONWINDOW as isize));
                Some(unsafe { DefWindowProcW(self.face, msg, wparam, lp) })
            }
            WM_IME_STARTCOMPOSITION if self.size == SizeClass::Expanded => {
                self.ime_typed.clear();
                Some(LRESULT(0))
            }
            WM_IME_COMPOSITION if self.size == SizeClass::Expanded => {
                let flags = lparam.0 as u32;
                if flags & GCS_RESULTSTR.0 != 0 {
                    let done = ime_string(self.face, GCS_RESULTSTR);
                    self.ime_retype(&done);
                    self.ime_typed.clear();
                }
                if flags & GCS_COMPSTR.0 != 0 || flags & GCS_RESULTSTR.0 == 0 {
                    // Nothing named: the composition was taken back.
                    let now = if flags & GCS_COMPSTR.0 != 0 { ime_string(self.face, GCS_COMPSTR) } else { String::new() };
                    self.ime_retype(&now);
                }
                Some(LRESULT(0))
            }
            WM_IME_ENDCOMPOSITION if self.size == SizeClass::Expanded => {
                // Ended with nothing given: what was shown goes.
                self.ime_retype("");
                Some(LRESULT(0))
            }
            WM_APP_PREVIEW => {
                if let (Some(p), Some(s)) = (&mut self.preview, Signal::from_id(wparam.0)) {
                    p.on_signal(s, lparam, &self.dev, self.cfg.current.active_theme());
                }
                Some(LRESULT(0))
            }
            WM_APP_PICKER => {
                if let Some(s) = picker::Signal::from_id(wparam.0) {
                    self.on_picker(s, lparam);
                }
                Some(LRESULT(0))
            }
            WM_CLOSE => {
                // Alt+F4 while typing in the island.
                self.collapse();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_KEYS => {
                self.update_hotkeys();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_SHOT => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_SHOT);
                }
                self.take_shot(self.shot_whole);
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_PREVIEW => {
                if let Some(p) = &mut self.preview {
                    p.on_timer();
                }
                Some(LRESULT(0))
            }
            WM_HOTKEY => {
                match Job::from_id(wparam.0) {
                    Some(Job::Search) if self.picker.is_none() => self.toggle_search(),
                    Some(Job::Screenshot) => self.take_shot(false),
                    _ => {}
                }
                Some(LRESULT(0))
            }
            WM_KEYDOWN if self.size == SizeClass::Expanded => {
                let key = VIRTUAL_KEY(wparam.0 as u16);
                let was_full = self.panels[self.active].full_island();
                if self.with_active(|p, ctx| p.on_key(key, ctx)) {
                    self.after_fill(was_full);
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            // Alt let go after Alt+Space: no menu to go into.
            WM_SYSKEYUP | WM_SYSCHAR if self.size == SizeClass::Expanded => Some(LRESULT(0)),
            // Sideways (a tilted wheel, two fingers on a touchpad) goes from tab
            // to tab anywhere on the island: right is the next one.
            WM_MOUSEHWHEEL if self.size == SizeClass::Expanded => {
                if !self.panels[self.active].full_island() {
                    self.turn_tabs(((wparam.0 >> 16) & 0xFFFF) as i16 as i32);
                }
                Some(LRESULT(0))
            }
            WM_MOUSEWHEEL if self.size == SizeClass::Expanded => {
                let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as i32;
                // The wheel tells where on the screen, everything else where in the window.
                let (sx, sy) = ((lparam.0 & 0xFFFF) as i16 as i32, ((lparam.0 >> 16) & 0xFFFF) as i16 as i32);
                let s = self.monitor.scale;
                let (x, y) = ((sx - self.target_rect.left) as f32 / s, (sy - self.target_rect.top) as f32 / s);
                // Over the tabs it goes from tab to tab: down is the next one.
                if !self.panels[self.active].full_island() && y < TAB_ROW_HEIGHT {
                    self.turn_tabs(-delta);
                    return Some(LRESULT(0));
                }
                self.panels[self.active].on_hover(x, y);
                if let Some(info) = self.scroll.filter(|i| i.over(x, y)).filter(|_| self.panels[self.active].smooth_wheel() && crate::ui::hover::animations_on()) {
                    // The tab glides to where the turn takes it; a turn in the
                    // middle of a glide carries on from the speed it has.
                    if !self.glide.moving() {
                        self.glide.jump(info.offset);
                    }
                    if info.bar {
                        self.glide.wheel(delta, info.step * crate::ui::glide::BOOST, info.max());
                    } else {
                        // Pages (months, Quick Controls' tiles) snap one by one.
                        self.glide.wheel_pages(delta, info.step, info.max(), crate::ui::glide::now_ms());
                    }
                    if self.glide.moving() {
                        self.maybe_suppress_scroll_hover();
                        self.start_glide();
                    }
                    return Some(LRESULT(0));
                }
                if self.panels[self.active].on_wheel(delta) {
                    self.redraw();
                }
                self.glide_request();
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE if self.touch.is_some() => {
                // A finger still down keeps the island open.
                self.collapse_pending = false;
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_COLLAPSE);
                }
                let (x, y) = self.dip_from_lparam(lparam);
                let notches = self.touch.as_mut().map_or(0, |t| t.move_to(x, y));
                if notches != 0 && y >= TAB_ROW_HEIGHT {
                    self.panels[self.active].on_hover(x, y);
                    if self.panels[self.active].on_wheel(notches) {
                        self.redraw();
                    }
                    self.glide_request();
                }
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE if self.press.is_some() => {
                let (x, y) = self.dip_from_lparam(lparam);
                if let Some((_, _, a)) = self.press.take_if(|(px, py, _)| (x - *px).hypot(y - *py) >= DRAG_START_DIP) {
                    self.dragged_out = true;
                    self.panel_action(&a);
                }
                Some(LRESULT(0))
            }
            // Taken away (another window came up): no button-up follows.
            WM_CAPTURECHANGED => {
                self.cancel_hover_tab();
                let had_tab = self.tab_drag.is_some();
                self.end_tab_drag();
                if had_tab && self.size == SizeClass::Expanded {
                    self.redraw_tabs();
                }
                if std::mem::take(&mut self.pressed_in) && self.with_active(|p, ctx| p.on_press_end(false, ctx)) {
                    self.redraw();
                }
                if self.dragging.take().is_some() && self.with_active(|p, ctx| p.on_action(&Action::SeekDropped, ctx)) {
                    self.redraw();
                }
                self.bar_drag = None;
                self.press = None;
                self.dragged_out = false;
                // A finger kept the island open; with it gone, close as a
                // pointer that left would.
                if self.touch.take().is_some() && !self.cursor_inside() {
                    self.schedule_collapse();
                }
                None
            }
            WM_MOUSEMOVE if self.tab_drag.is_some() => {
                let (x, _) = self.dip_from_lparam(lparam);
                self.drag_tab(x);
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE if self.pressed_in => {
                let (x, y) = self.dip_from_lparam(lparam);
                self.panels[self.active].on_press_move(x, y);
                self.redraw();
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE if self.dragging.is_some() => {
                let (x, _) = self.dip_from_lparam(lparam);
                self.drag_to(x, false);
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE => {
             self.collapse_pending = false;
             unsafe {
                 let _ = KillTimer(Some(self.hwnd()), TIMER_COLLAPSE);
             }
             self.track_leave();
             if self.size.is_popup() {
                 let (x, y) = self.dip_from_lparam(lparam);
                 let on = match hit_test(&self.hits, x, y).map(|h| &h.action) {
                     Some(Action::Notif(NotifAction::Asked(_, n)) | Action::Cal(CalAction::Answer(.., n))) => Some(*n),
                     _ => None,
                 };
                 self.point_at_answer(on);
             }
             if self.size == SizeClass::Expanded && !touch::from_finger() {
                 let (x, y) = self.dip_from_lparam(lparam);
                 let hover_switch_allowed = match &mut self.open_hover_guard {
                     Some(guard) => {
                         if guard.check(x, y, Self::now_ms()) {
                             self.open_hover_guard = None;
                             true
                         } else {
                             false
                         }
                     }
                     None => true,
                 };
                 let hovered_tab = if !self.panels[self.active].full_island() && hover_switch_allowed && y < TAB_ROW_HEIGHT {
                     match hit_test(&self.hits, x, y).map(|h| h.action.clone()) {
                         Some(Action::SelectTab(id)) => Some(id),
                         _ => None,
                     }
                 } else {
                     None
                 };
                 self.name_tab(hovered_tab);
                 if let Some(id) = hovered_tab {
                     if self.panels[self.active].id() == id {
                         self.cancel_hover_tab();
                     } else if self.hover_tab != Some(id) {
                         self.hover_tab = Some(id);
                         unsafe {
                             SetTimer(Some(self.hwnd()), TIMER_HOVER_TAB, HOVER_TAB_MS, None);
                         }
                     }
                 } else {
                     self.cancel_hover_tab();
                 }
                 if self.scroll_hover_suppressed {
                     let moved = self
                         .scroll_anchor_pt
                         .is_none_or(|(ax, ay)| (x - ax).hypot(y - ay) >= POINTER_WAKE_DIP);
                     if moved {
                         self.scroll_hover_suppressed = false;
                         self.scroll_anchor_pt = None;
                     }
                 }
                 self.panels[self.active].on_hover(x, y);
                 if self.panels[self.active].on_point(x, y) {
                     self.redraw();
                 }
                 self.hover.set_pointer(Some((x, y)));
                 self.apply_hover();
                 // The pointer over a scrolling tab shows its bar.
                 if self.scroll.is_some_and(|i| i.over(x, y)) && Self::now_ms().saturating_sub(self.bar_woke) > BAR_WAKE_MS {
                     self.sync_scrollbar(self.scroll, true);
                 }
             }
             Some(LRESULT(0))
         }
         WM_MOUSELEAVE => {
             self.tracking_leave = false;
             self.scroll_hover_suppressed = false;
             self.scroll_anchor_pt = None;
             self.cancel_hover_tab();
             self.name_tab(None);
             self.point_at_answer(None);
             self.hover.set_pointer(None);
             self.apply_hover();
             self.schedule_collapse();
             Some(LRESULT(0))
         }
         WM_TIMER if wparam.0 == TIMER_PRESS => {
             let moves = self.popup_shown.as_ref().and_then(PopupKind::press).is_some_and(|p| p.moves(Self::now_ms()));
             if !moves {
                 unsafe {
                     let _ = KillTimer(Some(self.hwnd()), TIMER_PRESS);
                 }
             }
             if self.size.is_popup() {
                 self.redraw();
             }
             Some(LRESULT(0))
         }
         WM_TIMER if wparam.0 == TIMER_HOVER_TAB => {
             unsafe {
                 let _ = KillTimer(Some(self.hwnd()), TIMER_HOVER_TAB);
             }
             if self.size == SizeClass::Expanded
                 && self.open_hover_guard.is_none()
                 && self.tab_drag.is_none()
                 && self.dragging.is_none()
                 && !self.pressed_in
             {
                 if let Some(id) = self.hover_tab.take() {
                     self.select_tab(id);
                 }
             } else {
                 self.hover_tab = None;
             }
             Some(LRESULT(0))
         }
            WM_TIMER if wparam.0 == TIMER_COLLAPSE => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_COLLAPSE);
                }
                self.collapse_pending = false;
                if self.tab_drag.is_none() && self.bar_drag.is_none() && !self.cursor_inside() && !self.panels[self.active].holds_open() {
                    self.collapse();
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_POLL => {
                self.on_poll();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_POPUP => {
                self.show_current_popup();
                Some(LRESULT(0))
            }
            WM_APP_CAPS_LOCK => {
                self.on_event(AppEvent::CapsLock(sources::caps_lock_state()));
                Some(LRESULT(0))
            }
            WM_POWERBROADCAST => {
                if let Some(b) = sources::brightness_from_broadcast(wparam, lparam) {
                    if self.brightness_primed {
                        self.on_event(AppEvent::Brightness(b));
                    }
                    self.brightness_primed = true;
                }
                if let Some(k) = self.battery.as_mut().and_then(popup::battery::BatteryWatch::look) {
                    self.push_popup(k);
                }
                Some(LRESULT(1))
            }
            WM_LBUTTONUP if self.size.is_popup() => {
                let (x, y) = self.dip_from_lparam(lparam);
                if let Some(Action::Notif(NotifAction::Talk(does))) = hit_test(&self.hits, x, y).map(|h| h.action.clone()) {
                    self.talk_does(does);
                    return Some(LRESULT(0));
                }
                if self.popup_shown.as_ref().is_some_and(PopupKind::is_talk) {
                    self.expand();
                    return Some(LRESULT(0));
                }
                if self.popup_shown.as_ref().and_then(PopupKind::press).is_some_and(|p| p.said.is_some()) {
                    // It has been answered, and only stays to say so.
                    return Some(LRESULT(0));
                }
                if let Some(PopupKind::Tell { opens, .. }) = self.popup_shown {
                    match opens {
                        popup::Opens::News(from) => self.show_guide(Kind::News(from)),
                        popup::Opens::Settings => {
                            self.popups.clear();
                            self.show_current_popup();
                            self.open_settings();
                        }
                    }
                    return Some(LRESULT(0));
                }
                if let Some(PopupKind::Reminder { at: Some(_), .. }) = &self.popup_shown {
                    match hit_test(&self.hits, x, y).map(|h| h.action.clone()) {
                        Some(a @ Action::Cal(CalAction::Answer(.., n))) => {
                            let ctx = &mut Ctx { cfg: &self.cfg.current, tx: &self.tx, hwnd: self.face, dev: &self.dev };
                            if let Some(tab) = self.panels.iter_mut().find(|p| p.id() == PanelId::Calendar) {
                                tab.on_action(&a, ctx);
                            }
                            self.popups.say_reminder(n, Self::now_ms());
                            self.press_moves();
                        }
                        _ => _ = self.show_tab(PanelId::Calendar),
                    }
                    return Some(LRESULT(0));
                }
                if let Some(Action::Notif(a @ NotifAction::Asked(id, n))) = hit_test(&self.hits, x, y).map(|h| h.action.clone()) {
                    let ctx = &mut Ctx { cfg: &self.cfg.current, tx: &self.tx, hwnd: self.face, dev: &self.dev };
                    if let Some(tab) = self.panels.iter_mut().find(|p| p.id() == PanelId::Notifications) {
                        tab.on_action(&Action::Notif(a), ctx);
                    }
                    self.popups.say(id, n, Self::now_ms());
                    self.press_moves();
                    return Some(LRESULT(0));
                }
                if let Some(Action::Notif(a @ NotifAction::Ringing(id, n))) = hit_test(&self.hits, x, y).map(|h| h.action.clone()) {
                    if popup::calls::in_window(id) {
                        popup::calls::press(id, n == 0, self.tx.clone());
                        // At once; the window says a moment later since when.
                        if n == 0 && let Some(PopupKind::Call { who, face, .. }) = self.popup_shown.clone() {
                            self.talk = Some(Talking { id, who, face, since: Self::now_ms(), muted: false, voice: 0.0 });
                        }
                        self.on_event(AppEvent::CallOver(id));
                        if let Some(t) = self.talk.take() {
                            self.set_talk(Some(t));
                        }
                        return Some(LRESULT(0));
                    }
                    let ctx = &mut Ctx { cfg: &self.cfg.current, tx: &self.tx, hwnd: self.face, dev: &self.dev };
                    if let Some(tab) = self.panels.iter_mut().find(|p| p.id() == PanelId::Notifications) {
                        tab.on_action(&Action::Notif(a), ctx);
                    }
                    return Some(LRESULT(0));
                }
                if let Some(id) = notification_of(self.popups.current(Self::now_ms())) {
                    if popup::calls::in_window(id) {
                        popup::calls::show(id);
                        return Some(LRESULT(0));
                    }
                    self.open_message(NotifAction::Show(id));
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONUP => {
                if self.tab_drag.is_some() {
                    // Saved before letting go, as with sliders below.
                    let before = self.active;
                    let moved = self.end_tab_drag();
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    if !moved {
                        let (x, y) = self.island_px(lparam);
                        self.on_click(x, y);
                        if self.active == before && self.size == SizeClass::Expanded {
                            self.redraw_tabs();
                        }
                    } else if !self.cursor_inside() {
                        self.schedule_collapse();
                    }
                    return Some(LRESULT(0));
                }
                if let Some(t) = self.touch.take() {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    let (x, y) = self.dip_from_lparam(lparam);
                    let lift = t.lift(x, y);
                    match lift {
                        Lift::Tap => {}
                        Lift::NextTab => self.turn_tabs(WHEEL_NOTCH),
                        Lift::PreviousTab => self.turn_tabs(-WHEEL_NOTCH),
                        Lift::Close => self.collapse(),
                        Lift::Nothing => {}
                    }
                    // The finger held the close back; lifted off the island,
                    // it closes as a pointer that left would.
                    if !matches!(lift, Lift::Close) && !self.cursor_inside() {
                        self.schedule_collapse();
                    }
                    if t.moved() {
                        self.press = None;
                        return Some(LRESULT(0));
                    }
                }
                if self.dragging.is_some() {
                    // Finished before letting go: that runs WM_CAPTURECHANGED
                    // at once, which drops the drag.
                    let (x, _) = self.dip_from_lparam(lparam);
                    self.drag_to(x, true);
                    self.dragging = None;
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    return Some(LRESULT(0));
                }
                self.press = None;
                if std::mem::take(&mut self.dragged_out) {
                    return Some(LRESULT(0));
                }
                if std::mem::take(&mut self.pressed_in) {
                    let was_full = self.panels[self.active].full_island();
                    let redraw = self.with_active(|p, ctx| p.on_press_end(true, ctx));
                    self.after_fill(was_full);
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    if redraw {
                        self.redraw();
                    }
                    return Some(LRESULT(0));
                }
                let (x, y) = self.island_px(lparam);
                self.on_click(x, y);
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_TICK => {
                if self.size == SizeClass::Expanded {
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            // Right-click on an interactive panel item (e.g. clipboard full-island
            // preview) takes priority; elsewhere opens the tray/app menu (#22).
            WM_RBUTTONUP => {
                if self.size == SizeClass::Expanded {
                    let (x, y) = self.dip_from_lparam(lparam);
                    if let Some(hit) = hit_test(&self.hits, x, y).cloned() {
                        let was_full = self.panels[self.active].full_island();
                        if self.with_active(|p, ctx| p.on_right_click(&hit.action, ctx)) {
                            self.after_fill(was_full);
                            self.redraw();
                            return Some(LRESULT(0));
                        }
                    }
                }
                self.show_app_menu();
                Some(LRESULT(0))
            }
            WM_APP_TRAY => {
                let mouse = (lparam.0 as u32) & 0xFFFF;
                if mouse == WM_RBUTTONUP || mouse == WM_LBUTTONUP {
                    self.show_app_menu();
                }
                Some(LRESULT(0))
            }
            WM_DISPLAYCHANGE | WM_DPICHANGED => {
                self.picker = None;
                self.refresh_monitor();
                self.on_foreground();
                taskbar::on_displays_changed();
                Some(LRESULT(0))
            }
            m if m == self.taskbar_created && m != 0 => {
                self.tray.readd();
                popup::osd::watch();
                Some(LRESULT(0))
            }
            _ => None,
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        if let Some(p) = self.panels.get(self.active) {
            save_last_tab(&last_tab_path(), p.id());
        }
        self.startup_stage.cancel();
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_STARTUP);
        }
        if self.face != self.hwnd() {
            crate::shelf::drop::refuse(self.face);
            overlay::destroy_face(self.face);
        }
        taskbar::shutdown();
        tools::convert::end();
        foreground::stop();
        popup::osd::stop();
        if let Some(h) = self.brightness.take() {
            sources::unregister_brightness(h);
        }
    }
}

fn last_tab_path() -> std::path::PathBuf {
    crate::config::data_dir().join("last_tab.json")
}

fn load_last_tab(path: &std::path::Path) -> Option<PanelId> {
    let name: String = crate::kept::load(path);
    if name.is_empty() {
        return None;
    }
    PanelId::from_config_name(&name)
}

fn save_last_tab(path: &std::path::Path, id: PanelId) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Err(e) = crate::kept::save(path, &id.config_name()) {
        log::debug(&format!("last tab save failed: {e}"));
    }
}

/// The composing keyboard's string of this kind (what it is putting
/// together, or what it gives).
fn ime_string(hwnd: HWND, kind: IME_COMPOSITION_STRING) -> String {
    unsafe {
        let ctx = ImmGetContext(hwnd);
        if ctx.is_invalid() {
            return String::new();
        }
        let bytes = ImmGetCompositionStringW(ctx, kind, None, 0);
        let mut buf = vec![0u16; (bytes.max(0) as usize).div_ceil(2)];
        if !buf.is_empty() {
            ImmGetCompositionStringW(ctx, kind, Some(buf.as_mut_ptr().cast()), bytes as u32);
        }
        let _ = ImmReleaseContext(hwnd, ctx);
        String::from_utf16_lossy(&buf)
    }
}

/// How to get from what is typed (`shown`) to `want`: how many characters
/// to take back, then what to type. Only the part that differs is redone.
fn ime_steps(shown: &str, want: &str) -> (usize, String) {
    let same = shown.chars().zip(want.chars()).take_while(|(a, b)| a == b).count();
    (shown.chars().count() - same, want.chars().skip(same).collect())
}

/// The character a `WM_CHAR` completes: some (emoji) come as two.
fn joined(half: &mut Option<u16>, unit: u16) -> Option<char> {
    let first = half.take();
    if (0xD800..0xDC00).contains(&unit) {
        *half = Some(unit);
        return None;
    }
    char::decode_utf16(first.into_iter().chain([unit])).last()?.ok()
}

fn choose_monitor_from(cfg: &Config, list: &[MonitorInfo]) -> Option<MonitorInfo> {
    let cursor = monitors::cursor_monitor().map(|m| m.id);
    monitors::pick_monitor(cfg.general.follow, cfg.general.fixed_monitor.as_deref(), cursor.as_deref(), list).cloned()
}

/// Opens config.toml in the default editor, creating an empty one if missing.
fn open_settings_file() {
    let path = config::config_path();
    if !path.exists() {
        let _ = std::fs::write(&path, "# Skerrin settings. Empty = all defaults. See README for every option.\n");
    }
    unsafe {
        ShellExecuteW(None, w!("open"), &HSTRING::from(path.as_os_str()), None, None, SW_SHOWNORMAL);
    }
}

/// `WM_SETTINGCHANGE` says "ImmersiveColorSet" when Windows' colours change.
fn colours_changed(lparam: LPARAM) -> bool {
    if lparam.0 == 0 {
        return false;
    }
    unsafe { windows::core::PCWSTR(lparam.0 as *const u16).to_string().is_ok_and(|s| s == "ImmersiveColorSet") }
}

/// Loads config once at startup; returns `(config, raw_text, optional_error)`.
pub fn load_startup_config() -> (Config, String, Option<config::ConfigError>) {
    let text = read_config_text();
    match config::parse(&text) {
        Ok(c) => (c, text, None),
        Err(e) => (Config::default(), text, Some(e)),
    }
}

/// Staged post-first-frame initialization phases. Each stage executes at most
/// once; quitting before completion cancels all remaining stages cleanly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StartupStage {
    /// Waiting for the first compositor frame to commit before core shell init.
    PendingCore,
    /// Core shell init completed; waiting for the next turn before background sources.
    PendingServices,
    /// All deferred startup work completed (or cancelled on shutdown).
    Done,
}

impl StartupStage {
    /// Advances to the next stage and returns which stage should execute now,
    /// or `None` once all stages have already run or been cancelled.
    fn take_next(&mut self) -> Option<StartupStage> {
        let current = *self;
        *self = match current {
            StartupStage::PendingCore => StartupStage::PendingServices,
            StartupStage::PendingServices | StartupStage::Done => StartupStage::Done,
        };
        (current != StartupStage::Done).then_some(current)
    }

    fn cancel(&mut self) {
        *self = StartupStage::Done;
    }
}

/// How long the notch, opened from the dock, waits for the pointer.
const DOCK_HOLD_MS: u64 = 5_000;

/// Whether the cursor poll runs: while the island shows, and while a
/// fullscreen app hides it on one screen, so it can follow the cursor to another.
fn polls(shown: bool, paused: bool, presence: Presence, follow: bool, monitors: usize) -> bool {
    shown || (!paused && presence == Presence::Hidden && follow && monitors > 1)
}

/// Whether an island opened from the dock is still waiting for the pointer.
fn held_open(until: Option<u64>, now: u64) -> bool {
    until.is_some_and(|t| now < t)
}

/// Tracks the brief closed-island track-title preview (`[island] music_title`).
/// Shows `SizeClass::Music` for ~6 seconds when playback starts, resumes, or the
/// track changes, then lets the island return smoothly to compact mode. If the
/// track begins while the closed island cannot display the title (e.g. `Slim`,
/// `Expanded`, `Hidden`, `paused`, or a popup), the preview stays `pending`
/// until the closed island becomes visible in `Presence::Normal`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct TitlePreview {
    last_live: Option<(String, String)>,
    shown_at: Option<u64>,
    until: Option<u64>,
    pending: bool,
}

impl TitlePreview {
    fn sync(&mut self, live: Option<(&str, &str)>, now_ms: u64, enabled: bool, visible_now: bool) -> Option<u32> {
        let Some((title, artist)) = live else {
            self.last_live = None;
            self.shown_at = None;
            self.until = None;
            self.pending = false;
            return None;
        };
        // Browsers often emit Playing before the track title populates: wait
        // until a non-empty title arrives so we never burn the preview on blank text.
        if title.trim().is_empty() {
            return None;
        }
        let same = self.last_live.as_ref().is_some_and(|(t, a)| t == title && a == artist);
        if same {
            if !enabled {
                self.shown_at = None;
                self.until = None;
                self.pending = false;
            }
            return None;
        }
        self.last_live = Some((title.to_string(), artist.to_string()));
        if !enabled {
            self.shown_at = None;
            self.until = None;
            self.pending = false;
            return None;
        }
        if visible_now {
            self.pending = false;
            self.shown_at = Some(now_ms);
            self.until = Some(now_ms + TITLE_PREVIEW_MS);
            Some(TITLE_PREVIEW_MS as u32)
        } else {
            self.shown_at = None;
            self.until = None;
            self.pending = true;
            None
        }
    }

    /// Queues a fresh preview for the currently playing track (e.g. when
    /// collapsing from the expanded Music player back to the closed island),
    /// without starting any countdown until the closed island is visible.
    fn queue_preview(&mut self, live: Option<(&str, &str)>, enabled: bool) {
        let Some((title, artist)) = live else {
            return;
        };
        if !enabled || title.trim().is_empty() {
            return;
        }
        self.last_live = Some((title.to_string(), artist.to_string()));
        self.shown_at = None;
        self.until = None;
        self.pending = true;
    }

    fn activate_pending(&mut self, now_ms: u64) -> Option<u32> {
        if !self.pending || self.last_live.is_none() {
            return None;
        }
        self.pending = false;
        self.shown_at = Some(now_ms);
        self.until = Some(now_ms + TITLE_PREVIEW_MS);
        Some(TITLE_PREVIEW_MS as u32)
    }

    fn trigger_now(&mut self, live: Option<(&str, &str)>, now_ms: u64, visible_now: bool) -> Option<u32> {
        let (title, artist) = live?;
        if title.trim().is_empty() {
            return None;
        }
        self.last_live = Some((title.to_string(), artist.to_string()));
        if visible_now {
            self.pending = false;
            self.shown_at = Some(now_ms);
            self.until = Some(now_ms + TITLE_PREVIEW_MS);
            Some(TITLE_PREVIEW_MS as u32)
        } else {
            self.shown_at = None;
            self.until = None;
            self.pending = true;
            None
        }
    }

    /// Gives a long title the `needs_ms` it takes to slide by; the time left
    /// when that is more than it had.
    fn extend(&mut self, needs_ms: u64, now_ms: u64) -> Option<u32> {
        let end = self.shown_at? + needs_ms;
        if self.until.is_none_or(|u| end <= u) {
            return None;
        }
        self.until = Some(end);
        self.remaining_ms(now_ms)
    }

    fn expire(&mut self, now_ms: u64) -> bool {
        if self.until.is_some_and(|u| now_ms >= u) {
            self.shown_at = None;
            self.until = None;
            true
        } else {
            false
        }
    }

    fn is_active(&self, now_ms: u64) -> bool {
        self.until.is_some_and(|u| now_ms < u)
    }

    fn remaining_ms(&self, now_ms: u64) -> Option<u32> {
        self.until.filter(|&u| now_ms < u).map(|u| (u - now_ms).max(1).min(u32::MAX as u64) as u32)
    }
}

/// Suppresses hover-to-switch-tab right after the island opens so a stationary
/// (or slightly jittering) cursor over the top-center trigger zone never
/// accidentally selects another tab. Arms only once the entrance settle window
/// has elapsed and the pointer has deliberately moved.
#[derive(Clone, Copy, Debug, PartialEq)]
struct OpenHoverGuard {
    opened_at: u64,
    anchor: Option<(f32, f32)>,
    left_tabs: bool,
}

impl OpenHoverGuard {
    fn new(opened_at: u64, anchor: Option<(f32, f32)>) -> Self {
        let left_tabs = anchor.is_some_and(|(_, y)| y >= TAB_ROW_HEIGHT);
        Self { opened_at, anchor, left_tabs }
    }

    /// Feeds a pointer position (island DIPs) at `now_ms`. Returns `true` once
    /// hover-to-switch-tab should arm; `false` while it must stay suppressed.
    fn check(&mut self, x: f32, y: f32, now_ms: u64) -> bool {
        let (ax, ay) = *self.anchor.get_or_insert((x, y));
        if y >= TAB_ROW_HEIGHT {
            self.left_tabs = true;
        }
        if now_ms.saturating_sub(self.opened_at) < OPEN_HOVER_GUARD_MS {
            return false;
        }
        self.left_tabs || (x - ax).hypot(y - ay) >= OPEN_HOVER_MOVE_DIP
    }
}

/// What a click on the dock's battery or clock opens.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum DockOpens {
    /// The notch, on its own tab for that.
    Notch,
    /// Windows' flyout: quick settings (Win+A) or its calendar (Win+N).
    Windows,
}

/// `notch_can`: the notch has that tab and can open now.
fn dock_opens(notch_can: bool) -> DockOpens {
    if notch_can { DockOpens::Notch } else { DockOpens::Windows }
}

/// The music's colour the island takes (`[music] tint`): closed only, so
/// the open island's text stays easy to read whatever the colour.
/// Whether the island is solid: asked for, and closed (open, it stays glass).
fn solid_closed(on: bool, size: SizeClass) -> bool {
    on && size != SizeClass::Expanded
}

/// `theme` with its tint as one solid colour.
fn solid_of(theme: crate::config::Theme) -> crate::config::Theme {
    let crate::config::Rgba(r, g, b, _) = theme.tint;
    crate::config::Theme { backdrop: crate::config::Backdrop::Solid, tint: crate::config::Rgba(r, g, b, 0xFF), ..theme }
}

/// The thin line's glow: the music's colour, only when the island is asked
/// to take it (Settings, Music); otherwise it keeps its own colour (#7).
fn slim_glow(music: Option<crate::config::Rgba>, on: bool) -> Option<crate::config::Rgba> {
    music.filter(|_| on).map(|c| crate::config::Rgba(c.0, c.1, c.2, 0xCC))
}

fn music_colour(live: Option<crate::config::Rgba>, on: bool, size: SizeClass) -> Option<crate::config::Rgba> {
    live.filter(|_| on && size != SizeClass::Expanded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_island_has_a_good_window_before_the_sign_in_screen_goes() {
        let ms = std::time::Duration::from_millis;
        assert_eq!(next_move(Moves::None, false, ms(500)), Moves::None, "such a window would be black");
        assert_eq!(next_move(Moves::None, false, ms(1500)), Moves::First);
        assert_eq!(next_move(Moves::First, false, ms(9000)), Moves::First, "not one after another");
        assert_eq!(next_move(Moves::First, true, ms(4000)), Moves::Last);
        assert_eq!(next_move(Moves::None, true, ms(300)), Moves::First, "never waits to be seen");
        assert_eq!(next_move(Moves::First, true, ms(300)), Moves::First);
        assert_eq!(next_move(Moves::Last, true, ms(9000)), Moves::Last);
    }

    #[test]
    fn a_message_takes_its_time_and_the_open_island_doesnt() {
        assert_eq!(ease_between(SizeClass::Idle, SizeClass::Popup), MESSAGE_EASE);
        assert_eq!(ease_between(SizeClass::Popup, SizeClass::Music), MESSAGE_EASE);
        for (from, to) in [(SizeClass::Popup, SizeClass::Expanded), (SizeClass::Idle, SizeClass::Level), (SizeClass::Expanded, SizeClass::Idle)] {
            assert_eq!(ease_between(from, to), 1.0);
        }
    }

    #[test]
    fn a_fullscreen_hidden_island_still_follows_the_cursor() {
        // Shown: always polls; paused: never; hidden on one of two screens: polls to follow.
        assert!(polls(true, false, Presence::Normal, false, 1));
        assert!(polls(false, false, Presence::Hidden, true, 2));
        assert!(!polls(false, true, Presence::Hidden, true, 2));
        assert!(!polls(false, true, Presence::Normal, true, 2));
        assert!(!polls(false, false, Presence::Hidden, false, 2));
        assert!(!polls(false, false, Presence::Hidden, true, 1));
    }

    #[test]
    fn a_composition_is_retyped_only_where_it_changed() {
        // Telex: "vie" then "viee" shows "viê", then "vieet" gives "viêt".
        assert_eq!(ime_steps("", "vie"), (0, "vie".into()));
        assert_eq!(ime_steps("vie", "viê"), (1, "ê".into()));
        assert_eq!(ime_steps("viê", "viêt"), (0, "t".into()));
        assert_eq!(ime_steps("viêt", "việt"), (2, "ệt".into()));
        assert_eq!(ime_steps("việt", ""), (4, String::new()));
        assert_eq!(ime_steps("abc", "abc"), (0, String::new()));
    }

    #[test]
    fn the_unread_badge_is_a_small_pill_centred_on_its_line() {
        // #73: smaller than the old 11 pt dot's line, round for one digit.
        let one = strip_badge_rect(10.0, 17.0, 5.0);
        assert_eq!((one.w, one.h), (STRIP_BADGE_H, STRIP_BADGE_H));
        assert!((one.y + one.h / 2.0 - 17.0).abs() < 0.01);
        let two = strip_badge_rect(10.0, 17.0, 11.0);
        assert!(two.w > two.h, "\"9+\" is a pill");
        assert_eq!(two.x, 10.0);
    }

    #[test]
    fn the_island_comes_to_the_front_when_it_opens_or_shows_a_popup() {
        // A top dock that slid out (or Windows' taskbar) may be in front of
        // it by now; Store review: it opened behind a taskbar on top.
        assert!(comes_to_front(SizeClass::Expanded, false));
        assert!(comes_to_front(SizeClass::Popup, false));
        assert!(comes_to_front(SizeClass::Level, false));
        assert!(!comes_to_front(SizeClass::Collapsed, false), "closed, it stays put");
        assert!(!comes_to_front(SizeClass::Idle, false));
        assert!(!comes_to_front(SizeClass::Expanded, true), "never over a game holding the screen (#37)");
    }

    #[test]
    fn the_middle_of_the_music_island_shows_the_title_the_clock_or_nothing() {
        // #57: with the title off, the clock may fill the empty middle.
        assert_eq!(live_middle(SizeClass::Music, true), LiveMiddle::Title);
        assert_eq!(live_middle(SizeClass::Music, false), LiveMiddle::Title);
        assert_eq!(live_middle(SizeClass::Collapsed, true), LiveMiddle::Clock);
        assert_eq!(live_middle(SizeClass::Collapsed, false), LiveMiddle::Empty);
    }

    #[test]
    fn the_clock_fits_between_the_cover_and_the_bars_of_the_closed_island() {
        let full = RectF { x: 0.0, y: 0.0, w: crate::config::IslandCfg::default().collapsed_w, h: 34.0 };
        let mid = live_title_area(full);
        let (k, _) = idle_fit(mid.w, 40.0, 30.0, 0.0);
        assert!(k >= IDLE_MIN_SCALE, "the time stays readable");
    }

    #[test]
    fn the_song_title_goes_between_the_cover_and_the_bars() {
        let full = RectF { x: 12.0, y: 0.0, w: 326.0, h: 34.0 };
        let t = live_title_area(full);
        assert!(t.x >= full.x + LIVE_PAD + LIVE_ART, "after the cover");
        assert!(t.x + t.w <= full.x + full.w - LIVE_PAD - LIVE_BARS_W, "before the bars");
        assert!(t.w > 200.0, "room for a title");
    }

    #[test]
    fn a_long_clock_shrinks_to_fit_then_lets_the_day_go() {
        // Fits: as it is.
        assert_eq!(idle_fit(150.0, 50.0, 40.0, 14.0), (1.0, true));
        // A little too long (Spanish "06:43 p. m." and "sab. 12 dic.", #47): smaller.
        let (k, day) = idle_fit(150.0, 70.0, 62.0, 14.0);
        assert!(day && k < 1.0 && k >= IDLE_MIN_SCALE);
        assert!((70.0 + IDLE_GAP + 62.0 + 14.0) * k <= 150.0 - 2.0 * IDLE_PAD + 0.01);
        // Far too long: the day goes, the time and dot stay whole.
        assert_eq!(idle_fit(150.0, 70.0, 140.0, 14.0), (1.0, false));
    }
    use crate::config::Rgba;

    #[test]
    fn the_tray_icon_can_be_hidden_with_or_without_the_dock() {
        let mut cfg = Config::default();
        cfg.general.show_tray_icon = false;
        // A right-click on the island has its menu (#22).
        assert!(!tray_visible(&cfg));
        cfg.general.show_tray_icon = true;
        assert!(tray_visible(&cfg));
    }

    #[test]
    fn the_thin_line_takes_the_music_colour_only_when_asked() {
        let song = Rgba(0xE0, 0xE0, 0xE0, 0xFF);
        assert_eq!(slim_glow(Some(song), true), Some(Rgba(0xE0, 0xE0, 0xE0, 0xCC)));
        assert_eq!(slim_glow(Some(song), false), None, "off: the line keeps the island's own colour");
        assert_eq!(slim_glow(None, true), None, "nothing playing");
    }

    fn notice(aumid: &str) -> PopupKind {
        PopupKind::Notification { id: 7, app: "App".into(), title: "Hi".into(), aumid: aumid.into(), body: String::new(), face: None, answers: false, buttons: Vec::new(), press: Default::default() }
    }

    #[test]
    #[ignore = "a picture to look at"]
    fn picture_a_call_on_the_closed_island() {
        for (name, time, muted) in [("short", "0:07", false), ("long", "1:02:33", true)] {
            crate::ui::painter::shot::take(&format!("pill-{name}"), 200, 34, |p| {
                p.icon('\u{E717}', RectF { x: LIVE_PAD, y: 6.0, w: LIVE_ART, h: LIVE_ART }, 13.0, TALK);
                draw_talk_time(p, live_title_area(RectF { x: 0.0, y: 0.0, w: 200.0, h: 34.0 }), time, muted);
            });
        }
    }

    #[test]
    fn a_call_unfolds_like_a_message() {
        assert_eq!(ease_between(SizeClass::Popup, SizeClass::Call), MESSAGE_EASE);
        assert_eq!(ease_between(SizeClass::Call, SizeClass::Idle), MESSAGE_EASE);
        assert_eq!(ease_between(SizeClass::Call, SizeClass::Expanded), 1.0);
    }

    #[test]
    fn a_click_on_a_notification_opens_that_one() {
        assert_eq!(notification_of(Some(&notice(""))), Some(7), "whether its app is known or not");
        assert_eq!(notification_of(Some(&PopupKind::Error("x".into()))), None);
        assert_eq!(notification_of(None), None);
    }

    #[test]
    fn a_click_right_after_a_message_opened_under_the_pointer_presses_nothing_in_it() {
        assert!(meant_for_popup(1000, 1000) && meant_for_popup(1000, 1500));
        assert!(!meant_for_popup(1000, 1000 + MEANT_MS));
    }

    #[test]
    fn windows_quick_settings_on_the_battery_takes_the_controls_tab_off_the_island() {
        use crate::config::BatteryOpens;
        let mut cfg = Config::default();
        assert!(panel_ids(&cfg).contains(&PanelId::Controls));
        cfg.taskbar.battery = BatteryOpens::Windows;
        // With the dock off, the battery button isn't there: the tab stays.
        assert!(panel_ids(&cfg).contains(&PanelId::Controls));
        cfg.taskbar.enabled = true;
        let ids = panel_ids(&cfg);
        assert!(!ids.contains(&PanelId::Controls));
        assert_eq!(ids.len(), panel_ids(&Config::default()).len() - 1);
    }

    #[test]
    fn a_solid_closed_island_hides_what_is_behind_but_the_open_one_stays_glass() {
        use crate::config::{Backdrop, Rgba, Theme};
        for size in [SizeClass::Slim, SizeClass::Idle, SizeClass::Collapsed] {
            assert!(solid_closed(true, size));
            assert!(!solid_closed(false, size));
        }
        assert!(!solid_closed(true, SizeClass::Expanded));
        let glass = Theme { tint: Rgba(0x20, 0x30, 0x40, 0x80), ..Theme::default() };
        let s = solid_of(glass.clone());
        assert_eq!((s.backdrop, s.tint), (Backdrop::Solid, Rgba(0x20, 0x30, 0x40, 0xFF)));
        assert_eq!(s.text, glass.text);
    }

    #[test]
    fn the_music_colour_is_on_the_closed_island_only() {
        let c = Some(Rgba(250, 250, 250, 255));
        for size in [SizeClass::Slim, SizeClass::Idle, SizeClass::Collapsed, SizeClass::Level, SizeClass::Popup] {
            assert_eq!(music_colour(c, true, size), c, "{size:?}");
        }
        assert_eq!(music_colour(c, true, SizeClass::Expanded), None, "open, the text must stay easy to read");
        assert_eq!(music_colour(c, false, SizeClass::Collapsed), None, "not chosen");
        assert_eq!(music_colour(None, true, SizeClass::Collapsed), None);
    }

    #[test]
    fn notch_opened_from_the_dock_waits_for_the_pointer() {
        assert!(held_open(Some(6_000), 1_000));
        assert!(!held_open(Some(6_000), 6_000));
        assert!(!held_open(None, 1_000));
    }

    #[test]
    fn opening_hover_guard_blocks_stationary_cursor_and_arms_after_settle_and_move() {
        let mut g = OpenHoverGuard::new(1_000, Some((300.0, 18.0)));
        // During the entrance guard period, neither resting nor moving arms hover switching.
        assert!(!g.check(300.0, 18.0, 1_010));
        assert!(!g.check(320.0, 18.0, 1_000 + OPEN_HOVER_GUARD_MS - 1));
        // After the settle window, a stationary or slightly jittering cursor stays guarded.
        assert!(!g.check(300.0, 18.0, 1_000 + OPEN_HOVER_GUARD_MS));
        assert!(!g.check(305.0, 20.0, 1_500));
        // Deliberate pointer movement beyond threshold arms hover switching.
        assert!(g.check(300.0 + OPEN_HOVER_MOVE_DIP, 18.0, 1_510));
    }

    #[test]
    fn opening_hover_guard_arms_after_leaving_tab_row_and_returning() {
        let mut g = OpenHoverGuard::new(2_000, Some((300.0, 18.0)));
        // Moving down into the panel body records that the pointer left the tab row.
        assert!(!g.check(300.0, TAB_ROW_HEIGHT + 20.0, 2_080));
        // Returning even to the exact original tab coordinate arms once settled.
        assert!(g.check(300.0, 18.0, 2_000 + OPEN_HOVER_GUARD_MS));
    }

    #[test]
    fn opening_hover_guard_latches_anchor_when_initial_cursor_is_unavailable() {
        let mut g = OpenHoverGuard::new(3_000, None);
        assert!(!g.check(250.0, 16.0, 3_000 + OPEN_HOVER_GUARD_MS));
        assert!(!g.check(254.0, 16.0, 3_400));
        assert!(g.check(250.0 + OPEN_HOVER_MOVE_DIP, 16.0, 3_420));
    }

    #[test]
    fn title_preview_starts_once_per_track_and_expires_after_six_seconds() {
        let mut p = TitlePreview::default();
        // Empty initial title from browser GSMTC does not burn the preview.
        assert_eq!(p.sync(Some(("", "")), 500, true, true), None);
        assert!(!p.is_active(500));
        // Playback starts with real title: preview arms for 6 seconds.
        assert_eq!(p.sync(Some(("Song A", "Artist")), 1_000, true, true), Some(TITLE_PREVIEW_MS as u32));
        assert!(p.is_active(1_000));
        assert!(p.is_active(6_999));
        // Unrelated media updates for the same track do not restart the timer.
        assert_eq!(p.sync(Some(("Song A", "Artist")), 3_000, true, true), None);
        // Expires at 6 seconds and stays collapsed on subsequent same-track updates.
        assert!(!p.expire(6_999));
        assert!(p.expire(7_000));
        assert!(!p.is_active(7_000));
        assert_eq!(p.sync(Some(("Song A", "Artist")), 9_000, true, true), None);
        assert!(!p.is_active(9_000));
        // Rapid track changes restart the 6-second preview cleanly.
        assert_eq!(p.sync(Some(("Song B", "Artist")), 10_000, true, true), Some(TITLE_PREVIEW_MS as u32));
        assert_eq!(p.sync(Some(("Song C", "Artist")), 11_500, true, true), Some(TITLE_PREVIEW_MS as u32));
        assert!(p.is_active(17_499));
        // Pause clears preview; resume triggers a fresh preview.
        assert_eq!(p.sync(None, 12_000, true, true), None);
        assert!(!p.is_active(12_000));
        assert_eq!(p.sync(Some(("Song C", "Artist")), 15_000, true, true), Some(TITLE_PREVIEW_MS as u32));
        assert!(p.is_active(20_999));
    }

    #[test]
    fn a_long_title_is_shown_until_it_has_slid_by() {
        let mut p = TitlePreview::default();
        p.sync(Some(("A very long title", "Artist")), 1_000, true, true);
        assert_eq!(p.extend(5_000, 1_100), None, "it never gets less");
        assert_eq!(p.extend(9_000, 1_100), Some(8_900));
        assert_eq!(p.extend(9_000, 1_200), None, "once is enough");
        assert!(p.is_active(9_999) && p.expire(10_000));
    }

    #[test]
    fn title_preview_defers_while_closed_island_is_not_visible() {
        let mut p = TitlePreview::default();
        // Playback begins while browser is maximised (Slim) or island is Expanded.
        assert_eq!(p.sync(Some(("Song D", "Artist")), 1_000, true, false), None);
        assert!(!p.is_active(1_000));
        // 15 seconds pass before returning to desktop: preview was not burned invisibly.
        assert_eq!(p.activate_pending(16_000), Some(TITLE_PREVIEW_MS as u32));
        assert!(p.is_active(16_000));
        assert!(p.is_active(21_999));
        // Second call does not double-activate.
        assert_eq!(p.activate_pending(17_000), None);
    }

    #[test]
    fn returning_from_expanded_music_rearms_preview_repeatedly_and_respects_deferral() {
        let mut p = TitlePreview::default();
        // Initial playback shows preview once and expires at 6 s.
        assert_eq!(p.sync(Some(("Song E", "Artist")), 1_000, true, true), Some(TITLE_PREVIEW_MS as u32));
        assert!(p.expire(7_000));
        assert!(!p.is_active(7_000));
        // Unrelated updates on the same track stay compact.
        assert_eq!(p.sync(Some(("Song E", "Artist")), 9_000, true, true), None);
        assert!(!p.is_active(9_000));
        // User opens expanded Music player and collapses back to visible closed island -> fresh 6 s preview.
        p.queue_preview(Some(("Song E", "Artist")), true);
        assert_eq!(p.activate_pending(10_000), Some(TITLE_PREVIEW_MS as u32));
        assert!(p.is_active(10_000));
        assert!(p.is_active(15_999));
        assert!(p.expire(16_000));
        assert!(!p.is_active(16_000));
        // Repeating the open/close cycle arms a fresh preview again even on the same track.
        p.queue_preview(Some(("Song E", "Artist")), true);
        // If closing into Slim/Hidden, it stays pending rather than burning invisibly, then activates when visible.
        assert!(!p.is_active(20_000));
        assert_eq!(p.activate_pending(25_000), Some(TITLE_PREVIEW_MS as u32));
        assert!(p.is_active(25_000));
        assert!(p.is_active(30_999));
        assert!(p.expire(31_000));
        // Paused playback does not queue a stale preview.
        p.sync(None, 32_000, true, true);
        p.queue_preview(None, true);
        assert_eq!(p.activate_pending(33_000), None);
    }

    #[test]
    fn battery_opens_the_notch_tab_or_windows_quick_settings() {
        assert_eq!(dock_opens(true), DockOpens::Notch);
        assert_eq!(dock_opens(false), DockOpens::Windows);
    }

    #[test]
    fn characters_that_come_in_two_are_put_together() {
        let mut half = None;
        assert_eq!(joined(&mut half, u16::from(b'a')), Some('a'));
        assert_eq!(joined(&mut half, 0xD83D), None);
        assert_eq!(joined(&mut half, 0xDC4D), Some('👍'));
        assert_eq!(joined(&mut half, 0xD83D), None);
        assert_eq!(joined(&mut half, u16::from(b'b')), Some('b'));
        assert_eq!(joined(&mut half, 0xDC4D), None);
    }

    #[test]
    fn startup_stages_run_in_order_once_and_cancel_cleanly_on_shutdown() {
        let mut s = StartupStage::PendingCore;
        assert_eq!(s.take_next(), Some(StartupStage::PendingCore));
        assert_eq!(s, StartupStage::PendingServices);
        assert_eq!(s.take_next(), Some(StartupStage::PendingServices));
        assert_eq!(s, StartupStage::Done);
        // Subsequent fires are guaranteed no-ops.
        assert_eq!(s.take_next(), None);
        assert_eq!(s.take_next(), None);

        // Early shutdown before Stage A or Stage B cancels all remaining work.
        let mut early = StartupStage::PendingCore;
        early.cancel();
        assert_eq!(early.take_next(), None);
        let mut mid = StartupStage::PendingServices;
        mid.cancel();
        assert_eq!(mid.take_next(), None);
    }

    #[test]
    fn slim_line_redraws_when_the_music_colour_changes() {
        let (a, b) = (Some(Rgba(1, 2, 3, 255)), Some(Rgba(9, 9, 9, 255)));
        assert!(needs_redraw(SizeClass::Slim, true, a, b));
        assert!(needs_redraw(SizeClass::Slim, true, None, a));
        assert!(!needs_redraw(SizeClass::Slim, true, a, a));
        assert!(needs_redraw(SizeClass::Collapsed, true, a, a));
        assert!(!needs_redraw(SizeClass::Expanded, false, a, b));
    }

    #[test]
    fn last_selected_tab_persists_across_restarts() {
        let f = crate::kept::test_file("last-tab");
        let _ = std::fs::remove_file(&f);
        assert_eq!(load_last_tab(&f), None);
        save_last_tab(&f, PanelId::Clipboard);
        assert_eq!(load_last_tab(&f), Some(PanelId::Clipboard));
        save_last_tab(&f, PanelId::Music);
        assert_eq!(load_last_tab(&f), Some(PanelId::Music));
        let _ = std::fs::remove_file(&f);
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_closed_title_and_lyrics() {
        use crate::ui::painter::shot;
        let theme = crate::config::Theme::default();
        let live = |line: &str| crate::panels::Live {
            art: None,
            color: theme.accent,
            playing: true,
            title: "Evening over the hills, the long version from the summer tour".into(),
            artist: "The Paper Lanterns".into(),
            sung: Some(crate::panels::Sung { line: line.into(), age_ms: 1_000, next_ms: None }),
        };
        let full = RectF { x: 0.0, y: 0.0, w: 350.0, h: 34.0 };
        let area = live_title_area(full);
        shot::take("pill-title", 350, 34, |p| {
            draw_live_title(p, area, &live(""), &theme, true);
        });
        for (name, line) in [("short", "And the lights come on below"), ("long", "And the lights come on below, one by one by one, until the whole valley is awake")] {
            shot::take(&format!("pill-sung-{name}"), 350, 34, |p| {
                draw_sung(p, area, live(line).sung.as_ref().unwrap(), &theme, true);
            });
        }
    }

    /// How much of the pill is free at the left and at the right of the words,
    /// in pixels.
    fn free_beside(time: &str, day: &str, timer: bool, scale: f32) -> (i32, i32) {
        use crate::ui::painter::shot;
        let theme = crate::config::Theme::default();
        let (w, h) = ((148.0 * scale).round() as u32, (30.0 * scale).round() as u32);
        let area = RectF { x: 0.0, y: 0.0, w: 148.0, h: 30.0 };
        let px = shot::drawn(&shot::device(), (w, h), scale, (0, 0), crate::config::Rgba(0, 0, 0, 0xFF), |p| draw_idle_words(p, area, &theme, None, time, day, timer));
        let lit = |x: &u32| (0..h).any(|y| px[((y * w + x) * 4 + 1) as usize] > 60);
        let (left, right) = ((0..w).find(lit).unwrap(), (0..w).rev().find(lit).unwrap());
        (left as i32, (w - 1 - right) as i32)
    }

    #[test]
    fn the_closed_clock_is_in_the_middle_whatever_the_time() {
        for scale in [1.0, 1.25, 1.5, 2.0] {
            for (time, day) in [("11:14 AM", "Fri 25 Dec"), ("08:08 PM", "Wed 30 Sep"), ("1:11 PM", "Fri 1 Jan"), ("20:48", "Mon 28 Dec")] {
                let (left, right) = free_beside(time, day, false, scale);
                assert!((left - right).abs() as f32 <= 2.0 * scale, "{time} {day} at {scale}: {left} and {right}");
            }
        }
    }

    #[test]
    fn a_running_timer_doesnt_make_the_closed_clock_wobble() {
        let left = |t: &str| free_beside("11:14 AM", t, true, 1.25).0;
        assert_eq!(left("4:44"), left("1:11"));
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_closed() {
        let theme = crate::config::Theme::default();
        crate::ui::painter::shot::clear("closed", 160, 30, |p| draw_idle(p, RectF { x: 0.0, y: 0.0, w: 160.0, h: 30.0 }, &theme, None, None));
    }
}