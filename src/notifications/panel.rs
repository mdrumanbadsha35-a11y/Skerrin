//! The Notifications tab: what Windows' notification centre holds, grouped
//! by app. Click opens the app, × dismisses (in Windows too).

use std::collections::{HashMap, HashSet};

use super::windows_settings::{self, Allowed};
use std::time::{SystemTime, UNIX_EPOCH};

use windows::Win32::System::SystemInformation::GetTickCount64;

use super::listener::{Listener, has_package_identity};
use super::store::{NotifItem, NotifStore, is_muted, muted_with, muted_without};
use super::swipe::{Lift, Swipe};
use crate::clipboard::panel::relative_time;
use crate::config::Rgba;
use crate::events::AppEvent;
use crate::i18n::tr;
use crate::layout::RectF;
use crate::panels::{Ctx, Panel, PanelId, StripIndicator};
use crate::popups::PopupKind;
use crate::setup::identity::{self, Outcome};
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};

const HEAD_H: f32 = 24.0;
const GROUP_H: f32 = 22.0;
const ITEM_H: f32 = 54.0;
/// A card whose text takes a second line.
const TALL_H: f32 = 70.0;
/// One and two lines of a card's text.
const BODY_H: f32 = 17.0;
const BODY_TWO_H: f32 = 34.0;
/// Where a card's text starts, and what it keeps free at its end.
const TEXT_X: f32 = 12.0 + APP_ICON + 10.0;
const TEXT_END: f32 = 14.0;
/// How often the open tab is drawn again: for the ages, and to take back
/// "Clear all?" in time.
const AGES_MS: u32 = 30_000;
const ARMED_MS: u32 = 500;
const GAP: f32 = 6.0;
const WHEEL_STEP: f32 = 48.0;
const CLEAR_CONFIRM_MS: u64 = 3000;
const DANGER: Rgba = Rgba(0xFF, 0x45, 0x3A, 0xFF);
const GLYPH_BELL: char = '\u{EA8F}';
const GLYPH_CLOSE: char = '\u{E711}';
const GLYPH_DOT: char = '\u{E91F}';
const GLYPH_MUTE: char = '\u{E7ED}';

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum NotifAction {
    /// Windows' own page about them.
    Settings,
    Open(u32),
    Dismiss(u32),
    DismissAll,
    /// Never pop up this item's app again, or do so again.
    Mute(u32),
    /// Get the identity Windows asks for.
    SetUp,
}

/// Where the panel stands with Windows.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Access {
    /// The exe has no package identity yet.
    NoIdentity,
    /// It is getting one.
    SettingUp,
    Waiting,
    Denied,
    Allowed,
}

/// Items that should pop up: new since the last list, not muted, and only
/// after the first list (what was already there at start isn't news).
/// `banner`: whether Windows lets the item's app show banners.
pub fn new_popups<'a>(known: &HashSet<u32>, items: &'a [NotifItem], muted: &[String], primed: bool, banner: &dyn Fn(&NotifItem) -> bool) -> Vec<&'a NotifItem> {
    if !primed {
        return Vec::new();
    }
    items.iter().filter(|i| !known.contains(&i.id) && !is_muted(&i.app, muted) && banner(i)).collect()
}

/// The badge on the closed island counts at most this many (#73).
const BADGE_MOST: usize = 9;

/// The unread ones after `fresh` new ones came: they add up while the tab is
/// closed, and are all seen while it is open. What Windows no longer has
/// (`current`) isn't counted: the tab couldn't show it.
fn unread_after(unread: &HashSet<u32>, fresh: &[u32], current: &HashSet<u32>, open: bool) -> HashSet<u32> {
    if open { HashSet::new() } else { unread.iter().chain(fresh).copied().filter(|id| current.contains(id)).collect() }
}

/// The part of `r` inside `view`; none when it is all outside.
fn shown_part(r: RectF, view: RectF) -> Option<RectF> {
    let (top, bottom) = (r.y.max(view.y), (r.y + r.h).min(view.y + view.h));
    (bottom > top).then_some(RectF { y: top, h: bottom - top, ..r })
}

/// What a card says first: its title, or the app's name when it has none.
fn headline(i: &NotifItem) -> &str {
    if i.title.is_empty() { &i.app } else { &i.title }
}

/// The small count on the closed island; none while all are read.
fn unread_badge(n: usize) -> Option<String> {
    match n {
        0 => None,
        n if n > BADGE_MOST => Some(format!("{BADGE_MOST}+")),
        n => Some(n.to_string()),
    }
}

/// A card in view as last drawn: all of it, and the part the list shows.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Card {
    id: u32,
    whole: RectF,
    seen: RectF,
}

/// The card a press at (`x`, `y`) may swipe: in its shown part, and not on
/// its buttons (placed by the whole card, scrolled partly out of view or not).
fn card_at(cards: &[Card], x: f32, y: f32) -> Option<Card> {
    cards.iter().copied().find(|c| c.seen.contains(x, y) && !card_buttons(c.whole).iter().any(|b| b.contains(x, y)))
}

/// A card's mute and close buttons, at its top right.
fn card_buttons(r: RectF) -> [RectF; 2] {
    let at = |from_right: f32| RectF { x: r.x + r.w - from_right, y: r.y + 4.0, w: 26.0, h: 26.0 };
    [at(58.0), at(30.0)]
}

/// Total height of the grouped list; `tall` are the cards with two lines.
pub fn list_height(groups: &[(String, Vec<&NotifItem>)], tall: &HashSet<u32>) -> f32 {
    groups.iter().map(|(_, v)| GROUP_H + v.iter().map(|i| card_height(i.id, tall) + GAP).sum::<f32>()).sum()
}

fn card_height(id: u32, tall: &HashSet<u32>) -> f32 {
    if tall.contains(&id) { TALL_H } else { ITEM_H }
}

/// The sending app's picture in a notification's row (DIP).
const APP_ICON: f32 = 28.0;
/// Shown until the app's picture is ready, or when it has none.
const GLYPH_NOTE: char = '\u{EA8F}';

/// The one button under a message.
fn draw_button(p: &mut Painter, area: RectF, label: &str, does: NotifAction, hits: &mut Vec<HitRegion>) {
    let accent = p.theme.accent;
    let st = TextStyle { size: 12.5, weight: 700, color: Rgba(0x10, 0x10, 0x12, 0xFF), align: Align::Center, ..TextStyle::default() };
    let bw = (p.text_width(label, &st).ceil() + 28.0).max(92.0);
    let b = RectF { x: area.x + (area.w - bw) / 2.0, y: area.y + area.h / 2.0 + 24.0, w: bw, h: 30.0 };
    p.round_rect(b, 15.0, accent);
    p.text(label, b, &st);
    hits.push(HitRegion { rect: b, action: Action::Notif(does), drag: false });
}

pub struct NotifPanel {
    store: NotifStore,
    access: Access,
    listener: Option<Listener>,
    primed: bool,
    /// New notifications since the tab was last open.
    unread: HashSet<u32>,
    /// Dismissed here, until Windows' list says so too: one read just before
    /// would bring them back, and pop them up again.
    gone: HashSet<u32>,
    /// The apps that don't pop up, as last known.
    muted: Vec<String>,
    /// The cards with two lines of text, at this width of the list.
    tall: Option<(f32, HashSet<u32>)>,
    is_open: bool,
    scroll: f32,
    clear_armed: Option<u64>,
    popups: Vec<PopupKind>,
    /// A card being pressed or swiped (#73).
    swipe: Option<Swipe>,
    /// The cards in view as last drawn, to find the one pressed.
    cards: Vec<Card>,
}

impl NotifPanel {
    pub fn new(ctx_tx: &crate::events::EventSender) -> Self {
        let identity = has_package_identity();
        if identity {
            crate::ui::app_icons::start(ctx_tx.clone());
        }
        NotifPanel {
            store: NotifStore::default(),
            access: if identity { Access::Waiting } else { Access::NoIdentity },
            listener: identity.then(|| Listener::start(ctx_tx.clone())),
            primed: false,
            unread: HashSet::new(),
            gone: HashSet::new(),
            muted: Vec::new(),
            tall: None,
            is_open: false,
            scroll: 0.0,
            clear_armed: None,
            popups: Vec::new(),
            swipe: None,
            cards: Vec::new(),
        }
    }

    fn take_list(&mut self, items: &[NotifItem], ctx: &Ctx) {
        // What was turned off in Windows stays off here too.
        let mut looked: HashMap<String, Allowed> = HashMap::new();
        let mut allowed = |i: &NotifItem| *looked.entry(i.aumid.clone()).or_insert_with(|| windows_settings::for_app(&i.aumid));
        self.gone.retain(|id| items.iter().any(|i| i.id == *id));
        let kept: Vec<NotifItem> = items.iter().filter(|i| !self.gone.contains(&i.id) && allowed(i) != Allowed::Nothing).cloned().collect();
        let without = ctx.cfg.notifications.without_banners;
        let banners: HashSet<u32> = kept.iter().filter(|i| windows_settings::pops(allowed(i), without)).map(|i| i.id).collect();
        let items = &kept[..];
        let known: HashSet<u32> = self.store.items.iter().map(|i| i.id).collect();
        let fresh = new_popups(&known, items, &ctx.cfg.notifications.muted_apps, self.primed, &|i| banners.contains(&i.id));
        if ctx.cfg.popups.notifications {
            self.popups.extend(fresh.iter().map(|i| PopupKind::Notification { app: i.app.clone(), title: i.title.clone(), aumid: i.aumid.clone() }));
        }
        let ids: HashSet<u32> = items.iter().map(|i| i.id).collect();
        let fresh: Vec<u32> = fresh.iter().map(|i| i.id).collect();
        self.unread = unread_after(&self.unread, &fresh, &ids, self.is_open);
        self.tall = None;
        self.store.sync(&ids);
        for i in items {
            self.store.upsert(i.clone());
        }
        self.primed = true;
    }

    /// Opens the app that sent `id`, which is then read: it leaves the list,
    /// as in Windows' notification centre (#73).
    fn open(&mut self, id: u32) {
        if let Some(i) = self.store.items.iter().find(|i| i.id == id) {
            // Checked and opened as a shell item, never as an
            // explorer.exe command line.
            if !i.aumid.is_empty() {
                crate::taskbar::pins::launch_app(&i.aumid);
            }
        }
        self.dismiss(id);
    }

    fn dismiss(&mut self, id: u32) {
        self.store.remove(id);
        self.gone.insert(id);
        self.unread.remove(&id);
        if let Some(l) = &self.listener {
            l.dismiss(id);
        }
    }

    /// The cards whose text needs a second line in a list `w` wide.
    fn tall_cards(&mut self, p: &Painter, w: f32) -> HashSet<u32> {
        if let Some((at, tall)) = &self.tall
            && *at == w
        {
            return tall.clone();
        }
        let two = |i: &&NotifItem| p.lines(&i.body, w - TEXT_X - TEXT_END, &body_style(p.theme.subtext)).is_some_and(|l| Painter::lines_height(&l) > BODY_H + 4.0);
        let tall: HashSet<u32> = self.store.items.iter().filter(two).map(|i| i.id).collect();
        self.tall = Some((w, tall.clone()));
        tall
    }

    fn draw_all_off(&self, p: &mut Painter, list: RectF, hits: &mut Vec<HitRegion>) {
        let above = RectF { h: list.h - 40.0, ..list };
        self.draw_message(p, above, tr("Notifications are off in Windows"), tr("Apps send none until you turn them on there"));
        draw_button(p, list, tr("Open Windows Settings"), NotifAction::Settings, hits);
    }

    fn draw_message(&self, p: &mut Painter, r: RectF, title: &str, sub: &str) {
        let theme = p.theme.clone();
        let mid = r.y + r.h / 2.0;
        p.icon(GLYPH_BELL, RectF { y: mid - 46.0, h: 30.0, ..r }, 22.0, theme.subtext);
        let t = TextStyle { size: 14.0, weight: 700, color: theme.text, align: Align::Center, ..TextStyle::default() };
        p.text(title, RectF { y: mid - 10.0, h: 20.0, ..r }, &t);
        let s = TextStyle { size: 12.0, color: theme.subtext, align: Align::Center, ..TextStyle::default() };
        p.text(sub, RectF { y: mid + 12.0, h: 18.0, ..r }, &s);
    }

    fn draw_head(&self, p: &mut Painter, r: RectF, count: usize, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let t = TextStyle { size: 13.0, weight: 700, color: theme.text, ..TextStyle::default() };
        let title = tr("Notifications");
        let tw = p.text_width(title, &t).ceil().min(r.w * 0.5);
        p.text(title, RectF { w: tw + 2.0, ..r }, &t);
        if count == 0 {
            return;
        }
        let c = TextStyle { size: 12.0, color: theme.subtext, ..TextStyle::default() };
        p.text(&count.to_string(), RectF { x: r.x + tw + 8.0, w: 40.0, ..r }, &c);
        let armed = self.clear_armed.is_some_and(|t| tick_ms().saturating_sub(t) <= CLEAR_CONFIRM_MS);
        let (label, least, fg, bg) = if armed {
            (tr("Clear all?"), 84.0, DANGER, Rgba(DANGER.0, DANGER.1, DANGER.2, 0x33))
        } else {
            (tr("Clear all"), 72.0, theme.subtext, Rgba(theme.text.0, theme.text.1, theme.text.2, 0x14))
        };
        let st = TextStyle { size: 11.5, weight: 600, color: fg, align: Align::Center, ..TextStyle::default() };
        let w = (p.text_width(label, &st).ceil() + 22.0).max(least);
        let b = RectF { x: r.x + r.w - w, w, ..r };
        p.round_rect(b, r.h / 2.0, bg);
        p.text(label, b, &st);
        hits.push(HitRegion { rect: b, action: Action::Notif(NotifAction::DismissAll), drag: false });
    }

    fn draw_item(&self, p: &mut Painter, r: RectF, it: &NotifItem, now: i64, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        // A card being swiped follows the pointer.
        let r = match self.swipe.filter(|s| s.id() == it.id) {
            Some(s) => RectF { x: r.x + s.offset(), ..r },
            None => r,
        };
        p.round_rect(r, 12.0, Rgba(theme.text.0, theme.text.1, theme.text.2, 0x12));
        hits.push(HitRegion { rect: r, action: Action::Notif(NotifAction::Open(it.id)), drag: false });
        // The app's own picture says who sent it (#24).
        let pic = RectF { x: r.x + 12.0, y: r.y + (r.h - APP_ICON) / 2.0, w: APP_ICON, h: APP_ICON };
        match crate::ui::app_icons::get(&it.aumid) {
            Some(bmp) => p.scaled_image(&bmp, pic),
            None => p.icon(GLYPH_NOTE, pic, 16.0, theme.subtext),
        }
        let x = r.x + TEXT_X;
        let [mute, close] = card_buttons(r);
        // As wide as the words are: "now" is longer in other languages.
        let age = TextStyle { size: 11.0, color: theme.subtext, align: Align::Right, ..TextStyle::default() };
        let ago = relative_time(now, it.at_ms);
        let aw = p.text_width(&ago, &age).ceil() + 2.0;
        let at = RectF { x: mute.x - 6.0 - aw, y: r.y + 8.0, w: aw, h: 18.0 };
        p.text(&ago, at, &age);
        let title = TextStyle { size: 12.5, weight: 700, color: theme.text, ..TextStyle::default() };
        p.text(headline(it), RectF { x, y: r.y + 8.0, w: at.x - 10.0 - x, h: 18.0 }, &title);
        let h = if r.h > ITEM_H { BODY_TWO_H } else { BODY_H };
        if let Some(l) = p.fitted(&it.body, r.x + r.w - TEXT_END - x, h, &body_style(theme.subtext)) {
            p.draw_lines(&l, x, r.y + 28.0, theme.subtext);
        }
        // Lit while its app is muted; one more click lets it pop up again.
        let quiet = is_muted(&it.app, &self.muted);
        p.icon(GLYPH_MUTE, mute, 11.0, if quiet { theme.accent } else { theme.subtext });
        hits.push(HitRegion { rect: mute, action: Action::Notif(NotifAction::Mute(it.id)), drag: false });
        p.icon(GLYPH_CLOSE, close, 10.0, theme.subtext);
        hits.push(HitRegion { rect: close, action: Action::Notif(NotifAction::Dismiss(it.id)), drag: false });
    }
}

impl Panel for NotifPanel {
    fn id(&self) -> PanelId {
        PanelId::Notifications
    }

    fn on_open(&mut self, ctx: &mut Ctx) {
        self.is_open = true;
        self.unread.clear();
        self.muted.clone_from(&ctx.cfg.notifications.muted_apps);
        // Perhaps it was allowed in Windows' settings since.
        if self.access == Access::Denied {
            self.listener = Some(Listener::start(ctx.tx.clone()));
        }
    }

    fn on_close(&mut self, _ctx: &mut Ctx) {
        self.is_open = false;
        self.clear_armed = None;
        self.swipe = None;
    }

    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        // Only what this drawing shows can be pressed.
        self.cards.clear();
        match self.access {
            Access::NoIdentity => {
                self.draw_message(p, RectF { h: area.h - 40.0, ..area }, tr("Notifications need your permission"), tr("Windows asks once; Islet then restarts"));
                draw_button(p, area, tr("Set up"), NotifAction::SetUp, hits);
                return;
            }
            Access::SettingUp => {
                return self.draw_message(p, area, tr("Setting up"), tr("Say Yes when Windows asks"));
            }
            Access::Denied => {
                self.draw_message(p, RectF { h: area.h - 40.0, ..area }, tr("Notification access is off"), tr("Allow it in Windows Settings › Privacy & security › Notifications"));
                draw_button(p, area, tr("Open Windows Settings"), NotifAction::Settings, hits);
                return;
            }
            Access::Waiting | Access::Allowed => {}
        }
        let tall = self.tall_cards(p, area.w);
        let groups = self.store.grouped();
        self.draw_head(p, RectF { h: HEAD_H, ..area }, self.store.items.len(), hits);
        let list = RectF { y: area.y + HEAD_H + 8.0, h: area.h - HEAD_H - 8.0, ..area };
        if groups.is_empty() && windows_settings::all_off() {
            return self.draw_all_off(p, list, hits);
        }
        if groups.is_empty() {
            return self.draw_message(p, list, tr("You're all caught up"), tr("New notifications from your apps show up here"));
        }
        let long = list_height(&groups, &tall);
        self.scroll = self.scroll.clamp(0.0, (long - list.h).max(0.0));
        crate::ui::scroll::report(list, self.scroll, long, false, WHEEL_STEP);
        let now = now_unix_ms();
        let theme = p.theme.clone();
        p.push_clip(list);
        let mut y = list.y - self.scroll;
        for (app, items) in &groups {
            let st = TextStyle { size: 11.5, weight: 600, color: theme.subtext, ..TextStyle::default() };
            let named = if is_muted(app, &self.muted) { format!("{app}  ·  {}", tr("Muted")) } else { app.clone() };
            p.text(&named, RectF { x: list.x + 4.0, y, w: list.w - 8.0, h: GROUP_H }, &st);
            y += GROUP_H;
            for it in items {
                let r = RectF { x: list.x, y, w: list.w, h: card_height(it.id, &tall) };
                if let Some(seen) = shown_part(r, list) {
                    self.draw_item(p, r, it, now, hits);
                    self.cards.push(Card { id: it.id, whole: r, seen });
                }
                y += r.h + GAP;
            }
        }
        p.pop_clip();
        // Only the part in view takes clicks: a card scrolled halfway out lies
        // under "Clear all", which opened its app instead.
        hits.retain_mut(|h| {
            if !matches!(h.action, Action::Notif(NotifAction::Open(_) | NotifAction::Dismiss(_) | NotifAction::Mute(_))) {
                return true;
            }
            let part = shown_part(h.rect, list);
            h.rect = part.unwrap_or(h.rect);
            part.is_some()
        });
    }

    fn on_action(&mut self, a: &Action, ctx: &mut Ctx) -> bool {
        let Action::Notif(a) = a else { return false };
        match *a {
            NotifAction::Open(id) => self.open(id),
            NotifAction::Dismiss(id) => self.dismiss(id),
            NotifAction::Mute(id) => {
                let Some(app) = self.store.items.iter().find(|i| i.id == id).map(|i| i.app.clone()) else { return false };
                let list = if is_muted(&app, &self.muted) { muted_without(&self.muted, &app) } else { muted_with(&self.muted, &app) };
                if let Err(e) = crate::settings::edit::save_key("notifications", "muted_apps", &crate::settings::edit::toml_array(&list)) {
                    crate::log::debug(&format!("mute failed: {e}"));
                    return false;
                }
                self.muted = list;
            }
            NotifAction::Settings => {
                crate::controls::system::open(if self.access == Access::Denied { "ms-settings:privacy-notifications" } else { "ms-settings:notifications" });
                ctx.tx.send(AppEvent::CloseIsland);
            }
            NotifAction::SetUp => {
                self.access = Access::SettingUp;
                let tx = ctx.tx.clone();
                crate::net::spawn("identity", move || {
                    let exe = std::env::current_exe().unwrap_or_default();
                    tx.send(AppEvent::Identity(identity::register(exe.parent().unwrap_or(&exe), true)));
                });
            }
            NotifAction::DismissAll => {
                let armed = self.clear_armed.is_some_and(|t| tick_ms().saturating_sub(t) <= CLEAR_CONFIRM_MS);
                if !armed {
                    self.clear_armed = Some(tick_ms());
                    return true;
                }
                self.clear_armed = None;
                self.gone.extend(self.store.clear());
                self.unread.clear();
                if let Some(l) = &self.listener {
                    l.dismiss_all();
                }
            }
        }
        true
    }

    fn on_event(&mut self, e: &AppEvent, ctx: &mut Ctx) -> bool {
        match e {
            AppEvent::NotificationAccess(ok) => {
                self.access = if *ok { Access::Allowed } else { Access::Denied };
                true
            }
            AppEvent::Identity(how) if *how != Outcome::Done => {
                self.access = Access::NoIdentity;
                true
            }
            AppEvent::Notifications(items) if ctx.cfg.notifications.enabled => {
                self.access = Access::Allowed;
                self.take_list(items, ctx);
                true
            }
            AppEvent::BannerCame => {
                if let Some(l) = &self.listener {
                    l.refresh();
                }
                false
            }
            _ => false,
        }
    }

    fn tick_ms(&self) -> Option<u32> {
        if self.clear_armed.is_some_and(|t| tick_ms().saturating_sub(t) <= CLEAR_CONFIRM_MS + u64::from(ARMED_MS)) {
            Some(ARMED_MS)
        } else {
            (!self.store.items.is_empty()).then_some(AGES_MS)
        }
    }

    fn smooth_wheel(&self) -> bool {
        true
    }

    fn set_scroll(&mut self, v: f32) {
        self.scroll = v;
    }

    fn on_wheel(&mut self, delta: i32) -> bool {
        self.scroll -= delta as f32 / 120.0 * WHEEL_STEP;
        true
    }

    fn on_visibility(&mut self, visible: bool) {
        if let Some(l) = &self.listener {
            l.set_active(visible);
        }
    }

    fn take_popups(&mut self) -> Vec<PopupKind> {
        std::mem::take(&mut self.popups)
    }

    /// A press on a card, not on its buttons, may become a swipe (#73).
    fn on_press(&mut self, x: f32, y: f32, _ctx: &mut Ctx) -> bool {
        self.swipe = card_at(&self.cards, x, y).map(|c| Swipe::start(c.id, x, y, c.whole.w, self.scroll));
        self.swipe.is_some()
    }

    fn on_press_move(&mut self, x: f32, y: f32) {
        if let Some(s) = &mut self.swipe {
            s.move_to(x, y);
            if let Some(to) = s.scroll() {
                self.scroll = to;
            }
        }
    }

    fn on_press_end(&mut self, let_go: bool, _ctx: &mut Ctx) -> bool {
        let Some(s) = self.swipe.take() else { return false };
        if let_go {
            match s.end() {
                Lift::Tap(id) => self.open(id),
                Lift::Dismiss(id) => self.dismiss(id),
                Lift::Back => {}
            }
        }
        true
    }

    fn strip_indicator(&self) -> Option<StripIndicator> {
        unread_badge(self.unread.len()).map(|n| StripIndicator { glyph: GLYPH_DOT, color: DANGER, badge: Some(n) })
    }
}

fn body_style(c: Rgba) -> TextStyle {
    TextStyle { size: 12.0, color: c, ..TextStyle::default() }
}

fn now_unix_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

fn tick_ms() -> u64 {
    unsafe { GetTickCount64() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(id: u32, app: &str) -> NotifItem {
        NotifItem { id, aumid: String::new(), app: app.into(), title: "t".into(), body: String::new(), at_ms: id as i64 }
    }

    #[test]
    fn a_press_on_a_half_hidden_cards_buttons_is_not_a_swipe() {
        // The card's top is scrolled under the header; its buttons are where
        // the whole card puts them, not where its visible part starts.
        let whole = RectF { x: 0.0, y: 80.0, w: 400.0, h: 60.0 };
        let seen = RectF { y: 100.0, h: 40.0, ..whole };
        let cards = [Card { id: 7, whole, seen }];
        let [mute, close] = card_buttons(whole);
        assert!(close.y + close.h > seen.y, "the close button still shows");
        assert_eq!(card_at(&cards, close.x + 5.0, seen.y + 2.0), None);
        assert_eq!(card_at(&cards, mute.x + 5.0, seen.y + 2.0), None);
        assert_eq!(card_at(&cards, 50.0, 120.0).map(|c| c.id), Some(7));
        assert_eq!(card_at(&cards, 50.0, 85.0), None, "hidden under the header");
    }

    #[test]
    fn new_notifications_add_up_until_the_tab_is_opened() {
        let all = HashSet::from([1, 2, 3]);
        let two = unread_after(&HashSet::new(), &[1, 2], &all, false);
        assert_eq!(two.len(), 2);
        assert_eq!(unread_after(&two, &[3], &all, false).len(), 3);
        assert!(unread_after(&two, &[3], &all, true).is_empty(), "seen while the tab is open");
        assert_eq!(unread_after(&two, &[], &HashSet::from([2]), false), HashSet::from([2]), "gone from Windows: nothing left to read");
    }

    /// A panel without Windows behind it, and what its methods need.
    fn with_panel(f: impl FnOnce(&mut NotifPanel, &mut Ctx)) {
        let (tx, _rx) = crate::events::EventSender::new(Default::default());
        let cfg = crate::config::Config::default();
        let dev = crate::render::device::RenderDevice::new().unwrap();
        let mut panel = NotifPanel::new(&tx);
        panel.access = Access::Allowed;
        f(&mut panel, &mut Ctx { cfg: &cfg, tx: &tx, hwnd: Default::default(), dev: &dev });
    }

    #[test]
    fn a_dismissed_one_does_not_come_back_with_a_list_read_just_before() {
        let _ui = crate::ui_thread();
        with_panel(|panel, ctx| {
            panel.take_list(&[n(1, "Mail")], ctx);
            panel.dismiss(1);
            panel.take_list(&[n(1, "Mail"), n(2, "Mail")], ctx);
            assert_eq!(panel.store.items.iter().map(|i| i.id).collect::<Vec<_>>(), [2]);
            assert_eq!((panel.popups.len(), panel.unread.len()), (1, 1), "only the new one is news");
            panel.take_list(&[n(2, "Mail")], ctx);
            assert!(panel.gone.is_empty(), "Windows knows it now");
        });
    }

    #[test]
    fn a_card_scrolled_halfway_out_takes_clicks_only_where_it_shows() {
        let list = RectF { x: 0.0, y: 100.0, w: 400.0, h: 200.0 };
        let card = |y| RectF { x: 0.0, y, w: 400.0, h: 54.0 };
        assert_eq!(shown_part(card(70.0), list), Some(RectF { y: 100.0, h: 24.0, ..card(0.0) }));
        assert_eq!(shown_part(card(120.0), list), Some(card(120.0)));
        assert_eq!(shown_part(card(46.0), list), None);
        assert_eq!(shown_part(card(300.0), list), None);
    }

    #[test]
    fn a_notification_without_a_title_is_headed_by_its_app() {
        assert_eq!(headline(&n(1, "Mail")), "t");
        assert_eq!(headline(&NotifItem { title: String::new(), ..n(1, "Mail") }), "Mail");
    }

    #[test]
    fn the_unread_badge_is_a_small_number() {
        // #73: a count instead of a big red dot.
        assert_eq!(unread_badge(0), None);
        assert_eq!(unread_badge(3).as_deref(), Some("3"));
        assert_eq!(unread_badge(9).as_deref(), Some("9"));
        assert_eq!(unread_badge(12).as_deref(), Some("9+"));
    }

    #[test]
    fn nothing_pops_up_for_the_first_list() {
        let items = [n(1, "Mail")];
        assert!(new_popups(&HashSet::new(), &items, &[], false, &|_| true).is_empty());
    }

    #[test]
    fn only_new_unmuted_items_pop_up() {
        let items = [n(1, "Mail"), n(2, "Mail"), n(3, "Spam")];
        let got = new_popups(&HashSet::from([1]), &items, &["spam".to_string()], true, &|_| true);
        assert_eq!(got.iter().map(|i| i.id).collect::<Vec<_>>(), [2]);
    }

    #[test]
    fn apps_without_banners_in_windows_do_not_pop_up() {
        let items = [n(1, "Mail"), n(2, "Chat")];
        let got = new_popups(&HashSet::new(), &items, &[], true, &|i: &NotifItem| i.app != "Chat");
        assert_eq!(got.iter().map(|i| i.id).collect::<Vec<_>>(), [1]);
    }

    #[test]
    fn list_height_counts_headers_and_rows() {
        let (a, b) = (n(1, "A"), n(2, "A"));
        let g = vec![("A".to_string(), vec![&a, &b])];
        assert_eq!(list_height(&g, &HashSet::new()), GROUP_H + 2.0 * (ITEM_H + GAP));
        assert_eq!(list_height(&g, &HashSet::from([2])), GROUP_H + ITEM_H + TALL_H + 2.0 * GAP);
    }

    #[test]
    #[ignore = "a picture to look at"]
    fn picture_notifications_off_in_windows() {
        let (tx, _rx) = crate::events::EventSender::new(Default::default());
        let panel = NotifPanel::new(&tx);
        crate::ui::painter::shot::tab_as("tab-notif-off", PanelId::Notifications, |p, area, hits| {
            panel.draw_head(p, RectF { h: HEAD_H, ..area }, 0, hits);
            panel.draw_all_off(p, RectF { y: area.y + HEAD_H + 8.0, h: area.h - HEAD_H - 8.0, ..area }, hits);
        });
    }

    #[test]
    #[ignore = "a picture to look at"]
    fn picture_long_notifications() {
        let (tx, _rx) = crate::events::EventSender::new(Default::default());
        let mut panel = NotifPanel::new(&tx);
        panel.access = Access::Allowed;
        panel.muted = vec!["Chat".into()];
        let now = now_unix_ms();
        let item = |id, app: &str, title: &str, body: &str| NotifItem { title: title.into(), body: body.into(), at_ms: now - id as i64 * 3_000_000, ..n(id, app) };
        panel.store.items = vec![
            item(1, "Chat", "A title that goes on and on until there is no room left for it on the card, however wide", "Two lines are shown of a long message, so that most of them can be read here without opening the app that sent it, and the rest of it ends in dots when there is still more to say about it all."),
            item(2, "Chat", "", "No title"),
            item(3, "Mail", "Two lines", "Lunch?\nAt one"),
        ];
        crate::ui::painter::shot::tab_as("tab-notif-long", PanelId::Notifications, |p, area, hits| panel.draw(p, area, hits));
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_notifications() {
        let (tx, _rx) = crate::events::EventSender::new(Default::default());
        let mut panel = NotifPanel::new(&tx);
        panel.access = Access::Allowed;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
        let item = |id, app: &str, title: &str, body: &str| NotifItem { title: title.into(), body: body.into(), at_ms: now - id as i64 * 240_000, ..n(id, app) };
        panel.store.items = vec![
            item(1, "Mail", "Your tickets for Saturday", "Two seats, row F. Doors open at 19:30."),
            item(2, "Mail", "Book club", "Shall we take the one about the lighthouse next?"),
            item(3, "Calendar", "Dentist", "Tomorrow at 10:15"),
        ];
        crate::ui::painter::shot::tab(PanelId::Notifications, |p, area, hits| panel.draw(p, area, hits));
    }
}
