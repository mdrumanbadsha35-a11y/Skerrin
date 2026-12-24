//! Calls that ring in a window of the app's own, as WhatsApp's do, with no
//! notification to answer them by.
//!
//! The window tells screen readers what is in it (UI Automation), and takes
//! their presses. That is how it is read and answered here: the pointer isn't
//! moved, and the window stays as it is. It is known by its shape, not by its
//! words, which are in the user's language. If an update changes that shape,
//! nothing comes up here, and the app's own window rings as before.
//!
//! One window does for the whole call: it rings, grows when answered, and goes
//! when the call is over. While the island shows the call, that window is kept
//! below every screen, and only then: whenever the island can't show it, the
//! window is brought back.

use std::cell::Cell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleBitmap, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SelectObject,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::{AudioSessionStateExpired, DEVICE_STATE_ACTIVE, IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator, MMDeviceEnumerator, eRender};
use windows::Win32::System::Com::{CLSCTX_ALL, CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Accessibility::{
    CUIAutomation8, HWINEVENTHOOK, PropertyConditionFlags_MatchSubstring, IUIAutomation2, IUIAutomationElement, IUIAutomationInvokePattern, IUIAutomationTogglePattern, SetWinEventHook, TreeScope_Descendants, UIA_AutomationIdPropertyId,
    UIA_BoundingRectanglePropertyId, UIA_ButtonControlTypeId, UIA_ControlTypePropertyId, UIA_InvokePatternId, UIA_NamePropertyId, UIA_TextControlTypeId, UIA_TogglePatternId, UnhookWinEvent,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, EVENT_OBJECT_SHOW, FindWindowExW, GW_HWNDNEXT, GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GetCursorPos, GetForegroundWindow, GetSystemMetrics, GetWindow, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, SW_HIDE, SW_SHOWMINNOACTIVE, ShowWindowAsync, LWA_ALPHA, OBJID_WINDOW,
    PW_RENDERFULLCONTENT, SM_CXSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN, SM_YVIRTUALSCREEN, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetForegroundWindow, SetLayeredWindowAttributes,
    SetWindowLongPtrW, SetWindowPos, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WS_EX_LAYERED, WS_MINIMIZEBOX,
};
use windows::core::{HSTRING, Interface, PCWSTR};

use crate::events::{AppEvent, EventSender};
use crate::log;
use crate::notifications::answer::Pixels;
use crate::notifications::toast::{Does, does};

const PROGRAM: &str = "WhatsApp.Root.exe";
const CLASS: &str = "WinUIDesktopWin32WindowClass";
/// The little windows its tooltips come in.
const TIP_CLASS: &str = "Microsoft.UI.Content.PopupWindowSiteBridge";
pub const APP: &str = "WhatsApp";
/// For its picture.
pub const APP_ID: &str = "5319275A.WhatsAppDesktop_cv1g1gvanyjgm!App";

/// The ringing window is about 440 DIP each way. The one with the chats has
/// the same class; it is never read.
const MOST_DIP: i32 = 700;
/// How long a new window may take to show that it rings, and how often it is
/// looked at.
const FILLS_MS: u64 = 5000;
const FILLS_LOOK_MS: u64 = 40;
/// A window that may ring isn't seen until the banner is there instead; and no
/// longer than this without one, so that no call goes by unseen.
const HUSH_MS: u64 = 700;
const LOOK_MS: u64 = 250;
/// An app that rings longer has forgotten to stop.
const RINGS_MS: u64 = 90_000;
/// How long the app has to react to a press.
const REACTS_MS: u64 = 2500;
/// The answered window grows and puts itself in the middle: so long it is
/// looked at closely, and sent back each time.
const GROWS_MS: u64 = 6000;
/// How long after a press in a window that is away something may still show.
const STIRS_MS: u64 = 2500;
const CLOSELY_MS: u64 = 4;
const SENT_MS: u64 = 12;
const CLEAR_TRIES: u32 = 12;
/// So many looks without a window, and the call is over.
const GONE_LOOKS: u32 = 4;
/// Every so many looks, what the window shows is looked at too.
const PAGE_LOOKS: u32 = 8;
/// How long the app may take to bring up its chats, and how often that is
/// looked for.
const SCENE_MS: u64 = 2500;
const SCENE_LOOK_MS: u64 = 25;
/// How often the keyboard is given back while it keeps being taken.
const FOCUS_MS: u64 = 60;
/// After the ringing, how long until the call counts as answered without the
/// window saying since when, and until a window that says nothing comes back.
/// How long WhatsApp may take to open a chat, when it has to start too, and then
/// to call from it.
const OPENS_MS: u64 = 20_000;
const TURNS_MS: u64 = 700;
const CALLS_MS: u64 = 6000;
const CHAT_LOOK_MS: u64 = 150;
/// The row above a chat has six parts, or a few more.
const ROW_MOST: usize = 14;
/// How often a name is looked at on the page, and how far above it the row is.
const NAMES_MOST: i32 = 30;
const ROW_ABOVE: usize = 4;
const PAGE_CLASS: &str = "Chrome_WidgetWin_1";
const PICKED_UP_MS: u64 = 3000;
const SILENT_MS: u64 = 15_000;
/// How often the voice is measured, and how often its source is looked for.
const VOICE_MS: u64 = 40;
const FIND_VOICE: Duration = Duration::from_secs(2);
/// A window that hangs is given up on.
const PATIENCE_MS: u32 = 1500;
const PARTS_MOST: i32 = 200;

/// Numbers of calls in a window are apart from those of notifications, which
/// Windows counts up from one.
const IN_WINDOW: u32 = 1 << 31;

/// Somebody calls.
#[derive(Debug)]
pub struct WindowCall {
    pub id: u32,
    pub who: String,
    pub video: bool,
    pub face: Option<Pixels>,
}

/// A call that is going on.
#[derive(Debug)]
pub struct Talk {
    pub id: u32,
    pub who: String,
    pub face: Option<Pixels>,
    /// How long it has been going on.
    pub secs: u64,
}

/// WhatsApp's own names for the parts of a call, in every language.
const HANG_UP: &str = "NewEndCallButton";
/// In the large window, and in the small one it becomes when minimised.
const MICROPHONE: [&str; 2] = ["NewMicMuteButton", "MicMuteButton"];
/// Of the small window: back to the large one, which alone can hang up.
const ENLARGE: &str = "Close";
/// While it rings: who calls, their picture, and the words on its buttons. A
/// group's call isn't accepted but opened, and one joins in the window.
const RING_WHO: &str = "ConvoName";
const RING_FACE: &str = "AvatarPicture";
const RING_ACCEPT: &str = "AcceptCallButtonText";
const RING_OPEN: &str = "OpenButtonText";
const RING_IGNORE: &str = "IgnoreButtonText";
/// Only a video call has it while it rings.
const RING_CAMERA: &str = "VideoMuteButton";
/// "Ringing…", then how long it has lasted.
const STATUS: &str = "CallStatusText";
const CALLER: &str = "CallerTextBlock";
const MOST_NAMES: [&str; 3] = [HANG_UP, CALLER, "ParticipantList"];

thread_local! {
    static HOOK: Cell<Option<HWINEVENTHOOK>> = const { Cell::new(None) };
    static TELL: std::cell::RefCell<Option<EventSender>> = const { std::cell::RefCell::new(None) };
}

/// A window being looked at.
#[derive(Default)]
struct Seen {
    h: isize,
    /// Its buttons to answer and to decline: off the screen the shape that
    /// told them apart can't be measured.
    keys: Option<(Key, Key)>,
    /// Answered, its window is needed: to see somebody, or to join a group.
    video: bool,
    /// Its page shows a face and a name, not a film.
    voice: bool,
    away: bool,
    /// See-through too: the window comes back by itself for a moment when it
    /// changes, and would flash.
    clear: bool,
    /// How often that was asked for: some windows refuse it.
    clear_tries: u32,
    /// When it was last sent away: not again before it can have gone.
    sent: Option<Instant>,
    /// The window that was in front before this one came.
    before: isize,
    /// When it was answered here.
    answered: Option<Instant>,
    /// It was declined here.
    declined: bool,
    /// Something is being done in it.
    busy: bool,
    /// Whether the microphone is to be off, wished for and not yet done.
    wish: Option<bool>,
    /// How it all stood a moment ago.
    scene: Scene,
    /// What the microphone's button is called while the microphone is on.
    microphone: Option<String>,
}

type Key = (String, String);

/// How the app's windows with the chats stood, and which window was in front:
/// when a call begins or ends, the app brings the chats up unasked.
#[derive(Clone, Default)]
struct Scene {
    chats: Vec<(isize, Stood)>,
    front: isize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stood {
    Hidden,
    Minimised,
    Open,
}

fn stands(h: HWND) -> Stood {
    unsafe {
        if !IsWindowVisible(h).as_bool() {
            Stood::Hidden
        } else if IsIconic(h).as_bool() {
            Stood::Minimised
        } else {
            Stood::Open
        }
    }
}

fn scene() -> Scene {
    let mut chats = Vec::new();
    let mut at = None;
    for _ in 0..64 {
        let Ok(h) = (unsafe { FindWindowExW(None, at, &HSTRING::from(CLASS), None) }) else { break };
        at = Some(h);
        if of_program(h) && has_page(h) {
            chats.push((h.0 as isize, stands(h)));
        }
    }
    Scene { chats, front: unsafe { GetForegroundWindow() }.0 as isize }
}

/// What to do with a window of chats that stood like `was` and now like `is`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Put {
    Leave,
    Hide,
    Minimise,
    /// Only what was in front goes there again.
    Behind,
}

fn put_as_it_was(was: Stood, is: Stood, in_front: bool, was_in_front: bool) -> Put {
    match (was, is) {
        (Stood::Hidden, Stood::Open) => Put::Hide,
        (Stood::Minimised, Stood::Open) => Put::Minimise,
        (Stood::Open, Stood::Open) if in_front && !was_in_front => Put::Behind,
        _ => Put::Leave,
    }
}

/// For a moment, puts the chats back as they were each time the app brings them
/// up: once for each window, as the user may want them right after.
fn keep_scene(was: Scene) {
    crate::net::spawn("call", move || {
        let until = Instant::now() + Duration::from_millis(SCENE_MS);
        let mut left = was.chats.clone();
        while Instant::now() < until && !left.is_empty() {
            std::thread::sleep(Duration::from_millis(SCENE_LOOK_MS));
            let front = unsafe { GetForegroundWindow() }.0 as isize;
            left.retain(|(h, stood)| {
                let w = HWND(*h as *mut _);
                let what = put_as_it_was(*stood, stands(w), front == *h, was.front == *h);
                unsafe {
                    match what {
                        Put::Leave => return true,
                        Put::Hide => _ = ShowWindowAsync(w, SW_HIDE),
                        Put::Minimise => _ = ShowWindowAsync(w, SW_SHOWMINNOACTIVE),
                        Put::Behind => {}
                    }
                }
                if front == *h && was.front != 0 && unsafe { IsWindow(Some(HWND(was.front as *mut _))) }.as_bool() {
                    crate::taskbar::winwatch::bring_forward(was.front);
                }
                false
            });
        }
    });
}

static SEEN: Mutex<Vec<Seen>> = Mutex::new(Vec::new());

fn with<R>(h: HWND, f: impl FnOnce(&mut Seen) -> R) -> Option<R> {
    SEEN.lock().ok()?.iter_mut().find(|s| s.h == h.0 as isize).map(f)
}

/// The call whose voice is wanted (0: none), and whether anybody sees it move.
static VOICE_OF: AtomicU32 = AtomicU32::new(0);
static VOICE_SEEN: AtomicBool = AtomicBool::new(false);
/// Whether the island is there to show a call.
static ISLAND_SHOWS: AtomicBool = AtomicBool::new(false);

pub fn island_shows(on: bool) {
    ISLAND_SHOWS.store(on, Ordering::Relaxed);
}

pub fn voice_is_seen(on: bool) {
    VOICE_SEEN.store(on, Ordering::Relaxed);
}

/// From now on calls are noticed, or no longer.
pub fn set(on: bool, tx: &EventSender) {
    if HOOK.get().is_some() == on {
        return;
    }
    if !on {
        if let Some(h) = HOOK.take() {
            unsafe {
                let _ = UnhookWinEvent(h);
            }
        }
        TELL.set(None);
        let_go();
        return;
    }
    let h = unsafe { SetWinEventHook(EVENT_OBJECT_SHOW, EVENT_OBJECT_SHOW, None, Some(on_show), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS) };
    HOOK.set((!h.is_invalid()).then_some(h));
    TELL.set(Some(tx.clone()));
    // One left behind when this app ended badly, or a call going on already.
    let mut at = None;
    for _ in 0..64 {
        let Ok(h) = (unsafe { FindWindowExW(None, at, &HSTRING::from(CLASS), None) }) else { break };
        at = Some(h);
        if of_program(h) && is_up(h) {
            if is_below(h) {
                set_clear(h, false);
                centre(h);
            }
            look_at(h, tx.clone());
        }
    }
}

/// Below every screen, where a window still works and can be read.
fn out_of_sight() -> i32 {
    unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) + GetSystemMetrics(SM_CYVIRTUALSCREEN) + 200 }
}

fn is_below(h: HWND) -> bool {
    let mut r = RECT::default();
    unsafe { GetWindowRect(h, &mut r) }.is_ok() && r.top >= out_of_sight() - 200
}

fn put(h: HWND, x: i32, y: i32) {
    // Asked, not waited for: the other app may be busy.
    let how = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;
    if let Err(e) = unsafe { SetWindowPos(h, None, x, y, 0, 0, how) } {
        log::debug(&format!("call: its window stays where it is: {e}"));
    }
}

/// Makes the window see-through, or as it was.
fn set_clear(h: HWND, on: bool) {
    unsafe {
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
        let layered = WS_EX_LAYERED.0 as isize;
        if on {
            if ex & layered == 0 {
                SetWindowLongPtrW(h, GWL_EXSTYLE, ex | layered);
            }
            let _ = SetLayeredWindowAttributes(h, COLORREF(0), 0, LWA_ALPHA);
        } else if ex & layered != 0 {
            let _ = SetLayeredWindowAttributes(h, COLORREF(0), 255, LWA_ALPHA);
            SetWindowLongPtrW(h, GWL_EXSTYLE, ex & !layered);
        }
    }
}

fn is_clear(h: HWND) -> bool {
    unsafe { GetWindowLongPtrW(h, GWL_EXSTYLE) & WS_EX_LAYERED.0 as isize != 0 }
}

fn centre(h: HWND) {
    let mut r = RECT::default();
    let screen = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    if unsafe { GetWindowRect(h, &mut r) }.is_ok() {
        put(h, ((screen.0 - wide(r)) / 2).max(0), ((screen.1 - high(r)) / 2).max(0));
    }
}

/// The island shows call `id`: its window needn't.
pub fn put_away(id: u32) {
    if let Some(h) = window_of(id) {
        // Once its buttons are known by name, and not by place alone.
        if with(h, |s| s.away = s.keys.is_some()).is_some() {
            let h = h.0 as isize;
            // The other app answers this in its own time: not waited for here.
            crate::net::spawn("call", move || {
                let h = HWND(h as *mut _);
                keep_away(h);
                give_focus_back(h);
            });
        }
    }
}

/// A button pressed in a window that is away shows its tooltip all the same,
/// and Windows puts that on the screen: it is sent after its window.
fn tips(h: HWND, away: bool) {
    for tip in windows_of(TIP_CLASS).into_iter().filter(|t| unsafe { GetWindow(*t, GW_OWNER) }.is_ok_and(|o| o == h)) {
        if away && !is_clear(tip) {
            set_clear(tip, true);
        }
        if away && !is_below(tip) {
            put(tip, 0, out_of_sight());
        }
        if !away && is_clear(tip) {
            set_clear(tip, false);
        }
    }
}

fn keep_away(h: HWND) {
    if with(h, |s| s.away) != Some(true) {
        return;
    }
    tips(h, true);
    // Before it is moved, and again when the app has made its style anew.
    let may = |s: &mut Seen| {
        s.clear_tries += 1;
        s.clear = true;
        s.clear_tries <= CLEAR_TRIES
    };
    if !is_clear(h) && with(h, may) == Some(true) {
        set_clear(h, true);
    }
    let due = |s: &mut Seen| {
        let due = s.sent.is_none_or(|t| t.elapsed() > Duration::from_millis(SENT_MS));
        if due {
            s.sent = Some(Instant::now());
        }
        due
    };
    if !is_below(h) && !unsafe { IsIconic(h) }.as_bool() && with(h, due) == Some(true) {
        put(h, 0, out_of_sight());
    }
}

/// The island no longer shows it.
pub fn bring_back(id: u32) {
    if let Some(h) = window_of(id) {
        back(h);
    }
}

fn back(h: HWND) {
    if with(h, |s| std::mem::take(&mut s.away)) == Some(true) {
        centre(h);
        tips(h, false);
    }
    if with(h, |s| std::mem::take(&mut s.clear)) == Some(true) {
        set_clear(h, false);
    }
}

/// All of them, as this app ends or pauses.
pub fn let_go() {
    let all: Vec<isize> = SEEN.lock().map(|s| s.iter().map(|s| s.h).collect()).unwrap_or_default();
    all.into_iter().for_each(|h| back(HWND(h as *mut _)));
}

/// Whether call `id` rings in a window, not as a notification.
pub fn in_window(id: u32) -> bool {
    id & IN_WINDOW != 0
}

fn id_of(h: HWND) -> u32 {
    h.0 as usize as u32 | IN_WINDOW
}

fn window_of(id: u32) -> Option<HWND> {
    let all = SEEN.lock().ok()?;
    all.iter().map(|s| HWND(s.h as *mut _)).find(|h| id_of(*h) == id)
}

/// Calls `who` from their chat in WhatsApp, by the button a hand would press:
/// its link for calls (`whatsapp://newcall`) asks and then calls nobody.
/// `open`: brings up that chat, and says whether the app was told.
pub fn dial(who: &str, video: bool, open: impl FnOnce() -> bool + Send + 'static) {
    let was = scene();
    let up = call_windows();
    let who = who.to_string();
    crate::net::spawn("call", move || {
        let Some(reader) = Reader::new() else { return };
        if !open() {
            return;
        }
        let Some(button) = wait_for_chat(&reader, &who, video) else {
            // Their chat is open now, with the button in it.
            log::debug("call: the chat's button wasn't found");
            return;
        };
        // Once only: a second press could end what the first began.
        press_button(&button);
        // The chats came up for this. They stay when no call follows, as they
        // say why.
        let until = Instant::now() + Duration::from_millis(CALLS_MS);
        while Instant::now() < until {
            std::thread::sleep(Duration::from_millis(CHAT_LOOK_MS));
            if call_windows().iter().any(|h| !up.contains(h)) {
                keep_scene(was);
                return;
            }
        }
    });
}

/// The app's windows that are up and have no chats: those of calls.
fn call_windows() -> Vec<isize> {
    let mine = |h: &HWND| of_program(*h) && is_up(*h) && !has_page(*h);
    windows_of(CLASS).into_iter().filter(mine).map(|h| h.0 as isize).collect()
}

fn windows_of(class: &str) -> Vec<HWND> {
    let class = HSTRING::from(class);
    let mut all: Vec<HWND> = Vec::new();
    while all.len() < 64
        && let Ok(h) = unsafe { FindWindowExW(None, all.last().copied(), &class, None) }
    {
        all.push(h);
    }
    all
}

/// The button that calls `who`, once their chat is open. The app may have to
/// start first.
fn wait_for_chat(reader: &Reader, who: &str, video: bool) -> Option<IUIAutomationElement> {
    let start = Instant::now();
    let mut seen = 0;
    while start.elapsed() < Duration::from_millis(OPENS_MS) {
        std::thread::sleep(Duration::from_millis(CHAT_LOOK_MS));
        let found = pages().into_iter().find_map(|h| reader.chats_button(h, who, video));
        seen = if found.is_some() { seen + 1 } else { 0 };
        // Not at once: somebody else of that name may have been open before.
        if seen >= 2 && start.elapsed() > Duration::from_millis(TURNS_MS) {
            return found;
        }
    }
    None
}

/// The windows the app's pages are drawn in. They belong to Edge's program,
/// which the app has started.
fn pages() -> Vec<HWND> {
    let running = crate::tools::office::processes();
    let is_app = |id: u32| running.iter().any(|(p, _, name)| *p == id && name.eq_ignore_ascii_case(PROGRAM));
    let by_app = |h: &HWND| {
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(*h, Some(&mut pid)) };
        running.iter().any(|(p, parent, _)| *p == pid && is_app(*parent))
    };
    windows_of(PAGE_CLASS).into_iter().filter(by_app).collect()
}

/// A name without the signs that only say which way it is written, and without
/// the ~ before one that people gave themselves.
fn bare(name: &str) -> String {
    let sign = |c: char| matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    let name: String = name.chars().filter(|c| !sign(*c)).map(|c| if c.is_whitespace() { ' ' } else { c }).collect();
    name.trim().trim_start_matches('~').trim().to_string()
}

/// The place of the button to call `who` in the row above their chat: their
/// name, and after it the buttons for video, voice, search and more. Any other
/// row is left alone: another button there would do something else.
fn button_in_row(parts: &[Part], who: &str, video: bool) -> Option<usize> {
    let who = bare(who);
    if who.is_empty() || parts.len() > ROW_MOST {
        return None;
    }
    let name = parts.iter().position(|p| p.is == Is::Text && bare(&p.name) == who)?;
    let after: Vec<usize> = (name + 1..parts.len()).filter(|i| parts[*i].is == Is::Button).collect();
    let [film, voice, _, _] = after[..] else { return None };
    // In English they say what they are: then they must say so.
    let says = |i: usize, word: &str| parts[i].name.to_lowercase().contains(word);
    let swapped = says(film, "voice") || says(voice, "video");
    (!swapped).then_some(if video { film } else { voice })
}

/// Brings the app's own window to the front, in its large form.
pub fn show(id: u32) {
    let Some(h) = window_of(id) else { return };
    let h = h.0 as isize;
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    crate::net::spawn("call", move || {
        let h = HWND(h as *mut _);
        if let Some(reader) = Reader::new() {
            enlarge(h, &reader);
        }
        back(h);
        unsafe {
            let _ = SetForegroundWindow(h);
        }
    });
}

/// Whether it is the small window: that one can't be minimised again.
fn is_small(h: HWND) -> bool {
    unsafe { GetWindowLongPtrW(h, GWL_STYLE) as u32 & WS_MINIMIZEBOX.0 == 0 }
}

/// Makes the large window of the small one; whether it is large now.
fn enlarge(h: HWND, reader: &Reader) -> bool {
    if !is_small(h) {
        return true;
    }
    if with(h, |s| s.away) == Some(true) {
        let h = h.0 as isize;
        crate::net::spawn("call", move || guard(HWND(h as *mut _)));
    }
    // Looked at again: on the large window that button means something else.
    if let Some(button) = reader.named(h, &[ENLARGE])
        && is_small(h)
    {
        press_button(&button);
    }
    let until = Instant::now() + Duration::from_millis(REACTS_MS);
    while Instant::now() < until && is_up(h) {
        keep_away(h);
        if !is_small(h) && reader.named(h, &[HANG_UP]).is_some() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(LOOK_MS / 5));
    }
    log::debug("call: its small window stays small");
    false
}

/// Answers call `id`, or declines it.
pub fn press(id: u32, answer: bool, tx: EventSender) {
    let Some(h) = window_of(id) else { return };
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    note_front(h);
    let h = h.0 as isize;
    keep_scene(scene());
    with(HWND(h as *mut _), |s| s.declined = !answer);
    if answer {
        // Who is seen can't be in a window nobody sees.
        let video = with(HWND(h as *mut _), |s| {
            s.answered = Some(Instant::now());
            s.video
        });
        if video == Some(false) {
            // From before the press: the window grows while that is waited for.
            crate::net::spawn("call", move || guard(HWND(h as *mut _)));
        }
    }
    crate::net::spawn("call", move || {
        let h = HWND(h as *mut _);
        let taken = press_in(h, answer);
        if !taken {
            with(h, |s| s.declined = false);
            tx.send(AppEvent::CallNotTaken(id));
        }
        if !taken || with(h, |s| s.video) == Some(true) {
            back(h);
        }
    });
}

/// Keeps an answered window away closely, until it has grown.
fn guard(h: HWND) {
    guard_for(h, GROWS_MS);
}

fn guard_for(h: HWND, ms: u64) {
    let until = Instant::now() + Duration::from_millis(ms);
    let mut given: Option<Instant> = None;
    while Instant::now() < until && is_up(h) && with(h, |s| s.away) == Some(true) {
        keep_away(h);
        if given.is_none_or(|g| g.elapsed() > Duration::from_millis(FOCUS_MS)) {
            give_focus_back(h);
            given = Some(Instant::now());
        }
        std::thread::sleep(Duration::from_millis(CLOSELY_MS));
    }
}

/// Remembers which other window is in front.
fn note_front(h: HWND) {
    let front = unsafe { GetForegroundWindow() };
    if front != h && !front.is_invalid() {
        with(h, |s| s.before = front.0 as isize);
    }
}

/// The window takes the keyboard when it comes and when it is answered; off
/// the screen it has no use for it, and a key could press its buttons.
fn give_focus_back(h: HWND) {
    if unsafe { GetForegroundWindow() } != h || with(h, |s| s.away) != Some(true) {
        return;
    }
    let before = with(h, |s| s.before).unwrap_or(0);
    let fits = |w: HWND| w != h && crate::taskbar::tasks::counts_as_task(&crate::taskbar::winwatch::facts(w)) && unsafe { !IsIconic(w).as_bool() };
    let to = Some(HWND(before as *mut _)).filter(|w| before != 0 && fits(*w)).or_else(|| below_it(h, fits));
    if let Some(to) = to {
        crate::taskbar::winwatch::bring_forward(to.0 as isize);
    }
}

/// The next window behind `h` that fits.
fn below_it(h: HWND, fits: impl Fn(HWND) -> bool) -> Option<HWND> {
    let mut at = h;
    for _ in 0..512 {
        at = unsafe { GetWindow(at, GW_HWNDNEXT) }.ok()?;
        if fits(at) {
            return Some(at);
        }
    }
    None
}

/// Whether the window stopped ringing after its button was pressed.
fn press_in(h: HWND, answer: bool) -> bool {
    let Some(reader) = Reader::new() else { return false };
    let keys = with(h, |s| s.keys.clone()).flatten().or_else(|| reader.ring(h).map(|r| r.1));
    let Some(keys) = keys else { return false };
    // Looked for anew: a moment ago isn't now.
    let Ok((parts, found)) = reader.parts(h) else { return false };
    let key = if answer { &keys.0 } else { &keys.1 };
    let Some(at) = parts.iter().position(|p| p.is_key(key)) else { return false };
    press_button(&found[at]);
    let until = Instant::now() + Duration::from_millis(REACTS_MS);
    while Instant::now() < until {
        std::thread::sleep(Duration::from_millis(LOOK_MS / 2));
        if !is_up(h) || reader.parts(h).is_ok_and(|(p, _)| !still_rings(&p, &keys)) {
            return true;
        }
    }
    false
}

/// Presses a button, or turns a switch.
fn press_button(button: &IUIAutomationElement) {
    let pressed = unsafe {
        match button.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) {
            Ok(p) => p.Invoke(),
            Err(_) => button.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId).and_then(|p| p.Toggle()),
        }
    };
    if let Err(e) = pressed {
        // Also when it only took its time: what counts is what follows.
        log::debug(&format!("call: pressing said {e}"));
    }
}

/// Whether call `id` has been answered as far as its window tells.
pub fn talks(id: u32) -> bool {
    VOICE_OF.load(Ordering::Relaxed) == id
}

/// Ends call `id`.
pub fn hang_up(id: u32, tx: EventSender) {
    keep_scene(scene());
    in_call(id, tx, |h, reader, _| {
        if !enlarge(h, reader) {
            // Perhaps it asks whether to end the call.
            return false;
        }
        let Some(button) = reader.named(h, &[HANG_UP]) else { return false };
        press_button(&button);
        happens(|| !is_up(h) || reader.named(h, &[HANG_UP]).is_none())
    });
}

/// The microphone off, or on. Told which, not to change over: a press too many
/// never lets somebody be heard who thinks they are not.
pub fn mute(id: u32, off: bool, tx: EventSender) {
    let Some(h) = window_of(id) else { return };
    // Pressed again while the last press is being done: that one is followed
    // by this wish, the newest, rather than by none.
    let busy = with(h, |s| {
        s.wish = Some(off);
        std::mem::replace(&mut s.busy, true)
    });
    if busy != Some(false) {
        return;
    }
    let h = h.0 as isize;
    crate::net::spawn("call", move || guard_for(HWND(h as *mut _), STIRS_MS));
    crate::net::spawn("call", move || {
        let h = HWND(h as *mut _);
        let next = || {
            with(h, |s| {
                let wish = s.wish.take();
                s.busy = wish.is_some();
                wish
            })
            .flatten()
        };
        let reader = Reader::new();
        let mut done = true;
        while let Some(off) = next() {
            let pressed = reader.as_ref().and_then(|r| set_microphone(h, r, off));
            done = pressed == Some(true);
            if with(h, |s| s.wish.is_some()) == Some(true) {
                continue;
            }
            match (&reader, pressed) {
                (Some(r), Some(_)) => tell_muted(h, r, &tx),
                // Nothing was pressed: it is as it was, and is shown so.
                _ => tx.send(AppEvent::TalkMuted(id, !off)),
            }
        }
        if !done && is_up(h) {
            back(h);
            tx.send(AppEvent::CallNotTaken(id));
        }
    });
}

/// Whether the microphone is now as wanted; None when its button isn't there.
fn set_microphone(h: HWND, reader: &Reader, off: bool) -> Option<bool> {
    // The small window has a switch: turned from outside, it may not count as a
    // click. A film's small window has the large one's button.
    if is_small(h) && with(h, |s| s.voice) == Some(true) && !enlarge(h, reader) {
        return None;
    }
    let now = reader.microphone(h)?;
    // Not known from the start: then it is on, as every call begins.
    let on = with(h, |s| s.microphone.get_or_insert_with(|| now.clone()).clone()).unwrap_or_default();
    let is = |off: bool| reader.microphone(h).is_some_and(|name| (name != on) == off);
    if is(off) {
        return Some(true);
    }
    press_button(&reader.named(h, &MICROPHONE[..1])?);
    Some(happens(|| is(off)))
}

/// Does something in the window of call `id`, one thing at a time; when it
/// can't be done, the window comes back: it has buttons of its own.
fn in_call(id: u32, tx: EventSender, does: impl FnOnce(HWND, &Reader, &EventSender) -> bool + Send + 'static) {
    let Some(h) = window_of(id) else { return };
    if with(h, |s| std::mem::replace(&mut s.busy, true)) != Some(false) {
        return;
    }
    let h = h.0 as isize;
    crate::net::spawn("call", move || guard_for(HWND(h as *mut _), STIRS_MS));
    crate::net::spawn("call", move || {
        let h = HWND(h as *mut _);
        let done = Reader::new().is_some_and(|r| does(h, &r, &tx));
        with(h, |s| s.busy = false);
        if !done && is_up(h) {
            back(h);
            tx.send(AppEvent::CallNotTaken(id));
        }
    });
}

fn happens(done: impl Fn() -> bool) -> bool {
    let until = Instant::now() + Duration::from_millis(REACTS_MS);
    while Instant::now() < until {
        std::thread::sleep(Duration::from_millis(LOOK_MS / 3));
        if done() {
            return true;
        }
    }
    false
}

/// Its button is called something else while the microphone is off.
fn tell_muted(h: HWND, reader: &Reader, tx: &EventSender) {
    let on = with(h, |s| s.microphone.clone()).flatten();
    if let (Some(on), Some(now)) = (on, reader.microphone(h)) {
        tx.send(AppEvent::TalkMuted(id_of(h), on != now));
    }
}

/// What the microphone's button is called now: something else while it is off.
/// Only the large window's: the small one's switch keeps its name, and somebody
/// who is muted would be shown as heard.
fn microphone_says(parts: &[Part]) -> Option<String> {
    named(parts, MICROPHONE[0]).map(|i| parts[i].name.clone())
}

fn named(parts: &[Part], id: &str) -> Option<usize> {
    parts.iter().position(|p| p.id == id)
}

unsafe extern "system" fn on_show(_hook: HWINEVENTHOOK, _event: u32, hwnd: HWND, object: i32, child: i32, _thread: u32, _time: u32) {
    // Every tooltip and menu comes by here: the cheap questions first.
    if object != OBJID_WINDOW.0 || child != 0 {
        return;
    }
    let class = crate::taskbar::winwatch::class_of(hwnd);
    if class == TIP_CLASS {
        // Of a window that isn't away, or not a call's: left alone.
        if let Ok(owner) = unsafe { GetWindow(hwnd, GW_OWNER) }
            && with(owner, |s| s.away) == Some(true)
        {
            tips(owner, true);
        }
        return;
    }
    if class != CLASS || !of_program(hwnd) {
        return;
    }
    TELL.with_borrow(|t| {
        if let Some(tx) = t {
            look_at(hwnd, tx.clone());
        }
    });
}

fn of_program(h: HWND) -> bool {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    is_program(pid)
}

fn is_program(pid: u32) -> bool {
    crate::taskmgr::sys::exe_path(pid).is_some_and(|p| p.rsplit('\\').next().is_some_and(|n| n.eq_ignore_ascii_case(PROGRAM)))
}

/// Follows a new window on a thread of its own, for as long as it is there.
fn look_at(h: HWND, tx: EventSender) {
    let h = h.0 as isize;
    if let Ok(mut all) = SEEN.lock() {
        if all.iter().any(|s| s.h == h) {
            return;
        }
        all.push(Seen { h, ..Seen::default() });
    }
    // It has only just come, and mostly isn't in front yet.
    note_front(HWND(h as *mut _));
    crate::net::spawn("call", move || {
        let window = HWND(h as *mut _);
        follow(window, &tx);
        // Whatever it was, it isn't left where nobody finds it.
        back(window);
        if let Ok(mut all) = SEEN.lock() {
            all.retain(|s| s.h != h);
        }
    });
}

fn follow(h: HWND, tx: &EventSender) {
    let Some(reader) = Reader::new() else { return };
    let start = Instant::now();
    let nap = |ms| std::thread::sleep(Duration::from_millis(ms));
    let mut caller = None;
    let (mut video, mut by_hand) = (false, false);
    if ISLAND_SHOWS.load(Ordering::Relaxed) && may_ring(h) {
        with(h, |s| s.clear = true);
        set_clear(h, true);
    }
    loop {
        unhush(h, start);
        if !is_up(h) || has_page(h) || start.elapsed() > Duration::from_millis(FILLS_MS) {
            return;
        }
        if let Some((ring, keys)) = reader.ring(h) {
            let face = ring.face.and_then(|r| picture(h, r));
            with(h, |s| (s.keys, s.video) = (Some(keys.clone()), ring.video || ring.group));
            caller = Some((ring.who.clone(), face.clone()));
            tx.send(AppEvent::WindowCall(Box::new(WindowCall { id: id_of(h), who: ring.who, video: ring.video, face })));
            video = ring.video;
            by_hand = rings(h, &reader, &keys, start);
            tx.send(AppEvent::CallOver(id_of(h)));
            break;
        }
        // Called from here, or already answered.
        if reader.parts(h).is_ok_and(|(p, _)| MOST_NAMES.iter().any(|n| named(&p, n).is_some())) {
            break;
        }
        nap(FILLS_LOOK_MS);
    }
    unhush(h, start);
    let rang = caller.clone();
    // The very look that found it answered: the next may find it changing form.
    let talked = answered(h, &reader, rang.is_some());
    let dealt_with = talked.is_some() || by_hand || with(h, |s| s.declined || s.answered.is_some()) == Some(true);
    if let Some((secs, parts)) = talked {
        with(h, |s| {
            s.microphone = MICROPHONE.iter().find_map(|n| named(&parts, n)).map(|i| parts[i].name.clone());
            s.voice = !s.video && named(&parts, CALLER).is_some();
        });
        let (who, face) = caller.unwrap_or_else(|| who_in(h, &parts));
        tx.send(AppEvent::TalkBegan(Box::new(Talk { id: id_of(h), who, face, secs })));
        VOICE_OF.store(id_of(h), Ordering::Relaxed);
        listen(id_of(h), tx.clone());
        let mut asked = Asked::default();
        let (mut looks, mut gone, mut film, mut over) = (0u32, 0, 0, 0);
        // While it changes its form it isn't there for a moment.
        while gone < GONE_LOOKS && unsafe { IsWindow(Some(h)) }.as_bool() {
            // Minimised in between, its small form is there soon after.
            for _ in 0..5 {
                nap(LOOK_MS / 5);
                if unsafe { IsIconic(h) }.as_bool() {
                    break;
                }
            }
            gone = if is_up(h) { 0 } else { gone + 1 };
            if gone > 0 {
                continue;
            }
            // Minimised it would come up small, and say what the island says.
            let minimised = unsafe { IsIconic(h) }.as_bool() || is_small(h);
            let goes = |s: &mut Seen| {
                let goes = minimised && s.voice && !s.away;
                if goes {
                    (s.away, s.answered) = (true, Some(Instant::now()));
                }
                goes
            };
            if ISLAND_SHOWS.load(Ordering::Relaxed) && with(h, goes) == Some(true) {
                guard(h);
                asked = Asked::default();
                continue;
            }
            looks += 1;
            let now = scene();
            with(h, |s| {
                if !s.busy {
                    s.scene = now;
                }
            });
            if looks % PAGE_LOOKS == 0
                && let Ok((parts, _)) = reader.parts(h)
            {
                // The window may stay to ask how good the call was.
                over = if is_over(&parts, minimised) { over + 1 } else { 0 };
                if over == 2 {
                    break;
                }
                // Somebody switched a camera on or off, or the microphone in there.
                match is_film(&parts) {
                    Some(true) => film += 1,
                    Some(false) => film = 0,
                    None => {}
                }
                with(h, |s| s.voice = film < 2);
                if film == 2 {
                    back(h);
                }
                if with(h, |s| s.busy) == Some(false) {
                    tell_muted(h, &reader, tx);
                }
            }
            keep_away(h);
            let grown = with(h, |s| s.answered.is_none_or(|a| a.elapsed() > Duration::from_millis(GROWS_MS))) == Some(true);
            let in_front = unsafe { GetForegroundWindow() } == h;
            let wanted = asked.look(in_front, grown);
            if in_front && !wanted {
                // Windows doesn't always hand the keyboard over when asked.
                give_focus_back(h);
            }
            if wanted && with(h, |s| s.away && !s.busy) == Some(true) {
                // At its end it comes to the front by itself, to say so.
                if enlarge(h, &reader) && reader.named(h, &[HANG_UP]).is_some() {
                    back(h);
                }
            }
        }
        if let Some(was) = with(h, |s| s.scene.clone()) {
            keep_scene(was);
        }
        // Left to ask how good the call was: closed, not brought up for that.
        if over >= 2
            && with(h, |s| s.away) == Some(true)
            && let Some(button) = reader.named(h, &[ENLARGE])
        {
            press_button(&button);
            happens(|| !is_up(h));
        }
        let _ = VOICE_OF.compare_exchange(id_of(h), 0, Ordering::Relaxed, Ordering::Relaxed);
    }
    tx.send(AppEvent::TalkOver(id_of(h)));
    if let Some((who, face)) = rang.filter(|_| !dealt_with) {
        tx.send(AppEvent::CalledYou(Box::new(WindowCall { id: id_of(h), who, video, face })));
    }
}

/// Whether the user goes to the window by the dock or Alt+Tab: it comes to the
/// front after another one was there. When it is answered it comes by itself.
#[derive(Default)]
struct Asked {
    elsewhere: bool,
}

impl Asked {
    fn look(&mut self, in_front: bool, grown: bool) -> bool {
        let asked = in_front && self.elsewhere && grown;
        self.elsewhere = grown && !in_front;
        asked
    }
}

/// Whether a new window has the size of one that rings, and no chats.
fn may_ring(h: HWND) -> bool {
    let mut r = RECT::default();
    let dpi = unsafe { GetDpiForWindow(h) }.max(96) as i32;
    let most = MOST_DIP * dpi / 96;
    unsafe { GetWindowRect(h, &mut r) }.is_ok() && wide(r) <= most && high(r) <= most && !has_page(h)
}

/// Lets a window be seen that has rung since `start` with no banner for it.
fn unhush(h: HWND, start: Instant) {
    let due = |s: &mut Seen| start.elapsed() > Duration::from_millis(HUSH_MS) && !s.away && std::mem::take(&mut s.clear);
    if with(h, due) == Some(true) {
        set_clear(h, false);
    }
}

/// Whether the pointer is on the window, where it can be seen.
fn is_pointed_at(h: HWND) -> bool {
    let (mut r, mut at) = (RECT::default(), POINT::default());
    let known = unsafe { GetWindowRect(h, &mut r).is_ok() && GetCursorPos(&mut at).is_ok() };
    known && (r.left..r.right).contains(&at.x) && (r.top..r.bottom).contains(&at.y)
}

/// Waits until the window no longer rings; `start`: when it came. True: the
/// pointer was on it last, so it was dealt with there. A call that is answered
/// or declined on the phone looks the same as one nobody took.
fn rings(h: HWND, reader: &Reader, keys: &(Key, Key), start: Instant) -> bool {
    let mut by_hand = false;
    let from = Instant::now();
    // While its picture changes, a look may find it half drawn: twice counts.
    let mut missed = 0;
    while missed < 2 && from.elapsed() < Duration::from_millis(RINGS_MS) && is_up(h) {
        std::thread::sleep(Duration::from_millis(LOOK_MS));
        unhush(h, start);
        match reader.parts(h) {
            Ok((p, _)) if still_rings(&p, keys) => (missed, by_hand) = (0, is_pointed_at(h)),
            Ok(_) => missed += 1,
            Err(_) => {}
        }
    }
    by_hand
}

/// Whether the window of a call going on shows a film; None while it says
/// neither, as when it changes its form.
fn is_film(parts: &[Part]) -> Option<bool> {
    let here = |id| named(parts, id).is_some();
    if here(CALLER) { Some(false) } else { here(HANG_UP).then_some(true) }
}

/// Whether a large window that says something no longer offers to hang up.
fn is_over(parts: &[Part], minimised: bool) -> bool {
    !minimised && !parts.is_empty() && named(parts, HANG_UP).is_none()
}

/// Waits until somebody talks: for how many seconds already, and what the window
/// said then. None when nobody does and the window is gone, or says nothing
/// after it rang.
fn answered(h: HWND, reader: &Reader, rang: bool) -> Option<(u64, Vec<Part>)> {
    let from = Instant::now();
    let mut gone = 0;
    while gone < GONE_LOOKS && unsafe { IsWindow(Some(h)) }.as_bool() {
        // It isn't there for a moment while it changes its form.
        gone = if is_up(h) { 0 } else { gone + 1 };
        if gone == 0
            && let Ok((parts, _)) = reader.parts(h)
        {
            let here = with(h, |s| s.answered.map(|a| a.elapsed().as_secs())).flatten();
            let waited = from.elapsed() > Duration::from_millis(PICKED_UP_MS);
            if let Some(secs) = talking(&parts, is_small(h) && !rang, here.filter(|_| waited)) {
                return Some((secs, parts));
            }
        }
        if rang && from.elapsed() > Duration::from_millis(SILENT_MS) {
            return None;
        }
        std::thread::sleep(Duration::from_millis(LOOK_MS));
    }
    None
}

/// For how many seconds somebody has talked. The small window doesn't say, but
/// it no longer says that it rings; `here`: so long ago it was answered here.
fn talking(parts: &[Part], small: bool, here: Option<u64>) -> Option<u64> {
    let shown = |id| named(parts, id).is_some();
    let told = parts.iter().filter(|p| p.is == Is::Text).find_map(|p| time_in(&p.name));
    let small = || (small && shown(CALLER) && shown(MICROPHONE[1]) && !shown(STATUS)).then_some(0);
    told.or_else(|| here.filter(|_| shown(HANG_UP))).or_else(small)
}

/// "01:23" or "1:02:03" in seconds.
fn time_in(text: &str) -> Option<u64> {
    let parts: Vec<&str> = text.trim().split(':').collect();
    let sound = (2..=3).contains(&parts.len()) && parts.iter().all(|p| (1..=2).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit()));
    sound.then(|| parts.iter().fold(0, |sum, p| sum * 60 + p.parse::<u64>().unwrap_or(0)))
}

fn who_in(h: HWND, parts: &[Part]) -> (String, Option<Pixels>) {
    let mut r = RECT::default();
    let _ = unsafe { GetWindowRect(h, &mut r) };
    let dpi = unsafe { GetDpiForWindow(h) }.max(96) as i32;
    match named(parts, CALLER) {
        Some(i) => (parts[i].name.trim().to_string(), face_above(parts, parts[i].at, r, dpi).and_then(|f| picture(h, f))),
        None => (APP.into(), None),
    }
}

fn still_rings(parts: &[Part], keys: &(Key, Key)) -> bool {
    parts.iter().any(|p| p.is_key(&keys.0)) && parts.iter().any(|p| p.is_key(&keys.1))
}

/// Measures the voice of call `id`, from what the app plays, until it is over.
/// Only how loud it is: the sound itself is never taken.
fn listen(id: u32, tx: EventSender) {
    crate::net::spawn("voice", move || {
        let (mut meters, mut looked) = (Vec::new(), None::<Instant>);
        let (mut quiet, mut last) = (Instant::now(), 0.0f32);
        while VOICE_OF.load(Ordering::Relaxed) == id {
            if !VOICE_SEEN.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(LOOK_MS));
                continue;
            }
            // Other headphones have another meter: looked for in every silence.
            if quiet.elapsed() > FIND_VOICE && looked.is_none_or(|l| l.elapsed() > FIND_VOICE) || looked.is_none() {
                meters = voices(is_program).unwrap_or_default();
                looked = Some(Instant::now());
            }
            let level = meters.iter().filter_map(|m: &IAudioMeterInformation| unsafe { m.GetPeakValue() }.ok()).fold(0.0, f32::max);
            if level > 0.0 {
                quiet = Instant::now();
            }
            if level > 0.0 || last > 0.0 || quiet.elapsed() < Duration::from_secs(1) {
                tx.send(AppEvent::Voice(level));
            }
            last = level;
            std::thread::sleep(Duration::from_millis(VOICE_MS));
        }
    });
}

/// The meters of what the app plays, on every output: calls may go to another
/// one than music.
fn voices(of: impl Fn(u32) -> bool) -> windows::core::Result<Vec<IAudioMeterInformation>> {
    let mut out = Vec::new();
    unsafe {
        let all: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let devices = all.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        for d in 0..devices.GetCount()? {
            let Ok(manager) = devices.Item(d).and_then(|d| d.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None)) else { continue };
            let list = manager.GetSessionEnumerator()?;
            for i in 0..list.GetCount()? {
                let Ok(session) = list.GetSession(i).and_then(|s| s.cast::<IAudioSessionControl2>()) else { continue };
                let live = session.GetState().is_ok_and(|s| s != AudioSessionStateExpired);
                if live && session.GetProcessId().is_ok_and(&of) {
                    out.extend(session.cast::<IAudioMeterInformation>());
                }
            }
        }
    }
    Ok(out)
}

/// How high the four bars stand (0 to 1) for a voice this loud, `t` seconds
/// on: each sways at its own pace, the more the louder it is.
pub fn dance(level: f32, t: f32) -> [f32; 4] {
    const PACE: [(f32, f32); 4] = [(7.1, 0.0), (9.7, 1.9), (8.3, 4.0), (11.3, 2.6)];
    let loud = level.clamp(0.0, 1.0).sqrt();
    PACE.map(|(pace, from)| {
        let sway = 0.5 + 0.5 * (t * pace + from).sin();
        0.22 + 0.78 * loud * (0.45 + 0.55 * sway)
    })
}

fn is_up(h: HWND) -> bool {
    unsafe { IsWindow(Some(h)).as_bool() && IsWindowVisible(h).as_bool() }
}

/// Whether the window shows a web page inside: the chats. Those are nobody's
/// business here.
fn has_page(h: HWND) -> bool {
    fn below(h: HWND, deep: u32) -> bool {
        let mut at = None;
        for _ in 0..64 {
            let Ok(c) = (unsafe { FindWindowExW(Some(h), at, PCWSTR::null(), PCWSTR::null()) }) else { return false };
            if crate::taskbar::winwatch::class_of(c).starts_with("Chrome_") || (deep > 0 && below(c, deep - 1)) {
                return true;
            }
            at = Some(c);
        }
        false
    }
    below(h, 4)
}

/// Asks a window what is in it.
struct Reader(IUIAutomation2);

impl Reader {
    fn new() -> Option<Reader> {
        unsafe {
            let ui: IUIAutomation2 = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).ok()?;
            let _ = ui.SetConnectionTimeout(PATIENCE_MS);
            let _ = ui.SetTransactionTimeout(PATIENCE_MS);
            Some(Reader(ui))
        }
    }

    /// The call that rings in `h`, and its two buttons.
    fn ring(&self, h: HWND) -> Option<(Ring, (Key, Key))> {
        let mut r = RECT::default();
        unsafe { GetWindowRect(h, &mut r) }.ok()?;
        let dpi = unsafe { GetDpiForWindow(h) }.max(96) as i32;
        let dip = |v: i32| v * 96 / dpi;
        if dip(r.right - r.left) > MOST_DIP || dip(r.bottom - r.top) > MOST_DIP || has_page(h) {
            return None;
        }
        let (parts, _) = self.parts(h).inspect_err(|e| log::debug(&format!("call: its window can't be read: {e}"))).ok()?;
        let ring = ring_in(&parts, r, dpi)?;
        let keys = (parts[ring.accept].key(), parts[ring.decline].key());
        Some((ring, keys))
    }

    /// The first part with one of these names.
    fn named(&self, h: HWND, names: &[&str]) -> Option<IUIAutomationElement> {
        let (parts, found) = self.parts(h).ok()?;
        names.iter().find_map(|n| named(&parts, n)).map(|i| found[i].clone())
    }

    fn microphone(&self, h: HWND) -> Option<String> {
        microphone_says(&self.parts(h).ok()?.0)
    }

    /// The button to call `who`, where page `h` shows their chat. Only parts that
    /// say this name are asked for, and the row one of them stands in.
    fn chats_button(&self, h: HWND, who: &str, video: bool) -> Option<IUIAutomationElement> {
        unsafe {
            let is = self.0.CreatePropertyCondition(UIA_ControlTypePropertyId, &UIA_TextControlTypeId.0.into()).ok()?;
            let says = self.0.CreatePropertyConditionEx(UIA_NamePropertyId, &VARIANT::from(bare(who).as_str()), PropertyConditionFlags_MatchSubstring).ok()?;
            let names = self.0.ElementFromHandle(h).ok()?.FindAll(TreeScope_Descendants, &self.0.CreateAndCondition(&is, &says).ok()?).ok()?;
            let up = self.0.ControlViewWalker().ok()?;
            (0..names.Length().ok()?.min(NAMES_MOST)).find_map(|i| {
                let mut at = names.GetElement(i).ok()?;
                (0..ROW_ABOVE).find_map(|_| {
                    at = up.GetParentElement(&at).ok()?;
                    let (parts, found) = self.parts_of(&at).ok()?;
                    button_in_row(&parts, who, video).map(|b| found[b].clone())
                })
            })
        }
    }

    fn parts(&self, h: HWND) -> windows::core::Result<(Vec<Part>, Vec<IUIAutomationElement>)> {
        self.parts_of(&unsafe { self.0.ElementFromHandle(h) }?)
    }

    fn parts_of(&self, of: &IUIAutomationElement) -> windows::core::Result<(Vec<Part>, Vec<IUIAutomationElement>)> {
        unsafe {
            let want = self.0.CreateCacheRequest()?;
            for p in [UIA_ControlTypePropertyId, UIA_NamePropertyId, UIA_AutomationIdPropertyId, UIA_BoundingRectanglePropertyId] {
                want.AddProperty(p)?;
            }
            let all = of.FindAllBuildCache(TreeScope_Descendants, &self.0.ControlViewCondition()?, &want)?;
            let (mut parts, mut found) = (Vec::new(), Vec::new());
            for i in 0..all.Length()?.min(PARTS_MOST) {
                let e = all.GetElement(i)?;
                let is = match e.CachedControlType()? {
                    t if t == UIA_ButtonControlTypeId => Is::Button,
                    t if t == UIA_TextControlTypeId => Is::Text,
                    _ => Is::Other,
                };
                parts.push(Part { is, name: String::from_utf16_lossy(&e.CachedName()?), id: String::from_utf16_lossy(&e.CachedAutomationId()?), at: e.CachedBoundingRectangle()? });
                found.push(e);
            }
            Ok((parts, found))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Is {
    Button,
    Text,
    Other,
}

#[derive(Clone, Debug)]
struct Part {
    is: Is,
    name: String,
    id: String,
    at: RECT,
}

impl Part {
    fn key(&self) -> Key {
        (self.id.clone(), self.name.clone())
    }

    fn is_key(&self, key: &Key) -> bool {
        self.is == Is::Button && self.id == key.0 && self.name == key.1
    }
}

/// What a ringing window says; its buttons by their place among its parts.
#[derive(Debug, PartialEq)]
struct Ring {
    who: String,
    video: bool,
    group: bool,
    accept: usize,
    decline: usize,
    face: Option<RECT>,
}

fn wide(r: RECT) -> i32 {
    r.right - r.left
}

fn high(r: RECT) -> i32 {
    r.bottom - r.top
}

fn middle(r: RECT) -> (i32, i32) {
    ((r.left + r.right) / 2, (r.top + r.bottom) / 2)
}

fn holds(outer: RECT, inner: RECT) -> bool {
    let (x, y) = middle(inner);
    x >= outer.left && x < outer.right && y >= outer.top && y < outer.bottom
}

/// Reads the parts of a window at `w` that may ring: by WhatsApp's names for
/// them, or by its shape should those change.
fn ring_in(parts: &[Part], w: RECT, dpi: i32) -> Option<Ring> {
    ring_by_names(parts, w, dpi).or_else(|| ring_by_shape(parts, w, dpi))
}

fn ring_by_names(parts: &[Part], w: RECT, dpi: i32) -> Option<Ring> {
    let who = named(parts, RING_WHO).filter(|i| !parts[*i].name.trim().is_empty())?;
    // The button that a word stands on.
    let under = |id| {
        let word = parts[named(parts, id)?].at;
        (0..parts.len()).filter(|i| parts[*i].is == Is::Button && holds(parts[*i].at, word)).min_by_key(|i| wide(parts[*i].at))
    };
    let (accept, decline, group) = match under(RING_ACCEPT) {
        Some(accept) => (accept, decline_beside(parts, accept)?, false),
        None => (under(RING_OPEN)?, under(RING_IGNORE)?, true),
    };
    let face = named(parts, RING_FACE).map(|i| parts[i].at).filter(|f| wide(*f) > 0 && high(*f) > 0);
    Some(Ring {
        who: parts[who].name.trim().to_string(),
        video: named(parts, RING_CAMERA).is_some_and(|i| wide(parts[i].at) > 0),
        group,
        accept,
        decline,
        face: face.or_else(|| face_above(parts, parts[who].at, w, dpi)),
    })
}

/// The button to decline in the row of the one to accept.
fn decline_beside(parts: &[Part], accept: usize) -> Option<usize> {
    let at = |i: usize| parts[i].at;
    let level = |i: usize| (middle(at(i)).1 - middle(at(accept)).1).abs() * 2 < high(at(accept)) && !holds(at(accept), at(i));
    let beside: Vec<usize> = (0..parts.len()).filter(|i| *i != accept && parts[*i].is == Is::Button && wide(at(*i)) > 0 && level(*i)).collect();
    // The words help where they are English; its own names for them are.
    let says_so = beside.iter().copied().find(|i| does("", &parts[*i].id, &parts[*i].name) == Does::Decline);
    let by_place = || {
        let (left, right): (Vec<usize>, Vec<usize>) = beside.iter().copied().partition(|i| middle(at(*i)).0 < middle(at(accept)).0);
        (left.len() == 1 && right.len() == 1).then(|| right[0])
    };
    says_so.or_else(by_place)
}

/// A row at the bottom with one wide button, to answer, and a small one on either
/// side, the right one to decline. Above it the largest words are who calls.
fn ring_by_shape(parts: &[Part], w: RECT, dpi: i32) -> Option<Ring> {
    let buttons: Vec<usize> = (0..parts.len()).filter(|i| parts[*i].is == Is::Button && wide(parts[*i].at) > 0).collect();
    let at = |i: usize| parts[i].at;
    let low = buttons.iter().copied().filter(|i| middle(at(*i)).1 > w.top + high(w) * 7 / 10);
    let accept = low.max_by_key(|i| wide(at(*i)))?;
    let means = does("", &parts[accept].id, &parts[accept].name);
    if wide(at(accept)) * 5 < wide(w) * 2 || wide(at(accept)) < 3 * high(at(accept)) || means == Does::Decline {
        return None;
    }
    let decline = decline_beside(parts, accept)?;

    let free = |r: RECT| !buttons.iter().any(|b| holds(at(*b), r));
    let words: Vec<&Part> = parts
        .iter()
        .filter(|p| p.is == Is::Text && !p.name.trim().is_empty() && free(p.at))
        .filter(|p| middle(p.at).1 > w.top + high(w) / 8 && p.at.bottom <= at(accept).top)
        .collect();
    let who = words.iter().copied().rev().max_by_key(|p| high(p.at))?;
    let video = words.iter().filter(|p| p.at.top >= who.at.top && p.name != who.name).any(|p| is_video(&p.name)) || means == Does::AnswerVideo;
    let face = face_above(parts, who.at, w, dpi);
    Some(Ring { who: who.name.trim().to_string(), video, group: false, accept, decline, face })
}

/// The round picture over the name at `who`.
fn face_above(parts: &[Part], who: RECT, w: RECT, dpi: i32) -> Option<RECT> {
    let px = |dip: i32| dip * dpi / 96;
    let round = |r: RECT| (wide(r) - high(r)).abs() <= px(3) && (px(40)..=px(140)).contains(&wide(r));
    let above = |r: RECT| r.bottom <= who.top + px(4) && (middle(r).0 - middle(w).0).abs() < wide(w) / 10 && r.top > w.top + px(24);
    parts.iter().filter(|p| p.is != Is::Button && round(p.at) && above(p.at)).map(|p| p.at).max_by_key(|r| wide(*r))
}

fn is_video(words: &str) -> bool {
    let low = words.to_lowercase();
    ["video", "vídeo", "vidéo", "видео", "视频", "視訊", "ビデオ", "영상", "वीडियो", "וידאו", "ভিডিও"].iter().any(|v| low.contains(v))
}

/// The part `at` (on screen) of window `h` as it draws itself, whatever lies
/// over it.
fn picture(h: HWND, at: RECT) -> Option<Pixels> {
    let mut r = RECT::default();
    unsafe { GetWindowRect(h, &mut r) }.ok()?;
    let (w, ht) = (wide(r), high(r));
    let inside = at.left >= r.left && at.top >= r.top && at.right <= r.right && at.bottom <= r.bottom;
    if !inside || w <= 0 || ht <= 0 {
        return None;
    }
    let mut px = vec![0u8; (w * ht * 4) as usize];
    let got = unsafe {
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, w, ht);
        let old = SelectObject(mem, bmp.into());
        let drawn = PrintWindow(h, mem, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)).as_bool();
        SelectObject(mem, old);
        let mut how = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -ht, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() },
            ..Default::default()
        };
        let lines = GetDIBits(mem, bmp, 0, ht as u32, Some(px.as_mut_ptr().cast()), &mut how, DIB_RGB_COLORS);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        drawn && lines == ht
    };
    if !got {
        return None;
    }
    cut(&px, w as usize, RECT { left: at.left - r.left, top: at.top - r.top, right: at.right - r.left, bottom: at.bottom - r.top })
}

/// `at` out of a picture `w` wide, opaque; none when it is all one colour:
/// nothing was drawn there yet.
fn cut(px: &[u8], w: usize, at: RECT) -> Option<Pixels> {
    let mut out = Vec::with_capacity((wide(at) * high(at) * 4) as usize);
    for y in at.top as usize..at.bottom as usize {
        out.extend_from_slice(px.get((y * w + at.left as usize) * 4..(y * w + at.right as usize) * 4)?);
    }
    out.chunks_exact_mut(4).for_each(|p| p[3] = 255);
    let first: [u8; 4] = out.get(..4)?.try_into().ok()?;
    out.chunks_exact(4).any(|p| p != first).then(|| (wide(at) as u32, high(at) as u32, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(is: Is, name: &str, (x, y, w, h): (i32, i32, i32, i32)) -> Part {
        Part { is, name: name.into(), id: String::new(), at: RECT { left: 100 + x, top: 50 + y, right: 100 + x + w, bottom: 50 + y + h } }
    }

    const WINDOW: RECT = RECT { left: 100, top: 50, right: 645, bottom: 603 };

    /// A ringing window as WhatsApp draws it at 125%, with made-up words.
    fn ringing(accept: &str) -> Vec<Part> {
        vec![
            part(Is::Text, "WhatsApp", (55, 14, 70, 20)),
            part(Is::Button, "Close", (495, 0, 40, 38)),
            part(Is::Other, "", (233, 180, 80, 80)),
            part(Is::Text, "Anna", (190, 268, 172, 32)),
            part(Is::Text, "Sprachanruf", (230, 305, 84, 22)),
            part(Is::Button, "Mikro", (248, 423, 49, 49)),
            part(Is::Button, "Mehr", (21, 488, 74, 50)),
            part(Is::Button, accept, (106, 488, 333, 50)),
            part(Is::Text, accept, (260, 500, 56, 24)),
            part(Is::Button, "Nein", (450, 488, 75, 50)),
        ]
    }

    #[test]
    fn a_ringing_window_is_known_by_its_shape_in_any_language() {
        let ring = ring_in(&ringing("Annehmen"), WINDOW, 120).unwrap();
        assert_eq!((ring.who.as_str(), ring.video, ring.accept, ring.decline), ("Anna", false, 7, 9));
        assert_eq!(ring.face, Some(ringing("")[2].at));
        let mut video = ringing("受ける");
        video[4].name = "ビデオ通話".into();
        assert!(ring_in(&video, WINDOW, 120).unwrap().video);
        video[3].name = "Video Vera".into();
        video[4].name = "Sprachanruf".into();
        assert!(!ring_in(&video, WINDOW, 120).unwrap().video, "that is only a name");
    }

    /// The same by WhatsApp's names, with nothing to be told by its shape.
    fn ringing_by_name(words: [&str; 2], camera: bool) -> Vec<Part> {
        let id = |mut p: Part, id: &str| {
            p.id = id.into();
            p
        };
        let mut all = vec![
            id(part(Is::Text, "Anna", (190, 268, 172, 20)), RING_WHO),
            id(part(Is::Other, "", (233, 180, 80, 80)), RING_FACE),
            part(Is::Text, "Something larger", (100, 300, 300, 60)),
            part(Is::Button, "a", (106, 488, 150, 50)),
            id(part(Is::Text, "a", (150, 500, 56, 24)), words[0]),
            part(Is::Button, "b", (300, 488, 150, 50)),
            id(part(Is::Text, "b", (340, 500, 56, 24)), words[1]),
        ];
        if camera {
            all.push(id(part(Is::Button, "Kamera", (200, 423, 49, 49)), RING_CAMERA));
        }
        all
    }

    #[test]
    fn whatsapps_own_names_say_who_calls_and_whether_with_video() {
        let mut one = ringing_by_name([RING_ACCEPT, ""], true);
        one[5].name = "Decline call".into();
        let ring = ring_in(&one, WINDOW, 120).unwrap();
        assert_eq!((ring.who.as_str(), ring.video, ring.group, ring.accept, ring.decline), ("Anna", true, false, 3, 5));
        assert_eq!(ring.face, Some(one[1].at));
        one.pop();
        assert!(!ring_in(&one, WINDOW, 120).unwrap().video, "no camera to switch: a voice call");
    }

    #[test]
    fn a_groups_call_is_opened_or_ignored() {
        let ring = ring_in(&ringing_by_name([RING_OPEN, RING_IGNORE], false), WINDOW, 120).unwrap();
        assert_eq!((ring.group, ring.accept, ring.decline), (true, 3, 5));
        assert_eq!(ring_in(&ringing_by_name([RING_OPEN, ""], false), WINDOW, 120), None, "nothing to decline it by");
    }

    #[test]
    fn a_call_is_over_when_the_window_stays_without_a_button_to_hang_up() {
        let asks = page(&[("CallEndRating", "How was it?")]);
        assert!(is_over(&asks, false));
        assert!(!is_over(&asks, true), "the small window never has one");
        assert!(!is_over(&page(&[(HANG_UP, "")]), false) && !is_over(&[], false));
    }

    #[test]
    fn a_name_that_says_decline_counts_more_than_its_place() {
        let mut p = ringing("x");
        // Languages written from the right turn the row round.
        p[6].id = "DeclineButton".into();
        assert_eq!(ring_in(&p, WINDOW, 120).unwrap().decline, 6);
    }

    #[test]
    fn a_call_going_on_and_other_windows_do_not_ring() {
        let talking: Vec<Part> = ringing("x").into_iter().filter(|p| wide(p.at) != 333).collect();
        assert_eq!(ring_in(&talking, WINDOW, 120), None);
        let mut one_beside = ringing("x");
        one_beside.remove(6);
        assert_eq!(ring_in(&one_beside, WINDOW, 120), None, "not sure what the other one does");
        assert_eq!(ring_in(&ringing("Decline"), WINDOW, 120), None);
        assert_eq!(ring_in(&[], WINDOW, 120), None);
    }

    #[test]
    fn off_the_screen_it_rings_for_as_long_as_both_buttons_are_there() {
        let mut p = ringing("Annehmen");
        let keys = (p[7].key(), p[9].key());
        // Nothing can be measured there.
        p.iter_mut().for_each(|p| p.at = RECT::default());
        assert!(still_rings(&p, &keys));
        p.remove(9);
        assert!(!still_rings(&p, &keys));
    }

    #[test]
    fn how_long_the_call_has_lasted_is_read_and_a_name_is_no_time() {
        assert_eq!((time_in("00:03"), time_in(" 1:02:03 ")), (Some(3), Some(3723)));
        for no in ["Anna", "12", "Ringing…", "12:345", "a:12", ":", "+49:12"] {
            assert_eq!(time_in(no), None, "{no}");
        }
    }

    #[test]
    fn the_bars_rest_in_silence_and_dance_with_a_voice() {
        for i in 0..200 {
            let t = i as f32 * 0.04;
            assert!(dance(0.0, t).iter().all(|b| (*b - 0.22).abs() < 1e-3));
            assert!(dance(1.0, t).iter().all(|b| (0.22..=1.0).contains(b)));
            assert!(dance(0.5, t).iter().sum::<f32>() > dance(0.05, t).iter().sum::<f32>());
        }
        assert_ne!(dance(0.6, 0.1), dance(0.6, 0.3));
    }

    /// Parts of a call going on, by WhatsApp's names for them.
    fn page(names: &[(&str, &str)]) -> Vec<Part> {
        names.iter().map(|(id, name)| Part { id: (*id).into(), ..part(Is::Text, name, (0, 0, 10, 10)) }).collect()
    }

    #[test]
    fn a_call_is_answered_when_the_window_counts_or_the_small_one_stops_ringing() {
        let ringing = page(&[(CALLER, "Anna"), (STATUS, "Ringing…"), (HANG_UP, "")]);
        assert_eq!((talking(&ringing, false, None), talking(&ringing, false, Some(4))), (None, Some(4)), "answered here");
        assert_eq!(talking(&page(&[(CALLER, "Anna"), (STATUS, "00:12"), (HANG_UP, "")]), false, None), Some(12));
        let small = [(CALLER, "Anna"), (MICROPHONE[1], "")];
        assert_eq!(talking(&page(&small), true, None), Some(0));
        assert_eq!(talking(&page(&small), false, None), None, "still changing its form");
        assert_eq!(talking(&page(&[small[0], small[1], (STATUS, "Ringing…")]), true, None), None);
        assert_eq!(talking(&[], true, None), None);
    }

    #[test]
    fn whether_the_microphone_is_off_is_only_read_where_it_is_told() {
        assert_eq!(microphone_says(&page(&[(MICROPHONE[0], "Unmute")])).as_deref(), Some("Unmute"));
        assert_eq!(microphone_says(&page(&[(MICROPHONE[1], "Mute")])), None, "it says so muted or not");
    }

    #[test]
    fn a_film_is_told_from_a_voice_and_nothing_from_an_empty_window() {
        assert_eq!(is_film(&page(&[(CALLER, "Anna"), (HANG_UP, "")])), Some(false));
        assert_eq!(is_film(&page(&[(HANG_UP, "")])), Some(true));
        assert_eq!(is_film(&[]), None);
    }

    #[test]
    fn the_window_comes_back_when_gone_to_not_when_it_comes_by_itself() {
        let mut a = Asked::default();
        assert!(!a.look(true, false) && !a.look(true, true), "answered: it is still in front");
        assert!(!a.look(false, true));
        assert!(a.look(true, true), "gone to from another window");
        let mut b = Asked::default();
        assert!(!b.look(false, false) && !b.look(true, false) && !b.look(true, true), "it took the front while it grew");
    }

    /// A stand-in for a tooltip of WhatsApp's window, owned by one that is away.
    #[test]
    #[ignore = "shows a small window for a moment"]
    fn live_a_tooltip_follows_its_window_out_of_sight() {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_POPUP, WS_VISIBLE};
        unsafe extern "system" fn plain(h: HWND, m: u32, w: windows::Win32::Foundation::WPARAM, l: windows::Win32::Foundation::LPARAM) -> windows::Win32::Foundation::LRESULT {
            unsafe { DefWindowProcW(h, m, w, l) }
        }
        let class = HSTRING::from(TIP_CLASS);
        unsafe {
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(plain), lpszClassName: PCWSTR(class.as_ptr()), ..Default::default() });
            let make = |owner: Option<HWND>| CreateWindowExW(WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP, &class, None, WS_POPUP | WS_VISIBLE, 40, 40, 90, 50, owner, None, None, None).unwrap();
            let owner = make(None);
            let (tip, other) = (make(Some(owner)), make(None));
            tips(owner, true);
            assert!(is_clear(tip) && is_below(tip), "sent away");
            assert!(!is_clear(other) && !is_below(other), "somebody else's stays");
            tips(owner, false);
            assert!(!is_clear(tip), "seen again when its window is back");
            for h in [tip, other, owner] {
                let _ = DestroyWindow(h);
            }
        }
    }

    #[test]
    fn a_call_is_begun_only_in_the_row_with_that_name() {
        let at = (0, 0, 10, 10);
        let row = |name: &str, buttons: &[&str]| {
            let mut all = vec![part(Is::Button, "Profile", at), part(Is::Text, name, at)];
            all.extend(buttons.iter().map(|b| part(Is::Button, b, at)));
            all
        };
        let four = ["Video call", "Voice call", "Search", "Menu"];
        assert_eq!(button_in_row(&row("Anna", &four), "Anna", false), Some(3));
        assert_eq!(button_in_row(&row("Anna", &four), "Anna", true), Some(2));
        assert_eq!(button_in_row(&row("\u{202a}~ Anna\u{a0}B\u{202c}", &["Videoanruf", "Sprachanruf", "Suchen", "Menü"]), "~Anna B", false), Some(3));
        assert_eq!(button_in_row(&row("Anna B", &four), "Anna", false), None, "somebody else");
        assert_eq!(button_in_row(&row("Anna", &["Search", "Menu"]), "Anna", false), None, "nobody one could call");
        assert_eq!(button_in_row(&row("Anna", &["Voice call", "Video call", "Search", "Menu"]), "Anna", false), None, "another order");
        assert_eq!(button_in_row(&row("", &four), "", false), None);
        let list: Vec<Part> = (0..5).flat_map(|_| row("Anna", &four)).collect();
        assert_eq!(button_in_row(&list, "Anna", false), None, "more than a row");
    }

    /// Finds the buttons of the chat that is open in WhatsApp, whoever it is
    /// with, and presses none. `CALL_WHO` is the name above it.
    #[test]
    #[ignore]
    fn live_the_open_chats_buttons_are_found() {
        let who = std::env::var("CALL_WHO").expect("CALL_WHO");
        let _ = crate::net::spawn("test", move || {
            let reader = Reader::new().unwrap();
            for video in [false, true] {
                let from = Instant::now();
                let found = wait_for_chat(&reader, &who, video);
                println!("video {video}: found {} after {} ms", found.is_some(), from.elapsed().as_millis());
            }
            println!("somebody else: {}", pages().into_iter().any(|h| reader.chats_button(h, "Nobody Of That Name", false).is_some()));
        });
        std::thread::sleep(Duration::from_secs(8));
    }

    #[test]
    fn the_chats_go_back_to_how_they_were_when_the_app_brings_them_up() {
        use Stood::*;
        assert_eq!(put_as_it_was(Minimised, Open, true, false), Put::Minimise);
        assert_eq!(put_as_it_was(Hidden, Open, false, false), Put::Hide);
        assert_eq!(put_as_it_was(Open, Open, true, false), Put::Behind);
        assert_eq!(put_as_it_was(Open, Open, true, true), Put::Leave, "the user is in there");
        assert_eq!(put_as_it_was(Open, Minimised, false, true), Put::Leave, "minimised by the user since");
        assert_eq!(put_as_it_was(Minimised, Minimised, false, false), Put::Leave);
    }

    #[test]
    fn a_calls_number_is_never_a_notifications() {
        assert!(in_window(id_of(HWND(0x1234 as *mut _))));
        assert!(!in_window(11_990));
    }

    #[test]
    fn a_picture_not_drawn_yet_is_no_picture() {
        let mut px = vec![7u8; 4 * 4 * 4];
        let at = RECT { left: 1, top: 1, right: 3, bottom: 3 };
        assert_eq!(cut(&px, 4, at), None);
        px[(2 * 4 + 2) * 4] = 9;
        let (w, h, out) = cut(&px, 4, at).unwrap();
        assert_eq!((w, h, out.len(), out[12], out[15]), (2, 2, 16, 9, 255));
        assert_eq!(cut(&px, 4, RECT { bottom: 9, ..at }), None);
    }

    #[test]
    #[ignore = "reads how loud this PC's programs are, not what they play"]
    fn live_how_loud_a_program_is_can_be_read() {
        let _ui = crate::ui_thread();
        let all = voices(|_| true).unwrap();
        println!("{} programs with sound", all.len());
        assert!(all.iter().all(|m| unsafe { m.GetPeakValue() }.is_ok_and(|l| (0.0..=1.0).contains(&l))));
    }

    /// The stand-in of a call going on, first small and then large.
    #[test]
    #[ignore = "needs a stand-in window; presses its buttons"]
    fn live_a_call_is_muted_and_ended_from_the_small_window() {
        let _ui = crate::ui_thread();
        let h = HWND(std::env::var("NP_WINDOW").unwrap().parse::<isize>().unwrap() as *mut _);
        let reader = Reader::new().unwrap();
        let (small, _) = reader.parts(h).unwrap();
        let on = named(&small, MICROPHONE[1]).map(|i| small[i].name.clone()).expect("a microphone");
        SEEN.lock().unwrap().push(Seen { h: h.0 as isize, microphone: Some(on), voice: true, away: true, ..Seen::default() });
        assert!(is_small(h));
        keep_away(h);
        let (tx, rx) = EventSender::new(Default::default());
        let wait = || rx.recv_timeout(Duration::from_secs(5));
        let free = || happens(|| with(h, |s| s.busy) == Some(false));
        for off in [true, true, false] {
            mute(id_of(h), off, tx.clone());
            // Impatient: not taken as one more change.
            mute(id_of(h), !off, tx.clone());
            assert!(matches!(wait(), Ok(AppEvent::TalkMuted(_, m)) if m == off));
            assert!(free());
        }
        assert!(!is_small(h) && is_below(h), "large, and still out of sight");
        hang_up(id_of(h), tx.clone());
        assert!(happens(|| !is_up(h)), "over");
        assert!(rx.try_recv().is_err(), "nothing failed");
    }

    /// The same stand-in, minimised before anybody could look at it.
    #[test]
    #[ignore = "needs a stand-in window; presses its buttons"]
    fn live_a_small_window_is_found_and_sent_away() {
        let _ui = crate::ui_thread();
        let h = HWND(std::env::var("NP_WINDOW").unwrap().parse::<isize>().unwrap() as *mut _);
        let (tx, rx) = EventSender::new(Default::default());
        let wait = || rx.recv_timeout(Duration::from_secs(5));
        island_shows(true);
        look_at(h, tx.clone());
        assert!(matches!(wait(), Ok(AppEvent::TalkBegan(t)) if t.who == "Skerrin test"));
        assert!(happens(|| is_below(h)), "the island shows it");
        hang_up(id_of(h), tx);
        assert!(happens(|| !is_up(h)));
        let mut last = wait();
        while let Ok(e) = &last
            && !matches!(e, AppEvent::TalkOver(_))
        {
            assert!(!matches!(e, AppEvent::CallNotTaken(_)));
            last = wait();
        }
        assert!(last.is_ok(), "told that it is over");
    }

    /// Nobody puts it away here, as when the island can't show a banner.
    #[test]
    #[ignore = "makes the ordinary window in NP_WINDOW see-through for a moment"]
    fn live_a_new_window_is_never_kept_unseen_for_long() {
        let _ui = crate::ui_thread();
        let h = HWND(std::env::var("NP_WINDOW").unwrap().parse::<isize>().unwrap() as *mut _);
        let (tx, _rx) = EventSender::new(Default::default());
        island_shows(true);
        let mut r = RECT::default();
        let got = unsafe { GetWindowRect(h, &mut r) };
        assert!(may_ring(h), "{got:?} {r:?} dpi {} page {}", unsafe { GetDpiForWindow(h) }, has_page(h));
        look_at(h, tx);
        std::thread::sleep(Duration::from_millis(300));
        assert!(is_clear(h), "not seen at first");
        std::thread::sleep(Duration::from_millis(900));
        assert!(!is_clear(h), "it didn't ring");
    }

    #[test]
    #[ignore = "minimises the ordinary window in NP_WINDOW"]
    fn live_a_window_brought_up_is_minimised_again_once() {
        let h = HWND(std::env::var("NP_WINDOW").unwrap().parse::<isize>().unwrap() as *mut _);
        assert_eq!(stands(h), Stood::Open);
        keep_scene(Scene { chats: vec![(h.0 as isize, Stood::Minimised)], front: 0 });
        assert!(happens(|| stands(h) == Stood::Minimised));
        let _ = unsafe { ShowWindowAsync(h, windows::Win32::UI::WindowsAndMessaging::SW_SHOWNOACTIVATE) };
        std::thread::sleep(Duration::from_millis(600));
        assert_eq!(stands(h), Stood::Open, "the user may open it right after");
    }

    #[test]
    #[ignore = "changes the ordinary window in NP_WINDOW for a moment"]
    fn live_a_window_is_made_see_through_and_back() {
        let h = HWND(std::env::var("NP_WINDOW").unwrap().parse::<isize>().unwrap() as *mut _);
        let style = unsafe { GetWindowLongPtrW(h, GWL_EXSTYLE) };
        set_clear(h, true);
        let mut alpha = 9;
        unsafe { windows::Win32::UI::WindowsAndMessaging::GetLayeredWindowAttributes(h, None, Some(&mut alpha), None) }.unwrap();
        assert!(is_clear(h) && alpha == 0);
        set_clear(h, false);
        assert_eq!(unsafe { GetWindowLongPtrW(h, GWL_EXSTYLE) }, style);
    }

    /// The stand-in of NP_WINDOW grows, comes back and takes the keyboard
    /// several times when it is answered.
    #[test]
    #[ignore = "needs a stand-in window; takes the keyboard for a moment"]
    fn live_an_answered_window_stays_away() {
        let _ui = crate::ui_thread();
        let h = HWND(std::env::var("NP_WINDOW").unwrap().parse::<isize>().unwrap() as *mut _);
        SEEN.lock().unwrap().push(Seen { h: h.0 as isize, ..Seen::default() });
        note_front(h);
        let (_, keys) = Reader::new().unwrap().ring(h).expect("it rings");
        with(h, |s| s.keys = Some(keys));
        put_away(id_of(h));
        std::thread::sleep(Duration::from_millis(400));
        let (tx, rx) = EventSender::new(Default::default());
        press(id_of(h), true, tx);
        let (from, mut looks, mut on_screen, mut keyboard) = (Instant::now(), 0, 0, 0);
        while from.elapsed() < Duration::from_millis(5000) {
            looks += 1;
            let up = !is_below(h);
            on_screen += u32::from(up);
            keyboard += u32::from(unsafe { GetForegroundWindow() } == h);
            std::thread::sleep(Duration::from_millis(5));
        }
        println!("of {looks} looks: on the screen {on_screen}, with the keyboard {keyboard}");
        assert!(rx.try_recv().is_err(), "the press was taken");
        assert!(is_below(h) && unsafe { GetForegroundWindow() } != h);
        // This kind of window (WPF) refuses to be see-through.
        assert!(on_screen * 20 < looks, "only for the moment until it is sent away");
        back(h);
        std::thread::sleep(Duration::from_millis(300));
        assert!(!is_below(h) && !is_clear(h));
    }

    /// Reads and presses the stand-in window whose handle is in NP_WINDOW.
    #[test]
    #[ignore = "needs a stand-in window; presses its button"]
    fn live_a_window_is_read_and_its_button_pressed() {
        let _ui = crate::ui_thread();
        let h = HWND(std::env::var("NP_WINDOW").unwrap().parse::<isize>().unwrap() as *mut _);
        let from = Instant::now();
        SEEN.lock().unwrap().push(Seen { h: h.0 as isize, ..Seen::default() });
        let (ring, keys) = Reader::new().unwrap().ring(h).expect("it rings");
        println!("read in {} ms: {ring:?}", from.elapsed().as_millis());
        println!("picture {:?}", ring.face.and_then(|r| picture(h, r)).map(|p| (p.0, p.1)));
        with(h, |s| s.keys = Some(keys.clone()));
        put_away(id_of(h));
        std::thread::sleep(Duration::from_millis(400));
        assert!(is_below(h), "out of sight");
        assert!(still_rings(&Reader::new().unwrap().parts(h).unwrap().0, &keys), "still read there");
        back(h);
        std::thread::sleep(Duration::from_millis(400));
        assert!(!is_below(h) && !is_clear(h), "and back as it was");
        put_away(id_of(h));
        assert!(press_in(h, std::env::var("NP_PRESS").unwrap() == "answer"));
    }

    /// Follows the stand-in window until it closes. `NP_END`: "unanswered", or
    /// "declined" as if the button had been pressed on the island.
    #[test]
    #[ignore = "needs a stand-in window that rings and closes by itself (NP_WINDOW)"]
    fn live_a_call_nobody_took_is_told_and_a_declined_one_isnt() {
        let _ui = crate::ui_thread();
        let h = HWND(std::env::var("NP_WINDOW").unwrap().parse::<isize>().unwrap() as *mut _);
        let declined = std::env::var("NP_END").unwrap() == "declined";
        SEEN.lock().unwrap().push(Seen { h: h.0 as isize, declined, ..Seen::default() });
        let (tx, rx) = EventSender::new(Default::default());
        follow(h, &tx);
        let all: Vec<AppEvent> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert!(all.iter().any(|e| matches!(e, AppEvent::WindowCall(_))), "it rang");
        assert!(!all.iter().any(|e| matches!(e, AppEvent::TalkBegan(_))));
        assert_eq!(all.iter().any(|e| matches!(e, AppEvent::CalledYou(_))), !declined);
    }
}
