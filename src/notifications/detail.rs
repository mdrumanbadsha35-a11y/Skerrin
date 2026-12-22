//! One notification filling the whole island: all of its words, what came
//! before from the same sender, the app's buttons and a line to answer in.

use std::time::Instant;

use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::Graphics::DirectWrite::IDWriteTextLayout;

use super::answer::Found;
use super::panel::{DANGER, GLYPH_MUTE, GLYPH_NOTE, NotifAction, headline};
use super::store::NotifItem;
use super::toast::{Toast, code_in, host, link_in};
use crate::clipboard::panel::relative_time;
use crate::config::Rgba;
use crate::i18n::{tr, trf};
use crate::layout::RectF;
use crate::render::device::RenderDevice;
use crate::render::image::upload_pbgra;
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};
use crate::ui::textbox::TextBox;

const OPEN_SECS: f32 = 0.18;
pub const WHEEL_STEP: f32 = 40.0;
const SIDE: f32 = 14.0;
const HEAD_H: f32 = 36.0;
const FACE: f32 = 32.0;
const ICON_W: f32 = 28.0;
const CHIP_H: f32 = 26.0;
const GAP: f32 = 6.0;
const TEXT: f32 = 13.0;
/// The line to answer in grows with what is written, up to three lines.
const LINE_H: f32 = 18.0;
const LINES_MOST: f32 = 3.0;
const FIELD_PAD: f32 = 7.0;
/// How wide a message may be, of the room there is.
const BUBBLE_SHARE: f32 = 0.8;
const BUBBLE_PAD: (f32, f32) = (11.0, 6.0);
const PICTURE_H: f32 = 110.0;
/// The app's buttons beside our own.
const BUTTONS_MOST: usize = 3;
const COPIED_MS: u64 = 1500;

const GLYPH_BACK: char = '\u{E72B}';
const GLYPH_UP: char = '\u{E70E}';
const GLYPH_DOWN: char = '\u{E70D}';
const GLYPH_COPY: char = '\u{E8C8}';
const GLYPH_DONE: char = '\u{E73E}';
const GLYPH_BIN: char = '\u{E74D}';
const GLYPH_SEND: char = '\u{E724}';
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
        };
        d.follow(items);
        Some(d)
    }

    /// The same place in the island, already open: no unfolding again.
    pub fn already_open(mut self) -> Detail {
        self.from = 1.0;
        self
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
                    self.said.push(Said { id: Some(i.id), text: i.body.clone(), at_ms: i.at_ms });
                    changed = true;
                }
            }
        }
        self.said.sort_by_key(|s| s.at_ms);
        self.to_end |= changed;
        self.newest() != newest
    }

    /// The one that is answered.
    pub fn newest(&self) -> Option<u32> {
        self.said.iter().rev().find_map(|s| s.id)
    }

    pub fn ids(&self) -> Vec<u32> {
        self.said.iter().filter_map(|s| s.id).collect()
    }

    pub fn found(&mut self, f: Option<Found>, dev: &RenderDevice) {
        let Some(f) = f else { return };
        let ready = |p: Option<super::answer::Pixels>| p.and_then(|(w, h, px)| upload_pbgra(dev, w, h, &px).ok());
        self.face = ready(f.face).or(self.face.take());
        self.picture = ready(f.picture);
        self.toast = Some(f.toast);
        self.to_end = true;
    }

    /// Ours goes under theirs at once; whether it arrived is told by `going`.
    pub fn said_ours(&mut self, text: &str, at_ms: i64) {
        // Theirs may carry a time a little ahead of this PC's clock.
        let at_ms = self.said.last().map_or(at_ms, |s| at_ms.max(s.at_ms));
        self.said.push(Said { id: None, text: text.into(), at_ms });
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
        }
        self.reply.keys.release();
    }

    pub fn is_closing(&self) -> bool {
        self.closing
    }

    /// Moving: draw with every frame.
    pub fn moves(&self) -> bool {
        let to = if self.closing { 0.0 } else { 1.0 };
        self.from != to && crate::ui::hover::animations_on() && self.since.elapsed().as_secs_f32() < OPEN_SECS
    }

    pub fn is_gone(&self) -> bool {
        self.closing && !self.moves()
    }

    /// How far it is unfolded.
    fn shown(&self) -> f32 {
        let to = if self.closing { 0.0 } else { 1.0 };
        if !self.moves() {
            return to;
        }
        let u = (self.since.elapsed().as_secs_f32() / OPEN_SECS).clamp(0.0, 1.0);
        self.from + (to - self.from) * (1.0 - (1.0 - u).powi(3))
    }

    /// `more`: there are others to go to; `quiet`: its app is muted;
    /// `tick`: the time `copied` is measured by.
    pub fn draw(&mut self, p: &mut Painter, full: RectF, now_ms: i64, tick: u64, more: bool, quiet: bool, hits: &mut Vec<HitRegion>) {
        let t = self.shown();
        let moved = (t < 0.999).then(|| {
            let tf = p.push_scale(full.x + full.w / 2.0, full.y + full.h / 2.0, 0.95 + 0.05 * t);
            p.push_layer_opacity(full, t);
            tf
        });
        // Only a right-click does something on the words: it goes back.
        hits.push(HitRegion { rect: full, action: Action::Notif(NotifAction::Words), drag: false });
        let r = RectF { x: full.x + SIDE, y: full.y + 10.0, w: full.w - 2.0 * SIDE, h: full.h - 22.0 };
        self.draw_head(p, RectF { h: HEAD_H, ..r }, now_ms, tick, more, quiet, hits);
        let mut bottom = r.y + r.h;
        if self.can_answer() {
            bottom = self.draw_reply(p, r, bottom, hits) - 8.0;
        }
        self.draw_chips(p, RectF { y: bottom - CHIP_H, h: CHIP_H, ..r }, tick, hits);
        let top = r.y + HEAD_H + 8.0;
        self.draw_said(p, RectF { y: top, h: (bottom - CHIP_H - 8.0 - top).max(1.0), ..r }, now_ms);
        if let Some(tf) = moved {
            p.pop_layer();
            p.pop_transform(tf);
        }
    }

    fn just_copied(&self, what: Copied, tick: u64) -> bool {
        self.copied.is_some_and(|(w, at)| w == what && tick.saturating_sub(at) < COPIED_MS)
    }

    fn draw_head(&mut self, p: &mut Painter, r: RectF, now_ms: i64, tick: u64, more: bool, quiet: bool, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let mid = r.y + (r.h - ICON_W) / 2.0;
        let mut button = |p: &mut Painter, x: f32, glyph: char, size: f32, c: Rgba, does: NotifAction| {
            let b = RectF { x, y: mid, w: ICON_W, h: ICON_W };
            p.icon(glyph, b, size, c);
            hits.push(HitRegion { rect: b, action: Action::Notif(does), drag: false });
        };
        button(p, r.x - 4.0, GLYPH_BACK, 12.0, theme.text, NotifAction::Back);
        let mut x = r.x + r.w + 4.0;
        let copied = self.just_copied(Copied::Text, tick);
        let mut from_right = vec![
            (GLYPH_BIN, 12.5, theme.subtext, NotifAction::DismissShown),
            (GLYPH_MUTE, 12.5, if quiet { theme.accent } else { theme.subtext }, NotifAction::MuteShown),
            (if copied { GLYPH_DONE } else { GLYPH_COPY }, 12.5, if copied { theme.accent } else { theme.subtext }, NotifAction::CopyText),
        ];
        if more {
            from_right.push((GLYPH_DOWN, 11.0, theme.subtext, NotifAction::Step(1)));
            from_right.push((GLYPH_UP, 11.0, theme.subtext, NotifAction::Step(-1)));
        }
        for (glyph, size, c, does) in from_right {
            x -= ICON_W;
            button(p, x, glyph, size, c, does);
        }

        let face = RectF { x: r.x + ICON_W + 2.0, y: r.y + (r.h - FACE) / 2.0, w: FACE, h: FACE };
        let app = crate::ui::app_icons::get(&self.sender.0);
        match (&self.face, app) {
            (Some(who), app) => {
                p.image(who, face, FACE / 2.0);
                if let Some(app) = app {
                    p.scaled_image(&app, RectF { x: face.x + FACE - 12.0, y: face.y + FACE - 12.0, w: 15.0, h: 15.0 });
                }
            }
            (None, Some(app)) => p.scaled_image(&app, face.inset(2.0)),
            (None, None) => p.icon(GLYPH_NOTE, face, 16.0, theme.subtext),
        }
        let tx = face.x + FACE + 10.0;
        let tw = (x - 8.0 - tx).max(0.0);
        let title = TextStyle { size: 13.5, weight: 700, color: theme.text, ..TextStyle::default() };
        let name = headline(&self.sender.1, &self.app);
        let cut = p.text_width(name, &title) > tw;
        p.text(name, RectF { x: tx, y: r.y, w: tw, h: 19.0 }, &title);
        self.cut = cut;
        let at = self.said.iter().rev().find(|s| s.id.is_some()).map_or(now_ms, |s| s.at_ms);
        let (sub, c) = match self.going {
            Going::Failed => (trf("{} didn't respond", &[&self.app]), DANGER),
            _ => (format!("{}  ·  {}", self.app, relative_time(now_ms, at)), theme.subtext),
        };
        p.text(&sub, RectF { x: tx, y: r.y + 19.0, w: tw, h: 16.0 }, &TextStyle { size: 11.5, color: c, ..TextStyle::default() });
    }

    /// The line to answer in, its lower edge at `bottom`; returns its upper.
    fn draw_reply(&mut self, p: &mut Painter, r: RectF, bottom: f32, hits: &mut Vec<HitRegion>) -> f32 {
        let theme = p.theme.clone();
        let faint = |a| Rgba(theme.text.0, theme.text.1, theme.text.2, a);
        let least = LINE_H + 2.0 * FIELD_PAD;
        let w = r.w - least - 8.0;
        let inner_w = w - 28.0;
        let st = TextStyle { size: TEXT, color: theme.text, ..TextStyle::default() };
        // An empty last line has no height of its own.
        let measured = if self.reply.text().ends_with('\n') { format!("{} ", self.reply.text()) } else { self.reply.text().to_string() };
        let lines = p.lines(&measured, inner_w, &st).map_or(LINE_H, |l| Painter::lines_height(&l));
        let h = lines.clamp(LINE_H, LINE_H * LINES_MOST) + 2.0 * FIELD_PAD;
        let field = RectF { x: r.x, y: bottom - h, w, h };
        p.round_rect(field, least / 2.0, faint(0x14));
        let line = if self.reply.keys.active() { Rgba(theme.accent.0, theme.accent.1, theme.accent.2, 0x90) } else { faint(0x1C) };
        p.round_rect_stroke(field, least / 2.0, p.hairline(), line);
        let theirs = self.toast.as_ref().and_then(|t| t.field.as_ref()).map(|f| f.hint.as_str()).filter(|h| !h.trim().is_empty());
        let inner = RectF { x: field.x + 14.0, y: field.y + FIELD_PAD, w: inner_w, h: h - 2.0 * FIELD_PAD };
        // The hint stays while nothing is written: the line has the keyboard
        // from the start, and would only show a caret.
        if self.reply.text().is_empty() && self.reply.keys.active() {
            p.text(theirs.unwrap_or(tr("Write a reply")), RectF { x: inner.x + 4.0, w: inner.w - 4.0, ..inner }, &TextStyle { color: theme.subtext, ..st });
        }
        self.reply.draw(p, inner, theirs.unwrap_or(tr("Write a reply")), TEXT);

        let ready = !self.reply.text().trim().is_empty() && self.going != Going::Sending;
        let send = RectF { x: r.x + r.w - least, y: bottom - least, w: least, h: least };
        let (back, ink) = if ready { (theme.accent, Rgba(0x10, 0x10, 0x12, 0xFF)) } else { (faint(0x14), theme.subtext) };
        p.round_rect(send, least / 2.0, back);
        p.icon(GLYPH_SEND, send, 13.0, ink);
        hits.push(HitRegion { rect: send, action: Action::Notif(NotifAction::Send), drag: false });
        field.y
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
        let title = Said { id: self.newest(), text: self.sender.1.clone(), at_ms: now_ms };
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
                (s, l, wide + 2.0 * px, h + 2.0 * py)
            })
            .collect();
        let shot = self.picture.as_ref().map(|b| {
            let s = unsafe { b.GetSize() };
            let k = (PICTURE_H / s.height.max(1.0)).min(view.w * BUBBLE_SHARE / s.width.max(1.0)).min(1.0);
            (b, s.width * k, s.height * k)
        });
        let total = laid.iter().map(|l| l.3 + GAP).sum::<f32>() + shot.as_ref().map_or(0.0, |s| s.2 + GAP);
        let end = (total - view.h).max(0.0);
        let newest = total - laid.last().map_or(0.0, |l| l.3 + GAP);
        self.scroll = if std::mem::take(&mut self.to_end) { if laid.len() == 1 || !talk { 0.0 } else { end.min(newest.max(0.0)) } } else { self.scroll.clamp(0.0, end) };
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
            let b = RectF { x: if ours { view.x + view.w - w } else { view.x }, y, w, h };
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
            p.draw_lines(&l, b.x + px, b.y + py, theme.text);
            y += h + GAP;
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
    fn a_failed_button_brings_back_no_answer_sent_before() {
        let mut d = Detail::new(&[&n(1, "Lunch?", 10)]).unwrap();
        d.said_ours("Yes", 20);
        d.told(true);
        d.told(false);
        assert_eq!((d.said.len(), d.reply.text()), (2, ""));
    }
}
