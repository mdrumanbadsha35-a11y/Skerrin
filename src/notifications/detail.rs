//! One notification filling the whole island: all of its words, what came
//! before from the same sender, the app's buttons and a line to answer in.

use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::Graphics::DirectWrite::IDWriteTextLayout;

use super::answer::Found;
use super::panel::{DANGER, GLYPH_MUTE, GLYPH_NOTE, NotifAction, headline};
use super::store::NotifItem;
use super::toast::{Toast, WHATSAPP, code_in, from_a_person, host, link_in};
use crate::clipboard::panel::relative_time;
use crate::config::Rgba;
use crate::i18n::{tr, trf};
use crate::layout::RectF;
use crate::render::device::RenderDevice;
use crate::render::image::upload_pbgra;
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};
use crate::ui::textbox::TextBox;

/// The page unfolds and folds away; its parts come one after another.
const OPEN_SECS: f32 = 0.30;
const CLOSE_SECS: f32 = 0.16;
const PART_SECS: f32 = 0.22;
/// The next sender's page slides in, a new message grows from its corner, and
/// the line to answer in comes up.
const TURN_SECS: f32 = 0.24;
const TURN_DIP: f32 = 34.0;
const GROW_SECS: f32 = 0.24;
const LINE_SECS: f32 = 0.22;
const READY_SECS: f32 = 0.14;
pub const WHEEL_STEP: f32 = 40.0;
const SIDE: f32 = 14.0;
const HEAD_H: f32 = 40.0;
const FACE: f32 = 38.0;
/// The buttons to call, beside the name.
const CALL_W: f32 = 34.0;
const ICON_W: f32 = 28.0;
/// The small tools beside the buttons.
const TOOL_W: f32 = 27.0;
const CHIP_H: f32 = 26.0;
const GAP: f32 = 6.0;
/// Between two messages of one side.
const NEAR: f32 = 3.0;
const TEXT: f32 = 13.0;
/// The line to answer in grows with what is written, up to three lines.
const LINE_H: f32 = 18.0;
const LINES_MOST: f32 = 3.0;
const FIELD_PAD: f32 = 7.0;
const SEND_W: f32 = LINE_H + 2.0 * FIELD_PAD;
/// How wide a message may be, of the room there is.
const BUBBLE_SHARE: f32 = 0.8;
const BUBBLE_PAD: (f32, f32) = (11.0, 6.0);
const PICTURE_H: f32 = 110.0;
/// The app's buttons beside our own.
const BUTTONS_MOST: usize = super::toast::CHOICES_MOST;
const COPIED_MS: u64 = 1500;

const GLYPH_BACK: char = '\u{E72B}';
const GLYPH_UP: char = '\u{E70E}';
const GLYPH_DOWN: char = '\u{E70D}';
const GLYPH_COPY: char = '\u{E8C8}';
const GLYPH_DONE: char = '\u{E73E}';
const GLYPH_BIN: char = '\u{E74D}';
const GLYPH_SEND: char = '\u{E724}';
const GLYPH_CALL: char = '\u{E717}';
const GLYPH_VIDEO: char = '\u{E714}';
const GLYPH_LINK: char = '\u{E71B}';

/// Who a notification is from: those of one sender are shown together.
pub type Sender = (String, String);

pub fn sender(i: &NotifItem) -> Sender {
    (i.aumid.clone(), i.title.clone())
}

/// One thing said: by them, or by us just now.
#[derive(Clone, Debug, PartialEq)]
struct Said {
    /// None: our own answer.
    id: Option<u32>,
    text: String,
    at_ms: i64,
    /// It came while the page was open.
    born: Option<Instant>,
}

impl Said {
    /// The room for the sign before a call of theirs, which is no message.
    fn sign(&self) -> f32 {
        if self.id.is_some_and(super::store::is_ours) { 18.0 } else { 0.0 }
    }
}

/// What became of our last answer or button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Going {
    Nothing,
    /// An answer is on its way.
    Sending,
    Failed,
}

/// What was copied from here, to show that it was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Copied {
    Text,
    Code,
}

pub struct Detail {
    pub sender: Sender,
    pub app: String,
    said: Vec<Said>,
    /// What the app gave with the newest one, once it is known.
    pub toast: Option<Toast>,
    face: Option<ID2D1Bitmap1>,
    picture: Option<ID2D1Bitmap1>,
    pub reply: TextBox,
    pub going: Going,
    pub copied: Option<(Copied, u64)>,
    pub scroll: f32,
    /// Show the newest: the end, or its beginning when it is a long one.
    to_end: bool,
    /// The title had no room at the top, as last drawn.
    cut: bool,
    closing: bool,
    since: Instant,
    from: f32,
    /// When the page of another sender came here, and from which side.
    turned: Option<(Instant, f32)>,
    /// Since when there is a line to answer in.
    line: Option<Instant>,
    /// Whether there is something to send, and since when that is so.
    armed: (bool, Option<Instant>),
    /// All that moves has come to rest by then.
    rests: Instant,
}

/// How far something begun at `t` is after `secs`, coming to rest softly.
fn eased(t: Option<Instant>, secs: f32) -> f32 {
    let Some(t) = t.filter(|_| crate::ui::hover::animations_on()) else { return 1.0 };
    ease(t.elapsed().as_secs_f32() / secs)
}

fn ease(u: f32) -> f32 {
    1.0 - (1.0 - u.clamp(0.0, 1.0)).powi(4)
}

/// A part of the page that comes `order`-th while the whole is `secs` old.
fn part(secs: f32, order: f32) -> f32 {
    let each = (OPEN_SECS - PART_SECS) / 2.0;
    ease((secs - order * each) / PART_SECS)
}

/// Draws something that far from its place, and only as much there as `seen`.
fn sliding(p: &mut Painter, bounds: RectF, dx: f32, dy: f32, seen: f32, draw: impl FnOnce(&mut Painter)) {
    if seen >= 0.999 && dx.abs() < 0.01 && dy.abs() < 0.01 {
        return draw(p);
    }
    let tf = p.push_move(dx, dy);
    p.push_layer_opacity(RectF { x: bounds.x - TURN_DIP, y: bounds.y - TURN_DIP, w: bounds.w + 2.0 * TURN_DIP, h: bounds.h + 2.0 * TURN_DIP }, seen.clamp(0.0, 1.0));
    draw(p);
    p.pop_layer();
    p.pop_transform(tf);
}

/// Between two colours, `t` of the way.
fn mixed(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let m = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * t.clamp(0.0, 1.0)).round() as u8;
    Rgba(m(a.0, b.0), m(a.1, b.1), m(a.2, b.2), m(a.3, b.3))
}

/// A picture as the graphics chip wants it.
pub fn ready(p: &Option<super::answer::Pixels>, dev: &RenderDevice) -> Option<ID2D1Bitmap1> {
    p.as_ref().and_then(|(w, h, px)| upload_pbgra(dev, *w, *h, px).ok())
}

impl Detail {
    /// `items`: all from this sender. At least one.
    pub fn new(items: &[&NotifItem]) -> Option<Detail> {
        let first = items.first()?;
        let mut d = Detail {
            sender: sender(first),
            app: first.app.clone(),
            said: Vec::new(),
            toast: None,
            face: None,
            picture: None,
            reply: TextBox::default(),
            going: Going::Nothing,
            copied: None,
            scroll: 0.0,
            to_end: true,
            cut: false,
            closing: false,
            since: Instant::now(),
            from: 0.0,
            turned: None,
            line: None,
            armed: (false, None),
            rests: Instant::now(),
        };
        d.follow(items);
        d.said.iter_mut().for_each(|s| s.born = None);
        d.runs(OPEN_SECS);
        Some(d)
    }

    /// The same place in the island, already open: no unfolding again.
    pub fn already_open(mut self) -> Detail {
        self.from = 1.0;
        self
    }

    /// It comes from below in the list (`by` more than 0) or from above.
    pub fn turn(&mut self, by: i32) {
        self.turned = Some((Instant::now(), by.signum() as f32));
        self.runs(TURN_SECS);
    }

    /// Something moves for that long. A little more, for the picture in which
    /// it has come to rest.
    fn runs(&mut self, secs: f32) {
        self.rests = self.rests.max(Instant::now() + Duration::from_secs_f32(secs + 0.03));
    }

    /// Takes in what `items` (all from this sender) say; true: something new.
    pub fn follow(&mut self, items: &[&NotifItem]) -> bool {
        let newest = self.newest();
        let mut changed = false;
        for i in items {
            match self.said.iter_mut().find(|s| s.id == Some(i.id)) {
                Some(s) if s.text == i.body => {}
                Some(s) => {
                    s.text.clone_from(&i.body);
                    changed = true;
                }
                None => {
                    self.said.push(Said { id: Some(i.id), text: i.body.clone(), at_ms: i.at_ms, born: Some(Instant::now()) });
                    changed = true;
                }
            }
        }
        self.said.sort_by_key(|s| s.at_ms);
        self.to_end |= changed;
        if changed {
            self.runs(GROW_SECS);
        }
        self.newest() != newest
    }

    /// The one that is answered. Not a call of theirs, while they have written
    /// too: there is nothing to answer in it.
    pub fn newest(&self) -> Option<u32> {
        let mut all = self.said.iter().rev().filter_map(|s| s.id);
        all.clone().find(|id| !super::store::is_ours(*id)).or_else(|| all.next())
    }

    pub fn ids(&self) -> Vec<u32> {
        self.said.iter().filter_map(|s| s.id).collect()
    }

    pub fn found(&mut self, f: &Found, dev: &RenderDevice) {
        self.face = ready(&f.face, dev).or(self.face.take());
        self.picture = ready(&f.picture, dev);
        self.toast = Some(f.toast.clone());
        if self.can_answer() && self.line.is_none() {
            self.line = Some(Instant::now());
            self.runs(LINE_SECS);
        }
        self.to_end = true;
    }

    /// Ours goes under theirs at once; whether it arrived is told by `going`.
    pub fn said_ours(&mut self, text: &str, at_ms: i64) {
        // Theirs may carry a time a little ahead of this PC's clock.
        let at_ms = self.said.last().map_or(at_ms, |s| at_ms.max(s.at_ms));
        self.said.push(Said { id: None, text: text.into(), at_ms, born: Some(Instant::now()) });
        self.runs(GROW_SECS);
        self.reply.set("");
        self.going = Going::Sending;
        self.to_end = true;
    }

    /// The app took it, or didn't: then the words go back into the line.
    pub fn told(&mut self, ok: bool) {
        if self.going == Going::Sending && !ok {
            if let Some(at) = self.said.iter().rposition(|s| s.id.is_none()) {
                let s = self.said.remove(at);
                if self.reply.text().is_empty() {
                    self.reply.set(&s.text);
                }
            }
        }
        self.going = if ok { Going::Nothing } else { Going::Failed };
    }

    pub fn can_answer(&self) -> bool {
        self.toast.as_ref().is_some_and(|t| t.field.is_some())
    }

    /// Whether the one it is from can be called.
    pub fn can_call(&self) -> bool {
        self.sender.0.starts_with(WHATSAPP) && self.toast.as_ref().is_some_and(|t| from_a_person(&t.launch))
    }

    /// The line that is written in, if there is one.
    pub fn line(&mut self) -> Option<&mut TextBox> {
        self.can_answer().then_some(&mut self.reply)
    }

    /// All of the words, to copy.
    pub fn words(&self) -> String {
        let all: Vec<&str> = self.said.iter().filter(|s| s.id.is_some() && !s.text.is_empty()).map(|s| s.text.as_str()).collect();
        if all.is_empty() { self.sender.1.clone() } else { all.join("\n") }
    }

    /// The newest message's code, its title looked through too.
    pub fn code(&self) -> Option<String> {
        let s = self.said.iter().rev().find(|s| s.id.is_some())?;
        code_in(&format!("{}\n{}", self.sender.1, s.text))
    }

    pub fn link(&self) -> Option<String> {
        self.said.iter().rev().filter(|s| s.id.is_some()).find_map(|s| link_in(&s.text))
    }

    pub fn close(&mut self) {
        if !self.closing {
            self.from = self.shown();
            self.since = Instant::now();
            self.closing = true;
            self.rests = self.since;
            self.runs(CLOSE_SECS);
        }
        self.reply.keys.release();
    }

    pub fn is_closing(&self) -> bool {
        self.closing
    }

    /// Moving: draw with every frame.
    pub fn moves(&self) -> bool {
        crate::ui::hover::animations_on() && Instant::now() < self.rests
    }

    pub fn is_gone(&self) -> bool {
        self.closing && !self.moves()
    }

    /// How far it is unfolded.
    fn shown(&self) -> f32 {
        if self.closing {
            return self.from * (1.0 - eased(Some(self.since), CLOSE_SECS));
        }
        self.from + (1.0 - self.from) * eased(Some(self.since), OPEN_SECS)
    }

    /// How far the `order`-th part of the page has come.
    fn come(&self, order: f32) -> f32 {
        if self.closing || self.from >= 1.0 || !crate::ui::hover::animations_on() { 1.0 } else { part(self.since.elapsed().as_secs_f32(), order) }
    }

    /// `more`: there are others to go to; `quiet`: its app is muted;
    /// `tick`: the time `copied` is measured by.
    pub fn draw(&mut self, p: &mut Painter, full: RectF, now_ms: i64, tick: u64, more: bool, quiet: bool, hits: &mut Vec<HitRegion>) {
        let t = self.shown();
        let moved = (t < 0.999).then(|| {
            let tf = p.push_scale(full.x + full.w / 2.0, full.y, 0.97 + 0.03 * t);
            p.push_layer_opacity(full, t);
            tf
        });
        // Only a right-click does something on the words: it goes back.
        hits.push(HitRegion { rect: full, action: Action::Notif(NotifAction::Words), drag: false });
        let r = RectF { x: full.x + SIDE, y: full.y + 10.0, w: full.w - 2.0 * SIDE, h: full.h - 22.0 };
        let turn = eased(self.turned.map(|t| t.0), TURN_SECS);
        let aside = self.turned.map_or(0.0, |t| t.1) * TURN_DIP * (1.0 - turn);

        let head = self.come(0.0);
        sliding(p, full, 0.0, -8.0 * (1.0 - head), head, |p| self.draw_head(p, RectF { h: HEAD_H, ..r }, now_ms, (aside, turn), hits));
        // The line makes room for itself: what is above gives way with it.
        let line = if self.can_answer() { eased(self.line, LINE_SECS) } else { 0.0 };
        let low = self.come(2.0);
        let mut bottom = r.y + r.h;
        if line > 0.0 {
            let h = self.reply_height(p, r);
            let down = (h + 8.0) * (1.0 - line) + 10.0 * (1.0 - low);
            sliding(p, full, 0.0, down, line * low, |p| self.draw_reply(p, RectF { y: r.y + r.h - h, h, ..r }, hits));
            bottom -= (h + 8.0) * line;
        }
        let row = RectF { y: bottom - CHIP_H, h: CHIP_H, ..r };
        sliding(p, full, 0.0, 10.0 * (1.0 - low), low, |p| {
            let right = self.draw_tools(p, row, tick, more, quiet, hits);
            let left = RectF { w: (right - 8.0 - row.x).max(0.0), ..row };
            self.draw_chips(p, left, tick, hits);
        });
        let top = r.y + HEAD_H + 8.0;
        let words = self.come(1.0);
        let view = RectF { y: top, h: (row.y - 8.0 - top).max(1.0), ..r };
        sliding(p, full, aside, 10.0 * (1.0 - words), words * turn, |p| self.draw_said(p, view, now_ms));
        if let Some(tf) = moved {
            p.pop_layer();
            p.pop_transform(tf);
        }
    }

    fn just_copied(&self, what: Copied, tick: u64) -> bool {
        self.copied.is_some_and(|(w, at)| w == what && tick.saturating_sub(at) < COPIED_MS)
    }

    /// Who it is from, and the buttons to call them. `turn`: how far aside the
    /// name is, and how much of it is there, while another page comes in.
    fn draw_head(&mut self, p: &mut Painter, r: RectF, now_ms: i64, turn: (f32, f32), hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let back = RectF { x: r.x - 4.0, y: r.y + (r.h - ICON_W) / 2.0, w: ICON_W, h: ICON_W };
        p.icon(GLYPH_BACK, back, 12.0, theme.text);
        hits.push(HitRegion { rect: back, action: Action::Notif(NotifAction::Back), drag: false });
        let mut right = r.x + r.w;
        if self.can_call() {
            for (glyph, video) in [(GLYPH_CALL, false), (GLYPH_VIDEO, true)] {
                let b = RectF { x: right - CALL_W, y: r.y + (r.h - CALL_W) / 2.0, w: CALL_W, h: CALL_W };
                p.round_rect(b, CALL_W / 2.0, Rgba(theme.text.0, theme.text.1, theme.text.2, 0x18));
                p.icon(glyph, b, 15.0, theme.text);
                hits.push(HitRegion { rect: b, action: Action::Notif(NotifAction::Dial { video }), drag: false });
                right = b.x - 8.0;
            }
        }

        sliding(p, r, turn.0, 0.0, turn.1, |p| {
            let face = RectF { x: r.x + ICON_W + 2.0, y: r.y + (r.h - FACE) / 2.0, w: FACE, h: FACE };
            let app = crate::ui::app_icons::get(&self.sender.0);
            match (&self.face, app) {
                (Some(who), app) => {
                    p.image(who, face, FACE / 2.0);
                    if let Some(app) = app {
                        p.scaled_image(&app, RectF { x: face.x + FACE - 13.0, y: face.y + FACE - 13.0, w: 16.0, h: 16.0 });
                    }
                }
                (None, Some(app)) => p.scaled_image(&app, face.inset(3.0)),
                (None, None) => p.icon(GLYPH_NOTE, face, 17.0, theme.subtext),
            }
            let tx = face.x + FACE + 11.0;
            let tw = (right - 4.0 - tx).max(0.0);
            let title = TextStyle { size: 14.5, weight: 700, color: theme.text, ..TextStyle::default() };
            let name = headline(&self.sender.1, &self.app);
            let cut = p.text_width(name, &title) > tw;
            p.text(name, RectF { x: tx, y: r.y + 1.0, w: tw, h: 20.0 }, &title);
            self.cut = cut;
            let at = self.said.iter().rev().find(|s| s.id.is_some()).map_or(now_ms, |s| s.at_ms);
            let (sub, c) = match self.going {
                Going::Failed => (trf("{} didn't respond", &[&self.app]), DANGER),
                _ => (format!("{}  ·  {}", self.app, relative_time(now_ms, at)), theme.subtext),
            };
            p.text(&sub, RectF { x: tx, y: r.y + 21.0, w: tw, h: 16.0 }, &TextStyle { size: 11.5, color: c, ..TextStyle::default() });
        });
    }

    /// The small tools at the right end of `r`; returns where they begin.
    fn draw_tools(&self, p: &mut Painter, r: RectF, tick: u64, more: bool, quiet: bool, hits: &mut Vec<HitRegion>) -> f32 {
        let theme = p.theme.clone();
        let copied = self.just_copied(Copied::Text, tick);
        let mut from_right = vec![
            (GLYPH_BIN, 12.5, theme.subtext, NotifAction::DismissShown),
            (GLYPH_MUTE, 12.5, if quiet { theme.accent } else { theme.subtext }, NotifAction::MuteShown),
            (if copied { GLYPH_DONE } else { GLYPH_COPY }, 12.5, if copied { theme.accent } else { theme.subtext }, NotifAction::CopyText),
        ];
        if more {
            from_right.push((GLYPH_DOWN, 10.5, theme.subtext, NotifAction::Step(1)));
            from_right.push((GLYPH_UP, 10.5, theme.subtext, NotifAction::Step(-1)));
        }
        let mut x = r.x + r.w + 5.0;
        for (glyph, size, c, does) in from_right {
            x -= TOOL_W;
            let b = RectF { x, y: r.y + (r.h - TOOL_W) / 2.0, w: TOOL_W, h: TOOL_W };
            p.icon(glyph, b, size, c);
            hits.push(HitRegion { rect: b, action: Action::Notif(does), drag: false });
        }
        x
    }

    /// How high the line to answer in is with what is written in it.
    fn reply_height(&self, p: &mut Painter, r: RectF) -> f32 {
        let st = TextStyle { size: TEXT, ..TextStyle::default() };
        // An empty last line has no height of its own.
        let written = self.reply.text();
        let measured = if written.ends_with('\n') { format!("{written} ") } else { written.to_string() };
        let lines = p.lines(&measured, r.w - SEND_W - 8.0 - 28.0, &st).map_or(LINE_H, |l| Painter::lines_height(&l));
        lines.clamp(LINE_H, LINE_H * LINES_MOST) + 2.0 * FIELD_PAD
    }

    /// The line to answer in, all of `r`.
    fn draw_reply(&mut self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let faint = |a| Rgba(theme.text.0, theme.text.1, theme.text.2, a);
        let (least, bottom, h) = (SEND_W, r.y + r.h, r.h);
        let w = r.w - least - 8.0;
        let inner_w = w - 28.0;
        let st = TextStyle { size: TEXT, color: theme.text, ..TextStyle::default() };
        let field = RectF { x: r.x, y: r.y, w, h };
        p.round_rect(field, least / 2.0, faint(0x14));
        let theirs = self.toast.as_ref().and_then(|t| t.field.as_ref()).map(|f| f.hint.as_str()).filter(|h| !h.trim().is_empty());
        let hint = theirs.unwrap_or(tr("Write a reply")).to_string();
        let written = &mut self.reply;
        let line = match written.keys.active() {
            true => Rgba(theme.accent.0, theme.accent.1, theme.accent.2, 0x70),
            false => faint(0x1C),
        };
        p.round_rect_stroke(field, least / 2.0, p.hairline(), line);
        let inner = RectF { x: field.x + 14.0, y: field.y + FIELD_PAD, w: inner_w, h: h - 2.0 * FIELD_PAD };
        // The hint stays while nothing is written: the line has the keyboard
        // from the start, and would only show a caret.
        if written.text().is_empty() && written.keys.active() {
            p.text(&hint, RectF { x: inner.x + 4.0, w: inner.w - 4.0, ..inner }, &TextStyle { color: theme.subtext, ..st });
        }
        written.draw(p, inner, &hint, TEXT);

        let ready = !written.text().trim().is_empty() && self.going != Going::Sending;
        if self.armed.0 != ready {
            self.armed = (ready, Some(Instant::now()));
            self.runs(READY_SECS);
        }
        let on = eased(self.armed.1, READY_SECS);
        let on = if ready { on } else { 1.0 - on };
        let send = RectF { x: r.x + r.w - least, y: bottom - least, w: least, h: least };
        p.round_rect(send, least / 2.0, mixed(faint(0x14), theme.accent, on));
        p.icon(GLYPH_SEND, send, 13.0 + on, mixed(theme.subtext, Rgba(0x10, 0x10, 0x12, 0xFF), on));
        hits.push(HitRegion { rect: send, action: Action::Notif(NotifAction::Send), drag: false });
    }

    /// What can be done with it, in a row; what has no room is left out.
    fn draw_chips(&self, p: &mut Painter, r: RectF, tick: u64, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let mut chips: Vec<(Option<char>, String, bool, NotifAction)> = Vec::new();
        if let Some(code) = self.code() {
            let glyph = if self.just_copied(Copied::Code, tick) { GLYPH_DONE } else { GLYPH_COPY };
            chips.push((Some(glyph), code, true, NotifAction::CopyCode));
        }
        chips.push((None, trf("Open {}", &[&self.app]), false, NotifAction::OpenApp));
        for (n, b) in self.toast.iter().flat_map(|t| t.buttons.iter().enumerate()).take(BUTTONS_MOST) {
            chips.push((None, b.label.clone(), false, NotifAction::Press(n)));
        }
        if let Some(place) = self.link().as_deref().and_then(host) {
            chips.push((Some(GLYPH_LINK), place.to_string(), false, NotifAction::OpenLink));
        }
        let mut x = r.x;
        for (glyph, label, strong, does) in chips {
            let c = if strong { Rgba(0x10, 0x10, 0x12, 0xFF) } else { theme.text };
            let st = TextStyle { size: 12.0, weight: 600, color: c, align: Align::Left, ..TextStyle::default() };
            let mark = if glyph.is_some() { 18.0 } else { 0.0 };
            let word = p.text_width(&label, &st).ceil().min(170.0) + 1.0;
            let b = RectF { x, w: word + mark + 24.0, ..r };
            if b.x + b.w > r.x + r.w {
                continue;
            }
            p.round_rect(b, r.h / 2.0, if strong { theme.accent } else { Rgba(theme.text.0, theme.text.1, theme.text.2, 0x16) });
            if let Some(g) = glyph {
                p.icon(g, RectF { x: b.x + 9.0, w: 16.0, ..b }, 11.5, c);
            }
            p.text(&label, RectF { x: b.x + 12.0 + mark, w: word, ..b }, &st);
            hits.push(HitRegion { rect: b, action: Action::Notif(does), drag: false });
            x += b.w + GAP;
        }
    }

    fn draw_said(&mut self, p: &mut Painter, view: RectF, now_ms: i64) {
        let theme = p.theme.clone();
        let tint = |c: Rgba, a| Rgba(c.0, c.1, c.2, a);
        // One message is read as a text, several as a conversation.
        let talk = self.can_answer() || self.said.len() > 1;
        let (px, py) = if talk { BUBBLE_PAD } else { (0.0, 0.0) };
        let most = if talk { view.w * BUBBLE_SHARE } else { view.w - 8.0 };
        let st = TextStyle { size: if talk { TEXT } else { TEXT + 0.5 }, color: theme.text, ellipsis: false, ..TextStyle::default() };
        // All of a title that is cut off above.
        let title = Said { id: self.newest(), text: self.sender.1.clone(), at_ms: now_ms, born: None };
        let mut shown: Vec<&Said> = self.said.iter().collect();
        if self.cut && !talk {
            shown.insert(0, &title);
        }
        let laid: Vec<(&Said, IDWriteTextLayout, f32, f32)> = shown
            .into_iter()
            .filter(|s| !s.text.is_empty())
            .filter_map(|s| p.lines(&s.text, most - 2.0 * px, &st).map(|l| (s, l)))
            .map(|(s, l)| {
                let mut m = Default::default();
                let wide = if unsafe { l.GetMetrics(&mut m) }.is_ok() { m.widthIncludingTrailingWhitespace.ceil() } else { most - 2.0 * px };
                let h = Painter::lines_height(&l);
                (s, l, wide + s.sign() + 2.0 * px, h + 2.0 * py)
            })
            .collect();
        let shot = self.picture.as_ref().map(|b| {
            let s = unsafe { b.GetSize() };
            let k = (PICTURE_H / s.height.max(1.0)).min(view.w * BUBBLE_SHARE / s.width.max(1.0)).min(1.0);
            (b, s.width * k, s.height * k)
        });
        // Messages of one side stand close together, like one thing said.
        let after = |n: usize| if talk && laid.get(n + 1).is_some_and(|l| l.0.id.is_none() == laid[n].0.id.is_none()) { NEAR } else { GAP };
        // A new one makes room for itself while it grows.
        let grown: Vec<f32> = laid.iter().map(|l| eased(l.0.born, GROW_SECS)).collect();
        let gaps: Vec<f32> = (0..laid.len()).map(after).collect();
        let total = (0..laid.len()).map(|n| (laid[n].3 + gaps[n]) * grown[n]).sum::<f32>() + shot.as_ref().map_or(0.0, |s| s.2 + GAP);
        let end = (total - view.h).max(0.0);
        let newest = total - laid.last().map_or(0.0, |l| l.3 + GAP);
        // Until it is there, the end keeps moving on.
        let to_end = self.to_end;
        self.to_end &= grown.iter().any(|g| *g < 1.0);
        self.scroll = if to_end { if laid.len() == 1 || !talk { 0.0 } else { end.min(newest.max(0.0)) } } else { self.scroll.clamp(0.0, end) };
        if !self.closing {
            crate::ui::scroll::report(RectF { w: view.w + 8.0, ..view }, self.scroll, total, false, WHEEL_STEP);
        }
        p.push_clip(view);
        let mut y = view.y - self.scroll;
        if let Some((b, w, h)) = shot {
            p.image(b, RectF { x: view.x, y, w, h }, 10.0);
            y += h + GAP;
        }
        let last = laid.len().saturating_sub(1);
        for (n, (s, l, w, h)) in laid.into_iter().enumerate() {
            let ours = s.id.is_none();
            let g = grown[n];
            let b = RectF { x: if ours { view.x + view.w - w } else { view.x }, y, w, h };
            // From the corner of who says it.
            let growing = (g < 1.0).then(|| {
                let tf = p.push_scale(if ours { b.x + b.w } else { b.x }, b.y + b.h, 0.8 + 0.2 * g);
                p.push_layer_opacity(RectF { x: view.x, y: b.y, w: view.w, h: b.h }, g);
                tf
            });
            if talk {
                p.round_rect(b, 12.0, if ours { tint(theme.accent, 0x3C) } else { tint(theme.text, 0x14) });
                let note = match (ours, self.going) {
                    (true, Going::Sending) if n == last => tr("Sending…").to_string(),
                    (true, _) => tr("Sent").to_string(),
                    (false, _) => relative_time(now_ms, s.at_ms),
                };
                let small = TextStyle { size: 10.5, color: theme.subtext, align: if ours { Align::Right } else { Align::Left }, ..TextStyle::default() };
                let room = 90.0;
                let nx = if ours { b.x - room - 8.0 } else { b.x + b.w + 8.0 };
                p.text(&note, RectF { x: nx, y: b.y + b.h - 20.0, w: room, h: 16.0 }, &small);
            }
            if s.sign() > 0.0 {
                p.icon(GLYPH_CALL, RectF { x: b.x + px, w: 13.0, ..b }, 11.5, DANGER);
            }
            p.draw_lines(&l, b.x + px + s.sign(), b.y + py, theme.text);
            if let Some(tf) = growing {
                p.pop_layer();
                p.pop_transform(tf);
            }
            y += (h + gaps[n]) * g;
        }
        p.pop_clip();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(id: u32, body: &str, at: i64) -> NotifItem {
        NotifItem { id, aumid: "chat".into(), app: "Chat".into(), title: "Anna".into(), body: body.into(), at_ms: at }
    }

    #[test]
    fn messages_of_one_sender_stand_in_their_order_and_the_newest_is_answered() {
        let (a, b, c) = (n(1, "Hi", 10), n(2, "Lunch?", 20), n(3, "At one", 30));
        let mut d = Detail::new(&[&b, &a]).unwrap();
        assert_eq!(d.words(), "Hi\nLunch?");
        assert_eq!(d.newest(), Some(2));
        assert!(!d.follow(&[&a, &b]), "nothing new");
        assert!(d.follow(&[&c]));
        assert_eq!((d.newest(), d.ids()), (Some(3), vec![1, 2, 3]));
        assert!(Detail::new(&[]).is_none());
    }

    #[test]
    fn an_answer_the_app_didnt_take_goes_back_into_the_line() {
        let mut d = Detail::new(&[&n(1, "Lunch?", 10)]).unwrap();
        d.reply.set("Yes");
        d.said_ours("Yes", 5);
        assert_eq!((d.reply.text(), d.said.len(), d.going), ("", 2, Going::Sending));
        assert_eq!(d.said[1].at_ms, 10, "under theirs, whatever the clocks say");
        d.told(false);
        assert_eq!((d.reply.text(), d.said.len(), d.going), ("Yes", 1, Going::Failed));
        d.said_ours("Yes", 20);
        d.told(true);
        assert_eq!((d.reply.text(), d.said.len(), d.going), ("", 2, Going::Nothing));
        assert_eq!(d.words(), "Lunch?", "copying is for what they wrote");
        assert_eq!(d.newest(), Some(1));
    }

    #[test]
    fn the_parts_of_the_page_come_one_after_another_and_all_arrive() {
        for i in 0..=30 {
            let t = i as f32 * OPEN_SECS / 30.0;
            assert!(part(t, 0.0) >= part(t, 1.0) && part(t, 1.0) >= part(t, 2.0), "at {t}");
        }
        assert_eq!((part(0.0, 0.0), part(OPEN_SECS + 0.001, 2.0)), (0.0, 1.0));
        assert_eq!((mixed(Rgba(0, 0, 0, 0), Rgba(200, 100, 50, 255), 0.0), mixed(Rgba(0, 0, 0, 0), Rgba(200, 100, 50, 255), 1.0)), (Rgba(0, 0, 0, 0), Rgba(200, 100, 50, 255)));
    }

    #[test]
    fn only_what_comes_while_the_page_is_open_grows_into_it() {
        let mut d = Detail::new(&[&n(1, "Hi", 10)]).unwrap();
        assert!(d.said[0].born.is_none());
        d.follow(&[&n(2, "Lunch?", 20)]);
        d.said_ours("Yes", 30);
        assert!(d.said[1..].iter().all(|s| s.born.is_some()));
    }

    /// Moments of the page's motion, as if that long had passed.
    #[test]
    #[ignore = "a picture to look at"]
    fn picture_a_page_in_motion() {
        let ago = |ms: u64| Instant::now() - Duration::from_millis(ms);
        let xml = "<toast launch='tag=123456789%40lid'><visual/><actions><input id='a' type='text' placeHolderContent='Type a message'/><action content='Send' arguments='r' hint-inputId='a'/></actions></toast>";
        let page = || {
            let mut d = Detail::new(&[&n(1, "Are we still on for lunch?", 10), &n(2, "I could be at the lighthouse at one.", 20)]).unwrap();
            d.sender.0 = format!("{WHATSAPP}x!App");
            d.toast = super::super::toast::read(xml);
            d
        };
        let shot = |name: &str, mut d: Detail| {
            crate::ui::painter::shot::take(&format!("move-{name}"), 536, 260, |p| d.draw(p, RectF { x: 0.0, y: 0.0, w: 536.0, h: 260.0 }, 60_000, 0, true, false, &mut Vec::new()));
        };
        for ms in [30, 90, 160] {
            let mut d = page();
            d.since = ago(ms);
            shot(&format!("1-open-{ms:03}"), d);
            let mut d = page().already_open();
            d.turned = Some((ago(ms / 2), 1.0));
            shot(&format!("2-turn-{ms:03}"), d);
            let mut d = page().already_open();
            d.line = Some(ago(ms / 2));
            d.said_ours("On my way!", 30);
            d.said.last_mut().unwrap().born = Some(ago(ms / 2));
            shot(&format!("3-grow-{ms:03}"), d);
        }
    }

    #[test]
    fn a_failed_button_brings_back_no_answer_sent_before() {
        let mut d = Detail::new(&[&n(1, "Lunch?", 10)]).unwrap();
        d.said_ours("Yes", 20);
        d.told(true);
        d.told(false);
        assert_eq!((d.said.len(), d.reply.text()), (2, ""));
    }
}
