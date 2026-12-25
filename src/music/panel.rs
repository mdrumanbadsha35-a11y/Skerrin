//! The music panel: art, title, artist, seek bar and transport buttons, plus
//! the closed island's live activity (art + equaliser) while playing.

use crate::i18n::tr;
use std::collections::VecDeque;
use std::sync::Arc;

use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;

use super::lyrics::{LyricLine, TrackQuery, current_line, fetch};
use super::hear::{BANDS, Beat};
use super::session::MusicService;
use super::timeline::{after_seek, estimate_position, steady_position};
use super::captions::Captions;
use super::{MediaSnapshot, MusicAction, Repeat, empty};
use crate::ui::ticker::{self, Way};
use crate::config::Rgba;
use crate::controls::audio::{AppVolume, Audio};
use crate::controls::panel::{Held, VOLUME_HELD_MS};
use crate::events::{AppEvent, EventSender};
use crate::layout::RectF;
use crate::log;
use crate::panels::{Ctx, Live, Panel, PanelId, Sung};
use crate::render::image::decode_art;
use crate::ui::brand::Brands;
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};

const ART: f32 = 88.0;
const ART_RADIUS: f32 = 16.0;
/// Decoded art size (px); big enough for the panel at 200 % scaling.
const ART_DECODE_PX: u32 = 192;
const GLYPH_PLAY: char = '\u{E768}';
const GLYPH_PAUSE: char = '\u{E769}';
const GLYPH_PREV: char = '\u{E892}';
const GLYPH_NEXT: char = '\u{E893}';
const GLYPH_MUSIC: char = '\u{E8D6}';
const GLYPH_SHUFFLE: char = '\u{E8B1}';
const GLYPH_REPEAT: char = '\u{E8EE}';
const GLYPH_REPEAT_ONE: char = '\u{E8ED}';

/// While the wave or the title moves or a button press fades: with each of
/// the display's frames (see `tick_ms` in `panels`). A timer's 16 ms come at 16
/// or 31, and everything here slid unevenly.
const FRAME_MS: u32 = 8;
/// How long a new line of lyrics takes to rise into place, and from how far.
pub const LINE_IN_MS: u64 = 280;
const LINE_RISE: f32 = 7.0;
/// How long a pressed button's glow takes to fade.
const PRESS_MS: u64 = 380;
/// How far a pressed previous or next darts to its side, and how much a pressed
/// button gives.
const DART: f32 = 5.0;
const GIVE: f32 = 0.16;
/// "Previous" this soon after the start (or a press of it) goes to the video
/// before, as players do.
const AGAIN_MS: u64 = 3_000;
/// Time for the seek wave to travel one wavelength.
const WAVE_PERIOD_MS: u64 = 1400;
const WAVE_LEN: f32 = 17.0;
const WAVE_AMP: f32 = 3.2;
const BUTTON_R: f32 = 22.0;

const SEEK_GAP: f32 = 24.0;
/// The buttons' column, and their centres from its right edge.
const CONTROLS_W: f32 = 156.0;
const PREV_FROM_RIGHT: f32 = 128.0;
const PLAY_FROM_RIGHT: f32 = 74.0;
const NEXT_FROM_RIGHT: f32 = 22.0;
/// The filled play/pause circle.
const PLAY_R: f32 = 23.0;
/// Clear space between the titles and the first button.
const TEXT_GAP: f32 = 16.0;
const CHIP_H: f32 = 18.0;
const CHIP_PAD: f32 = 7.0;
/// The badge's bars while paused.
const EQ_REST: f32 = 0.55;
/// The art's glow while playing.
const GLOW_ALPHA: u8 = 0x48;
/// How much the art darkens while paused.
const PAUSED_SHADE: u8 = 0x5C;
const LYRIC_H: f32 = 44.0;
/// The play buttons' centre, from the top of the controls column; the
/// volume row sits under them.
const CONTROLS_CY: f32 = 34.0;
const NO_LYRICS: &str = k!("No lyrics for this track");

/// The note shown in place of lyrics once a lookup found none.
fn lyric_note(on: bool, lines: Option<&Vec<LyricLine>>) -> Option<&'static str> {
    (on && lines.is_some_and(|l| l.is_empty())).then_some(NO_LYRICS)
}
const ON_ACCENT: Rgba = Rgba(0x10, 0x10, 0x12, 0xFF);

/// How far a line of lyrics has come in after `age_ms` (0 to 1, eased).
pub fn line_in(age_ms: u64, animate: bool) -> f32 {
    if !animate || age_ms >= LINE_IN_MS {
        return 1.0;
    }
    1.0 - (1.0 - age_ms as f32 / LINE_IN_MS as f32).powi(3)
}

fn v(x: f32, y: f32) -> windows::Foundation::Numerics::Vector2 {
    windows::Foundation::Numerics::Vector2 { x, y }
}

/// A filled polygon with softly rounded corners.
fn soft(p: &mut Painter, pts: &[windows::Foundation::Numerics::Vector2], c: Rgba) {
    p.fill_polygon(pts, c);
    let mut ring = pts.to_vec();
    ring.push(pts[0]);
    p.stroke(&ring, 2.5, c);
}

fn play_glyph(p: &mut Painter, cx: f32, cy: f32, s: f32, c: Rgba) {
    soft(p, &[v(cx - s * 0.36, cy - s * 0.5), v(cx + s * 0.5, cy), v(cx - s * 0.36, cy + s * 0.5)], c);
}

fn pause_glyph(p: &mut Painter, cx: f32, cy: f32, s: f32, c: Rgba) {
    let w = s * 0.3;
    for x in [cx - s * 0.12 - w, cx + s * 0.12] {
        p.round_rect(RectF { x, y: cy - s * 0.5, w, h: s }, 2.5, c);
    }
}

/// Two triangles pointing right (`dir` = 1) or left (`dir` = -1).
fn skip_glyph(p: &mut Painter, cx: f32, cy: f32, s: f32, dir: f32, c: Rgba) {
    let w = s * 0.5;
    let h = s * 0.62;
    for i in [0.0, 1.0] {
        let x0 = cx + dir * (i * w - w);
        soft(p, &[v(x0, cy - h / 2.0), v(x0 + dir * w, cy), v(x0, cy + h / 2.0)], c);
    }
}

/// How high the seek line's wave stands with such a sound: the bass most of all.
fn wave_height(beat: Option<Beat>) -> f32 {
    beat.map_or(1.0, |[bass, low, high, treble]| 0.3 + 0.5 * bass + 0.25 * low + 0.15 * high + 0.1 * treble)
}

/// `shown` on its way to `to` after `ms`: the sound comes thirty times a second,
/// and is drawn more often than that.
fn towards(shown: Beat, to: Beat, ms: u64) -> Beat {
    let part = 1.0 - (-(ms as f32) / 28.0).exp();
    std::array::from_fn(|i| shown[i] + (to[i] - shown[i]) * part)
}

/// How often the open panel must redraw: every frame while the wave moves
/// or a press glow fades, otherwise never.
fn frame_interval(moving: bool, press_age_ms: Option<u64>) -> Option<u32> {
    let fading = press_age_ms.is_some_and(|a| a <= PRESS_MS);
    (moving || fading).then_some(FRAME_MS)
}

/// The pressed button's glow strength, 1 at the press down to nothing (eased).
fn press_glow(age_ms: u64) -> Option<f32> {
    if age_ms >= PRESS_MS {
        return None;
    }
    let rem = 1.0 - age_ms as f32 / PRESS_MS as f32;
    Some(rem * rem)
}

/// How far into the press a button is out of its place, 0 at both ends: quickly
/// there, softly back.
fn dart(glow: f32) -> f32 {
    // `glow` is the square of what is left of the time.
    let gone = 1.0 - glow.max(0.0).sqrt();
    (std::f32::consts::PI * gone.powf(0.6)).sin().max(0.0)
}

/// Whether "previous" is meant for the video before, not for this one's start.
fn wants_the_one_before(pos_ms: u64, since_press: Option<u64>) -> bool {
    pos_ms <= AGAIN_MS || since_press.is_some_and(|a| a <= AGAIN_MS)
}

/// Where the travelling wave is at `now_ms`, in radians.
fn wave_phase(now_ms: u64) -> f32 {
    (now_ms % WAVE_PERIOD_MS) as f32 / WAVE_PERIOD_MS as f32 * std::f32::consts::TAU
}

/// Optimistic local change after a button press, so the panel reacts
/// before the app reports back; the next snapshot replaces it.
fn local_update(s: &mut MediaSnapshot, a: MusicAction, now: u64) {
    match a {
        MusicAction::PlayPause => {
            s.position_ms = estimate_position(s, now);
            s.updated_at_ms = now;
            s.playing = !s.playing;
        }
        MusicAction::Seek(f) => {
            s.position_ms = (f.clamp(0.0, 1.0) as f64 * s.duration_ms as f64) as u64;
            s.updated_at_ms = now;
        }
        MusicAction::Next | MusicAction::Prev => {
            s.position_ms = 0;
            s.updated_at_ms = now;
        }
        MusicAction::Shuffle(on) => s.shuffle = Some(on),
        MusicAction::Repeat(r) => s.repeat = Some(r),
    }
}

/// What a button really does. A player that offers no previous or next (most
/// videos in a browser) can still be sent to the start, or to the end, where it
/// goes on to the next one by itself.
fn does(s: &MediaSnapshot, a: MusicAction) -> Option<MusicAction> {
    let seeks = s.can_seek && s.duration_ms > 0;
    match a {
        MusicAction::Prev if !s.can_prev => seeks.then_some(MusicAction::Seek(0.0)),
        MusicAction::Next if !s.can_next => seeks.then_some(MusicAction::Seek(1.0)),
        a => Some(a),
    }
}

/// Where the art, the titles and the buttons go in a row at `top`: the
/// titles end `TEXT_GAP` before the first button, however long they are.
fn row_boxes(area: RectF, top: f32) -> (RectF, RectF, RectF) {
    let art = RectF { x: area.x, y: top, w: ART, h: ART };
    let ctl = RectF { x: area.x + area.w - CONTROLS_W, y: top, w: CONTROLS_W, h: ART };
    let tx = art.x + ART + 18.0;
    let first_button = ctl.x + ctl.w - PREV_FROM_RIGHT - BUTTON_R;
    (art, RectF { x: tx, y: top, w: first_button - TEXT_GAP - tx, h: ART }, ctl)
}

/// The three bars on the art's badge (heights, 0.25 to 1): moving with the
/// wave's `phase` while playing, low and still while paused.
/// With `beat` they are the music's own: bass, middle and treble.
fn eq_bars(phase: Option<f32>, beat: Option<Beat>) -> [f32; 3] {
    let Some(ph) = phase else { return [EQ_REST; 3] };
    if let Some([bass, low, high, treble]) = beat {
        return [bass, low.max(high), treble].map(|b| 0.2 + 0.8 * b);
    }
    // Whole multiples of the phase: each bar is back where it was every round.
    [(1.0, 0.0), (2.0, 1.9), (3.0, 4.1)].map(|(k, off): (f32, f32)| 0.25 + 0.75 * (0.5 + 0.5 * (ph * k + off).sin()))
}

/// Dark on a light colour, white on a dark one: what reads on `c`.
fn ink_on(c: Rgba) -> Rgba {
    let lum = 0.299 * f32::from(c.0) + 0.587 * f32::from(c.1) + 0.114 * f32::from(c.2);
    if lum >= 140.0 { ON_ACCENT } else { Rgba(0xFF, 0xFF, 0xFF, 0xFF) }
}

/// A small rounded label; returns how wide it is.
fn chip(p: &mut Painter, x: f32, y: f32, label: &str, fg: Rgba, bg: Rgba) -> f32 {
    let st = TextStyle { size: 10.5, weight: 600, color: fg, align: Align::Center, ..TextStyle::default() };
    let w = p.text_width(label, &st).ceil() + 2.0 * CHIP_PAD;
    let r = RectF { x, y, w, h: CHIP_H };
    chip_back(p, r, bg);
    p.text(label, r, &st);
    w
}

fn chip_back(p: &mut Painter, r: RectF, bg: Rgba) {
    let border = if p.is_dark() { Rgba(0xFF, 0xFF, 0xFF, 0x16) } else { Rgba(0x00, 0x00, 0x00, 0x12) };
    p.round_rect(r, CHIP_H / 2.0, bg);
    p.round_rect_stroke(r, CHIP_H / 2.0, p.hairline(), border);
}

/// Title, artist (in the accent colour), then the app it plays in and,
/// while paused, a "Paused" label. A long title slides by.
fn draw_titles(p: &mut Painter, r: RectF, s: &MediaSnapshot, accent: Rgba, playing: bool) {
    let theme = p.theme.clone();
    let mid = r.y + r.h / 2.0;
    let title = TextStyle { size: 18.0, weight: 700, color: theme.text, ..TextStyle::default() };
    let name = if s.title.is_empty() { tr("Unknown title") } else { s.title.as_str() };
    ticker::title(p, name, RectF { y: mid - 32.0, h: 26.0, ..r }, &title, Way::Loop, crate::ui::hover::animations_on());
    let artist = TextStyle { size: 13.5, weight: 600, color: accent, ..TextStyle::default() };
    let app = app_name(&s.app_id);
    // Browsers often send no artist: where it plays goes in its place, once.
    let (second, app_chip) = if s.artist.is_empty() { (app.as_str(), None) } else { (s.artist.as_str(), Some(app.as_str())) };
    p.text(second, RectF { y: mid - 5.0, h: 20.0, ..r }, &artist);
    let Rgba(red, green, blue, _) = theme.text;
    let faint = Rgba(red, green, blue, 0x16);
    let mut x = r.x;
    if let Some(app) = app_chip.filter(|a| !a.is_empty()) {
        x += chip(p, x, mid + 19.0, app, theme.subtext, faint) + 6.0;
    }
    if !playing {
        let Rgba(ar, ag, ab, _) = accent;
        chip(p, x, mid + 19.0, tr("Paused"), accent, Rgba(ar, ag, ab, 0x26));
    }
}

/// Previous, play/pause (a filled circle in the accent) and next, at the
/// right of `r`. A side button that can do nothing is dimmed and no target.
fn draw_controls(
    p: &mut Painter,
    r: RectF,
    playing: bool,
    sides: [bool; 2],
    accent: Rgba,
    glow: Option<(MusicAction, f32)>,
    hits: &mut Vec<HitRegion>,
) {
    let theme = p.theme.clone();
    let c = theme.text;
    let disabled_c = Rgba(theme.subtext.0, theme.subtext.1, theme.subtext.2, 0x4D);
    let cy = r.y + CONTROLS_CY;
    let right = r.x + r.w;
    let (prev, play, next) = (right - PREV_FROM_RIGHT, right - PLAY_FROM_RIGHT, right - NEXT_FROM_RIGHT);
    let pressed = |a: MusicAction| glow.filter(|(g, _)| *g == a).map(|(_, k)| k);
    let animate = crate::ui::hover::animations_on();
    for (x, a) in [(prev, MusicAction::Prev), (play, MusicAction::PlayPause), (next, MusicAction::Next)] {
        let Some(k) = pressed(a) else { continue };
        // A ring that runs out from under the button.
        let c = if a == MusicAction::PlayPause { accent } else { theme.text };
        let base = if a == MusicAction::PlayPause { PLAY_R } else { BUTTON_R * 0.8 };
        p.circle(x, cy, base + 9.0 * (1.0 - k), Rgba(c.0, c.1, c.2, (k * 76.0) as u8));
    }
    // A pressed one darts the way it points, and gives a little.
    let side = |p: &mut Painter, x: f32, dir: f32, a: MusicAction, on: bool| {
        let d = pressed(a).filter(|_| animate).map_or(0.0, dart);
        skip_glyph(p, x + dir * DART * d, cy, 18.0 * (1.0 - GIVE * d), dir, if on { c } else { disabled_c });
    };
    side(p, prev, -1.0, MusicAction::Prev, sides[0]);
    let press = pressed(MusicAction::PlayPause).filter(|_| animate);
    let play_r = PLAY_R * (1.0 - 0.5 * GIVE * press.map_or(0.0, dart));
    let play_box = RectF { x: play - play_r, y: cy - play_r, w: 2.0 * play_r, h: 2.0 * play_r };
    p.circle(play, cy, play_r, accent);
    p.sheen(play_box, play_r, Rgba(0xFF, 0xFF, 0xFF, 0xFF), if p.is_dark() { 36 } else { 44 });
    p.round_rect_stroke(play_box, play_r, p.hairline(), Rgba(0xFF, 0xFF, 0xFF, if p.is_dark() { 0x38 } else { 0x50 }));
    let ink = ink_on(accent);
    // The old sign shrinks away while the new one grows in its place.
    let turn = press.map_or(1.0, |k| ((1.0 - k.sqrt()) * 1.6).min(1.0));
    let mut sign = |playing: bool, k: f32| {
        let (s, ink) = (18.0 * (0.45 + 0.55 * k), Rgba(ink.0, ink.1, ink.2, (255.0 * k) as u8));
        if playing {
            pause_glyph(p, play, cy, s, ink);
        } else {
            play_glyph(p, play + 2.0, cy, s, ink);
        }
    };
    if turn < 1.0 {
        sign(!playing, (1.0 - 2.0 * turn).max(0.0));
    }
    sign(playing, (2.0 * turn - 1.0).max(0.0));
    side(p, next, 1.0, MusicAction::Next, sides[1]);
    for (x, a, on) in [(prev, MusicAction::Prev, sides[0]), (play, MusicAction::PlayPause, true), (next, MusicAction::Next, sides[1])] {
        if !on {
            continue;
        }
        let rect = RectF { x: x - BUTTON_R, y: cy - BUTTON_R, w: 2.0 * BUTTON_R, h: 2.0 * BUTTON_R };
        if a != MusicAction::PlayPause {
            p.light_as(rect.inset(3.0), BUTTON_R - 3.0);
        }
        hits.push(HitRegion { rect, action: Action::Music(a), drag: false });
    }
}

/// What a switch under the seek line shows.
enum Sign<'a> {
    Word(&'a str),
    Glyph(char),
}

/// A sign's chip is a little wider than high, so it looks like the others.
const SIGN_W: f32 = 28.0;

/// The switches under the seek line, between the two times: each a small
/// label or sign, in the accent colour while on.
fn draw_switches(p: &mut Painter, r: RectF, switches: &[(Sign, Action, bool)], accent: Rgba, hits: &mut Vec<HitRegion>) {
    const GAP: f32 = 8.0;
    let theme = p.theme.clone();
    let st = TextStyle { size: 10.5, weight: 600, ..TextStyle::default() };
    let widths: Vec<f32> = switches
        .iter()
        .map(|(s, _, _)| match s {
            Sign::Word(l) => p.text_width(l, &st).ceil() + 2.0 * CHIP_PAD,
            Sign::Glyph(_) => SIGN_W,
        })
        .collect();
    let all = widths.iter().sum::<f32>() + GAP * switches.len().saturating_sub(1) as f32;
    let mut x = r.x + ((r.w - all) / 2.0).round();
    let tone = |c: Rgba, a: u8| Rgba(c.0, c.1, c.2, a);
    for ((sign, action, on), w) in switches.iter().zip(widths) {
        let (fg, bg) = if *on { (accent, tone(accent, 0x2E)) } else { (theme.subtext, tone(theme.text, 0x12)) };
        match sign {
            Sign::Word(label) => _ = chip(p, x, r.y, label, fg, bg),
            Sign::Glyph(g) => {
                let r = RectF { x, y: r.y, w, h: CHIP_H };
                chip_back(p, r, bg);
                p.icon(*g, r, 11.0, fg);
            }
        }
        p.light_as(RectF { x, y: r.y, w, h: CHIP_H }, CHIP_H / 2.0);
        hits.push(HitRegion { rect: RectF { x, y: r.y - 3.0, w, h: CHIP_H + 6.0 }, action: action.clone(), drag: false });
        x += w + GAP;
    }
}

/// The seek line: a wave for the played part (flat while paused), a pill
/// thumb, and a plain track for the rest. `r.y` is the line's centre.
fn draw_seek(p: &mut Painter, r: RectF, frac: f32, phase: Option<f32>, high: f32, accent: Rgba) {
    let theme = p.theme.clone();
    let (x0, x1, y) = (r.x + 1.5, r.x + r.w - 1.5, r.y);
    let thumb = x0 + (x1 - x0) * frac.clamp(0.0, 1.0);
    if thumb - 6.0 > x0 {
        let (amp, ph) = phase.map_or((0.0, 0.0), |ph| (WAVE_AMP * high, ph));
        let pts = crate::ui::curves::wave_points(x0, thumb - 6.0, y, amp, WAVE_LEN, ph, 10.0);
        // Paused, the played part rests a little dimmer.
        let c = if phase.is_some() { accent } else { Rgba(accent.0, accent.1, accent.2, 0xA0) };
        p.stroke(&pts, 3.0, c);
    }
    if thumb + 6.0 < x1 {
        let track_alpha = if p.is_dark() { 0x2C } else { 0x24 };
        p.stroke(&[v(thumb + 6.0, y), v(x1, y)], 3.0, Rgba(theme.text.0, theme.text.1, theme.text.2, track_alpha));
    }
    let pill = RectF { x: thumb - 2.0, y: y - 8.0, w: 4.0, h: 16.0 };
    p.round_rect(pill, 2.0, theme.text);
    let thumb_ring = if p.is_dark() { Rgba(0x00, 0x00, 0x00, 0x38) } else { Rgba(0x00, 0x00, 0x00, 0x22) };
    p.round_rect_stroke(pill, 2.0, p.hairline(), thumb_ring);
}

/// Lyrics kept for this many recent tracks.
const LYRICS_CACHE: usize = 20;

type TrackKey = (String, String);

/// What is left, counted in whole seconds: it changes together with the time
/// that has passed, not a moment later.
fn left_ms(duration: u64, shown: u64) -> u64 {
    (duration / 1000).saturating_sub(shown / 1000) * 1000
}

pub fn fmt_time(ms: u64) -> String {
    let s = ms / 1000;
    let (h, m, s) = (s / 3600, (s / 60) % 60, s % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// A short name for the app behind a media session (its AppUserModelID).
pub fn app_name(app_id: &str) -> String {
    let lower = app_id.to_ascii_lowercase();
    let known = [
        ("spotify", "Spotify"),
        ("chrome", "Chrome"),
        ("msedge", "Edge"),
        ("opera", "Opera"),
        ("brave", "Brave"),
        ("vivaldi", "Vivaldi"),
        ("308046b0af4a39cb", "Firefox"),
        ("firefox", "Firefox"),
        ("zunemusic", "Media Player"),
        ("applemusic", "Apple Music"),
        ("youtube", "YouTube"),
    ];
    if let Some((_, name)) = known.iter().find(|(k, _)| lower.contains(k)) {
        return (*name).to_string();
    }
    let last = app_id.rsplit(['!', '\\', '/']).next().unwrap_or(app_id);
    let stem = last.strip_suffix(".exe").or_else(|| last.strip_suffix(".EXE")).unwrap_or(last);
    let mut c = stem.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c.flat_map(|ch| ch.to_lowercase())).collect(),
        None => String::new(),
    }
}

/// The audio row of the player behind a media session, matched by program
/// name: the session's AppUserModelID names it ("Spotify.exe", "Chrome",
/// "SpotifyAB.SpotifyMusic_...!Spotify"), while a row's key is its exe path.
/// None when nothing matches, and the caller keeps the master volume.
fn player_row<'a>(apps: &'a [AppVolume], app_id: &str) -> Option<&'a AppVolume> {
    apps.iter().find(|a| is_player(&a.key, app_id))
}

/// Whether the program `path` is the player that calls itself `app_id`.
pub fn is_player(path: &str, app_id: &str) -> bool {
    let id = app_id.to_ascii_lowercase();
    // Firefox publishes a hash of its install path instead of its name.
    let id = if id == "308046b0af4a39cb" { "firefox".to_string() } else { id };
    let tokens: Vec<&str> = id.split(|c: char| !c.is_ascii_alphanumeric()).filter(|t| !t.is_empty()).collect();
    let exe = path.rsplit(['\\', '/']).next().unwrap_or(path).to_ascii_lowercase();
    let stem = exe.strip_suffix(".exe").unwrap_or(&exe);
    !stem.is_empty() && tokens.iter().any(|t| *t == stem || (stem.len() >= 4 && t.starts_with(stem)))
}

fn now_ms() -> u64 {
    crate::ui::glide::ticks_ms()
}

pub struct MusicPanel {
    svc: MusicService,
    snap: Option<MediaSnapshot>,
    art_src: Option<Arc<Vec<u8>>>,
    art: Option<ID2D1Bitmap1>,
    art_accent: Option<Rgba>,
    /// Seek fraction while the user drags the bar.
    drag: Option<f32>,
    lyrics_on: bool,
    /// The line being sung also shows on the closed island.
    lyrics_closed: bool,
    /// Windows' live captions; `None` where there are none.
    captions: Option<bool>,
    /// They run for this tab, unseen, and what they wrote last.
    captioning: Option<Captions>,
    said: String,
    /// The place the user went to, in which track, and when.
    sought: Option<(TrackKey, u64, u64)>,
    /// Recent tracks' lyrics (empty = looked up, none found).
    lyrics: VecDeque<(TrackKey, Vec<LyricLine>)>,
    lyrics_pending: Option<TrackKey>,
    /// The last button pressed and when, for its fading glow.
    pressed: Option<(MusicAction, u64)>,
    /// How the music sounds, how that is drawn, and when it was drawn. None:
    /// it isn't listened to.
    beat: Option<Beat>,
    drawn: (Beat, u64),
    /// A player that can't be listened to.
    deaf: Option<String>,
    /// The volume while it is being moved.
    held: Held<(f32, bool)>,
    /// The position last shown, for the track it belongs to.
    shown_pos: Option<(TrackKey, u64)>,
    /// The volume row's level and mute: the player's own when its audio
    /// session is found (`volume_key` is then its exe path), else the
    /// speakers' master volume.
    audio: Option<Audio>,
    volume: Option<(f32, bool)>,
    volume_key: Option<String>,
    /// For while nothing plays.
    last: Option<empty::Last>,
    places: Vec<empty::Place>,
    brands: Brands,
}

impl MusicPanel {
    pub fn new(tx: EventSender) -> Self {
        MusicPanel {
            svc: MusicService::start(tx),
            snap: None,
            art_src: None,
            art: None,
            art_accent: None,
            drag: None,
            lyrics_on: false,
            lyrics_closed: false,
            captions: None,
            captioning: None,
            said: String::new(),
            sought: None,
            lyrics: VecDeque::new(),
            lyrics_pending: None,
            pressed: None,
            beat: None,
            drawn: ([0.0; BANDS], 0),
            deaf: None,
            held: Held::default(),
            shown_pos: None,
            audio: None,
            volume: None,
            volume_key: None,
            last: None,
            places: Vec::new(),
            brands: Brands::default(),
        }
    }

    /// Re-reads the default speaker (it may have changed) and the volume
    /// row: the followed player's own level when its session is found, so
    /// the slider moves that player and not everything; else the master.
    fn refresh_volume(&mut self) {
        self.audio = Audio::new().ok();
        self.volume_key = None;
        self.volume = self.audio.as_ref().and_then(Audio::volume);
        let row = match (&self.audio, &self.snap) {
            (Some(audio), Some(snap)) => player_row(&audio.apps(), &snap.app_id).map(|r| (r.level, r.muted, r.key.clone())),
            _ => None,
        };
        if let Some((level, muted, key)) = row {
            self.volume = Some((level, muted));
            self.volume_key = Some(key);
        }
    }

    /// The volume row under the play buttons: a mute button and a bar.
    fn draw_volume(&self, p: &mut Painter, r: RectF, accent: Rgba, hits: &mut Vec<HitRegion>) {
        let Some((level, muted)) = self.volume else { return };
        let theme = p.theme.clone();
        let y = r.y + r.h - 10.0;
        let icon = RectF { x: r.x + 4.0, y: y - 10.0, w: 20.0, h: 20.0 };
        p.icon(crate::controls::panel::volume_glyph(level, muted), icon, 12.0, theme.subtext);
        p.light_as(icon, icon.w * 0.5);
        hits.push(HitRegion { rect: icon, action: Action::ToggleMute, drag: false });
        let x = icon.x + icon.w + 8.0;
        let bar = RectF { x, y: y - 6.0, w: r.x + r.w - 10.0 - x, h: 12.0 };
        p.slider(bar, level, if muted { theme.subtext } else { accent });
        // A taller grab area than the bar; x and width must match the bar.
        hits.push(HitRegion { rect: RectF { y: bar.y - 5.0, h: bar.h + 10.0, ..bar }, action: Action::VolumeBar, drag: true });
    }

    fn lines_for(&self, key: &TrackKey) -> Option<&Vec<LyricLine>> {
        self.lyrics.iter().find(|(k, _)| k == key).map(|(_, l)| l)
    }

    fn maybe_fetch_lyrics(&mut self, ctx: &Ctx) {
        self.lyrics_on = ctx.cfg.music.lyrics;
        self.lyrics_closed = ctx.cfg.music.lyrics_closed;
        self.fetch_lyrics(ctx.tx);
    }

    /// Asks LRCLIB once per track, only when lyrics are turned on.
    fn fetch_lyrics(&mut self, tx: &EventSender) {
        let Some(s) = &self.snap else { return };
        if !self.lyrics_on || s.title.is_empty() {
            return;
        }
        let key = (s.title.clone(), s.artist.clone());
        if self.lines_for(&key).is_some() || self.lyrics_pending.as_ref() == Some(&key) {
            return;
        }
        self.lyrics_pending = Some(key.clone());
        fetch(tx.clone(), TrackQuery { key, album: s.album.clone(), duration_ms: s.duration_ms });
    }

    /// The lyrics of what plays, when they are on and there are any.
    fn lines_on(&self, s: &MediaSnapshot) -> Option<&[LyricLine]> {
        let lines = self.lines_for(&(s.title.clone(), s.artist.clone())).filter(|_| self.lyrics_on)?;
        (!lines.is_empty()).then_some(lines)
    }

    /// The line being sung, how long it has been (ms), and the one after it.
    /// Before the first, only that one: the tab keeps its shape.
    fn lyric_pair(&self, s: &MediaSnapshot, pos_ms: u64) -> Option<(String, u64, String)> {
        let lines = self.lines_on(s)?;
        let Some(i) = current_line(lines, pos_ms) else { return Some((String::new(), 0, lines[0].text.clone())) };
        let next = lines.get(i + 1).map(|l| l.text.clone()).unwrap_or_default();
        Some((lines[i].text.clone(), pos_ms - u64::from(lines[i].at_ms), next))
    }

    /// The same for the closed island, which is drawn again at each line.
    fn sung(&self, s: &MediaSnapshot, pos_ms: u64) -> Option<Sung> {
        let lines = self.lines_on(s).filter(|_| self.lyrics_closed)?;
        let i = current_line(lines, pos_ms);
        let rate = if s.rate.is_finite() && s.rate > 0.0 { s.rate } else { 1.0 };
        let next = lines.get(i.map_or(0, |i| i + 1)).map(|l| (u64::from(l.at_ms).saturating_sub(pos_ms) as f64 / rate).ceil() as u32);
        Some(Sung {
            line: i.map(|i| lines[i].text.trim().to_string()).unwrap_or_default(),
            age_ms: i.map_or(0, |i| pos_ms - u64::from(lines[i].at_ms)),
            next_ms: next.map(|n| n.max(1)),
        })
    }

    /// What is being said, in the lyrics' place. Not before the first words:
    /// the closed island keeps its size until there is something to read.
    fn caption(&self) -> Option<Sung> {
        self.captioning.as_ref()?;
        (!self.said.is_empty()).then(|| Sung { line: self.said.clone(), age_ms: LINE_IN_MS, next_ms: None })
    }

    /// Where playback is, as far as the player can be believed.
    fn position(&self, s: &MediaSnapshot, now: u64) -> u64 {
        let estimate = estimate_position(s, now);
        match &self.sought {
            Some((key, to, at)) if key.0 == s.title && key.1 == s.artist => after_seek(s, estimate, *to, now.saturating_sub(*at)),
            _ => estimate,
        }
    }

    /// Looks whether live captions run, away from the UI thread.
    fn ask_captions(&self, tx: &EventSender) {
        // Ours say themselves when they end.
        if self.captioning.is_some() {
            return;
        }
        let tx = tx.clone();
        crate::net::spawn("captions", move || tx.send(AppEvent::Captions(crate::controls::access::live_captions())));
    }

    fn accent(&self, theme_accent: Rgba) -> Rgba {
        self.art_accent.unwrap_or(theme_accent)
    }

    fn update_art(&mut self, ctx: &Ctx) {
        let src = self.snap.as_ref().and_then(|s| s.art.clone());
        let same = match (&src, &self.art_src) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        self.art = None;
        self.art_accent = None;
        if let Some(bytes) = &src {
            match decode_art(ctx.dev, bytes, ART_DECODE_PX) {
                Ok(a) => {
                    self.art = Some(a.bitmap);
                    self.art_accent = a.accent;
                }
                Err(e) => log::debug(&format!("album art decode failed: {e}")),
            }
        }
        self.art_src = src;
    }

    /// Optimistic local update so buttons feel instant; the next snapshot
    /// from the session replaces it.
    fn apply_local(&mut self, a: MusicAction) {
        let now = now_ms();
        if let (MusicAction::Shuffle(_) | MusicAction::Repeat(_), Some(s)) = (a, &mut self.snap) {
            // The track goes on as it was.
            return local_update(s, a, now);
        }
        if !matches!(a, MusicAction::Seek(_)) {
            self.pressed = Some((a, now));
        }
        if let Some(s) = &mut self.snap {
            local_update(s, a, now);
            self.sought = matches!(a, MusicAction::Seek(_)).then(|| ((s.title.clone(), s.artist.clone()), s.position_ms, now));
        }
        // A seek or track change is a real jump: don't hold the old time.
        self.shown_pos = None;
    }

    /// Album art (or a placeholder): glowing in the accent while playing,
    /// darker while paused, with a badge of bars on its corner that move
    /// with the music (`phase`).
    fn draw_art(&self, p: &mut Painter, art: RectF, accent: Rgba, phase: Option<f32>, beat: Option<Beat>) {
        let theme = p.theme.clone();
        if phase.is_some() {
            p.glow(art.x + art.w / 2.0, art.y + art.h / 2.0, art.w * 0.9, Rgba(accent.0, accent.1, accent.2, GLOW_ALPHA));
        }
        let dark = p.is_dark();
        let hair = p.hairline();
        match &self.art {
            Some(bmp) => {
                p.image(bmp, art, ART_RADIUS);
                if dark {
                    p.sheen(art, ART_RADIUS, Rgba(0xFF, 0xFF, 0xFF, 0xFF), 14);
                }
            }
            _ => {
                p.round_rect(art, ART_RADIUS, Rgba(theme.text.0, theme.text.1, theme.text.2, if dark { 0x14 } else { 0x0E }));
                p.icon(GLYPH_MUSIC, art, 28.0, theme.subtext);
            }
        }
        if phase.is_none() {
            p.round_rect(art, ART_RADIUS, Rgba(0, 0, 0, if dark { PAUSED_SHADE } else { 0x38 }));
        }
        let art_border = if dark { Rgba(0xFF, 0xFF, 0xFF, 0x24) } else { Rgba(0x00, 0x00, 0x00, 0x1A) };
        p.round_rect_stroke(art, ART_RADIUS, hair, art_border);

        let ring = RectF { x: art.x + art.w - 22.0, y: art.y + art.h - 22.0, w: 28.0, h: 28.0 };
        let ring_bg = if dark { Rgba(0x10, 0x12, 0x18, 0xC8) } else { Rgba(0xFF, 0xFF, 0xFF, 0xD8) };
        p.round_rect(ring, 9.5, ring_bg);
        p.round_rect_stroke(ring, 9.5, hair, if dark { Rgba(0xFF, 0xFF, 0xFF, 0x22) } else { Rgba(0x00, 0x00, 0x00, 0x14) });
        let badge = ring.inset(2.5);
        p.round_rect(badge, 7.5, accent);
        p.sheen(badge, 7.5, Rgba(0xFF, 0xFF, 0xFF, 0xFF), 24);
        let ink = ink_on(accent);
        let (bar_w, gap, tall) = (2.6, 2.4, badge.h * 0.56);
        let x0 = badge.x + (badge.w - 3.0 * bar_w - 2.0 * gap) / 2.0;
        let bottom = badge.y + (badge.h + tall) / 2.0;
        for (i, h) in eq_bars(phase, beat).into_iter().enumerate() {
            let x = x0 + i as f32 * (bar_w + gap);
            p.round_rect(RectF { x, y: bottom - tall * h, w: bar_w, h: tall * h }, bar_w / 2.0, ink);
        }
    }
}

impl Panel for MusicPanel {
    fn id(&self) -> PanelId {
        PanelId::Music
    }

    fn on_open(&mut self, ctx: &mut Ctx) {
        // At rest until the first sound has come, a moment later.
        let hears = crate::ui::hover::animations_on() && self.snap.as_ref().is_some_and(|s| self.deaf.as_ref() != Some(&s.app_id));
        self.beat = hears.then_some([0.0; BANDS]);
        self.maybe_fetch_lyrics(ctx);
        self.ask_captions(ctx.tx);
        if self.snap.is_none() {
            self.places = empty::places(ctx.dev, &ctx.cfg.music.player, ctx.cfg.taskbar.pinned.as_deref().unwrap_or_default(), ctx.cfg.music.icons_only);
        }
    }

    fn on_close(&mut self, _ctx: &mut Ctx) {
        self.drag = None;
        self.beat = None;
    }

    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let Some(s) = self.snap.clone() else { return empty::draw(p, area, self.last.as_ref(), &self.places, &mut self.brands, hits) };
        let accent = self.accent(theme.accent);
        let now = now_ms();
        let key = (s.title.clone(), s.artist.clone());
        let last = self.shown_pos.as_ref().filter(|(k, _)| *k == key).map(|(_, p)| *p);
        let pos = steady_position(last, self.position(&s, now), s.playing);
        let lyric = self.lyric_pair(&s, pos);
        let note = lyric_note(self.lyrics_on, self.lines_for(&key));
        self.shown_pos = Some((key, pos));
        let captioned = self.captioning.is_some();
        let block = ART + SEEK_GAP + 26.0 + if captioned || lyric.is_some() || note.is_some() { LYRIC_H } else { 0.0 };
        let top = (area.y + (area.h - block) / 2.0).max(area.y).round();
        let (art, text, ctl) = row_boxes(area, top);
        let phase = s.playing.then(|| wave_phase(now));
        let beat = self.beat.map(|to| {
            let (shown, at) = self.drawn;
            self.drawn = (towards(shown, to, now.saturating_sub(at)), now);
            self.drawn.0
        });
        self.draw_art(p, art, accent, phase, beat);
        draw_titles(p, text, &s, accent, s.playing);
        let glow = self.pressed.and_then(|(a, at)| press_glow(now.saturating_sub(at)).map(|k| (a, k)));
        let sides = [MusicAction::Prev, MusicAction::Next].map(|a| does(&s, a).is_some());
        draw_controls(p, ctl, s.playing, sides, accent, glow, hits);
        self.draw_volume(p, ctl, accent, hits);

        let duration = s.duration_ms;
        let frac = match (self.drag, duration) {
            (Some(f), _) => f,
            (None, 0) => 0.0,
            (None, d) => pos as f32 / d as f32,
        };
        let seek_y = art.y + ART + SEEK_GAP;
        draw_seek(p, RectF { x: area.x, y: seek_y, w: area.w, h: 0.0 }, frac, phase, wave_height(beat), accent);
        if duration > 0 && s.can_seek {
            hits.push(HitRegion {
                rect: RectF { x: area.x, y: seek_y - 12.0, w: area.w, h: 24.0 },
                action: Action::Music(MusicAction::Seek(0.0)),
                drag: true,
            });
        }
        let shown_ms = (frac.clamp(0.0, 1.0) as f64 * duration as f64) as u64;
        let times = RectF { x: area.x, y: seek_y + 9.0, w: area.w, h: 18.0 };
        let mono = TextStyle { size: 12.5, weight: 600, color: theme.subtext, mono: true, ..TextStyle::default() };
        p.text(&fmt_time(shown_ms), times, &mono);
        let rem = format!("-{}", fmt_time(left_ms(duration, shown_ms)));
        p.text(&rem, times, &TextStyle { align: Align::Right, ..mono });

        let mut switches = vec![(Sign::Word(tr("Lyrics")), Action::Lyrics, self.lyrics_on)];
        if let Some(on) = self.captions {
            switches.push((Sign::Word(tr("Captions")), Action::Captions, on));
        }
        // Only for players that let others switch them.
        if let Some(on) = s.shuffle {
            switches.insert(0, (Sign::Glyph(GLYPH_SHUFFLE), Action::Music(MusicAction::Shuffle(!on)), on));
        }
        if let Some(now) = s.repeat {
            let glyph = if now == Repeat::Track { GLYPH_REPEAT_ONE } else { GLYPH_REPEAT };
            switches.push((Sign::Glyph(glyph), Action::Music(MusicAction::Repeat(now.next())), now != Repeat::Off));
        }
        draw_switches(p, times, &switches, accent, hits);

        if captioned {
            let waits = self.said.is_empty();
            let color = if waits { theme.subtext } else { theme.text };
            let st = TextStyle { size: 14.0, weight: if waits { 400 } else { 600 }, color, align: Align::Center, ..TextStyle::default() };
            for (i, line) in (if waits { tr("Listening\u{2026}") } else { self.said.as_str() }).lines().enumerate() {
                p.text(line, RectF { x: area.x, y: times.y + 24.0 + 20.0 * i as f32, w: area.w, h: 20.0 }, &st);
            }
        } else if let Some((cur, age, next)) = lyric {
            let y = times.y + 24.0;
            // A new line rises into its place.
            let k = line_in(age, crate::ui::hover::animations_on());
            let Rgba(red, green, blue, alpha) = theme.text;
            let st = TextStyle { size: 14.0, weight: 700, color: Rgba(red, green, blue, (f32::from(alpha) * k) as u8), align: Align::Center, ..TextStyle::default() };
            let line = RectF { x: area.x, y, w: area.w, h: 20.0 };
            if k < 1.0 {
                p.text_smooth(&cur, RectF { y: y + LINE_RISE * (1.0 - k), ..line }, &st);
            } else {
                p.text(&cur, line, &st);
            }
            let nx = TextStyle { size: 12.0, weight: 400, color: theme.subtext, ..st };
            p.text(&next, RectF { x: area.x, y: y + 20.0, w: area.w, h: 18.0 }, &nx);
        } else if let Some(n) = note {
            let st = TextStyle { size: 12.0, color: theme.subtext, align: Align::Center, ..TextStyle::default() };
            p.text(tr(n), RectF { x: area.x, y: times.y + 32.0, w: area.w, h: 18.0 }, &st);
        }
    }

    fn on_action(&mut self, a: &Action, ctx: &mut Ctx) -> bool {
        match a {
            Action::Listen(i) => {
                if let Some(place) = self.places.get(*i) {
                    crate::controls::system::open(&place.target);
                    ctx.tx.send(AppEvent::CloseIsland);
                }
                false
            }
            Action::Music(m) => {
                let act = match &self.snap {
                    Some(s) => match does(s, *m) {
                        Some(a) => a,
                        None => return false,
                    },
                    None => *m,
                };
                self.drag = None;
                // Twice "previous" in a browser: the video before.
                if *m == MusicAction::Prev
                    && matches!(act, MusicAction::Seek(_))
                    && let Some(s) = &self.snap
                {
                    let now = now_ms();
                    let since = self.pressed.filter(|(a, _)| *a == MusicAction::Prev).map(|(_, at)| now.saturating_sub(at));
                    if wants_the_one_before(self.position(s, now), since) && super::browser::back(&s.title) {
                        self.pressed = Some((*m, now));
                        return true;
                    }
                }
                if !self.svc.act(act) {
                    return false;
                }
                self.apply_local(act);
                if act != *m {
                    self.pressed = Some((*m, now_ms()));
                }
                true
            }
            Action::SeekDropped => self.drag.take().is_some(),
            Action::Lyrics => {
                let on = !self.lyrics_on;
                match crate::settings::edit::save_key("music", "lyrics", if on { "true" } else { "false" }) {
                    Ok(_) => {
                        self.lyrics_on = on;
                        self.fetch_lyrics(ctx.tx);
                    }
                    Err(e) => log::debug(&format!("lyrics switch: {e}")),
                }
                true
            }
            Action::Captions => {
                let Some(on) = self.captions.map(|on| !on) else { return false };
                self.captions = Some(on);
                self.said.clear();
                if on {
                    self.captioning = Some(Captions::start(ctx.tx.clone()));
                } else if self.captioning.take().is_none() {
                    // Started elsewhere.
                    crate::net::spawn("captions", || crate::controls::access::set_live_captions(false));
                }
                true
            }
            Action::SeekPreview(f) => {
                self.drag = Some(f.clamp(0.0, 1.0));
                true
            }
            Action::SetVolume(f) => {
                let f = f.clamp(0.0, 1.0);
                self.held.touch(now_ms());
                if let Some(a) = &self.audio {
                    let done = match &self.volume_key {
                        Some(key) => a.set_app_volume(key, f),
                        None => a.set_volume(f),
                    };
                    if let Err(e) = done {
                        log::debug(&format!("music volume: {e}"));
                    }
                }
                if let Some(v) = &mut self.volume {
                    v.0 = f;
                    if f > 0.0 {
                        v.1 = false;
                    }
                }
                true
            }
            Action::ToggleMute => {
                if let (Some(a), Some(v)) = (&self.audio, &mut self.volume) {
                    let m = !v.1;
                    let done = match &self.volume_key {
                        Some(key) => a.set_app_mute(key, m),
                        None => a.set_speaker_mute(m),
                    };
                    match done {
                        Ok(()) => v.1 = m,
                        Err(e) => log::debug(&format!("music mute: {e}")),
                    }
                }
                true
            }
            _ => false,
        }
    }

    fn on_event(&mut self, e: &AppEvent, ctx: &mut Ctx) -> bool {
        match e {
            AppEvent::Beat(b) => {
                self.beat = Some(*b);
                false
            }
            AppEvent::Deaf(player) => {
                self.deaf = Some(player.clone());
                self.beat = None;
                false
            }
            AppEvent::Media(snap) => {
                let before = std::mem::replace(&mut self.snap, snap.clone());
                if let (Some(s), None) = (before, snap) {
                    self.last = Some(empty::Last { title: s.title, artist: s.artist, art: self.art.clone() });
                    self.places = empty::places(ctx.dev, &ctx.cfg.music.player, ctx.cfg.taskbar.pinned.as_deref().unwrap_or_default(), ctx.cfg.music.icons_only);
                }
                self.update_art(ctx);
                self.maybe_fetch_lyrics(ctx);
                self.refresh_volume();
                true
            }
            AppEvent::Volume { level, muted } => {
                // The master volume moved; the row shows the player's own
                // level when it has one, and that did not change.
                if self.volume_key.is_some() || self.held.hear((*level, *muted), now_ms(), VOLUME_HELD_MS).is_none() {
                    false
                } else {
                    self.volume = Some((*level, *muted));
                    self.snap.is_some()
                }
            }
            AppEvent::Captions(on) => {
                if *on == Some(false) {
                    self.captioning = None;
                    self.said.clear();
                }
                std::mem::replace(&mut self.captions, *on) != *on
            }
            AppEvent::Said(s) => {
                let s = if self.captioning.is_some() { s.as_str() } else { "" };
                let new = self.said != s;
                self.said = s.to_string();
                new
            }
            AppEvent::Lyrics { key, lines } => {
                if self.lyrics_pending.as_ref() == Some(key) {
                    self.lyrics_pending = None;
                }
                if self.lyrics.len() >= LYRICS_CACHE {
                    self.lyrics.pop_front();
                }
                self.lyrics.push_back((key.clone(), lines.clone()));
                true
            }
            _ => false,
        }
    }

    fn tick_ms(&self) -> Option<u32> {
        let moving = self.snap.as_ref().is_some_and(|s| s.playing && s.duration_ms > 0);
        let age = self.pressed.map(|(_, at)| now_ms().saturating_sub(at));
        frame_interval(moving, age)
    }

    fn plays(&self) -> Option<&str> {
        self.snap.as_ref().filter(|s| s.playing).map(|s| s.app_id.as_str())
    }

    fn live(&self) -> Option<Live> {
        let s = self.snap.as_ref()?;
        if !s.playing {
            return None;
        }
        Some(Live {
            art: self.art.clone(),
            color: self.art_accent.unwrap_or(Rgba(0xFF, 0xFF, 0xFF, 0xFF)),
            playing: true,
            title: s.title.clone(),
            artist: s.artist.clone(),
            sung: self.caption().or_else(|| self.sung(s, self.position(s, now_ms()))),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::painter::shot;

    #[test]
    fn no_lyrics_note_shows_only_after_a_lookup_found_none() {
        let line = LyricLine { at_ms: 0, text: "la".into() };
        assert_eq!(lyric_note(true, Some(&Vec::new())), Some(NO_LYRICS));
        assert_eq!(lyric_note(true, Some(&vec![line])), None);
        assert_eq!(lyric_note(true, None), None);
        assert_eq!(lyric_note(false, Some(&Vec::new())), None);
    }

    #[test]
    fn redraws_fast_only_while_playing_or_a_press_fades() {
        assert_eq!(frame_interval(true, None), Some(FRAME_MS));
        assert_eq!(frame_interval(false, None), None);
        assert_eq!(frame_interval(false, Some(50)), Some(FRAME_MS));
        assert_eq!(frame_interval(false, Some(PRESS_MS + 1)), None);
    }

    #[test]
    fn press_glow_fades_out() {
        assert_eq!(press_glow(0), Some(1.0));
        let mid = press_glow(PRESS_MS / 2).unwrap();
        assert!(mid > 0.0 && mid < 1.0);
        assert_eq!(press_glow(PRESS_MS), None);
    }

    #[test]
    fn wave_phase_advances_with_time() {
        assert!(wave_phase(100) != wave_phase(400));
        assert!((0.0..std::f32::consts::TAU).contains(&wave_phase(123_456)));
    }

    #[test]
    fn skipping_restarts_the_bar_at_once() {
        for a in [MusicAction::Next, MusicAction::Prev] {
            let mut s = MediaSnapshot {
                playing: true,
                position_ms: 90_000,
                duration_ms: 200_000,
                updated_at_ms: 1_000,
                rate: 1.0,
                ..Default::default()
            };
            local_update(&mut s, a, 5_000);
            assert_eq!(estimate_position(&s, 5_000), 0);
        }
    }

    #[test]
    fn time_formats_as_minutes_and_hours() {
        // Both change at the same moment.
        assert_eq!((left_ms(10_700, 2_999), left_ms(10_700, 3_000), left_ms(0, 5)), (8_000, 7_000, 0));
        assert_eq!(fmt_time(0), "0:00");
        assert_eq!(fmt_time(187_400), "3:07");
        assert_eq!(fmt_time(3_725_000), "1:02:05");
    }

    #[test]
    fn app_names_are_friendly() {
        assert_eq!(app_name("Spotify.exe"), "Spotify");
        assert_eq!(app_name("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify"), "Spotify");
        assert_eq!(app_name("Chrome"), "Chrome");
        assert_eq!(app_name("Opera.exe"), "Opera");
        assert_eq!(app_name("MSEdge"), "Edge");
        assert_eq!(app_name("308046B0AF4A39CB"), "Firefox");
        assert_eq!(app_name("Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic"), "Media Player");
        assert_eq!(app_name("vlc.exe"), "Vlc");
    }

    #[test]
    fn the_player_row_is_found_by_program_name() {
        let app = |key: &str| AppVolume { key: key.into(), name: String::new(), level: 0.5, muted: false };
        let apps = vec![app(r"c:\apps\Spotify.exe"), app(r"c:\apps\chrome.exe"), app(r"c:\apps\msedge.exe"), app(r"c:\apps\firefox.exe")];
        let key = |id| player_row(&apps, id).map(|r| r.key.as_str());
        assert_eq!(key("Spotify.exe"), Some(r"c:\apps\Spotify.exe"));
        assert_eq!(key("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify"), Some(r"c:\apps\Spotify.exe"));
        assert_eq!(key("Chrome"), Some(r"c:\apps\chrome.exe"));
        assert_eq!(key("MSEdge"), Some(r"c:\apps\msedge.exe"));
        assert_eq!(key("308046B0AF4A39CB"), Some(r"c:\apps\firefox.exe"));
        assert_eq!(key("Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic"), None);
        assert_eq!(key(""), None);
    }

    fn playing() -> MusicPanel {
        let (tx, _rx) = EventSender::new(Default::default());
        let mut m = MusicPanel::new(tx);
        m.snap = Some(MediaSnapshot {
            app_id: String::new(),
            title: "Evening over the hills".into(),
            artist: "The Paper Lanterns".into(),
            album: "Slow Roads".into(),
            playing: true,
            can_prev: true,
            can_next: true,
            can_seek: true,
            shuffle: None,
            repeat: None,
            position_ms: 83_000,
            duration_ms: 214_000,
            updated_at_ms: now_ms(),
            rate: 1.0,
            art: None,
        });
        m.art_accent = Some(Rgba(0xFF, 0xA8, 0x8C, 0xFF));
        m.volume = Some((0.62, false));
        m.lyrics_on = true;
        m.captions = Some(false);
        let line = |at_ms, text: &str| LyricLine { at_ms, text: text.into() };
        m.lyrics.push_back((("Evening over the hills".into(), "The Paper Lanterns".into()), vec![line(80_000, "And the lights come on below"), line(88_000, "One by one by one")]));
        m
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_music() {
        let mut m = playing();
        shot::tab(PanelId::Music, |p, area, hits| {
            m.art = Some(shot::landscape(p, 320, 320, 0));
            m.draw(p, area, hits);
        });
    }

    #[test]
    fn heard_the_bars_and_the_wave_stand_as_the_music_sounds() {
        let bass = [1.0, 0.1, 0.0, 0.0];
        let [low, _, high] = eq_bars(Some(0.4), Some(bass));
        assert!(low > 0.95 && high < 0.25);
        assert_eq!(eq_bars(Some(0.4), Some(bass)), eq_bars(Some(2.1), Some(bass)), "nothing sways by itself");
        assert_eq!(eq_bars(None, Some(bass)), eq_bars(None, None), "paused");
        assert!(wave_height(Some(bass)) > wave_height(Some([0.0, 0.0, 0.0, 1.0])));
        assert_eq!((wave_height(None), wave_height(Some([0.0; BANDS]))), (1.0, 0.3));
        // Drawn more often than it is heard, it gets there in between.
        let half = towards([0.0; BANDS], bass, 16);
        assert!(half[0] > 0.3 && half[0] < 0.7, "{half:?}");
        assert!(towards(half, bass, 300)[0] > 0.99);
    }

    #[test]
    fn shuffle_and_repeat_are_only_there_where_a_player_offers_them() {
        let mut m = playing();
        let offered = |m: &mut MusicPanel| {
            let mut hits = Vec::new();
            shot::take("music-order", 528, 202, |p| m.draw(p, RectF { x: 0.0, y: 0.0, w: 528.0, h: 202.0 }, &mut hits));
            hits.into_iter().map(|h| h.action).filter(|a| matches!(a, Action::Music(MusicAction::Shuffle(_) | MusicAction::Repeat(_)))).collect::<Vec<_>>()
        };
        assert!(offered(&mut m).is_empty());
        if let Some(s) = m.snap.as_mut() {
            (s.shuffle, s.repeat) = (Some(false), Some(Repeat::Off));
        }
        assert_eq!(offered(&mut m), [MusicAction::Shuffle(true), MusicAction::Repeat(Repeat::List)].map(Action::Music));
        // Clicked, it shows at once, and the track goes on where it is.
        let before = m.snap.clone().unwrap().position_ms;
        m.apply_local(MusicAction::Shuffle(true));
        m.apply_local(MusicAction::Repeat(Repeat::List));
        assert_eq!(offered(&mut m), [MusicAction::Shuffle(false), MusicAction::Repeat(Repeat::Track)].map(Action::Music));
        assert_eq!(m.snap.unwrap().position_ms, before);
        assert_eq!(Repeat::Track.next(), Repeat::Off);
    }

    /// With shuffle on and one track repeated, and with both off.
    #[test]
    #[ignore = "pictures to look at"]
    fn picture_music_order() {
        for (name, shuffle, repeat) in [("tab-music-order-on", true, Repeat::Track), ("tab-music-order-off", false, Repeat::Off)] {
            let mut m = playing();
            if let Some(s) = m.snap.as_mut() {
                (s.shuffle, s.repeat) = (Some(shuffle), Some(repeat));
            }
            shot::tab_as(name, PanelId::Music, |p, area, hits| {
                m.art = Some(shot::landscape(p, 320, 320, 0));
                m.draw(p, area, hits);
            });
        }
    }

    #[test]
    fn unsupported_skip_controls_omit_hit_regions_and_keep_play_pause() {
        let mut m = playing();
        if let Some(s) = m.snap.as_mut() {
            s.can_prev = false;
            s.can_next = false;
            s.can_seek = false;
        }
        let mut hits = Vec::new();
        shot::take("music-no-skip", 528, 202, |p| m.draw(p, RectF { x: 0.0, y: 0.0, w: 528.0, h: 202.0 }, &mut hits));
        assert!(!hits.iter().any(|h| h.action == Action::Music(MusicAction::Prev)));
        assert!(!hits.iter().any(|h| h.action == Action::Music(MusicAction::Next)));
        assert!(hits.iter().any(|h| h.action == Action::Music(MusicAction::PlayPause)));
        // Nor can its line be dragged: it would only jump back.
        assert!(!hits.iter().any(|h| matches!(h.action, Action::Music(MusicAction::Seek(_)))));
    }

    #[test]
    fn previous_and_next_work_for_players_that_offer_none() {
        let mut s = MediaSnapshot { duration_ms: 60_000, ..Default::default() };
        // Spotify and the like: what the buttons say.
        assert_eq!([MusicAction::Prev, MusicAction::Next].map(|a| does(&s, a)), [Some(MusicAction::Prev), Some(MusicAction::Next)]);
        // A video: to its start, and to its end, where the next one begins.
        (s.can_prev, s.can_next) = (false, false);
        assert_eq!([MusicAction::Prev, MusicAction::Next].map(|a| does(&s, a)), [Some(MusicAction::Seek(0.0)), Some(MusicAction::Seek(1.0))]);
        // A live stream has nowhere to go.
        s.duration_ms = 0;
        assert_eq!([MusicAction::Prev, MusicAction::Next, MusicAction::PlayPause].map(|a| does(&s, a)), [None, None, Some(MusicAction::PlayPause)]);
    }

    #[test]
    fn previous_pressed_again_or_at_the_start_means_the_video_before() {
        assert!(!wants_the_one_before(40_000, None));
        assert!(!wants_the_one_before(40_000, Some(9_000)));
        assert!(wants_the_one_before(1_500, None) && wants_the_one_before(40_000, Some(700)));
    }

    #[test]
    fn a_pressed_button_is_back_in_place_at_the_end() {
        assert!(dart(1.0) < 0.01 && dart(0.0) < 0.01);
        assert!((1..100).map(|i| dart(i as f32 / 100.0)).fold(0.0, f32::max) > 0.95);
    }

    #[test]
    fn the_closed_island_gets_the_line_being_sung_and_when_the_next_comes() {
        let mut m = playing();
        m.lyrics_closed = true;
        let s = m.snap.clone().unwrap();
        let sung = m.sung(&s, 83_000).unwrap();
        assert_eq!((sung.line.as_str(), sung.age_ms, sung.next_ms), ("And the lights come on below", 3_000, Some(5_000)));
        // Before the first there is no line, only the wait for it.
        let sung = m.sung(&s, 79_000).unwrap();
        assert_eq!((sung.line.as_str(), sung.next_ms), ("", Some(1_000)));
        assert_eq!(m.sung(&s, 90_000).unwrap().next_ms, None);
        // At double speed it comes in half the time.
        let fast = MediaSnapshot { rate: 2.0, ..s.clone() };
        assert_eq!(m.sung(&fast, 83_000).unwrap().next_ms, Some(2_500));
        m.lyrics_closed = false;
        assert!(m.sung(&s, 83_000).is_none());
    }

    #[test]
    fn a_new_line_rises_in_and_then_stays() {
        assert_eq!((line_in(0, true), line_in(LINE_IN_MS, true), line_in(0, false)), (0.0, 1.0, 1.0));
        assert!(line_in(100, true) > 0.5);
    }

    #[test]
    #[ignore = "a picture to look at"]
    fn picture_music_video() {
        let mut m = playing();
        if let Some(s) = m.snap.as_mut() {
            (s.can_prev, s.can_next) = (false, false);
            s.title = "How paper lanterns are made, from the first fold to the last".into();
            s.app_id = "Chrome".into();
        }
        m.lyrics_on = false;
        m.captions = Some(true);
        m.captioning = Some(Captions::for_a_picture());
        for (name, said) in [("tab-music-video", "First you fold the paper along its middle, and\nthen each half once more"), ("tab-music-listening", "")] {
            m.said = said.into();
            shot::tab_as(name, PanelId::Music, |p, area, hits| {
                m.art = Some(shot::landscape(p, 320, 320, 1));
                m.draw(p, area, hits);
            });
        }
    }

    #[test]
    #[ignore = "pictures of pressed buttons to look at"]
    fn picture_music_pressed() {
        for (i, a) in [MusicAction::Prev, MusicAction::PlayPause, MusicAction::PlayPause, MusicAction::Next].into_iter().enumerate() {
            let mut m = playing();
            m.pressed = Some((a, now_ms().saturating_sub(if i == 2 { 170 } else { 70 })));
            shot::tab_as(&format!("tab-music-pressed-{i}"), PanelId::Music, |p, area, hits| m.draw(p, area, hits));
        }
    }

    #[test]
    fn the_title_ends_well_before_the_buttons_at_any_width() {
        for w in [488.0, 504.0, 640.0, 760.0] {
            let area = RectF { x: 16.0, y: 46.0, w, h: 200.0 };
            let (art, text, ctl) = row_boxes(area, 60.0);
            let first_button = ctl.x + ctl.w - PREV_FROM_RIGHT - BUTTON_R;
            assert!(text.x + text.w + TEXT_GAP <= first_button, "{w}");
            assert!(text.x >= art.x + art.w + 16.0 && ctl.x + ctl.w <= area.x + area.w, "{w}");
        }
    }

    #[test]
    fn the_play_button_icon_reads_on_light_and_dark_colours() {
        assert_eq!(ink_on(Rgba(0xFF, 0xA8, 0x8C, 0xFF)), ON_ACCENT);
        assert_eq!(ink_on(Rgba(0x2B, 0xE4, 0xEA, 0xFF)), ON_ACCENT);
        assert_eq!(ink_on(Rgba(0x5A, 0x2D, 0x82, 0xFF)), Rgba(0xFF, 0xFF, 0xFF, 0xFF));
    }

    #[test]
    fn the_badge_bars_move_while_playing_and_rest_when_paused() {
        let rest = eq_bars(None, None);
        assert!(rest.iter().all(|h| *h == rest[0]));
        let (a, b) = (eq_bars(Some(0.4), None), eq_bars(Some(2.1), None));
        assert_ne!(a, b);
        assert!(a.iter().chain(&b).all(|h| (0.25..=1.0).contains(h)));
    }

    #[test]
    #[ignore = "a picture to look at"]
    fn picture_music_long_title_paused() {
        let mut m = playing();
        if let Some(s) = m.snap.as_mut() {
            s.title = "Evening over the hills (the long version, live)".into();
            s.playing = false;
            s.app_id = "Spotify.exe".into();
        }
        shot::tab_as("tab-music-paused", PanelId::Music, |p, area, hits| {
            m.art = Some(shot::landscape(p, 320, 320, 0));
            m.draw(p, area, hits);
        });
    }

    /// The wave once round, a picture every 20 ms. It goes by the clock, and
    /// drawing takes longer than that: so each time it is nine pictures further,
    /// which comes past every one of them.
    #[test]
    #[ignore = "for scripts/film.py; takes some seconds"]
    fn film_music() {
        // As in the app: the music service needs COM on the thread that drops it.
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
        let mut m = playing();
        let start = std::time::Instant::now();
        const FRAMES: u64 = WAVE_PERIOD_MS / 20;
        for i in 0..FRAMES {
            let at = std::time::Duration::from_millis(i * 9 * 20);
            std::thread::sleep(at.saturating_sub(start.elapsed()));
            shot::tab_as(&format!("film-music-{:03}", i * 9 % FRAMES), PanelId::Music, |p, area, hits| {
                m.art = Some(shot::landscape(p, 320, 320, 0));
                m.snap.as_mut().unwrap().updated_at_ms = now_ms();
                m.draw(p, area, hits);
            });
        }
    }
}
