//! A one-line text field in the island: what is typed, and the keyboard,
//! which it takes when clicked and hands back when done.

use std::cell::{Cell, RefCell};

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::DirectWrite::{DWRITE_HIT_TEST_METRICS, IDWriteTextLayout};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VIRTUAL_KEY, VK_CONTROL, VK_DELETE, VK_END, VK_HOME, VK_LEFT, VK_RIGHT, VK_SHIFT};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, SetForegroundWindow};

use crate::layout::RectF;
use crate::ui::edit::{Text, from_utf16};
use crate::ui::painter::{Painter, TextStyle};
use windows::core::BOOL;

pub const MAX_TEXT: usize = 64;
/// What Windows types for Ctrl+A.
const CTRL_A: char = '\u{1}';
/// And for Ctrl+Backspace.
const CTRL_BACKSPACE: char = '\u{7f}';
const CARET_H: f32 = 14.0;

/// The keyboard while something in the island is typed into.
#[derive(Default)]
pub struct Keyboard {
    active: bool,
    /// The window that had the keyboard before, and the island's own.
    prev: Option<isize>,
    own: isize,
}

impl Keyboard {
    pub fn active(&self) -> bool {
        self.active
    }

    /// Takes the keyboard for the island's window.
    pub fn focus(&mut self, hwnd: HWND) {
        if self.has_keyboard() {
            return;
        }
        self.active = true;
        self.own = hwnd.0 as isize;
        let prev = unsafe { GetForegroundWindow() };
        if prev != hwnd {
            self.prev = Some(prev.0 as isize);
        }
        unsafe {
            let _ = SetForegroundWindow(hwnd);
        }
    }

    /// The same without a click to go by, which Windows doesn't always grant:
    /// then nothing changes.
    pub fn focus_unasked(&mut self, hwnd: HWND) {
        let before = unsafe { GetForegroundWindow() };
        if self.has_keyboard() || !crate::taskbar::take_front(hwnd) || unsafe { GetForegroundWindow() } != hwnd {
            return;
        }
        (self.active, self.own) = (true, hwnd.0 as isize);
        if before != hwnd && !before.is_invalid() {
            self.prev = Some(before.0 as isize);
        }
    }

    /// Whether what is typed comes here: the user may have clicked into
    /// another window since.
    pub fn has_keyboard(&self) -> bool {
        self.active && unsafe { GetForegroundWindow() }.0 as isize == self.own
    }

    /// Done, with the keyboard about to go elsewhere by itself.
    pub fn let_go(&mut self) {
        self.active = false;
        self.prev = None;
    }

    /// Gives the keyboard back to the window that had it, unless the user
    /// has already moved on to another.
    pub fn release(&mut self) {
        let ours = self.has_keyboard();
        self.active = false;
        if let Some(h) = self.prev.take().filter(|_| ours) {
            unsafe {
                let _ = SetForegroundWindow(HWND(h as *mut _));
            }
        }
    }

}

/// Where a field was drawn last, for the mouse.
struct Drawn {
    area: RectF,
    lines: Option<IDWriteTextLayout>,
    /// How far its text is moved to the left.
    from: f32,
    hidden: bool,
}

#[derive(Default)]
pub struct Field {
    pub text: String,
    keys: Keyboard,
    /// The caret and where the selection began (bytes); None: at the end.
    at: Option<(usize, usize)>,
    drawn: RefCell<Option<Drawn>>,
    from: Cell<f32>,
}

fn held(key: VIRTUAL_KEY) -> bool {
    unsafe { GetKeyState(key.0.into()) < 0 }
}

/// How far a text `tw` wide moves to the left in a field `w` wide, so that
/// its caret shows; no further than needed.
fn moved_by(from: f32, caret: f32, tw: f32, w: f32) -> f32 {
    from.max(caret + 3.0 - w).min(caret).clamp(0.0, (tw + 3.0 - w).max(0.0))
}

impl Field {
    /// Being typed into, for a picture: without a window.
    #[cfg(test)]
    pub fn typed(text: &str) -> Field {
        Field { text: text.into(), keys: Keyboard { active: true, ..Keyboard::default() }, ..Field::default() }
    }

    fn edit(&self) -> Text {
        let mut t = Text::new(&self.text);
        if let Some((caret, anchor)) = self.at {
            t.go_to(anchor, false);
            t.go_to(caret, true);
        }
        t
    }

    fn change(&mut self, how: impl FnOnce(&mut Text)) {
        let mut t = self.edit();
        how(&mut t);
        let s = t.selection();
        let anchor = if t.caret() == s.start { s.end } else { s.start };
        self.at = (t.caret() < t.as_str().len() || !s.is_empty()).then_some((t.caret(), anchor));
        self.text = t.as_str().into();
    }

    pub fn select_all(&mut self) {
        self.change(Text::select_all);
    }

    /// The caret is within the text, or some of it is selected: the arrows
    /// are meant for it.
    pub fn inside(&self) -> bool {
        self.at.is_some() && !self.text.is_empty()
    }

    /// An arrow, Home, End or Delete. Whether it meant something here.
    pub fn on_key(&mut self, key: VIRTUAL_KEY) -> bool {
        self.key_with(key, held(VK_CONTROL), held(VK_SHIFT))
    }

    fn key_with(&mut self, key: VIRTUAL_KEY, word: bool, select: bool) -> bool {
        if !self.active() {
            return false;
        }
        match key {
            VK_LEFT => self.change(|t| t.left(word, select)),
            VK_RIGHT => self.change(|t| t.right(word, select)),
            VK_HOME => self.change(|t| t.go_to(0, select)),
            VK_END => self.change(|t| t.go_to(t.as_str().len(), select)),
            VK_DELETE => self.change(|t| t.delete(word)),
            _ => return false,
        }
        true
    }

    /// The button went down at a point of the island. In here: the caret goes
    /// there, and the keyboard comes.
    pub fn press(&mut self, x: f32, y: f32, hwnd: HWND) -> bool {
        if !self.drawn.borrow().as_ref().is_some_and(|d| d.area.contains(x, y)) {
            return false;
        }
        self.point(x, held(VK_SHIFT) && self.has_keyboard());
        self.focus(hwnd);
        true
    }

    /// It is still down and has moved: select up to there.
    pub fn drag(&mut self, x: f32) {
        self.point(x, true);
    }

    fn point(&mut self, x: f32, select: bool) {
        let at = self.drawn.borrow().as_ref().and_then(|d| {
            let (mut after, mut inside, mut m) = (BOOL(0), BOOL(0), DWRITE_HIT_TEST_METRICS::default());
            unsafe { d.lines.as_ref()?.HitTestPoint(x - d.area.x + d.from, 1.0, &mut after, &mut inside, &mut m).ok()? };
            let n = m.textPosition + if after.as_bool() { m.length } else { 0 };
            // A dot stands for a character, whatever that is.
            Some(if d.hidden { self.text.char_indices().nth(n as usize).map_or(self.text.len(), |(i, _)| i) } else { from_utf16(&self.text, n) })
        });
        if let Some(at) = at {
            self.change(|t| t.go_to(at, select));
        }
    }

    pub fn active(&self) -> bool {
        self.keys.active()
    }

    pub fn focus(&mut self, hwnd: HWND) {
        self.keys.focus(hwnd);
    }

    pub fn has_keyboard(&self) -> bool {
        self.keys.has_keyboard()
    }

    pub fn let_go(&mut self) {
        self.keys.let_go();
    }

    pub fn release(&mut self) {
        self.keys.release();
    }

    pub fn type_char(&mut self, c: char) {
        match c {
            CTRL_A => self.select_all(),
            '\u{8}' => self.change(|t| t.backspace(false)),
            CTRL_BACKSPACE => self.change(|t| t.backspace(true)),
            '\u{1b}' => (self.text, self.at) = (String::new(), None),
            c if c.is_control() => {}
            c => {
                let gone = self.edit().selected().chars().count();
                if self.text.chars().count() - gone < MAX_TEXT {
                    self.change(|t| t.type_char(c));
                }
            }
        }
    }

    /// Whether Ctrl+A chose all of the text.
    pub fn all_selected(&self) -> bool {
        !self.text.is_empty() && self.edit().selection() == (0..self.text.len())
    }

    /// The text (or `hint` while empty and unused) in `r`, with a caret.
    pub fn draw(&self, p: &mut Painter, r: RectF, hint: &str, size: f32) {
        self.draw_as(p, r, &self.text, hint, size);
    }

    /// The same with a dot for each character: a password.
    pub fn draw_hidden(&self, p: &mut Painter, r: RectF, hint: &str, size: f32) {
        self.draw_as(p, r, &"\u{25CF}".repeat(self.text.chars().count()), hint, size);
    }

    fn draw_as(&self, p: &mut Painter, r: RectF, text: &str, hint: &str, size: f32) {
        let hinting = self.text.is_empty() && !self.active();
        let (text, color) = if hinting { (hint, p.theme.subtext) } else { (text, p.theme.text) };
        let st = TextStyle { size, color, ..TextStyle::default() };
        let tw = p.text_width(text, &st).ceil();
        // The same place in what is shown, which may be dots.
        let hidden = !hinting && text != self.text;
        let upto = |at: usize| if hidden { &text[..self.text[..at].chars().count() * '\u{25CF}'.len_utf8()] } else { &text[..at] };
        let edit = self.edit();
        let caret = if hinting || !self.active() { 0.0 } else { p.caret_after(upto(edit.caret()), &st) };
        // Too long while typing: the part with the caret shows.
        let over = if self.active() { moved_by(self.from.get(), caret, tw, r.w) } else { 0.0 };
        self.from.set(over);
        let lines = if hinting { None } else { p.lines(text, (tw + 2.0).max(r.w), &st) };
        *self.drawn.borrow_mut() = Some(Drawn { area: r, lines, from: over, hidden });
        let clipped = over > 0.0 || (self.active() && tw > r.w);
        if clipped {
            p.push_clip(r);
        }
        let s = edit.selection();
        if self.active() && !hinting && !s.is_empty() {
            // Selected: marked behind, as Windows' fields do.
            let a = p.theme.accent;
            let (x1, x2) = (p.text_width(upto(s.start), &st), p.text_width(upto(s.end), &st));
            let mark = RectF { x: r.x - over + x1 - 1.0, y: r.y + (r.h - CARET_H - 4.0) / 2.0, w: x2 - x1 + 2.0, h: CARET_H + 4.0 };
            p.round_rect(mark, 3.0, crate::config::Rgba(a.0, a.1, a.2, 0x70));
        }
        if clipped {
            p.text(text, RectF { x: r.x - over, w: tw + 2.0, ..r }, &st);
            p.pop_clip();
        } else {
            p.text(text, r, &st);
        }
        if self.active() {
            // A drawn caret, centred in the box (a typed "|" sits low).
            let x = caret_x(r.x, r.w, caret - over);
            let caret = RectF { x, y: r.y + (r.h - CARET_H) / 2.0, w: 1.5, h: CARET_H };
            let c = p.theme.text;
            p.round_rect(caret, 0.75, c);
        }
    }
}

/// Where the caret goes: just after the typed text, never past the field's end.
fn caret_x(field_x: f32, field_w: f32, text_w: f32) -> f32 {
    field_x + text_w.min(field_w - 2.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A window like the island's, in a program nobody has clicked in.
    #[test]
    #[ignore = "takes the keyboard for a moment"]
    fn live_the_keyboard_comes_without_a_click_and_goes_back() {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE};
        let before = unsafe { GetForegroundWindow() };
        let h = unsafe { CreateWindowExW(WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, windows::core::w!("STATIC"), None, WS_POPUP | WS_VISIBLE, 4, 4, 4, 4, None, None, None, None) }.unwrap();
        let mut k = Keyboard::default();
        k.focus_unasked(h);
        let had = k.has_keyboard();
        k.release();
        // Handing over needs messages to be taken, as the app always does.
        for _ in 0..20 {
            let mut m = MSG::default();
            while unsafe { PeekMessageW(&mut m, None, 0, 0, PM_REMOVE) }.as_bool() {
                unsafe { DispatchMessageW(&m) };
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let now = unsafe { GetForegroundWindow() };
        let back = now == before;
        let _ = unsafe { DestroyWindow(h) };
        println!("had it: {had}, given back: {back}");
        assert!(had && back);
    }

    #[test]
    fn caret_sits_after_the_text_and_never_past_the_field() {
        assert_eq!(caret_x(100.0, 80.0, 0.0), 100.0);
        assert_eq!(caret_x(100.0, 80.0, 30.0), 130.0);
        assert_eq!(caret_x(100.0, 80.0, 500.0), 178.0);
    }

    #[test]
    fn typing_edits_the_text() {
        let after = |text: &str, c| {
            let mut f = Field::typed(text);
            f.type_char(c);
            f.text
        };
        assert_eq!(after("ab", 'c'), "abc");
        assert_eq!(after("abc", '\u{8}'), "ab");
        assert_eq!(after("", '\u{8}'), "");
        assert_eq!(after("abc", '\u{1b}'), "");
        assert_eq!(after("ab", '\r'), "ab");
        assert_eq!(after("ab", 'é'), "abé");
        assert_eq!(after("two words", CTRL_BACKSPACE), "two ");
        let long = "x".repeat(MAX_TEXT);
        assert_eq!(after(&long, 'y'), long);
    }

    #[test]
    fn the_arrows_move_the_caret_and_typing_goes_in_there() {
        let mut f = Field::typed("helo");
        assert!(!f.inside(), "at the end, as while typing");
        assert!(f.key_with(VK_LEFT, false, false) && f.inside());
        f.type_char('l');
        assert_eq!(f.text, "hello");
        f.key_with(VK_HOME, false, false);
        f.key_with(VK_DELETE, false, false);
        f.type_char('J');
        assert_eq!(f.text, "Jello");
        f.key_with(VK_END, false, true);
        f.type_char('!');
        assert_eq!(f.text, "J!");
        assert!(!f.inside());
        // Emptied from outside, as after sending: nothing points past its end.
        f.key_with(VK_LEFT, false, false);
        f.text.clear();
        f.type_char('a');
        assert_eq!(f.text, "a");
        assert!(!Field::default().key_with(VK_LEFT, false, false), "not typed into");
    }

    #[test]
    fn a_click_puts_the_caret_there_behind_dots_too() {
        use crate::ui::painter::shot;
        let r = RectF { x: 10.0, y: 4.0, w: 100.0, h: 30.0 };
        for hidden in [false, true] {
            let mut f = Field::typed("wéird one");
            let draw = |f: &Field| shot::drawn(&shot::device(), (200, 40), 1.0, (0, 0), crate::config::Rgba(0, 0, 0, 0), |p| if hidden { f.draw_hidden(p, r, "", 13.0) } else { f.draw(p, r, "", 13.0) });
            draw(&f);
            assert!(!f.press(5.0, 10.0, HWND::default()));
            f.point(10.0, false);
            f.type_char('>');
            assert_eq!(f.text, ">wéird one");
            draw(&f);
            f.point(10.0, false);
            f.point(109.0, true);
            assert!(f.all_selected());
        }
    }

    #[test]
    fn a_long_text_shows_where_its_caret_is() {
        assert_eq!(moved_by(0.0, 50.0, 50.0, 100.0), 0.0);
        assert_eq!(moved_by(0.0, 300.0, 300.0, 100.0), 203.0);
        // Back within what shows, nothing moves; further, it follows.
        assert_eq!(moved_by(203.0, 250.0, 300.0, 100.0), 203.0);
        assert_eq!(moved_by(203.0, 120.0, 300.0, 100.0), 120.0);
        assert_eq!(moved_by(203.0, 20.0, 40.0, 100.0), 0.0);
    }

    #[test]
    fn ctrl_a_selects_everything_and_the_next_key_replaces_it() {
        let mut f = Field::typed("chrome");
        f.type_char(CTRL_A);
        assert!(f.all_selected() && f.text == "chrome");
        f.type_char('x');
        assert!(!f.all_selected());
        assert_eq!(f.text, "x");
        f.type_char(CTRL_A);
        f.type_char('\u{8}');
        assert_eq!(f.text, "", "Backspace clears what is selected");
        // Nothing to select in an empty field.
        f.type_char(CTRL_A);
        assert!(!f.all_selected());
    }
}
