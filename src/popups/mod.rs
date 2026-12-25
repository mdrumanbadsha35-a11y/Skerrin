//! Short popups (volume, mic, caps lock, brightness, Bluetooth, errors,
//! notifications), one at a time: levels and single words in a small pill,
//! the rest at `SizeClass::Popup`.

pub mod banners;
pub mod battery;
pub mod calls;
pub mod osd;
pub mod sources;
pub mod volume_keys;

use std::collections::VecDeque;
use std::mem::discriminant;

use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;

use crate::calendar::panel::CalAction;
use crate::i18n::{tr, trf};
use crate::config::Rgba;
use crate::layout::{RectF, SizeClass};
use crate::notifications::panel::{GLYPH_NOTE, NotifAction, headline};
use crate::notifications::toast::Does;
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};

#[derive(Clone, Debug, PartialEq)]
pub enum PopupKind {
    Volume { level: f32, muted: bool },
    Mic(bool),
    Caps(bool),
    Brightness(u8),
    Bluetooth { name: String, battery: Option<u8> },
    /// A Bluetooth device went away (#74).
    BluetoothGone { name: String },
    /// A Wi-Fi network joined, or left (#74).
    Wifi { name: String, connected: bool },
    Error(String),
    /// The Widgets tab's timer ran out.
    Timer { minutes: u32 },
    /// A reminder from the Calendar tab; `at` is its time there, to put it off.
    /// None: a followed calendar's event, which can't be.
    Reminder { what: String, when: String, at: Option<i64>, press: Press },
    /// `aumid`: the app it came from (empty: unknown); `id`: Windows' number
    /// for it, to open it by a click. `body` is empty when it isn't to be shown.
    /// The face, whether it can be answered, and else the buttons it asks with,
    /// are known a moment later (`dress`).
    Notification { id: u32, app: String, title: String, aumid: String, body: String, face: Option<ID2D1Bitmap1>, answers: bool, buttons: Vec<String>, press: Press },
    /// It starts to charge, or runs low.
    Battery { percent: u8, plugged: bool },
    /// Somebody calls: notification `id`, with the buttons (their numbers)
    /// that answer or decline it.
    Call { id: u32, app: String, who: String, aumid: String, face: Option<ID2D1Bitmap1>, buttons: Vec<(usize, Does)> },
    /// A call going on since `since` (the app's clock), pointed at.
    Talk { id: u32, who: String, face: Option<ID2D1Bitmap1>, since: u64, muted: bool },
    /// Something about Skerrin itself, with more behind it for a click.
    Tell { glyph: char, title: String, detail: String, opens: Opens },
    /// Something the Tools tab has done (or couldn't do).
    Note { glyph: char, title: String, detail: String },
}

/// What a click on `PopupKind::Tell` leads to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opens {
    /// What is new since that version.
    News(crate::update::offer::Version),
    Settings,
}

/// How the buttons of a question stand. Times are on the app's clock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Press {
    /// The one pointed at.
    pub lit: Option<usize>,
    /// The one clicked, and when.
    pub said: Option<(usize, u64)>,
    /// When the app had it.
    pub done: Option<u64>,
}

impl Press {
    /// Whether something still moves at `now`.
    pub fn moves(&self, now: u64) -> bool {
        self.said.map(|s| s.1).into_iter().chain(self.done).any(|at| now.saturating_sub(at) < PRESS_MS)
    }
}

/// How far something begun at `at` is, slowing down to its end (0 to 1).
fn pressed_part(at: u64, now: u64) -> f32 {
    let left = 1.0 - (now.saturating_sub(at) as f32 / PRESS_MS as f32).min(1.0);
    1.0 - left * left * left
}

const PRESS_MS: u64 = 240;
/// An answer is on its way this long at most, and is seen to have arrived.
const SAYING_MS: u64 = 8000;
const SAID_MS: u64 = 1200;
const ERROR_MS: u64 = 5000;
const TIMER_MS: u64 = 8000;
const REMINDER_MS: u64 = 12_000;
const LONG_MS: u64 = 3000;
/// A message has more to read.
const MESSAGE_MS: u64 = 5000;
/// A question stays this much longer: it is read, thought about and clicked.
const QUESTION_MORE_MS: u64 = 5000;
/// In a row; more of them take two.
const QUESTION_BUTTONS: usize = 3;
/// A message being pointed at stays: it is about to be clicked. Looked at this
/// often, and no longer than that, should the pointer only have been left there.
const HOLD_MS: u64 = 700;
const HOLD_MOST_MS: u64 = 20_000;
/// It ends with the ringing; this is for an app that forgets to say so.
const CALL_MS: u64 = 90_000;
/// Longer than any call: no timer takes more than some 24 days.
const TALK_CARD_MS: u64 = 24 * 3_600_000;
/// The buttons of a call.
const CALL_BUTTON: f32 = 44.0;
const CALL_GAP: f32 = 12.0;
const ANSWER: Rgba = Rgba(0x30, 0xD1, 0x58, 0xFF);
const DECLINE: Rgba = Rgba(0xFF, 0x45, 0x3A, 0xFF);

impl PopupKind {
    /// `app` didn't take an answer or the press of a button.
    pub fn not_taken(app: &str) -> PopupKind {
        PopupKind::Note { glyph: '\u{E783}', title: app.into(), detail: trf("{} didn't respond", &[&app]) }
    }

    /// How long this kind shows; `configured` is `popups.duration_ms`.
    fn duration(&self, configured: u64) -> u64 {
        match self {
            PopupKind::Error(_) => ERROR_MS,
            PopupKind::Timer { .. } => TIMER_MS,
            PopupKind::Tell { .. } => REMINDER_MS,
            PopupKind::Reminder { .. } => REMINDER_MS,
            PopupKind::Call { .. } => CALL_MS,
            // For as long as the pointer is on it.
            PopupKind::Talk { .. } => TALK_CARD_MS,
            PopupKind::Bluetooth { .. } | PopupKind::BluetoothGone { .. } | PopupKind::Wifi { .. } | PopupKind::Battery { .. } | PopupKind::Note { .. } => LONG_MS,
            PopupKind::Notification { .. } => MESSAGE_MS,
            _ => configured,
        }
    }

    /// The island's size for it.
    pub fn size(&self) -> SizeClass {
        match self {
            PopupKind::Volume { .. } | PopupKind::Brightness(_) | PopupKind::Mic(_) | PopupKind::Caps(_) | PopupKind::Battery { .. } => SizeClass::Level,
            PopupKind::Reminder { at: Some(_), .. } => SizeClass::Question,
            PopupKind::Bluetooth { .. } | PopupKind::BluetoothGone { .. } | PopupKind::Wifi { .. } | PopupKind::Error(_) | PopupKind::Timer { .. } | PopupKind::Reminder { .. } | PopupKind::Note { .. } | PopupKind::Tell { .. } => {
                SizeClass::Popup
            },
            PopupKind::Notification { buttons, .. } if buttons.len() > QUESTION_BUTTONS => SizeClass::Choices,
            PopupKind::Notification { buttons, .. } if !buttons.is_empty() => SizeClass::Question,
            PopupKind::Notification { .. } | PopupKind::Call { .. } | PopupKind::Talk { .. } => SizeClass::Call,
        }
    }

    /// Windows has a popup of its own for it.
    pub fn doubles_windows(&self) -> bool {
        matches!(self, PopupKind::Volume { .. } | PopupKind::Brightness(_))
    }

    /// Waits until it can be seen, when the island is hidden or open.
    pub fn can_wait(&self) -> bool {
        matches!(self, PopupKind::Reminder { .. } | PopupKind::Call { .. } | PopupKind::Tell { .. })
    }

    /// Has buttons to go to, or something behind it that a click opens.
    pub fn takes_clicks(&self) -> bool {
        matches!(self, PopupKind::Notification { .. } | PopupKind::Call { .. } | PopupKind::Talk { .. } | PopupKind::Reminder { at: Some(_), .. } | PopupKind::Tell { .. })
    }

    /// How its buttons stand, when it is one that is answered with them.
    pub fn press(&self) -> Option<&Press> {
        match self {
            PopupKind::Notification { press, .. } | PopupKind::Reminder { press, .. } => Some(press),
            _ => None,
        }
    }

    fn is_call(&self) -> bool {
        matches!(self, PopupKind::Call { .. })
    }

    pub fn is_talk(&self) -> bool {
        matches!(self, PopupKind::Talk { .. })
    }

    pub fn is_call_of(&self, notification: u32) -> bool {
        matches!(self, PopupKind::Call { id, .. } if *id == notification)
    }

    /// What was found out about notification `of` since it came; whether it is
    /// this one.
    pub fn dress(&mut self, of: u32, who: &Option<ID2D1Bitmap1>, can_answer: bool, asks: &[String]) -> bool {
        let PopupKind::Notification { id, face, answers, buttons, .. } = self else { return false };
        if *id != of {
            return false;
        }
        if who.is_some() {
            face.clone_from(who);
        }
        *answers = can_answer;
        *buttons = asks.iter().take(crate::notifications::toast::CHOICES_MOST).cloned().collect();
        true
    }

    /// `other` takes its place; two reminders both show.
    fn same_variant(&self, other: &PopupKind) -> bool {
        discriminant(self) == discriminant(other) && (!self.can_wait() || self == other)
    }
}

/// One popup at a time. A popup of the same kind replaces the showing one
/// (or a waiting one) and restarts its timer; other kinds wait in order. A
/// waiting popup's time starts when the one before it ends.
#[derive(Default)]
pub struct PopupQueue {
    showing: Option<(PopupKind, u64)>,
    waiting: VecDeque<(PopupKind, u64)>,
    /// Since when the showing one is held by the pointer.
    held: Option<u64>,
}

impl PopupQueue {
    pub fn push(&mut self, k: PopupKind, now_ms: u64, duration_ms: u64) {
        let dur = k.duration(duration_ms);
        let calling = self.showing.as_ref().is_some_and(|(s, _)| s.is_call());
        if k.is_call() && !calling {
            // Nobody waits on the line for a message to end.
            if let Some((was, _)) = self.showing.replace((k, now_ms + dur)).filter(|(w, _)| w.can_wait()) {
                let again = was.duration(duration_ms);
                self.waiting.push_front((was, again));
            }
            return;
        }
        if calling && !k.can_wait() {
            // Old by the time the call has ended.
            return;
        }
        if let Some((cur, deadline)) = &mut self.showing {
            if cur.same_variant(&k) {
                *cur = k;
                *deadline = now_ms + dur;
                return;
            }
        } else {
            self.showing = Some((k, now_ms + dur));
            return;
        }
        if let Some(slot) = self.waiting.iter_mut().find(|(w, _)| w.same_variant(&k)) {
            *slot = (k, dur);
        } else {
            self.waiting.push_back((k, dur));
        }
    }

    /// The pointer is on the showing popup: a message stays a little longer.
    pub fn hold(&mut self, now_ms: u64) {
        if !matches!(&self.showing, Some((PopupKind::Notification { .. } | PopupKind::Reminder { at: Some(_), .. }, _))) {
            return;
        }
        let Some((k, deadline)) = &mut self.showing else { return };
        if k.press().is_some_and(|p| p.done.is_some()) {
            // Answered: it has only its tick left to show.
            return;
        }
        let since = *self.held.get_or_insert(now_ms);
        if now_ms.saturating_sub(since) < HOLD_MOST_MS {
            *deadline = (*deadline).max(now_ms + HOLD_MS);
        }
    }

    /// The pointer has left it.
    pub fn let_go(&mut self) {
        self.held = None;
    }

    /// The popup to show at `now_ms`, advancing past expired ones.
    pub fn current(&mut self, now_ms: u64) -> Option<&PopupKind> {
        while let Some((_, deadline)) = self.showing {
            if now_ms < deadline {
                break;
            }
            self.showing = self.waiting.pop_front().map(|(k, d)| (k, deadline + d));
        }
        self.showing.as_ref().map(|(k, _)| k)
    }

    /// See `PopupKind::dress`; whether it is the one showing.
    pub fn dress(&mut self, of: u32, who: &Option<ID2D1Bitmap1>, can_answer: bool, asks: &[String]) -> bool {
        let more = if asks.is_empty() { 0 } else { QUESTION_MORE_MS };
        let dress = |(k, ms): &mut (PopupKind, u64)| {
            let is = k.dress(of, who, can_answer, asks);
            *ms += if is { more } else { 0 };
            is
        };
        self.waiting.iter_mut().for_each(|w| _ = dress(w));
        self.showing.as_mut().is_some_and(dress)
    }

    fn question(&mut self, notification: u32) -> Option<(&mut Press, &mut u64)> {
        match &mut self.showing {
            Some((PopupKind::Notification { id, press, buttons, .. }, until)) if *id == notification && !buttons.is_empty() => Some((press, until)),
            _ => None,
        }
    }

    /// The pointer is on button `n` of the question showing, or on none. True:
    /// that is new.
    pub fn point(&mut self, notification: u32, n: Option<usize>) -> bool {
        self.question(notification).is_some_and(|(p, _)| std::mem::replace(&mut p.lit, n) != n)
    }

    /// Button `n` was clicked: it stays to be seen. False: one was before.
    pub fn say(&mut self, notification: u32, n: usize, now_ms: u64) -> bool {
        let Some((p, until)) = self.question(notification).filter(|(p, _)| p.said.is_none()) else { return false };
        p.said = Some((n, now_ms));
        *until = now_ms + SAYING_MS;
        true
    }

    /// The app has the answer. False: that isn't on show.
    pub fn said(&mut self, notification: u32, now_ms: u64) -> bool {
        let Some((p, until)) = self.question(notification).filter(|(p, _)| p.said.is_some()) else { return false };
        p.done = Some(now_ms);
        *until = now_ms + SAID_MS;
        true
    }

    fn reminder(&mut self) -> Option<(&mut Press, &mut u64)> {
        match &mut self.showing {
            Some((PopupKind::Reminder { at: Some(_), press, .. }, until)) => Some((press, until)),
            _ => None,
        }
    }

    /// As `point`, for the reminder showing.
    pub fn point_reminder(&mut self, n: Option<usize>) -> bool {
        self.reminder().is_some_and(|(p, _)| std::mem::replace(&mut p.lit, n) != n)
    }

    /// Button `n` of the reminder was clicked, which is all it takes. False:
    /// one was before.
    pub fn say_reminder(&mut self, n: usize, now_ms: u64) -> bool {
        let Some((p, until)) = self.reminder().filter(|(p, _)| p.said.is_none()) else { return false };
        (p.said, p.done) = (Some((n, now_ms)), Some(now_ms));
        *until = now_ms + SAID_MS;
        true
    }

    /// The message `notification` has been dealt with.
    pub fn end_message(&mut self, notification: u32, now_ms: u64) {
        if matches!(&self.showing, Some((PopupKind::Notification { id, .. }, _)) if *id == notification) {
            self.showing = self.waiting.pop_front().map(|(k, d)| (k, now_ms + d));
        }
    }

    /// The call of `notification` no longer rings.
    pub fn end_call(&mut self, notification: u32, now_ms: u64) {
        self.waiting.retain(|(k, _)| !k.is_call_of(notification));
        if self.showing.as_ref().is_some_and(|(k, _)| k.is_call_of(notification)) {
            self.showing = self.waiting.pop_front().map(|(k, d)| (k, now_ms + d));
        }
    }

    /// The pointer has left the card of the call, or the call is over.
    pub fn end_talk(&mut self, now_ms: u64) {
        self.waiting.retain(|(k, _)| !k.is_talk());
        if self.showing.as_ref().is_some_and(|(k, _)| k.is_talk()) {
            self.showing = self.waiting.pop_front().map(|(k, d)| (k, now_ms + d));
        }
    }

    /// When the showing popup ends (for arming a one-shot timer).
    pub fn deadline(&self) -> Option<u64> {
        self.showing.as_ref().map(|(_, d)| *d)
    }

    /// Empties it; those that hadn't shown yet and must be seen come back.
    pub fn clear(&mut self) -> Vec<PopupKind> {
        self.showing = None;
        self.waiting.drain(..).map(|(k, _)| k).filter(PopupKind::can_wait).collect()
    }
}

/// What a popup shows: an icon, a title, a detail line and optionally a level bar.
#[derive(Clone, Debug, PartialEq)]
pub struct PopupContent {
    pub glyph: char,
    pub title: String,
    pub detail: String,
    /// 0..=1 for level popups (volume, brightness).
    pub level: Option<f32>,
    /// Muted: its level bar is dimmed.
    pub muted: bool,
}

fn on_off(b: bool) -> String {
    if b { tr("On").into() } else { tr("Off").into() }
}

pub fn popup_content(k: &PopupKind) -> PopupContent {
    let (glyph, title, detail, level) = match k {
        PopupKind::Volume { level, muted } => {
            let glyph = match (*muted, *level) {
                (true, _) => '\u{E74F}',
                (_, l) if l < 0.01 => '\u{E992}',
                (_, l) if l < 0.34 => '\u{E993}',
                (_, l) if l < 0.67 => '\u{E994}',
                _ => '\u{E995}',
            };
            let detail = if *muted { tr("Muted").into() } else { format!("{}%", (level * 100.0).round() as u32) };
            (glyph, tr("Volume").into(), detail, Some(*level))
        }
        PopupKind::Mic(muted) => {
            let glyph = if *muted { '\u{EC54}' } else { '\u{E720}' };
            (glyph, tr("Microphone").into(), if *muted { tr("Muted").into() } else { tr("On").into() }, None)
        }
        PopupKind::Caps(on) => ('\u{E765}', tr("Caps Lock").into(), on_off(*on), None),
        PopupKind::Brightness(b) => ('\u{E706}', tr("Brightness").into(), format!("{b}%"), Some(*b as f32 / 100.0)),
        PopupKind::Bluetooth { name, battery } => {
            let detail = match battery {
                Some(b) => format!("{} · {b}%", tr("Connected")),
                None => tr("Connected").into(),
            };
            ('\u{E702}', name.clone(), detail, None)
        }
        PopupKind::BluetoothGone { name } => ('\u{E702}', name.clone(), tr("Disconnected").into(), None),
        PopupKind::Wifi { name, connected } => {
            let word = if *connected { tr("Connected") } else { tr("Disconnected") };
            ('\u{E701}', name.clone(), word.into(), None)
        }
        PopupKind::Error(msg) => ('\u{E783}', tr("Settings error").into(), msg.clone(), None),
        PopupKind::Timer { minutes } => ('\u{E916}', tr("Time's up").into(), trf("Your {} minute timer", &[minutes]), None),
        PopupKind::Reminder { what, when, .. } => ('\u{E787}', what.clone(), when.clone(), None),
        PopupKind::Notification { app, title, body, .. } => {
            let detail = if body.trim().is_empty() { app } else { body };
            (GLYPH_NOTE, headline(title, app).to_string(), detail.trim().to_string(), None)
        }
        PopupKind::Battery { percent, plugged } => {
            let title = match (plugged, percent) {
                (false, _) => tr("Battery low"),
                (true, 100..) => tr("Plugged in"),
                (true, _) => tr("Charging"),
            };
            ('\u{E83F}', title.into(), format!("{percent}%"), None)
        }
        PopupKind::Call { app, who, .. } => (GLYPH_CALL, who.clone(), format!("{}  ·  {app}", tr("Incoming call")), None),
        PopupKind::Talk { who, .. } => (GLYPH_CALL, who.clone(), String::new(), None),
        PopupKind::Note { glyph, title, detail } | PopupKind::Tell { glyph, title, detail, .. } => (*glyph, title.clone(), detail.clone(), None),
    };
    let muted = matches!(k, PopupKind::Volume { muted: true, .. });
    PopupContent { glyph, title, detail, level, muted }
}

/// The small pill: an icon, then a bar and its number, or a name and a word.
fn draw_small(p: &mut Painter, r: RectF, c: &PopupContent, battery: Option<(u8, bool)>) {
    let theme = p.theme.clone();
    let dark = p.is_dark();
    let icon = RectF { x: r.x + 12.0, y: r.y, w: if battery.is_some() { crate::ui::battery::WIDTH } else { 20.0 }, h: r.h };
    let icon_color = if c.muted { theme.subtext } else { theme.text };
    match battery {
        Some((percent, plugged)) => crate::ui::battery::draw(p, icon, percent, plugged),
        None => p.icon(c.glyph, icon, 15.0, icon_color),
    }
    let word_color = if c.muted { theme.subtext } else { theme.text };
    let word = TextStyle { size: 12.5, weight: 600, color: word_color, align: Align::Right, ..TextStyle::default() };
    let (left, right) = (icon.x + icon.w + 10.0, r.x + r.w - 14.0);
    // Room for the word, however long it is in this language.
    let word_w = (p.text_width(&c.detail, &word).ceil() + 2.0).clamp(44.0, (right - left) / 2.0);
    p.text(&c.detail, RectF { x: right - word_w, y: r.y, w: word_w, h: r.h }, &word);
    let rest = RectF { x: left, y: r.y, w: (right - word_w - 10.0 - left).max(0.0), h: r.h };
    match c.level {
        Some(level) => {
            let color = if c.muted { theme.subtext } else { theme.accent };
            let bar = RectF { y: r.y + (r.h - 5.5) / 2.0, h: 5.5, ..rest };
            p.progress(bar, level, color);
            let border = if dark { Rgba(0xFF, 0xFF, 0xFF, 0x16) } else { Rgba(0x00, 0x00, 0x00, 0x12) };
            p.round_rect_stroke(bar, bar.h / 2.0, p.hairline(), border);
        }
        None => p.text(&c.title, rest, &TextStyle { align: Align::Left, color: theme.text, ..word }),
    }
}

pub const GLYPH_CALL: char = '\u{E717}';
const GLYPH_VIDEO: char = '\u{E714}';
const GLYPH_HANG_UP: char = '\u{E778}';

/// Where a call's buttons are, from the right edge inwards: answering is
/// outermost, as on a phone. What a button does isn't known: it has no place
/// here, but on the page a click on the banner opens.
fn call_buttons(r: RectF, buttons: &[(usize, Does)]) -> Vec<(RectF, usize, Does)> {
    let order = |d: Does| match d {
        Does::Answer => 0,
        Does::AnswerVideo => 1,
        _ => 2,
    };
    let mut known: Vec<(usize, Does)> = buttons.iter().copied().filter(|(_, d)| *d != Does::Other).collect();
    known.sort_by_key(|(_, d)| order(*d));
    known.dedup_by_key(|(_, d)| *d);
    let at = |i: usize| RectF { x: r.x + r.w - 14.0 - CALL_BUTTON - i as f32 * (CALL_BUTTON + CALL_GAP), y: r.y + (r.h - CALL_BUTTON) / 2.0, w: CALL_BUTTON, h: CALL_BUTTON };
    known.into_iter().enumerate().map(|(i, (n, d))| (at(i), n, d)).collect()
}

/// What the buttons of a call going on do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TalkDoes {
    HangUp,
    Mute,
    /// Shows the app's own window.
    Window,
}

/// Minutes and seconds, as every phone writes them.
pub fn lasted(ms: u64) -> String {
    let s = ms / 1000;
    if s < 3600 { format!("{}:{:02}", s / 60, s % 60) } else { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) }
}

/// Their picture with the app's on its corner, or what there is of the two;
/// with neither, `sign`.
fn draw_who(p: &mut Painter, r: RectF, face: &Option<ID2D1Bitmap1>, aumid: &str, sign: (char, Rgba)) -> RectF {
    let pic = RectF { x: r.x + 14.0, y: r.y + (r.h - 44.0) / 2.0, w: 44.0, h: 44.0 };
    match (face, crate::ui::app_icons::get(aumid)) {
        (Some(who), app) => {
            p.image(who, pic, 22.0);
            if let Some(app) = app {
                p.scaled_image(&app, RectF { x: pic.x + 28.0, y: pic.y + 28.0, w: 18.0, h: 18.0 });
            }
        }
        (None, Some(app)) => p.scaled_image(&app, pic.inset(3.0)),
        (None, None) => {
            let (glyph, c) = sign;
            p.round_rect(pic, 22.0, Rgba(c.0, c.1, c.2, 0x2E));
            p.icon(glyph, pic, 19.0, c);
        }
    }
    pic
}

fn draw_words(p: &mut Painter, r: RectF, x: f32, right: f32, title: &str, detail: &str, detail_color: Rgba) {
    let color = p.theme.text;
    let w = (right - x).max(0.0);
    let mid = r.y + r.h / 2.0;
    p.text(title, RectF { x, y: mid - 20.0, w, h: 20.0 }, &TextStyle { size: 14.0, weight: 700, color, ..TextStyle::default() });
    p.text(detail, RectF { x, y: mid + 1.0, w, h: 18.0 }, &TextStyle { size: 12.0, color: detail_color, ..TextStyle::default() });
}

/// The card of a call going on, at `now` on the app's clock.
fn draw_talk(p: &mut Painter, r: RectF, k: &PopupKind, now: u64, hits: &mut Vec<HitRegion>) {
    let PopupKind::Talk { who, face, since, muted, .. } = k else { return };
    let theme = p.theme.clone();
    let pic = draw_who(p, r, face, calls::APP_ID, (GLYPH_CALL, ANSWER));
    let faint = Rgba(theme.text.0, theme.text.1, theme.text.2, 0x1C);
    let mut b = RectF { x: r.x + r.w - 14.0 - CALL_BUTTON, y: r.y + (r.h - CALL_BUTTON) / 2.0, w: CALL_BUTTON, h: CALL_BUTTON };
    let white = Rgba(0xFF, 0xFF, 0xFF, 0xFF);
    let microphone = if *muted { ('\u{EC54}', white, Rgba(0x10, 0x10, 0x12, 0xFF)) } else { ('\u{E720}', faint, theme.text) };
    for ((glyph, back, ink), does) in [((GLYPH_HANG_UP, DECLINE, white), TalkDoes::HangUp), (microphone, TalkDoes::Mute), (('\u{E8A7}', faint, theme.text), TalkDoes::Window)] {
        p.round_rect(b, CALL_BUTTON / 2.0, back);
        p.icon(glyph, b, 17.0, ink);
        hits.push(HitRegion { rect: b, action: Action::Notif(NotifAction::Talk(does)), drag: false });
        b.x -= CALL_BUTTON + 9.0;
    }
    draw_words(p, r, pic.x + pic.w + 12.0, b.x + CALL_BUTTON - 1.0, who, &lasted(now.saturating_sub(*since)), ANSWER);
}

fn draw_call(p: &mut Painter, r: RectF, k: &PopupKind, hits: &mut Vec<HitRegion>) {
    let PopupKind::Call { id, aumid, face, buttons, .. } = k else { return };
    let c = popup_content(k);
    let sub = p.theme.subtext;
    let pic = draw_who(p, r, face, aumid, (GLYPH_CALL, ANSWER));
    let mut right = r.x + r.w - 16.0;
    for (b, n, does) in call_buttons(r, buttons) {
        let (glyph, color) = match does {
            Does::Decline => (GLYPH_HANG_UP, DECLINE),
            Does::AnswerVideo => (GLYPH_VIDEO, ANSWER),
            _ => (GLYPH_CALL, ANSWER),
        };
        p.round_rect(b, CALL_BUTTON / 2.0, color);
        p.icon(glyph, b, 18.0, Rgba(0xFF, 0xFF, 0xFF, 0xFF));
        hits.push(HitRegion { rect: b, action: Action::Notif(NotifAction::Ringing(*id, n)), drag: false });
        right = b.x - 10.0;
    }
    draw_words(p, r, pic.x + pic.w + 12.0, right, &c.title, &c.detail, sub);
}

const GLYPH_REPLY: char = '\u{E97A}';
const REPLY_SIZE: f32 = 32.0;

const QUESTION_ROW: f32 = 38.0;

fn question_rows(n: usize) -> usize {
    n.div_ceil(QUESTION_BUTTONS)
}

/// Where the `n` buttons of a question are, in the lower part of `r`: in one
/// row or two, the first never the shorter.
fn question_buttons(r: RectF, n: usize) -> Vec<RectF> {
    let (side, gap, h) = (16.0, 8.0, 30.0);
    let rows = question_rows(n);
    let first = n.div_ceil(rows.max(1));
    (0..n)
        .map(|i| {
            let (row, at, of) = if i < first { (0, i, first) } else { (1, i - first, n - first) };
            let w = (r.w - 2.0 * side - gap * (of - 1) as f32) / of as f32;
            RectF { x: r.x + side + at as f32 * (w + gap), y: r.y + r.h - 12.0 - h - (rows - 1 - row) as f32 * QUESTION_ROW, w, h }
        })
        .collect()
}

const GLYPH_TICK: char = '\u{E73E}';

/// Clicked, a button fills with colour and the others step back; once the app
/// has the answer it gets a tick.
fn draw_question_button(p: &mut Painter, b: RectF, label: &str, n: usize, press: &Press, now: u64) {
    let theme = p.theme.clone();
    let faint = |a: f32| Rgba(theme.text.0, theme.text.1, theme.text.2, a as u8);
    let word = TextStyle { size: 12.0, weight: 600, color: theme.text, align: Align::Center, ..TextStyle::default() };
    let round = b.h / 2.0;
    let Some((said, at)) = press.said else {
        let lit = press.lit == Some(n);
        p.round_rect(b, round, faint(if lit { 58.0 } else { 28.0 }));
        return p.text(label, RectF { x: b.x + 10.0, w: b.w - 20.0, ..b }, &word);
    };
    let part = pressed_part(at, now);
    if said != n {
        p.round_rect(b, round, faint(28.0 - 14.0 * part));
        let color = Rgba(theme.text.0, theme.text.1, theme.text.2, (f32::from(theme.text.3) * (1.0 - 0.62 * part)) as u8);
        return p.text(label, RectF { x: b.x + 10.0, w: b.w - 20.0, ..b }, &TextStyle { color, ..word });
    }
    // It gives way a little at first, and is itself again at the end.
    let dip = 1.0 - 0.05 * (part * std::f32::consts::PI).sin();
    let back = p.push_scale(b.x + b.w / 2.0, b.y + round, dip);
    p.round_rect(b, round, faint(58.0));
    p.push_clip(b);
    let w = b.h + (b.w - b.h) * part;
    p.round_rect(RectF { x: b.x + (b.w - w) / 2.0, w, ..b }, round, Rgba(theme.accent.0, theme.accent.1, theme.accent.2, (255.0 * part) as u8));
    p.pop_clip();
    let accent = 0.299 * f32::from(theme.accent.0) + 0.587 * f32::from(theme.accent.1) + 0.114 * f32::from(theme.accent.2);
    let ink = if accent > 140.0 { Rgba(0x10, 0x10, 0x12, 0xFF) } else { Rgba(0xFF, 0xFF, 0xFF, 0xFF) };
    let color = if part > 0.5 { ink } else { theme.text };
    let tick = press.done.map_or(0.0, |d| pressed_part(d, now));
    // The tick makes room for itself before the words.
    let room = 18.0 * tick;
    // Long words get a little smaller, so that they keep their end.
    let most = b.w - 16.0 - room;
    let whole = p.text_width(label, &word).ceil() + 1.0;
    let word = TextStyle { size: word.size * (most / whole).clamp(0.85, 1.0), ..word };
    let text_w = (p.text_width(label, &word).ceil() + 1.0).min(most);
    let x = b.x + (b.w - text_w - room) / 2.0;
    if tick > 0.0 {
        p.icon_smooth(GLYPH_TICK, RectF { x, w: 14.0, ..b }, 12.5 * (0.4 + 0.6 * tick), Rgba(ink.0, ink.1, ink.2, (255.0 * tick) as u8));
    }
    p.text(label, RectF { x: x + room, w: text_w + 1.0, ..b }, &TextStyle { color, align: Align::Left, ..word });
    p.pop_transform(back);
}

/// Somebody writes: who, in which app, and up to two lines of what; or an app
/// asks, with its buttons below.
fn draw_message(p: &mut Painter, r: RectF, k: &PopupKind, now: u64, hits: &mut Vec<HitRegion>) {
    let PopupKind::Notification { id, app, aumid, face, answers, buttons, press, .. } = k else { return };
    let theme = p.theme.clone();
    for (n, (b, label)) in question_buttons(r, buttons.len()).into_iter().zip(buttons).enumerate() {
        draw_question_button(p, b, label, n, press, now);
        if press.said.is_none() {
            hits.push(HitRegion { rect: b, action: Action::Notif(NotifAction::Asked(*id, n)), drag: false });
        }
    }
    let r = if buttons.is_empty() { r } else { RectF { h: r.h - 4.0 - question_rows(buttons.len()) as f32 * QUESTION_ROW, ..r } };
    let c = popup_content(k);
    let pic = draw_who(p, r, face, aumid, (c.glyph, theme.accent));
    let x = pic.x + pic.w + 12.0;
    let mut right = r.x + r.w - 16.0;
    if *answers {
        // Pointed at, all of it opens, with a line to answer in: this says so.
        let b = RectF { x: right - REPLY_SIZE + 2.0, y: r.y + (r.h - REPLY_SIZE) / 2.0, w: REPLY_SIZE, h: REPLY_SIZE };
        p.round_rect(b, REPLY_SIZE / 2.0, Rgba(theme.text.0, theme.text.1, theme.text.2, 0x18));
        p.icon(GLYPH_REPLY, b, 13.0, theme.text);
        right = b.x - 12.0;
    }
    let w = (right - x).max(0.0);
    let text = TextStyle { size: 12.0, color: theme.subtext, ..TextStyle::default() };
    let lines = p.fitted(&c.detail, w, 34.0, &text);
    let below = lines.as_ref().map_or(0.0, |l| Painter::lines_height(l).ceil());
    let top = r.y + ((r.h - 19.0 - below) / 2.0).round();
    // The app only where it says something new.
    let small = TextStyle { size: 11.0, align: Align::Right, ..text };
    let aw = if c.title == *app || c.detail == *app { 0.0 } else { (p.text_width(app, &small).ceil() + 2.0).min(w * 0.35) };
    p.text(app, RectF { x: right - aw, y: top + 1.0, w: aw, h: 17.0 }, &small);
    let title = TextStyle { size: 13.0, weight: 700, color: theme.text, ..TextStyle::default() };
    p.text(&c.title, RectF { x, y: top, w: (w - aw - if aw > 0.0 { 10.0 } else { 0.0 }).max(0.0), h: 18.0 }, &title);
    if let Some(l) = lines {
        // Somebody called: a sign for it, as it isn't something they wrote.
        let call = crate::notifications::store::is_ours(*id);
        if call {
            p.icon(GLYPH_CALL, RectF { x, y: top + 19.0, w: 13.0, h: below }, 11.0, DECLINE);
        }
        p.draw_lines(&l, x + if call { 18.0 } else { 0.0 }, top + 19.0, theme.subtext);
    }
}

/// A reminder's buttons: done with, or once more so many minutes from now.
pub const SNOOZES: [Option<i64>; QUESTION_BUTTONS] = [None, Some(10), Some(60)];

fn snooze_text(minutes: Option<i64>) -> &'static str {
    match minutes {
        None => tr("Done"),
        Some(60) => tr("In 1 hour"),
        Some(_) => tr("In 10 min"),
    }
}

/// Draws a popup filling `r` (the island at the popup's size).
/// `now`: the app's clock, for a call going on.
pub fn draw(p: &mut Painter, r: RectF, k: &PopupKind, now: u64, hits: &mut Vec<HitRegion>) {
    if k.is_talk() {
        return draw_talk(p, r, k, now, hits);
    }
    if k.is_call() {
        return draw_call(p, r, k, hits);
    }
    if matches!(k, PopupKind::Notification { .. }) {
        return draw_message(p, r, k, now, hits);
    }
    let c = popup_content(k);
    let r = match k {
        PopupKind::Reminder { what, at: Some(at), press, .. } => {
            for (n, (b, minutes)) in question_buttons(r, SNOOZES.len()).into_iter().zip(SNOOZES).enumerate() {
                draw_question_button(p, b, snooze_text(minutes), n, press, now);
                if press.said.is_none() {
                    hits.push(HitRegion { rect: b, action: Action::Cal(CalAction::Answer(*at, what.clone(), n)), drag: false });
                }
            }
            RectF { h: r.h - 4.0 - QUESTION_ROW, ..r }
        }
        _ => r,
    };
    if k.size() == SizeClass::Level {
        let battery = if let PopupKind::Battery { percent, plugged } = k { Some((*percent, *plugged)) } else { None };
        return draw_small(p, r, &c, battery);
    }
    let theme = p.theme.clone();
    let dark = p.is_dark();
    let hair = p.hairline();
    let accent = if matches!(k, PopupKind::Error(_)) { Rgba(0xFF, 0x6B, 0x6B, 0xFF) } else { theme.accent };
    let tile = RectF { x: r.x + 12.0, y: r.y + (r.h - 40.0) / 2.0, w: 40.0, h: 40.0 };
    let fill_a = if dark { 0x2E } else { 0x22 };
    p.round_rect(tile, 12.0, Rgba(accent.0, accent.1, accent.2, fill_a));
    if dark {
        p.sheen(tile, 12.0, Rgba(0xFF, 0xFF, 0xFF, 0xFF), 14);
    }
    p.round_rect_stroke(tile, 12.0, hair, Rgba(accent.0, accent.1, accent.2, if dark { 0x52 } else { 0x48 }));
    p.icon(c.glyph, tile, 18.0, accent);

    let text_x = tile.x + tile.w + 12.0;
    let text_w = (r.x + r.w - 16.0 - text_x).max(0.0);
    let mid = r.y + r.h * 0.5;
    let title = TextStyle { size: 13.0, weight: 600, color: theme.text, ..TextStyle::default() };
    let sub = TextStyle { size: 12.0, weight: 400, color: theme.subtext, ..TextStyle::default() };
    p.text(&c.title, RectF { x: text_x, y: mid - 19.0, w: text_w, h: 19.0 }, &title);
    p.text(&c.detail, RectF { x: text_x, y: mid + 1.0, w: text_w, h: 18.0 }, &sub);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_content_shows_percent_and_mute_glyph() {
        let c = popup_content(&PopupKind::Volume { level: 0.42, muted: false });
        assert_eq!((c.title.as_str(), c.detail.as_str(), c.level), ("Volume", "42%", Some(0.42)));
        let m = popup_content(&PopupKind::Volume { level: 0.42, muted: true });
        assert_eq!((m.glyph, m.detail.as_str()), ('\u{E74F}', "Muted"));
    }

    #[test]
    fn a_device_or_network_that_goes_away_says_disconnected() {
        // #74, with names made up here.
        let b = popup_content(&PopupKind::BluetoothGone { name: "Buds".into() });
        assert_eq!((b.glyph, b.title.as_str(), b.detail.as_str()), ('\u{E702}', "Buds", "Disconnected"));
        let on = popup_content(&PopupKind::Wifi { name: "Home".into(), connected: true });
        assert_eq!((on.title.as_str(), on.detail.as_str()), ("Home", "Connected"));
        let off = popup_content(&PopupKind::Wifi { name: "Home".into(), connected: false });
        assert_eq!(off.detail, "Disconnected");
        for k in [PopupKind::BluetoothGone { name: "x".into() }, PopupKind::Wifi { name: "x".into(), connected: true }] {
            assert_eq!(k.size(), SizeClass::Popup);
        }
    }

    #[test]
    fn bluetooth_content_shows_battery_when_known() {
        let c = popup_content(&PopupKind::Bluetooth { name: "Buds".into(), battery: Some(80) });
        assert_eq!((c.title.as_str(), c.detail.as_str(), c.level), ("Buds", "Connected · 80%", None));
        let n = popup_content(&PopupKind::Bluetooth { name: "Mouse".into(), battery: None });
        assert_eq!(n.detail, "Connected");
    }

    #[test]
    fn caps_and_mic_content() {
        assert_eq!(popup_content(&PopupKind::Caps(true)).detail, "On");
        assert_eq!(popup_content(&PopupKind::Mic(true)).glyph, '\u{EC54}');
        assert_eq!(popup_content(&PopupKind::Brightness(70)).level, Some(0.7));
    }

    #[test]
    fn same_kind_replaces_and_extends() {
        let mut q = PopupQueue::default();
        q.push(PopupKind::Volume { level: 0.2, muted: false }, 0, 1500);
        q.push(PopupKind::Volume { level: 0.4, muted: false }, 1000, 1500);
        assert_eq!(q.current(2400), Some(&PopupKind::Volume { level: 0.4, muted: false }));
        assert_eq!(q.current(2600), None);
    }

    fn call(id: u32) -> PopupKind {
        PopupKind::Call { id, app: "Chat".into(), who: "Anna".into(), aumid: String::new(), face: None, buttons: vec![(0, Does::Answer), (1, Does::Decline)] }
    }

    #[test]
    fn a_call_takes_the_place_of_a_message_and_rings_until_it_is_over() {
        let reminder = PopupKind::Reminder { what: "Tea".into(), when: "now".into(), at: None, press: Press::default() };
        let mut q = PopupQueue::default();
        q.push(reminder.clone(), 0, 1000);
        q.push(call(7), 100, 1000);
        q.push(PopupKind::Caps(true), 200, 1000);
        assert_eq!(q.current(60_000), Some(&call(7)));
        q.push(call(8), 60_000, 1000);
        q.end_call(9, 60_000);
        assert_eq!(q.current(60_001), Some(&call(7)), "another one ended");
        q.end_call(7, 60_002);
        assert_eq!(q.current(60_003), Some(&reminder), "it still has to be seen; the key isn't news any more");
        q.end_call(8, 60_004);
        assert_eq!(q.current(60_004 + REMINDER_MS), None, "a call that ended while it waited never shows");
    }

    #[test]
    fn the_card_of_a_call_stays_until_it_is_left_and_gives_way_to_another_call() {
        let talk = PopupKind::Talk { id: 1, who: "Anna".into(), face: None, since: 0, muted: false };
        let mut q = PopupQueue::default();
        q.push(talk.clone(), 0, 1000);
        assert_eq!(q.current(3_600_000), Some(&talk));
        q.end_talk(3_600_000);
        assert_eq!(q.current(3_600_001), None);
        q.push(talk, 0, 1000);
        q.push(call(7), 10, 1000);
        assert_eq!(q.current(20), Some(&call(7)));
    }

    #[test]
    fn a_call_counts_minutes_and_hours() {
        assert_eq!((lasted(3_400).as_str(), lasted(83_000).as_str(), lasted(3_723_000).as_str()), ("0:03", "1:23", "1:02:03"));
    }

    #[test]
    fn answering_is_outermost_and_buttons_never_touch() {
        let r = RectF { x: 0.0, y: 0.0, w: 400.0, h: 72.0 };
        let b = call_buttons(r, &[(0, Does::Decline), (1, Does::Other), (2, Does::AnswerVideo), (3, Does::Answer), (4, Does::Answer)]);
        assert_eq!(b.iter().map(|(_, n, _)| *n).collect::<Vec<_>>(), [3, 2, 0]);
        assert!(b.windows(2).all(|w| w[1].0.x + w[1].0.w < w[0].0.x));
        assert!(call_buttons(r, &[(0, Does::Other)]).is_empty());
    }

    #[test]
    #[ignore = "a picture to look at"]
    fn picture_a_call() {
        let long = PopupKind::Call { id: 1, app: "An app with a long name".into(), who: "Somebody whose name goes on for longer than there is room".into(), aumid: String::new(), face: None, buttons: vec![(0, Does::Answer), (1, Does::AnswerVideo), (2, Does::Decline)] };
        let talk = |who: &str, muted| PopupKind::Talk { id: 1, who: who.into(), face: None, since: 0, muted };
        for (name, k) in [("call", call(1)), ("call-long", long), ("call-talk", talk("Anna", false)), ("call-talk-muted", talk("Somebody whose name goes on for longer", true))] {
            crate::ui::painter::shot::take(name, 400, 72, |p| draw(p, RectF { x: 0.0, y: 0.0, w: 400.0, h: 72.0 }, &k, 83_000, &mut Vec::new()));
        }
    }

    #[test]
    fn different_kind_queues_fifo() {
        let mut q = PopupQueue::default();
        q.push(PopupKind::Caps(true), 0, 1500);
        q.push(PopupKind::Mic(true), 100, 1500);
        assert_eq!(q.current(200), Some(&PopupKind::Caps(true)));
        assert_eq!(q.current(1600), Some(&PopupKind::Mic(true)));
        assert_eq!(q.current(3200), None);
    }

    fn message(id: u32, title: &str, body: &str) -> PopupKind {
        PopupKind::Notification { id, app: "Chat".into(), title: title.into(), aumid: String::new(), body: body.into(), face: None, answers: false, buttons: Vec::new(), press: Press::default() }
    }

    #[test]
    fn a_message_says_who_wrote_and_what_or_else_in_which_app() {
        let said = |k: &PopupKind| {
            let c = popup_content(k);
            (c.title, c.detail)
        };
        assert_eq!(said(&message(1, "Anna", "Lunch?\nAt one")), ("Anna".into(), "Lunch?\nAt one".into()));
        assert_eq!(said(&message(1, "Anna", " ")), ("Anna".into(), "Chat".into()), "its text isn't to be shown");
        assert_eq!(said(&message(1, "", "Backup done")), ("Chat".into(), "Backup done".into()));
    }

    #[test]
    fn what_is_found_out_about_a_message_reaches_it_shown_or_waiting() {
        let answers = |k: Option<&PopupKind>| matches!(k, Some(PopupKind::Notification { answers: true, .. }));
        let mut q = PopupQueue::default();
        q.push(message(1, "Anna", "Lunch?"), 0, 1000);
        assert!(!q.dress(2, &None, true, &[]) && !answers(q.current(1)), "another one");
        assert!(q.dress(1, &None, true, &[]) && answers(q.current(2)));
        let mut q = PopupQueue::default();
        q.push(PopupKind::Caps(true), 0, 1000);
        q.push(message(1, "Anna", "Lunch?"), 0, 1000);
        assert!(!q.dress(1, &None, true, &[]), "not the one that shows");
        assert!(answers(q.current(1001)));
    }

    #[test]
    fn a_question_has_room_for_its_buttons_and_stays_longer() {
        let mut q = PopupQueue::default();
        q.push(message(1, "Sound", "Which device did you plug in?"), 0, 1000);
        assert_eq!(q.current(1).map(PopupKind::size), Some(SizeClass::Call));
        assert!(q.dress(1, &None, false, &["Headphones".into(), "Headset".into(), "Line".into(), "None".into()]));
        assert!(matches!(q.current(2), Some(PopupKind::Notification { buttons, .. }) if buttons.len() == 4), "all of the choices");
        assert_eq!(q.current(MESSAGE_MS + 1).map(PopupKind::size), Some(SizeClass::Choices));
        q.end_message(2, 10);
        assert!(q.current(11).is_some(), "another one was answered");
        q.end_message(1, 12);
        assert_eq!(q.current(13), None);
        let r = RectF { x: 0.0, y: 0.0, w: 400.0, h: 114.0 };
        let b = question_buttons(r, 3);
        assert!(b.windows(2).all(|w| w[0].x + w[0].w < w[1].x) && b.iter().all(|b| b.y > 68.0 && b.y + b.h < r.h && b.x + b.w < r.w));
    }

    #[test]
    fn a_click_is_seen_until_the_app_has_the_answer_and_a_moment_longer() {
        let mut q = PopupQueue::default();
        q.push(message(1, "Sound", "Which device?"), 0, 1000);
        assert!(!q.say(1, 0, 5), "it asks nothing yet");
        q.dress(1, &None, false, &["Headphones".into(), "Headset".into()]);
        assert!(q.point(1, Some(1)) && !q.point(1, Some(1)) && !q.point(2, None));
        assert!(!q.said(1, 9_000), "nothing was clicked");
        assert!(q.say(1, 1, 9_000) && !q.say(1, 0, 9_100), "one answer is enough");
        assert!(q.current(16_000).is_some(), "still on its way");
        assert!(q.said(1, 16_000) && q.current(16_000 + SAID_MS - 1).is_some());
        assert_eq!(q.current(16_000 + SAID_MS), None);
        let p = Press { said: Some((1, 100)), ..Press::default() };
        assert!(p.moves(150) && !p.moves(600));
        let p = Press { done: Some(1000), ..p };
        assert!(p.moves(1100) && !p.moves(1000 + PRESS_MS));
    }

    #[test]
    #[ignore = "pictures to look at"]
    fn picture_a_question_answered() {
        let mut k = message(1, "Which device did you plug in?", "");
        let asks = ["Line In", "Mic In", "Headphones", "Speaker Out", "Headset (with microphone)"].map(String::from);
        k.dress(1, &None, false, &asks);
        for (name, at, lit, said, done) in [("0-lit", 0, Some(2), None, None), ("1-060", 60, None, Some((2, 0)), None), ("2-120", 120, None, Some((2, 0)), None), ("3-sent", 900, None, Some((2, 0)), None), ("4-tick", 1100, None, Some((2, 0)), Some(1000)), ("5-done", 2000, None, Some((2, 0)), Some(1000)), ("6-wide", 2000, None, Some((4, 0)), Some(1000))] {
            if let PopupKind::Notification { press, .. } = &mut k {
                *press = Press { lit, said, done };
            }
            crate::ui::painter::shot::take(&format!("said-{name}"), 400, 152, |p| draw(p, RectF { x: 0.0, y: 0.0, w: 400.0, h: 152.0 }, &k, at, &mut Vec::new()));
        }
    }

    #[test]
    fn many_choices_stand_in_two_rows_that_never_touch() {
        let r = RectF { x: 0.0, y: 0.0, w: 400.0, h: 152.0 };
        for n in 4..=crate::notifications::toast::CHOICES_MOST {
            let b = question_buttons(r, n);
            assert_eq!(b.len(), n);
            for (i, a) in b.iter().enumerate() {
                assert!(a.y >= 70.0 && a.y + a.h < r.h && a.x >= 16.0 && a.x + a.w <= 384.1, "{n} {a:?}");
                assert!(b[i + 1..].iter().all(|c| c.x >= a.x + a.w || c.y >= a.y + a.h), "{n}");
            }
        }
    }

    #[test]
    #[ignore = "a picture to look at"]
    fn picture_a_question() {
        for (name, asks) in [("four", vec!["Headphone", "Headset", "Speaker Out", "Mic In"]), ("five", vec!["Headphone", "Headset", "Line Out", "Speaker Out", "Mic In"]), ("two", vec!["Yes", "No"]), ("three", vec!["Headphones", "Headset with microphone", "Cancel"])] {
            let mut k = message(1, "You just plugged a device into the audio jack", "Which device did you plug in?");
            k.dress(1, &None, false, &asks.into_iter().map(String::from).collect::<Vec<_>>());
            let h = if k.size() == SizeClass::Choices { 152 } else { 114 };
            crate::ui::painter::shot::take(&format!("question-{name}"), 400, h, |p| draw(p, RectF { x: 0.0, y: 0.0, w: 400.0, h: h as f32 }, &k, 0, &mut Vec::new()));
        }
    }

    #[test]
    #[ignore = "a picture to look at"]
    fn picture_a_message() {
        let long = "I could be at the lighthouse at one, if the bus is on time for once. Bring the book, and the umbrella you left here last week!";
        for (name, title, body, answers) in [("chat", "Anna", "Are we still on for lunch?", true), ("long", "Somebody whose name goes on for longer than there is room", long, true), ("hidden", "Anna", "", true), ("mail", "Your tickets for Saturday", "Two seats, row F. Doors open at 19:30.", false)] {
            let mut k = message(1, title, body);
            crate::ui::painter::shot::take(&format!("message-{name}"), 400, 72, |p| {
                let who = (name == "chat" || name == "hidden").then(|| crate::ui::painter::shot::landscape(p, 88, 88, 1));
                k.dress(1, &who, answers, &[]);
                draw(p, RectF { x: 0.0, y: 0.0, w: 400.0, h: 72.0 }, &k, 0, &mut Vec::new());
            });
        }
        for (name, percent, plugged) in [("low", 18, false), ("charging", 62, true), ("full", 100, true)] {
            crate::ui::painter::shot::take(&format!("battery-{name}"), 230, 38, |p| draw(p, RectF { x: 0.0, y: 0.0, w: 230.0, h: 38.0 }, &PopupKind::Battery { percent, plugged }, 0, &mut Vec::new()));
        }
    }

    #[test]
    fn a_message_waits_for_the_pointer_on_it_but_not_for_ever() {
        let n = message(1, "Anna", "Lunch?");
        let mut q = PopupQueue::default();
        q.push(n.clone(), 0, 1000);
        let mut at = MESSAGE_MS;
        while at < 15_000 {
            q.hold(at);
            assert_eq!(q.current(at), Some(&n), "at {at}");
            at += HOLD_MS;
        }
        q.let_go();
        assert_eq!(q.current(at + HOLD_MS), None);
        q.push(n.clone(), 100_000, 1000);
        (0..60).for_each(|i| q.hold(100_000 + i * HOLD_MS));
        assert_eq!(q.current(100_000 + 60 * HOLD_MS), None, "the pointer was only left there");
        q.push(PopupKind::Caps(true), 200_000, 1000);
        q.hold(200_900);
        assert_eq!(q.current(201_001), None, "nothing to click there");
    }

    #[test]
    fn a_reminder_is_answered_at_once_and_shows_it_for_a_moment() {
        let r = |at| PopupKind::Reminder { what: "Tea".into(), when: "Today, 18:00".into(), at, press: Press::default() };
        let mut q = PopupQueue::default();
        q.push(r(Some(5)), 0, 1000);
        q.hold(REMINDER_MS - 10);
        assert!(q.current(REMINDER_MS + 10).is_some(), "it stays while it is pointed at");
        assert!(q.point_reminder(Some(1)) && !q.point_reminder(Some(1)));
        assert!(q.say_reminder(1, 100) && !q.say_reminder(0, 200), "only once");
        q.hold(100 + SAID_MS - 10);
        assert!(q.current(100 + SAID_MS - 1).unwrap().press().unwrap().done.is_some());
        assert_eq!(q.current(100 + SAID_MS), None);
        // An event of a calendar has no buttons, and clicks go through it.
        q.push(r(None), 5000, 1000);
        assert!(!q.say_reminder(0, 5001));
        assert_eq!((r(None).size(), r(None).takes_clicks()), (SizeClass::Popup, false));
        assert_eq!((r(Some(5)).size(), r(Some(5)).takes_clicks()), (SizeClass::Question, true));
    }

    /// For scripts/film.py: a reminder comes and is put off, a frame each 20 ms.
    #[test]
    #[ignore = "for scripts/film.py"]
    fn film_reminder() {
        for i in 0..60 {
            let press = match i {
                0 => Press::default(),
                1 => Press { lit: Some(1), ..Press::default() },
                _ => Press { lit: Some(1), said: Some((1, 1_000)), done: (i >= 20).then_some(1_360) },
            };
            let k = PopupKind::Reminder { what: "Call mum".into(), when: "Today, 06:00 PM".into(), at: Some(5), press };
            let now = 1_000 + 20 * u64::from(i.max(2) - 2u32);
            crate::ui::painter::shot::clear(&format!("film-reminder-{i:03}"), 400, 114, |p| draw(p, RectF { x: 0.0, y: 0.0, w: 400.0, h: 114.0 }, &k, now, &mut Vec::new()));
        }
    }

    #[test]
    fn a_reminder_has_a_button_for_each_answer() {
        let mut hits = Vec::new();
        let k = PopupKind::Reminder { what: "Take the cake out of the oven".into(), when: "Today, 18:00".into(), at: Some(5), press: Press::default() };
        crate::ui::painter::shot::take("reminder", 400, 114, |p| draw(p, RectF { x: 0.0, y: 0.0, w: 400.0, h: 114.0 }, &k, 0, &mut hits));
        let all: Vec<_> = hits.iter().map(|h| h.action.clone()).collect();
        assert_eq!(all, [0, 1, 2].map(|n| Action::Cal(CalAction::Answer(5, "Take the cake out of the oven".into(), n))));
        // Answered: the button has its tick, and none can be clicked any more.
        let press = Press { lit: None, said: Some((1, 0)), done: Some(0) };
        let k = PopupKind::Reminder { what: "Take the cake out of the oven".into(), when: "Today, 18:00".into(), at: Some(5), press };
        hits.clear();
        crate::ui::painter::shot::take("reminder-put-off", 400, 114, |p| draw(p, RectF { x: 0.0, y: 0.0, w: 400.0, h: 114.0 }, &k, 5000, &mut hits));
        assert!(hits.is_empty());
    }

    #[test]
    fn two_reminders_for_the_same_time_both_show() {
        let r = |what: &str| PopupKind::Reminder { what: what.into(), when: "Today, 18:00".into(), at: Some(5), press: Press::default() };
        let mut q = PopupQueue::default();
        q.push(r("a"), 0, 1000);
        q.push(r("b"), 0, 1000);
        q.push(r("c"), 0, 1000);
        assert_eq!(q.current(REMINDER_MS - 1), Some(&r("a")));
        assert_eq!(q.current(REMINDER_MS + 1), Some(&r("b")));
        assert_eq!(q.current(2 * REMINDER_MS + 1), Some(&r("c")));
    }

    #[test]
    fn opening_the_island_keeps_the_reminders_not_shown_yet() {
        let r = |what: &str| PopupKind::Reminder { what: what.into(), when: "Today, 18:00".into(), at: Some(5), press: Press::default() };
        let mut q = PopupQueue::default();
        q.push(r("seen"), 0, 1000);
        q.push(PopupKind::Timer { minutes: 5 }, 0, 1000);
        q.push(r("next"), 0, 1000);
        assert_eq!(q.clear(), [r("next")]);
        assert_eq!(q.current(0), None);
    }

    #[test]
    fn expired_popup_advances() {
        let mut q = PopupQueue::default();
        q.push(PopupKind::Brightness(50), 0, 1000);
        q.push(PopupKind::Caps(false), 0, 1000);
        assert_eq!(q.current(1001), Some(&PopupKind::Caps(false)));
        assert!(q.deadline().is_some());
    }

    #[test]
    fn error_uses_5000ms() {
        let mut q = PopupQueue::default();
        q.push(PopupKind::Error("bad".into()), 0, 1500);
        assert!(q.current(4999).is_some());
        assert!(q.current(5001).is_none());
    }

    #[test]
    fn bluetooth_and_notification_use_3000ms() {
        let mut q = PopupQueue::default();
        q.push(PopupKind::Bluetooth { name: "Buds".into(), battery: Some(80) }, 0, 1500);
        assert!(q.current(2999).is_some());
        assert!(q.current(3001).is_none());
    }

    #[test]
    fn same_kind_waiting_in_queue_is_updated_in_place() {
        let mut q = PopupQueue::default();
        q.push(PopupKind::Caps(true), 0, 1000);
        q.push(PopupKind::Volume { level: 0.1, muted: false }, 0, 1000);
        q.push(PopupKind::Volume { level: 0.9, muted: false }, 10, 1000);
        assert_eq!(q.current(1001), Some(&PopupKind::Volume { level: 0.9, muted: false }));
    }
}
