//! The Quick Controls tab, laid out like Windows' quick settings: volume
//! (with the output device) and brightness on the left, pages of
//! tiles on the right. The line underneath has the time, the date, the battery
//! and a settings button. The work runs on a
//! service thread that exists only while the tab is open.

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY;
use windows::Win32::System::SystemInformation::GetTickCount64;

use super::access::AccessItem;
use super::bluetooth;
use super::project::{self, ProjectMode};
use super::service::{ControlAction, ControlsState, DetailKind, Service};
use super::wifi::{JoinError, Secret, Step, WifiNet};
use super::system::{BatteryNote, KEYS_CAST, KEYS_DESKTOP, KEYS_VOICE};
use crate::taskbar::startmenu::PowerAction;
use crate::i18n::{tr, trf};
use crate::config::{Rgba, Theme};
use crate::events::AppEvent;
use crate::layout::RectF;
use crate::panels::{Ctx, Panel, PanelId};
use crate::ui::battery;
use crate::taskbar::startsearch::ink_on;
use crate::ui::field::Field;
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Slider {
    Volume,
    Brightness,
    /// The level of the app in that row of the apps list.
    App(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TileId {
    Wifi,
    Bluetooth,
    Airplane,
    Accessibility,
    EnergySaver,
    LiveCaptions,
    NightLight,
    Hotspot,
    Nearby,
    Cast,
    Project,
    Mic,
    KeepAwake,
    DarkMode,
    VoiceTyping,
    ShowDesktop,
    Lock,
    Sleep,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CtlAction {
    /// A slider's region; dragging it reports `Slide`.
    Slider(Slider),
    /// Dragged to a fraction; `true` when released.
    Slide(Slider, f32, bool),
    SpeakerMute,
    /// The brightness card's screen chip: the next screen.
    SwitchScreen,
    ShowOutputs,
    PickOutput(usize),
    /// Opens or closes the list of apps with their own levels.
    ShowApps,
    /// The tile's switch.
    Toggle(TileId),
    /// The tile's › part, or a tile that opens something.
    More(TileId),
    Page(usize),
    /// A part of the foot: the page that says more.
    Go(&'static str),
    Settings,
    /// Back from an in-island page to the tiles.
    Back,
    Rescan,
    /// The page's "More … settings" link.
    MoreSettings,
    /// The button under an empty page's text (see `detail_help`).
    Help,
    WifiRow(usize),
    /// The password page: its field, showing what is typed, joining.
    KeyField,
    KeyShow,
    KeyJoin,
    BtRow(usize),
    AccessRow(AccessItem),
    ProjectRow(ProjectMode),
    CastRow,
}

/// What sits at the right end of a page row.
#[derive(Clone, Debug, PartialEq)]
pub enum RowControl {
    None,
    Switch(bool),
    Button(&'static str),
}

/// One row of an in-island page (a network, a device, a switch).
#[derive(Clone, Debug, PartialEq)]
pub struct DetailRow {
    pub glyph: char,
    pub title: String,
    pub sub: Option<String>,
    /// Highlighted like Windows' connected or current row.
    pub selected: bool,
    pub control: RowControl,
    pub action: Option<CtlAction>,
}

const WIFI_BARS: [char; 5] = ['\u{E871}', '\u{E872}', '\u{E873}', '\u{E874}', '\u{E701}'];

fn row(glyph: char, title: &str, sub: Option<String>, selected: bool, control: RowControl, action: Option<CtlAction>) -> DetailRow {
    DetailRow { glyph, title: title.to_string(), sub, selected, control, action }
}

fn wifi_rows(st: &ControlsState, pending: Option<&str>) -> Vec<DetailRow> {
    st.networks
        .iter()
        .enumerate()
        .map(|(i, n)| {
            let sub = match (pending == Some(n.ssid.as_str()), n.connected, n.secure) {
                (true, false, _) => tr("Connecting…"),
                (true, true, _) => tr("Working on it…"),
                (_, true, true) => tr("Connected, secured"),
                (_, true, false) => tr("Connected"),
                (_, false, true) => tr("Secured"),
                (_, false, false) => tr("Open network"),
            };
            let button = if n.connected { tr("Disconnect") } else { tr("Connect") };
            let glyph = WIFI_BARS[usize::from(n.bars.min(4))];
            row(glyph, &n.ssid, Some(sub.into()), n.connected, RowControl::Button(button), Some(CtlAction::WifiRow(i)))
        })
        .collect()
}

fn bt_rows(st: &ControlsState, pending: Option<&str>) -> Vec<DetailRow> {
    st.bt_devices
        .iter()
        .enumerate()
        .map(|(i, d)| {
            // The connected device's battery, when it says.
            let battery = st.bt_connected.as_ref().filter(|(name, _)| d.connected && *name == d.name).and_then(|(_, pct)| *pct);
            let sub = if pending == Some(d.address.as_str()) {
                tr("Working on it…").to_string()
            } else if let Some(pct) = battery {
                format!("{} \u{00B7} {pct}%", tr("Connected"))
            } else if d.connected {
                tr("Connected").to_string()
            } else {
                tr("Paired").to_string()
            };
            let glyph = if d.audio { '\u{E7F6}' } else { '\u{E702}' };
            let (control, action) = if d.audio {
                (RowControl::Button(if d.connected { tr("Disconnect") } else { tr("Connect") }), Some(CtlAction::BtRow(i)))
            } else {
                (RowControl::None, None)
            };
            row(glyph, &d.name, Some(sub), d.connected, control, action)
        })
        .collect()
}

fn access_rows(st: &ControlsState) -> Vec<DetailRow> {
    let a = &st.access;
    [
        (AccessItem::Magnifier, '\u{E71E}', tr("Magnifier"), a.magnifier),
        (AccessItem::ColorFilters, '\u{E790}', tr("Color filters"), a.color_filters),
        (AccessItem::Narrator, '\u{ED1E}', tr("Narrator"), a.narrator),
        (AccessItem::MonoAudio, '\u{E767}', tr("Mono audio"), a.mono_audio),
        (AccessItem::LiveCaptions, '\u{ED1E}', tr("Live captions"), a.live_captions),
        (AccessItem::StickyKeys, '\u{E765}', tr("Sticky keys"), a.sticky_keys),
        (AccessItem::VoiceAccess, '\u{E720}', tr("Voice access"), a.voice_access),
    ]
    .into_iter()
    .filter_map(|(item, glyph, title, on)| {
        let on = on?;
        Some(row(glyph, title, None, false, RowControl::Switch(on), Some(CtlAction::AccessRow(item))))
    })
    .collect()
}

fn project_rows(st: &ControlsState) -> Vec<DetailRow> {
    project::ALL
        .into_iter()
        .map(|m| {
            let glyph = match m {
                ProjectMode::PcOnly => '\u{E7F8}',
                ProjectMode::Duplicate => '\u{EBC6}',
                ProjectMode::Extend => '\u{E7F4}',
                ProjectMode::SecondOnly => '\u{E7F4}',
            };
            row(glyph, project::label(m), None, st.project == Some(m), RowControl::None, Some(CtlAction::ProjectRow(m)))
        })
        .collect()
}

fn cast_rows(st: &ControlsState) -> Vec<DetailRow> {
    st.cast_targets.iter().map(|n| row('\u{EC15}', n, None, false, RowControl::None, Some(CtlAction::CastRow))).collect()
}

/// The rows of an in-island page for the current state.
pub fn detail_rows(kind: DetailKind, st: &ControlsState, pending: Option<&str>) -> Vec<DetailRow> {
    match kind {
        DetailKind::Wifi => wifi_rows(st, pending),
        DetailKind::Bluetooth => bt_rows(st, pending),
        DetailKind::Accessibility => access_rows(st),
        DetailKind::Project => project_rows(st),
        DetailKind::Cast => cast_rows(st),
    }
}

fn detail_title(kind: DetailKind) -> &'static str {
    match kind {
        DetailKind::Wifi => tr("Wi-Fi"),
        DetailKind::Bluetooth => tr("Bluetooth"),
        DetailKind::Accessibility => tr("Accessibility"),
        DetailKind::Project => tr("Project"),
        DetailKind::Cast => tr("Cast"),
    }
}

/// (link text, Windows page) for the page's footer.
fn detail_link(kind: DetailKind) -> (&'static str, &'static str) {
    match kind {
        DetailKind::Wifi => (tr("More Wi-Fi settings"), "ms-settings:network-wifi"),
        DetailKind::Bluetooth => (tr("More Bluetooth settings"), "ms-settings:bluetooth"),
        DetailKind::Accessibility => (tr("More accessibility settings"), "ms-settings:easeofaccess"),
        DetailKind::Project | DetailKind::Cast => (tr("More display settings"), "ms-settings:display"),
    }
}

/// What the page says when it has no rows.
fn detail_empty(kind: DetailKind, st: &ControlsState) -> &'static str {
    match kind {
        DetailKind::Bluetooth if !st.list_ready && st.list_slow => {
            tr("Windows hasn't found your Bluetooth devices. If its own Bluetooth page keeps searching too, Windows can look for the problem.")
        }
        DetailKind::Wifi if !st.list_ready => tr("Looking… Windows may ask for your location first"),
        _ if !st.list_ready => tr("Looking…"),
        DetailKind::Wifi if st.wifi == Some(false) => tr("Wi-Fi is off"),
        DetailKind::Wifi => tr("No networks found"),
        DetailKind::Bluetooth if st.bluetooth == Some(false) => tr("Bluetooth is off"),
        DetailKind::Bluetooth => tr("No paired devices"),
        DetailKind::Cast => tr("No wireless displays found"),
        DetailKind::Accessibility | DetailKind::Project => tr("Not available"),
    }
}

/// Windows' troubleshooters, offered when Windows itself is stuck.
const TROUBLESHOOT: &str = "ms-settings:troubleshoot";

/// A button under the empty page's text: (label, Windows page).
fn detail_help(kind: DetailKind, st: &ControlsState) -> Option<(&'static str, &'static str)> {
    (kind == DetailKind::Bluetooth && !st.list_ready && st.list_slow).then_some((tr("Troubleshoot"), TROUBLESHOOT))
}

fn detail_kind_of(id: TileId) -> Option<DetailKind> {
    Some(match id {
        TileId::Wifi => DetailKind::Wifi,
        TileId::Bluetooth => DetailKind::Bluetooth,
        TileId::Accessibility => DetailKind::Accessibility,
        TileId::Project => DetailKind::Project,
        TileId::Cast => DetailKind::Cast,
        _ => return None,
    })
}

/// How a tile looks: on (accent), off, or not on this PC (greyed).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TileState {
    On,
    Off,
    Missing,
}

/// What clicking a tile does.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TileKind {
    /// The whole tile switches.
    Switch,
    /// Left part switches, › opens more (Wi-Fi, Bluetooth).
    Split,
    /// Opens something; `true` draws a ›.
    Open(bool),
}

#[derive(Clone, Debug, PartialEq)]
pub struct TileSpec {
    pub id: TileId,
    pub glyph: char,
    pub label: String,
    pub state: TileState,
    pub kind: TileKind,
}

/// Tiles side by side, and the rows of them on a page: more looked crammed.
const TILE_COLS: usize = 3;
const TILE_ROWS: usize = 2;
/// Slider updates go out at most this often while dragging (~30 Hz).
const SEND_EVERY_MS: u64 = 33;
const GAP: f32 = 8.0;
/// Gap separating the left cards column from the right tile grid.
const SECTION_GAP: f32 = 12.0;
/// The round button or icon at the top of the volume and brightness cards.
const CARD_ICON: f32 = 26.0;
const CARD_GLYPH: f32 = 12.0;
const CARD_PAD: f32 = 8.0;
/// Between the rows inside those cards.
const ROW_GAP: f32 = 5.0;
const BAR_H: f32 = 16.0;
const CHIP_H: f32 = 24.0;
/// The volume card's contents: icon and heading, slider, then the output.
const VOLUME_CARD_H: f32 = CARD_PAD + CARD_ICON + ROW_GAP + BAR_H + ROW_GAP + CHIP_H + CARD_PAD;
/// The brightness card's: icon and heading over its slider.
const BRIGHTNESS_BODY_H: f32 = CARD_ICON + ROW_GAP + BAR_H;
const CARD_RADIUS: f32 = 14.0;
const TILE_RADIUS: f32 = 10.0;
const LABEL_H: f32 = 18.0;
/// A quick tile's button is never taller than this, so a big island keeps
/// short, wide buttons like Windows' quick settings (#57).
const TILE_BTN_MAX_H: f32 = 48.0;
/// Between the rows of tiles (the label sits under each button).
const TILE_ROW_GAP: f32 = 5.0;
/// Never further apart than this, however tall the island is.
const TILE_ROW_GAP_MAX: f32 = 16.0;
/// The line under everything: the time, the date and the battery.
const STRIP_H: f32 = 28.0;
const CHIP_RADIUS: f32 = 10.0;
const FOOT_H: f32 = 22.0;
/// The button under an empty page's text.
const HELP_W: f32 = 120.0;
const HELP_H: f32 = 28.0;
const DOTS_W: f32 = 15.0;
const ROW_H: f32 = 28.0;
const OUTPUT_ROW_H: f32 = 25.0;
const OUTPUT_GAP: f32 = 2.0;
/// An app's row in the apps list: its name over its slider.
const APP_ROW_H: f32 = 38.0;
/// The button beside the output chip that opens the apps list.
const APPS_BTN: f32 = 28.0;
const DETAIL_ROW_H: f32 = 42.0;
const HEAD_H: f32 = 30.0;
const WHEEL_STEP: f32 = 42.0;
const DANGER: Rgba = Rgba(0xFF, 0x45, 0x3A, 0xFF);
const GLYPH_LOCK: char = '\u{E72E}';
const GLYPH_SHOW: char = '\u{E7B3}';
const GLYPH_HIDE: char = '\u{ED1A}';
const ON_ICON: Rgba = Rgba(0x10, 0x10, 0x12, 0xFF);
const GLYPH_MUTE: char = '\u{E74F}';
const GLYPH_VOLUME: [char; 4] = ['\u{E992}', '\u{E993}', '\u{E994}', '\u{E995}'];
const GLYPH_SUN: char = '\u{E706}';
const GLYPH_SWITCH: char = '\u{E8AB}';
/// The brightness card's screen chip.
const SCREEN_CHIP_W: f32 = 96.0;
const SCREEN_CHIP_H: f32 = 22.0;
const GLYPH_SPEAKERS: char = '\u{E7F5}';
const GLYPH_CHEVRON: char = '\u{E76C}';
const GLYPH_BACK: char = '\u{E72B}';
const GLYPH_APPS: char = '\u{E71D}';
const GLYPH_CHECK: char = '\u{E73E}';
const GLYPH_GEAR: char = '\u{E713}';
const GLYPH_REFRESH: char = '\u{E72C}';

/// Whether a slider value goes out now: always on release, otherwise at
/// most every `SEND_EVERY_MS`.
pub fn should_send(last: Option<u64>, now: u64, done: bool) -> bool {
    done || last.is_none_or(|t| now.saturating_sub(t) >= SEND_EVERY_MS)
}

/// A level the user is moving. What Windows reports meanwhile is from a moment
/// ago: taken over, the bar fell back, and the next notch counted from there.
#[derive(Default)]
pub(crate) struct Held<T> {
    touched: Option<u64>,
    heard: Option<T>,
}

/// So long after the last touch Windows' word counts again. A screen takes its
/// time to change, and tells of every step.
pub(crate) const VOLUME_HELD_MS: u64 = 500;
const BRIGHTNESS_HELD_MS: u64 = 1_500;
const HELD_LOOK_MS: u32 = 150;

impl<T: Copy> Held<T> {
    pub(crate) fn touch(&mut self, now: u64) {
        (self.touched, self.heard) = (Some(now), None);
    }

    fn is_held(&self, now: u64, for_ms: u64) -> bool {
        self.touched.is_some_and(|t| now.saturating_sub(t) < for_ms)
    }

    /// Windows reports `v`: what to show now, or None to leave the bar alone.
    pub(crate) fn hear(&mut self, v: T, now: u64, for_ms: u64) -> Option<T> {
        if self.is_held(now, for_ms) {
            self.heard = Some(v);
            return None;
        }
        Some(v)
    }

    /// What was reported last, once the bar has been left alone for long enough.
    fn settle(&mut self, now: u64, for_ms: u64) -> Option<T> {
        if self.touched.is_none() || self.is_held(now, for_ms) {
            return None;
        }
        self.touched = None;
        self.heard.take()
    }
}

/// A fresh state from the service, keeping the value under the pointer so a
/// slider being dragged doesn't jump back.
pub fn merged(mut incoming: ControlsState, dragging: Option<(Slider, f32)>) -> ControlsState {
    match dragging {
        Some((Slider::Volume, v)) => incoming.volume = incoming.volume.map(|(_, m)| (v, m)),
        Some((Slider::Brightness, v)) => incoming.brightness = incoming.brightness.map(|_| v),
        Some((Slider::App(i), v)) => {
            if let Some(a) = incoming.apps.get_mut(i) {
                a.level = v;
            }
        }
        None => {}
    }
    incoming
}

fn switch(v: Option<bool>) -> TileState {
    match v {
        Some(true) => TileState::On,
        Some(false) => TileState::Off,
        None => TileState::Missing,
    }
}

/// The tiles in Windows' order, then Microphone and our own, as the state
/// shows them.
pub fn tiles(st: &ControlsState) -> Vec<TileSpec> {
    let t = |id, glyph, label: &str, state, kind| TileSpec { id, glyph, label: label.to_string(), state, kind };
    let wifi_label = st.wifi_name.as_deref().filter(|_| st.wifi == Some(true)).unwrap_or(tr("Wi-Fi"));
    let mic = match st.mic_muted {
        Some(m) => switch(Some(!m)),
        None => TileState::Missing,
    };
    vec![
        t(TileId::Wifi, '\u{E701}', wifi_label, switch(st.wifi), TileKind::Split),
        t(TileId::Bluetooth, '\u{E702}', &bluetooth::tile_label(st.bluetooth, st.bt_connected.as_ref(), tr("Bluetooth")), switch(st.bluetooth), TileKind::Split),
        t(TileId::Airplane, '\u{E709}', tr("Airplane mode"), switch(st.airplane), TileKind::Switch),
        t(TileId::Accessibility, '\u{E776}', tr("Accessibility"), TileState::Off, TileKind::Open(true)),
        t(TileId::EnergySaver, '\u{EC0A}', tr("Energy saver"), switch(st.energy_saver), TileKind::Switch),
        t(TileId::LiveCaptions, '\u{ED1E}', tr("Live captions"), switch(Some(st.live_captions)), TileKind::Switch),
        t(TileId::NightLight, '\u{E708}', tr("Night light"), switch(st.night_light), TileKind::Switch),
        t(TileId::Hotspot, '\u{E704}', tr("Mobile hotspot"), switch(st.hotspot), TileKind::Switch),
        t(TileId::Nearby, '\u{E72D}', tr("Nearby sharing"), switch(st.nearby), TileKind::Switch),
        t(TileId::Cast, '\u{EC15}', tr("Cast"), TileState::Off, TileKind::Open(true)),
        t(TileId::Project, '\u{EBC6}', tr("Project"), TileState::Off, TileKind::Open(true)),
        t(TileId::Mic, if st.mic_muted == Some(true) { '\u{EC54}' } else { '\u{E720}' }, tr("Microphone"), mic, TileKind::Switch),
        t(TileId::KeepAwake, '\u{EC32}', tr("Keep awake"), switch(Some(st.keep_awake)), TileKind::Switch),
        t(TileId::DarkMode, '\u{E793}', tr("Dark mode"), switch(st.dark_mode), TileKind::Switch),
        t(TileId::VoiceTyping, '\u{F12E}', tr("Voice typing"), TileState::Off, TileKind::Open(false)),
        t(TileId::ShowDesktop, '\u{E7F4}', tr("Show desktop"), TileState::Off, TileKind::Open(false)),
        t(TileId::Lock, PowerAction::Lock.glyph(), tr("Lock"), TileState::Off, TileKind::Open(false)),
        t(TileId::Sleep, '\u{E823}', tr("Sleep"), TileState::Off, TileKind::Open(false)),
    ]
}

/// What this PC doesn't have goes to the end; the rest keeps its order.
fn present_first(mut all: Vec<TileSpec>) -> Vec<TileSpec> {
    all.sort_by_key(|t| t.state == TileState::Missing);
    all
}

/// The service call for flipping a tile, and the new value to show.
fn flip(st: &mut ControlsState, id: TileId) -> Option<ControlAction> {
    fn toggle(v: &mut Option<bool>) -> Option<bool> {
        let on = !(*v)?;
        *v = Some(on);
        Some(on)
    }
    Some(match id {
        TileId::Wifi => ControlAction::Wifi(toggle(&mut st.wifi)?),
        TileId::Bluetooth => ControlAction::Bluetooth(toggle(&mut st.bluetooth)?),
        TileId::Airplane => ControlAction::Airplane(toggle(&mut st.airplane)?),
        TileId::NightLight => ControlAction::NightLight(toggle(&mut st.night_light)?),
        TileId::Hotspot => ControlAction::Hotspot(toggle(&mut st.hotspot)?),
        TileId::Nearby => ControlAction::Nearby(toggle(&mut st.nearby)?),
        TileId::EnergySaver => ControlAction::EnergySaver(toggle(&mut st.energy_saver)?),
        TileId::Mic => ControlAction::MicMute(toggle(&mut st.mic_muted)?),
        TileId::LiveCaptions => {
            st.live_captions = !st.live_captions;
            ControlAction::LiveCaptions(st.live_captions)
        }
        TileId::KeepAwake => {
            st.keep_awake = !st.keep_awake;
            ControlAction::KeepAwake(st.keep_awake)
        }
        TileId::DarkMode => ControlAction::DarkMode(toggle(&mut st.dark_mode)?),
        TileId::Accessibility | TileId::Cast | TileId::Project => return None,
        TileId::VoiceTyping | TileId::ShowDesktop | TileId::Lock | TileId::Sleep => return None,
    })
}

/// What a tile that is neither a switch nor a page does when clicked.
fn at_once(id: TileId) -> Option<ControlAction> {
    Some(match id {
        TileId::VoiceTyping => ControlAction::Keys(KEYS_VOICE),
        TileId::ShowDesktop => ControlAction::Keys(KEYS_DESKTOP),
        TileId::Lock => ControlAction::Power(PowerAction::Lock),
        TileId::Sleep => ControlAction::Power(PowerAction::Sleep),
        _ => return None,
    })
}

fn percent(v: f32) -> String {
    format!("{}%", (v.clamp(0.0, 1.0) * 100.0).round() as i32)
}

pub(crate) fn volume_glyph(level: f32, muted: bool) -> char {
    if muted || level <= 0.0 {
        return GLYPH_MUTE;
    }
    GLYPH_VOLUME[((level * 3.0).ceil() as usize).min(3)]
}

fn tick_ms() -> u64 {
    unsafe { GetTickCount64() }
}

fn fade(c: Rgba, a: u8) -> Rgba {
    Rgba(c.0, c.1, c.2, a)
}
fn lerp_u8(a: u8, b: u8, t: f32) -> u8 {
    (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round().clamp(0.0, 255.0) as u8
}

fn lerp_rgba(a: Rgba, b: Rgba, t: f32) -> Rgba {
    Rgba(lerp_u8(a.0, b.0, t), lerp_u8(a.1, b.1, t), lerp_u8(a.2, b.2, t), lerp_u8(a.3, b.3, t))
}

fn contains(r: RectF, x: f32, y: f32) -> bool {
    x >= r.x && x <= r.x + r.w && y >= r.y && y <= r.y + r.h
}

/// "3 h 10 min", "Charging", or nothing when Windows doesn't know.
fn battery_text(note: BatteryNote) -> Option<String> {
    match note {
        BatteryNote::None => None,
        BatteryNote::Left(m) if m < 60 => Some(trf("{} min", &[&m])),
        BatteryNote::Left(m) => Some(trf("{} h {} min", &[&(m / 60), &(m % 60)])),
        BatteryNote::Charging => Some(tr("Charging").into()),
        BatteryNote::PluggedIn => Some(tr("Plugged in").into()),
    }
}

fn pages(n: usize, per_page: usize) -> usize {
    n.div_ceil(per_page.max(1)).max(1)
}

/// The page that asks for a network's password. What is typed is only here
/// and goes to Windows, which keeps it.
struct KeyPage {
    net: WifiNet,
    field: Field,
    /// Shown as typed, not as dots.
    shown: bool,
    /// The last try had the wrong one, and when that was said.
    wrong: Option<u64>,
}

/// A network being joined, as its page shows it.
struct Joining {
    net: WifiNet,
    since: u64,
    step: Step,
    stepped: u64,
    /// When it let us in. The page stays a moment to say so.
    done: Option<u64>,
}

/// So long "Connected" shows, and after so long a try is called slow.
const JOINED_MS: u64 = 1_300;
const SLOW_JOIN_MS: u64 = 8_000;
/// How long the field shakes its head at a wrong password.
const SHAKE_MS: u64 = 380;

/// How far the field is to the side `t` ms after a wrong password.
fn shake(t: u64) -> f32 {
    let k = t as f32 / SHAKE_MS as f32;
    if k >= 1.0 { 0.0 } else { (k * 3.0 * std::f32::consts::TAU).sin() * 6.0 * (1.0 - k) * (1.0 - k) }
}

/// How bright the three arcs of the sign are (0..=1). As many are lit as the
/// steps that are done; the next one breathes. Once in, the rest follow one another.
fn arcs(step: Step, since_step: u64, done: Option<u64>, moving: bool) -> [f32; 3] {
    const LIGHT_MS: f32 = 240.0;
    let reached = step as usize;
    std::array::from_fn(|i| {
        if let Some(t) = done {
            let from = if i < reached { 1.0 } else { 0.0 };
            let wait = (i.saturating_sub(reached) * 90) as f32;
            return if moving { ((t as f32 - wait) / LIGHT_MS).clamp(from, 1.0) } else { 1.0 };
        }
        match i {
            i if i < reached => 1.0,
            i if i == reached && moving => 0.3 + 0.55 * (0.5 - 0.5 * (since_step as f32 / 1_100.0 * std::f32::consts::TAU).cos()),
            i if i == reached => 0.6,
            _ => 0.0,
        }
    })
}

impl KeyPage {
    fn secret(&self) -> Option<Secret> {
        Secret::new(&self.field.text, self.net.lock)
    }
}

pub struct ControlsPanel {
    key_page: Option<KeyPage>,
    /// The network being joined, and why the last one wasn't.
    joining: Option<Joining>,
    /// Its page is open.
    join_shown: bool,
    not_joined: Option<String>,
    /// The mouse button went down in the field.
    in_field: bool,
    service: Option<Service>,
    state: Option<ControlsState>,
    dragging: Option<(Slider, f32)>,
    last_send: Option<u64>,
    outputs_open: bool,
    outputs_scroll: f32,
    apps_open: bool,
    apps_scroll: f32,
    over_left: bool,
    left_end_x: f32,
    vol_rect: RectF,
    bright_rect: RectF,
    hover_pt: (f32, f32),
    tile_mix: std::collections::HashMap<TileId, f32>,
    last_anim: Option<std::time::Instant>,
    animating: bool,
    vol_vis: Option<f32>,
 bright_vis: Option<f32>,
 pending_vol: Option<f32>,
 pending_bright: Option<f32>,
    vol_held: Held<(f32, bool)>,
    bright_held: Held<f32>,
    page: usize,
    page_scroll: Option<f32>,
    page_h: f32,
    per_page: usize,
    glide_req: Option<crate::ui::glide::Request>,
    /// Interactive press targets recorded during the last draw (split tiles,
    /// Project cards, and submenu controls) for tactile pressed feedback.
    press_targets: Vec<(RectF, CtlAction)>,
    /// Currently pressed control: `(rect, action, pointer_inside)`.
    pressed: Option<(RectF, CtlAction, bool)>,
    /// Cached ordered tile specs, rebuilt only when `state` changes so scroll
    /// frames allocate zero `Vec`/`String` objects.
    cached_tiles: Vec<TileSpec>,
    tiles_dirty: bool,
    detail: Option<DetailKind>,
    detail_scroll: f32,
    pending: Option<String>,
}

impl ControlsPanel {
    pub fn new() -> Self {
        ControlsPanel {
            key_page: None,
            joining: None,
            join_shown: false,
            not_joined: None,
            in_field: false,
            vol_vis: None,
         bright_vis: None,
         pending_vol: None,
         pending_bright: None,
            vol_held: Held::default(),
            bright_held: Held::default(),
            service: None,
            state: None,
            dragging: None,
            last_send: None,
            outputs_open: false,
            outputs_scroll: 0.0,
            apps_open: false,
            apps_scroll: 0.0,
            over_left: false,
            left_end_x: 0.0,
            vol_rect: RectF::default(),
            bright_rect: RectF::default(),
            hover_pt: (0.0, 0.0),
            tile_mix: std::collections::HashMap::new(),
            last_anim: None,
            animating: false,
            page: 0,
            page_scroll: None,
            page_h: 0.0,
            per_page: TILE_COLS * TILE_ROWS,
            glide_req: None,
            press_targets: Vec::new(),
            pressed: None,
            cached_tiles: Vec::new(),
            tiles_dirty: true,
            detail: None,
            detail_scroll: 0.0,
            pending: None,
        }
    }

    fn act(&self, a: ControlAction) {
        if let Some(s) = &self.service {
            s.act(a);
        }
    }

    fn slide(&mut self, s: Slider, f: f32, done: bool) -> bool {
        let Some(st) = &mut self.state else { return false };
        let action = match s {
            Slider::Volume => match st.volume {
                Some((_, muted)) => {
                    st.volume = Some((f, muted && f <= 0.0));
                    self.vol_held.touch(tick_ms());
                    ControlAction::Volume(f)
                }
                None => return false,
            },
            Slider::Brightness if st.brightness.is_none() => return false,
            Slider::Brightness => {
                st.brightness = Some(f);
                self.bright_held.touch(tick_ms());
                ControlAction::Brightness(f)
            }
            Slider::App(i) => {
                let Some(a) = st.apps.get_mut(i) else { return false };
                (a.level, a.muted) = (f, a.muted && f <= 0.0);
                ControlAction::AppVolume(a.key.clone(), f)
            }
        };
        self.dragging = (!done).then_some((s, f));
        let now = tick_ms();
        if should_send(self.last_send, now, done) {
            self.act(action);
            self.last_send = if done { None } else { Some(now) };
        }
        true
    }

    fn pick_output(&mut self, i: usize) -> bool {
        self.outputs_open = false;
        let Some(st) = &mut self.state else { return true };
        let Some(id) = st.outputs.get(i).map(|o| o.id.clone()) else { return true };
        for (n, o) in st.outputs.iter_mut().enumerate() {
            o.default = n == i;
        }
        self.act(ControlAction::OutputDevice(id));
        true
    }
    fn step_anim(&mut self, st: &ControlsState, tile_specs: &[TileSpec]) {
     let now = std::time::Instant::now();
     let dt = if self.animating {
         self.last_anim.map_or(0.008, |t| now.duration_since(t).as_secs_f32()).clamp(0.0, 0.05)
     } else {
         0.008
     };
     self.last_anim = Some(now);
     let tile_step = 1.0 - (-10.0 * dt).exp();
     let slider_step = 1.0 - (-14.0 * dt).exp();
     self.animating = false;

     // Smooth tile on/off color fade
     for t in tile_specs {
         let target = if t.state == TileState::On { 1.0 } else { 0.0 };
         let v = self.tile_mix.entry(t.id).or_insert(target);
         if (*v - target).abs() > 0.005 {
             *v += (target - *v) * tile_step;
             if (*v - target).abs() <= 0.005 {
                 *v = target;
             } else {
                 self.animating = true;
             }
         }
     }

     // Smooth Volume slider glide
     if let Some((target, _)) = st.volume {
         if matches!(self.dragging, Some((Slider::Volume, _))) {
             self.vol_vis = Some(target);
         } else {
             let v = self.vol_vis.get_or_insert(target);
             if (*v - target).abs() > 0.002 {
                 *v += (target - *v) * slider_step;
                 if (*v - target).abs() <= 0.002 {
                     *v = target;
                 } else {
                     self.animating = true;
                 }
             }
         }
     }

     // Smooth Brightness slider glide
     if let Some(target) = st.brightness {
         if matches!(self.dragging, Some((Slider::Brightness, _))) {
             self.bright_vis = Some(target);
         } else {
             let v = self.bright_vis.get_or_insert(target);
             if (*v - target).abs() > 0.002 {
                 *v += (target - *v) * slider_step;
                 if (*v - target).abs() <= 0.002 {
                     *v = target;
                 } else {
                     self.animating = true;
                 }
             }
         }
     }

     // Flush throttled wheel updates once 33ms has elapsed
     let tick = tick_ms();
     if let Some(v) = self.pending_vol {
         if should_send(self.last_send, tick, false) {
             self.act(ControlAction::Volume(v));
             self.last_send = Some(tick);
             self.pending_vol = None;
         } else {
             self.animating = true;
         }
     }
     if let Some(b) = self.pending_bright {
         if should_send(self.last_send, tick, false) {
             self.act(ControlAction::Brightness(b));
             self.last_send = Some(tick);
             self.pending_bright = None;
         } else {
             self.animating = true;
         }
     }
 }

    fn draw_volume(&self, p: &mut Painter, r: RectF, st: &ControlsState, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        card(p, r);
        let (level, muted) = st.volume.unwrap_or((0.0, false));
        let has = st.volume.is_some();
        let btn = RectF { x: r.x + CARD_PAD, y: r.y + CARD_PAD, w: CARD_ICON, h: CARD_ICON };
        let (bg, fg) = if muted { (fade(DANGER, 0x38), DANGER) } else { (fade(theme.text, 0x18), theme.text) };
        p.round_rect(btn, CARD_ICON / 2.0, bg);
        p.icon(volume_glyph(level, muted), btn, CARD_GLYPH, fg);
        if has {
            hits.push(HitRegion { rect: btn, action: Action::Ctl(CtlAction::SpeakerMute), drag: false });
        }
        heading(p, r, btn, tr("Volume"), has.then(|| percent(level)).as_deref());
        let bar = RectF { x: r.x + 14.0, y: btn.y + btn.h + ROW_GAP, w: r.w - 28.0, h: BAR_H };
        draw_slider(p, bar, self.vol_vis.unwrap_or(level), has && !muted, Slider::Volume, has, hits);
        let chip = RectF { x: r.x + CARD_PAD, y: bar.y + bar.h + ROW_GAP, w: r.w - 2.0 * CARD_PAD - APPS_BTN - 6.0, h: CHIP_H };
        if chip.y + chip.h > r.y + r.h {
            return;
        }
        let apps = RectF { x: chip.x + chip.w + 6.0, w: APPS_BTN, ..chip };
        p.round_rect(apps, 12.0, fade(theme.text, 0x10));
        p.round_rect_stroke(apps, 12.0, 1.0, Rgba(0xFF, 0xFF, 0xFF, 0x14));
        p.icon(GLYPH_APPS, apps, 11.0, theme.subtext);
        hits.push(HitRegion { rect: apps, action: Action::Ctl(CtlAction::ShowApps), drag: false });
        let name = st.outputs.iter().find(|o| o.default).map_or(tr("No output device"), |o| o.name.as_str());
        p.round_rect(chip, 12.0, fade(theme.text, 0x10));
        p.round_rect_stroke(chip, 12.0, 1.0, Rgba(0xFF, 0xFF, 0xFF, 0x14));
        p.icon(GLYPH_SPEAKERS, RectF { w: 26.0, ..chip }, 11.0, theme.subtext);
        let t = TextStyle { size: 11.5, color: theme.subtext, ..TextStyle::default() };
        p.text(name, RectF { x: chip.x + 26.0, w: chip.w - 50.0, ..chip }, &t);
        if st.outputs.len() > 1 {
            p.icon(GLYPH_CHEVRON, RectF { x: chip.x + chip.w - 24.0, w: 20.0, ..chip }, 9.0, theme.subtext);
            hits.push(HitRegion { rect: chip, action: Action::Ctl(CtlAction::ShowOutputs), drag: false });
        }
    }

    fn draw_brightness(&self, p: &mut Painter, r: RectF, st: &ControlsState, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        card(p, r);
        let has = st.brightness.is_some();
        let level = st.brightness.unwrap_or(0.0);
        // Halfway down the card, never above its padding.
        let top = r.y + ((r.h - BRIGHTNESS_BODY_H) / 2.0).max(CARD_PAD).floor();
        let ico = RectF { x: r.x + CARD_PAD, y: top, w: CARD_ICON, h: CARD_ICON };
        p.round_rect(ico, CARD_ICON / 2.0, fade(theme.text, 0x18));
        p.icon(GLYPH_SUN, ico, CARD_GLYPH, if has { theme.text } else { theme.subtext });
        // With more than one screen, a chip in the percentage's place names
        // the one the slider changes; a click goes on to the next (#36).
        match st.screen.filter(|_| st.screens > 1) {
            Some(screen) => {
                heading(p, r, ico, tr("Brightness"), None);
                let chip = screen_chip(r, ico);
                p.round_rect(chip, SCREEN_CHIP_H / 2.0, fade(theme.text, 0x10));
                let t = TextStyle { size: 11.0, color: theme.subtext, ..TextStyle::default() };
                p.text(&screen_name(screen), RectF { x: chip.x + 9.0, w: chip.w - 30.0, ..chip }, &t);
                p.icon(GLYPH_SWITCH, RectF { x: chip.x + chip.w - 22.0, w: 16.0, ..chip }, 10.0, theme.subtext);
                hits.push(HitRegion { rect: chip, action: Action::Ctl(CtlAction::SwitchScreen), drag: false });
            }
            None => heading(p, r, ico, tr("Brightness"), has.then(|| percent(level)).as_deref()),
        }
        let bar = RectF { x: r.x + 14.0, y: ico.y + ico.h + ROW_GAP, w: r.w - 28.0, h: BAR_H };
        if has {
            draw_slider(p, bar, self.bright_vis.unwrap_or(level), true, Slider::Brightness, true, hits);
        } else {
            let t = TextStyle { size: 11.5, color: theme.subtext, ..TextStyle::default() };
            p.text(tr("Not adjustable on this screen"), bar, &t);
        }
    }

    fn draw_outputs(&mut self, p: &mut Painter, r: RectF, st: &ControlsState, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        card(p, r);
        let head = RectF { x: r.x + 8.0, y: r.y + 5.0, w: r.w - 16.0, h: 24.0 };
        p.icon(GLYPH_BACK, RectF { w: 24.0, ..head }, 11.0, theme.text);
        let t = TextStyle { size: 12.5, weight: 700, color: theme.text, ..TextStyle::default() };
        p.text(tr("Sound output"), RectF { x: head.x + 28.0, w: head.w - 28.0, ..head }, &t);
        hits.push(HitRegion { rect: head, action: Action::Ctl(CtlAction::ShowOutputs), drag: false });
        let list_y = head.y + head.h + 3.0;
        let list = RectF { x: r.x + 6.0, y: list_y, w: r.w - 12.0, h: (r.y + r.h - 4.0 - list_y).max(0.0) };
        let step = OUTPUT_ROW_H + OUTPUT_GAP;
        let total = if st.outputs.is_empty() { 0.0 } else { st.outputs.len() as f32 * step - OUTPUT_GAP };
        self.outputs_scroll = self.outputs_scroll.clamp(0.0, (total - list.h).max(0.0));
        crate::ui::scroll::report(list, self.outputs_scroll, total, false, WHEEL_STEP);
        let first_hit = hits.len();
        p.push_clip(list);
        let mut y = list.y - self.outputs_scroll;
        for (i, o) in st.outputs.iter().enumerate() {
            let row = RectF { x: list.x, y, w: list.w, h: OUTPUT_ROW_H };
            if row.y + row.h >= list.y && row.y <= list.y + list.h {
                if o.default {
                    p.round_rect(row, 9.0, fade(theme.accent, 0x30));
                }
                let s = TextStyle { size: 12.0, weight: if o.default { 600 } else { 400 }, color: theme.text, ..TextStyle::default() };
                p.text(&o.name, RectF { x: row.x + 10.0, w: row.w - 38.0, ..row }, &s);
                if o.default {
                    p.icon(GLYPH_CHECK, RectF { x: row.x + row.w - 28.0, w: 24.0, ..row }, 11.0, theme.accent);
                }
                hits.push(HitRegion { rect: row, action: Action::Ctl(CtlAction::PickOutput(i)), drag: false });
            }
            y += step;
        }
        p.pop_clip();
        clip_hits(hits, first_hit, list);
    }

    /// Each app playing sound, with its own level (in place of the cards).
    fn draw_apps(&mut self, p: &mut Painter, r: RectF, st: &ControlsState, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        card(p, r);
        let head = RectF { x: r.x + 8.0, y: r.y + 6.0, w: r.w - 16.0, h: 26.0 };
        p.icon(GLYPH_BACK, RectF { w: 24.0, ..head }, 11.0, theme.text);
        let t = TextStyle { size: 12.5, weight: 700, color: theme.text, ..TextStyle::default() };
        p.text(tr("Volume per app"), RectF { x: head.x + 28.0, w: head.w - 28.0, ..head }, &t);
        hits.push(HitRegion { rect: head, action: Action::Ctl(CtlAction::ShowApps), drag: false });
        let body = RectF { x: r.x + 14.0, y: head.y + head.h + 4.0, w: r.w - 28.0, h: (r.h - head.h - 14.0).max(0.0) };
        if st.apps.is_empty() {
            let t = TextStyle { size: 11.5, color: theme.subtext, ..TextStyle::default() };
            return p.text(tr("No app is playing sound"), RectF { h: ROW_H, ..body }, &t);
        }
        let total = st.apps.len() as f32 * APP_ROW_H;
        self.apps_scroll = self.apps_scroll.clamp(0.0, (total - body.h).max(0.0));
        crate::ui::scroll::report(RectF { x: r.x + 4.0, w: r.w - 8.0, ..body }, self.apps_scroll, total, false, WHEEL_STEP);
        let name = TextStyle { size: 11.5, color: theme.text, ..TextStyle::default() };
        let first_hit = hits.len();
        p.push_clip(RectF { x: r.x + 4.0, w: r.w - 8.0, ..body });
        let mut y = body.y - self.apps_scroll;
        for (i, a) in st.apps.iter().enumerate() {
            if y + APP_ROW_H >= body.y && y <= body.y + body.h {
                p.text_smooth(&a.name, RectF { x: body.x, y, w: body.w, h: 16.0 }, &name);
                let bar = RectF { x: body.x, y: y + 17.0, w: body.w, h: 16.0 };
                draw_slider(p, bar, a.level, !a.muted, Slider::App(i), true, hits);
            }
            y += APP_ROW_H;
        }
        p.pop_clip();
        clip_hits(hits, first_hit, body);
    }

    /// The time, the date and the battery, along the bottom.
    fn draw_strip(&self, p: &mut Painter, r: RectF, st: &ControlsState, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let mut part = |p: &mut Painter, rect: RectF, a: CtlAction| {
            p.light_as(rect, CHIP_RADIUS);
            hits.push(HitRegion { rect, action: Action::Ctl(a), drag: false });
        };
        let gear = RectF { x: r.x + r.w - r.h, w: r.h, ..r };
        chip(p, gear);
        p.icon(GLYPH_GEAR, gear, 13.0, theme.text);
        part(p, gear, CtlAction::Settings);
        let r = RectF { w: r.w - r.h - GAP, ..r };
        // What went wrong takes the place of the rest for a moment.
        if let Some(e) = &st.error {
            let t = TextStyle { size: 11.5, color: DANGER, ..TextStyle::default() };
            return p.text(tr(e), RectF { x: r.x + CARD_PAD, w: r.w - 2.0 * CARD_PAD, ..r }, &t);
        }
        let quiet = TextStyle { size: 12.0, color: theme.subtext, ..TextStyle::default() };
        let strong = TextStyle { size: 12.0, weight: 600, color: theme.text, ..TextStyle::default() };

        let (time, day) = &st.clock;
        let big = TextStyle { size: 16.0, ..strong.clone() };
        let (time_w, day_w) = (p.text_width(time, &big).ceil() + 1.0, p.text_width(day, &quiet).ceil() + 1.0);
        let x = r.x + CARD_PAD;
        p.text(time, RectF { x, w: time_w, ..r }, &big);
        p.text(day, RectF { x: x + time_w + GAP, y: r.y + 1.0, w: day_w, ..r }, &quiet);
        let clock = RectF { w: time_w + GAP + day_w + 2.0 * CARD_PAD, ..r };
        part(p, clock, CtlAction::Go("ms-settings:dateandtime"));

        // From the right: what there is to say about the battery, its level
        // and the battery itself.
        let Some((pct, plugged)) = st.battery else { return };
        let level = format!("{pct}%");
        let level_w = p.text_width(&level, &strong).ceil() + 1.0;
        let bare = 2.0 * CARD_PAD + battery::WIDTH + 6.0 + level_w;
        let note = battery_text(st.battery_note).map(|n| (p.text_width(&n, &quiet).ceil() + 1.0, n));
        // Only whole: "3 h 1…" would be wrong.
        let note = note.filter(|(w, _)| clock.w + GAP + bare + 6.0 + w <= r.w);
        let w = bare + note.as_ref().map_or(0.0, |(w, _)| w + 6.0);
        let cell = RectF { x: r.x + r.w - w, w, ..r };
        let x = cell.x + CARD_PAD;
        battery::draw(p, RectF { x, w: battery::WIDTH, ..r }, pct, plugged);
        let x = x + battery::WIDTH + 6.0;
        p.text(&level, RectF { x, w: level_w, ..r }, &strong);
        if let Some((w, note)) = note {
            p.text(&note, RectF { x: x + level_w + 6.0, w, ..r }, &quiet);
        }
        part(p, cell, CtlAction::Go("ms-settings:powersleep"));
    }

    fn open_detail(&mut self, kind: DetailKind) -> bool {
        self.detail = Some(kind);
        self.detail_scroll = 0.0;
        self.pending = None;
        self.not_joined = None;
        self.act(ControlAction::Detail(Some(kind)));
        true
    }

    /// Asks for a network's password. A click has led here, so the keyboard comes too.
    fn ask_key(&mut self, net: WifiNet, wrong: bool, hwnd: HWND) {
        self.close_key();
        let mut field = Field::default();
        field.focus(hwnd);
        self.key_page = Some(KeyPage { net, field, shown: false, wrong: wrong.then(tick_ms) });
    }

    fn close_key(&mut self) -> bool {
        let Some(mut k) = self.key_page.take() else { return false };
        k.field.release();
        true
    }

    fn join(&mut self, net: WifiNet, key: Option<Secret>) {
        let now = tick_ms();
        self.joining = Some(Joining { net: net.clone(), since: now, step: Step::default(), stepped: now, done: None });
        self.join_shown = true;
        self.not_joined = None;
        self.act(ControlAction::WifiConnect(net, key));
    }

    /// The network that is being joined right now.
    fn on_its_way(&self) -> Option<&str> {
        self.joining.as_ref().filter(|j| j.done.is_none()).map(|j| j.net.ssid.as_str())
    }

    /// With the password typed, if it can be one. One try at a time.
    fn join_typed(&mut self) -> bool {
        let free = self.on_its_way().is_none();
        let Some(k) = self.key_page.as_mut().filter(|_| free) else { return false };
        let Some(key) = k.secret() else { return false };
        k.wrong = None;
        let net = k.net.clone();
        self.join(net, Some(key));
        true
    }

    fn click_network(&mut self, i: usize, hwnd: HWND) -> bool {
        let Some(n) = self.state.as_ref().and_then(|st| st.networks.get(i)).cloned() else { return false };
        if n.connected {
            self.pending = Some(n.ssid);
            self.act(ControlAction::WifiDisconnect);
        } else if self.on_its_way().is_some() {
            return false;
        } else if n.lock.takes_password() && !n.saved {
            self.ask_key(n, false, hwnd);
        } else {
            self.join(n, None);
        }
        true
    }

    /// A try to join is over.
    fn joined(&mut self, net: &WifiNet, done: &Result<(), JoinError>, hwnd: HWND) {
        if self.on_its_way() != Some(&net.ssid) {
            return;
        }
        match (&mut self.joining, done.is_ok()) {
            (Some(j), true) => j.done = Some(tick_ms()),
            _ => self.joining = None,
        }
        let asking = self.key_page.as_ref().is_some_and(|k| k.net.ssid == net.ssid);
        match done {
            Ok(()) if asking => {
                self.close_key();
            }
            Ok(()) => {}
            Err(JoinError::Password) if asking => {
                if let Some(k) = &mut self.key_page {
                    // Marked, so that it can be typed anew, or only put right.
                    k.wrong = Some(tick_ms());
                    k.field.select_all();
                }
            }
            // The saved one no longer opens it.
            Err(JoinError::Password) if self.detail == Some(DetailKind::Wifi) && self.key_page.is_none() => self.ask_key(net.clone(), true, hwnd),
            Err(JoinError::Password | JoinError::AskWindows) => {}
            Err(JoinError::Said(e)) => self.not_joined = Some(e.clone()),
        }
        if self.detail == Some(DetailKind::Wifi) {
            self.act(ControlAction::Rescan);
        }
    }

    fn close_detail(&mut self) -> bool {
        // One page at a time: from joining or the password back to the list.
        // A try that is on its way goes on; the list says so.
        let joining = std::mem::replace(&mut self.join_shown, false) && self.joining.is_some();
        if self.close_key() || joining {
            self.not_joined = None;
            return true;
        }
        self.detail = None;
        self.pending = None;
        self.act(ControlAction::Detail(None));
        true
    }

    /// A row click on an in-island page.
    fn row_action(&mut self, a: &CtlAction) -> bool {
        let Some(st) = &mut self.state else { return false };
        let out = match a {
            CtlAction::BtRow(i) => st.bt_devices.get(*i).filter(|d| d.audio).map(|d| {
                self.pending = Some(d.address.clone());
                ControlAction::BtConnect(d.address.clone(), !d.connected)
            }),
            CtlAction::AccessRow(item) => {
                let a = &mut st.access;
                let slot = match item {
                    AccessItem::Magnifier => &mut a.magnifier,
                    AccessItem::ColorFilters => &mut a.color_filters,
                    AccessItem::Narrator => &mut a.narrator,
                    AccessItem::MonoAudio => &mut a.mono_audio,
                    AccessItem::LiveCaptions => &mut a.live_captions,
                    AccessItem::StickyKeys => &mut a.sticky_keys,
                    AccessItem::VoiceAccess => &mut a.voice_access,
                };
                slot.map(|on| {
                    *slot = Some(!on);
                    ControlAction::Access(*item, !on)
                })
            }
            CtlAction::ProjectRow(m) => {
                st.project = Some(*m);
                Some(ControlAction::Project(*m))
            }
            CtlAction::CastRow => Some(ControlAction::Keys(KEYS_CAST)),
            _ => None,
        };
        match out {
            Some(c) => {
                self.act(c);
                true
            }
            None => false,
        }
    }

    fn draw_detail(&mut self, p: &mut Painter, area: RectF, kind: DetailKind, st: &ControlsState, hits: &mut Vec<HitRegion>) {
        if kind == DetailKind::Project {
            return self.draw_project_detail(p, area, st, hits);
        }
        let theme = p.theme.clone();
        let dark = theme.text.0 > 0x80;
        let head = RectF { h: HEAD_H, ..area };
        let back = RectF { w: 30.0, ..head };
        let back_pressed = self.is_pressed(&CtlAction::Back);
        p.round_rect(back, 10.0, fade(theme.text, if back_pressed { 0x1A } else { 0x10 }));
        p.round_rect_stroke(back, 10.0, 1.0, if dark { Rgba(0xFF, 0xFF, 0xFF, 0x1A) } else { Rgba(0x00, 0x00, 0x00, 0x14) });
        p.icon(GLYPH_BACK, back, 11.0, theme.text);
        self.press_targets.push((back, CtlAction::Back));
        hits.push(HitRegion { rect: back, action: Action::Ctl(CtlAction::Back), drag: false });
        let t = TextStyle { size: 13.5, weight: 700, color: theme.text, ..TextStyle::default() };
        // "Connected" has been said for long enough.
        if self.joining.as_ref().and_then(|j| j.done).is_some_and(|at| tick_ms().saturating_sub(at) >= JOINED_MS) {
            self.joining = None;
            self.join_shown = false;
        }
        let joining = self.joining.as_ref().filter(|_| self.join_shown && kind == DetailKind::Wifi);
        let asking = joining.map(|j| &j.net).or(self.key_page.as_ref().map(|k| &k.net)).map(|n| n.ssid.as_str());
        p.text(asking.unwrap_or(detail_title(kind)), RectF { x: head.x + 40.0, w: if asking.is_some() { head.w - 48.0 } else { 200.0 }, ..head }, &t);
        let radio = match kind {
            _ if asking.is_some() => None,
            DetailKind::Wifi => Some((TileId::Wifi, st.wifi)),
            DetailKind::Bluetooth => Some((TileId::Bluetooth, st.bluetooth)),
            _ => None,
        };
        if let Some((id, Some(on))) = radio {
            let sw = RectF { x: head.x + head.w - 44.0, y: head.y + 5.0, w: 40.0, h: 20.0 };
            draw_switch(p, sw, on);
            hits.push(HitRegion { rect: sw, action: Action::Ctl(CtlAction::Toggle(id)), drag: false });
        }

        let foot = RectF { y: area.y + area.h - FOOT_H, h: FOOT_H, ..area };
        let (link, _) = detail_link(kind);
        let lt = TextStyle { size: 12.0, color: theme.text, ..TextStyle::default() };
        let lr = RectF { x: foot.x + 4.0, w: (p.text_width(link, &lt).ceil() + 4.0).min(foot.w * 0.6), ..foot };
        p.text(link, lr, &lt);
        hits.push(HitRegion { rect: lr, action: Action::Ctl(CtlAction::MoreSettings), drag: false });
        let page = RectF { y: head.y + head.h, h: foot.y - head.y - head.h, ..area };
        if let Some(j) = joining {
            return draw_joining(p, page, j);
        }
        if let Some(k) = &self.key_page {
            return draw_key_page(p, page, k, self.not_joined.as_deref(), hits);
        }
        if let Some(e) = self.not_joined.as_ref().or(st.error.as_ref()) {
            let et = TextStyle { size: 11.0, color: DANGER, align: Align::Right, ..TextStyle::default() };
            let x = lr.x + lr.w + 12.0;
            p.text(tr(e), RectF { x, w: foot.x + foot.w - 36.0 - x, ..foot }, &et);
        }
        if matches!(kind, DetailKind::Wifi | DetailKind::Bluetooth | DetailKind::Cast) {
            let rr = RectF { x: foot.x + foot.w - 26.0, w: 26.0, ..foot };
            p.icon(GLYPH_REFRESH, rr, 12.0, theme.subtext);
            hits.push(HitRegion { rect: rr, action: Action::Ctl(CtlAction::Rescan), drag: false });
        }

        let list = RectF { y: head.y + head.h + 8.0, h: foot.y - head.y - head.h - 14.0, ..area };
        let rows = detail_rows(kind, st, self.on_its_way().filter(|_| kind == DetailKind::Wifi).or(self.pending.as_deref()));
        if rows.is_empty() {
            let et = TextStyle { size: 12.5, color: theme.subtext, align: Align::Center, ellipsis: false, ..TextStyle::default() };
            let Some((label, _)) = detail_help(kind, st) else { return p.text(detail_empty(kind, st), list, &et) };
            let words = RectF { x: list.x + 24.0, w: list.w - 48.0, h: list.h - HELP_H - 8.0, ..list };
            p.text(detail_empty(kind, st), words, &et);
            let help = TextStyle { size: 12.0, weight: 600, color: theme.text, align: Align::Center, ..TextStyle::default() };
            let w = (p.text_width(label, &help).ceil() + 32.0).clamp(HELP_W, list.w);
            let b = RectF { x: list.x + (list.w - w) / 2.0, y: words.y + words.h, w, h: HELP_H };
            p.round_rect(b, HELP_H / 2.0, fade(theme.text, 0x18));
            p.text(label, b, &help);
            hits.push(HitRegion { rect: b, action: Action::Ctl(CtlAction::Help), drag: false });
            return;
        }
        let total = if rows.is_empty() { 0.0 } else { rows.len() as f32 * (DETAIL_ROW_H + 4.0) - 4.0 };
        self.detail_scroll = self.detail_scroll.clamp(0.0, (total - list.h).max(0.0));
        // Place the thin scrollbar cleanly in the outer right gutter (10 DIP outside
        // the row cards inside PANEL_INSET) so it never crowds or grabs row buttons.
        let scroll_view = RectF { w: list.w + 10.0, ..list };
        crate::ui::scroll::report(scroll_view, self.detail_scroll, total, false, WHEEL_STEP);
        let first_hit = hits.len();
        // Expand horizontal clip by 1 DIP so 1px row borders never clip at fractional DPI
        // while keeping vertical clipping exact to `list`.
        p.push_clip(RectF { x: list.x - 1.0, w: list.w + 2.0, ..list });
        let mut y = list.y - self.detail_scroll;
        for r in &rows {
            let rr = RectF { x: list.x, y, w: list.w, h: DETAIL_ROW_H };
            if rr.y + rr.h >= list.y && rr.y <= list.y + list.h {
                draw_row(p, rr, r, hits);
            }
            y += DETAIL_ROW_H + 4.0;
        }
        p.pop_clip();
        // Rows scrolled out of view are clipped cleanly to `list`.
        clip_hits(hits, first_hit, list);
    }

    /// Dedicated glass 2×2 card layout for the Project display submenu so all
    /// four modes sit cleanly in view without scrolling.
    fn draw_project_detail(&mut self, p: &mut Painter, area: RectF, st: &ControlsState, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let dark = theme.text.0 > 0x80;
        let border_subtle = if dark { Rgba(0xFF, 0xFF, 0xFF, 0x1A) } else { Rgba(0x00, 0x00, 0x00, 0x14) };

        // Header: frosted glass Back button + title + quiet active-mode badge.
        let head_h = 28.0;
        let head = RectF { h: head_h, ..area };
        let back = RectF { w: head_h, ..head };
        let back_pressed = self.is_pressed(&CtlAction::Back);
        p.round_rect(back, 9.0, fade(theme.text, if back_pressed { 0x1C } else { 0x11 }));
        if dark {
            p.sheen(back, 9.0, Rgba(0xFF, 0xFF, 0xFF, 0xFF), 10);
        }
        p.round_rect_stroke(back, 9.0, 1.0, border_subtle);
        p.icon(GLYPH_BACK, back, 11.0, theme.text);
        p.light_as(back, 9.0);
        self.press_targets.push((back, CtlAction::Back));
        hits.push(HitRegion { rect: back, action: Action::Ctl(CtlAction::Back), drag: false });

        let title_st = TextStyle { size: 13.5, weight: 700, color: theme.text, ..TextStyle::default() };
        p.text(detail_title(DetailKind::Project), RectF { x: head.x + head_h + 10.0, w: 180.0, ..head }, &title_st);

        if let Some(active_mode) = st.project {
            let badge_st = TextStyle { size: 11.0, weight: 500, color: theme.subtext, align: Align::Left, ..TextStyle::default() };
            let text = project::label(active_mode);
            let tw = p.text_width(text, &badge_st).ceil();
            let bw = (tw + 24.0).min(area.w * 0.48);
            let badge = RectF { x: head.x + head.w - bw, y: head.y + (head_h - 22.0) * 0.5, w: bw, h: 22.0 };
            p.round_rect(badge, 11.0, fade(theme.text, if dark { 0x0D } else { 0x09 }));
            p.round_rect_stroke(badge, 11.0, 1.0, if dark { Rgba(0xFF, 0xFF, 0xFF, 0x14) } else { Rgba(0x00, 0x00, 0x00, 0x10) });
            p.circle(badge.x + 9.0, badge.y + badge.h * 0.5, 3.0, theme.accent);
            p.text(text, RectF { x: badge.x + 16.0, y: badge.y, w: (badge.w - 22.0).max(0.0), h: badge.h }, &badge_st);
        }

        // Integrated footer bar: "More display settings ›" + optional error.
        let foot_h = 28.0;
        let foot = RectF { y: area.y + area.h - foot_h, h: foot_h, ..area };
        let (link, _) = detail_link(DetailKind::Project);
        let link_st = TextStyle { size: 11.5, weight: 600, color: theme.text, ..TextStyle::default() };
        let link_tw = p.text_width(link, &link_st).ceil();
        let pill_w = if st.error.is_some() {
            (link_tw + 48.0).min(foot.w * 0.58)
        } else {
            foot.w
        };
        let link_pill = RectF { x: foot.x, y: foot.y, w: pill_w, h: foot_h };
        let link_pressed = self.is_pressed(&CtlAction::MoreSettings);
        p.round_rect(link_pill, 9.0, fade(theme.text, if link_pressed { 0x18 } else if dark { 0x0D } else { 0x09 }));
        if dark {
            p.sheen(link_pill, 9.0, Rgba(0xFF, 0xFF, 0xFF, 0xFF), 8);
        }
        p.round_rect_stroke(link_pill, 9.0, 1.0, if dark { Rgba(0xFF, 0xFF, 0xFF, 0x16) } else { Rgba(0x00, 0x00, 0x00, 0x12) });
        p.icon('\u{E7F4}', RectF { x: link_pill.x + 8.0, y: link_pill.y, w: 20.0, h: link_pill.h }, 12.0, theme.subtext);
        p.text(
            link,
            RectF { x: link_pill.x + 32.0, y: link_pill.y, w: (link_pill.w - 56.0).max(0.0), h: link_pill.h },
            &link_st,
        );
        p.icon(GLYPH_CHEVRON, RectF { x: link_pill.x + link_pill.w - 24.0, y: link_pill.y, w: 18.0, h: link_pill.h }, 9.5, theme.subtext);
        p.light_as(link_pill, 9.0);
        self.press_targets.push((link_pill, CtlAction::MoreSettings));
        hits.push(HitRegion { rect: link_pill, action: Action::Ctl(CtlAction::MoreSettings), drag: false });

        if let Some(e) = &st.error {
            let et = TextStyle { size: 11.0, color: DANGER, align: Align::Right, ..TextStyle::default() };
            let ex = link_pill.x + link_pill.w + 10.0;
            p.text(tr(e), RectF { x: ex, y: foot.y, w: (foot.x + foot.w - ex).max(0.0), h: foot.h }, &et);
        }

        // 2×2 option card grid for the four display modes.
        let grid_y = head.y + head.h + 10.0;
        let grid_h = (foot.y - 10.0 - grid_y).max(60.0);
        let gap_x = 8.0;
        let gap_y = 8.0;
        let card_w = (area.w - gap_x) / 2.0;
        let card_h = (grid_h - gap_y) / 2.0;

        for (idx, mode) in project::ALL.into_iter().enumerate() {
            let col = (idx % 2) as f32;
            let row_i = (idx / 2) as f32;
            let card_r = RectF {
                x: area.x + col * (card_w + gap_x),
                y: grid_y + row_i * (card_h + gap_y),
                w: card_w,
                h: card_h,
            };
            let selected = st.project == Some(mode);
            let act = CtlAction::ProjectRow(mode);
            let pressed = self.is_pressed(&act);
            draw_project_card(p, card_r, mode, selected, pressed, dark, &theme);
            p.light_as(card_r, 12.0);
            self.press_targets.push((card_r, act.clone()));
            hits.push(HitRegion { rect: card_r, action: Action::Ctl(act), drag: false });
        }
    }

    fn is_pressed(&self, action: &CtlAction) -> bool {
        self.pressed.as_ref().is_some_and(|(_, a, inside)| *inside && a == action)
    }

    fn draw_tiles(&mut self, p: &mut Painter, r: RectF, all: &[TileSpec], hits: &mut Vec<HitRegion>) {
        let cells = tile_cells(r);
        let per_page = cells.len();
        let n_pages = pages(all.len(), per_page);
        self.page_h = r.h;
        self.per_page = per_page;
        // The pages lie one under the other. The wheel glides between them;
        // the page lit in the dots is the one that is nearest.
        let grid = RectF { w: r.w - DOTS_W, ..r };
        let pos = self.page_scroll.unwrap_or(self.page.min(n_pages - 1) as f32 * r.h).clamp(0.0, (n_pages - 1) as f32 * r.h);
        let page = ((pos / r.h).round() as usize).min(n_pages - 1);
        self.page = page;
        // Only one thing scrolls at a time: over an open list, the list does.
        let list_scrolls = (self.outputs_open || self.apps_open) && self.over_left;
        if n_pages > 1 && !list_scrolls {
            // Cover the whole right half (tiles + dots column + right margin)
            // while keeping `h == r.h` so `ScrollInfo::max()` stays exact.
            let scroll_area = RectF {
                x: self.left_end_x,
                y: r.y,
                w: (r.x + r.w - self.left_end_x).max(r.w) + 32.0,
                h: r.h,
            };
            crate::ui::scroll::report_paged(scroll_area, pos, n_pages as f32 * r.h, r.h);
        }
        let first_hit = hits.len();
        // Expand horizontal clip by 1 DIP so outer tile borders never clip
        // at fractional DPI while keeping vertical scroll clipping exact.
        let grid_clip = RectF { x: grid.x - 1.0, w: grid.w + 2.0, ..grid };
        p.push_clip(grid_clip);
        for k in 0..n_pages {
            let dy = k as f32 * r.h - pos;
            if dy.abs() >= r.h {
                continue;
            }
            for (t, cell) in all.iter().skip(k * per_page).take(per_page).zip(cells.iter()) {
                let mix = self.tile_mix.get(&t.id).copied().unwrap_or(if t.state == TileState::On { 1.0 } else { 0.0 });
                let press_left = self.is_pressed(&CtlAction::Toggle(t.id));
                let press_right = self.is_pressed(&CtlAction::More(t.id));
                draw_tile(p, RectF { y: cell.y + dy, ..*cell }, t, mix, press_left, press_right, hits, &mut self.press_targets);
            }
        }
        p.pop_clip();
        // Clip hit regions to `grid` so hover highlights and clicks never leak
        // outside the tile viewport during vertical scrolling.
        clip_hits(hits, first_hit, grid);
        // Clip split-tile press targets to `grid` too.
        self.press_targets.retain_mut(|(rect, _)| {
            let top = rect.y.max(grid.y);
            let bot = (rect.y + rect.h).min(grid.y + grid.h);
            if bot - top >= 6.0 {
                rect.y = top;
                rect.h = bot - top;
                true
            } else {
                false
            }
        });
        if n_pages > 1 {
            let theme = p.theme.clone();
            let dot_w = 5.5;
            // Place the page dots exactly `GAP` right of the third tile column.
            let cx = grid.x + grid.w + GAP + dot_w / 2.0;
            let step = 16.0;
            let top = r.y + r.h / 2.0 - (n_pages as f32 * step) / 2.0;
            let progress = if r.h > 0.0 { (pos / r.h).clamp(0.0, (n_pages - 1) as f32) } else { page as f32 };
            for i in 0..n_pages {
                let cy = top + i as f32 * step + step / 2.0;
                let t = (1.0 - (progress - i as f32).abs()).clamp(0.0, 1.0);
                let c = lerp_rgba(fade(theme.subtext, 0x66), theme.text, t);
                let w = dot_w;
                let h = dot_w + 6.5 * t;
                let dot = RectF { x: cx - w / 2.0, y: cy - h / 2.0, w, h };
                p.round_rect(dot, w / 2.0, c);
                let hit = RectF { x: cx - 8.0, y: cy - step / 2.0, w: 16.0, h: step };
                p.light_as(RectF { x: cx - 6.0, y: cy - 7.0, w: 12.0, h: 14.0 }, 6.0);
                hits.push(HitRegion { rect: hit, action: Action::Ctl(CtlAction::Page(i)), drag: false });
            }
        }
    }
    }

/// The page while a network is joined: its sign, large, which fills as Windows
/// gets nearer, and one line that says where it is.
fn draw_joining(p: &mut Painter, r: RectF, j: &Joining) {
    const RADII: [f32; 3] = [15.0, 27.0, 39.0];
    const HALF: f32 = 0.74; // of an arc's width, in radians
    let theme = p.theme.clone();
    let now = tick_ms();
    let moving = crate::ui::hover::animations_on();
    let done = j.done.map(|at| now.saturating_sub(at));
    let light = arcs(j.step, now.saturating_sub(j.stepped), done, moving);
    let (cx, cy) = (r.x + r.w / 2.0, r.y + (r.h - 98.0).max(0.0) / 2.0 + 47.0);
    p.circle(cx, cy, 4.5, theme.accent);
    for (radius, k) in RADII.into_iter().zip(light) {
        let pts: Vec<_> = (0..=24)
            .map(|i| {
                let a = -HALF + 2.0 * HALF * i as f32 / 24.0;
                windows::Foundation::Numerics::Vector2 { x: cx + radius * a.sin(), y: cy - radius * a.cos() }
            })
            .collect();
        p.stroke(&pts, 5.5, fade(theme.text, 0x1E));
        if k > 0.0 {
            p.stroke(&pts, 5.5, fade(theme.accent, (k * 255.0) as u8));
        }
    }
    let text = match (done, j.step) {
        (Some(_), _) => tr("Connected"),
        (None, Step::Found) if j.net.lock.takes_password() => tr("Checking the password…"),
        _ => tr("Connecting…"),
    };
    let st = TextStyle { size: 14.0, weight: 600, color: theme.text, align: Align::Center, ..TextStyle::default() };
    p.text(text, RectF { x: r.x, y: cy + 14.0, w: r.w, h: 20.0 }, &st);
    if done.is_none() && now.saturating_sub(j.since) >= SLOW_JOIN_MS {
        let st = TextStyle { size: 11.5, color: theme.subtext, align: Align::Center, ..TextStyle::default() };
        p.text(tr("This is taking longer than usual"), RectF { x: r.x, y: cy + 34.0, w: r.w, h: 17.0 }, &st);
    }
}

/// The password page between its head and foot: the field with its eye, the
/// button beside it, and a line below that says how it stands.
fn draw_key_page(p: &mut Painter, r: RectF, k: &KeyPage, failed: Option<&str>, hits: &mut Vec<HitRegion>) {
    const H: f32 = 34.0;
    let aside = k.wrong.filter(|_| crate::ui::hover::animations_on()).map_or(0.0, |at| shake(tick_ms().saturating_sub(at)));
    let theme = p.theme.clone();
    let label = tr("Connect");
    let w = button_w(p, label, r);
    let y = r.y + ((r.h - H - 24.0) / 2.0).max(4.0).floor();
    let bar = RectF { x: r.x + aside, y, h: H, w: r.w - w - 8.0 };
    p.round_rect(bar, H / 2.0, fade(theme.text, 0x14));
    let edge = if k.wrong.is_some() { DANGER } else { fade(theme.text, if k.field.active() { 0x40 } else { 0x1C }) };
    p.round_rect_stroke(bar, H / 2.0, 1.0, edge);
    p.icon(GLYPH_LOCK, RectF { x: bar.x + 8.0, w: 24.0, ..bar }, 12.5, theme.subtext);
    let eye = RectF { x: bar.x + bar.w - 38.0, w: 34.0, ..bar };
    let words = RectF { x: bar.x + 38.0, w: eye.x - bar.x - 44.0, ..bar };
    if k.shown {
        k.field.draw(p, words, tr("Password"), 13.0);
    } else {
        k.field.draw_hidden(p, words, tr("Password"), 13.0);
    }
    p.icon(if k.shown { GLYPH_HIDE } else { GLYPH_SHOW }, eye, 13.0, theme.subtext);
    let ready = k.secret().is_some();
    let b = RectF { x: r.x + r.w - w, w, ..bar };
    p.round_rect(b, H / 2.0, if ready { theme.accent } else { fade(theme.text, 0x14) });
    p.text(label, b, &button_style(if ready { ink_on(theme.accent) } else { theme.subtext }));

    let (text, color) = if k.wrong.is_some() {
        (tr("That password isn't right"), DANGER)
    } else if let Some(e) = failed {
        (tr(e), DANGER)
    } else {
        // Said only until there are enough.
        (if ready { "" } else { tr("At least 8 characters") }, theme.subtext)
    };
    let st = TextStyle { size: 11.5, color, ..TextStyle::default() };
    p.text(text, RectF { x: r.x + 14.0, y: bar.y + H + 6.0, w: r.w - 28.0, h: 18.0 }, &st);
    let mut hit = |rect, a| hits.push(HitRegion { rect, action: Action::Ctl(a), drag: false });
    hit(RectF { w: eye.x - bar.x, ..bar }, CtlAction::KeyField);
    hit(eye, CtlAction::KeyShow);
    if ready {
        hit(b, CtlAction::KeyJoin);
    }
}

/// An on/off switch like Windows' (accent pill with a dark knob when on).
fn draw_switch(p: &mut Painter, r: RectF, on: bool) {
    let theme = p.theme.clone();
    let knob_r = r.h / 2.0 - 4.0;
    if on {
        p.round_rect(r, r.h / 2.0, theme.accent);
        p.circle(r.x + r.w - r.h / 2.0, r.y + r.h / 2.0, knob_r, ON_ICON);
    } else {
        p.round_rect(r, r.h / 2.0, fade(theme.text, 0x30));
        p.circle(r.x + r.h / 2.0, r.y + r.h / 2.0, knob_r, theme.text);
    }
}

fn draw_row(p: &mut Painter, r: RectF, row: &DetailRow, hits: &mut Vec<HitRegion>) {
    let theme = p.theme.clone();
    let bg = if row.selected { fade(theme.text, 0x18) } else { fade(theme.text, 0x0C) };
    p.round_rect(r, 10.0, bg);
    p.round_rect_stroke(r, 10.0, 1.0, Rgba(0xFF, 0xFF, 0xFF, if row.selected { 0x22 } else { 0x12 }));
    if row.selected {
        p.round_rect(RectF { x: r.x + 2.0, y: r.y + 8.0, w: 3.0, h: r.h - 16.0 }, 1.5, theme.accent);
    }
    p.icon_smooth(row.glyph, RectF { x: r.x + 8.0, w: 30.0, ..r }, 14.0, theme.text);
    let right_w = match row.control {
        RowControl::None => 0.0,
        RowControl::Switch(_) => 52.0,
        RowControl::Button(label) => button_w(p, label, r) + 8.0,
    };
    let text_x = r.x + 44.0;
    let text_w = r.w - 44.0 - right_w - 8.0;
    let title = TextStyle { size: 12.5, weight: if row.selected { 700 } else { 600 }, color: theme.text, ..TextStyle::default() };
    match &row.sub {
        Some(sub) => {
            p.text_smooth(&row.title, RectF { x: text_x, y: r.y + 4.0, w: text_w, h: 18.0 }, &title);
            let st = TextStyle { size: 11.0, color: theme.subtext, ..TextStyle::default() };
            p.text_smooth(sub, RectF { x: text_x, y: r.y + 21.0, w: text_w, h: 16.0 }, &st);
        }
        None => p.text_smooth(&row.title, RectF { x: text_x, w: text_w, ..r }, &title),
    }
    if row.selected && row.control == RowControl::None {
        p.icon_smooth(GLYPH_CHECK, RectF { x: r.x + r.w - 30.0, w: 24.0, ..r }, 11.0, theme.accent);
    }
    let Some(action) = &row.action else { return };
    let hit = match row.control {
        RowControl::None => r,
        RowControl::Switch(on) => {
            let sw = RectF { x: r.x + r.w - 50.0, y: r.y + r.h / 2.0 - 10.0, w: 40.0, h: 20.0 };
            draw_switch(p, sw, on);
            r
        }
        RowControl::Button(label) => {
            let w = button_w(p, label, r);
            let b = RectF { x: r.x + r.w - w - 8.0, y: r.y + r.h / 2.0 - 13.0, w, h: 26.0 };
            p.round_rect(b, 8.0, fade(theme.text, 0x1C));
            let bt = button_style(theme.text);
            p.text_smooth(label, b, &bt);
            b
        }
    };
    hits.push(HitRegion { rect: hit, action: Action::Ctl(action.clone()), drag: false });
}

fn card(p: &mut Painter, r: RectF) {
    let c = p.theme.text;
    p.round_rect(r, CARD_RADIUS, fade(c, 0x10));
    p.sheen(r, CARD_RADIUS, Rgba(0xFF, 0xFF, 0xFF, 0xFF), 10);
    p.round_rect_stroke(r, CARD_RADIUS, 1.0, Rgba(0xFF, 0xFF, 0xFF, 0x18));
}

/// A button's own background.
fn chip(p: &mut Painter, r: RectF) {
    let c = p.theme.text;
    p.round_rect(r, CHIP_RADIUS, fade(c, 0x10));
    p.round_rect_stroke(r, CHIP_RADIUS, 1.0, Rgba(0xFF, 0xFF, 0xFF, 0x14));
}

/// Clamps scrolled hit regions vertically to `view` and drops any scrolled out
/// of sight, so rows never steal clicks from the header or footer outside it.
fn clip_hits(hits: &mut Vec<HitRegion>, from: usize, view: RectF) {
    let tail: Vec<HitRegion> = hits.split_off(from);
    hits.extend(tail.into_iter().filter_map(|mut h| {
        let top = h.rect.y.max(view.y);
        let bot = (h.rect.y + h.rect.h).min(view.y + view.h);
        (bot - top >= 6.0).then(|| {
            h.rect.y = top;
            h.rect.h = bot - top;
            h
        })
    }));
}

/// "Volume ............ 40%" beside a card's round icon.
fn button_style(c: Rgba) -> TextStyle {
    TextStyle { size: 11.5, weight: 600, color: c, align: Align::Center, ..TextStyle::default() }
}

/// A row's button: wide enough for its word, at least 88.
fn button_w(p: &Painter, label: &str, r: RectF) -> f32 {
    (p.text_width(label, &button_style(p.theme.text)).ceil() + 24.0).clamp(88.0, (r.w * 0.4).max(88.0))
}

/// Where the brightness card's screen chip goes: at the right of its
/// heading, level with the icon.
fn screen_chip(card: RectF, icon: RectF) -> RectF {
    RectF { x: card.x + card.w - CARD_PAD - SCREEN_CHIP_W, y: icon.y + (icon.h - SCREEN_CHIP_H) / 2.0, w: SCREEN_CHIP_W, h: SCREEN_CHIP_H }
}

/// "Built-in screen", "Screen 1", "Screen 2"...
fn screen_name(s: crate::controls::display::Screen) -> String {
    use crate::controls::display::Screen;
    match s {
        Screen::BuiltIn => tr("Built-in screen").into(),
        Screen::External(i) => trf("Screen {}", &[&(i + 1)]),
    }
}

/// The volume card as tall as what is on it, brightness under it with the
/// rest (#36: its slider ran into its bottom edge).
/// Where a page's tiles go in `r`: three across and three down (two on a low
/// island), centred top to bottom, each a button with its label under it.
fn tile_cells(r: RectF) -> Vec<RectF> {
    let gw = r.w - DOTS_W;
    let w = ((gw - 2.0 * GAP) / 3.0).floor();
    let used_w = 3.0 * w + 2.0 * GAP;
    let start_x = r.x + ((gw - used_w) / 2.0).floor();
    let rows = TILE_ROWS as f32;
    let btn = ((r.h - (rows - 1.0) * TILE_ROW_GAP) / rows - LABEL_H).min(TILE_BTN_MAX_H).floor();
    let h = btn + LABEL_H;
    let gap = ((r.h - rows * h) / (rows - 1.0)).clamp(TILE_ROW_GAP, TILE_ROW_GAP_MAX).floor();
    let top = r.y + ((r.h - rows * h - (rows - 1.0) * gap) / 2.0).round();
    (0..TILE_COLS * TILE_ROWS)
        .map(|i| RectF { x: start_x + (i % TILE_COLS) as f32 * (w + GAP), y: top + (i / TILE_COLS) as f32 * (h + gap), w, h })
        .collect()
}

fn left_cards(left: RectF) -> (RectF, RectF) {
    let vol_h = VOLUME_CARD_H.min((left.h * 0.6).floor());
    (RectF { h: vol_h, ..left }, RectF { y: left.y + vol_h + GAP, h: left.h - vol_h - GAP, ..left })
}

fn heading(p: &mut Painter, card: RectF, icon: RectF, label: &str, value: Option<&str>) {
    let theme = p.theme.clone();
    let row = RectF { x: icon.x + icon.w + 8.0, w: card.x + card.w - icon.x - icon.w - 22.0, ..icon };
    let t = TextStyle { size: 12.5, weight: 700, color: theme.text, ..TextStyle::default() };
    p.text(label, row, &t);
    if let Some(v) = value {
        let s = TextStyle { size: 12.0, color: theme.subtext, align: Align::Right, mono: true, ..TextStyle::default() };
        p.text(v, row, &s);
    }
}

fn draw_slider(p: &mut Painter, bar: RectF, value: f32, live: bool, which: Slider, enabled: bool, hits: &mut Vec<HitRegion>) {
    let c = if live { p.theme.accent } else { p.theme.subtext };
    p.slider(bar, value, c);
    if enabled {
        // A taller grab area than the bar; x and width must match the bar.
        let grab = RectF { y: bar.y - 6.0, h: bar.h + 12.0, ..bar };
        hits.push(HitRegion { rect: grab, action: Action::Ctl(CtlAction::Slider(which)), drag: true });
    }
}

fn project_subtitle(m: ProjectMode) -> &'static str {
    match m {
        ProjectMode::PcOnly => tr("Primary display"),
        ProjectMode::Duplicate => tr("Mirror on both screens"),
        ProjectMode::Extend => tr("Use both as one desktop"),
        ProjectMode::SecondOnly => tr("External display"),
    }
}

/// Crisp vector schematic of the two monitors inside a Project option card.
fn draw_project_schematic(p: &mut Painter, well: RectF, mode: ProjectMode, selected: bool, dark: bool, theme: &Theme) {
    let active_fill = if selected {
        theme.accent
    } else {
        fade(theme.text, if dark { 0xD8 } else { 0xC8 })
    };
    let active_stroke = if selected {
        theme.accent
    } else {
        fade(theme.text, if dark { 0x80 } else { 0x70 })
    };
    let dim_stroke = fade(theme.subtext, if dark { 0x55 } else { 0x60 });
    let dim_fill = fade(theme.text, if dark { 0x0E } else { 0x0A });
    let screen_bg = if selected { fade(theme.accent, 0x26) } else { fade(theme.text, 0x16) };

    let mon_w = 13.5;
    let mon_h = 10.5;
    let gap = 3.0;
    let total_w = mon_w * 2.0 + gap;
    let x0 = well.x + (well.w - total_w) * 0.5;
    let y0 = well.y + (well.h - mon_h - 3.5) * 0.5;
    let left_m = RectF { x: x0, y: y0, w: mon_w, h: mon_h };
    let right_m = RectF { x: x0 + mon_w + gap, y: y0, w: mon_w, h: mon_h };

    let draw_mon = |p: &mut Painter, r: RectF, active: bool| {
        p.round_rect(r, 2.2, if active { screen_bg } else { dim_fill });
        p.round_rect_stroke(r, 2.2, 1.1, if active { active_stroke } else { dim_stroke });
        // Subtle monitor stand underneath.
        let stand = RectF { x: r.x + r.w * 0.3, y: r.y + r.h + 1.8, w: r.w * 0.4, h: 1.4 };
        p.round_rect(stand, 0.7, if active { active_stroke } else { dim_stroke });
    };

    match mode {
        ProjectMode::PcOnly => {
            draw_mon(p, left_m, true);
            p.round_rect(left_m.inset(2.6), 1.0, active_fill);
            draw_mon(p, right_m, false);
        }
        ProjectMode::Duplicate => {
            draw_mon(p, left_m, true);
            draw_mon(p, right_m, true);
            let bar_l = RectF { x: left_m.x + 2.8, y: left_m.y + 3.0, w: left_m.w - 5.6, h: left_m.h - 6.0 };
            let bar_r = RectF { x: right_m.x + 2.8, y: right_m.y + 3.0, w: right_m.w - 5.6, h: right_m.h - 6.0 };
            p.round_rect(bar_l, 1.0, active_fill);
            p.round_rect(bar_r, 1.0, active_fill);
        }
        ProjectMode::Extend => {
            draw_mon(p, left_m, true);
            draw_mon(p, right_m, true);
            // Continuous bar spanning across both displays to signify extended desktop.
            let span = RectF { x: left_m.x + 2.8, y: left_m.y + left_m.h * 0.5 - 1.5, w: total_w - 5.6, h: 3.0 };
            p.round_rect(span, 1.5, active_fill);
        }
        ProjectMode::SecondOnly => {
            draw_mon(p, left_m, false);
            draw_mon(p, right_m, true);
            p.round_rect(right_m.inset(2.6), 1.0, active_fill);
        }
    }
}

/// One polished glass option card inside the Project display submenu.
fn draw_project_card(p: &mut Painter, r: RectF, mode: ProjectMode, selected: bool, pressed: bool, dark: bool, theme: &Theme) {
    let radius = 12.0;
    let base_bg = if selected {
        fade(theme.accent, if pressed { 0x2C } else if dark { 0x22 } else { 0x1A })
    } else {
        fade(theme.text, if pressed { 0x1A } else if dark { 0x0E } else { 0x0A })
    };
    p.round_rect(r, radius, base_bg);
    if dark {
        p.sheen(r, radius, Rgba(0xFF, 0xFF, 0xFF, 0xFF), if selected { 14 } else { 8 });
    } else if selected {
        p.sheen(r, radius, Rgba(0xFF, 0xFF, 0xFF, 0xFF), 26);
    }
    let border = if selected {
        fade(theme.accent, if dark { 0x72 } else { 0x82 })
    } else if dark {
        Rgba(0xFF, 0xFF, 0xFF, 0x1A)
    } else {
        Rgba(0x00, 0x00, 0x00, 0x14)
    };
    p.round_rect_stroke(r, radius, 1.0, border);

    // Subtle vertical accent bar on the left edge of the active mode.
    if selected {
        let bar_h = (r.h - 24.0).clamp(16.0, 26.0);
        p.round_rect(RectF { x: r.x + 4.5, y: r.y + (r.h - bar_h) * 0.5, w: 3.0, h: bar_h }, 1.5, theme.accent);
    }

    // Icon well with vector display schematic.
    let well_w = 40.0;
    let well_h = (r.h - 18.0).clamp(28.0, 36.0);
    let well = RectF { x: r.x + 12.0, y: r.y + (r.h - well_h) * 0.5, w: well_w, h: well_h };
    let well_bg = if selected {
        fade(theme.accent, if dark { 0x20 } else { 0x18 })
    } else {
        fade(theme.text, if dark { 0x0E } else { 0x0A })
    };
    p.round_rect(well, 9.0, well_bg);
    draw_project_schematic(p, well, mode, selected, dark, theme);

    // Right-side selection badge (accent check circle when selected, faint ring otherwise).
    let badge_d = 18.0;
    let badge_x = r.x + r.w - 11.0 - badge_d;
    let badge_cy = r.y + r.h * 0.5;
    let badge_r = RectF { x: badge_x, y: badge_cy - badge_d * 0.5, w: badge_d, h: badge_d };
    if selected {
        p.circle(badge_x + badge_d * 0.5, badge_cy, badge_d * 0.5, theme.accent);
        p.icon(GLYPH_CHECK, badge_r, 9.5, ON_ICON);
    } else {
        p.round_rect_stroke(badge_r, badge_d * 0.5, 1.1, fade(theme.text, if dark { 0x24 } else { 0x20 }));
    }

    // Clear two-line typography hierarchy: title + concise subtitle.
    let text_x = well.x + well.w + 10.0;
    let text_w = (badge_x - 8.0 - text_x).max(0.0);
    let title_st = TextStyle {
        size: 12.5,
        weight: if selected { 700 } else { 600 },
        color: theme.text,
        ..TextStyle::default()
    };
    let sub_st = TextStyle {
        size: 10.5,
        weight: 400,
        color: if selected { fade(theme.text, 0xB8) } else { theme.subtext },
        ..TextStyle::default()
    };
    let mid = r.y + r.h * 0.5;
    p.text(project::label(mode), RectF { x: text_x, y: mid - 16.0, w: text_w, h: 17.0 }, &title_st);
    p.text(project_subtitle(mode), RectF { x: text_x, y: mid + 1.0, w: text_w, h: 15.0 }, &sub_st);
}

/// A Windows-style tile: a rounded button (split for Wi-Fi and Bluetooth)
/// with its label underneath.
#[allow(clippy::too_many_arguments)]
fn draw_tile(
    p: &mut Painter,
    cell: RectF,
    t: &TileSpec,
    mix: f32,
    press_left: bool,
    press_right: bool,
    hits: &mut Vec<HitRegion>,
    press_targets: &mut Vec<(RectF, CtlAction)>,
) {
    let theme = p.theme.clone();
    let dark = theme.text.0 > 0x80;
    let btn = RectF { h: cell.h - LABEL_H, ..cell };
    let live = t.state != TileState::Missing;

    if t.kind == TileKind::Split {
        let split_x = btn.x + (btn.w * 0.59).round();
        let left = RectF { w: split_x - btn.x, ..btn };
        let right = RectF { x: split_x, w: btn.x + btn.w - split_x, ..btn };

        let (left_bg, right_bg, left_fg, right_fg) = if !live {
            let off_bg = fade(theme.text, 0x08);
            let off_fg = fade(theme.subtext, 0x70);
            (off_bg, off_bg, off_fg, off_fg)
        } else {
            let off_left = fade(theme.text, if dark { 0x18 } else { 0x12 });
            let off_right = fade(theme.text, if dark { 0x0E } else { 0x0A });
            let on_right = lerp_rgba(theme.accent, Rgba(0x10, 0x14, 0x1C, 0xFF), if dark { 0.24 } else { 0.14 });
            let mut l_bg = lerp_rgba(off_left, theme.accent, mix);
            let mut r_bg = lerp_rgba(off_right, on_right, mix);
            if press_left {
                l_bg = lerp_rgba(l_bg, Rgba(0x00, 0x00, 0x00, l_bg.3), if mix > 0.5 { 0.22 } else { 0.14 });
            }
            if press_right {
                r_bg = lerp_rgba(r_bg, Rgba(0x00, 0x00, 0x00, r_bg.3), if mix > 0.5 { 0.22 } else { 0.14 });
            }
            let l_fg = lerp_rgba(theme.text, ON_ICON, mix);
            let r_fg = lerp_rgba(theme.subtext, ON_ICON, mix);
            (l_bg, r_bg, l_fg, r_fg)
        };

        // Paint each half clipped to its segment so outer corners match
        // `TILE_RADIUS` seamlessly while the center split seam stays crisp.
        p.push_clip(left);
        p.round_rect(btn, TILE_RADIUS, left_bg);
        if live && dark {
            let sheen_a = (10.0 + 12.0 * mix).round() as u8;
            p.sheen(btn, TILE_RADIUS, Rgba(0xFF, 0xFF, 0xFF, 0xFF), sheen_a);
        }
        p.pop_clip();

        p.push_clip(right);
        p.round_rect(btn, TILE_RADIUS, right_bg);
        if live && dark {
            let sheen_a = (6.0 + 6.0 * mix).round() as u8;
            p.sheen(btn, TILE_RADIUS, Rgba(0xFF, 0xFF, 0xFF, 0xFF), sheen_a);
        }
        p.pop_clip();

        // Crisp vertical divider between main toggle and menu trigger.
        let div_col = if !live {
            fade(theme.subtext, 0x20)
        } else {
            let off_div = if dark { Rgba(0xFF, 0xFF, 0xFF, 0x22) } else { Rgba(0x00, 0x00, 0x00, 0x18) };
            let on_div = Rgba(0x10, 0x10, 0x12, 0x3A);
            lerp_rgba(off_div, on_div, mix)
        };
        p.round_rect(RectF { x: split_x - 0.5, y: btn.y + 5.0, w: 1.0, h: (btn.h - 10.0).max(0.0) }, 0.5, div_col);

        // Unified outer border around the split capsule.
        let outer_stroke = if !live {
            if dark { Rgba(0xFF, 0xFF, 0xFF, 0x0C) } else { Rgba(0x00, 0x00, 0x00, 0x0A) }
        } else if dark {
            Rgba(0xFF, 0xFF, 0xFF, (24.0 + 24.0 * mix).round() as u8)
        } else {
            Rgba(0x00, 0x00, 0x00, (18.0 + 10.0 * mix).round() as u8)
        };
        p.round_rect_stroke(btn, TILE_RADIUS, 1.0, outer_stroke);

        let left_icon_r = RectF { y: left.y + if press_left { 0.6 } else { 0.0 }, ..left };
        let right_icon_r = RectF { x: right.x + if press_right { 0.8 } else { 0.0 }, ..right };
        p.icon_smooth(t.glyph, left_icon_r, 14.5, left_fg);
        p.icon_smooth(GLYPH_CHEVRON, right_icon_r, 10.5, right_fg);

        if live {
            let left_hl = RectF { x: left.x + 1.5, y: left.y + 1.5, w: (left.w - 2.5).max(8.0), h: (left.h - 3.0).max(8.0) };
            let right_hl = RectF { x: right.x + 1.0, y: right.y + 1.5, w: (right.w - 2.5).max(8.0), h: (right.h - 3.0).max(8.0) };
            p.light_as(left_hl, (TILE_RADIUS - 1.5).max(4.0));
            p.light_as(right_hl, (TILE_RADIUS - 1.5).max(4.0));
            press_targets.push((left, CtlAction::Toggle(t.id)));
            press_targets.push((right, CtlAction::More(t.id)));
            hits.push(HitRegion { rect: left, action: Action::Ctl(CtlAction::Toggle(t.id)), drag: false });
            hits.push(HitRegion { rect: right, action: Action::Ctl(CtlAction::More(t.id)), drag: false });
        }
    } else {
        let (bg, fg) = if !live {
            (fade(theme.text, 0x08), fade(theme.subtext, 0x70))
        } else {
            (lerp_rgba(fade(theme.text, 0x16), theme.accent, mix), lerp_rgba(theme.text, ON_ICON, mix))
        };
        p.round_rect(btn, TILE_RADIUS, bg);
        match t.state {
            TileState::On => {
                if dark {
                    p.sheen(btn, TILE_RADIUS, Rgba(0xFF, 0xFF, 0xFF, 0xFF), 24);
                }
                p.round_rect_stroke(btn, TILE_RADIUS, 1.0, if dark { Rgba(0xFF, 0xFF, 0xFF, 0x30) } else { Rgba(0x00, 0x00, 0x00, 0x1A) });
            }
            TileState::Off => {
                if dark {
                    p.sheen(btn, TILE_RADIUS, Rgba(0xFF, 0xFF, 0xFF, 0xFF), 10);
                }
                p.round_rect_stroke(btn, TILE_RADIUS, 1.0, if dark { Rgba(0xFF, 0xFF, 0xFF, 0x18) } else { Rgba(0x00, 0x00, 0x00, 0x14) });
            }
            TileState::Missing => {
                p.round_rect_stroke(btn, TILE_RADIUS, 1.0, if dark { Rgba(0xFF, 0xFF, 0xFF, 0x0C) } else { Rgba(0x00, 0x00, 0x00, 0x0A) });
            }
        }
        match t.kind {
            TileKind::Open(chevron) => {
                if chevron {
                    p.icon_smooth(t.glyph, RectF { x: btn.x - 9.0, ..btn }, 14.0, fg);
                    p.icon_smooth(GLYPH_CHEVRON, RectF { x: btn.x + 13.0, ..btn }, 10.0, fg);
                } else {
                    p.icon_smooth(t.glyph, btn, 14.0, fg);
                }
                hits.push(HitRegion { rect: btn, action: Action::Ctl(CtlAction::More(t.id)), drag: false });
            }
            TileKind::Switch => {
                p.icon_smooth(t.glyph, btn, 14.0, fg);
                if live {
                    hits.push(HitRegion { rect: btn, action: Action::Ctl(CtlAction::Toggle(t.id)), drag: false });
                }
            }
            TileKind::Split => {}
        }
    }
    let label = TextStyle {
        size: 11.5,
        color: if live { theme.text } else { fade(theme.subtext, 0x90) },
        align: Align::Center,
        ..TextStyle::default()
    };
    p.text_smooth(&t.label, RectF { y: btn.y + btn.h + 2.0, h: LABEL_H - 2.0, ..cell }, &label);
}

impl Panel for ControlsPanel {
    fn id(&self) -> PanelId {
        PanelId::Controls
    }

    fn on_open(&mut self, ctx: &mut Ctx) {
        if self.service.is_none() {
            self.service = Some(Service::start(ctx.tx.clone()));
        }
    }

    fn on_close(&mut self, _ctx: &mut Ctx) {
        // Dropping the service ends its thread.
        self.service = None;
        self.dragging = None;
        self.last_send = None;
        self.outputs_open = false;
        self.outputs_scroll = 0.0;
        self.apps_open = false;
        self.apps_scroll = 0.0;
        self.detail = None;
        self.pending = None;
        self.close_key();
        self.joining = None;
        self.join_shown = false;
        self.not_joined = None;
        self.vol_vis = None;
        self.bright_vis = None;
        self.pending_vol = None;
        self.pending_bright = None;
        self.vol_held = Held::default();
        self.bright_held = Held::default();
        self.glide_req = None;
        self.press_targets.clear();
        self.pressed = None;
        self.cached_tiles.clear();
        self.tiles_dirty = true;
        self.animating = false;
    }

    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        self.press_targets.clear();
        let Some(mut st) = self.state.take() else {
            let t = TextStyle { size: 12.5, color: p.theme.subtext, align: Align::Center, ..TextStyle::default() };
            return p.text(tr("Loading controls…"), area, &t);
        };
        if self.dragging.is_none() {
            let now = tick_ms();
            st.volume = self.vol_held.settle(now, VOLUME_HELD_MS).or(st.volume);
            st.brightness = self.bright_held.settle(now, BRIGHTNESS_HELD_MS).or(st.brightness);
        }
        if self.tiles_dirty || self.cached_tiles.is_empty() {
            self.cached_tiles = present_first(tiles(&st));
            self.tiles_dirty = false;
        }
        let all = std::mem::take(&mut self.cached_tiles);
        self.step_anim(&st, &all);
        if let Some(kind) = self.detail {
            self.draw_detail(p, area, kind, &st, hits);
        } else {
            let left_w = (area.w * 0.42).floor();
            self.left_end_x = area.x + left_w + SECTION_GAP / 2.0;
            let left = RectF { w: left_w, h: area.h - STRIP_H - GAP, ..area };
            let right = RectF { x: area.x + left_w + SECTION_GAP, w: area.w - left_w - SECTION_GAP, h: left.h, ..area };
            if self.apps_open {
                self.draw_apps(p, left, &st, hits);
            } else if self.outputs_open {
                self.draw_outputs(p, left, &st, hits);
            } else {
                let (volume, brightness) = left_cards(left);
                self.vol_rect = volume;
                self.bright_rect = brightness;
                self.draw_volume(p, volume, &st, hits);
                self.draw_brightness(p, brightness, &st, hits);
            }
            self.draw_strip(p, RectF { y: area.y + area.h - STRIP_H, h: STRIP_H, ..area }, &st, hits);
            self.draw_tiles(p, right, &all, hits);
        }
        self.cached_tiles = all;
        self.state = Some(st);
    }

    fn on_action(&mut self, a: &Action, ctx: &mut Ctx) -> bool {
        let Action::Ctl(a) = a else { return false };
        match a {
            CtlAction::Slider(_) => false,
            CtlAction::Slide(s, f, done) => self.slide(*s, *f, *done),
            CtlAction::ShowOutputs => {
                self.outputs_open = !self.outputs_open;
                if self.outputs_open {
                    // Bring a default device far down the list into view immediately.
                    let idx = self.state.as_ref().and_then(|s| s.outputs.iter().position(|o| o.default)).unwrap_or(0);
                    let step = OUTPUT_ROW_H + OUTPUT_GAP;
                    self.outputs_scroll = if idx >= 5 { (idx.saturating_sub(3)) as f32 * step } else { 0.0 };
                }
                true
            }
            CtlAction::ShowApps => {
                self.apps_open = !self.apps_open;
                self.apps_scroll = 0.0;
                self.outputs_open = false;
                true
            }
            CtlAction::PickOutput(i) => self.pick_output(*i),
            CtlAction::SwitchScreen => {
                self.act(ControlAction::SwitchScreen);
                false
            }
            CtlAction::SpeakerMute => {
                let Some(st) = &mut self.state else { return false };
                let Some(v) = st.volume.as_mut() else { return false };
                v.1 = !v.1;
                let a = ControlAction::SpeakerMute(v.1);
                self.act(a);
                true
            }
            CtlAction::Toggle(id) => {
                let Some(st) = &mut self.state else { return false };
                let Some(a) = flip(st, *id) else { return false };
                self.tiles_dirty = true;
                if *id == TileId::Wifi {
                    self.close_key();
                }
                self.act(a);
                true
            }
            CtlAction::More(id) => {
                if let Some(kind) = detail_kind_of(*id) {
                    return self.open_detail(kind);
                }
                if let Some(a) = at_once(*id) {
                    self.act(a);
                }
                false
            }
            CtlAction::Back => self.close_detail(),
            CtlAction::Rescan => {
                self.act(ControlAction::Rescan);
                false
            }
            CtlAction::MoreSettings => {
                if let Some(kind) = self.detail {
                    self.act(ControlAction::Open(detail_link(kind).1));
                }
                false
            }
            CtlAction::Help => {
                let help = self.detail.zip(self.state.as_ref()).and_then(|(kind, st)| detail_help(kind, st));
                if let Some((_, page)) = help {
                    self.act(ControlAction::Open(page));
                }
                false
            }
            CtlAction::WifiRow(i) => self.click_network(*i, ctx.hwnd),
            CtlAction::KeyField => {
                if let Some(k) = &mut self.key_page {
                    k.field.focus(ctx.hwnd);
                }
                true
            }
            CtlAction::KeyShow => {
                if let Some(k) = &mut self.key_page {
                    k.shown = !k.shown;
                }
                true
            }
            CtlAction::KeyJoin => self.join_typed(),
            CtlAction::BtRow(_) | CtlAction::AccessRow(_) | CtlAction::ProjectRow(_) | CtlAction::CastRow => {
                self.row_action(a)
            }
            CtlAction::Page(i) => {
                // Ensure subsequent `set_scroll` and `report_paged` target the
                // tile pages even if a list is open on the left side.
                self.over_left = false;
                if self.page_h > 0.0 && crate::ui::hover::animations_on() {
                    let target = *i as f32 * self.page_h;
                    self.glide_req = Some(crate::ui::glide::Request::To(target));
                    return self.outputs_open || self.apps_open;
                }
                self.page = *i;
                self.page_scroll = None;
                true
            }
            CtlAction::Go(target) => {
                self.act(ControlAction::Open(target));
                false
            }
            CtlAction::Settings => {
                self.act(ControlAction::Open("ms-settings:"));
                false
            }
        }
    }

    fn on_press(&mut self, x: f32, y: f32, ctx: &mut Ctx) -> bool {
        let busy = self.on_its_way().is_some();
        self.in_field = self.key_page.as_mut().is_some_and(|k| !busy && k.field.press(x, y, ctx.hwnd));
        if self.in_field {
            return true;
        }
        if let Some((r, a)) = self.press_targets.iter().rev().find(|(r, _)| r.contains(x, y)) {
            self.pressed = Some((*r, a.clone(), true));
            return true;
        }
        false
    }

    fn on_press_move(&mut self, x: f32, y: f32) {
        if let Some(k) = self.key_page.as_mut().filter(|_| self.in_field) {
            return k.field.drag(x);
        }
        if let Some((r, _, inside)) = &mut self.pressed {
            *inside = r.contains(x, y);
        }
    }

    fn on_press_end(&mut self, let_go: bool, ctx: &mut Ctx) -> bool {
        if std::mem::take(&mut self.in_field) {
            return true;
        }
        let Some((_, action, inside)) = self.pressed.take() else { return false };
        if let_go && inside {
            let _ = self.on_action(&Action::Ctl(action), ctx);
        }
        true
    }

    fn on_hover(&mut self, x: f32, y: f32) {
    self.over_left = x <= self.left_end_x;
    self.hover_pt = (x, y);
}

    fn smooth_wheel(&self) -> bool {
        true
    }

    fn glide_request(&mut self) -> Option<crate::ui::glide::Request> {
        self.glide_req.take()
    }

    fn tick_ms(&self) -> Option<u32> {
        // Left alone, a bar is looked at once more: to take Windows' word.
        let held = self.vol_held.touched.or(self.bright_held.touched).is_some();
        if self.animating {
            return Some(8);
        }
        let shaking = self.key_page.as_ref().and_then(|k| k.wrong).is_some_and(|at| tick_ms().saturating_sub(at) < SHAKE_MS + 40);
        if (shaking || (self.joining.is_some() && self.join_shown)) && self.detail == Some(DetailKind::Wifi) {
            return Some(if crate::ui::hover::animations_on() { 8 } else { HELD_LOOK_MS });
        }
        held.then_some(HELD_LOOK_MS)
    }

    fn set_scroll(&mut self, offset: f32) {
        if self.detail.is_some() {
            self.detail_scroll = offset;
        } else if self.apps_open && self.over_left {
            self.apps_scroll = offset;
        } else if self.outputs_open && self.over_left {
            self.outputs_scroll = offset;
        } else {
            self.page_scroll = Some(offset);
        }
    }

    fn on_wheel(&mut self, delta: i32) -> bool {
        let step = delta as f32 / 120.0 * WHEEL_STEP;
        if self.key_page.is_some() {
            return false;
        }
        if self.detail.is_some() {
            if crate::ui::hover::animations_on() {
                self.glide_req = Some(crate::ui::glide::Request::Wheel(delta));
                return false;
            }
            self.detail_scroll = (self.detail_scroll - step).max(0.0);
            return true;
        }
        if self.outputs_open && self.over_left {
            self.outputs_scroll = (self.outputs_scroll - step).max(0.0);
            return true;
        }
        if self.apps_open && self.over_left {
            self.apps_scroll = (self.apps_scroll - step).max(0.0);
            return true;
        }
        if !self.outputs_open && !self.apps_open {
         let (hx, hy) = self.hover_pt;
         if contains(self.vol_rect, hx, hy) {
             let Some(st) = &mut self.state else { return false };
             if let Some((level, muted)) = st.volume {
                 let next = (level + (delta as f32 / 120.0) * 0.04).clamp(0.0, 1.0);
                 st.volume = Some((next, muted && next <= 0.0));
                 let now = tick_ms();
                 self.vol_held.touch(now);
                 if should_send(self.last_send, now, false) {
                     self.act(ControlAction::Volume(next));
                     self.last_send = Some(now);
                     self.pending_vol = None;
                 } else {
                     self.pending_vol = Some(next);
                 }
                 return true;
             }
             return false;
         }
         if contains(self.bright_rect, hx, hy) {
             let Some(st) = &mut self.state else { return false };
             if let Some(level) = st.brightness {
                 let next = (level + (delta as f32 / 120.0) * 0.05).clamp(0.0, 1.0);
                 st.brightness = Some(next);
                 let now = tick_ms();
                 self.bright_held.touch(now);
                 if should_send(self.last_send, now, false) {
                     self.act(ControlAction::Brightness(next));
                     self.last_send = Some(now);
                     self.pending_bright = None;
                 } else {
                     self.pending_bright = Some(next);
                 }
                 return true;
             }
             return false;
         }
         if self.over_left {
             return false;
         }
     }
        if self.page_h > 0.0 && crate::ui::hover::animations_on() {
            self.glide_req = Some(crate::ui::glide::Request::WheelPage(delta));
            return self.outputs_open || self.apps_open;
        }
        let n = self.state.as_ref().map_or(1, |st| pages(tiles(st).len(), self.per_page));
        let page = if delta < 0 { (self.page + 1).min(n - 1) } else { self.page.saturating_sub(1) };
        let changed = page != self.page;
        self.page = page;
        self.page_scroll = None;
        changed
    }

    fn on_key(&mut self, key: VIRTUAL_KEY, _ctx: &mut Ctx) -> bool {
        let busy = self.on_its_way().is_some();
        self.key_page.as_mut().is_some_and(|k| !busy && k.field.on_key(key))
    }

    fn on_char(&mut self, c: char, ctx: &mut Ctx) -> bool {
        let busy = self.on_its_way().is_some();
        let Some(k) = self.key_page.as_mut().filter(|k| k.field.active()) else { return false };
        match c {
            '\r' => return self.join_typed(),
            '\u{1b}' => return self.close_detail(),
            // What is on its way isn't changed under it.
            _ if busy => return false,
            // Ctrl+V: only what a password can have.
            '\u{16}' => {
                let text = crate::clipboard::watch::read_text(ctx.hwnd).unwrap_or_default();
                text.trim_end_matches(['\r', '\n']).chars().filter(|c| !c.is_control()).for_each(|c| k.field.type_char(c));
            }
            c => k.field.type_char(c),
        }
        k.wrong = None;
        self.not_joined = None;
        true
    }

    fn holds_open(&self) -> bool {
        self.key_page.as_ref().is_some_and(|k| k.field.has_keyboard())
    }

    fn on_event(&mut self, e: &AppEvent, ctx: &mut Ctx) -> bool {
        match e {
            AppEvent::WifiStep { ssid, step } => {
                let now = tick_ms();
                match &mut self.joining {
                    // Windows may try again from the start: the sign doesn't go back.
                    Some(j) if j.net.ssid == *ssid && *step > j.step => (j.step, j.stepped) = (*step, now),
                    _ => return false,
                }
                true
            }
            AppEvent::WifiJoined { net, done } => {
                self.joined(net, done, ctx.hwnd);
                true
            }
            AppEvent::Controls(s) => {
                if self.service.as_ref().is_some_and(|v| v.is_old(s)) {
                    return false;
                }
                self.pending = None;
                let mut next = merged(s.clone(), self.dragging);
                let now = tick_ms();
                if next.volume.is_some_and(|v| self.vol_held.hear(v, now, VOLUME_HELD_MS).is_none()) {
                    next.volume = self.state.as_ref().and_then(|cur| cur.volume);
                }
                if next.brightness.is_some_and(|b| self.bright_held.hear(b, now, BRIGHTNESS_HELD_MS).is_none()) {
                    next.brightness = self.state.as_ref().and_then(|cur| cur.brightness);
                }
                self.state = Some(next);
                self.tiles_dirty = true;
                true
            }
            AppEvent::Volume { level, muted } => {
                let Some(st) = &mut self.state else { return false };
                let new = self.vol_held.hear((*level, *muted), tick_ms(), VOLUME_HELD_MS);
                if let Some(v) = new.filter(|_| !matches!(self.dragging, Some((Slider::Volume, _)))) {
                    st.volume = Some(v);
                }
                true
            }
            AppEvent::MicMuted(m) => {
                let Some(st) = &mut self.state else { return false };
                st.mic_muted = Some(*m);
                self.tiles_dirty = true;
                true
            }
            AppEvent::Brightness(b) => {
                let Some(st) = &mut self.state else { return false };
                let new = self.bright_held.hear(f32::from(*b) / 100.0, tick_ms(), BRIGHTNESS_HELD_MS);
                if let Some(b) = new.filter(|_| !matches!(self.dragging, Some((Slider::Brightness, _)))) {
                    st.brightness = Some(b);
                }
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn quick_tiles_stay_compact_however_tall_the_island_is() {
        // #57: short, wide buttons like Windows' quick settings, centred.
        let tall = super::RectF { x: 300.0, y: 40.0, w: 330.0, h: 260.0 };
        let cells = super::tile_cells(tall);
        assert_eq!(cells.len(), super::TILE_COLS * super::TILE_ROWS);
        for c in &cells {
            assert!(c.h - super::LABEL_H <= super::TILE_BTN_MAX_H, "button {} tall", c.h - super::LABEL_H);
            assert!(c.x >= tall.x && c.x + c.w <= tall.x + tall.w - super::DOTS_W + 0.01);
            assert!(c.y >= tall.y && c.y + c.h <= tall.y + tall.h + 0.01);
        }
        let (top, bottom) = (cells[0].y - tall.y, tall.y + tall.h - (cells[5].y + cells[5].h));
        assert!((top - bottom).abs() < 1.0, "centred: {top} above, {bottom} below");
    }

    #[test]
    fn quick_tiles_shrink_to_fit_a_short_island() {
        let short = super::RectF { x: 0.0, y: 0.0, w: 300.0, h: 120.0 };
        let cells = super::tile_cells(short);
        assert!(cells.iter().all(|c| c.y >= 0.0 && c.y + c.h <= 120.0 + 0.01));
        assert!(cells[0].h - super::LABEL_H > 20.0, "still a button");
    }

    use super::*;
    use crate::controls::wifi::Lock;

    #[test]
    fn a_bluetooth_list_windows_never_gives_offers_its_troubleshooter() {
        let asked = ControlsState { list_ready: false, ..state() };
        assert_eq!(detail_empty(DetailKind::Bluetooth, &asked), "Looking…");
        assert_eq!(detail_help(DetailKind::Bluetooth, &asked), None);
        let slow = ControlsState { list_slow: true, ..asked.clone() };
        assert!(detail_empty(DetailKind::Bluetooth, &slow).starts_with("Windows hasn't found"));
        assert_eq!(detail_help(DetailKind::Bluetooth, &slow), Some(("Troubleshoot", "ms-settings:troubleshoot")));
        // Wi-Fi waits for the location question instead.
        assert_eq!(detail_help(DetailKind::Wifi, &slow), None);
        // A late list replaces it.
        let late = ControlsState { list_ready: true, ..slow };
        assert_eq!(detail_help(DetailKind::Bluetooth, &late), None);
    }

    fn state() -> ControlsState {
        ControlsState {
            volume: Some((0.2, false)),
            mic_muted: Some(false),
            brightness: Some(0.5),
            wifi: Some(true),
            wifi_name: Some("Home".into()),
            bluetooth: Some(false),
            ..ControlsState::default()
        }
    }

    #[test]
    fn slider_values_go_out_at_most_every_33ms_but_always_on_release() {
        assert!(should_send(None, 1000, false));
        assert!(!should_send(Some(1000), 1020, false));
        assert!(should_send(Some(1000), 1033, false));
        assert!(should_send(Some(1000), 1001, true));
    }

    #[test]
    fn incoming_state_keeps_the_value_being_dragged() {
        let got = merged(state(), Some((Slider::Volume, 0.8)));
        assert_eq!(got.volume, Some((0.8, false)));
        assert_eq!(got.brightness, Some(0.5));
        let got = merged(state(), Some((Slider::Brightness, 0.1)));
        assert_eq!(got.brightness, Some(0.1));
        assert_eq!(merged(state(), None), state());
    }

    #[test]
    fn volume_icon_follows_level_and_mute() {
        assert_eq!(volume_glyph(0.5, true), GLYPH_MUTE);
        assert_eq!(volume_glyph(0.0, false), GLYPH_MUTE);
        assert_eq!(volume_glyph(0.1, false), GLYPH_VOLUME[1]);
        assert_eq!(volume_glyph(1.0, false), GLYPH_VOLUME[3]);
    }

    #[test]
    fn tiles_follow_windows_order_on_two_pages_without_power_mode() {
        let t = tiles(&state());
        let ids: Vec<TileId> = t.iter().map(|t| t.id).collect();
        assert_eq!(
            ids,
            [
                TileId::Wifi,
                TileId::Bluetooth,
                TileId::Airplane,
                TileId::Accessibility,
                TileId::EnergySaver,
                TileId::LiveCaptions,
                TileId::NightLight,
                TileId::Hotspot,
                TileId::Nearby,
                TileId::Cast,
                TileId::Project,
                TileId::Mic,
                TileId::KeepAwake,
                TileId::DarkMode,
                TileId::VoiceTyping,
                TileId::ShowDesktop,
                TileId::Lock,
                TileId::Sleep,
            ]
        );
        assert_eq!(pages(t.len(), 9), 2);
        assert_eq!(pages(t.len(), 6), 3);
        // Each does something: a switch, a page, or a thing at once.
        for t in &t {
            let mut st = ControlsState { dark_mode: Some(false), airplane: Some(false), energy_saver: Some(false), night_light: Some(false), hotspot: Some(false), nearby: Some(false), ..state() };
            assert!(flip(&mut st, t.id).is_some() || detail_kind_of(t.id).is_some() || at_once(t.id).is_some(), "{:?}", t.id);
        }
    }

    #[test]
    fn wifi_tile_shows_the_network_name_only_while_on() {
        assert_eq!(tiles(&state())[0].label, "Home");
        let off = ControlsState { wifi: Some(false), ..state() };
        assert_eq!(tiles(&off)[0].label, "Wi-Fi");
        assert_eq!(tiles(&off)[0].state, TileState::Off);
    }

    #[test]
    fn missing_hardware_is_greyed_and_a_flip_does_nothing() {
        let mut st = state();
        assert_eq!(tiles(&st)[7].state, TileState::Missing);
        assert_eq!(flip(&mut st, TileId::Hotspot), None);
        assert_eq!(flip(&mut st, TileId::Bluetooth), Some(ControlAction::Bluetooth(true)));
        assert_eq!(st.bluetooth, Some(true));
        assert_eq!(flip(&mut st, TileId::Mic), Some(ControlAction::MicMute(true)));
    }

    #[test]
    fn wifi_page_puts_the_connected_network_first_with_disconnect() {
        use super::super::wifi::WifiNet;
        let st = ControlsState {
            networks: vec![
                WifiNet { ssid: "Home".into(), bars: 4, secure: true, connected: true, saved: true, lock: Lock::Wpa2(false) },
                WifiNet { ssid: "Cafe".into(), bars: 2, secure: false, connected: false, saved: false, lock: Lock::Open },
            ],
            ..state()
        };
        let rows = detail_rows(DetailKind::Wifi, &st, Some("Cafe"));
        assert_eq!(rows[0].control, RowControl::Button("Disconnect"));
        assert_eq!(rows[0].sub.as_deref(), Some("Connected, secured"));
        assert!(rows[0].selected);
        assert_eq!(rows[1].control, RowControl::Button("Connect"));
        assert_eq!(rows[1].sub.as_deref(), Some("Connecting…"));
        assert_eq!(rows[1].action, Some(CtlAction::WifiRow(1)));
    }

    #[test]
    fn a_connected_bluetooth_device_shows_its_battery_beside_connected() {
        use super::super::bluetooth::BtDevice;
        let dev = |name: &str, connected| BtDevice { address: name.into(), name: name.into(), connected, audio: true };
        let st = ControlsState { bt_devices: vec![dev("Buds", true), dev("Speaker", false)], bt_connected: Some(("Buds".into(), Some(80))), ..state() };
        let rows = detail_rows(DetailKind::Bluetooth, &st, None);
        assert_eq!(rows[0].sub.as_deref(), Some("Connected \u{00B7} 80%"));
        assert_eq!(rows[1].sub.as_deref(), Some("Paired"));
        // Not known yet: just connected.
        let unknown = ControlsState { bt_connected: Some(("Buds".into(), None)), ..st };
        assert_eq!(detail_rows(DetailKind::Bluetooth, &unknown, None)[0].sub.as_deref(), Some("Connected"));
    }

    #[test]
    fn project_page_lists_four_modes_and_marks_the_current_one() {
        let st = ControlsState { project: Some(ProjectMode::Extend), ..state() };
        let rows = detail_rows(DetailKind::Project, &st, None);
        assert_eq!(rows.len(), 4);
        assert_eq!(rows.iter().filter(|r| r.selected).map(|r| r.title.as_str()).collect::<Vec<_>>(), ["Extend"]);
    }

    #[test]
    fn accessibility_page_has_switches_and_skips_missing_items() {
        let mut st = state();
        st.access.magnifier = Some(true);
        st.access.sticky_keys = Some(false);
        let rows = detail_rows(DetailKind::Accessibility, &st, None);
        let got: Vec<(&str, RowControl)> = rows.iter().map(|r| (r.title.as_str(), r.control.clone())).collect();
        assert_eq!(got, [("Magnifier", RowControl::Switch(true)), ("Sticky keys", RowControl::Switch(false))]);
    }

    #[test]
    fn the_more_arrow_opens_a_page_for_wifi_bluetooth_accessibility_cast_and_project() {
        for id in [TileId::Wifi, TileId::Bluetooth, TileId::Accessibility, TileId::Cast, TileId::Project] {
            assert!(detail_kind_of(id).is_some(), "{id:?}");
        }
        assert_eq!(detail_kind_of(TileId::EnergySaver), None);
    }

    #[test]
    fn energy_saver_is_a_switch_that_flips_in_place_not_a_settings_link() {
        let mut st = ControlsState { energy_saver: Some(false), ..state() };
        assert_eq!(tiles(&st)[4].kind, TileKind::Switch);
        assert_eq!(flip(&mut st, TileId::EnergySaver), Some(ControlAction::EnergySaver(true)));
        assert_eq!(st.energy_saver, Some(true));
    }

    #[test]
    fn the_battery_says_how_long_it_lasts() {
        assert_eq!(battery_text(BatteryNote::Left(190)).as_deref(), Some("3 h 10 min"));
        assert_eq!(battery_text(BatteryNote::Left(45)).as_deref(), Some("45 min"));
        assert_eq!(battery_text(BatteryNote::None), None);
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_controls() {
        let mut c = ControlsPanel::new();
        c.state = Some(ControlsState {
            volume: Some((0.62, false)),
            brightness: Some(0.8),
            bluetooth: Some(true),
            airplane: Some(false),
            energy_saver: Some(false),
            night_light: Some(true),
            hotspot: Some(false),
            nearby: Some(false),
            battery: Some((84, false)),
            battery_note: BatteryNote::Left(190),
            dark_mode: Some(true),
            clock: ("10:42 AM".into(), "Mon 7 Dec".into()),
            outputs: vec![crate::controls::audio::Output { id: String::new(), name: "Speakers".into(), default: true }],
            ..state()
        });
        crate::ui::painter::shot::tab(PanelId::Controls, |p, area, hits| c.draw(p, area, hits));
        let st = c.state.as_mut().unwrap();
        (st.battery, st.battery_note, st.keep_awake) = (Some((62, true)), BatteryNote::Charging, true);
        (c.page, c.tiles_dirty) = (1, true);
        crate::ui::painter::shot::tab_as("tab-controls-2", PanelId::Controls, |p, area, hits| c.draw(p, area, hits));
        let st = c.state.as_mut().unwrap();
        (st.battery, st.battery_note) = (Some((9, false)), BatteryNote::Left(14));
        crate::ui::painter::shot::tab_as("tab-controls-low", PanelId::Controls, |p, area, hits| c.draw(p, area, hits));
        let st = c.state.as_mut().unwrap();
        (st.battery, st.error) = (None, Some("No sound device".into()));
        crate::ui::painter::shot::tab_as("tab-controls-error", PanelId::Controls, |p, area, hits| c.draw(p, area, hits));
    }

    /// A desktop PC on a cable: no radios, battery, microphone or brightness.
    #[test]
    fn a_pc_without_any_of_it_shows_grey_tiles_that_do_nothing() {
        let mut c = ControlsPanel::new();
        c.state = Some(ControlsState { volume: Some((0.4, false)), ..ControlsState::default() });
        let mut hits = Vec::new();
        crate::ui::painter::shot::take("controls-bare", 528, 202, |p| c.draw(p, RectF { x: 0.0, y: 0.0, w: 528.0, h: 202.0 }, &mut hits));
        let has = |a: CtlAction| hits.iter().any(|h| matches!(&h.action, Action::Ctl(b) if *b == a));
        for id in [TileId::Wifi, TileId::Bluetooth, TileId::Airplane, TileId::EnergySaver] {
            assert!(!has(CtlAction::Toggle(id)) && !has(CtlAction::More(id)), "{id:?}");
        }
        assert!(has(CtlAction::Toggle(TileId::LiveCaptions)));
        // What there is fills the first places.
        let order = present_first(tiles(c.state.as_ref().unwrap()));
        let ids: Vec<TileId> = order.iter().take(5).map(|t| t.id).collect();
        assert_eq!(ids, [TileId::Accessibility, TileId::LiveCaptions, TileId::Cast, TileId::Project, TileId::KeepAwake]);
    }

    #[test]
    fn the_brightness_slider_has_room_below_it_in_its_card() {
        // The open island's usual left column (the default 260 tall island).
        let left = RectF { x: 0.0, y: 0.0, w: 220.0, h: 166.0 };
        let (v, b) = left_cards(left);
        assert_eq!(v.h, VOLUME_CARD_H, "no empty space under the output");
        assert_eq!(b.y + b.h, left.y + left.h);
        // The slider's knob stands out of its bar: it keeps clear of the edge.
        assert!(b.h - BRIGHTNESS_BODY_H >= 2.0 * CARD_PAD, "{}", b.h);
    }

    #[test]
    fn the_screen_chip_shows_only_with_two_screens_and_switches_them() {
        use crate::controls::display::Screen;
        let mut c = ControlsPanel::new();
        let mut hits = Vec::new();
        let area = RectF { x: 0.0, y: 0.0, w: 528.0, h: 202.0 };
        let switch = |hits: &Vec<HitRegion>| hits.iter().any(|h| matches!(&h.action, Action::Ctl(CtlAction::SwitchScreen)));
        c.state = Some(ControlsState { brightness: Some(0.5), screen: Some(Screen::BuiltIn), screens: 1, ..state() });
        crate::ui::painter::shot::take("controls-one-screen", 528, 202, |p| c.draw(p, area, &mut hits));
        assert!(!switch(&hits));
        hits.clear();
        c.state = Some(ControlsState { brightness: Some(0.5), screen: Some(Screen::External(0)), screens: 2, ..state() });
        crate::ui::painter::shot::take("controls-two-screens", 528, 202, |p| c.draw(p, area, &mut hits));
        assert!(switch(&hits));
        assert_eq!(screen_name(Screen::External(1)), "Screen 2");
    }

    #[test]
    fn an_app_slider_being_dragged_keeps_its_place() {
        let app = |level| crate::controls::audio::AppVolume { key: "k".into(), name: "App".into(), level, muted: false };
        let incoming = ControlsState { apps: vec![app(0.1)], ..state() };
        assert_eq!(merged(incoming, Some((Slider::App(0), 0.7))).apps[0].level, 0.7);
    }

    #[test]
    fn five_outputs_fit_at_once_and_more_scroll_into_reach() {
        let out = |i| crate::controls::audio::Output { id: format!("id-{i}"), name: format!("Device {i}"), default: i == 6 };
        let mut c = ControlsPanel::new();
        c.state = Some(ControlsState { outputs: (0..7).map(out).collect(), ..state() });
        c.outputs_open = true;
        let area = RectF { x: 0.0, y: 0.0, w: 528.0, h: 202.0 };
        let mut hits = Vec::new();
        crate::ui::painter::shot::take("controls-outputs-top", 528, 202, |p| c.draw(p, area, &mut hits));
        let picked = |hits: &[HitRegion], idx| hits.iter().any(|h| matches!(&h.action, Action::Ctl(CtlAction::PickOutput(i)) if *i == idx));
        for i in 0..5 {
            assert!(picked(&hits, i), "output {i} should be clickable without scrolling");
        }
        c.on_hover(50.0, 80.0);
        assert!(c.smooth_wheel());
        assert!(c.on_wheel(-240));
        hits.clear();
        crate::ui::painter::shot::take("controls-outputs-scrolled", 528, 202, |p| c.draw(p, area, &mut hits));
        assert!(picked(&hits, 6), "output 6 should be clickable after scrolling");
    }

    fn wifi_page() -> ControlsPanel {
        let net = |ssid: &str, connected, saved, lock: Lock| WifiNet { ssid: ssid.into(), bars: 3, secure: lock != Lock::Open, connected, saved, lock };
        let two = Lock::Wpa2(false);
        let networks = vec![net("Home", true, true, two), net("Attic", false, false, two), net("Garden", false, true, two), net("Cafe", false, false, Lock::Open), net("Work", false, false, Lock::Other)];
        let mut c = ControlsPanel::new();
        c.state = Some(ControlsState { networks, list_ready: true, ..state() });
        c.detail = Some(DetailKind::Wifi);
        c
    }

    #[test]
    fn a_password_is_asked_for_only_where_windows_has_none() {
        let hwnd = HWND::default();
        for (i, asked) in [(1, true), (2, false), (3, false), (4, false)] {
            let mut c = wifi_page();
            assert!(c.click_network(i, hwnd));
            assert_eq!((c.key_page.is_some(), c.joining.is_some()), (asked, !asked), "network {i}");
            assert_eq!(c.click_network(3, hwnd), asked, "one try at a time");
        }
        let mut c = wifi_page();
        assert!(c.click_network(0, hwnd));
        assert!(c.key_page.is_none() && c.joining.is_none(), "it is left, not joined");
    }

    #[test]
    fn a_wrong_password_stays_on_its_page_and_the_right_one_closes_it() {
        let hwnd = HWND::default();
        let mut c = wifi_page();
        c.click_network(1, hwnd);
        let net = c.key_page.as_ref().unwrap().net.clone();
        c.key_page.as_mut().unwrap().field = Field::typed("short");
        assert!(!c.join_typed(), "no network could have it");
        c.key_page.as_mut().unwrap().field = Field::typed("long enough");
        assert!(c.join_typed() && c.on_its_way() == Some("Attic"));
        assert!(!c.join_typed(), "it is on its way already");
        c.joined(&net, &Err(JoinError::Password), hwnd);
        let k = c.key_page.as_ref().unwrap();
        assert!(k.wrong.is_some() && k.field.all_selected() && c.joining.is_none(), "it can be put right, or typed over");
        c.key_page.as_mut().unwrap().field = Field::typed("the right one");
        assert!(c.join_typed());
        c.joined(&net, &Ok(()), hwnd);
        assert!(c.key_page.is_none() && c.not_joined.is_none() && c.detail.is_some());
        assert!(c.on_its_way().is_none() && c.joining.as_ref().is_some_and(|j| j.done.is_some()), "said for a moment");
    }

    #[test]
    fn the_sign_fills_as_windows_gets_nearer_and_never_empties() {
        let lit = |a: [f32; 3]| a.map(|k| k >= 1.0);
        assert_eq!(lit(arcs(Step::Calling, 0, None, true)), [false, false, false]);
        assert_eq!(lit(arcs(Step::Found, 0, None, true)), [true, false, false]);
        assert_eq!(lit(arcs(Step::LetIn, 0, None, true)), [true, true, false]);
        assert_eq!(arcs(Step::Calling, 0, Some(5_000), true), [1.0; 3]);
        assert_eq!(arcs(Step::Calling, 0, Some(0), false), [1.0; 3], "at once without animations");
        // Only the next arc breathes, the ones after it wait.
        let (a, b) = (arcs(Step::Found, 0, None, true), arcs(Step::Found, 550, None, true));
        assert!(b[1] > a[1] + 0.3 && a[2] == 0.0 && b[2] == 0.0);
        assert!(shake(SHAKE_MS) == 0.0 && (0..SHAKE_MS).all(|t| shake(t).abs() <= 6.0));
    }

    #[test]
    fn back_while_joining_leads_to_the_list_and_the_try_goes_on() {
        let mut c = wifi_page();
        c.click_network(3, HWND::default());
        assert!(c.join_shown);
        assert!(c.close_detail() && c.detail.is_some() && !c.join_shown);
        assert_eq!(c.on_its_way(), Some("Cafe"));
    }

    #[test]
    fn a_saved_password_that_no_longer_fits_is_asked_for_again() {
        let mut c = wifi_page();
        c.click_network(2, HWND::default());
        let net = c.state.as_ref().unwrap().networks[2].clone();
        c.joined(&net, &Err(JoinError::Password), HWND::default());
        assert!(c.key_page.as_ref().is_some_and(|k| k.wrong.is_some() && k.net.ssid == "Garden"));
        // Back leads to the list first, then to the tiles.
        assert!(c.close_detail() && c.detail.is_some() && c.key_page.is_none());
        assert!(c.close_detail() && c.detail.is_none());
    }

    #[test]
    #[ignore = "pictures to look at"]
    fn picture_wifi_password() {
        for (name, text, shown, wrong) in [("empty", "", false, false), ("typed", "correct horse battery", false, false), ("shown", "correct horse battery", true, false), ("wrong", "correct horse battery", false, true)] {
            let mut c = wifi_page();
            let net = c.state.as_ref().unwrap().networks[1].clone();
            let mut field = Field::typed(text);
            if wrong {
                field.select_all();
            }
            c.key_page = Some(KeyPage { net, field, shown, wrong: wrong.then_some(1) });
            crate::ui::painter::shot::tab_as(&format!("tab-wifi-{name}"), PanelId::Controls, |p, area, hits| c.draw(p, area, hits));
        }
        let now = tick_ms();
        for (name, step, ago, done) in [("join-1", Step::Calling, 500, None), ("join-2", Step::Found, 400, None), ("join-3", Step::LetIn, 300, None), ("join-4", Step::LetIn, 900, Some(500)), ("join-slow", Step::Calling, 9_000, None)] {
            let mut c = wifi_page();
            let net = c.state.as_ref().unwrap().networks[1].clone();
            c.joining = Some(Joining { net, since: now - ago, step, stepped: now - ago, done: done.map(|d| now - d) });
            c.join_shown = true;
            crate::ui::painter::shot::tab_as(&format!("tab-wifi-{name}"), PanelId::Controls, |p, area, hits| c.draw(p, area, hits));
        }
        let mut c = wifi_page();
        crate::ui::painter::shot::tab_as("tab-wifi-list", PanelId::Controls, |p, area, hits| c.draw(p, area, hits));
    }

    #[test]
    fn a_held_bar_takes_windows_word_only_once_it_is_left_alone() {
        let mut h = Held::default();
        assert_eq!(h.hear(0.3, 0, 500), Some(0.3), "nobody touches it");
        h.touch(1_000);
        assert_eq!((h.hear(0.5, 1_100, 500), h.hear(0.6, 1_400, 500)), (None, None));
        assert_eq!(h.settle(1_450, 500), None);
        assert_eq!(h.settle(1_500, 500), Some(0.6), "the last one it said");
        assert_eq!((h.settle(1_600, 500), h.hear(0.7, 1_600, 500)), (None, Some(0.7)));
        // Moved on, what was heard before is out of date.
        h.touch(2_000);
        h.hear(0.1, 2_010, 500);
        h.touch(2_020);
        assert_eq!(h.settle(3_000, 500), None);
    }

    #[test]
    fn fast_scrolling_isnt_thrown_back_by_late_reports() {
        let _ui = crate::ui_thread();
        let (tx, _rx) = crate::events::EventSender::new(Default::default());
        let cfg = crate::config::Config::default();
        let dev = crate::render::device::RenderDevice::new().unwrap();
        let ctx = &mut Ctx { cfg: &cfg, tx: &tx, hwnd: Default::default(), dev: &dev };
        let mut c = ControlsPanel::new();
        c.state = Some(ControlsState { volume: Some((0.2, false)), brightness: Some(0.2), ..state() });
        c.vol_rect = RectF { x: 0.0, y: 0.0, w: 100.0, h: 50.0 };
        c.bright_rect = RectF { x: 0.0, y: 60.0, w: 100.0, h: 50.0 };
        for (y, notch) in [(20.0, 0.04), (80.0, 0.05)] {
            c.on_hover(20.0, y);
            for n in 1..=10 {
                assert!(c.on_wheel(120));
                // Windows tells of two notches ago, the service of the start.
                let late = 0.2 + notch * (n as f32 - 2.0).max(0.0);
                c.on_event(&AppEvent::Volume { level: late, muted: false }, ctx);
                c.on_event(&AppEvent::Brightness((late * 100.0) as u8), ctx);
                c.on_event(&AppEvent::Controls(ControlsState { volume: Some((0.2, false)), brightness: Some(0.2), ..state() }), ctx);
                let st = c.state.as_ref().unwrap();
                let now = if y < 60.0 { st.volume.unwrap().0 } else { st.brightness.unwrap() };
                assert!((now - 0.2 - notch * n as f32).abs() < 0.001, "notch {n}: {now}");
            }
        }
        assert!(c.tick_ms().is_some(), "looked at again when it is left alone");
    }

    #[test]
    fn detail_scrollbar_sits_in_outer_gutter_clear_of_row_buttons_and_footer_wheel_glides() {
        use super::super::wifi::WifiNet;
        let nets: Vec<WifiNet> = (0..6)
            .map(|i| WifiNet { ssid: format!("Network {i}"), bars: 4, secure: true, connected: i == 0, saved: i == 0, lock: Lock::Wpa2(false) })
            .collect();
        let mut c = ControlsPanel::new();
        c.state = Some(ControlsState { networks: nets, list_ready: true, ..state() });
        c.detail = Some(DetailKind::Wifi);
        let area = RectF { x: 16.0, y: 46.0, w: 508.0, h: 198.0 };
        let mut hits = Vec::new();
        let _ = crate::ui::scroll::take();
        crate::ui::painter::shot::take("controls-wifi-detail", 540, 260, |p| c.draw(p, area, &mut hits));
        let info = crate::ui::scroll::take().expect("overflowing wifi detail reports scroll");
        let thumb = info.thumb().expect("thumb shown when 6 rows overflow");
        // Thumb sits cleanly outside the row card right edge (`area.x + area.w`).
        assert!(thumb.x >= area.x + area.w + 3.0, "thumb at {} vs card right {}", thumb.x, area.x + area.w);
        // Grab hitbox must not overlap any row's Connect/Disconnect button.
        let btn = hits.iter().find(|h| matches!(h.action, Action::Ctl(CtlAction::WifiRow(0)))).expect("wifi row button");
        assert!(!info.grabs(btn.rect.x + btn.rect.w - 1.0, btn.rect.y + btn.rect.h / 2.0));
        // Content height excludes trailing 4 DIP gap.
        let expected_content = 6.0 * (DETAIL_ROW_H + 4.0) - 4.0;
        assert!((info.content - expected_content).abs() < 0.01);
        // Wheel over/below footer still requests smooth scrolling when animations are on.
        c.on_hover(area.x + 20.0, area.y + area.h + 4.0);
        let _ = c.on_wheel(-120);
        if crate::ui::hover::animations_on() {
            assert_eq!(c.glide_request(), Some(crate::ui::glide::Request::Wheel(-120)));
        }
    }
}
