//! The Search tab: a field, and what it finds below.

use std::collections::{HashMap, HashSet};

use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::UI::Input::KeyboardAndMouse::{VIRTUAL_KEY, VK_DELETE, VK_DOWN, VK_END, VK_HOME, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RIGHT, VK_UP};
use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};

use super::habits::Habits;
use super::index::Files;
use super::matching::marks;
use super::recent::Recent;
use super::shell::{Shell, show_in_folder};
use super::{AppItem, Found, News, Target, rank};
use crate::clipboard::panel::now_unix_ms;
use crate::clipboard::watch::{Payload, write};
use crate::config::{Rgba, data_dir};
use crate::controls::system;
use crate::events::{AppEvent, EventSender};
use crate::i18n::tr;
use crate::layout::RectF;
use crate::log;
use crate::net::url_encode;
use crate::panels::{Ctx, Panel, PanelId};
use crate::render::image::upload_pbgra;
use crate::taskbar::appmenu::{AppMenu, Line as Does};
use crate::taskbar::pins;
use crate::ui::field::Field;
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};

const FIELD_H: f32 = 34.0;
const FIELD_GAP: f32 = 8.0;
const ROW_H: f32 = 28.0;
const HEAD_H: f32 = 20.0;
/// The best match's card: its share of the tab, and what is in it.
const CARD_SHARE: f32 = 0.37;
const CARD_MOST: f32 = 210.0;
const CARD_GAP: f32 = 12.0;
const CARD_PAD: f32 = 11.0;
const CARD_ICON: f32 = 38.0;
const CARD_BUTTON: f32 = 26.0;
/// What was opened before, in two columns.
const RECENT_HEAD: f32 = 22.0;
/// The shortest a recent row gets; rows grow from it to fill the list.
const RECENT_ROW: f32 = 26.0;
const COLUMNS: usize = 2;
const COLUMN_GAP: f32 = 12.0;
const FORGET_W: f32 = 24.0;
const ICON: f32 = 18.0;
/// Icons are kept at this size (px) and drawn smaller.
const ICON_PX: i32 = 64;
const MOST_ICONS: usize = 300;
/// A folder's part of a file's row.
const DETAIL_SHARE: f32 = 0.42;
const SHOW_W: f32 = 26.0;
const WEB: &str = "https://www.google.com/search?q=";

const GLYPH_SEARCH: char = '\u{E721}';
const GLYPH_APP: char = '\u{ECAA}';
const GLYPH_SETTINGS: char = '\u{E713}';
const GLYPH_FILE: char = '\u{E8A5}';
const GLYPH_WEB: char = '\u{E774}';
const GLYPH_FORGET: char = '\u{E711}';
const GLYPH_FOLDER: char = '\u{E838}';
const GLYPH_SUM: char = '\u{E8EF}';

#[derive(Clone, Debug, PartialEq)]
pub enum SearchAction {
    /// Type here.
    Focus,
    Open(usize),
    /// Open the folder a file is in.
    Show(usize),
    /// Take one, or all, off what was opened before.
    Forget(usize),
    ForgetAll,
    /// A line of the open right-click menu; None closes it.
    Menu(Option<usize>),
    /// The same line, as a button on the best match's card.
    Card(usize),
}

/// A line of the list beside the card.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Line {
    Head(&'static str),
    Row(usize),
}

impl Line {
    fn height(self) -> f32 {
        match self {
            Line::Head(_) => HEAD_H,
            Line::Row(_) => ROW_H,
        }
    }
}

/// Whether the first result gets the card: not the web, which is only there for
/// want of others.
fn has_card(found: &[Found]) -> bool {
    found.first().is_some_and(|f| !matches!(f.target, Target::Web(_)))
}

/// The list beside the card, each line with where it begins: a heading over
/// each kind.
fn lines_of(found: &[Found]) -> Vec<(Line, f32)> {
    let title = |t: &Target| match t {
        Target::App(_) => k!("Apps"),
        Target::Page(_) => k!("Settings"),
        Target::File(_) => k!("Files"),
        Target::Web(_) | Target::Answer(_) => k!("Web"),
    };
    let from = usize::from(has_card(found));
    let (mut out, mut y, mut last) = (Vec::new(), 0.0, "");
    let mut put = |l: Line| {
        out.push((l, y));
        y += l.height();
    };
    for (i, f) in found.iter().enumerate().skip(from) {
        let head = title(&f.target);
        // The web alone needs no heading.
        if head != last && from > 0 {
            put(Line::Head(head));
        }
        last = head;
        put(Line::Row(i));
    }
    out
}

#[derive(Default)]
pub struct SearchPanel {
    field: Field,
    apps: Vec<AppItem>,
    /// The files for what is typed (or was, until new ones come).
    files: Vec<String>,
    /// Windows' search can't be asked.
    no_files: bool,
    asked: u64,
    found: Vec<Found>,
    /// What was opened before; it stands in `found` while nothing is typed.
    recent: Recent,
    /// What is opened mostly, and after typing what.
    habits: Habits,
    selected: usize,
    /// The web row was gone to on purpose: Enter may send the words there.
    web_meant: bool,
    /// The selected result couldn't be opened.
    failed: bool,
    /// How far the list is scrolled (DIP), the room it has, and the row that
    /// was selected when it was last drawn.
    scroll: f32,
    room: f32,
    seen: usize,
    rows: usize,
    icons: HashMap<String, ID2D1Bitmap1>,
    icons_asked: HashSet<String>,
    shell: Option<Shell>,
    index: Option<Files>,
    /// The right-click menu while it is open, where the pointer is, and the
    /// room of the tab.
    menu: Option<Box<AppMenu>>,
    /// What else can be done with the best match, once it is known.
    card: Option<Box<AppMenu>>,
    tx: Option<EventSender>,
    at: (f32, f32),
    area: RectF,
}

/// Black or white, whichever reads better on `c`.
fn on(c: Rgba) -> Rgba {
    let light = 0.299 * f32::from(c.0) + 0.587 * f32::from(c.1) + 0.114 * f32::from(c.2);
    if light > 140.0 { Rgba(0x10, 0x10, 0x12, 0xFF) } else { Rgba(0xFF, 0xFF, 0xFF, 0xFF) }
}

fn faint(c: Rgba, a: u8) -> Rgba {
    Rgba(c.0, c.1, c.2, a)
}

/// How many recent rows fit in `room`, and how tall each is so that
/// they fill it with no gap under the last one.
fn recent_fit(room: f32) -> (usize, f32) {
    let rows = ((room / RECENT_ROW).floor() as usize).max(1);
    (rows, room.max(RECENT_ROW) / rows as f32)
}

/// A notch of the wheel: two rows.
const WHEEL_STEP: f32 = ROW_H * 2.0;

/// The scroll (DIP) that shows result `selected` whole among `room`, moving the
/// list no further than it must. The first of a kind shows its heading too.
fn scroll_to_show(lines: &[(Line, f32)], scroll: f32, selected: usize, room: f32) -> f32 {
    let Some(i) = lines.iter().position(|(l, _)| *l == Line::Row(selected)) else { return 0.0 };
    let bottom = lines[i].1 + ROW_H;
    let top = i.checked_sub(1).map(|b| lines[b]).filter(|(l, _)| matches!(l, Line::Head(_))).map_or(lines[i].1, |(_, y)| y);
    if top < scroll {
        top
    } else if bottom > scroll + room {
        bottom - room
    } else {
        scroll
    }
}

/// The results that show whole at `scroll`, as first and last.
fn whole_rows(lines: &[(Line, f32)], scroll: f32, room: f32) -> Option<(usize, usize)> {
    let whole = |(l, y): &(Line, f32)| match l {
        Line::Row(i) if *y >= scroll - 0.05 && y + ROW_H <= scroll + room + 0.05 => Some(*i),
        _ => None,
    };
    Some((lines.iter().find_map(whole)?, lines.iter().rev().find_map(whole)?))
}

/// Where an arrow or page key moves the selection.
fn moved(selected: usize, key: VIRTUAL_KEY, rows: usize, count: usize) -> Option<usize> {
    let last = count.checked_sub(1)?;
    Some(match key {
        VK_DOWN => (selected + 1).min(last),
        VK_UP => selected.saturating_sub(1),
        VK_NEXT => (selected + rows.max(1)).min(last),
        VK_PRIOR => selected.saturating_sub(rows.max(1)),
        _ => return None,
    })
}

/// The same among columns of `rows`, with the keys for left and right.
fn moved_across(selected: usize, key: VIRTUAL_KEY, rows: usize, count: usize) -> Option<usize> {
    match key {
        VK_RIGHT => Some(if selected + rows < count { selected + rows } else { selected }),
        VK_LEFT => Some(if selected >= rows { selected - rows } else { selected }),
        _ => moved(selected, key, rows, count),
    }
}

/// The same with a card at the left of the list: left goes to it, and right back
/// into the list.
fn moved_beside(selected: usize, key: VIRTUAL_KEY, rows: usize, count: usize, card: bool) -> Option<usize> {
    match key {
        VK_LEFT if card => Some(0),
        VK_RIGHT if card => Some(selected.max(1).min(count.checked_sub(1)?)),
        _ => moved(selected, key, rows, count),
    }
}

/// Whose icon a result shows; settings and the web have a glyph.
fn icon_of(t: &Target) -> Option<String> {
    match t {
        Target::App(id) => Some(format!("shell:AppsFolder\\{id}")),
        Target::File(path) => Some(path.clone()),
        Target::Page(_) | Target::Web(_) | Target::Answer(_) => None,
    }
}

fn glyph_of(t: &Target) -> char {
    match t {
        Target::App(_) => GLYPH_APP,
        Target::Page(_) => GLYPH_SETTINGS,
        Target::File(_) => GLYPH_FILE,
        Target::Web(_) => GLYPH_WEB,
        Target::Answer(_) => GLYPH_SUM,
    }
}

/// False when it couldn't be opened.
pub fn open(t: &Target) -> bool {
    unsafe {
        // What opens may come to the front.
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    match t {
        Target::App(id) => return pins::launch_app(id),
        Target::File(path) => return pins::launch(path),
        Target::Page(address) => system::open(address),
        Target::Web(words) => system::open(&format!("{WEB}{}", url_encode(words))),
        // Copied by `run`, which has the window the clipboard needs.
        Target::Answer(_) => return false,
    }
    true
}

/// False when the clipboard couldn't be had.
fn copy_answer(answer: &str, hwnd: windows::Win32::Foundation::HWND) -> bool {
    match write(hwnd, Payload::Text(answer)) {
        Ok(()) => true,
        Err(e) => {
            log::debug(&format!("copying the answer failed: {e}"));
            false
        }
    }
}

impl SearchPanel {
    pub fn new() -> Self {
        Self::default()
    }

    /// Line `i` of the right-click menu was clicked, or that button of the card.
    fn run_menu(&mut self, menu: Option<Box<AppMenu>>, i: usize, ctx: &Ctx) {
        let Some((menu, line)) = menu.and_then(|m| m.line(i).map(|l| (m, l))) else { return };
        if matches!(line, Does::Pin | Does::Unpin) {
            ctx.tx.send(AppEvent::TogglePin(menu.entry.clone()));
            return;
        }
        if let Some(f) = menu.found.as_ref().filter(|_| matches!(line, Does::Open | Does::Admin)) {
            self.recent.add(f);
            self.habits.add(&f.target, &self.field.text, now_unix_ms());
        }
        unsafe {
            // What opens may come to the front.
            let _ = AllowSetForegroundWindow(ASFW_ANY);
        }
        if menu.run(line, ctx.hwnd) {
            self.field.let_go();
            ctx.tx.send(AppEvent::CloseIsland);
        }
    }

    fn look(&mut self) {
        self.menu = None;
        self.asked += 1;
        if let Some(i) = &self.index {
            i.ask(self.asked, &self.field.text);
        }
        // Until the new files are there, the old ones that still fit stay.
        let text = self.field.text.clone();
        self.files.retain(|p| super::score(super::split_path(p).0, &text).is_some());
        self.selected = 0;
        self.web_meant = false;
        self.refresh();
    }

    fn refresh(&mut self) {
        self.failed = false;
        // The same result stays selected when better ones come in above it.
        let was = self.found.get(self.selected).filter(|_| self.selected > 0).cloned();
        self.found = if self.shows_recent() { self.recent.list().to_vec() } else { rank(&self.apps, &self.files, &self.field.text, &self.habits, now_unix_ms()) };
        self.selected = was.and_then(|w| self.found.iter().position(|f| *f == w)).unwrap_or(0);
        // Draw brings the selected one into view.
        self.seen = usize::MAX;
        self.want_icons();
        self.want_card();
    }

    /// Finds out what else can be done with the best match. For an app that takes
    /// looks at its files, so not here.
    fn want_card(&mut self) {
        let best = self.found.first().filter(|_| !self.shows_recent()).cloned();
        if best.is_some() && self.card.as_ref().is_some_and(|c| c.found == best) {
            return;
        }
        self.card = None;
        let Some(f) = best else { return };
        let of = move |f: &Found| AppMenu::of_found(f, None, (0.0, 0.0), RectF::default()).map(Box::new);
        match (&f.target, &self.tx) {
            (Target::App(_), Some(tx)) => {
                let tx = tx.clone();
                crate::net::spawn("search-card", move || {
                    if let Some(m) = of(&f) {
                        tx.send(AppEvent::Search(News::Best(m)));
                    }
                });
            }
            (Target::File(_), _) => self.card = of(&f),
            _ => {}
        }
    }

    /// Nothing is typed.
    fn shows_recent(&self) -> bool {
        self.field.text.trim().is_empty()
    }

    fn want_icons(&mut self) {
        let Some(shell) = &self.shell else { return };
        if self.icons.len() > MOST_ICONS {
            self.icons.clear();
            self.icons_asked.clear();
        }
        for of in self.found.iter().filter_map(|f| icon_of(&f.target)) {
            if self.icons_asked.insert(of.clone()) {
                shell.icon(&of, ICON_PX);
            }
        }
    }

    fn run(&mut self, i: usize, show: bool, ctx: &Ctx) {
        let Some(f) = self.found.get(i).cloned() else { return };
        let opened = match &f.target {
            Target::File(path) if show => {
                show_in_folder(path);
                true
            }
            Target::Answer(answer) => copy_answer(answer, ctx.hwnd),
            t => open(t),
        };
        self.selected = i;
        self.failed = !opened;
        if opened {
            self.recent.add(&f);
            self.habits.add(&f.target, &self.field.text, now_unix_ms());
            // The keyboard goes to what opens, not back to the window before.
            self.field.let_go();
            ctx.tx.send(AppEvent::CloseIsland);
        }
    }

    /// Enter: the selected result. The web row only when it was gone to: it
    /// may be there alone because the files haven't come yet, and a file's
    /// name is nobody else's business.
    fn enter(&mut self, show: bool, ctx: &Ctx) {
        if self.waits_for_word() {
            self.web_meant = true;
        } else {
            self.run(self.selected, show, ctx);
        }
    }

    /// The web row is selected only for want of others.
    fn waits_for_word(&self) -> bool {
        !self.web_meant && self.found.get(self.selected).is_some_and(|f| matches!(f.target, Target::Web(_)))
    }

    fn draw_row(&self, p: &mut Painter, r: RectF, i: usize, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let f = &self.found[i];
        let here = i == self.selected && !self.waits_for_word();
        if here {
            p.round_rect(r, 9.0, faint(theme.text, 0x1C));
        }
        let x = self.draw_icon(p, r, f);
        hits.push(HitRegion { rect: r, action: Action::Search(SearchAction::Open(i)), drag: false });
        let mut right = r.x + r.w - 10.0;
        if here && matches!(f.target, Target::File(_)) {
            let b = RectF { x: right - SHOW_W + 4.0, y: r.y, w: SHOW_W, h: r.h };
            p.icon(GLYPH_FOLDER, b, 13.0, theme.text);
            hits.push(HitRegion { rect: b, action: Action::Search(SearchAction::Show(i)), drag: false });
            right = b.x - 4.0;
        }
        let name_st = TextStyle { size: 13.0, weight: if here { 600 } else { 400 }, color: theme.text, ..TextStyle::default() };
        // What kind it is the heading says; a file also says where it is.
        let detail = match &f.target {
            _ if here && self.failed => tr("Couldn't be opened"),
            Target::File(_) => f.shown_detail(),
            _ => "",
        };
        let small = TextStyle { size: 11.5, color: theme.subtext, align: Align::Right, ..TextStyle::default() };
        let detail_w = if detail.is_empty() { 0.0 } else { (p.text_width(detail, &small).ceil() + 2.0).min((right - x) * DETAIL_SHARE) };
        // A short name leaves the folder more room.
        let name_w = (right - x - if detail_w > 0.0 { detail_w + 10.0 } else { 0.0 }).max(0.0);
        let web = matches!(f.target, Target::Web(_) | Target::Answer(_));
        let marked = if web || self.shows_recent() { Vec::new() } else { marks(f.shown_name(), &self.field.text) };
        p.text_marked(f.shown_name(), RectF { x, y: r.y, w: name_w, h: r.h }, &name_st, &marked);
        if detail_w > 0.0 {
            p.text(detail, RectF { x: right - detail_w, y: r.y, w: detail_w, h: r.h }, &small);
        }
    }

    /// The best match: large, with what can be done with it below.
    fn draw_card(&self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let Some(f) = self.found.first() else { return };
        let here = self.selected == 0;
        p.round_rect(r, 14.0, faint(theme.text, if here { 0x1C } else { 0x0E }));
        p.round_rect_stroke(r, 14.0, p.hairline(), faint(theme.text, 0x18));
        hits.push(HitRegion { rect: r, action: Action::Search(SearchAction::Open(0)), drag: false });
        let (x, w) = (r.x + CARD_PAD, r.w - 2.0 * CARD_PAD);
        let icon = RectF { x, y: r.y + CARD_PAD, w: CARD_ICON, h: CARD_ICON };
        match icon_of(&f.target).and_then(|of| self.icons.get(&of)) {
            Some(bmp) => p.scaled_image(bmp, icon),
            None => {
                p.round_rect(icon, 11.0, faint(theme.accent, 0x2A));
                p.icon(glyph_of(&f.target), icon, 19.0, theme.accent);
            }
        }
        let head = RectF { x: icon.x + icon.w + 10.0, w: (r.x + r.w - CARD_PAD - icon.x - icon.w - 10.0).max(0.0), ..icon };
        let small = TextStyle { size: 11.5, color: theme.subtext, ..TextStyle::default() };
        let kind = if matches!(f.target, Target::File(_)) { tr("File") } else { f.shown_detail() };
        let answer = matches!(f.target, Target::Answer(_));
        p.text(tr("Best match"), RectF { y: head.y + 3.0, h: 17.0, ..head }, &TextStyle { weight: 600, ..small });
        if !answer {
            p.text(kind, RectF { y: head.y + 20.0, h: 17.0, ..head }, &small);
        }
        let buttons = r.y + r.h - CARD_PAD - CARD_BUTTON;
        let top = icon.y + icon.h + 6.0;
        let name = TextStyle { size: if answer { 19.0 } else { 14.5 }, weight: 700, color: theme.text, ..TextStyle::default() };
        let where_is = match &f.target {
            _ if self.failed && here => tr("Couldn't be opened"),
            Target::File(_) => f.shown_detail(),
            _ => "",
        };
        let below = if where_is.is_empty() { 0.0 } else { 17.0 };
        // Two lines of a long name, where there is room for them.
        if let Some(l) = p.fitted(f.shown_name(), w, (buttons - top - below - 2.0).clamp(20.0, 42.0), &name) {
            p.draw_lines(&l, x, top, theme.text);
            if below > 0.0 {
                let y = top + Painter::lines_height(&l).ceil() + 1.0;
                p.text(where_is, RectF { x, y, w, h: below }, &small);
            }
        }
        // Opening it is what Enter does, so that is the button with a word.
        let word = if answer { tr("Copy") } else { tr("Open") };
        let st = TextStyle { size: 12.0, weight: 700, color: on(theme.accent), align: Align::Center, ..TextStyle::default() };
        let others: Vec<(usize, char)> = self.card.iter().flat_map(|c| c.others()).collect();
        let most = w - others.len() as f32 * (CARD_BUTTON + 6.0);
        let open = RectF { x, y: buttons, w: (p.text_width(word, &st).ceil() + 30.0).min(most), h: CARD_BUTTON };
        p.round_rect(open, CARD_BUTTON / 2.0, theme.accent);
        p.text(word, open, &st);
        let mut b = RectF { x: open.x + open.w + 6.0, w: CARD_BUTTON, ..open };
        for (i, glyph) in others {
            p.round_rect(b, CARD_BUTTON / 2.0, faint(theme.text, 0x1C));
            p.icon(glyph, b, 12.5, theme.text);
            hits.push(HitRegion { rect: b, action: Action::Search(SearchAction::Card(i)), drag: false });
            b.x += CARD_BUTTON + 6.0;
        }
    }

    fn draw_recent(&self, p: &mut Painter, list: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let head = RectF { x: list.x + 9.0, w: list.w - 18.0, h: RECENT_HEAD, ..list };
        let st = TextStyle { size: 11.5, weight: 600, color: theme.subtext, ..TextStyle::default() };
        p.text(tr("Recent"), head, &st);
        p.text(tr("Clear"), head, &TextStyle { align: Align::Right, ..st });
        let clear_w = p.text_width(tr("Clear"), &st).ceil() + 18.0;
        let clear = RectF { x: head.x + head.w - clear_w + 9.0, w: clear_w, ..head };
        hits.push(HitRegion { rect: clear, action: Action::Search(SearchAction::ForgetAll), drag: false });
        let w = (list.w - COLUMN_GAP * (COLUMNS - 1) as f32) / COLUMNS as f32;
        let (_, row_h) = recent_fit(list.h - RECENT_HEAD);
        for i in 0..self.found.len().min(self.rows * COLUMNS) {
            let (column, row) = (i / self.rows, i % self.rows);
            let r = RectF { x: list.x + column as f32 * (w + COLUMN_GAP), y: list.y + RECENT_HEAD + row as f32 * row_h, w, h: row_h };
            self.draw_recent_row(p, r, i, hits);
        }
    }

    fn draw_recent_row(&self, p: &mut Painter, r: RectF, i: usize, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let f = &self.found[i];
        let here = i == self.selected && !self.waits_for_word();
        if here {
            p.round_rect(r, 9.0, faint(theme.text, 0x1C));
        }
        let x = self.draw_icon(p, r, f);
        let forget = RectF { x: r.x + r.w - FORGET_W - 4.0, w: FORGET_W, ..r };
        p.icon(GLYPH_FORGET, forget, 9.0, theme.subtext);
        let st = TextStyle { size: 13.0, color: theme.text, ..TextStyle::default() };
        let name = if here && self.failed { tr("Couldn't be opened") } else { f.shown_name() };
        p.text(name, RectF { x, w: forget.x - x - 4.0, ..r }, &st);
        hits.push(HitRegion { rect: r, action: Action::Search(SearchAction::Open(i)), drag: false });
        hits.push(HitRegion { rect: forget, action: Action::Search(SearchAction::Forget(i)), drag: false });
    }

    /// Draws a row's icon; where its name starts.
    fn draw_icon(&self, p: &mut Painter, r: RectF, f: &Found) -> f32 {
        let icon = RectF { x: r.x + 9.0, y: r.y + (r.h - ICON) / 2.0, w: ICON, h: ICON };
        let color = p.theme.subtext;
        match icon_of(&f.target).and_then(|of| self.icons.get(&of)) {
            Some(bmp) => p.scaled_image(bmp, icon),
            None => p.icon(glyph_of(&f.target), icon, 14.0, color),
        }
        icon.x + ICON + 10.0
    }

    fn draw_page(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let bar = RectF { h: FIELD_H, ..area };
        p.round_rect(bar, FIELD_H / 2.0, faint(theme.text, if self.field.active() { 0x20 } else { 0x14 }));
        p.icon(GLYPH_SEARCH, RectF { x: bar.x + 8.0, w: 28.0, ..bar }, 14.0, theme.subtext);
        self.field.draw(p, RectF { x: bar.x + 40.0, w: bar.w - 56.0, ..bar }, tr("Search"), 14.0);
        hits.push(HitRegion { rect: bar, action: Action::Search(SearchAction::Focus), drag: false });
        let list = RectF { y: area.y + FIELD_H + FIELD_GAP, h: area.h - FIELD_H - FIELD_GAP, ..area };
        if self.shows_recent() && !self.found.is_empty() {
            self.rows = recent_fit(list.h - RECENT_HEAD).0;
            self.draw_recent(p, list, hits);
            return;
        }
        self.rows = ((list.h / ROW_H).floor() as usize).max(1);
        if self.found.is_empty() {
            self.draw_hint(p, list);
            return;
        }
        let list = if has_card(&self.found) {
            let card = RectF { w: (list.w * CARD_SHARE).min(CARD_MOST).round(), ..list };
            self.draw_card(p, card, hits);
            let x = card.x + card.w + CARD_GAP;
            RectF { x, w: list.x + list.w - x, ..list }
        } else {
            list
        };
        let lines = lines_of(&self.found);
        let content = lines.last().map_or(0.0, |(l, y)| y + l.height());
        self.room = list.h;
        if self.seen != self.selected {
            self.scroll = scroll_to_show(&lines, self.scroll, self.selected, list.h);
            self.seen = self.selected;
        }
        self.scroll = self.scroll.clamp(0.0, (content - list.h).max(0.0));
        crate::ui::scroll::report(list, self.scroll, content, false, WHEEL_STEP);
        // A row half scrolled out is drawn and clicked only where it shows.
        p.push_clip(list);
        let head = TextStyle { size: 11.0, weight: 600, color: theme.subtext, ..TextStyle::default() };
        for (l, y) in &lines {
            let at = RectF { y: list.y + y - self.scroll, h: l.height(), ..list };
            if at.y + at.h <= list.y || at.y >= list.y + list.h {
                continue;
            }
            let before = hits.len();
            match l {
                Line::Head(title) => p.text(tr(title), RectF { x: at.x + 9.0, w: at.w - 18.0, ..at }, &head),
                Line::Row(i) => self.draw_row(p, at, *i, hits),
            }
            for h in &mut hits[before..] {
                let (top, bottom) = (h.rect.y.max(list.y), (h.rect.y + h.rect.h).min(list.y + list.h));
                h.rect = RectF { y: top, h: (bottom - top).max(0.0), ..h.rect };
            }
        }
        p.pop_clip();
    }

    fn draw_hint(&self, p: &mut Painter, r: RectF) {
        let theme = p.theme.clone();
        let st = TextStyle { size: 12.5, color: theme.subtext, align: Align::Center, ..TextStyle::default() };
        let y = r.y + r.h / 2.0 - 22.0;
        p.text(tr("Apps, Windows settings and your files, by name"), RectF { y, h: 20.0, ..r }, &st);
        let keys = if self.no_files { tr("Windows' search isn't running, so files are left out") } else { tr("Enter opens  ·  Ctrl+Enter shows the folder  ·  Esc closes") };
        p.text(keys, RectF { y: y + 22.0, h: 20.0, ..r }, &TextStyle { size: 11.5, ..st });
    }
}

impl Panel for SearchPanel {
    fn id(&self) -> PanelId {
        PanelId::Search
    }

    fn on_open(&mut self, ctx: &mut Ctx) {
        self.tx = Some(ctx.tx.clone());
        let shell = self.shell.get_or_insert_with(|| Shell::start(ctx.tx.clone()));
        // Apps may have been installed since; the old list serves meanwhile.
        shell.apps();
        self.index.get_or_insert_with(|| {
            let tx = ctx.tx.clone();
            Files::start(move |n| tx.send(AppEvent::Search(n)))
        });
        // Start and the dock add to them too.
        self.recent = Recent::load(data_dir().join("search.json"));
        self.habits = Habits::load(data_dir().join("search-habits.json"));
        self.refresh();
    }

    fn on_close(&mut self, _ctx: &mut Ctx) {
        self.menu = None;
        self.card = None;
        self.field.release();
        self.field.text.clear();
        self.files.clear();
        self.found.clear();
        self.selected = 0;
        self.scroll = 0.0;
        self.seen = 0;
        // Answers still on their way are for a search that is over.
        self.asked += 1;
    }

    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        self.area = area;
        self.draw_page(p, area, hits);
        if let Some(m) = &mut self.menu {
            m.paint(p);
            // Nothing beneath it is pressed while it is open.
            hits.clear();
            hits.push(HitRegion { rect: area, action: Action::Search(SearchAction::Menu(None)), drag: false });
            hits.extend(m.rows().into_iter().enumerate().map(|(i, rect)| HitRegion { rect, action: Action::Search(SearchAction::Menu(Some(i))), drag: false }));
        }
    }

    fn on_point(&mut self, x: f32, y: f32) -> bool {
        self.at = (x, y);
        self.menu.as_mut().is_some_and(|m| m.point_at(m.hit(x, y).ok().flatten()))
    }

    fn on_right_click(&mut self, a: &Action, ctx: &mut Ctx) -> bool {
        let Action::Search(a) = a else { return false };
        let was = self.menu.take().is_some();
        if let SearchAction::Open(i) | SearchAction::Show(i) | SearchAction::Forget(i) = a
            && let Some(f) = self.found.get(*i)
        {
            let dock = &ctx.cfg.taskbar;
            let pins = dock.enabled.then(|| dock.pinned.as_deref().unwrap_or_default());
            self.menu = AppMenu::of_found(f, pins, self.at, self.area).map(Box::new);
            if self.menu.is_some() {
                self.selected = *i;
            }
        }
        was || self.menu.is_some()
    }

    fn on_action(&mut self, a: &Action, ctx: &mut Ctx) -> bool {
        let Action::Search(a) = a else { return false };
        match a {
            SearchAction::Menu(Some(i)) => {
                let menu = self.menu.take();
                self.run_menu(menu, *i, ctx);
            }
            SearchAction::Card(i) => self.run_menu(self.card.clone(), *i, ctx),
            SearchAction::Menu(None) => self.menu = None,
            SearchAction::Focus => self.field.focus(ctx.hwnd),
            SearchAction::Open(i) => self.run(*i, false, ctx),
            SearchAction::Show(i) => self.run(*i, true, ctx),
            SearchAction::Forget(i) => {
                if let Some(f) = self.found.get(*i) {
                    self.recent.forget(&f.target);
                    self.refresh();
                }
            }
            SearchAction::ForgetAll => {
                self.recent.clear();
                self.habits.clear();
                self.refresh();
            }
        }
        true
    }

    fn on_press(&mut self, x: f32, y: f32, ctx: &mut Ctx) -> bool {
        self.menu.is_none() && self.field.press(x, y, ctx.hwnd)
    }

    fn on_press_move(&mut self, x: f32, _y: f32) {
        self.field.drag(x);
    }

    fn on_char(&mut self, c: char, ctx: &mut Ctx) -> bool {
        // Escape and Enter close the menu first, and do no more.
        if self.menu.take().is_some() && matches!(c, '\u{1b}' | '\r' | '\n') {
            return true;
        }
        match c {
            '\r' => self.enter(false, ctx),
            // Ctrl+Enter.
            '\n' => self.enter(true, ctx),
            '\u{1b}' if self.field.text.is_empty() => ctx.tx.send(AppEvent::CloseIsland),
            _ => {
                let (before, chosen) = (self.field.text.clone(), self.field.all_selected());
                self.field.type_char(c);
                if self.field.text == before {
                    // Ctrl+A only marks the text: a redraw, no new search.
                    return self.field.all_selected() != chosen;
                }
                self.look();
            }
        }
        true
    }

    fn on_key(&mut self, key: VIRTUAL_KEY, _ctx: &mut Ctx) -> bool {
        self.menu = None;
        // Left and right go among what was found, unless the caret is in the words.
        if matches!(key, VK_HOME | VK_END | VK_DELETE) || (matches!(key, VK_LEFT | VK_RIGHT) && self.field.inside()) {
            let before = self.field.text.clone();
            let meant = self.field.on_key(key);
            if self.field.text != before {
                self.look();
            }
            return meant;
        }
        let to = if self.shows_recent() { moved_across(self.selected, key, self.rows, self.found.len()) } else { moved_beside(self.selected, key, self.rows, self.found.len(), has_card(&self.found)) };
        let Some(to) = to else { return false };
        self.selected = to;
        (self.web_meant, self.failed) = (true, false);
        true
    }

    fn smooth_wheel(&self) -> bool {
        true
    }

    /// The list glides, and the selection stays among the rows on view.
    fn set_scroll(&mut self, offset: f32) {
        self.menu = None;
        self.scroll = offset;
        if self.found.is_empty() {
            return;
        }
        // The card is always on view.
        let on_card = self.selected == 0 && has_card(&self.found);
        let to = match whole_rows(&lines_of(&self.found), offset, self.room) {
            Some((first, last)) if !on_card => self.selected.clamp(first, last),
            _ => self.selected,
        };
        if to != self.selected {
            self.selected = to;
            (self.web_meant, self.failed) = (true, false);
        }
        self.seen = self.selected;
    }

    fn on_wheel(&mut self, delta: i32) -> bool {
        // Without animations the wheel moves the selection, a row a notch.
        let key = if delta > 0 { VK_UP } else { VK_DOWN };
        let to = moved(self.selected, key, self.rows, self.found.len());
        let changed = to.is_some_and(|t| t != self.selected);
        self.selected = to.unwrap_or(self.selected);
        if changed {
            (self.web_meant, self.failed) = (true, false);
        }
        changed
    }

    fn holds_open(&self) -> bool {
        self.field.has_keyboard()
    }

    fn on_event(&mut self, e: &AppEvent, ctx: &mut Ctx) -> bool {
        let AppEvent::Search(news) = e else { return false };
        match news {
            News::Apps(list) => {
                self.apps = list.clone();
                self.refresh();
            }
            News::Files { asked, paths } => {
                if *asked != self.asked {
                    return false;
                }
                self.no_files = paths.is_none();
                self.files = paths.clone().unwrap_or_default();
                self.refresh();
            }
            // Another may be the best by now.
            News::Best(menu) => {
                if self.shows_recent() || menu.found.as_ref() != self.found.first() {
                    return false;
                }
                self.card = Some(menu.clone());
            }
            News::Icon { of, size, pixels } => match upload_pbgra(ctx.dev, size.0, size.1, pixels) {
                Ok(bmp) => {
                    self.icons.insert(of.clone(), bmp);
                }
                Err(e) => log::debug(&format!("search icon failed: {e}")),
            },
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tab that has found an app and a file, and what a right-click needs.
    fn with_found(f: impl FnOnce(&mut SearchPanel, &mut Ctx)) {
        let (tx, _rx) = crate::events::EventSender::new(Default::default());
        let cfg = crate::config::Config::default();
        let dev = crate::render::device::RenderDevice::new().unwrap();
        let mut s = SearchPanel::new();
        let dir = std::env::var("SystemRoot").unwrap();
        s.found = vec![
            Found { name: "Notepad".into(), detail: "App".into(), target: Target::App(format!(r"{dir}\System32\notepad.exe")) },
            Found { name: "notes for the lighthouse.docx".into(), detail: r"C:\Users\Anna".into(), target: Target::File(r"C:\Users\Anna\notes for the lighthouse.docx".into()) },
            Found { name: "Notifications".into(), detail: "Settings".into(), target: Target::Page("ms-settings:notifications") },
        ];
        s.field = Field::typed("not");
        s.area = RectF { x: 0.0, y: 0.0, w: 504.0, h: 198.0 };
        f(&mut s, &mut Ctx { cfg: &cfg, tx: &tx, hwnd: Default::default(), dev: &dev });
    }

    #[test]
    fn a_right_click_opens_a_menu_which_escape_closes_before_the_island() {
        let _ui = crate::ui_thread();
        with_found(|s, ctx| {
            let on = |i| Action::Search(SearchAction::Open(i));
            assert!(s.on_right_click(&on(1), ctx) && s.menu.is_some());
            assert_eq!(s.selected, 1, "it shows whose it is");
            assert!(s.on_char('\u{1b}', ctx) && s.menu.is_none());
            assert_eq!(s.field.text, "not", "only the menu has gone");
            assert!(!s.on_right_click(&on(2), ctx), "a page has nothing but opening");
            s.on_right_click(&on(0), ctx);
            s.on_char('e', ctx);
            assert!(s.menu.is_none(), "typing goes on searching");
        });
    }

    #[test]
    #[ignore = "a picture to look at"]
    fn picture_search_menu() {
        let _ui = crate::ui_thread();
        with_found(|s, ctx| {
            for (name, i, at) in [("app", 0, (150.0, 95.0)), ("file", 1, (420.0, 135.0))] {
                crate::ui::painter::shot::tab_as(&format!("tab-search-menu-{name}"), PanelId::Search, |p, area, hits| {
                    s.area = area;
                    s.at = at;
                    s.on_right_click(&Action::Search(SearchAction::Open(i)), ctx);
                    s.menu.as_mut().unwrap().point_at(Some(1));
                    s.draw(p, area, hits);
                });
            }
        });
    }

    #[test]
    fn recent_fits_five_rows_at_the_default_height_and_fills_the_list() {
        // The island's default open height (260) less the tabs, margins,
        // search field and the "Recent" line.
        let room = 260.0 - 40.0 - 6.0 - 16.0 - FIELD_H - FIELD_GAP - RECENT_HEAD;
        let (rows, h) = recent_fit(room);
        assert_eq!(rows, 5);
        assert!((rows as f32 * h - room).abs() < 0.01, "no gap under the last row");
        assert_eq!(recent_fit(10.0).0, 1, "always one row");
    }

    /// The best match, two apps, a page, two files and the web.
    fn results() -> Vec<Found> {
        let f = |name: &str, detail: &str, target| Found { name: name.into(), detail: detail.into(), target };
        vec![
            f("Notepad", "App", Target::App("Microsoft.WindowsNotepad_8wekyb3d8bbwe!App".into())),
            f("Notion", "App", Target::App("notion".into())),
            f("OneNote", "App", Target::App("onenote".into())),
            f("Notifications", "Settings", Target::Page("ms-settings:notifications")),
            f("notes for the lighthouse.docx", r"C:\…\Anna\Documents", Target::File(r"C:\Users\Anna\Documents\notes for the lighthouse.docx".into())),
            f("notes.txt", r"D:\Work", Target::File(r"D:\Work\notes.txt".into())),
            super::super::web_for("not").unwrap(),
        ]
    }

    #[test]
    fn the_list_has_a_heading_over_each_kind_and_the_card_the_best() {
        let found = results();
        let lines: Vec<Line> = lines_of(&found).into_iter().map(|l| l.0).collect();
        use Line::{Head, Row};
        assert_eq!(lines, [Head("Apps"), Row(1), Row(2), Head("Settings"), Row(3), Head("Files"), Row(4), Row(5), Head("Web"), Row(6)]);
        // The web alone gets no card: Enter must not send the words there.
        assert!(!has_card(&found[6..]));
        assert_eq!(lines_of(&found[6..]), [(Row(0), 0.0)]);
        assert!(lines_of(&[]).is_empty());
    }

    #[test]
    fn the_selected_row_is_always_on_view_with_its_heading() {
        let lines = lines_of(&results());
        // Heading 0, rows 20 and 48, heading 76, row 96, heading 124, rows 144 and 172.
        assert_eq!(scroll_to_show(&lines, 0.0, 1, 90.0), 0.0);
        assert_eq!(scroll_to_show(&lines, 0.0, 3, 90.0), 34.0);
        assert_eq!(scroll_to_show(&lines, 120.0, 3, 90.0), 76.0, "going up, the heading comes along");
        assert_eq!(scroll_to_show(&lines, 34.0, 0, 90.0), 0.0, "the card: the list is at its start");
        assert_eq!(whole_rows(&lines, 0.0, 90.0), Some((1, 2)));
        assert_eq!(whole_rows(&lines, 30.0, 100.0), Some((2, 3)));
        assert_eq!(whole_rows(&lines, 0.0, 10.0), None);
    }

    #[test]
    fn left_goes_to_the_card_and_right_back_to_the_list() {
        assert_eq!(moved_beside(4, VK_LEFT, 5, 7, true), Some(0));
        assert_eq!(moved_beside(0, VK_RIGHT, 5, 7, true), Some(1));
        assert_eq!(moved_beside(4, VK_RIGHT, 5, 7, true), Some(4));
        assert_eq!(moved_beside(0, VK_RIGHT, 5, 1, true), Some(0), "nothing beside it");
        assert_eq!(moved_beside(0, VK_LEFT, 5, 1, false), None);
        assert_eq!(moved_beside(0, VK_DOWN, 5, 7, true), Some(1));
    }

    #[test]
    fn the_card_opens_the_best_and_its_buttons_do_the_rest() {
        let mut s = SearchPanel::new();
        s.found = results();
        s.found.swap(0, 4);
        s.field = Field::typed("not");
        s.want_card();
        let mut hits = Vec::new();
        let area = RectF { x: 0.0, y: 0.0, w: 504.0, h: 198.0 };
        crate::ui::painter::shot::take("search-card", 504, 198, |p| s.draw(p, area, &mut hits));
        let at = |a: SearchAction| hits.iter().find(|h| h.action == Action::Search(a.clone())).map(|h| h.rect);
        let card = at(SearchAction::Open(0)).unwrap();
        // A file can be shown in its folder, and its path copied.
        for i in [1, 2] {
            let b = at(SearchAction::Card(i)).unwrap();
            assert!(b.x > card.x && b.x + b.w <= card.x + card.w && b.y + b.h <= card.y + card.h);
        }
        assert!(at(SearchAction::Open(1)).unwrap().x > card.x + card.w);
        assert!(hits.iter().all(|h| h.rect.y + h.rect.h <= 198.0 + 0.01));
    }

    #[test]
    fn an_apps_buttons_come_a_moment_later_and_only_to_their_own_card() {
        let _ui = crate::ui_thread();
        let (tx, rx) = crate::events::EventSender::new(Default::default());
        with_found(|s, ctx| {
            s.tx = Some(tx);
            s.want_card();
            assert!(s.card.is_none(), "typing doesn't wait for them");
            let from = std::time::Instant::now();
            let news = loop {
                match rx.try_recv() {
                    Ok(e) => break e,
                    Err(_) => assert!(from.elapsed().as_secs() < 10, "they came"),
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            };
            let best = s.found.remove(0);
            assert!(!s.on_event(&news, ctx) && s.card.is_none(), "another is the best by now");
            s.found.insert(0, best);
            assert!(s.on_event(&news, ctx));
            assert_eq!(s.card.as_ref().unwrap().others().count(), 2, "as administrator, and its folder");
        });
    }

    /// An app, a file with a long name, a sum, and nothing but the web.
    #[test]
    #[ignore = "pictures to look at"]
    fn picture_search_results() {
        use crate::ui::painter::shot;
        let _ui = crate::ui_thread();
        with_found(|s, ctx| {
            s.found = results();
            s.field = Field::typed("not");
            s.card = AppMenu::of_found(&Found { target: Target::File(r"C:\a".into()), ..s.found[0].clone() }, None, (0.0, 0.0), RectF::default()).map(Box::new);
            shot::tab_as("tab-search-app", PanelId::Search, |p, area, hits| s.draw(p, area, hits));
            s.found.swap(0, 4);
            s.found[0].name = "notes for the lighthouse and everything around it.docx".into();
            s.card = None;
            s.want_card();
            s.selected = 5;
            s.seen = usize::MAX;
            shot::tab_as("tab-search-file", PanelId::Search, |p, area, hits| s.draw(p, area, hits));
            s.selected = 0;
            for (name, typed) in [("tab-search-sum", "12.5 * 8"), ("tab-search-web", "lighthouse weather tonight")] {
                s.field = Field::typed(typed);
                s.apps.clear();
                s.refresh();
                shot::tab_as(name, PanelId::Search, |p, area, hits| s.draw(p, area, hits));
            }
            let _ = ctx;
        });
    }

    #[test]
    fn keys_move_the_selection_and_stop_at_the_ends() {
        assert_eq!(moved(0, VK_DOWN, 5, 3), Some(1));
        assert_eq!(moved(2, VK_DOWN, 5, 3), Some(2));
        assert_eq!(moved(0, VK_UP, 5, 3), Some(0));
        assert_eq!(moved(1, VK_NEXT, 5, 12), Some(6));
        assert_eq!(moved(0, VK_DOWN, 5, 0), None);
        assert_eq!(moved(0, VIRTUAL_KEY(0x41), 5, 3), None);
    }

    #[test]
    fn left_and_right_go_to_the_other_column_if_there_is_a_row() {
        assert_eq!(moved_across(1, VK_RIGHT, 5, 10), Some(6));
        assert_eq!(moved_across(6, VK_LEFT, 5, 10), Some(1));
        assert_eq!(moved_across(3, VK_RIGHT, 5, 7), Some(3));
        assert_eq!(moved_across(1, VK_LEFT, 5, 7), Some(1));
        assert_eq!(moved_across(4, VK_DOWN, 5, 7), Some(5));
    }

    fn opened(names: &[&str]) -> SearchPanel {
        let mut s = SearchPanel::new();
        for n in names.iter().rev() {
            s.recent.add(&Found { name: n.to_string(), detail: String::new(), target: Target::File(format!("D:\\{n}")) });
        }
        s.refresh();
        s
    }

    #[test]
    fn what_was_opened_shows_until_something_is_typed() {
        let mut s = opened(&["b.txt", "a.txt"]);
        assert_eq!(s.found.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["b.txt", "a.txt"]);
        s.field.text = "bluetooth".into();
        s.look();
        assert!(s.found.iter().all(|f| f.name != "b.txt"));
        s.field.text.clear();
        s.look();
        assert_eq!(s.found.len(), 2);
    }

    /// Run with NP_SHOTS set to look at it.
    #[test]
    fn ten_fit_and_each_can_be_opened_or_taken_off() {
        let names = ["Holiday plan.docx", "A file with quite a long name that has to be cut somewhere.pdf", "Budget.xlsx", "Photos", "Song.mp3", "Notes.txt", "Invoice.pdf", "Report.docx", "Slides.pptx", "Plan.png"];
        let mut s = opened(&names);
        let mut hits = Vec::new();
        crate::ui::painter::shot::take("search-recent", 528, 198, |p| s.draw(p, RectF { x: 0.0, y: 0.0, w: 528.0, h: 198.0 }, &mut hits));
        let has = |a: SearchAction| hits.iter().any(|h| matches!(&h.action, Action::Search(b) if *b == a));
        assert!(has(SearchAction::Open(9)) && has(SearchAction::Forget(9)) && has(SearchAction::ForgetAll));
        assert!(hits.iter().all(|h| h.rect.y + h.rect.h <= 198.0));
    }

    #[test]
    fn the_web_row_is_only_meant_when_gone_to() {
        let mut s = SearchPanel::new();
        s.field.text = "my salary".into();
        s.look();
        assert!(s.found.len() == 1 && s.waits_for_word());
        s.web_meant = true;
        assert!(!s.waits_for_word());
        // Typing on takes it back; a file needs no second word.
        s.look();
        assert!(s.waits_for_word());
        s.files = vec!["D:\\my salary.xlsx".into()];
        s.refresh();
        assert!(!s.waits_for_word());
    }

    #[test]
    fn typing_finds_at_once_and_late_answers_are_dropped() {
        let mut s = SearchPanel::new();
        s.apps = vec![AppItem { name: "Notepad".into(), id: "n".into() }];
        s.field.text = "note".into();
        s.look();
        assert_eq!(s.found[0].name, "Notepad");
        s.files = vec!["D:\\notes.txt".into(), "D:\\other.txt".into()];
        s.look();
        assert_eq!(s.files, ["D:\\notes.txt"]);
        assert_eq!(s.asked, 2);
    }

    /// For scripts/film.py: "not" typed letter by letter, with icons as on a PC.
    #[test]
    #[ignore = "for scripts/film.py"]
    fn film_search() {
        use crate::ui::painter::shot;
        let _ui = crate::ui_thread();
        let icons = [
            ("Microsoft.WindowsNotepad_8wekyb3d8bbwe!App", '\u{E70B}', Rgba(0x3E, 0x9B, 0xD8, 0xFF)),
            ("notion", '\u{E8A5}', Rgba(0x5B, 0x5F, 0x68, 0xFF)),
            ("onenote", '\u{E8F1}', Rgba(0x8E, 0x44, 0xC8, 0xFF)),
        ];
        let mut home = opened(&["Holiday plan.docx", "Budget.xlsx", "Photos", "Evening.mp3", "Notes.txt", "Invoice.pdf", "Report.docx", "Slides.pptx"]);
        shot::tab_as("film-search-000", PanelId::Search, |p, area, hits| home.draw(p, area, hits));
        with_found(|s, _| {
            s.found = results();
            (s.found[1].name, s.found[2].name) = ("Nota Bene".into(), "Snapshot Notes".into());
            s.card = AppMenu::of_found(&Found { target: Target::File(r"C:\a".into()), ..s.found[0].clone() }, None, (0.0, 0.0), RectF::default()).map(Box::new);
            for i in 1..=3 {
                s.field = Field::typed(&"not"[..i]);
                shot::tab_as(&format!("film-search-{i:03}"), PanelId::Search, |p, area, hits| {
                    for (id, glyph, c) in icons {
                        s.icons.insert(icon_of(&Target::App(id.into())).unwrap(), shot::app_icon(p, 96, glyph, c));
                    }
                    s.draw(p, area, hits);
                });
            }
        });
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_search() {
        let mut s = opened(&["Holiday plan.docx", "Budget.xlsx", "Photos", "Evening.mp3", "Notes.txt", "Invoice.pdf", "Report.docx", "Slides.pptx"]);
        crate::ui::painter::shot::tab(PanelId::Search, |p, area, hits| s.draw(p, area, hits));
    }
}
