//! When the previews (see `peek`) open and close, and clicks on them.

use windows::Win32::Foundation::{LPARAM, LRESULT, POINT};
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, KillTimer, SetTimer, WM_LBUTTONUP, WM_MBUTTONUP, WM_MOUSEMOVE};

use super::bar::BarHit;
use super::geometry::Side;
use super::peek::{self, Peek, PeekHit, PeekOf};
use super::{Host, WM_MOUSELEAVE, live_aim, point, winwatch};
use crate::layout::RectI;
use crate::log;

/// Looks whether the pointer has left the previews and their button.
pub(super) const TIMER_PEEK: usize = 6;
const PEEK_MS: u32 = 120;
/// Waits on a button crossed on the way to the previews.
pub(super) const TIMER_AIM: usize = 10;
/// How long the pointer must stay on another button for its previews to take
/// over: long enough to cross it, and longer when it is heading for the
/// previews that are up.
const CROSS_MS: u32 = 140;
const AIM_MS: u32 = 320;
/// Looks in a row that must find it elsewhere: long enough to cross the gap
/// between the dock and the previews.
const AWAY_LOOKS: u32 = 3;

/// Whether the pointer, moving `from` → `to` (screen px), is heading for
/// previews at `target` beside a dock on `side`: it is inside the triangle
/// from where it was to their near edge. Crossing another button on the
/// way there then doesn't swap them.
pub(super) fn aims_at(from: (i32, i32), to: (i32, i32), target: RectI, side: Side) -> bool {
    if from == to {
        return false;
    }
    let (b, c) = match side {
        Side::Bottom => ((target.left, target.bottom), (target.right, target.bottom)),
        Side::Top => ((target.left, target.top), (target.right, target.top)),
        Side::Left => ((target.left, target.top), (target.left, target.bottom)),
        Side::Right => ((target.right, target.top), (target.right, target.bottom)),
    };
    in_triangle(to, from, b, c)
}

/// `p` inside or on the triangle `a`, `b`, `c`.
fn in_triangle(p: (i32, i32), a: (i32, i32), b: (i32, i32), c: (i32, i32)) -> bool {
    let turn = |o: (i32, i32), u: (i32, i32)| i64::from(u.0 - o.0) * i64::from(p.1 - o.1) - i64::from(u.1 - o.1) * i64::from(p.0 - o.0);
    let (d1, d2, d3) = (turn(a, b), turn(b, c), turn(c, a));
    let left = d1 < 0 || d2 < 0 || d3 < 0;
    let right = d1 > 0 || d2 > 0 || d3 > 0;
    !(left && right)
}

fn pointer_in(r: RectI) -> bool {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p) }.is_ok() && r.contains(p.x, p.y)
}

impl Host {
    /// Opens the previews of app `g` beside its button on dock `i`. Whether
    /// it did: an app without windows, or with too many, has none.
    pub(super) fn show_peek(&mut self, i: usize, g: usize) -> bool {
        let Some(group) = self.bar_groups(i).get(g).cloned() else { return false };
        let (key, windows) = (group.key, group.windows);
        let Some(anchor) = self.bars[i].part_on_screen(BarHit::Task(g)) else { return false };
        if self.peek.as_ref().is_some_and(|p| p.key == key && p.bar == i && p.windows == windows && p.anchor == anchor) {
            return true;
        }
        self.open_peek(i, key, windows, anchor)
    }

    /// Whether `n` previews have room along dock `i`.
    pub(super) fn previews_fit(&self, i: usize, n: usize) -> bool {
        let mon = &self.bars[i].monitor;
        let vertical = self.side.is_vertical();
        let room = if vertical { mon.rect.height() } else { mon.rect.width() } as f32 / mon.scale;
        peek::fits(n, vertical, room)
    }

    fn open_peek(&mut self, i: usize, key: String, windows: Vec<isize>, anchor: RectI) -> bool {
        let mon = self.bars[i].monitor.clone();
        if !self.previews_fit(i, windows.len()) {
            self.close_peek();
            return false;
        }
        self.tip.hide();
        let of = PeekOf { key: &key, bar: i, anchor, monitor: &mon, side: self.side, windows };
        // The ones showing, or just leaving, go over to this app.
        let there = self.peek.take().or(self.peek_out.take()).filter(|p| p.bar == i);
        let turned = match there {
            Some(mut p) => p.turn(&self.dev, of).map(|_| p),
            None => Peek::open(&self.dev, &self.theme, of),
        };
        match turned {
            Ok(p) => {
                self.draw_peek(&p);
                p.show();
                self.peek = Some(p);
                unsafe {
                    SetTimer(Some(self.bars[i].hwnd), TIMER_PEEK, PEEK_MS, None);
                }
                self.start_dock_anim();
                true
            }
            Err(e) => {
                log::debug(&format!("taskbar previews failed: {e}"));
                false
            }
        }
    }

    fn draw_peek(&self, p: &Peek) {
        let active = self.tasks.active();
        let titles: Vec<(String, bool)> =
            p.windows.iter().map(|h| (self.tasks.window(*h).map(|w| w.title.clone()).unwrap_or_default(), Some(*h) == active)).collect();
        let icon = self.bars.get(p.bar).and_then(|b| b.icon_of(&p.key));
        p.draw(&self.dev, &self.text, &self.theme, &titles, icon.as_ref());
    }

    /// Whether the previews are coming, going or on their way to a button.
    pub(super) fn peek_moves(&self) -> bool {
        self.peek_out.is_some() || self.peek.as_ref().is_some_and(|p| !p.at_rest())
    }

    /// The previews' next frame. Whether there is more to come.
    pub(super) fn step_peek(&mut self, dt: f32, pace: f32, animate: bool) -> bool {
        for p in self.peek.iter_mut().chain(&mut self.peek_out) {
            p.step(dt, pace, animate);
        }
        if self.peek_out.as_ref().is_some_and(Peek::at_rest) {
            self.peek_out = None;
        }
        self.peek_moves()
    }

    pub(super) fn close_peek(&mut self) {
        let Some(mut p) = self.peek.take() else { return };
        let bar = p.bar;
        p.leave();
        self.peek_out = Some(p);
        self.start_dock_anim();
        // The dock stayed as it was for them (see `on_bar_left`).
        let left = self.bars.get(bar).is_some_and(|b| !pointer_in(b.on_screen()));
        if left && self.hover.is_none() {
            log::debug(&format!("dockanim: close_peek bar={} zoom_cfg={}", bar, self.cfg.zoom));
            self.bars[bar].show_hover(None, &self.theme);
            self.move_lens(bar, None);
            if self.cfg.zoom {
                self.start_dock_anim();
            }
        }
    }

    /// The pointer left dock `i`. On its way to the button's previews, the
    /// dock stays swollen and the button lit: going back and forth between
    /// them would otherwise make it shrink and grow every time. The hover is
    /// forgotten all the same, so coming back to the button tracks it again.
    pub(super) fn on_bar_left(&mut self, i: usize) {
        if self.peek.as_ref().is_some_and(|p| p.bar == i) {
            log::debug(&format!("dockanim: on_bar_left bar={i} deferred_by_peek=true"));
            self.hover = None;
            self.tip.hide();
            return;
        }
        log::debug(&format!(
            "dockanim: on_bar_left bar={i} lens_on={} lens_s={:.2} has_anim={}",
            self.bars[i].lens.on,
            self.bars[i].lens.strength,
            self.bars[i].has_animations()
        ));
        self.set_hover(i, None);
        self.move_lens(i, None);
        if self.cfg.zoom {
            self.start_dock_anim();
        }
    }

    /// Keeps open previews in step with the app's windows.
    pub(super) fn refresh_peek(&mut self) {
        let Some(p) = &self.peek else { return };
        let found = self.bar_groups(p.bar).into_iter().enumerate().find(|(_, g)| g.key == p.key);
        let (at, now) = found.map(|(g, x)| (Some(g), x.windows)).unwrap_or_default();
        // Its button may have moved: an app came or went beside it.
        let anchor = at.and_then(|g| self.bars.get(p.bar)?.part_on_screen(BarHit::Task(g))).unwrap_or(p.anchor);
        if now == p.windows && anchor == p.anchor {
            self.draw_peek(p);
        } else if now.is_empty() {
            self.close_peek();
        } else {
            let (i, key) = (p.bar, p.key.clone());
            self.open_peek(i, key, now, anchor);
        }
    }

    /// With previews up, another app's button shows its own as soon as the
    /// pointer rests there, not while it only crosses it. A slightly slanted way
    /// up to a preview used to end in another app's.
    pub(super) fn peek_follows(&mut self, i: usize, part: Option<BarHit>) {
        let mut p = POINT::default();
        let now = unsafe { GetCursorPos(&mut p) }.is_ok().then_some((p.x, p.y));
        let from = std::mem::replace(&mut self.aim, now);
        self.aim_wait = None;
        let Some(shown) = &self.peek else { return };
        let Some(BarHit::Task(g)) = part else { return };
        if self.bar_groups(i).get(g).is_some_and(|x| x.key == shown.key) {
            return;
        }
        let (Some(f), Some(t)) = (from, now) else { return };
        let wait = if aims_at(f, t, shown.rect, self.side) { AIM_MS } else { CROSS_MS };
        self.wait_to_follow(i, g, t, wait);
    }

    fn wait_to_follow(&mut self, i: usize, g: usize, from: (i32, i32), ms: u32) {
        self.aim_wait = Some((i, g));
        self.aim_from = from;
        unsafe {
            SetTimer(Some(self.bars[i].hwnd), TIMER_AIM, ms, None);
        }
    }

    /// The pointer stayed on a button it crossed: its previews show now,
    /// unless it went on into the previews.
    pub(super) fn on_aim_timer(&mut self, i: usize) {
        if let Some(bar) = self.bars.get(i) {
            unsafe {
                let _ = KillTimer(Some(bar.hwnd), TIMER_AIM);
            }
        }
        // Its dock may have gone since the timer was set (a monitor removed).
        let Some((b, g)) = live_aim(self.aim_wait.take(), self.bars.len()) else { return };
        let still = self.hover == Some((self.bars[b].hwnd.0 as isize, BarHit::Task(g)));
        let mut now = POINT::default();
        let on_its_way = unsafe { GetCursorPos(&mut now) }.is_ok()
            && self.peek.as_ref().is_some_and(|p| aims_at(self.aim_from, (now.x, now.y), p.rect, self.side));
        if still && on_its_way {
            return self.wait_to_follow(b, g, (now.x, now.y), CROSS_MS);
        }
        if still && self.peek.as_ref().is_some_and(|p| !pointer_in(p.rect)) && !self.show_peek(b, g) {
            self.close_peek();
        }
    }

    pub(super) fn on_peek_timer(&mut self, i: usize) {
        if let Some(p) = &mut self.peek {
            // Crossing the buttons beside its own isn't leaving yet.
            let crossing = self.aim_wait.is_some();
            p.away = if crossing || pointer_in(p.rect) || pointer_in(p.anchor) { 0 } else { p.away + 1 };
            if p.away < AWAY_LOOKS {
                return;
            }
        }
        unsafe {
            let _ = KillTimer(Some(self.bars[i].hwnd), TIMER_PEEK);
        }
        self.close_peek();
    }

    /// Messages for the previews' window.
    pub(super) fn on_peek(&mut self, msg: u32, lp: LPARAM) -> Option<LRESULT> {
        let theme = self.theme.clone();
        let p = self.peek.as_mut()?;
        let (x, y) = point(lp);
        match msg {
            WM_MOUSEMOVE => {
                if !p.tracking {
                    let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: p.hwnd, dwHoverTime: 0 };
                    p.tracking = unsafe { TrackMouseEvent(&mut t) }.is_ok();
                }
                let hit = p.hit(x, y);
                if hit != p.hover {
                    p.hover = hit;
                    p.show_hover(&theme);
                }
            }
            WM_MOUSELEAVE => {
                p.tracking = false;
                p.hover = None;
                p.show_hover(&theme);
            }
            WM_LBUTTONUP | WM_MBUTTONUP => match p.hit(x, y) {
                Some(PeekHit::Open(k)) if msg == WM_LBUTTONUP => {
                    let h = p.windows[k];
                    self.close_peek();
                    winwatch::activate(h);
                }
                // The middle button closes a window, as in Windows.
                Some(PeekHit::Open(k) | PeekHit::Close(k)) => winwatch::close(p.windows[k]),
                None => {}
            },
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Previews above a bottom dock: from x 400 to 800, their bottom at y 900.
    const ABOVE: RectI = RectI { left: 400, top: 600, right: 800, bottom: 900 };

    #[test]
    fn moving_up_and_across_towards_the_previews_is_aiming_at_them() {
        // From the button at (450, 1000), up and to the right.
        assert!(aims_at((450, 1000), (480, 980), ABOVE, Side::Bottom));
        // Straight along the dock to the next button is not.
        assert!(!aims_at((450, 1000), (500, 1000), ABOVE, Side::Bottom));
        // Down, away from them, is not.
        assert!(!aims_at((450, 1000), (460, 1010), ABOVE, Side::Bottom));
        // Not moving at all is not.
        assert!(!aims_at((450, 1000), (450, 1000), ABOVE, Side::Bottom));
    }

    #[test]
    fn on_a_side_dock_the_previews_are_aimed_at_sideways() {
        // Previews right of a left dock: their left edge at x 100.
        let right = RectI { left: 100, top: 300, right: 400, bottom: 700 };
        assert!(aims_at((30, 350), (50, 380), right, Side::Left));
        assert!(!aims_at((30, 350), (30, 400), right, Side::Left));
    }
}
