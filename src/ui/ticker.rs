//! A title too long for its place slides by, moved by Windows itself.
//!
//! It used to be drawn again for each frame. Text drawn a fraction of a pixel
//! further has other edges each time, so it shimmered, and every hiccup of the
//! app showed. Now the whole title is drawn once, on a surface of its own, and
//! the compositor slides that at whatever rate the display has.
//!
//! A tab calls `title` while it draws; the island takes what it asked for
//! (`take`) and gives it to its visual (`IslandVisual::set_ticker`).

use std::cell::{Cell, RefCell};

use crate::config::Theme;
use crate::layout::RectF;
use crate::ui::painter::{Painter, TextStyle};

/// Overflow (DIP) that still counts as none.
const LEAST: f32 = 2.0;
/// How long it takes to get to its speed, and to stop (ms).
const RAMP_MS: f32 = 500.0;
/// It rests this long before it starts, and at its end.
const REST_MS: f32 = 1300.0;
/// A calm reading speed (DIP a second).
const SPEED: f32 = 38.0;
const BACK_MS: f32 = 900.0;
/// The longest a title on the closed island takes, however long it is.
const ONCE_MOST_MS: f32 = 14_000.0;
/// How far its ends fade where there is more of it (DIP).
pub const FADE: f32 = 18.0;
/// With this much out of sight an end is all faded: any later, and half a
/// letter stood there, cut off (DIP).
const HIDDEN: f32 = 5.0;
/// A title up to this much too long is made smaller instead of sliding.
const SHRINK_MOST: f32 = 0.12;
/// Room beside the text for letters that lean out of it (DIP).
pub const LEAN: f32 = 2.0;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Way {
    /// There and back for as long as it shows.
    Loop,
    /// There and back once, then it rests where it begins.
    Once,
}

/// A title that slides.
#[derive(Clone, PartialEq, Debug)]
pub struct Ticker {
    pub text: String,
    pub style: TextStyle,
    /// Where it shows (DIP).
    pub rect: RectF,
    pub text_w: f32,
    /// Begins at its right end.
    pub rtl: bool,
    pub way: Way,
}

/// How it gets to a key frame.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Ease {
    Even,
    /// From rest up to speed, and back to rest.
    Off,
    Stop,
    Both,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Key {
    /// 0 to 1 of the whole time.
    pub at: f32,
    /// How far along it is, 0 to 1.
    pub gone: f32,
    pub ease: Ease,
}

#[derive(Debug)]
pub struct Plan {
    pub keys: Vec<Key>,
    pub ms: f32,
}

impl Ticker {
    /// How much of it is out of sight (DIP).
    pub fn over(&self) -> f32 {
        self.text_w - self.rect.w
    }

    pub fn plan(&self) -> Plan {
        plan(self.over(), self.way)
    }
}

impl Ease {
    /// How far along at `x` of the way to its key frame.
    fn at(self, x: f32) -> f32 {
        match self {
            Ease::Even => x,
            Ease::Off => x * x,
            Ease::Stop => 1.0 - (1.0 - x) * (1.0 - x),
            Ease::Both => x * x * (3.0 - 2.0 * x),
        }
    }
}

impl Plan {
    /// How strongly the end where it begins shows (or with `far` the other
    /// one), as (time, 0 to 1), even in between. An end is faded for as long as
    /// there is text behind it, not little by little over the whole slide.
    pub fn shades(&self, over: f32, far: bool) -> Vec<(f32, f32)> {
        let hidden = |gone: f32| if far { 1.0 - gone } else { gone } * over;
        let shade = |gone: f32| (1.0 - hidden(gone) / HIDDEN).clamp(0.0, 1.0);
        let mut out = vec![(0.0, shade(self.keys[0].gone))];
        for w in self.keys.windows(2) {
            let (a, b) = (w[0], w[1]);
            let gone = |x: f32| a.gone + (b.gone - a.gone) * b.ease.at(x);
            let (from, to) = (hidden(a.gone), hidden(b.gone));
            if (from < HIDDEN) != (to < HIDDEN) {
                // The moment it is all faded, or begins to come back.
                let (mut lo, mut hi) = (0.0, 1.0);
                for _ in 0..24 {
                    let mid = (lo + hi) / 2.0;
                    if (hidden(gone(mid)) < HIDDEN) == (from < HIDDEN) { lo = mid } else { hi = mid }
                }
                // On the faded side of it.
                let x = if from < HIDDEN { lo } else { hi };
                let at = a.at + (b.at - a.at) * x;
                if at > a.at + 1e-5 && at < b.at - 1e-5 {
                    out.push((at, 0.0));
                }
            }
            out.push((b.at, shade(b.gone)));
        }
        out
    }
}

/// Rest, slide at an even speed with a soft start and stop, rest, and go back.
fn plan(over: f32, way: Way) -> Plan {
    let mut slide = over / SPEED * 1000.0 + RAMP_MS;
    if way == Way::Once {
        slide = slide.min(ONCE_MOST_MS - 2.0 * REST_MS - BACK_MS);
    }
    // A title barely too long still has an even part, however short.
    let slide = slide.max(2.2 * RAMP_MS);
    let ms = REST_MS + slide + REST_MS + BACK_MS;
    // Both ramps together cover what one takes at full speed.
    let ramp = RAMP_MS / (slide - RAMP_MS) / 2.0;
    let key = |t: f32, gone: f32, ease: Ease| Key { at: t / ms, gone, ease };
    let keys = vec![
        key(0.0, 0.0, Ease::Even),
        key(REST_MS, 0.0, Ease::Even),
        key(REST_MS + RAMP_MS, ramp, Ease::Off),
        key(REST_MS + slide - RAMP_MS, 1.0 - ramp, Ease::Even),
        key(REST_MS + slide, 1.0, Ease::Stop),
        key(REST_MS + slide + REST_MS, 1.0, Ease::Even),
        key(ms, 0.0, Ease::Both),
    ];
    Plan { keys, ms }
}

thread_local! {
    static ASKED: RefCell<Option<Ticker>> = const { RefCell::new(None) };
    /// Something takes what is asked for. A picture (`painter::shot`) has
    /// nobody: there the title is drawn where it starts.
    static TAKEN: Cell<bool> = const { Cell::new(false) };
}

/// From now on `take` is called after each drawing.
pub fn serve() {
    TAKEN.set(true);
}

pub fn take() -> Option<Ticker> {
    ASKED.take()
}

/// Draws a title in `r`, or has it slide by when it is too long. How long it
/// needs to show all of it once (ms); 0 when it fits.
pub fn title(p: &mut Painter, s: &str, r: RectF, style: &TextStyle, way: Way, animate: bool) -> u64 {
    let long = p.marquee_layout(s, r.h, style).filter(|(_, w, _)| animate && *w - r.w > LEAST);
    let Some((layout, text_w, rtl)) = long else {
        p.text(s, r, style);
        return 0;
    };
    // Sliding for the sake of a letter or two only cuts it at both ends.
    if let Some(style) = shrunk(text_w, r.w, style) {
        p.text(s, r, &style);
        return 0;
    }
    if !TAKEN.get() {
        p.draw_marquee(&layout, r, 0.0, text_w, rtl, style.color);
    } else {
        ASKED.set(Some(Ticker { text: s.to_string(), style: *style, rect: r, text_w, rtl, way }));
    }
    plan(text_w - r.w, way).ms as u64
}

/// `style` a little smaller, if that is enough for a title of `text_w` to fit.
fn shrunk(text_w: f32, room: f32, style: &TextStyle) -> Option<TextStyle> {
    (text_w <= room * (1.0 + SHRINK_MOST)).then(|| TextStyle { size: ((style.size * room / text_w) * 4.0).floor() / 4.0, ..*style })
}

/// Draws the whole title on its own surface, `LEAN` from the left.
pub fn draw(p: &mut Painter, t: &Ticker) {
    let Some((layout, w, _)) = p.marquee_layout(&t.text, t.rect.h, &t.style) else { return };
    p.draw_marquee(&layout, RectF { x: LEAN, y: 0.0, w, h: t.rect.h }, 0.0, w, false, t.style.color);
}

/// Colours it depends on beside its own: none, but a painter wants a theme.
pub fn theme() -> Theme {
    Theme::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where a plan is at `ms`, as the compositor works it out.
    fn at(p: &Plan, ms: f32) -> f32 {
        let t = ms / p.ms;
        let i = p.keys.iter().rposition(|k| k.at <= t + 1e-6).unwrap();
        let Some(b) = p.keys.get(i + 1) else { return p.keys[i].gone };
        let a = p.keys[i];
        let x = ((t - a.at) / (b.at - a.at)).clamp(0.0, 1.0);
        let e = b.ease.at(x);
        a.gone + (b.gone - a.gone) * e
    }

    #[test]
    fn a_title_never_jumps_and_keeps_its_speed_between_a_soft_start_and_stop() {
        for over in [3.0, 60.0, 400.0, 1500.0] {
            for way in [Way::Loop, Way::Once] {
                let p = plan(over, way);
                assert!(p.keys.windows(2).all(|k| k[0].at < k[1].at) && (p.keys.last().unwrap().at - 1.0).abs() < 1e-4, "{over} {way:?}");
                let out = p.ms - REST_MS - BACK_MS;
                assert_eq!(p.keys.last().unwrap().gone, 0.0, "it ends where it began");
                // Its steps on a 240 Hz display.
                let way_out: Vec<f32> = (0..(out / 4.166) as usize).map(|i| at(&p, i as f32 * 4.166) * over).collect();
                let steps: Vec<f32> = way_out.windows(2).map(|w| w[1] - w[0]).collect();
                assert!(steps.iter().all(|s| *s >= -1e-2), "{over} {way:?}");
                let most = steps.iter().copied().fold(0.0, f32::max);
                let change = steps.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max);
                assert!(change < most * 0.06 + 0.01, "{over} {way:?}: {change} of {most}");
            }
        }
    }

    #[test]
    fn no_letter_stands_cut_in_half_at_an_end() {
        for over in [3.0, 9.0, 60.0, 400.0, 1500.0] {
            let p = plan(over, Way::Loop);
            for far in [false, true] {
                let s = p.shades(over, far);
                assert!(s.windows(2).all(|w| w[0].0 < w[1].0), "{over} {s:?}");
                for i in 0..=2000 {
                    let t = i as f32 / 2000.0;
                    let n = s.iter().rposition(|k| k.0 <= t).unwrap().min(s.len() - 2);
                    let (a, b) = (s[n], s[n + 1]);
                    let shows = a.1 + (b.1 - a.1) * ((t - a.0) / (b.0 - a.0));
                    let gone = at(&p, t * p.ms);
                    let hidden = if far { 1.0 - gone } else { gone } * over;
                    if hidden > HIDDEN + 1.0 {
                        assert!(shows < 0.05, "{over} {far} at {t}: {hidden} hidden, {shows}");
                    }
                    if hidden < 0.01 {
                        assert!(shows > 0.95, "{over} {far} at {t}: {shows}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_title_barely_too_long_gets_smaller_instead() {
        let st = TextStyle { size: 18.0, ..TextStyle::default() };
        assert_eq!(shrunk(220.0, 200.0, &st).unwrap().size, 16.25);
        assert!(shrunk(240.0, 200.0, &st).is_none());
    }

    #[test]
    fn a_very_long_title_on_the_closed_island_ends_in_time() {
        assert!(plan(5000.0, Way::Once).ms <= ONCE_MOST_MS + 1.0);
        assert!(plan(5000.0, Way::Loop).ms > ONCE_MOST_MS);
    }
}
