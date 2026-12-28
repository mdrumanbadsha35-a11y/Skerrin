//! What Start and the dock's search button find: the best match on top, then
//! apps, Windows' settings and files in groups, each with what else can be done
//! with it. The finding itself is `crate::search`, shared with the island.

use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;

use super::startmenu::PowerAction;
use crate::config::{Rgba, Theme, data_dir};
use crate::i18n::tr;
use crate::layout::RectF;
use crate::search::habits::Habits;
use crate::search::index::Files;
use crate::search::matching::marks;
use crate::search::recent::Recent;
use crate::search::{AppItem, Found, News, Target, answer_to, matching_all, score, shell, web_for};
use crate::ui::glide::Glide;
use crate::ui::painter::{Align, Painter, TextStyle};

pub const BEST_H: f32 = 64.0;
pub const ROW_H: f32 = 40.0;
const HEAD_H: f32 = 26.0;
const ICON: f32 = 24.0;
const BEST_ICON: f32 = 38.0;
const ACT_W: f32 = 28.0;
const CHIP_GAP: f32 = 6.0;
const FADE_SECS: f32 = 0.16;
/// Of each kind among all of them, and when only that kind is wanted.
const APPS_MOST: usize = 5;
const PAGES_MOST: usize = 3;
const FILES_MOST: usize = 6;
const ONE_KIND_MOST: usize = 40;
const OFTEN_MOST: usize = 4;
const RECENT_MOST: usize = 8;
/// How long the files may take before Enter goes to the web without them.
const FILES_WAIT: Duration = Duration::from_millis(900);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    All,
    Apps,
    Settings,
    Files,
}

impl Filter {
    pub const ALL: [Filter; 4] = [Filter::All, Filter::Apps, Filter::Settings, Filter::Files];

    fn label(self) -> &'static str {
        match self {
            Filter::All => tr("All"),
            Filter::Apps => tr("Apps"),
            Filter::Settings => tr("Settings"),
            Filter::Files => tr("Files"),
        }
    }

    fn lets(self, t: &Target) -> bool {
        matches!(
            (self, t),
            (Filter::All, _) | (Filter::Apps, Target::App(_)) | (Filter::Settings, Target::Page(_)) | (Filter::Files, Target::File(_))
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    Found(Found),
    Power(PowerAction),
}

/// What else can be done with a result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    Admin,
    Folder,
    CopyPath,
    Forget,
}

impl Act {
    fn glyph(self) -> char {
        match self {
            Act::Admin => '\u{E7EF}',
            Act::Folder => '\u{E838}',
            Act::CopyPath => '\u{E8C8}',
            Act::Forget => '\u{E711}',
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Act::Admin => tr("Run as administrator"),
            Act::Folder => tr("Show in folder"),
            Act::CopyPath => tr("Copy path"),
            Act::Forget => tr("Remove from list"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Line {
    Head(&'static str),
    Best(usize),
    Row(usize),
}

impl Line {
    fn height(self) -> f32 {
        match self {
            Line::Head(_) => HEAD_H,
            Line::Best(_) => BEST_H + 4.0,
            Line::Row(_) => ROW_H,
        }
    }

    fn item(self) -> Option<usize> {
        match self {
            Line::Head(_) => None,
            Line::Best(i) | Line::Row(i) => Some(i),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    Filter(Filter),
    Item(usize),
    Act(usize, Act),
}

/// What is to be done after a click or Enter.
#[derive(Clone, Debug, PartialEq)]
pub enum Chosen {
    Open(Found),
    With(Found, Act),
    Power(PowerAction),
    /// Something in the list changed; nothing opens.
    Redraw,
}

pub struct Finder {
    query: String,
    files: Files,
    news: Receiver<News>,
    asked: u64,
    asked_at: Instant,
    answered: bool,
    /// Windows' search can't be asked.
    no_files: bool,
    paths: Vec<String>,
    apps: Vec<AppItem>,
    apps_version: u64,
    habits: Habits,
    recent: Recent,
    pub filter: Filter,
    items: Vec<Item>,
    /// Each with where it begins in the list.
    lines: Vec<(Line, f32)>,
    /// How many of the items are the recent ones, which are last.
    recent_from: usize,
    selected: usize,
    /// The selection was moved on purpose, and stays on what it is on.
    meant: bool,
    scroll: Glide,
    hover: Option<Hit>,
    /// Where the highlight is on its way to the selected line, and how high.
    mark: Option<(f32, f32)>,
    /// When another list came in.
    since: Instant,
}

impl Finder {
    pub fn new() -> Finder {
        let (tx, news) = channel();
        let files = Files::start(move |n| {
            let _ = tx.send(n);
        });
        shell::look_for_apps();
        let dir = data_dir();
        let mut f = Finder::with(files, news, Habits::load(dir.join("search-habits.json")), Recent::load(dir.join("search.json")));
        f.take_apps();
        f.rebuild();
        f
    }

    fn with(files: Files, news: Receiver<News>, habits: Habits, recent: Recent) -> Finder {
        Finder {
            query: String::new(),
            files,
            news,
            asked: 0,
            asked_at: Instant::now(),
            answered: true,
            no_files: false,
            paths: Vec::new(),
            apps: Vec::new(),
            apps_version: 0,
            habits,
            recent,
            filter: Filter::All,
            items: Vec::new(),
            lines: Vec::new(),
            recent_from: 0,
            selected: 0,
            meant: false,
            scroll: Glide::default(),
            hover: None,
            mark: None,
            since: Instant::now(),
        }
    }

    fn take_apps(&mut self) -> bool {
        let Some((apps, version)) = shell::known_apps(self.apps_version) else { return false };
        (self.apps, self.apps_version) = (apps, version);
        true
    }

    pub fn look(&mut self, query: &str) {
        if self.query.trim().is_empty() != query.trim().is_empty() {
            self.since = Instant::now();
            self.filter = Filter::All;
        }
        self.query = query.to_string();
        self.asked += 1;
        self.asked_at = Instant::now();
        self.answered = false;
        self.files.ask(self.asked, query);
        // Until the new files are there, the old ones that still fit stay.
        self.paths.retain(|p| score(crate::search::split_path(p).0, query).is_some());
        self.meant = false;
        self.rebuild();
        self.scroll.jump(0.0);
    }

    pub fn is_home(&self) -> bool {
        self.query.trim().is_empty()
    }

    fn rebuild(&mut self) {
        let was = self.items.get(self.selected).filter(|_| self.meant).cloned();
        let now = crate::clipboard::panel::now_unix_ms();
        (self.items, self.lines) = (Vec::new(), Vec::new());
        if self.is_home() {
            let often = self.habits.often(now);
            let often = often.iter().filter_map(|id| self.apps.iter().find(|a| a.id == *id)).take(OFTEN_MOST);
            let often: Vec<Item> = often.map(|a| Item::Found(Found { name: a.name.clone(), detail: k!("App").into(), target: Target::App(a.id.clone()) })).collect();
            let recent: Vec<Item> = self.recent.list().iter().filter(|f| !often.iter().any(|o| matches!(o, Item::Found(o) if o.target == f.target))).take(RECENT_MOST).cloned().map(Item::Found).collect();
            self.group(k!("Often used"), often);
            self.recent_from = self.items.len();
            self.group(k!("Recent"), recent);
        } else {
            self.recent_from = usize::MAX;
            let all = matching_all(&self.apps, &self.paths, &self.query, &self.habits, now, crate::i18n::current());
            self.results(all);
        }
        let mut y = 0.0;
        for (line, at) in &mut self.lines {
            *at = y;
            y += line.height();
        }
        self.selected = was.and_then(|w| self.items.iter().position(|i| *i == w)).unwrap_or(0);
        self.scroll.limit(self.total());
    }

    fn results(&mut self, all: Vec<Found>) {
        let web = web_for(&self.query).map(Item::Found);
        if self.filter != Filter::All {
            let of_kind: Vec<Item> = all.into_iter().filter(|f| self.filter.lets(&f.target)).take(ONE_KIND_MOST).map(Item::Found).collect();
            self.group("", of_kind);
            return;
        }
        let power: Vec<(u32, PowerAction)> = PowerAction::ALL.into_iter().filter_map(|a| Some((power_score(a, &self.query)?, a))).collect();
        let named = all.first().and_then(|f| score(f.shown_name(), &self.query)).unwrap_or(u32::MAX);
        let mut all = all;
        // A sum is meant as one; then a switch by its own name, then the rest.
        let best = match (answer_to(&self.query), power.iter().min_by_key(|p| p.0)) {
            (Some(a), _) => Some(Item::Found(a)),
            (_, Some((s, a))) if *s < named => Some(Item::Power(*a)),
            _ if !all.is_empty() => Some(Item::Found(all.remove(0))),
            _ => None,
        };
        if let Some(b) = &best {
            self.lines.push((Line::Head(k!("Best match")), 0.0));
            self.lines.push((Line::Best(self.items.len()), 0.0));
            self.items.push(b.clone());
        }
        for (filter, title, most) in [(Filter::Apps, k!("Apps"), APPS_MOST), (Filter::Settings, k!("Settings"), PAGES_MOST), (Filter::Files, k!("Files"), FILES_MOST)] {
            let some = all.iter().filter(|f| filter.lets(&f.target)).take(most).cloned().map(Item::Found).collect();
            self.group(title, some);
        }
        let rest = power.into_iter().map(|(_, a)| Item::Power(a)).filter(|a| Some(a) != best.as_ref()).collect();
        self.group(k!("Power"), rest);
        self.group(k!("Web"), web.into_iter().collect());
    }

    fn group(&mut self, title: &'static str, items: Vec<Item>) {
        if items.is_empty() {
            return;
        }
        if !title.is_empty() {
            self.lines.push((Line::Head(title), 0.0));
        }
        for i in items {
            self.lines.push((Line::Row(self.items.len()), 0.0));
            self.items.push(i);
        }
    }

    fn total(&self) -> f32 {
        self.lines.last().map_or(0.0, |(l, at)| at + l.height())
    }

    fn max_scroll(&self, view: RectF) -> f32 {
        (self.total() - view.h).max(0.0)
    }

    /// Takes in what has come from the background; true: draw it.
    pub fn poll(&mut self) -> bool {
        let mut changed = self.take_apps();
        while let Ok(n) = self.news.try_recv() {
            if let News::Files { asked, paths } = n
                && asked == self.asked
            {
                self.answered = true;
                self.no_files = paths.is_none();
                self.paths = paths.unwrap_or_default();
                changed = true;
            }
        }
        if changed {
            self.rebuild();
        }
        changed
    }

    /// Moves what moves by `dt` seconds; true while it does.
    pub fn step(&mut self, dt: f32, view: RectF) -> bool {
        let still = !crate::ui::hover::animations_on();
        let mut moves = self.since.elapsed().as_secs_f32() < FADE_SECS + 0.03 && !still;
        self.scroll.limit(self.max_scroll(view));
        if self.scroll.moving() {
            if still {
                self.scroll.jump(self.scroll.target());
            } else {
                self.scroll.step(dt);
            }
            moves = true;
        }
        let to = self.line_of(self.selected).map(|(l, at)| (at, l.height()));
        match (&mut self.mark, to) {
            (Some(now), Some(to)) if !still => {
                let k = 1.0 - (-26.0 * dt).exp();
                let far = (to.0 - now.0).abs() + (to.1 - now.1).abs();
                if far > 0.3 {
                    *now = (now.0 + (to.0 - now.0) * k, now.1 + (to.1 - now.1) * k);
                    moves = true;
                } else {
                    *now = to;
                }
            }
            (mark, to) => {
                moves |= *mark != to;
                *mark = to;
            }
        }
        moves
    }

    fn line_of(&self, item: usize) -> Option<(Line, f32)> {
        self.lines.iter().copied().find(|(l, _)| l.item() == Some(item))
    }

    pub fn move_selection(&mut self, by: isize, view: RectF) -> bool {
        let Some(last) = self.items.len().checked_sub(1) else { return false };
        let to = self.selected.saturating_add_signed(by).min(last);
        self.meant = true;
        if to == self.selected {
            return false;
        }
        self.selected = to;
        if let Some((l, at)) = self.line_of(to) {
            // The first one shows its heading too.
            let top = if to == 0 { 0.0 } else { at };
            let (max, target) = (self.max_scroll(view), self.scroll.target());
            if top < target {
                self.scroll.go_to(top, max);
            } else if at + l.height() > target + view.h {
                self.scroll.go_to(at + l.height() - view.h, max);
            }
        }
        true
    }

    pub fn wheel(&mut self, delta: i32, view: RectF) {
        let max = self.max_scroll(view);
        self.scroll.wheel(delta, ROW_H * 2.0, max);
    }

    pub fn set_filter(&mut self, f: Filter) -> bool {
        if self.filter == f || self.is_home() {
            return false;
        }
        self.filter = f;
        self.meant = false;
        self.since = Instant::now();
        self.mark = None;
        self.scroll.jump(0.0);
        self.rebuild();
        true
    }

    /// The filter after this one, or before it.
    pub fn next_filter(&mut self, back: bool) -> bool {
        let n = Filter::ALL.len();
        let at = Filter::ALL.iter().position(|f| *f == self.filter).unwrap_or(0);
        self.set_filter(Filter::ALL[(at + if back { n - 1 } else { 1 }) % n])
    }

    fn acts(&self, i: usize) -> Vec<Act> {
        let mut acts = match self.items.get(i) {
            // An app from the Store has no such way in.
            Some(Item::Found(Found { target: Target::App(id), .. })) if !id.contains('!') => vec![Act::Admin],
            Some(Item::Found(Found { target: Target::File(_), .. })) => vec![Act::Folder, Act::CopyPath],
            _ => Vec::new(),
        };
        if self.recent_from <= i {
            acts.push(Act::Forget);
        }
        acts
    }

    /// Enter: the selected one, or with `other` the first other thing to do
    /// with it. The words go to the web only when they are meant to, or when
    /// it is known that nothing here answers them: a file's name is nobody
    /// else's business.
    pub fn enter(&mut self, other: bool) -> Option<Chosen> {
        let waits = !self.answered && !self.no_files && self.asked_at.elapsed() < FILES_WAIT;
        let web = matches!(self.items.get(self.selected), Some(Item::Found(Found { target: Target::Web(_), .. })));
        if web && waits && !self.meant {
            return None;
        }
        let act = other.then(|| self.acts(self.selected).first().copied()).flatten();
        self.choose(self.selected, act)
    }

    pub fn choose(&mut self, i: usize, act: Option<Act>) -> Option<Chosen> {
        let item = self.items.get(i)?.clone();
        Some(match (item, act) {
            (Item::Power(a), _) => Chosen::Power(a),
            (Item::Found(f), Some(Act::Forget)) => {
                self.recent.forget(&f.target);
                self.rebuild();
                Chosen::Redraw
            }
            (Item::Found(f), act) => {
                self.used(&f);
                match act {
                    Some(a) => Chosen::With(f, a),
                    None => Chosen::Open(f),
                }
            }
        })
    }

    pub fn click(&mut self, hit: Hit) -> Option<Chosen> {
        match hit {
            Hit::Filter(f) => self.set_filter(f).then_some(Chosen::Redraw),
            Hit::Item(i) => self.choose(i, None),
            Hit::Act(i, a) => self.choose(i, Some(a)),
        }
    }

    pub fn set_hover(&mut self, hit: Option<Hit>) -> bool {
        std::mem::replace(&mut self.hover, hit) != hit
    }

    /// What the thing pointed at does, to say so at the bottom.
    pub fn hint(&self) -> Option<&'static str> {
        match self.hover {
            Some(Hit::Act(_, a)) => Some(a.label()),
            _ => None,
        }
    }

    fn chips(&self, p: &Painter, r: RectF) -> Vec<(Filter, RectF)> {
        let mut x = r.x;
        Filter::ALL
            .into_iter()
            .map(|f| {
                let w = p.text_width(f.label(), &CHIP).ceil() + 22.0;
                let b = RectF { x, w, ..r };
                x += w + CHIP_GAP;
                (f, b)
            })
            .collect()
    }

    fn act_rects(&self, i: usize, r: RectF) -> Vec<(Act, RectF)> {
        let acts = self.acts(i);
        let n = acts.len();
        acts.into_iter().enumerate().map(|(k, a)| (a, RectF { x: r.x + r.w - 8.0 - (n - k) as f32 * ACT_W, y: r.y + (r.h - ACT_W) / 2.0, w: ACT_W, h: ACT_W })).collect()
    }

    /// The lines in view, with their places.
    fn shown(&self, view: RectF) -> impl Iterator<Item = (Line, RectF)> + '_ {
        let from = self.scroll.pos();
        self.lines.iter().map(move |(l, at)| (*l, RectF { x: view.x, y: view.y + at - from, w: view.w, h: l.height() })).filter(move |(_, r)| r.y + r.h > view.y && r.y < view.y + view.h)
    }

    pub fn hit(&self, x: f32, y: f32, chips: &[(Filter, RectF)], view: RectF) -> Option<Hit> {
        if let Some((f, _)) = chips.iter().find(|(_, r)| r.contains(x, y)) {
            return Some(Hit::Filter(*f));
        }
        if !view.contains(x, y) {
            return None;
        }
        let (line, r) = self.shown(view).find(|(_, r)| r.contains(x, y))?;
        let i = line.item()?;
        // They are only there where they are seen.
        let acts = if self.is_lit(i) { self.act_rects(i, body(line, r)) } else { Vec::new() };
        Some(acts.into_iter().find(|(_, b)| b.contains(x, y)).map_or(Hit::Item(i), |(a, _)| Hit::Act(i, a)))
    }

    /// Result `i`, but for a power switch.
    pub fn found_at(&self, i: usize) -> Option<Found> {
        match self.items.get(i)? {
            Item::Found(f) => Some(f.clone()),
            Item::Power(_) => None,
        }
    }

    /// It was opened: it comes first next time.
    pub fn used(&mut self, f: &Found) {
        self.habits.add(&f.target, &self.query, crate::clipboard::panel::now_unix_ms());
        self.recent.add(f);
    }

    fn is_lit(&self, i: usize) -> bool {
        i == self.selected || matches!(self.hover, Some(Hit::Item(h) | Hit::Act(h, _)) if h == i)
    }

    /// Whose icons are in view: a name for each, and where it is read from.
    pub fn icons(&self, view: RectF) -> Vec<(usize, String, String)> {
        let source = |t: &Target| match t {
            Target::App(id) => Some(format!("shell:AppsFolder\\{id}")),
            Target::File(path) => Some(path.clone()),
            Target::Page(_) | Target::Web(_) | Target::Answer(_) => None,
        };
        let of = |i: usize| match &self.items[i] {
            Item::Found(f) => source(&f.target).map(|s| (i, format!("found:{s}"), s)),
            Item::Power(_) => None,
        };
        self.shown(view).filter_map(|(l, _)| of(l.item()?)).collect()
    }

    /// Draws the filters in `head` and the list in `view`; returns where the
    /// filters are. `icon`: the icon of an item, once it is there.
    pub fn paint(&self, p: &mut Painter, head: RectF, view: RectF, theme: &Theme, icon: &dyn Fn(usize) -> Option<ID2D1Bitmap1>) -> Vec<(Filter, RectF)> {
        let t = theme.text;
        let faint = |a: u8| Rgba(t.0, t.1, t.2, a);
        let come = if crate::ui::hover::animations_on() { ease(self.since.elapsed().as_secs_f32() / FADE_SECS) } else { 1.0 };
        let chips = if self.is_home() { Vec::new() } else { self.chips(p, head) };
        for (f, r) in &chips {
            let on = *f == self.filter;
            let over = self.hover == Some(Hit::Filter(*f));
            p.round_rect(*r, r.h / 2.0, if on { theme.accent } else { faint(if over { 0x26 } else { 0x14 }) });
            let color = if on { ink_on(theme.accent) } else { t };
            p.text(f.label(), *r, &TextStyle { color, align: Align::Center, ..CHIP });
        }
        if self.items.is_empty() {
            self.paint_nothing(p, view, theme);
            return chips;
        }
        p.push_clip(view);
        let from = self.scroll.pos();
        if let Some((at, h)) = self.mark {
            let r = RectF { x: view.x, y: view.y + at - from, w: view.w, h };
            let best = matches!(self.line_of(self.selected), Some((Line::Best(_), _)));
            let r = RectF { h: if best { h - 4.0 } else { h }, ..r };
            p.round_rect(r, 11.0, faint(0x1E));
            p.round_rect_stroke(r, 11.0, 1.0, faint(0x20));
        }
        let shown: Vec<(Line, RectF)> = self.shown(view).collect();
        for (line, r) in shown {
            // Fades at the ends instead of being cut off.
            let edge = ((r.y + r.h / 2.0 - view.y).min(view.y + view.h - r.y - r.h / 2.0) / 16.0).clamp(0.0, 1.0);
            let a = come * edge.max(if self.total() <= view.h { 1.0 } else { 0.0 });
            let r = RectF { y: r.y + 6.0 * (1.0 - come), ..r };
            match line {
                Line::Head(title) => {
                    let st = TextStyle { size: 11.5, weight: 600, color: seen(theme.subtext, a), ..TextStyle::default() };
                    p.text(tr(title), RectF { x: r.x + 6.0, y: r.y + 4.0, h: r.h - 4.0, w: r.w - 12.0 }, &st);
                }
                Line::Best(i) | Line::Row(i) => self.paint_item(p, line, body(line, r), i, a, theme, icon(i)),
            }
        }
        p.pop_clip();
        let max = self.max_scroll(view);
        if max > 0.0 {
            let h = (view.h * view.h / self.total()).max(28.0);
            let y = view.y + (view.h - h) * (from / max).clamp(0.0, 1.0);
            p.round_rect(RectF { x: view.x + view.w + 6.0, y, w: 3.0, h }, 1.5, faint(0x48));
        }
        chips
    }

    fn paint_item(&self, p: &mut Painter, line: Line, r: RectF, i: usize, a: f32, theme: &Theme, icon: Option<ID2D1Bitmap1>) {
        let best = matches!(line, Line::Best(_));
        let lit = self.is_lit(i);
        if lit && i != self.selected {
            p.round_rect(r, 11.0, seen(Rgba(theme.text.0, theme.text.1, theme.text.2, 0x10), a));
        }
        let size = if best { BEST_ICON } else { ICON };
        let pic = RectF { x: r.x + 10.0, y: r.y + (r.h - size) / 2.0, w: size, h: size };
        let (name, detail, glyph) = match &self.items[i] {
            Item::Found(f) => (f.shown_name().to_string(), f.shown_detail().to_string(), glyph_of(&f.target)),
            Item::Power(x) => (x.label().to_string(), tr("Power").to_string(), x.glyph()),
        };
        match icon {
            Some(b) => p.fast_image(&b, pic, a),
            None => {
                p.round_rect(pic, size * 0.28, seen(Rgba(theme.accent.0, theme.accent.1, theme.accent.2, 0x2A), a));
                p.icon(glyph, pic, size * 0.5, seen(theme.accent, a));
            }
        }
        let acts = if lit { self.act_rects(i, r) } else { Vec::new() };
        for (act, b) in &acts {
            if self.hover == Some(Hit::Act(i, *act)) {
                p.round_rect(*b, 8.0, Rgba(theme.text.0, theme.text.1, theme.text.2, 0x26));
            }
            p.icon(act.glyph(), *b, 12.5, seen(theme.subtext, a));
        }
        let x = pic.x + pic.w + 12.0;
        let right = acts.first().map_or(r.x + r.w - 12.0, |(_, b)| b.x - 6.0);
        let w = (right - x).max(0.0);
        let st = TextStyle { size: if best { 15.0 } else { 13.0 }, weight: if best { 600 } else { 400 }, color: seen(theme.text, a), ..TextStyle::default() };
        let marked = if self.is_home() || matches!(&self.items[i], Item::Found(Found { target: Target::Web(_) | Target::Answer(_), .. })) { Vec::new() } else { marks(&name, &self.query) };
        let sub = TextStyle { size: 11.5, color: seen(theme.subtext, a), ..TextStyle::default() };
        if best {
            let mid = r.y + r.h / 2.0;
            p.text_marked(&name, RectF { x, y: mid - 21.0, w, h: 22.0 }, &st, &marked);
            p.text(&detail, RectF { x, y: mid + 2.0, w, h: 17.0 }, &sub);
            return;
        }
        // The folder of a file stands beside its name, as far as there is room.
        let file = matches!(&self.items[i], Item::Found(Found { target: Target::File(_), .. }));
        let name_w = if file { (p.text_width(&name, &TextStyle { weight: 700, ..st }).ceil() + 2.0).min(w * 0.68) } else { w };
        p.text_marked(&name, RectF { x, y: r.y, w: name_w, h: r.h }, &st, &marked);
        if file {
            p.text(&detail, RectF { x: x + name_w + 10.0, y: r.y, w: (w - name_w - 10.0).max(0.0), h: r.h }, &TextStyle { align: Align::Right, ..sub });
        }
    }

    fn paint_nothing(&self, p: &mut Painter, view: RectF, theme: &Theme) {
        let mid = view.y + view.h * 0.42;
        let st = TextStyle { size: 13.0, color: theme.subtext, align: Align::Center, ..TextStyle::default() };
        p.icon('\u{E721}', RectF { x: view.x, y: mid - 44.0, w: view.w, h: 32.0 }, 24.0, theme.subtext);
        let words = match (self.is_home(), self.no_files && self.filter == Filter::Files) {
            (true, _) => tr("Apps, Windows settings and your files, by name"),
            (_, true) => tr("Windows' search isn't running, so files are left out"),
            _ => tr("Nothing found"),
        };
        p.text(words, RectF { x: view.x, y: mid, w: view.w, h: 20.0 }, &st);
    }
}

const CHIP: TextStyle = TextStyle { size: 12.0, weight: 600, color: Rgba(0, 0, 0, 0), align: Align::Left, ellipsis: true, mono: false };

/// The part of a line that is drawn and clicked.
fn body(line: Line, r: RectF) -> RectF {
    if matches!(line, Line::Best(_)) { RectF { h: r.h - 4.0, ..r } } else { r }
}

fn ease(u: f32) -> f32 {
    1.0 - (1.0 - u.clamp(0.0, 1.0)).powi(3)
}

fn seen(c: Rgba, a: f32) -> Rgba {
    Rgba(c.0, c.1, c.2, (f32::from(c.3) * a.clamp(0.0, 1.0)).round() as u8)
}

/// Dark on a light colour, white on a dark one.
pub(crate) fn ink_on(c: Rgba) -> Rgba {
    let light = 0.299 * f32::from(c.0) + 0.587 * f32::from(c.1) + 0.114 * f32::from(c.2) > 140.0;
    if light { Rgba(0x10, 0x10, 0x12, 0xFF) } else { Rgba(0xFF, 0xFF, 0xFF, 0xFF) }
}

fn glyph_of(t: &Target) -> char {
    match t {
        Target::App(_) => '\u{ECAA}',
        Target::Page(_) => '\u{E713}',
        Target::File(_) => '\u{E8A5}',
        Target::Web(_) => '\u{E774}',
        Target::Answer(_) => '\u{E8EF}',
    }
}

/// How well what is typed asks for a power switch: by its name, or by what else
/// it is called. Never by a slip: nobody restarts by mistake.
fn power_score(a: PowerAction, query: &str) -> Option<u32> {
    if query.trim().chars().count() < 3 {
        return None;
    }
    let also: &[&str] = match a {
        PowerAction::Lock => &["Lock"],
        PowerAction::Sleep => &["Sleep", "Suspend", "Standby"],
        PowerAction::SignOut => &["Sign out", "Log off", "Log out"],
        PowerAction::Restart => &["Restart", "Reboot"],
        PowerAction::ShutDown => &["Shut down", "Shutdown", "Power off", "Turn off"],
    };
    also.iter().copied().chain([a.label()]).filter_map(|n| score(n, query)).filter(|s| *s <= 20).min()
}

/// Does what was chosen with a result; `hwnd` may write to the clipboard.
pub fn perform(f: &Found, act: Option<Act>, hwnd: HWND) {
    use crate::clipboard::watch::{Payload, write};
    let copy = |text: &str| {
        if let Err(e) = write(hwnd, Payload::Text(text)) {
            crate::log::debug(&format!("copying a result failed: {e}"));
        }
    };
    match (&f.target, act) {
        (Target::Answer(v), _) => copy(v),
        (Target::File(path), Some(Act::CopyPath)) => copy(path),
        (Target::File(path), Some(Act::Folder)) => shell::show_in_folder(path),
        (Target::App(id), Some(Act::Admin)) => shell::run_as_admin(id),
        (t, _) => {
            crate::search::panel::open(t);
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    const VIEW: RectF = RectF { x: 18.0, y: 100.0, w: 444.0, h: 364.0 };

    fn app(name: &str) -> AppItem {
        AppItem { name: name.into(), id: format!("{name}.exe") }
    }

    pub fn finder(apps: &[&str], paths: &[&str]) -> Finder {
        let (_, news) = channel();
        let mut f = Finder::with(Files::start(|_| {}), news, Habits::default(), Recent::default());
        f.apps = apps.iter().map(|a| app(a)).collect();
        f.rebuild();
        f.paths = paths.iter().map(|p| p.to_string()).collect();
        f
    }

    pub fn typed(f: &mut Finder, q: &str) {
        let paths = f.paths.clone();
        f.look(q);
        // As if the index had answered.
        (f.paths, f.answered) = (paths, true);
        f.rebuild();
    }

    fn names(f: &Finder) -> Vec<String> {
        f.lines
            .iter()
            .map(|(l, _)| match l {
                Line::Head(t) => format!("[{t}]"),
                l => match &f.items[l.item().unwrap()] {
                    Item::Found(x) => x.shown_name().to_string(),
                    Item::Power(a) => a.label().to_string(),
                },
            })
            .collect()
    }

    #[test]
    fn the_best_match_stands_alone_and_the_rest_in_groups() {
        let mut f = finder(&["Notepad", "Notion", "Paint"], &[r"C:\x\notes.txt"]);
        typed(&mut f, "not");
        let n = names(&f);
        assert_eq!(&n[..4], ["[Best match]", "Notepad", "[Apps]", "Notion"]);
        assert!(n.contains(&"[Files]".to_string()) && n.contains(&"notes.txt".to_string()));
        assert_eq!(n[n.len() - 2], "[Web]", "the web is last");
        assert_eq!(n.iter().filter(|x| *x == "Notepad").count(), 1);
    }

    #[test]
    fn a_filter_leaves_one_kind_and_typing_anew_shows_all_again() {
        let mut f = finder(&["Notepad", "Notion"], &[r"C:\x\notes.txt"]);
        assert!(!f.set_filter(Filter::Files), "nothing typed");
        typed(&mut f, "not");
        assert!(f.set_filter(Filter::Files));
        assert_eq!(names(&f), ["notes.txt"]);
        assert!(f.next_filter(false) && f.filter == Filter::All && f.next_filter(true) && f.filter == Filter::Files);
        typed(&mut f, "");
        typed(&mut f, "no");
        assert_eq!(f.filter, Filter::All);
    }

    #[test]
    fn a_sum_and_a_power_switch_are_understood_but_never_by_a_slip() {
        let mut f = finder(&["Restaurant finder"], &[]);
        typed(&mut f, "12*3");
        assert_eq!(names(&f)[1], "= 36");
        typed(&mut f, "restart");
        assert_eq!(f.enter(false), Some(Chosen::Power(PowerAction::Restart)));
        typed(&mut f, "rest");
        assert_eq!(names(&f)[1], "Restaurant finder", "as good a name: the app");
        assert_eq!((power_score(PowerAction::Restart, "restrat"), power_score(PowerAction::ShutDown, "sh")), (None, None));
        assert!(power_score(PowerAction::ShutDown, "power off").is_some());
    }

    #[test]
    fn enter_goes_to_the_web_only_once_nothing_here_is_known_to_answer() {
        let mut f = finder(&[], &[]);
        f.look("qwxyz");
        assert_eq!(f.enter(false), None, "the files are still to come");
        f.answered = true;
        assert!(matches!(f.enter(false), Some(Chosen::Open(Found { target: Target::Web(_), .. }))));
    }

    #[test]
    fn what_is_opened_comes_first_next_time_and_shows_before_typing() {
        let mut f = finder(&["Notepad", "Notion"], &[]);
        typed(&mut f, "not");
        f.move_selection(1, VIEW);
        assert!(matches!(f.enter(false), Some(Chosen::Open(x)) if x.name == "Notion"));
        typed(&mut f, "");
        assert_eq!(names(&f), ["[Often used]", "Notion"]);
        typed(&mut f, "no");
        assert_eq!(names(&f)[1], "Notion");
    }

    #[test]
    fn the_selection_stays_on_what_it_was_moved_to_when_more_comes_in() {
        let mut f = finder(&["Notepad", "Notion", "Notes"], &[]);
        typed(&mut f, "not");
        f.move_selection(2, VIEW);
        let on = f.items[f.selected].clone();
        f.paths = vec![r"C:\x\not.txt".into()];
        f.rebuild();
        assert_eq!(f.items[f.selected], on);
        f.move_selection(-9, VIEW);
        assert_eq!(f.selected, 0);
        assert!(!f.move_selection(-1, VIEW));
        f.move_selection(99, VIEW);
        assert_eq!(f.selected, f.items.len() - 1);
    }

    #[test]
    fn only_what_shows_can_be_clicked_and_other_uses_only_on_the_lit_one() {
        let mut f = finder(&["Notepad", "Notion"], &[r"C:\x\notes.txt"]);
        typed(&mut f, "not");
        let at = |f: &Finder, i: usize| f.shown(VIEW).find(|(l, _)| l.item() == Some(i)).unwrap().1;
        let (first, second) = (at(&f, 0), at(&f, 1));
        let end = |r: RectF| (r.x + r.w - 20.0, r.y + r.h / 2.0 - 2.0);
        assert_eq!(f.hit(end(first).0, end(first).1, &[], VIEW), Some(Hit::Act(0, Act::Admin)), "selected");
        assert_eq!(f.hit(end(second).0, end(second).1, &[], VIEW), Some(Hit::Item(1)));
        f.set_hover(Some(Hit::Item(1)));
        assert_eq!(f.hit(end(second).0, end(second).1, &[], VIEW), Some(Hit::Act(1, Act::Admin)));
        assert_eq!(f.hit(first.x + 30.0, VIEW.y - 5.0, &[], VIEW), None);
        assert_eq!(f.hit(first.x + 30.0, VIEW.y + 4.0, &[], VIEW), None, "a heading");
        assert_eq!(f.acts(f.items.len() - 1), [], "the web");
    }

    #[test]
    #[ignore = "a picture to look at"]
    fn picture_start_search() {
        let mut f = finder(
            &["Notepad", "Notion", "Nota Bene", "Photos", "Calculator", "Snapshot Notes"],
            &[r"C:\Users\Anna\Documents\Trips\notes for the lighthouse.docx", r"C:\Users\Anna\Pictures\2026\Not a cloud in the sky.png", r"C:\Users\Anna\Notebook.pdf"],
        );
        let shot = |name: &str, f: &mut Finder| {
            f.since = Instant::now() - Duration::from_secs(1);
            f.step(0.016, VIEW);
            f.mark = f.line_of(f.selected).map(|(l, at)| (at, l.height()));
            let theme = Theme::default();
            crate::ui::painter::shot::take(name, 480, 500, |p| {
                f.paint(p, RectF { x: 18.0, y: 66.0, w: 444.0, h: 24.0 }, VIEW, &theme, &|_| None);
            });
        };
        typed(&mut f, "not");
        shot("search-1-results", &mut f);
        f.move_selection(3, VIEW);
        shot("search-2-moved", &mut f);
        f.set_filter(Filter::Files);
        shot("search-3-files", &mut f);
        f.set_filter(Filter::All);
        f.paths.clear();
        typed(&mut f, "10 km in miles");
        shot("search-4-answer", &mut f);
        typed(&mut f, "zzzz");
        f.set_filter(Filter::Apps);
        shot("search-5-nothing", &mut f);
        for (n, q) in [("Notion", "not"), ("Photos", "pho")] {
            typed(&mut f, q);
            let i = f.items.iter().position(|x| matches!(x, Item::Found(x) if x.name == n)).unwrap();
            f.choose(i, None);
        }
        f.recent.add(&Found { name: "Notebook.pdf".into(), detail: r"C:\Users\Anna".into(), target: Target::File(r"C:\Users\Anna\Notebook.pdf".into()) });
        typed(&mut f, "");
        shot("search-6-home", &mut f);
    }
}
