//! What a right-click on an app or a file offers, in Start and in the island's
//! Search tab. It is drawn within the window it belongs to: one of its own
//! would take the keyboard, and Start closes when it loses that.

use std::path::Path;

use windows::Win32::Foundation::HWND;

use super::pins::{self, PinTarget};
use crate::config::Rgba;
use crate::i18n::tr;
use crate::layout::RectF;
use crate::search::{Found, Target, shell};
use crate::ui::painter::{Painter, TextStyle};

const ROW_H: f32 = 29.0;
const HEAD_H: f32 = 25.0;
const PAD: f32 = 5.0;
const ICON_W: f32 = 34.0;
const LEAST_W: f32 = 180.0;
const MOST_W: f32 = 300.0;
const RADIUS: f32 = 10.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Line {
    Open,
    Admin,
    Location,
    CopyPath,
    Pin,
    Unpin,
}

impl Line {
    fn label(self) -> &'static str {
        match self {
            Line::Open => tr("Open"),
            Line::Admin => tr("Run as administrator"),
            Line::Location => tr("Open file location"),
            Line::CopyPath => tr("Copy path"),
            Line::Pin => tr("Pin to taskbar"),
            Line::Unpin => tr("Unpin from taskbar"),
        }
    }

    fn glyph(self) -> char {
        match self {
            Line::Open => '\u{E8A7}',
            Line::Admin => '\u{E7EF}',
            Line::Location => '\u{E838}',
            Line::CopyPath => '\u{E8C8}',
            Line::Pin => '\u{E718}',
            Line::Unpin => '\u{E77A}',
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AppMenu {
    /// What it is about, written as a pin is: a path, or an app's id in the
    /// Applications folder.
    pub entry: String,
    /// The result it was opened on, to remember that it was used.
    pub found: Option<Found>,
    name: String,
    /// The file to show in its folder.
    file: Option<String>,
    lines: Vec<Line>,
    /// Where the pointer was, and the room there is.
    at: (f32, f32),
    room: RectF,
    /// Known once it has been drawn: as wide as its words.
    rect: Option<RectF>,
    hover: Option<usize>,
}

/// What there is to offer for an app. `file`: its program or shortcut is known.
fn app_lines(admin: bool, file: bool, pinned: Option<bool>) -> Vec<Line> {
    let mut v = vec![Line::Open];
    v.extend(admin.then_some(Line::Admin));
    v.extend(file.then_some(Line::Location));
    v.extend(pinned.map(|p| if p { Line::Unpin } else { Line::Pin }));
    v
}

/// Where a menu of this size goes: down and right of the pointer, or as far
/// from there as it takes to be whole.
fn place(at: (f32, f32), (w, h): (f32, f32), room: RectF) -> RectF {
    let x = at.0.min(room.x + room.w - w).max(room.x);
    let y = at.1.min(room.y + room.h - h).max(room.y);
    RectF { x, y, w, h }
}

fn is_program(path: &str) -> bool {
    Path::new(path).extension().is_some_and(|e| ["exe", "bat", "cmd", "msc"].iter().any(|k| e.eq_ignore_ascii_case(k)))
}

/// The program, or else the shortcut, that stands behind an entry. A Store
/// app's folder is closed to everybody: it has none.
fn file_of(entry: &str) -> Option<String> {
    let there = |p: &String| p.contains(":\\") && !p.to_lowercase().contains(r"\windowsapps\") && Path::new(p).is_file();
    let program = match pins::pin_target(entry) {
        PinTarget::App(id) if id.contains('!') => None,
        PinTarget::App(id) => pins::keys_for(entry).exe.filter(there).or_else(|| pins::program_of_app(&id)).or(Some(id)),
        PinTarget::Path(_) => pins::keys_for(entry).exe,
    };
    program.filter(there).or_else(|| Some(entry.to_string()).filter(there))
}

/// Whether a packaged app is a desktop program inside: only those can run as
/// administrator.
fn is_desktop_app(id: &str) -> bool {
    let manifest = || std::fs::read_to_string(super::jumplist::package_install_dir(id.split_once('!')?.0)?.join("AppxManifest.xml")).ok();
    manifest().is_some_and(|m| m.contains("Windows.FullTrustApplication"))
}

impl AppMenu {
    /// For the app `entry`; `pins`: what the dock has, when it is there.
    pub fn of_app(entry: &str, name: &str, pins: Option<&[String]>, at: (f32, f32), room: RectF) -> AppMenu {
        let file = file_of(entry);
        let admin = match pins::pin_target(entry) {
            PinTarget::App(id) if id.contains('!') => is_desktop_app(&id),
            _ => file.as_deref().is_some_and(is_program),
        };
        let lines = app_lines(admin, file.is_some(), pins.map(|p| pins::slot_of(p, entry).is_some()));
        AppMenu { entry: entry.into(), found: None, name: name.into(), file, lines, at, room, rect: None, hover: None }
    }

    /// For a result; None where opening is all there is to do.
    pub fn of_found(f: &Found, pins: Option<&[String]>, at: (f32, f32), room: RectF) -> Option<AppMenu> {
        let menu = match &f.target {
            Target::App(id) => AppMenu::of_app(&format!("{}{id}", pins::APPS_FOLDER_SHELL), f.shown_name(), pins, at, room),
            Target::File(path) => {
                let lines = vec![Line::Open, Line::Location, Line::CopyPath];
                AppMenu { entry: path.clone(), found: None, name: f.shown_name().into(), file: Some(path.clone()), lines, at, room, rect: None, hover: None }
            }
            _ => return None,
        };
        Some(AppMenu { found: Some(f.clone()), ..menu })
    }

    /// What there is besides opening it, with a sign for each.
    pub fn others(&self) -> impl Iterator<Item = (usize, char)> + '_ {
        self.lines.iter().enumerate().filter(|(_, l)| **l != Line::Open).map(|(i, l)| (i, l.glyph()))
    }

    pub fn line(&self, i: usize) -> Option<Line> {
        self.lines.get(i).copied()
    }

    fn row(rect: RectF, i: usize) -> RectF {
        RectF { x: rect.x + PAD, y: rect.y + PAD + HEAD_H + i as f32 * ROW_H, w: rect.w - 2.0 * PAD, h: ROW_H }
    }

    /// Its lines as last drawn.
    pub fn rows(&self) -> Vec<RectF> {
        self.rect.map(|r| (0..self.lines.len()).map(|i| Self::row(r, i)).collect()).unwrap_or_default()
    }

    /// The line at this point; `Err` where the menu isn't.
    pub fn hit(&self, x: f32, y: f32) -> Result<Option<usize>, ()> {
        match self.rect {
            Some(r) if r.contains(x, y) => Ok(self.rows().iter().position(|r| r.contains(x, y))),
            _ => Err(()),
        }
    }

    /// True: draw again.
    pub fn point_at(&mut self, line: Option<usize>) -> bool {
        std::mem::replace(&mut self.hover, line) != line
    }

    pub fn paint(&mut self, p: &mut Painter) {
        let theme = p.theme.clone();
        let dark = p.is_dark();
        let st = TextStyle { size: 12.5, color: theme.text, ..TextStyle::default() };
        let words = self.lines.iter().map(|l| p.text_width(l.label(), &st)).fold(0.0, f32::max).ceil();
        let w = (words + ICON_W + 2.0 * PAD + 14.0).clamp(LEAST_W, MOST_W).min(self.room.w);
        let r = place(self.at, (w, 2.0 * PAD + HEAD_H + self.lines.len() as f32 * ROW_H), self.room);
        self.rect = Some(r);
        let (ground, edge) = if dark { (Rgba(0x2A, 0x2C, 0x31, 0xFC), Rgba(0xFF, 0xFF, 0xFF, 0x26)) } else { (Rgba(0xFA, 0xFA, 0xFC, 0xFC), Rgba(0x00, 0x00, 0x00, 0x20)) };
        // A soft shadow lifts it off what is under it.
        for (out, a) in [(5.0, 0x10), (3.0, 0x18), (1.0, 0x24)] {
            p.round_rect(RectF { x: r.x - out, y: r.y - out + 1.0, w: r.w + 2.0 * out, h: r.h + 2.0 * out }, RADIUS + out, Rgba(0, 0, 0, a));
        }
        p.round_rect(r, RADIUS, ground);
        p.round_rect_stroke(r, RADIUS, p.hairline(), edge);
        let head = RectF { x: r.x + PAD + 10.0, y: r.y + PAD, w: r.w - 2.0 * PAD - 20.0, h: HEAD_H };
        p.text(&self.name, head, &TextStyle { size: 11.0, weight: 600, color: theme.subtext, ..TextStyle::default() });
        for (i, l) in self.lines.iter().enumerate() {
            let row = Self::row(r, i);
            if self.hover == Some(i) {
                p.round_rect(row, 7.0, Rgba(theme.text.0, theme.text.1, theme.text.2, 0x1E));
            }
            p.icon(l.glyph(), RectF { w: ICON_W, ..row }, 13.0, theme.text);
            p.text(l.label(), RectF { x: row.x + ICON_W, w: row.w - ICON_W - 6.0, ..row }, &st);
        }
    }

    /// Does what `line` says, but for pinning, which is the dock's. True: the
    /// window it was in has done its work.
    pub fn run(&self, line: Line, hwnd: HWND) -> bool {
        use crate::clipboard::watch::{Payload, write};
        match line {
            Line::Open => super::startmenu::launch(&self.entry),
            Line::Admin => shell::run_entry_as_admin(&self.entry),
            Line::Location => {
                if let Some(f) = &self.file {
                    shell::show_in_folder(f);
                }
            }
            Line::CopyPath => {
                if let Err(e) = write(hwnd, Payload::Text(self.file.as_deref().unwrap_or(&self.entry))) {
                    crate::log::debug(&format!("copying a path failed: {e}"));
                }
                return false;
            }
            Line::Pin | Line::Unpin => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOM: RectF = RectF { x: 10.0, y: 20.0, w: 460.0, h: 400.0 };

    #[test]
    fn an_app_offers_only_what_can_be_done_with_it() {
        assert_eq!(app_lines(true, true, Some(false)), [Line::Open, Line::Admin, Line::Location, Line::Pin]);
        assert_eq!(app_lines(false, false, Some(true)), [Line::Open, Line::Unpin], "a Store app that is pinned");
        assert_eq!(app_lines(true, true, None), [Line::Open, Line::Admin, Line::Location], "without the dock nothing is pinned");
    }

    #[test]
    fn a_menu_is_whole_wherever_it_is_asked_for() {
        let size = (200.0, 150.0);
        assert_eq!(place((100.0, 100.0), size, ROOM), RectF { x: 100.0, y: 100.0, w: 200.0, h: 150.0 });
        let r = place((465.0, 415.0), size, ROOM);
        assert_eq!((r.x + r.w, r.y + r.h), (470.0, 420.0));
        assert_eq!(place((0.0, 0.0), (200.0, 900.0), ROOM).y, 20.0, "too high: its first lines count");
    }

    #[test]
    fn a_file_is_opened_shown_or_its_path_copied_and_a_page_has_no_menu() {
        let found = |target| Found { name: "x".into(), detail: String::new(), target };
        let m = AppMenu::of_found(&found(Target::File(r"C:\a\x.txt".into())), None, (0.0, 0.0), ROOM).unwrap();
        assert_eq!((m.line(0), m.line(1), m.line(2), m.line(3)), (Some(Line::Open), Some(Line::Location), Some(Line::CopyPath), None));
        assert!(AppMenu::of_found(&found(Target::Web("x".into())), None, (0.0, 0.0), ROOM).is_none());
    }

    /// How many of this PC's apps have which lines; no names.
    #[test]
    #[ignore = "reads this PC's apps: says how many offer what"]
    fn live_what_the_apps_here_offer() {
        let _ui = crate::ui_thread();
        let all = shell::app_list();
        let (mut admin, mut file, mut store, mut slowest) = (0, 0, 0, 0);
        for (name, id) in &all {
            let from = std::time::Instant::now();
            let m = AppMenu::of_app(&format!("{}{id}", pins::APPS_FOLDER_SHELL), name, Some(&[]), (0.0, 0.0), ROOM);
            slowest = slowest.max(from.elapsed().as_millis());
            admin += usize::from(m.lines.contains(&Line::Admin));
            file += usize::from(m.lines.contains(&Line::Location));
            store += usize::from(id.contains('!'));
        }
        println!("{} apps, {store} of them packaged: {admin} as administrator, {file} with a location; slowest {slowest} ms", all.len());
    }

    #[test]
    fn an_app_known_by_its_plain_place_offers_as_much() {
        let dir = std::env::var("SystemRoot").unwrap();
        let m = AppMenu::of_app(&format!(r"{}{dir}\System32\notepad.exe", pins::APPS_FOLDER_SHELL), "Notepad", None, (0.0, 0.0), ROOM);
        assert_eq!(m.lines, [Line::Open, Line::Admin, Line::Location]);
    }

    #[test]
    fn windows_own_notepad_can_run_as_administrator_and_be_found_in_its_folder() {
        let dir = std::env::var("SystemRoot").unwrap();
        let m = AppMenu::of_app(&format!(r"{dir}\System32\notepad.exe"), "Notepad", Some(&[]), (0.0, 0.0), ROOM);
        assert_eq!(m.lines, [Line::Open, Line::Admin, Line::Location, Line::Pin]);
        assert!(m.hit(5.0, 5.0).is_err(), "not drawn yet: nowhere");
    }
}
