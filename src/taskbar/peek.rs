//! Previews of an app's windows beside its button: live pictures Windows
//! itself draws (DWM thumbnails) on our glass, each with its title and a
//! close button. The popup never takes focus; the host opens it when the
//! pointer rests on a button and closes it once the pointer has left both.
//!
//! Its window is a strip along the whole dock and stays put: only the glass in
//! it goes from button to button. Windows' pictures can't ride on our visuals'
//! springs, so everything is moved together, frame by frame (`step`).

use std::sync::Once;

use windows::Foundation::Numerics::Vector2;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE, DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE,
    DWMWA_USE_HOSTBACKDROPBRUSH, DwmQueryThumbnailSourceSize, DwmRegisterThumbnail, DwmSetWindowAttribute, DwmUnregisterThumbnail,
    DwmUpdateThumbnailProperties,
};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::Graphics::Gdi::{CreateRectRgn, SetWindowRgn};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, HWND_TOPMOST, IDC_ARROW, LoadCursorW, MA_NOACTIVATE, RegisterClassExW, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SetWindowPos, WM_MOUSEACTIVATE, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{BOOL, PCWSTR, Result, w};

use super::bar::approach;
use super::geometry::{self, Side};
use crate::config::{Rgba, Theme};
use crate::layout::{RectF, RectI};
use crate::log;
use crate::monitors::MonitorInfo;
use crate::render::device::RenderDevice;
use crate::render::island::IslandVisual;
use crate::ui::painter::{Align, TextCache, TextStyle, draw_on};
use crate::i18n::tr;

pub const CLASS: PCWSTR = w!("SkerrinPeek");

/// Sizes (DIP): the popup's padding, a card's padding, its title row, its
/// picture's box, the gap between cards, and the gap from the dock.
const PAD: f32 = 6.0;
const CARD_PAD: f32 = 8.0;
const TITLE_H: f32 = 28.0;
const PIC_W: f32 = 200.0;
const PIC_H: f32 = 112.0;
const GAP: f32 = 2.0;
const DOCK_GAP: f32 = 8.0;
const RADIUS: f32 = 12.0;
const CARD_RADIUS: f32 = 8.0;
const PICTURE_RADIUS: f32 = 4.0;
const CLOSE: f32 = 24.0;
const CLOSE_GLYPH: char = '\u{E8BB}';
const APP_GLYPH: char = '\u{ECAA}';
const TITLE: f32 = 12.0;
/// The app's icon before each title, and the gap after it.
const ICON: f32 = 16.0;
const ICON_GAP: f32 = 7.0;
/// Behind the window in front, and behind each picture.
const FRONT_ALPHA: u8 = 0x10;
const WELL_ALPHA: u8 = 0x0C;
/// How far it rises as it comes (DIP): within the gap to the dock.
const RISE: f32 = DOCK_GAP;
/// Approach rates (1/s) at normal pace: coming and going, gliding to another
/// button, and its pictures fading in.
const LEVEL_RATE: f32 = 13.0;
const GLIDE_RATE: f32 = 13.0;
const PICTURE_RATE: f32 = 9.0;
const HOVER_ALPHA: u8 = 0x24;

const CARD_W: f32 = PIC_W + 2.0 * CARD_PAD;
const CARD_H: f32 = TITLE_H + PIC_H + CARD_PAD;

/// One window's card (DIP, from the popup's corner).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Card {
    pub rect: RectF,
    pub title: RectF,
    pub close: RectF,
    /// The box its picture is fitted into.
    pub picture: RectF,
}

/// `n` cards along the dock, and the popup's size.
pub fn cards(n: usize, vertical: bool) -> (Vec<Card>, (f32, f32)) {
    let card = |i: usize| {
        let at = i as f32;
        let (x, y) = if vertical { (PAD, PAD + at * (CARD_H + GAP)) } else { (PAD + at * (CARD_W + GAP), PAD) };
        let close = RectF { x: x + CARD_W - CLOSE - 4.0, y: y + (TITLE_H - CLOSE) / 2.0, w: CLOSE, h: CLOSE };
        Card {
            rect: RectF { x, y, w: CARD_W, h: CARD_H },
            title: RectF { x: x + CARD_PAD, y, w: close.x - x - CARD_PAD - 4.0, h: TITLE_H },
            close,
            picture: RectF { x: x + CARD_PAD, y: y + TITLE_H, w: PIC_W, h: PIC_H },
        }
    };
    let long = |size: f32| 2.0 * PAD + n as f32 * size + n.saturating_sub(1) as f32 * GAP;
    let size = if vertical { (2.0 * PAD + CARD_W, long(CARD_H)) } else { (long(CARD_W), 2.0 * PAD + CARD_H) };
    ((0..n).map(card).collect(), size)
}

/// Whether `n` previews fit on a screen `room` DIP long (along the dock).
pub fn fits(n: usize, vertical: bool, room: f32) -> bool {
    let (_, (w, h)) = cards(n, vertical);
    n > 0 && (if vertical { h } else { w }) + 2.0 * DOCK_GAP <= room
}

/// A picture `src` large, whole, in the middle of `area`; never enlarged.
pub fn fitted(src: (f32, f32), area: RectF) -> RectF {
    let k = (area.w / src.0.max(1.0)).min(area.h / src.1.max(1.0)).min(1.0);
    let (w, h) = (src.0 * k, src.1 * k);
    RectF { x: area.x + (area.w - w) / 2.0, y: area.y + (area.h - h) / 2.0, w, h }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeekHit {
    Open(usize),
    Close(usize),
}

pub fn hit(cards: &[Card], x: f32, y: f32) -> Option<PeekHit> {
    let i = cards.iter().position(|c| c.rect.contains(x, y))?;
    Some(if cards[i].close.contains(x, y) { PeekHit::Close(i) } else { PeekHit::Open(i) })
}

/// A window's live picture; unregistered when dropped.
struct Thumb(isize);

impl Thumb {
    /// Registers `source`'s picture on `dest`. `None` when Windows has none.
    fn new(dest: HWND, source: HWND) -> Option<Thumb> {
        unsafe { DwmRegisterThumbnail(dest, source) }.ok().map(Thumb)
    }

    fn source_size(&self) -> Option<(f32, f32)> {
        let s = unsafe { DwmQueryThumbnailSourceSize(self.0) }.ok()?;
        (s.cx > 0 && s.cy > 0).then_some((s.cx as f32, s.cy as f32))
    }

    /// Shows its part `src` at `r` (physical px in the popup), `opacity` (0 to
    /// 1) strong.
    fn place(&self, r: RECT, src: RECT, opacity: f32) -> Result<()> {
        let p = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_RECTSOURCE | DWM_TNP_VISIBLE | DWM_TNP_OPACITY | DWM_TNP_SOURCECLIENTAREAONLY,
            rcDestination: r,
            rcSource: src,
            opacity: (opacity.clamp(0.0, 1.0) * 255.0).round() as u8,
            fVisible: BOOL(1),
            fSourceClientAreaOnly: BOOL(0),
            ..Default::default()
        };
        unsafe { DwmUpdateThumbnailProperties(self.0, &p) }
    }
}

impl Drop for Thumb {
    fn drop(&mut self) {
        unsafe {
            let _ = DwmUnregisterThumbnail(self.0);
        }
    }
}

fn register_class() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        let Ok(instance) = GetModuleHandleW(None) else { return };
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    });
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    if let Some(r) = super::route(hwnd, msg, wp, lp) {
        return r;
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// Where the glass is along the dock, in its window (physical px).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Glass {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl Glass {
    fn of(r: RectI, window: RectI) -> Glass {
        Glass { x: (r.left - window.left) as f32, y: (r.top - window.top) as f32, w: r.width() as f32, h: r.height() as f32 }
    }

    /// A step towards `to`; whether there are more.
    fn step(&mut self, to: Glass, dt: f32, pace: f32, animate: bool) -> bool {
        let go = |v: &mut f32, to: f32| approach(v, to, dt, GLIDE_RATE, pace, 0.5, animate).active;
        // All four, not just until the first that moves.
        let moves = [go(&mut self.x, to.x), go(&mut self.y, to.y), go(&mut self.w, to.w), go(&mut self.h, to.h)];
        moves.contains(&true)
    }

    /// Where contents `size` large go: in its middle, on whole pixels.
    fn middle(&self, size: (f32, f32)) -> (f32, f32) {
        ((self.x + (self.w - size.0) / 2.0).round(), (self.y + (self.h - size.1) / 2.0).round())
    }
}

/// The window the previews at `rect` move in: along the whole screen, and as
/// far as the dock.
fn strip_for(rect: RectI, screen: RectI, gap: i32, side: Side) -> RectI {
    match side {
        Side::Bottom => RectI { left: screen.left, right: screen.right, bottom: rect.bottom + gap, ..rect },
        Side::Top => RectI { left: screen.left, right: screen.right, top: rect.top - gap, ..rect },
        Side::Left => RectI { top: screen.top, bottom: screen.bottom, left: rect.left - gap, ..rect },
        Side::Right => RectI { top: screen.top, bottom: screen.bottom, right: rect.right + gap, ..rect },
    }
}

/// From its place towards the dock, by `d`.
fn towards_dock(side: Side, d: f32) -> (f32, f32) {
    match side {
        Side::Bottom => (0.0, d),
        Side::Top => (0.0, -d),
        Side::Left => (-d, 0.0),
        Side::Right => (d, 0.0),
    }
}

/// What shows of a picture `src` large at `r` when only `view` can be seen:
/// where, and which part of it. `None` when nothing does.
fn cropped(r: RectI, src: (f32, f32), view: RectI) -> Option<(RECT, RECT)> {
    let d = RECT { left: r.left.max(view.left), top: r.top.max(view.top), right: r.right.min(view.right), bottom: r.bottom.min(view.bottom) };
    if d.right <= d.left || d.bottom <= d.top {
        return None;
    }
    let part = |v: i32, from: i32, long: i32, of: f32| ((v - from) as f32 / long.max(1) as f32 * of).round() as i32;
    let (x, y) = (|v| part(v, r.left, r.width(), src.0), |v| part(v, r.top, r.height(), src.1));
    Some((d, RECT { left: x(d.left), top: y(d.top), right: x(d.right), bottom: y(d.bottom) }))
}

/// A window's picture, how large it is, and its place in the contents
/// (physical px).
struct Picture {
    thumb: Thumb,
    src: (f32, f32),
    at: RectI,
}

/// An app's pictures.
struct Pictures {
    all: Vec<Option<Picture>>,
    /// How large the contents are (physical px).
    size: (f32, f32),
}

impl Pictures {
    /// With the contents at `at`, as far as they are inside the glass `view`:
    /// our own clip doesn't reach them.
    fn put(&self, at: (f32, f32), view: RectI, opacity: f32) {
        let (dx, dy) = (at.0.round() as i32, at.1.round() as i32);
        for p in self.all.iter().flatten() {
            let r = RectI { left: p.at.left + dx, top: p.at.top + dy, right: p.at.right + dx, bottom: p.at.bottom + dy };
            let (r, src, opacity) = match cropped(r, p.src, view) {
                Some((r, src)) => (r, src, opacity),
                None => (RECT { left: r.left, top: r.top, right: r.left + 1, bottom: r.top + 1 }, RECT { right: 1, bottom: 1, ..Default::default() }, 0.0),
            };
            if let Err(e) = p.thumb.place(r, src, opacity) {
                log::debug(&format!("taskbar preview failed: {e}"));
            }
        }
    }
}

/// The previews on screen.
pub struct Peek {
    pub hwnd: HWND,
    /// Whose windows these are (a group key), and from which bar.
    pub key: String,
    pub bar: usize,
    /// The button it hangs from (screen px).
    pub anchor: RectI,
    /// Where it is, or is going (screen px).
    pub rect: RectI,
    pub windows: Vec<isize>,
    pub hover: Option<PeekHit>,
    pub tracking: bool,
    /// Looks in a row that found the pointer elsewhere.
    pub away: u32,
    cards: Vec<Card>,
    visual: IslandVisual,
    scale: f32,
    side: Side,
    /// Its window (see the module's notes).
    window: RectI,
    glass: Glass,
    /// How far it has come (0 to 1), and whether it stays.
    level: f32,
    stays: bool,
    /// How far this app's pictures have faded in, and the last one's out.
    shown: f32,
    settled: bool,
    /// Dropped before the window they are on.
    pictures: Pictures,
    before: Option<Pictures>,
}

/// What to show and where.
pub struct PeekOf<'a> {
    pub key: &'a str,
    pub bar: usize,
    pub anchor: RectI,
    pub monitor: &'a MonitorInfo,
    pub side: Side,
    pub windows: Vec<isize>,
}

impl Peek {
    /// Opens it, unseen: `step` brings it in.
    pub fn open(dev: &RenderDevice, theme: &Theme, of: PeekOf) -> Result<Peek> {
        register_class();
        let s = of.monitor.scale;
        let (_, rect, window) = Peek::places(&of);
        let ex = WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP;
        let hwnd = unsafe {
            CreateWindowExW(ex, CLASS, w!("Skerrin previews"), WS_POPUP, window.left, window.top, window.width(), window.height(), None, None, Some(GetModuleHandleW(None)?.into()), None)?
        };
        let built = (|| {
            let on = BOOL(1);
            unsafe {
                let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_HOSTBACKDROPBRUSH, (&on as *const BOOL).cast(), size_of::<BOOL>() as u32);
            }
            let mut visual = IslandVisual::beneath(dev, hwnd)?;
            visual.set_pace(super::pace());
            // As dark, and as clearly edged, as the dock it belongs to.
            visual.enable_glass_shell();
            visual.set_theme(theme)?;
            Ok(visual)
        })();
        let visual = match built {
            Ok(v) => v,
            Err(e) => {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                return Err(e);
            }
        };
        // From here, Drop destroys the window.
        let mut peek = Peek {
            hwnd,
            key: String::new(),
            bar: of.bar,
            anchor: of.anchor,
            rect,
            windows: Vec::new(),
            hover: None,
            tracking: false,
            away: 0,
            cards: Vec::new(),
            visual,
            scale: s,
            side: of.side,
            window,
            glass: Glass::of(rect, window),
            level: 0.0,
            stays: true,
            shown: 0.0,
            settled: false,
            pictures: Pictures { all: Vec::new(), size: (0.0, 0.0) },
            before: None,
        };
        peek.fill(dev, of)?;
        // They come with the glass, not after it.
        peek.shown = 1.0;
        peek.place()?;
        Ok(peek)
    }

    /// The cards, where they go on screen, and the window for them.
    fn places(of: &PeekOf) -> (Vec<Card>, RectI, RectI) {
        let s = of.monitor.scale;
        let (cards, size) = cards(of.windows.len(), of.side.is_vertical());
        let (w, h) = ((size.0 * s).round() as i32, (size.1 * s).round() as i32);
        let gap = (DOCK_GAP * s).round() as i32;
        let rect = geometry::beside(of.anchor, w, h, of.monitor.rect, gap, of.side);
        (cards, rect, strip_for(rect, of.monitor.rect, gap, of.side))
    }

    /// Goes over to another app, or to the same one's windows as they are now.
    /// Its contents are to be drawn again.
    pub fn turn(&mut self, dev: &RenderDevice, of: PeekOf) -> Result<()> {
        let same = self.key == of.key && self.windows == of.windows;
        self.hover = None;
        self.visual.set_highlight_now(None, 0.0, Rgba(0, 0, 0, 0))?;
        self.fill(dev, of)?;
        if same {
            // Only its button moved.
            self.before = None;
            self.shown = 1.0;
        }
        self.place()
    }

    fn fill(&mut self, dev: &RenderDevice, of: PeekOf) -> Result<()> {
        let (cards, rect, window) = Peek::places(&of);
        if window != self.window {
            // The dock is thicker or lies elsewhere now.
            self.glass.x += (self.window.left - window.left) as f32;
            self.glass.y += (self.window.top - window.top) as f32;
            self.window = window;
            unsafe { SetWindowPos(self.hwnd, None, window.left, window.top, window.width(), window.height(), SWP_NOACTIVATE | SWP_NOZORDER)? };
        }
        let size = (rect.width() as f32, rect.height() as f32);
        self.scale = of.monitor.scale;
        self.visual.resize_content(dev, size.0, size.1)?;
        (self.key, self.bar, self.anchor, self.rect) = (of.key.to_string(), of.bar, of.anchor, rect);
        (self.windows, self.cards) = (of.windows, cards);
        let now = Pictures { all: self.take_pictures(), size };
        self.before = Some(std::mem::replace(&mut self.pictures, now));
        (self.shown, self.stays, self.settled, self.away) = (0.0, true, false, 0);
        self.clip();
        Ok(())
    }

    /// The window takes the pointer, and draws, only where the glass is or is
    /// going: everything beside it belongs to what is underneath.
    fn clip(&self) {
        let to = Glass::of(self.rect, self.window);
        let g = self.glass;
        let (left, top) = (g.x.min(to.x).floor() as i32, g.y.min(to.y).floor() as i32);
        let (right, bottom) = ((g.x + g.w).max(to.x + to.w).ceil() as i32, (g.y + g.h).max(to.y + to.h).ceil() as i32);
        // It rises out of the gap to the dock.
        let d = if self.settled { 0.0 } else { (RISE * self.scale).ceil() };
        let (dx, dy) = towards_dock(self.side, d);
        let (dx, dy) = (dx as i32, dy as i32);
        unsafe {
            // The window owns the region from here on.
            let region = CreateRectRgn(left + dx.min(0), top + dy.min(0), right + dx.max(0), bottom + dy.max(0));
            if SetWindowRgn(self.hwnd, Some(region), false) == 0 {
                log::debug("taskbar previews' region failed");
            }
        }
    }

    /// Off it goes; `at_rest` once it is gone.
    pub fn leave(&mut self) {
        (self.stays, self.settled) = (false, false);
    }

    pub fn at_rest(&self) -> bool {
        self.settled
    }

    /// The next frame.
    pub fn step(&mut self, dt: f32, pace: f32, animate: bool) {
        if self.settled {
            return;
        }
        let to = if self.stays { 1.0 } else { 0.0 };
        let comes = approach(&mut self.level, to, dt, LEVEL_RATE, pace, 0.01, animate).active;
        let glides = self.glass.step(Glass::of(self.rect, self.window), dt, pace, animate);
        let fades = approach(&mut self.shown, 1.0, dt, PICTURE_RATE, pace, 0.01, animate).active;
        self.settled = !(comes || glides || fades);
        if let Err(e) = self.place() {
            log::debug(&format!("taskbar previews' frame failed: {e}"));
        }
        if self.settled {
            self.before = None;
            self.clip();
        }
    }

    /// Puts the glass, its contents and Windows' pictures where they are now.
    fn place(&mut self) -> Result<()> {
        let g = self.glass;
        let (left, top) = (g.x.round(), g.y.round());
        let size = Vector2 { x: (g.x + g.w).round() - left, y: (g.y + g.h).round() - top };
        self.visual.set_shape(size, Vector2 { x: left, y: top }, RADIUS * self.scale, None, 0.0, false)?;
        let at = g.middle(self.pictures.size);
        self.visual.put_content(Vector2 { x: at.0, y: at.1 })?;
        self.visual.set_content_opacity(self.shown)?;
        let (dx, dy) = towards_dock(self.side, ((1.0 - self.level) * RISE * self.scale).round());
        self.visual.put(Vector2 { x: dx, y: dy }, self.level)?;
        let (l, t) = (left + dx, top + dy);
        let view = RectI { left: l as i32, top: t as i32, right: (l + size.x) as i32, bottom: (t + size.y) as i32 };
        self.pictures.put((at.0 + dx, at.1 + dy), view, self.level * self.shown);
        if let Some(b) = &self.before {
            let at = g.middle(b.size);
            // Gone well before the new ones are there: two sets look messy.
            b.put((at.0 + dx, at.1 + dy), view, self.level * (1.0 - 2.5 * self.shown));
        }
        Ok(())
    }

    fn take_pictures(&self) -> Vec<Option<Picture>> {
        let px = |v: f32| (v * self.scale).round() as i32;
        let one = |(h, c): (&isize, &Card)| {
            let thumb = Thumb::new(self.hwnd, HWND(*h as *mut _))?;
            let src = thumb.source_size()?;
            let r = fitted((src.0 / self.scale, src.1 / self.scale), c.picture);
            Some(Picture { thumb, src, at: RectI { left: px(r.x), top: px(r.y), right: px(r.x + r.w), bottom: px(r.y + r.h) } })
        };
        self.windows.iter().zip(&self.cards).map(one).collect()
    }

    /// Draws the app's icon, the titles (one per window) and close buttons.
    pub fn draw(&self, dev: &RenderDevice, text: &TextCache, theme: &Theme, titles: &[(String, bool)], icon: Option<&ID2D1Bitmap1>) {
        let tone = |a: u8| Rgba(theme.text.0, theme.text.1, theme.text.2, a);
        let res = draw_on(self.visual.content_surface(), &dev.dwrite, text, theme, self.scale, |p| {
            for ((c, (title, front)), picture) in self.cards.iter().zip(titles).zip(&self.pictures.all) {
                if *front {
                    p.round_rect(c.rect, CARD_RADIUS, tone(FRONT_ALPHA));
                }
                p.round_rect(c.picture, PICTURE_RADIUS, tone(WELL_ALPHA));
                let mut room = c.title;
                if let Some(bmp) = icon {
                    p.scaled_image(bmp, RectF { x: room.x, y: room.y + (room.h - ICON) / 2.0, w: ICON, h: ICON });
                    room = RectF { x: room.x + ICON + ICON_GAP, w: room.w - ICON - ICON_GAP, ..room };
                }
                let st = TextStyle { size: TITLE, weight: if *front { 600 } else { 400 }, color: theme.text, align: Align::Left, ellipsis: true, ..TextStyle::default() };
                p.text(if title.is_empty() { tr("Untitled window") } else { title }, room, &st);
                p.icon(CLOSE_GLYPH, c.close, 10.0, theme.subtext);
                if picture.is_none() {
                    p.icon(APP_GLYPH, c.picture, 32.0, theme.subtext);
                }
            }
        });
        if let Err(e) = res {
            log::debug(&format!("taskbar preview draw failed: {e}"));
        }
    }

    pub fn show(&self) {
        unsafe {
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_SHOWWINDOW | SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }

    /// What is under a client point (physical px).
    pub fn hit(&self, x: i32, y: i32) -> Option<PeekHit> {
        let at = Glass::of(self.rect, self.window);
        hit(&self.cards, (x as f32 - at.x) / self.scale, (y as f32 - at.y) / self.scale)
    }

    /// Lights up the card, or its close button, under the pointer.
    pub fn show_hover(&mut self, theme: &Theme) {
        let r = match self.hover {
            Some(PeekHit::Open(i)) => self.cards.get(i).map(|c| c.rect),
            Some(PeekHit::Close(i)) => self.cards.get(i).map(|c| c.close),
            None => None,
        };
        let s = self.scale;
        let px = r.map(|r| RectF { x: r.x * s, y: r.y * s, w: r.w * s, h: r.h * s });
        let c = Rgba(theme.text.0, theme.text.1, theme.text.2, HOVER_ALPHA);
        if let Err(e) = self.visual.set_highlight(px, CARD_RADIUS * s, c) {
            log::debug(&format!("taskbar preview hover failed: {e}"));
        }
    }
}

impl Drop for Peek {
    fn drop(&mut self) {
        self.pictures.all.clear();
        self.before = None;
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: RectI = RectI { left: 0, top: 0, right: 1920, bottom: 1080 };

    #[test]
    fn cards_run_along_the_dock_without_touching() {
        let (v, (w, h)) = cards(3, true);
        assert!(v[0].rect.x == v[2].rect.x && v[1].rect.y >= v[0].rect.y + v[0].rect.h);
        assert_eq!(h, v[2].rect.y + v[2].rect.h + PAD);
        assert_eq!(w, CARD_W + 2.0 * PAD);
        let (row, (w, _)) = cards(3, false);
        assert!(row[0].rect.y == row[2].rect.y && w == row[2].rect.x + CARD_W + PAD);
    }

    #[test]
    fn too_many_previews_do_not_fit() {
        assert!(fits(5, true, 864.0));
        assert!(!fits(6, true, 864.0));
        assert!(fits(6, false, 1536.0));
        assert!(!fits(0, false, 1536.0));
    }

    #[test]
    fn a_picture_keeps_its_shape_and_is_never_enlarged() {
        let area = RectF { x: 10.0, y: 20.0, w: 200.0, h: 100.0 };
        assert_eq!(fitted((1600.0, 800.0), area), area);
        assert_eq!(fitted((800.0, 800.0), area), RectF { x: 60.0, y: 20.0, w: 100.0, h: 100.0 });
        assert_eq!(fitted((50.0, 20.0), area), RectF { x: 85.0, y: 60.0, w: 50.0, h: 20.0 });
    }

    #[test]
    fn the_close_button_is_its_own_part_of_a_card() {
        let (c, _) = cards(2, true);
        let mid = |r: RectF| (r.x + r.w / 2.0, r.y + r.h / 2.0);
        let (x, y) = mid(c[1].close);
        assert_eq!(hit(&c, x, y), Some(PeekHit::Close(1)));
        let (x, y) = mid(c[0].picture);
        assert_eq!(hit(&c, x, y), Some(PeekHit::Open(0)));
        assert_eq!(hit(&c, 1.0, 1.0), None);
    }

    #[test]
    fn the_glass_glides_to_another_button_without_passing_it() {
        let (mut g, to) = (Glass { x: 100.0, y: 0.0, w: 216.0, h: 160.0 }, Glass { x: 400.0, y: 0.0, w: 430.0, h: 160.0 });
        let mut last = g;
        let mut frames = 1;
        while g.step(to, 0.016, 1.0, true) {
            assert!(g.x >= last.x && g.x <= to.x && g.w >= last.w && g.w <= to.w && g != last, "{g:?}");
            (last, frames) = (g, frames + 1);
        }
        assert_eq!(g, to);
        assert!((10..50).contains(&frames), "{frames} frames");
        // Without animations it is there at once.
        let mut g = last;
        assert!(!g.step(to, 0.0, 1.0, false));
        assert_eq!(g, to);
    }

    #[test]
    fn a_picture_shows_only_where_the_glass_already_is() {
        let at = RectI { left: 100, top: 0, right: 300, bottom: 100 };
        let view = |left, right| RectI { left, top: -10, right, bottom: 200 };
        let whole = cropped(at, (800.0, 400.0), view(0, 900)).unwrap();
        assert_eq!(whole, (RECT { left: 100, top: 0, right: 300, bottom: 100 }, RECT { left: 0, top: 0, right: 800, bottom: 400 }));
        // The glass ends in its middle: the left half, not all of it squeezed.
        let half = cropped(at, (800.0, 400.0), view(0, 200)).unwrap();
        assert_eq!(half, (RECT { left: 100, top: 0, right: 200, bottom: 100 }, RECT { left: 0, top: 0, right: 400, bottom: 400 }));
        assert_eq!(cropped(at, (800.0, 400.0), view(300, 900)), None);
    }

    #[test]
    fn its_window_runs_along_the_dock_and_reaches_it() {
        let r = RectI { left: 800, top: 820, right: 1010, bottom: 1010 };
        assert_eq!(strip_for(r, SCREEN, 10, Side::Bottom), RectI { left: 0, top: 820, right: 1920, bottom: 1020 });
        let r = RectI { left: 70, top: 300, right: 290, bottom: 500 };
        assert_eq!(strip_for(r, SCREEN, 10, Side::Left), RectI { left: 60, top: 0, right: 290, bottom: 1080 });
    }

    /// Previews of windows of our own, as they come out on the screen.
    #[test]
    #[ignore = "shows windows and takes pictures of them"]
    fn live_previews_show_every_kind_of_window() {
        use windows::Win32::UI::WindowsAndMessaging::*;
        let wait = |ms: u64| {
            let end = std::time::Instant::now() + std::time::Duration::from_millis(ms);
            while std::time::Instant::now() < end {
                let mut m = MSG::default();
                while unsafe { PeekMessageW(&mut m, None, 0, 0, PM_REMOVE) }.as_bool() {
                    unsafe { DispatchMessageW(&m) };
                }
                std::thread::sleep(std::time::Duration::from_millis(3));
            }
        };
        let _ = unsafe { windows::Win32::UI::HiDpi::SetThreadDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        let mon = crate::monitors::enumerate().into_iter().find(|m| m.primary).unwrap();
        // SS_WHITERECT, so that its edges can be told from the glass.
        let window = |w: i32, h: i32| unsafe {
            let style = WS_OVERLAPPEDWINDOW | WINDOW_STYLE(6);
            let hwnd = CreateWindowExW(WS_EX_NOACTIVATE, w!("STATIC"), w!("Test window"), style, mon.rect.left + 40, mon.rect.top + 40, w, h, None, None, None, None).unwrap();
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            hwnd
        };
        let all = [window(1200, 700), window(400, 700), window(1100, 640), window(260, 160)];
        wait(400);
        let _ = unsafe { ShowWindow(all[2], SW_SHOWMINNOACTIVE) };
        wait(500);
        let _queue = crate::ui_thread().unwrap();
        let dev = RenderDevice::new().unwrap();
        let (text, theme) = (TextCache::default(), Theme::default());
        let mid = (mon.rect.left + mon.rect.right) / 2;
        let anchor = |x: i32| RectI { left: x - 20, right: x + 20, top: mon.rect.bottom - 60, bottom: mon.rect.bottom - 10 };
        let ids: Vec<isize> = all.iter().map(|h| h.0 as isize).collect();
        let of = |key: &'static str, x: i32, windows: &[isize]| PeekOf { key, bar: 0, anchor: anchor(x), monitor: &mon, side: Side::Bottom, windows: windows.to_vec() };
        let titles = |n: usize| (0..n).map(|i| ("A window with a long title".to_string(), i == 0)).collect::<Vec<_>>();
        let shot = |peek: &Peek, name: &str| {
            let at = RectI { left: mid - 640, right: mid + 640, ..peek.window };
            let shot = crate::tools::capture::grab(at).unwrap();
            if let Ok(dir) = std::env::var("NP_SHOTS") {
                std::fs::write(format!("{dir}/live-peek-{name}-{}x{}.raw", at.width(), at.height()), &shot.px).unwrap();
            }
        };
        // Runs its frames, taking a picture after some.
        let run = |peek: &mut Peek, name: &str| {
            let mut n = 0;
            while !peek.at_rest() {
                peek.step(0.016, 1.0, true);
                wait(16);
                n += 1;
                if [2, 6, 12].contains(&n) {
                    shot(peek, &format!("{name}-{n:02}"));
                }
                assert!(n < 90, "{name} never ends");
            }
            wait(60);
            shot(peek, &format!("{name}-end"));
        };
        let mut peek = Peek::open(&dev, &theme, of("one", mid - 150, &ids[..1])).unwrap();
        peek.draw(&dev, &text, &theme, &titles(1), None);
        peek.show();
        run(&mut peek, "1-open");
        assert!(peek.pictures.all[0].is_some());
        peek.turn(&dev, of("three", mid + 100, &ids[1..])).unwrap();
        peek.draw(&dev, &text, &theme, &titles(3), None);
        run(&mut peek, "2-turn");
        assert!(peek.pictures.all.iter().all(Option::is_some), "a minimised window has a picture too");
        assert_eq!(peek.glass, Glass::of(peek.rect, peek.window));
        peek.leave();
        run(&mut peek, "3-gone");
        drop(peek);
        all.iter().for_each(|h| unsafe { DestroyWindow(*h).unwrap() });
    }
}
