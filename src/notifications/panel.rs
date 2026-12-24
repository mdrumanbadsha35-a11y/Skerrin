//! The Notifications tab: what Windows' notification centre holds, a card for
//! each sender. Click shows one in full (`detail`), a double click opens the app,
//! × dismisses (in Windows too).

use std::collections::{HashMap, HashSet};

use super::windows_settings::{self, Allowed};
use std::time::{SystemTime, UNIX_EPOCH};

use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetDoubleClickTime, GetKeyState, VIRTUAL_KEY, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RIGHT, VK_SHIFT, VK_UP};

use super::answer::{self, Found, News};
use super::detail::{self, Copied, Detail, Going, Sender, sender};
use super::toast::{Button, Toast};
use super::listener::{Listener, has_package_identity};
use super::store::{NotifItem, NotifStore, is_muted, is_ours, muted_with, muted_without, our_id};
use super::swipe::{Lift, Swipe};
use crate::clipboard::panel::relative_time;
use crate::config::Rgba;
use crate::events::AppEvent;
use crate::i18n::tr;
use crate::layout::RectF;
use crate::panels::{Ctx, Panel, PanelId, StripIndicator};
use crate::popups::{GLYPH_CALL, PopupKind};
use crate::popups::calls::{self, WindowCall};
use crate::setup::identity::{self, Outcome};
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};

const HEAD_H: f32 = 24.0;
/// Three of them fit the tab at its usual height.
const ITEM_H: f32 = 48.0;
const BODY_H: f32 = 17.0;
/// Where a card's text starts, and what it keeps free at its end.
const TEXT_X: f32 = 12.0 + APP_ICON + 10.0;
const TEXT_END: f32 = 14.0;
/// How often the open tab is drawn again: for the ages, and to take back
/// "Clear all?" in time.
const AGES_MS: u32 = 30_000;
const ARMED_MS: u32 = 500;
const GAP: f32 = 6.0;
const POPPED_MOST: usize = 20;
/// Pictures kept of people, and looked for at once.
const FACES_MOST: usize = 60;
/// The second click of two may land this far from the first.
const DOUBLE_DIP: f32 = 5.0;
/// Who has pressed a key this recently is typing.
const TYPING_MS: u64 = 1500;
const WHEEL_STEP: f32 = 48.0;
const CLEAR_CONFIRM_MS: u64 = 3000;
pub const DANGER: Rgba = Rgba(0xFF, 0x45, 0x3A, 0xFF);
const GLYPH_BELL: char = '\u{EA8F}';
const GLYPH_CLOSE: char = '\u{E711}';
const GLYPH_DOT: char = '\u{E91F}';
pub const GLYPH_MUTE: char = '\u{E7ED}';

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum NotifAction {
    /// Windows' own page about them.
    Settings,
    /// All of it, over the whole island.
    Show(u32),
    /// The same, but only pointed at: the keyboard comes once it is known
    /// that there is something to answer.
    Peek(u32),
    Dismiss(u32),
    DismissAll,
    /// Never pop up this item's app again, or do so again.
    Mute(u32),
    /// Get the identity Windows asks for.
    SetUp,
    /// In the one shown: back to the list, and its words, which do nothing.
    Back,
    Words,
    /// To the next one, or the one before.
    Step(i32),
    CopyText,
    CopyCode,
    MuteShown,
    DismissShown,
    OpenApp,
    OpenLink,
    /// Calls the one shown, in WhatsApp.
    Dial { video: bool },
    /// The app's own button with this number.
    Press(usize),
    /// That button under a message that popped up: notification, number.
    Asked(u32, usize),
    /// That button of a call: notification, number.
    Ringing(u32, usize),
    /// On the card of a call going on.
    Talk(crate::popups::TalkDoes),
    Send,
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

/// So many calls nobody took are kept.
const CALLS_MOST: usize = 30;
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
pub fn headline<'a>(title: &'a str, app: &'a str) -> &'a str {
    if title.is_empty() { app } else { title }
}

/// Where a step of `by` goes from place `at` of `n`, round at the ends. From
/// one no longer in the list, to the first.
fn step(at: Option<usize>, n: usize, by: i32) -> Option<usize> {
    if n == 0 {
        return None;
    }
    Some(at.map_or(0, |i| (i as i32 + by).rem_euclid(n as i32) as usize))
}

/// What was given to an app: the answer `text`, or one of its buttons.
struct Sent {
    /// The notification it was for, and all it deals with.
    id: u32,
    ids: Vec<u32>,
    who: Sender,
    app: String,
    text: Option<String>,
}

/// Whether a press at `now` is the second of a double click on what was
/// clicked at `first` (place, time); without a place, anywhere counts.
fn is_double(first: (Option<(f32, f32)>, u64), now: ((f32, f32), u64), within: u64) -> bool {
    let near = first.0.is_none_or(|(x, y)| (x - now.0.0).abs() <= DOUBLE_DIP && (y - now.0.1).abs() <= DOUBLE_DIP);
    near && now.1.saturating_sub(first.1) <= within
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

/// How high the list with `n` cards is.
pub fn list_height(n: usize) -> f32 {
    (n as f32 * (ITEM_H + GAP) - GAP).max(0.0)
}

/// The sending app's picture in a notification's row (DIP).
const APP_ICON: f32 = 28.0;
/// The app's beside the picture of who wrote.
const APP_SMALL: f32 = 13.0;
/// Shown until the app's picture is ready, or when it has none.
pub const GLYPH_NOTE: char = '\u{EA8F}';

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
    /// Windows' list as it came last, and our own entries: who called.
    windows: Vec<NotifItem>,
    calls: Vec<NotifItem>,
    calls_ever: u32,
    /// Dismissed here, until Windows' list says so too: one read just before
    /// would bring them back, and pop them up again.
    gone: HashSet<u32>,
    /// The apps that don't pop up, as last known.
    muted: Vec<String>,
    /// Pictures of who wrote; None: there is none, or it is being looked for.
    faces: HashMap<Sender, Option<ID2D1Bitmap1>>,
    is_open: bool,
    scroll: f32,
    clear_armed: Option<u64>,
    popups: Vec<PopupKind>,
    /// A card being pressed or swiped (#73).
    swipe: Option<Swipe>,
    /// The cards in view as last drawn, to find the one pressed.
    cards: Vec<Card>,
    /// The one shown in full.
    detail: Option<Detail>,
    /// It was pointed at, and its line waits for the keyboard.
    pointed: Option<u32>,
    /// Answers and buttons their apps haven't taken yet.
    sent: Vec<Sent>,
    /// Whose the last popups were: an app may put another notification in the
    /// place of the one that is then clicked.
    popped: Vec<(u32, Sender)>,
    /// Calls that ring: their notification, and what their buttons say.
    ringing: Vec<(u32, Toast)>,
    /// What the last ones ask: their buttons, and what goes with any of them.
    asking: Vec<(u32, Vec<Button>, Vec<(String, String)>)>,
    /// Answers begun and not sent, until the app ends.
    drafts: HashMap<Sender, String>,
    /// What was just clicked, where and when: a second click opens its app.
    clicked: Option<(u32, Option<(f32, f32)>, u64)>,
    /// That second click is being pressed.
    opening: Option<u32>,
    /// Where the button went down last.
    pressed_at: (f32, f32),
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
            windows: Vec::new(),
            calls: Vec::new(),
            calls_ever: 0,
            gone: HashSet::new(),
            muted: Vec::new(),
            faces: HashMap::new(),
            is_open: false,
            scroll: 0.0,
            clear_armed: None,
            popups: Vec::new(),
            swipe: None,
            cards: Vec::new(),
            detail: None,
            pointed: None,
            sent: Vec::new(),
            ringing: Vec::new(),
            asking: Vec::new(),
            popped: Vec::new(),
            drafts: HashMap::new(),
            clicked: None,
            opening: None,
            pressed_at: (0.0, 0.0),
        }
    }

    /// Somebody called: an entry beside what they have written.
    fn called(&mut self, call: &WindowCall, ctx: &Ctx) {
        self.calls_ever += 1;
        let i = NotifItem {
            id: our_id(self.calls_ever),
            aumid: calls::APP_ID.into(),
            app: calls::APP.into(),
            title: call.who.clone(),
            body: (if call.video { tr("Called you with video") } else { tr("Called you") }).into(),
            at_ms: now_unix_ms(),
        };
        if let Some(face) = detail::ready(&call.face, ctx.dev) {
            self.faces.insert(sender(&i), Some(face));
        }
        self.calls.push(i);
        self.calls.drain(..self.calls.len().saturating_sub(CALLS_MOST));
        self.merge(ctx);
    }

    fn merge(&mut self, ctx: &Ctx) {
        let all: Vec<NotifItem> = self.windows.iter().chain(&self.calls).cloned().collect();
        self.take_list(&all, ctx);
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
            let text = ctx.cfg.popups.message_text;
            self.popups.extend(fresh.iter().filter(|_| !windows_settings::quiet()).map(|i| PopupKind::Notification {
                id: i.id,
                app: i.app.clone(),
                title: i.title.clone(),
                aumid: i.aumid.clone(),
                body: if text { i.body.clone() } else { String::new() },
                face: self.faces.get(&sender(i)).cloned().flatten(),
                answers: false,
                buttons: Vec::new(),
                press: Default::default(),
            }));
        }
        self.popped.extend(fresh.iter().map(|i| (i.id, sender(i))));
        self.popped.drain(..self.popped.len().saturating_sub(POPPED_MOST));
        let ids: HashSet<u32> = items.iter().map(|i| i.id).collect();
        if ctx.cfg.popups.notifications && fresh.iter().any(|i| !i.is_ours()) {
            answer::listen_for_calls(fresh.iter().filter(|i| !i.is_ours()).map(|i| (i.id, i.aumid.clone())).collect(), ctx.tx.clone());
        }
        // Answered elsewhere, or given up: Windows takes the notification away.
        self.ringing.retain(|(id, _)| {
            let still = ids.contains(id);
            if !still {
                ctx.tx.send(AppEvent::CallOver(*id));
            }
            still
        });
        let fresh: Vec<u32> = fresh.iter().map(|i| i.id).collect();
        self.unread = unread_after(&self.unread, &fresh, &ids, self.is_open);
        self.store.sync(&ids);
        for i in items {
            self.store.upsert(i.clone());
        }
        self.primed = true;
        if self.is_open {
            self.look_for_faces(ctx);
        }
        if let Some(d) = self.detail.as_mut().filter(|d| !d.is_closing()) {
            let more: Vec<&NotifItem> = self.store.items.iter().filter(|i| sender(i) == d.sender).collect();
            // Another message is answered now: its buttons are its own.
            if d.follow(&more) {
                self.look(ctx);
            }
        }
    }

    /// Looks for the pictures of senders in the list not looked for yet.
    fn look_for_faces(&mut self, ctx: &Ctx) {
        let senders = self.senders();
        self.faces.retain(|who, _| senders.iter().any(|(w, _)| w == who));
        let new: Vec<(Sender, u32)> = senders.into_iter().filter(|(who, _)| !who.0.is_empty() && !self.faces.contains_key(who)).take(FACES_MOST).collect();
        self.faces.extend(new.iter().map(|(who, _)| (who.clone(), None)));
        if !new.is_empty() {
            answer::look_at_senders(new.into_iter().map(|(who, id)| (id, who.0)).collect(), ctx.tx.clone());
        }
    }

    /// Asks what the shown one has besides its words.
    fn look(&self, ctx: &Ctx) {
        if let Some(d) = &self.detail
            && let Some(id) = d.newest().filter(|id| !is_ours(*id))
            && !d.sender.0.is_empty()
        {
            answer::look(id, d.sender.0.clone(), ctx.tx.clone());
        }
    }

    /// Shows notification `id` in full, with the others of its sender.
    fn show(&mut self, id: u32, keyboard: bool, ctx: &Ctx) -> bool {
        let here = self.store.items.iter().find(|i| i.id == id).map(sender);
        let Some(who) = here.or_else(|| self.popped.iter().rev().find(|(p, _)| *p == id).map(|(_, who)| who.clone())) else { return false };
        // Pointed at first, and now clicked: only to write is new.
        if keyboard && let Some(d) = self.detail.as_mut().filter(|d| !d.is_closing() && d.sender == who) {
            d.reply.keys.focus(ctx.hwnd);
            return true;
        }
        let all: Vec<&NotifItem> = self.store.items.iter().filter(|i| sender(i) == who).collect();
        let Some(mut d) = Detail::new(&all) else { return false };
        let was_open = self.detail.as_ref().is_some_and(|d| !d.is_closing());
        self.keep_draft();
        if was_open {
            d = d.already_open();
        }
        if let Some(begun) = self.drafts.remove(&who) {
            d.reply.set(&begun);
        }
        self.pointed = d.newest().filter(|_| !keyboard);
        // For Escape and the arrows too, and to write at once. When only
        // pointed at, see `found`.
        if keyboard {
            d.reply.keys.focus(ctx.hwnd);
        }
        self.detail = Some(d);
        self.look(ctx);
        true
    }

    /// Shows `id` in the place of the one shown, coming from that side.
    fn turn_to(&mut self, id: u32, by: i32, ctx: &Ctx) -> bool {
        let shown = self.show(id, true, ctx);
        if let Some(d) = self.detail.as_mut().filter(|_| shown) {
            d.turn(by);
        }
        shown
    }

    /// What was begun is there again when this sender's is opened next.
    fn keep_draft(&mut self) {
        if let Some(d) = &mut self.detail {
            let text = d.reply.text();
            if !text.trim().is_empty() {
                self.drafts.insert(d.sender.clone(), text.to_string());
            }
            d.reply.keys.release();
        }
    }

    fn back(&mut self) {
        self.keep_draft();
        if let Some(d) = &mut self.detail {
            d.close();
        }
    }

    /// The newest of each sender that Windows knows, in the list's order.
    fn senders(&self) -> Vec<(Sender, u32)> {
        let newest = |v: &[&NotifItem]| v.iter().find(|i| !i.is_ours()).unwrap_or(&v[0]).id;
        self.store.by_sender().iter().map(|v| (sender(v[0]), newest(v))).collect()
    }

    fn go(&mut self, by: i32, ctx: &Ctx) -> bool {
        let Some(d) = &self.detail else { return false };
        let all = self.senders();
        let at = all.iter().position(|(w, _)| *w == d.sender);
        step(at, all.len(), by).filter(|to| Some(*to) != at).is_some_and(|to| self.turn_to(all[to].1, by, ctx))
    }

    /// Opens the app that sent `id`, there where it is about, and it is read:
    /// it leaves the list, as in Windows' notification centre (#73).
    fn open_app(&mut self, id: u32, ctx: &Ctx) {
        let known = self.store.items.iter().find(|i| i.id == id).map(|i| i.aumid.clone());
        let aumid = known.or_else(|| self.detail.as_ref().map(|d| d.sender.0.clone())).unwrap_or_default();
        if aumid.is_empty() {
            return;
        }
        // Windows forgets its words with the notification: only then.
        let done = self.listener.as_ref().map(Listener::dismisser);
        answer::open(id, aumid, move || {
            if let Some(d) = done.filter(|_| !is_ours(id)) {
                d(id);
            }
        });
        // Their calls are seen with it: the app shows them there.
        let who = self.store.items.iter().find(|i| i.id == id).map(sender);
        let calls: Vec<u32> = self.calls.iter().filter(|c| Some(sender(c)) == who).map(|c| c.id).collect();
        calls.into_iter().chain([id]).for_each(|id| self.forget(id));
        ctx.tx.send(AppEvent::CloseIsland);
    }

    fn send(&mut self, ctx: &Ctx) -> bool {
        let Some(d) = self.detail.as_mut().filter(|d| d.going != Going::Sending && !d.is_closing()) else { return false };
        let text = d.reply.text().trim().to_string();
        let (Some(id), Some((button, inputs))) = (d.newest(), d.toast.as_ref().and_then(|t| t.answer(&text))) else { return false };
        if text.is_empty() {
            return false;
        }
        self.sent.push(Sent { id, who: d.sender.clone(), app: d.app.clone(), text: Some(text.clone()), ids: d.ids() });
        d.said_ours(&text, now_unix_ms());
        answer::press(id, d.sender.clone(), button, inputs, ctx.tx.clone());
        true
    }

    /// Puts what is known of notification `id` on its page.
    fn found(&mut self, id: u32, found: &Found, ctx: &Ctx) -> bool {
        // Another may be shown by now.
        let Some(d) = self.detail.as_mut().filter(|d| !d.is_closing() && d.newest() == Some(id)) else { return false };
        d.found(found, ctx.dev);
        // Not from somebody in the middle of a sentence elsewhere: the rest of
        // it would go into the answer.
        if self.pointed.take() == Some(id) && d.can_answer() && !crate::taskbar::numkeys::typed_within(TYPING_MS) {
            d.reply.keys.focus_unasked(ctx.hwnd);
        }
        true
    }

    fn rings(&mut self, id: u32, found: &Found, ctx: &Ctx) {
        // Over before we knew.
        let Some(i) = self.store.items.iter().find(|i| i.id == id) else { return };
        self.popups.push(PopupKind::Call {
            id,
            app: i.app.clone(),
            who: headline(&i.title, &i.app).to_string(),
            aumid: i.aumid.clone(),
            face: detail::ready(&found.face, ctx.dev),
            buttons: found.toast.buttons.iter().enumerate().map(|(n, b)| (n, b.does)).collect(),
        });
        self.ringing.push((id, found.toast.clone()));
    }

    /// Button `n` of the call of notification `id`.
    fn pick_up(&mut self, id: u32, n: usize, ctx: &Ctx) -> bool {
        let Some(at) = self.ringing.iter().position(|(r, _)| *r == id) else { return false };
        let (_, toast) = self.ringing.remove(at);
        let (Some(i), Some(b)) = (self.store.items.iter().find(|i| i.id == id), toast.buttons.get(n)) else { return false };
        self.sent.push(Sent { id, who: sender(i), app: i.app.clone(), text: None, ids: vec![id] });
        answer::press(id, sender(i), b.clone(), toast.inputs(), ctx.tx.clone());
        ctx.tx.send(AppEvent::CallOver(id));
        true
    }

    /// Button `n` under the message of notification `id`.
    fn asked(&mut self, id: u32, n: usize, ctx: &Ctx) -> bool {
        let Some(at) = self.asking.iter().position(|(a, ..)| *a == id) else { return false };
        let (_, buttons, inputs) = self.asking.remove(at);
        let (Some(i), Some(b)) = (self.store.items.iter().find(|i| i.id == id), buttons.get(n)) else { return false };
        self.sent.push(Sent { id, who: sender(i), app: i.app.clone(), text: None, ids: vec![id] });
        answer::press(id, sender(i), b.clone(), inputs, ctx.tx.clone());
        true
    }

    /// The app took what was sent for notification `id`, or didn't.
    fn told(&mut self, id: u32, ok: bool) -> bool {
        let Some(at) = self.sent.iter().position(|s| s.id == id) else { return false };
        let sent = self.sent.remove(at);
        let shown = self.detail.as_mut().filter(|d| !d.is_closing() && d.sender == sent.who);
        let is_shown = shown.is_some();
        if let Some(d) = shown {
            d.told(ok);
        }
        if ok {
            // Read and dealt with, as after Windows' own banner. An answer stays
            // to be seen until one goes back.
            sent.ids.into_iter().for_each(|id| self.dismiss(id));
            if is_shown && sent.text.is_none() {
                self.back();
            }
        } else if !is_shown {
            // Left in the meantime: say so, and keep the words for next time.
            self.popups.push(PopupKind::not_taken(&sent.app));
            if let Some(text) = sent.text {
                self.drafts.entry(sent.who).or_insert(text);
            }
        }
        true
    }

    /// Calls the one shown, from their chat.
    fn dial(&mut self, video: bool, ctx: &Ctx) -> bool {
        let Some(d) = self.detail.as_ref().filter(|d| d.can_call()) else { return false };
        let Some(toast) = &d.toast else { return false };
        crate::popups::calls::dial(&d.sender.1, video, answer::opener(d.sender.0.clone(), toast));
        ctx.tx.send(AppEvent::CloseIsland);
        true
    }

    fn press(&mut self, n: usize, ctx: &Ctx) -> bool {
        let Some(d) = self.detail.as_mut().filter(|d| d.going != Going::Sending) else { return false };
        let Some(t) = &d.toast else { return false };
        let (Some(id), Some(b)) = (d.newest(), t.buttons.get(n).cloned()) else { return false };
        d.going = Going::Nothing;
        self.sent.push(Sent { id, who: d.sender.clone(), app: d.app.clone(), text: None, ids: vec![id] });
        answer::press(id, d.sender.clone(), b, t.inputs(), ctx.tx.clone());
        true
    }

    fn copy(&mut self, what: Copied, ctx: &Ctx) -> bool {
        let Some(d) = &mut self.detail else { return false };
        let Some(text) = (if what == Copied::Code { d.code() } else { Some(d.words()) }) else { return false };
        match crate::clipboard::watch::write(ctx.hwnd, crate::clipboard::watch::Payload::Text(&text.replace('\n', "\r\n"))) {
            Ok(()) => d.copied = Some((what, tick_ms())),
            Err(e) => crate::log::debug(&format!("copying a notification failed: {e}")),
        }
        true
    }

    fn dismiss_shown(&mut self, ctx: &Ctx) -> bool {
        let Some(d) = &self.detail else { return false };
        let (who, ids) = (d.sender.clone(), d.ids());
        let next = {
            let all = self.senders();
            let at = all.iter().position(|(w, _)| *w == who);
            step(at, all.len(), 1).filter(|to| Some(*to) != at).map(|to| all[to].1)
        };
        ids.into_iter().for_each(|id| self.dismiss(id));
        if let Some(d) = &mut self.detail {
            d.reply.set("");
        }
        self.drafts.remove(&who);
        if !next.is_some_and(|id| self.turn_to(id, 1, ctx)) {
            self.back();
        }
        true
    }

    fn mute(&mut self, app: &str) -> bool {
        let list = if is_muted(app, &self.muted) { muted_without(&self.muted, app) } else { muted_with(&self.muted, app) };
        if let Err(e) = crate::settings::edit::save_key("notifications", "muted_apps", &crate::settings::edit::toml_array(&list)) {
            crate::log::debug(&format!("mute failed: {e}"));
            return false;
        }
        self.muted = list;
        true
    }

    /// Out of our list; Windows' own is told by the caller.
    fn forget(&mut self, id: u32) {
        self.store.remove(id);
        self.calls.retain(|c| c.id != id);
        self.gone.insert(id);
        self.unread.remove(&id);
    }

    fn dismiss(&mut self, id: u32) {
        self.forget(id);
        if let Some(l) = self.listener.as_ref().filter(|_| !is_ours(id)) {
            l.dismiss(id);
        }
    }

    /// A card stands for all that its sender wrote.
    fn dismiss_card(&mut self, id: u32) {
        let all: Vec<u32> = self.store.by_sender().iter().find(|v| v[0].id == id).map_or_else(|| vec![id], |v| v.iter().map(|i| i.id).collect());
        all.into_iter().for_each(|id| self.dismiss(id));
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

    /// All of one sender, the newest first.
    fn draw_card(&self, p: &mut Painter, r: RectF, items: &[&NotifItem], now: i64, hits: &mut Vec<HitRegion>) {
        let it = items[0];
        let theme = p.theme.clone();
        // A card being swiped follows the pointer.
        let r = match self.swipe.filter(|s| s.id() == it.id) {
            Some(s) => RectF { x: r.x + s.offset(), ..r },
            None => r,
        };
        p.round_rect(r, 12.0, Rgba(theme.text.0, theme.text.1, theme.text.2, 0x12));
        hits.push(HitRegion { rect: r, action: Action::Notif(NotifAction::Show(it.id)), drag: false });
        // The app's own picture says who sent it (#24).
        let pic = RectF { x: r.x + 12.0, y: r.y + (r.h - APP_ICON) / 2.0, w: APP_ICON, h: APP_ICON };
        let app = crate::ui::app_icons::get(&it.aumid);
        match (self.faces.get(&sender(it)).and_then(Option::as_ref), app) {
            (Some(who), app) => {
                p.image(who, pic, APP_ICON / 2.0);
                if let Some(app) = app {
                    p.scaled_image(&app, RectF { x: pic.x + APP_ICON - APP_SMALL + 2.0, y: pic.y + APP_ICON - APP_SMALL + 2.0, w: APP_SMALL, h: APP_SMALL });
                }
            }
            (None, Some(app)) => p.scaled_image(&app, pic),
            (None, None) => p.icon(GLYPH_NOTE, pic, 16.0, theme.subtext),
        }
        let x = r.x + TEXT_X;
        let [mute, close] = card_buttons(r);
        // As wide as the words are: "now" is longer in other languages.
        let age = TextStyle { size: 11.0, color: theme.subtext, align: Align::Right, ..TextStyle::default() };
        let ago = relative_time(now, it.at_ms);
        let aw = p.text_width(&ago, &age).ceil() + 2.0;
        let at = RectF { x: mute.x - 6.0 - aw, y: r.y + 6.0, w: aw, h: 18.0 };
        p.text(&ago, at, &age);
        let title = TextStyle { size: 12.5, weight: 700, color: theme.text, ..TextStyle::default() };
        let who = headline(&it.title, &it.app);
        let room = at.x - 10.0 - x;
        let tw = (p.text_width(who, &title).ceil() + 2.0).min(room);
        p.text(who, RectF { x, y: r.y + 6.0, w: tw, h: 18.0 }, &title);
        // Beside the name: how many there are of theirs, and the app.
        let small = TextStyle { size: 11.0, color: theme.subtext, ..TextStyle::default() };
        let mut end = x + tw + 7.0;
        if items.len() > 1 {
            let n = items.len().to_string();
            let count = TextStyle { size: 10.5, weight: 700, align: Align::Center, ..small };
            let b = RectF { x: end, y: r.y + 8.0, w: (p.text_width(&n, &count).ceil() + 10.0).max(16.0), h: 15.0 };
            if b.x + b.w <= x + room {
                p.round_rect(b, b.h / 2.0, Rgba(theme.text.0, theme.text.1, theme.text.2, 0x20));
                p.text(&n, b, &count);
                end = b.x + b.w + 7.0;
            }
        }
        // Without words of its own, the app is named in their place.
        let bare = it.body.trim().is_empty() && who != it.app;
        if !bare && who != it.app && end + p.text_width(&it.app, &small).ceil() + 2.0 <= x + room {
            p.text(&it.app, RectF { x: end, y: r.y + 6.0, w: x + room - end, h: 18.0 }, &small);
        }
        // A call is no message: it has a sign of its own.
        let x = if it.is_ours() {
            p.icon(GLYPH_CALL, RectF { x, y: r.y + 25.0, w: 13.0, h: 17.0 }, 11.0, DANGER);
            x + 18.0
        } else {
            x
        };
        if let Some(l) = p.fitted(&if bare { it.app.clone() } else { it.body.replace('\n', " ") }, r.x + r.w - TEXT_END - x, BODY_H, &body_style(theme.subtext)) {
            p.draw_lines(&l, x, r.y + 25.0, theme.subtext);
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
        self.look_for_faces(ctx);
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
        self.keep_draft();
        self.detail = None;
        (self.clicked, self.opening) = (None, None);
    }

    fn has_news(&self) -> bool {
        !self.unread.is_empty()
    }

    fn full_island(&self) -> bool {
        self.detail.as_ref().is_some_and(|d| !d.is_gone())
    }

    /// While an answer is being written.
    fn holds_open(&self) -> bool {
        self.detail.as_ref().is_some_and(|d| d.reply.keys.has_keyboard() && !d.reply.text().is_empty())
    }

    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        // Only what this drawing shows can be pressed.
        self.cards.clear();
        if self.detail.as_ref().is_some_and(Detail::is_gone) {
            self.detail = None;
        }
        if self.detail.is_some() {
            let more = self.senders().len() > 1;
            if let Some(d) = &mut self.detail {
                let quiet = is_muted(&d.app, &self.muted);
                d.draw(p, area, now_unix_ms(), tick_ms(), more, quiet, hits);
            }
            return;
        }
        match self.access {
            Access::NoIdentity => {
                self.draw_message(p, RectF { h: area.h - 40.0, ..area }, tr("Notifications need your permission"), tr("Windows asks once; Skerrin then restarts"));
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
        let cards = self.store.by_sender();
        self.draw_head(p, RectF { h: HEAD_H, ..area }, self.store.items.len(), hits);
        let list = RectF { y: area.y + HEAD_H + 8.0, h: area.h - HEAD_H - 8.0, ..area };
        if cards.is_empty() && windows_settings::all_off() {
            return self.draw_all_off(p, list, hits);
        }
        if cards.is_empty() {
            return self.draw_message(p, list, tr("You're all caught up"), tr("New notifications from your apps show up here"));
        }
        let long = list_height(cards.len());
        self.scroll = self.scroll.clamp(0.0, (long - list.h).max(0.0));
        crate::ui::scroll::report(list, self.scroll, long, false, WHEEL_STEP);
        let now = now_unix_ms();
        p.push_clip(list);
        let mut y = list.y - self.scroll;
        for items in &cards {
            let r = RectF { x: list.x, y, w: list.w, h: ITEM_H };
            if let Some(seen) = shown_part(r, list) {
                self.draw_card(p, r, items, now, hits);
                self.cards.push(Card { id: items[0].id, whole: r, seen });
            }
            y += ITEM_H + GAP;
        }
        p.pop_clip();
        // Only the part in view takes clicks: a card scrolled halfway out lies
        // under "Clear all", which opened its app instead.
        hits.retain_mut(|h| {
            if !matches!(h.action, Action::Notif(NotifAction::Show(_) | NotifAction::Dismiss(_) | NotifAction::Mute(_))) {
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
            NotifAction::Show(id) => {
                self.clicked = Some((id, None, tick_ms()));
                return self.show(id, true, ctx);
            }
            NotifAction::Peek(id) => return self.show(id, false, ctx),
            NotifAction::Dismiss(id) => self.dismiss_card(id),
            NotifAction::Mute(id) => {
                let Some(app) = self.store.items.iter().find(|i| i.id == id).map(|i| i.app.clone()) else { return false };
                return self.mute(&app);
            }
            NotifAction::MuteShown => {
                let Some(app) = self.detail.as_ref().map(|d| d.app.clone()) else { return false };
                return self.mute(&app);
            }
            NotifAction::Words | NotifAction::Talk(_) => return false,
            NotifAction::Back => self.back(),
            NotifAction::Step(by) => return self.go(by, ctx),
            NotifAction::CopyText => return self.copy(Copied::Text, ctx),
            NotifAction::CopyCode => return self.copy(Copied::Code, ctx),
            NotifAction::DismissShown => return self.dismiss_shown(ctx),
            NotifAction::OpenApp => {
                if let Some(id) = self.detail.as_ref().and_then(Detail::newest) {
                    self.open_app(id, ctx);
                }
            }
            NotifAction::OpenLink => {
                if let Some(link) = self.detail.as_ref().and_then(Detail::link) {
                    crate::controls::system::open(&link);
                    ctx.tx.send(AppEvent::CloseIsland);
                }
            }
            NotifAction::Dial { video } => return self.dial(video, ctx),
            NotifAction::Press(n) => return self.press(n, ctx),
            NotifAction::Asked(id, n) => return self.asked(id, n, ctx),
            NotifAction::Ringing(id, n) => return self.pick_up(id, n, ctx),
            NotifAction::Send => return self.send(ctx),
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
                self.calls.clear();
                self.unread.clear();
                if let Some(l) = &self.listener {
                    l.dismiss_all();
                }
            }
        }
        true
    }

    fn on_right_click(&mut self, _a: &Action, _ctx: &mut Ctx) -> bool {
        let shown = self.detail.as_ref().is_some_and(|d| !d.is_closing());
        if shown {
            self.back();
        }
        shown
    }

    fn on_char(&mut self, c: char, ctx: &mut Ctx) -> bool {
        let Some(d) = self.detail.as_mut().filter(|d| !d.is_closing()) else { return false };
        let Some(line) = d.line().filter(|l| l.keys.active()) else { return false };
        match c {
            '\u{1b}' => false,
            // Shift and Enter begin a new line, as in every chat.
            '\r' if unsafe { GetKeyState(VK_SHIFT.0.into()) } >= 0 => self.send(ctx),
            _ => {
                line.on_char(c, ctx.hwnd);
                true
            }
        }
    }

    fn on_key(&mut self, key: VIRTUAL_KEY, ctx: &mut Ctx) -> bool {
        let Some(d) = self.detail.as_mut().filter(|d| !d.is_closing()) else { return false };
        match key {
            VK_ESCAPE => {
                self.back();
                true
            }
            VK_LEFT | VK_UP if d.reply.text().is_empty() => self.go(-1, ctx),
            VK_RIGHT | VK_DOWN if d.reply.text().is_empty() => self.go(1, ctx),
            _ => d.can_answer() && d.reply.on_key(key),
        }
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
                self.windows.clone_from(items);
                self.merge(ctx);
                true
            }
            AppEvent::CalledYou(call) if ctx.cfg.notifications.enabled => {
                self.called(call, ctx);
                true
            }
            AppEvent::Notif(News::Told { id, ok }) => self.told(*id, *ok),
            AppEvent::Notif(News::Found { id, found: Some(f) }) => self.found(*id, f, ctx),
            AppEvent::Notif(News::Elsewhere { id }) => {
                // It stays in the list: it hasn't been answered yet.
                self.sent.retain(|s| s.id != *id);
                ctx.tx.send(AppEvent::CloseIsland);
                false
            }
            AppEvent::Notif(News::Looks { id, face, buttons, inputs, .. }) => {
                if !buttons.is_empty() {
                    self.asking.retain(|(a, ..)| a != id);
                    self.asking.push((*id, buttons.clone(), inputs.clone()));
                    self.asking.drain(..self.asking.len().saturating_sub(POPPED_MOST));
                }
                let Some(who) = self.store.items.iter().find(|i| i.id == *id).map(sender) else { return false };
                let face = detail::ready(face, ctx.dev);
                // A later one without a picture doesn't take it away.
                if face.is_some() || !self.faces.contains_key(&who) {
                    self.faces.insert(who, face);
                }
                self.is_open
            }
            AppEvent::Notif(News::Rings { id, found }) => {
                self.rings(*id, found, ctx);
                false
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
        if let Some(d) = &self.detail {
            // Also the frame after the last, in which the list is back.
            return if d.moves() || d.is_closing() { Some(8) } else { Some(if d.copied.is_some() { ARMED_MS } else { AGES_MS }) };
        }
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
        match &mut self.detail {
            Some(d) => d.scroll = v,
            None => self.scroll = v,
        }
    }

    fn on_wheel(&mut self, delta: i32) -> bool {
        if let Some(d) = &mut self.detail {
            d.scroll -= delta as f32 / 120.0 * detail::WHEEL_STEP;
            return true;
        }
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
    fn on_press(&mut self, x: f32, y: f32, ctx: &mut Ctx) -> bool {
        self.pressed_at = (x, y);
        if let Some(d) = &mut self.detail {
            // The first click has opened it already, so a double click ends here.
            let within = u64::from(unsafe { GetDoubleClickTime() });
            let twice = self.clicked.take().filter(|(_, at, t)| is_double((*at, *t), ((x, y), tick_ms()), within));
            self.opening = twice.map(|(id, ..)| id);
            if self.opening.is_some() {
                return true;
            }
            let written = d.line().is_some_and(|l| l.press(x, y));
            if let Some(line) = d.line().filter(|_| written) {
                line.keys.focus(ctx.hwnd);
            }
            return written;
        }
        self.swipe = card_at(&self.cards, x, y).map(|c| Swipe::start(c.id, x, y, c.whole.w, self.scroll));
        self.swipe.is_some()
    }

    fn on_press_move(&mut self, x: f32, y: f32) {
        if let Some(d) = &mut self.detail {
            if self.opening.is_none() {
                if let Some(line) = d.line() {
                    line.drag(x, y);
                }
            }
            return;
        }
        if let Some(s) = &mut self.swipe {
            s.move_to(x, y);
            if let Some(to) = s.scroll() {
                self.scroll = to;
            }
        }
    }

    fn on_press_end(&mut self, let_go: bool, ctx: &mut Ctx) -> bool {
        if let Some(id) = self.opening.take() {
            if let_go {
                self.open_app(id, ctx);
            }
            return true;
        }
        let Some(s) = self.swipe.take() else { return false };
        if let_go {
            match s.end() {
                Lift::Tap(id) => {
                    self.clicked = Some((id, Some(self.pressed_at), tick_ms()));
                    self.show(id, true, ctx);
                }
                Lift::Dismiss(id) => self.dismiss_card(id),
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

    fn who_called(who: &str) -> WindowCall {
        WindowCall { id: 1 << 31, who: who.into(), video: false, face: None }
    }

    #[test]
    fn a_call_nobody_took_is_in_the_callers_card_until_it_is_seen_to() {
        let _ui = crate::ui_thread();
        with_panel(|p, ctx| {
            let wrote = NotifItem { aumid: calls::APP_ID.into(), app: calls::APP.into(), title: "Anna".into(), body: "Lunch?".into(), ..n(5, "") };
            p.windows = vec![wrote.clone()];
            p.merge(ctx);
            p.called(&who_called("Anna"), ctx);
            let cards = p.store.by_sender();
            assert_eq!((cards.len(), cards[0].len(), cards[0][0].body.as_str()), (1, 2, "Called you"));
            assert_eq!(p.unread.len(), 1);
            assert!(matches!(&p.popups[..], [PopupKind::Notification { title, body, .. }] if title == "Anna" && body == "Called you"));
            // Windows' next list knows nothing of it, and it stays, without
            // popping up again.
            p.popups.clear();
            p.windows = vec![wrote];
            p.merge(ctx);
            assert_eq!((p.store.items.len(), p.popups.len()), (2, 0));
            // Her message is what can be answered.
            let all: Vec<&NotifItem> = p.store.items.iter().collect();
            assert_eq!(Detail::new(&all).unwrap().newest(), Some(5));
            assert_eq!(p.senders()[0].1, 5);
            let id = p.calls[0].id;
            p.dismiss_card(id);
            p.merge(ctx);
            assert!(p.store.items.is_empty() && p.calls.is_empty(), "gone, also from the next list");
        });
    }

    #[test]
    fn opening_the_app_deals_with_the_callers_calls_and_nobody_elses() {
        let _ui = crate::ui_thread();
        with_panel(|p, ctx| {
            p.primed = true;
            for who in ["Anna", "Ben", "Anna"] {
                p.called(&who_called(who), ctx);
            }
            let anna = p.calls[2].id;
            assert!(is_ours(anna) && !is_ours(5) && !is_ours(1 << 31 | 7));
            let who = sender(&p.calls[2]);
            assert_eq!(p.store.by_sender().len(), 2);
            let hers: Vec<u32> = p.calls.iter().filter(|c| sender(c) == who).map(|c| c.id).collect();
            hers.into_iter().for_each(|id| p.forget(id));
            assert_eq!(p.calls.iter().map(|c| c.title.as_str()).collect::<Vec<_>>(), ["Ben"]);
        });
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
    fn a_click_shows_one_in_full_and_a_second_opens_its_app() {
        let first = (Some((10.0, 10.0)), 1000);
        assert!(is_double(first, ((12.0, 9.0), 1300), 500));
        assert!(!is_double(first, ((12.0, 9.0), 1600), 500), "too late: a click of its own");
        assert!(!is_double(first, ((40.0, 9.0), 1300), 500), "somewhere else");
        assert!(is_double((None, 1000), ((300.0, 200.0), 1300), 500), "the island unfolded under the pointer");
    }

    #[test]
    fn the_arrows_go_round_the_senders() {
        assert_eq!((step(Some(0), 3, 1), step(Some(2), 3, 1), step(Some(0), 3, -1)), (Some(1), Some(0), Some(2)));
        assert_eq!((step(None, 3, 1), step(None, 0, 1)), (Some(0), None), "what was shown is gone from the list");
    }

    #[test]
    fn one_shown_fills_the_island_with_all_of_its_sender_until_escape() {
        let _ui = crate::ui_thread();
        with_panel(|panel, ctx| {
            panel.take_list(&[n(1, "Mail"), n(2, "Mail"), n(3, "Chat")], ctx);
            assert!(panel.show(1, true, ctx) && panel.full_island());
            assert_eq!(panel.detail.as_ref().unwrap().ids(), panel.store.items.iter().filter(|i| i.aumid == panel.store.items.iter().find(|i| i.id == 1).unwrap().aumid).map(|i| i.id).collect::<Vec<_>>());
            assert!(!panel.show(9, true, ctx), "gone meanwhile");
            assert!(panel.on_key(VK_ESCAPE, ctx));
            assert!(panel.detail.as_ref().is_none_or(Detail::is_closing));
        });
    }

    fn found(xml: &str) -> Box<Found> {
        Box::new(Found { toast: super::super::toast::read(xml).unwrap(), face: Some((1, 1, vec![9, 9, 9, 255])), picture: None })
    }

    #[test]
    fn what_windows_knows_of_the_shown_one_gives_it_a_line_to_answer_in() {
        let _ui = crate::ui_thread();
        with_panel(|panel, ctx| {
            panel.take_list(&[n(1, "Mail"), NotifItem { title: "Someone else".into(), ..n(2, "Chat") }], ctx);
            panel.show(1, true, ctx);
            assert!(!panel.detail.as_ref().unwrap().can_answer());
            let xml = "<toast><visual/><actions><input id='a' type='text'/><action content='Send' arguments='r' hint-inputId='a'/></actions></toast>";
            let news = |id| AppEvent::Notif(News::Found { id, found: Some(found(xml)) });
            assert!(!panel.on_event(&news(2), ctx), "not the one shown");
            assert!(!panel.detail.as_ref().unwrap().can_answer());
            assert!(panel.on_event(&news(1), ctx), "drawn again");
            assert!(panel.detail.as_ref().unwrap().can_answer());
        });
    }

    #[test]
    fn a_call_pops_up_and_is_forgotten_when_it_stops_ringing() {
        let _ui = crate::ui_thread();
        with_panel(|panel, ctx| {
            panel.take_list(&[n(1, "Chat")], ctx);
            let xml = "<toast scenario='incomingCall'><visual/><actions><action content='No' arguments='decline'/></actions></toast>";
            let news = |id| AppEvent::Notif(News::Rings { id, found: found(xml) });
            panel.on_event(&news(5), ctx);
            assert!(panel.popups.is_empty(), "over before we knew");
            panel.on_event(&news(1), ctx);
            assert!(matches!(&panel.popups[..], [k] if k.is_call_of(1)));
            assert!(!panel.pick_up(1, 7, ctx) && panel.sent.is_empty(), "no such button");
            panel.on_event(&news(1), ctx);
            panel.take_list(&[n(2, "Chat")], ctx);
            assert!(panel.ringing.is_empty(), "nothing left to pick up");
        });
    }

    #[test]
    fn a_clicked_popup_opens_its_sender_though_the_app_has_changed_it() {
        let _ui = crate::ui_thread();
        with_panel(|panel, ctx| {
            panel.take_list(&[n(1, "Chat")], ctx);
            panel.take_list(&[n(1, "Chat"), n(2, "Chat")], ctx);
            // The app put a third in the place of the second.
            panel.take_list(&[n(1, "Chat"), n(3, "Chat")], ctx);
            assert!(panel.show(2, true, ctx), "not the list");
            assert_eq!(panel.detail.as_ref().unwrap().newest(), Some(3));
        });
    }

    #[test]
    fn an_answer_that_fails_after_leaving_is_told_and_its_words_are_kept() {
        let _ui = crate::ui_thread();
        with_panel(|panel, ctx| {
            panel.take_list(&[n(1, "Mail")], ctx);
            let who = sender(&panel.store.items[0]);
            let sent = |text: Option<&str>| Sent { id: 1, ids: vec![1], who: who.clone(), app: "Mail".into(), text: text.map(Into::into) };
            panel.sent.push(sent(Some("On my way")));
            assert!(panel.told(1, false));
            assert_eq!(panel.popups.last(), Some(&PopupKind::not_taken("Mail")));
            assert_eq!(panel.store.items.len(), 1, "still to be answered");
            assert!(panel.show(1, true, ctx));
            assert_eq!(panel.detail.as_ref().unwrap().reply.text(), "On my way");
            panel.sent.push(sent(Some("On my way")));
            assert!(panel.told(1, true));
            assert!(panel.store.items.is_empty(), "dealt with");
            assert!(!panel.told(1, true), "told once");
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
        assert_eq!(headline("t", "Mail"), "t");
        assert_eq!(headline("", "Mail"), "Mail");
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
    fn three_cards_fit_the_tab_as_it_is_at_first() {
        assert_eq!((list_height(0), list_height(1)), (0.0, ITEM_H));
        let area = crate::config::Config::default().island.expanded_h - crate::ui::tabs::TAB_ROW_HEIGHT - 6.0 - 16.0;
        assert!(list_height(3) <= area - HEAD_H - 8.0);
    }

    #[test]
    fn closing_a_card_closes_all_of_its_sender_and_nobody_elses() {
        let _ui = crate::ui_thread();
        with_panel(|panel, ctx| {
            let from = |id, who: &str| NotifItem { title: who.into(), ..n(id, "Chat") };
            panel.take_list(&[from(1, "Anna"), from(2, "Mira"), from(3, "Anna")], ctx);
            panel.on_action(&Action::Notif(NotifAction::Dismiss(3)), ctx);
            assert_eq!(panel.store.items.iter().map(|i| i.id).collect::<Vec<_>>(), [2]);
        });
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
    fn picture_notification_in_full() {
        let now = now_unix_ms();
        let item = |id, app: &str, title: &str, body: &str, ago: i64| NotifItem { title: title.into(), body: body.into(), at_ms: now - ago * 60_000, ..n(id, app) };
        let xml = r#"<toast><visual/><actions><input id="a" type="text" placeHolderContent="Type a message"/><action content="Send" arguments="r" hint-inputId="a"/><action content="Like" arguments="l"/></actions></toast>"#;
        let long = "This goes on for a good while, so that it needs more than one line, and then a few more. ".repeat(9);
        let shots: [(&str, Vec<NotifItem>, Option<&str>, &str, bool); 6] = [
            ("chat", vec![item(1, "Chat", "Anna", "Are we still on for lunch?", 9), item(2, "Chat", "Anna", "I could be at the lighthouse at one, if the bus is on time for once. Bring the book!", 2)], Some(xml), "", true),
            ("writing", vec![item(1, "Chat", "Anna", "Are we still on for lunch?", 9)], Some(xml), "Yes! At one, by the door.\nI'll bring the book, and the umbrella you left here last week, before I forget it", false),
            ("code", vec![item(1, "Mail", "Sign in", "Your code is 481 920. It is good for ten minutes. https://example.com/help", 0)], None, "", false),
            ("long", vec![item(1, "An app with a long name", "A title that goes on and on until there is no room left for it at all, however wide", &long, 300)], None, "", false),
            ("bare", vec![item(1, "Calendar", "Dentist", "", 60)], None, "", false),
            ("failed", vec![item(1, "Chat", "Anna", "Lunch?", 1)], Some(xml), "Yes", true),
        ];
        for (name, items, xml, begun, ours) in shots {
            let (tx, _rx) = crate::events::EventSender::new(Default::default());
            let mut panel = NotifPanel::new(&tx);
            panel.access = Access::Allowed;
            let mut d = Detail::new(&items.iter().collect::<Vec<_>>()).unwrap().already_open();
            d.toast = xml.and_then(super::super::toast::read);
            if name == "chat" {
                d.sender.0 = format!("{}x!App", super::super::toast::WHATSAPP);
                d.toast.as_mut().unwrap().launch = "tag=123456789%40lid".into();
            }
            d.reply.set(begun);
            if name == "failed" {
                d.going = Going::Failed;
            } else if ours {
                d.said_ours("On my way", now);
                d.told(true);
            }
            panel.store.items = items;
            panel.store.items.push(item(8, "Mail", "Another", "Hello", 5));
            panel.detail = Some(d);
            let w = std::env::var("NP_WIDTH").ok().and_then(|w| w.parse().ok()).unwrap_or(560.0) - 24.0;
            crate::ui::painter::shot::take(&format!("notif-full-{name}"), w as u32, 260, |p| panel.draw(p, RectF { x: 0.0, y: 0.0, w, h: 260.0 }, &mut Vec::new()));
        }
    }

    /// Calls nobody took: in the list, on the caller's page, and as they come.
    #[test]
    #[ignore = "pictures to look at"]
    fn picture_calls_nobody_took() {
        use crate::ui::painter::shot;
        let _ui = crate::ui_thread();
        with_panel(|p, ctx| {
            let wrote = |id, title: &str, body: &str, ago: i64| NotifItem { id, aumid: calls::APP_ID.into(), app: calls::APP.into(), title: title.into(), body: body.into(), at_ms: now_unix_ms() - ago * 60_000 };
            p.windows = vec![wrote(1, "Anna", "Are we still on for lunch?", 25), wrote(2, "Ben", "See you there", 90)];
            p.merge(ctx);
            p.called(&WindowCall { video: true, ..who_called("Mira") }, ctx);
            p.called(&who_called("Anna"), ctx);
            shot::tab_as("tab-calls", PanelId::Notifications, |c, area, hits| p.draw(c, area, hits));
            let all: Vec<NotifItem> = p.store.items.iter().filter(|i| i.title == "Anna").cloned().collect();
            p.detail = Some(Detail::new(&all.iter().collect::<Vec<_>>()).unwrap().already_open());
            shot::tab_as("tab-calls-page", PanelId::Notifications, |c, area, hits| p.draw(c, area, hits));
            let k = p.popups.pop().unwrap();
            shot::take("calls-popup", 400, 72, |c| crate::popups::draw(c, RectF { x: 0.0, y: 0.0, w: 400.0, h: 72.0 }, &k, 0, &mut Vec::new()));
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
            item(1, "Chat", "A title that goes on and on until there is no room left for it on the card, however wide", "One line is shown of a long message, and the rest of it ends in dots: a click shows all of it, and what else the same sender has written."),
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
        crate::ui::painter::shot::tab_as("tab-notif-plain", PanelId::Notifications, |p, area, hits| panel.draw(p, area, hits));
        // With people: their pictures, and several of one together.
        panel.store.items = vec![
            item(1, "Chat", "Anna", "Bring the book!"),
            item(2, "Chat", "Anna", "Are we still on for lunch?"),
            item(3, "Mail", "Your tickets for Saturday", "Two seats, row F. Doors open at 19:30."),
            item(4, "Chat", "Mira", "The guest house has a room left, shall I take it for the two nights we talked about?"),
            item(5, "Chat", "Book club", "Shall we take the one about the lighthouse next?"),
        ];
        crate::ui::painter::shot::tab(PanelId::Notifications, |p, area, hits| {
            for (i, who) in ["Anna", "Mira", "Book club"].into_iter().enumerate() {
                let face = crate::ui::painter::shot::landscape(p, 88, 88, i);
                panel.faces.insert((String::new(), who.into()), Some(face));
            }
            panel.draw(p, area, hits);
        });
    }
}
