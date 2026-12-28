//! What fills the island for once instead of a tab: a short tour on the very
//! first start, and what is new after an update. Both can be had again from
//! Settings.
//!
//! It is a panel like any other, put behind the tabs only while it is there.

use std::cell::RefCell;

use crate::config::{Config, Rgba};
use crate::events::{AppEvent, EventSender};
use crate::i18n::{tr, trf};
use crate::layout::RectF;
use crate::panels::{Ctx, Panel, PanelId};
use crate::ui::glide::ticks_ms;
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};
use crate::update::offer::{Version, version_of};
use crate::window::tray::TrayCommand;

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Tour,
    /// What came after this version.
    News(Version),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuideAction {
    Go(usize),
    Close,
    Settings,
}

/// What the picture beside a page shows.
#[derive(Clone, Copy)]
enum Scene {
    Island,
    Tabs,
    Search,
    Reminder,
    Message,
    Looks,
}

/// One thing said, with a picture of it.
struct Page {
    scene: Scene,
    title: &'static str,
    text: String,
}

/// Newest first; a small fix has no line here. Raise nothing else: who updates
/// sees what came after the version they had.
const NEWS: &[(&str, char, &str, &str)] = &[
    ("1.4.10", '\u{E701}', k!("Wi-Fi without Windows' panel"), k!("Type a network's password right on the island")),
    ("1.4.8", '\u{E897}', k!("A short tour"), k!("Shows what Skerrin can do. It is in Settings, Data & about")),
    ("1.4.6", '\u{E787}', k!("Reminders that wait"), k!("Put one off for 10 minutes or an hour, or let it repeat")),
    ("1.4.6", '\u{E8D6}', k!("Music you can see"), k!("The bars follow the real sound of your player")),
    ("1.4.6", '\u{E721}', k!("A new search"), k!("The best match is large, with what you can do with it")),
    ("1.4.6", '\u{E717}', k!("Who called"), k!("WhatsApp calls nobody answered are in Notifications")),
    ("1.4.4", '\u{E9CE}', k!("Questions with buttons"), k!("Answer what an app asks right on the island")),
];
/// So many fit, in two columns.
const NEWS_MOST: usize = 6;

/// Whether there is anything to say to who had `from`.
pub fn has_news(from: Version) -> bool {
    NEWS.iter().any(|n| is_new(n.0, from))
}

fn is_new(version: &str, from: Version) -> bool {
    version_of(version).is_some_and(|v| v > from)
}

thread_local! {
    /// The app, for the Settings window.
    static TO_APP: RefCell<Option<EventSender>> = const { RefCell::new(None) };
}

pub fn set_app(tx: &EventSender) {
    TO_APP.set(Some(tx.clone()));
}

/// From the Settings window: the island shows it.
pub fn ask(kind: Kind) {
    TO_APP.with_borrow(|t| {
        if let Some(tx) = t {
            tx.send(AppEvent::Guide(kind));
        }
    });
}

fn tour(cfg: &Config) -> Vec<Page> {
    let page = |scene, title, text: String| Page { scene, title, text };
    let key = match Some(cfg.search.key).filter(|k| !k.is("off")) {
        Some(k) => trf("{} opens the search: apps, Windows settings, files and sums.", &[&k]),
        None => tr("The Search tab finds apps, Windows settings, files and sums.").into(),
    };
    vec![
        page(Scene::Island, k!("Welcome to Skerrin"), tr("This is your island. Point at the top of the screen to open it. Move away, and it folds up again.").into()),
        page(Scene::Tabs, k!("A tab for everything"), tr("Point at a sign in the row at the top to open its tab. Settings has a switch for each, so you keep only those you want.").into()),
        page(Scene::Search, k!("Find anything"), key),
        page(Scene::Reminder, k!("It reminds you"), tr("Write what and when in the Calendar tab, such as “Meeting 15:30”, and the island tells you then.").into()),
        page(Scene::Message, k!("Messages and music"), tr("New messages show here. Point at one to read and answer it. While music plays, its bars dance on the island.").into()),
        page(Scene::Looks, k!("Make it yours"), tr("Colours, sizes, shortcuts, and a glass dock in the place of the taskbar: all in Settings.").into()),
    ]
}

pub struct GuidePanel {
    kind: Kind,
    pages: Vec<Page>,
    at: usize,
    /// When the page came, and from which side.
    came: (u64, f32),
    wheel: i32,
}

/// How long a page takes to come in, and from how far.
const IN_MS: u64 = 300;
const IN_DIP: f32 = 26.0;
const SIDE: f32 = 26.0;
const BUTTON_H: f32 = 30.0;

/// How far something `age_ms` old has come, slowing down (0 to 1).
fn eased(age_ms: u64) -> f32 {
    1.0 - (1.0 - (age_ms as f32 / IN_MS as f32).min(1.0)).powi(3)
}

fn ink(c: Rgba) -> Rgba {
    let light = 0.299 * f32::from(c.0) + 0.587 * f32::from(c.1) + 0.114 * f32::from(c.2);
    if light > 140.0 { Rgba(0x10, 0x10, 0x12, 0xFF) } else { Rgba(0xFF, 0xFF, 0xFF, 0xFF) }
}

fn faint(c: Rgba, a: u8) -> Rgba {
    Rgba(c.0, c.1, c.2, a)
}

/// The island's glass, small.
fn glass(p: &mut Painter, r: RectF, round: f32) {
    p.round_rect(r, round, Rgba(0x16, 0x17, 0x1B, 0xF2));
    p.round_rect_stroke(r, round, p.hairline(), Rgba(0xFF, 0xFF, 0xFF, 0x30));
}

/// A line of words, as they look from afar.
fn line(p: &mut Painter, x: f32, y: f32, w: f32, bright: bool) {
    p.round_rect(RectF { x, y, w, h: 5.0 }, 2.5, Rgba(0xFF, 0xFF, 0xFF, if bright { 0xD0 } else { 0x58 }));
}

fn draw_scene(p: &mut Painter, r: RectF, scene: Scene) {
    let accent = p.theme.accent;
    let white = Rgba(0xFF, 0xFF, 0xFF, 0xE6);
    let (cx, w) = (r.x + r.w / 2.0, r.w - 28.0);
    let x = r.x + 14.0;
    let word = |size, color| TextStyle { size, weight: 600, color, align: Align::Center, ..TextStyle::default() };
    match scene {
        Scene::Island => {
            let pill = RectF { x: cx - 48.0, y: r.y + 12.0, w: 96.0, h: 24.0 };
            glass(p, pill, 12.0);
            p.text(&crate::taskbar::clock::time_of(10 * 60 + 30), pill, &word(11.0, white));
            // Pointed at, and what it opens into.
            let open = RectF { x, y: r.y + 62.0, w, h: r.h - 76.0 };
            glass(p, open, 14.0);
            for i in 0..5 {
                p.circle(cx + (i as f32 - 2.0) * 16.0, open.y + 13.0, 3.0, if i == 0 { accent } else { faint(white, 0x60) });
            }
            line(p, x + 14.0, open.y + 32.0, w * 0.5, true);
            line(p, x + 14.0, open.y + 43.0, w * 0.34, false);
            p.icon('\u{E8B0}', RectF { x: cx + 12.0, y: r.y + 26.0, w: 22.0, h: 24.0 }, 17.0, white);
        }
        Scene::Tabs => {
            let row = RectF { x, y: r.y + r.h / 2.0 - 21.0, w, h: 42.0 };
            glass(p, row, 15.0);
            let all = [PanelId::Music, PanelId::Search, PanelId::Calendar, PanelId::Notes, PanelId::Notifications];
            let step = (w - 12.0) / all.len() as f32;
            for (i, id) in all.into_iter().enumerate() {
                let c = RectF { x: row.x + 6.0 + i as f32 * step, y: row.y + 6.0, w: step, h: 30.0 };
                if i == 2 {
                    p.round_rect(RectF { x: c.x + 1.0, w: c.w - 2.0, ..c }, 9.0, faint(white, 0x26));
                    p.round_rect(RectF { x: c.x + c.w / 2.0 - 5.0, y: c.y + 26.5, w: 10.0, h: 2.5 }, 1.2, accent);
                }
                p.icon(id.glyph(), c, 14.0, if i == 2 { white } else { faint(white, 0x90) });
            }
        }
        Scene::Search => {
            let bar = RectF { x, y: r.y + 18.0, w, h: 28.0 };
            glass(p, bar, 14.0);
            p.icon(PanelId::Search.glyph(), RectF { x: bar.x + 4.0, w: 26.0, ..bar }, 12.0, faint(white, 0xA0));
            line(p, bar.x + 32.0, bar.y + 11.5, 44.0, true);
            p.round_rect(RectF { x: bar.x + 80.0, y: bar.y + 7.0, w: 1.5, h: 14.0 }, 0.7, accent);
            let card = RectF { x, y: bar.y + 38.0, w: w * 0.44, h: r.h - 74.0 };
            glass(p, card, 12.0);
            p.round_rect(RectF { x: card.x + 9.0, y: card.y + 9.0, w: 22.0, h: 22.0 }, 7.0, accent);
            line(p, card.x + 9.0, card.y + 39.0, card.w - 30.0, true);
            p.round_rect(RectF { x: card.x + 9.0, y: card.y + card.h - 20.0, w: 32.0, h: 11.0 }, 5.5, accent);
            for i in 0..4 {
                let y = card.y + 9.0 + i as f32 * 18.0;
                p.round_rect(RectF { x: card.x + card.w + 12.0, y: y - 2.0, w: 9.0, h: 9.0 }, 3.0, faint(accent, 0x90));
                line(p, card.x + card.w + 27.0, y, w * 0.32 - (i % 2) as f32 * 12.0, false);
            }
        }
        Scene::Reminder => {
            let card = RectF { x, y: r.y + r.h / 2.0 - 40.0, w, h: 80.0 };
            glass(p, card, 18.0);
            let sign = RectF { x: card.x + 11.0, y: card.y + 11.0, w: 28.0, h: 28.0 };
            p.round_rect(sign, 8.0, faint(accent, 0x40));
            p.icon(PanelId::Calendar.glyph(), sign, 13.0, accent);
            line(p, sign.x + 38.0, sign.y + 6.0, w * 0.42, true);
            line(p, sign.x + 38.0, sign.y + 17.0, w * 0.27, false);
            let b = (w - 32.0) / 3.0;
            for i in 0..3 {
                let c = RectF { x: card.x + 11.0 + i as f32 * (b + 5.0), y: card.y + 51.0, w: b, h: 18.0 };
                p.round_rect(c, 9.0, if i == 0 { accent } else { faint(white, 0x2A) });
                if i == 0 {
                    p.icon('\u{E73E}', c, 9.0, ink(accent));
                } else {
                    p.text(["", "10", "60"][i], c, &word(9.5, white));
                }
            }
        }
        Scene::Message => {
            let card = RectF { x, y: r.y + 20.0, w, h: 50.0 };
            glass(p, card, 18.0);
            p.circle(card.x + 25.0, card.y + 25.0, 14.0, accent);
            p.icon('\u{E77B}', RectF { x: card.x + 11.0, y: card.y + 11.0, w: 28.0, h: 28.0 }, 13.0, ink(accent));
            line(p, card.x + 48.0, card.y + 16.0, w * 0.3, true);
            line(p, card.x + 48.0, card.y + 28.0, w * 0.5, false);
            let song = RectF { x: r.x + 34.0, y: card.y + 64.0, w: r.w - 68.0, h: 34.0 };
            glass(p, song, 17.0);
            p.round_rect(RectF { x: song.x + 8.0, y: song.y + 7.0, w: 20.0, h: 20.0 }, 6.0, faint(accent, 0xB0));
            line(p, song.x + 36.0, song.y + 14.5, song.w - 80.0, true);
            for (i, h) in [15.0, 9.0, 18.0, 6.0].into_iter().enumerate() {
                p.round_rect(RectF { x: song.x + song.w - 34.0 + i as f32 * 5.5, y: song.y + 17.0 - h / 2.0, w: 3.0, h }, 1.5, accent);
            }
        }
        Scene::Looks => {
            let all = [Rgba(0xFF, 0x5C, 0x7A, 0xFF), Rgba(0xFF, 0xB0, 0x4D, 0xFF), Rgba(0x5E, 0xD6, 0x8A, 0xFF), Rgba(0x4D, 0x9D, 0xFF, 0xFF), Rgba(0xA7, 0x7B, 0xFF, 0xFF)];
            for (i, c) in all.into_iter().enumerate() {
                let x = cx + (i as f32 - 2.0) * 31.0;
                p.circle(x, r.y + 46.0, 11.0, c);
                if i == 3 {
                    p.icon('\u{E73E}', RectF { x: x - 11.0, y: r.y + 35.0, w: 22.0, h: 22.0 }, 11.0, ink(c));
                }
            }
            // The dock below them.
            let dock = RectF { x, y: r.y + r.h - 56.0, w, h: 34.0 };
            glass(p, dock, 13.0);
            let step = (w - 16.0) / 6.0;
            for i in 0..6 {
                let c = RectF { x: dock.x + 8.0 + i as f32 * step + (step - 17.0) / 2.0, y: dock.y + 8.5, w: 17.0, h: 17.0 };
                p.round_rect(c, 5.5, if i == 0 { accent } else { faint(white, 0x50) });
            }
        }
    }
}

impl GuidePanel {
    pub fn new(kind: Kind, cfg: &Config) -> GuidePanel {
        let pages = if kind == Kind::Tour { tour(cfg) } else { Vec::new() };
        GuidePanel { kind, pages, at: 0, came: (ticks_ms(), 0.0), wheel: 0 }
    }

    fn go(&mut self, to: usize) -> bool {
        if to == self.at || to >= self.pages.len() {
            return false;
        }
        self.came = (ticks_ms(), if to > self.at { 1.0 } else { -1.0 });
        self.at = to;
        true
    }

    fn moving(&self) -> bool {
        crate::ui::hover::animations_on() && ticks_ms().saturating_sub(self.came.0) < IN_MS
    }

    /// A button as wide as its word, its right edge at `right`; its left edge.
    fn button(p: &mut Painter, right: f32, y: f32, word: &str, accent: bool, does: GuideAction, hits: &mut Vec<HitRegion>) -> f32 {
        let theme = p.theme.clone();
        let (back, color) = if accent { (theme.accent, ink(theme.accent)) } else { (faint(theme.text, 0x1A), theme.text) };
        let st = TextStyle { size: 12.5, weight: 700, color, align: Align::Center, ..TextStyle::default() };
        let w = p.text_width(word, &st).ceil() + 32.0;
        let b = RectF { x: right - w, y, w, h: BUTTON_H };
        p.round_rect(b, BUTTON_H / 2.0, back);
        p.text(word, b, &st);
        hits.push(HitRegion { rect: b, action: Action::Guide(does), drag: false });
        b.x
    }

    fn draw_tour(&self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let Some(page) = self.pages.get(self.at) else { return };
        let part = if self.moving() { eased(ticks_ms().saturating_sub(self.came.0)) } else { 1.0 };
        let dx = IN_DIP * self.came.1 * (1.0 - part);
        let foot = r.y + r.h - BUTTON_H;
        let side = (r.w * 0.38).min(204.0).round();
        let tall = (foot - r.y - 16.0).clamp(60.0, 154.0);
        let field = RectF { x: r.x, y: r.y + ((foot - 16.0 - r.y - tall) / 2.0).max(0.0), w: side, h: tall };
        p.round_rect(field, 22.0, faint(theme.accent, 0x1E));
        p.round_rect_stroke(field, 22.0, p.hairline(), faint(theme.accent, 0x46));
        let fading = part < 1.0;
        if fading {
            p.push_layer_opacity(RectF { h: foot - r.y, ..r }, part);
        }
        draw_scene(p, field, page.scene);
        let x = field.x + side + 24.0 + dx;
        let w = (r.x + r.w - field.x - side - 24.0).max(0.0);
        let title = TextStyle { size: 20.0, weight: 700, color: theme.text, ..TextStyle::default() };
        let text = TextStyle { size: 13.5, color: theme.subtext, ellipsis: false, ..TextStyle::default() };
        let lines = p.fitted(&page.text, w, field.h - 34.0, &text);
        let h = 32.0 + lines.as_ref().map_or(0.0, |l| Painter::lines_height(l).ceil());
        let top = field.y + ((field.h - h) / 2.0).max(0.0).round();
        p.text(tr(page.title), RectF { x, y: top, w, h: 26.0 }, &title);
        if let Some(l) = lines {
            p.draw_lines(&l, x, top + 32.0, theme.subtext);
        }
        if fading {
            p.pop_layer();
        }
        // Where one is, and a way to any page.
        for i in 0..self.pages.len() {
            let here = i == self.at;
            let c = RectF { x: r.x + i as f32 * 16.0, y: foot + BUTTON_H / 2.0 - 8.0, w: 16.0, h: 16.0 };
            p.circle(c.x + 5.0, c.y + 8.0, if here { 4.0 } else { 3.0 }, if here { theme.accent } else { faint(theme.text, 0x40) });
            hits.push(HitRegion { rect: c, action: Action::Guide(GuideAction::Go(i)), drag: false });
        }
        let right = r.x + r.w;
        if self.at + 1 == self.pages.len() {
            let x = Self::button(p, right, foot, tr("Done"), true, GuideAction::Close, hits);
            Self::button(p, x - 8.0, foot, tr("Open Settings"), false, GuideAction::Settings, hits);
        } else {
            let x = Self::button(p, right, foot, tr("Next"), true, GuideAction::Go(self.at + 1), hits);
            Self::button(p, x - 8.0, foot, tr("Skip"), false, GuideAction::Close, hits);
        }
    }

    fn draw_news(&self, p: &mut Painter, r: RectF, from: Version, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let title = TextStyle { size: 17.0, weight: 700, color: theme.text, ..TextStyle::default() };
        p.text(tr("What's new"), RectF { h: BUTTON_H, ..r }, &title);
        let tw = p.text_width(tr("What's new"), &title).ceil();
        let small = TextStyle { size: 12.0, color: theme.subtext, ..TextStyle::default() };
        p.text(concat!("Skerrin ", env!("CARGO_PKG_VERSION")), RectF { x: r.x + tw + 12.0, y: r.y + 1.0, w: 160.0, h: BUTTON_H }, &small);
        Self::button(p, r.x + r.w, r.y, tr("Done"), true, GuideAction::Close, hits);
        let list = RectF { y: r.y + BUTTON_H + 10.0, h: r.h - BUTTON_H - 10.0, ..r };
        let rows = NEWS.len().min(NEWS_MOST).div_ceil(2);
        let gap = 8.0;
        let (w, h) = ((list.w - gap) / 2.0, (list.h - gap * (rows - 1) as f32) / rows as f32);
        for (i, (version, glyph, title, text)) in NEWS.iter().take(NEWS_MOST).enumerate() {
            let c = RectF { x: list.x + (i % 2) as f32 * (w + gap), y: list.y + (i / 2) as f32 * (h + gap), w, h };
            let new = is_new(version, from);
            p.round_rect(c, 13.0, if new { faint(theme.accent, 0x20) } else { faint(theme.text, 0x0E) });
            p.icon(*glyph, RectF { w: 42.0, ..c }, 17.0, if new { theme.accent } else { theme.subtext });
            let (x, tw) = (c.x + 42.0, c.w - 52.0);
            let head = TextStyle { size: 12.5, weight: 700, color: theme.text, ..TextStyle::default() };
            let lines = p.fitted(tr(text), tw, c.h - 20.0, &TextStyle { size: 11.5, ..small });
            let below = lines.as_ref().map_or(0.0, |l| Painter::lines_height(l).ceil());
            let top = c.y + ((c.h - 18.0 - below) / 2.0).max(0.0).round();
            p.text(tr(title), RectF { x, y: top, w: tw, h: 18.0 }, &head);
            if let Some(l) = lines {
                p.draw_lines(&l, x, top + 18.0, theme.subtext);
            }
        }
    }
}

impl Panel for GuidePanel {
    fn id(&self) -> PanelId {
        PanelId::Guide
    }

    fn on_open(&mut self, _ctx: &mut Ctx) {}

    fn on_close(&mut self, _ctx: &mut Ctx) {}

    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        let r = RectF { x: area.x + SIDE, y: area.y + 20.0, w: area.w - 2.0 * SIDE, h: area.h - 38.0 };
        match self.kind {
            Kind::Tour => self.draw_tour(p, r, hits),
            Kind::News(from) => self.draw_news(p, r, from, hits),
        }
    }

    fn on_action(&mut self, a: &Action, ctx: &mut Ctx) -> bool {
        let Action::Guide(a) = a else { return false };
        match a {
            GuideAction::Go(i) => return self.go(*i),
            GuideAction::Close => ctx.tx.send(AppEvent::CloseIsland),
            GuideAction::Settings => {
                ctx.tx.send(AppEvent::Run(TrayCommand::OpenSettings));
                ctx.tx.send(AppEvent::CloseIsland);
            }
        }
        false
    }

    fn on_event(&mut self, _e: &AppEvent, _ctx: &mut Ctx) -> bool {
        false
    }

    /// A notch, a page.
    fn on_wheel(&mut self, delta: i32) -> bool {
        self.wheel += delta;
        let notches = self.wheel / 120;
        self.wheel -= notches * 120;
        notches != 0 && self.go(self.at.saturating_add_signed(-notches as isize))
    }

    fn tick_ms(&self) -> Option<u32> {
        // A moment longer, to be drawn at rest.
        let age = ticks_ms().saturating_sub(self.came.0);
        (self.kind == Kind::Tour && crate::ui::hover::animations_on() && age < IN_MS + 60).then_some(8)
    }

    /// The tour opened by itself: it stays until it is told to go.
    fn holds_open(&self) -> bool {
        self.kind == Kind::Tour
    }

    fn full_island(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::painter::shot;

    fn drawn(g: &mut GuidePanel, name: &str) -> Vec<GuideAction> {
        let mut hits = Vec::new();
        let w = std::env::var("NP_WIDTH").ok().and_then(|w| w.parse().ok()).unwrap_or(560);
        shot::take(name, w, 260, |p| g.draw(p, RectF { x: 0.0, y: 0.0, w: w as f32, h: 260.0 }, &mut hits));
        assert!(hits.iter().all(|h| h.rect.x >= 0.0 && h.rect.x + h.rect.w <= w as f32 && h.rect.y + h.rect.h <= 260.0));
        hits.into_iter().filter_map(|h| if let Action::Guide(a) = h.action { Some(a) } else { None }).collect()
    }

    #[test]
    fn every_page_can_be_left_and_the_last_leads_to_settings() {
        let mut g = GuidePanel::new(Kind::Tour, &Config::default());
        let last = g.pages.len() - 1;
        for i in 0..=last {
            // As it looks once it has come in.
            g.came = (0, 0.0);
            let does = drawn(&mut g, &format!("guide-tour-{i}"));
            assert!(does.contains(&GuideAction::Close), "page {i}");
            assert_eq!(does.contains(&GuideAction::Settings), i == last);
            assert_eq!(g.go(i + 1), i < last);
        }
        assert!(g.on_wheel(120) && g.at == last - 1);
        assert!(!g.on_wheel(-60), "half a notch isn't a page yet");
        assert!(g.on_wheel(-60) && !g.on_wheel(-120), "and there is an end");
    }

    #[test]
    fn the_tour_stays_open_and_the_news_dont() {
        let cfg = Config::default();
        assert!(GuidePanel::new(Kind::Tour, &cfg).holds_open());
        assert!(!GuidePanel::new(Kind::News([1, 4, 6]), &cfg).holds_open());
    }

    #[test]
    fn who_updates_is_told_what_came_after_their_version() {
        assert!(has_news([1, 4, 3]) && !has_news([99, 0, 0]));
        assert!(is_new("1.4.10", [1, 4, 9]) && !is_new("1.4.6", [1, 4, 6]));
        assert_eq!(drawn(&mut GuidePanel::new(Kind::News([1, 4, 4]), &Config::default()), "guide-news"), [GuideAction::Close]);
        // Newest first, and none from the future but the one being made.
        let all: Vec<Version> = NEWS.iter().map(|n| version_of(n.0).unwrap()).collect();
        assert!(all.windows(2).all(|w| w[0] >= w[1]));
    }

    /// Every page in the languages with the longest words.
    #[test]
    #[ignore = "pictures to look at; changes the language for all tests"]
    fn picture_guide_in_other_languages() {
        for l in ["de", "ru", "fr"] {
            crate::i18n::apply(l);
            let mut g = GuidePanel::new(Kind::Tour, &Config::default());
            for i in [1, 4, 5] {
                (g.at, g.came) = (i, (0, 0.0));
                drawn(&mut g, &format!("guide-{l}-{i}"));
            }
            drawn(&mut GuidePanel::new(Kind::News([1, 4, 5]), &Config::default()), &format!("guide-{l}-news"));
        }
    }

    #[test]
    fn the_tour_names_the_key_in_use() {
        let mut cfg = Config::default();
        assert!(tour(&cfg)[2].text.contains('+'), "{}", tour(&cfg)[2].text);
        cfg.search.key = crate::window::hotkeys::Hotkey::parse("off").unwrap();
        assert!(tour(&cfg)[2].text.starts_with("The Search tab"));
    }
}
