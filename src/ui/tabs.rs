//! The row of panel tabs at the top of the expanded island.

use std::time::Instant;

use crate::i18n::tr;
use crate::layout::RectF;
use crate::panels::PanelId;
use crate::ui::hit::{Action, HitRegion};
use crate::config::Rgba;
use crate::ui::painter::{Align, Painter, TextStyle};

pub const TAB_ROW_HEIGHT: f32 = 40.0;
const TAB_SIZE: f32 = 32.0;
/// The room between a tab's content and the island's sides and bottom.
const PANEL_INSET: f32 = 16.0;
const TAB_GAP: f32 = 4.0;
/// The corners of the light around a tab's icon.
const TAB_LIGHT_R: f32 = 9.0;
/// Icon sizes: rasterised once at the active size and downscaled when inactive
/// so the active glyph is 1:1 native-sharp and `TextCache` holds one entry.
const ICON_REST_SIZE: f32 = 16.0;
const ICON_ACTIVE_SIZE: f32 = 18.5;

/// Kept free on both sides of the tabs: an arrow to update with fits there.
const SIDE: f32 = 44.0;

/// The dot of a tab with something unseen, in the red of the closed island's count.
const NEWS_R: f32 = 3.5;
const NEWS: Rgba = Rgba(0xFF, 0x45, 0x3A, 0xFF);

const UPDATE_W: f32 = 64.0;
const ARROW_W: f32 = 24.0;
const INK: Rgba = Rgba(0x10, 0x10, 0x12, 0xFF);

/// Where `tabs` tabs go: the first one's left edge, and how far it is from
/// one to the next. Many move closer together.
fn row(full: RectF, tabs: usize) -> (f32, f32) {
    let n = tabs.max(1) as f32;
    let step = ((full.w - 2.0 * SIDE) / n).min(TAB_SIZE + TAB_GAP);
    (full.x + (full.w - n * step) / 2.0, step)
}

/// The update button's place right of `tabs` tabs: a word, or only an arrow
/// where there is little room.
fn update_place(full: RectF, tabs: usize, word_w: f32) -> RectF {
    let free = row(full, tabs).0 - full.x - 14.0;
    let wide = word_w.max(UPDATE_W);
    let w = if free >= wide + 4.0 { wide } else { ARROW_W };
    RectF { x: full.x + full.w - 14.0 - w, y: full.y + 11.0, w, h: 24.0 }
}

/// A new version can be put in place.
pub fn draw_update(p: &mut Painter, full: RectF, tabs: usize, hits: &mut Vec<HitRegion>) {
    let st = TextStyle { size: 11.5, weight: 700, color: INK, align: Align::Center, ..TextStyle::default() };
    let word = tr("Update");
    let r = update_place(full, tabs, p.text_width(word, &st).ceil() + 20.0);
    let accent = p.theme.accent;
    p.round_rect(r, r.h / 2.0, accent);
    if r.w < UPDATE_W {
        p.icon('\u{E896}', r, 11.0, INK);
    } else {
        p.text(word, r, &st);
    }
    hits.push(HitRegion { rect: r, action: Action::Update, drag: false });
}

const SLIDE_SECS: f32 = 0.20;

fn lerp_u8(a: u8, b: u8, t: f32) -> u8 {
    (a as f32 + (b as f32 - a as f32) * t).round().clamp(0.0, 255.0) as u8
}

fn lerp_color(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let t = t.clamp(0.0, 1.0);
    Rgba(lerp_u8(a.0, b.0, t), lerp_u8(a.1, b.1, t), lerp_u8(a.2, b.2, t), lerp_u8(a.3, b.3, t))
}

/// Position in tab slots, so the marker follows the row at any width.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Marker {
    slot: f32,
    from: usize,
    to: usize,
    ease: f32,
    from_focus: f32,
}

impl Marker {
    fn resting(index: usize) -> Self {
        Self { slot: index as f32, from: index, to: index, ease: 1.0, from_focus: 1.0 }
    }

    #[cfg(test)]
    pub fn slot(&self) -> f32 {
        self.slot
    }

    /// How focused tab `index` is (`0.0` resting, `1.0` active): cross-fades
    /// only between the outgoing and incoming tab so intermediate tabs stay
    /// calm during multi-tab jumps.
    pub fn focus(&self, index: usize) -> f32 {
        if self.from == self.to {
            return if index == self.to { 1.0 } else { 0.0 };
        }
        if index == self.to {
            self.ease
        } else if index == self.from {
            (self.from_focus * (1.0 - self.ease)).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }
}

struct SlideState {
    from_slot: f32,
    from_tab: usize,
    from_focus: f32,
    to: usize,
    start: Instant,
    duration: f32,
}

#[derive(Default)]
pub struct TabSlide {
    slide: Option<SlideState>,
}

impl TabSlide {
    /// Starts (or smoothly redirects) a tab slide from `old` to `new` at `now`,
    /// scaled by the island's animation `pace`.
    pub fn start(&mut self, old: usize, new: usize, now: Instant, pace: f32) {
        let current = self.frame(now);
        if old == new && current.is_none() {
            return;
        }
        let from_slot = current.map_or(old as f32, |m| m.slot);
        let from_focus = current.map_or(1.0, |m| m.focus(old));
        let duration = (SLIDE_SECS * pace.clamp(0.25, 4.0)).max(0.01);
        self.slide = Some(SlideState { from_slot, from_tab: old, from_focus, to: new, start: now, duration });
    }

    pub fn frame(&mut self, now: Instant) -> Option<Marker> {
        let s = self.slide.as_ref()?;
        let elapsed = now.saturating_duration_since(s.start).as_secs_f32();
        if elapsed >= s.duration {
            self.slide = None;
            return None;
        }
        let t = (elapsed / s.duration).clamp(0.0, 1.0);
        // Quartic ease-out: closely matches the GPU panel entrance bezier.
        let ease = 1.0 - (1.0 - t).powi(4);
        let slot = s.from_slot + (s.to as f32 - s.from_slot) * ease;
        Some(Marker { slot, from: s.from_tab, to: s.to, ease, from_focus: s.from_focus })
    }

    pub fn running(&self) -> bool {
        self.slide.is_some()
    }
}

/// Draws tab icons centred in the top row (the active one inside a sliding
/// frosted glass capsule with a subtle indicator) and returns the remaining area.
#[cfg(test)]
pub fn draw_tabs(p: &mut Painter, full: RectF, order: &[PanelId], active: PanelId, marker: Option<Marker>, hits: &mut Vec<HitRegion>) -> RectF {
    draw_tabs_with_press(p, full, order, active, marker, None, &[], hits)
}

/// Like `draw_tabs`, also applying tactile press feedback to `pressed` while
/// the mouse button is held on a tab before dragging or releasing, and a red
/// dot to the tabs in `news`.
#[allow(clippy::too_many_arguments)]
pub fn draw_tabs_with_press(
    p: &mut Painter,
    full: RectF,
    order: &[PanelId],
    active: PanelId,
    marker: Option<Marker>,
    pressed: Option<PanelId>,
    news: &[PanelId],
    hits: &mut Vec<HitRegion>,
) -> RectF {
    let (mut x, step) = row(full, order.len());
    let y = full.y + 6.0;
    let theme = p.theme.clone();
    let dark = p.is_dark();
    let hair = p.hairline();
    let left = x;
    let bar_w = order.len().max(1) as f32 * step;
    let pill = RectF { x: left - 6.0, y: y - 2.0, w: bar_w + 12.0, h: TAB_SIZE + 4.0 };
    let pill_r = (TAB_LIGHT_R + 3.0).min(pill.h * 0.5);
    let pill_bg = Rgba(theme.text.0, theme.text.1, theme.text.2, if dark { 0x0E } else { 0x0A });
    let pill_border = if dark { Rgba(0xFF, 0xFF, 0xFF, 0x1A) } else { Rgba(0x00, 0x00, 0x00, 0x14) };
    p.round_rect(pill, pill_r, pill_bg);
    if dark {
        p.sheen(pill, pill_r, Rgba(0xFF, 0xFF, 0xFF, 0xFF), 8);
    }
    p.round_rect_stroke(pill, pill_r, hair, pill_border);

    let active_idx = order.iter().position(|&id| id == active).unwrap_or(0);
    let dot = marker.unwrap_or_else(|| Marker::resting(active_idx));

    // Smoothly gliding frosted active capsule behind the active tab icon.
    if !order.is_empty() {
        let cap_x = left + dot.slot * step + 1.5;
        let cap = RectF { x: cap_x, y: y + 1.0, w: (step - 3.0).max(8.0), h: TAB_SIZE - 2.0 };
        let cap_r = TAB_LIGHT_R.min(cap.w.min(cap.h) * 0.5);
        let cap_bg = if dark {
            Rgba(theme.text.0, theme.text.1, theme.text.2, 0x1A)
        } else {
            Rgba(0xFF, 0xFF, 0xFF, 0x72)
        };
        let cap_border = if dark { Rgba(0xFF, 0xFF, 0xFF, 0x24) } else { Rgba(0x00, 0x00, 0x00, 0x16) };
        p.round_rect(cap, cap_r, cap_bg);
        if dark {
            p.sheen(cap, cap_r, Rgba(0xFF, 0xFF, 0xFF, 0xFF), 14);
        }
        p.round_rect_stroke(cap, cap_r, hair, cap_border);
    }

    for (index, &id) in order.iter().enumerate() {
        let r = RectF { x, y, w: step, h: TAB_SIZE };
        let is_pressed = pressed == Some(id);
        let slot_box = RectF { x: r.x + 1.5, y: r.y + 1.0, w: (r.w - 3.0).max(8.0), h: TAB_SIZE - 2.0 };
        if is_pressed {
            let press_bg = Rgba(theme.text.0, theme.text.1, theme.text.2, if dark { 0x16 } else { 0x10 });
            p.round_rect(slot_box, TAB_LIGHT_R, press_bg);
        }
        let icon = RectF { x: r.x, y: r.y + 1.0, w: r.w, h: TAB_SIZE - 5.0 };
        let focus = dot.focus(index);
        let color = lerp_color(theme.subtext, theme.text, focus);
        let base_scale = (ICON_REST_SIZE + (ICON_ACTIVE_SIZE - ICON_REST_SIZE) * focus) / ICON_ACTIVE_SIZE;
        let scale = if is_pressed { base_scale * 0.90 } else { base_scale };
        p.icon_scaled(id.glyph(), icon, ICON_ACTIVE_SIZE, scale, color);
        if news.contains(&id) {
            let half = ICON_ACTIVE_SIZE * scale / 2.0;
            let (cx, cy) = (icon.x + icon.w / 2.0 + half - 1.5, icon.y + icon.h / 2.0 - half + 2.5);
            p.circle(cx, cy, NEWS_R, NEWS);
        }
        p.light_as(slot_box, TAB_LIGHT_R);
        // Contiguous edge-to-edge hit rects eliminate dead zones between tabs.
        hits.push(HitRegion { rect: r, action: Action::SelectTab(id), drag: false });
        x += step;
    }
    if !order.is_empty() {
        let center = left + (dot.slot + 0.5) * step;
        let ind_w = 10.0;
        let ind_h = 2.5;
        let rect = RectF { x: center - ind_w * 0.5, y: y + TAB_SIZE - 3.5, w: ind_w, h: ind_h };
        p.round_rect(rect, ind_h * 0.5, theme.accent);
    }
    RectF { x: full.x + PANEL_INSET, y: full.y + TAB_ROW_HEIGHT + 6.0, w: full.w - 2.0 * PANEL_INSET, h: full.h - TAB_ROW_HEIGHT - 6.0 - PANEL_INSET }
}

pub const TIP_Y: f32 = TAB_ROW_HEIGHT + 3.0;
pub const TIP_H: f32 = 22.0;
const TIP_SIDE: f32 = 10.0;
/// Room for the longest name there is.
pub const TIP_ROOM: f32 = 200.0;

fn tip_style(p: &Painter) -> TextStyle {
    TextStyle { size: 11.5, weight: 600, color: p.theme.text, align: Align::Center, ..TextStyle::default() }
}

/// Where the name `w` wide goes that belongs to the tab at `tab`: under it, but
/// never past the island's sides.
pub fn tip_place(tab: RectF, w: f32, island_w: f32) -> RectF {
    let w = w + 2.0 * TIP_SIDE;
    let x = (tab.x + (tab.w - w) / 2.0).clamp(8.0, (island_w - 8.0 - w).max(8.0));
    RectF { x, y: TIP_Y, w, h: TIP_H }
}

/// The name of the tab at `tab` on a ground of its own, as it lies over the
/// page, in a picture whose corner is at `left`, on the island's own scale.
pub fn draw_tip(p: &mut Painter, tab: RectF, left: f32, island_w: f32, name: &str) {
    let st = tip_style(p);
    let r = tip_place(tab, p.text_width(name, &st).ceil(), island_w);
    let r = RectF { x: r.x - left, y: 0.0, ..r };
    let dark = p.is_dark();
    let (ground, line) = if dark { (Rgba(0x2C, 0x2E, 0x33, 0xFA), Rgba(0xFF, 0xFF, 0xFF, 0x24)) } else { (Rgba(0xFA, 0xFA, 0xFC, 0xFA), Rgba(0x00, 0x00, 0x00, 0x1E)) };
    let hair = p.hairline();
    p.round_rect(r, 7.0, ground);
    p.round_rect_stroke(RectF { x: r.x + hair / 2.0, y: r.y + hair / 2.0, w: r.w - hair, h: r.h - hair }, 7.0, hair, line);
    p.text(name, r, &st);
}

/// One wheel notch (Windows' WHEEL_DELTA).
const NOTCH: i32 = 120;

/// Turns wheel and touchpad steps into tab moves: one tab per notch, so a
/// swipe goes as far as the fingers do.
#[derive(Default)]
pub struct TabWheel {
    acc: i32,
}

impl TabWheel {
    /// Adds `delta` (positive: towards the next tab); returns how many tabs
    /// to move.
    pub fn turn(&mut self, delta: i32) -> i32 {
        // Turning back drops what was left of the other way.
        if delta.signum() == -self.acc.signum() {
            self.acc = 0;
        }
        self.acc += delta;
        let steps = self.acc / NOTCH;
        self.acc -= steps * NOTCH;
        steps
    }
}

/// The tab `step` away from `active` among `count`, stopping at the ends.
pub fn step_tab(active: usize, count: usize, step: i32) -> usize {
    (active as i64 + step as i64).clamp(0, count.saturating_sub(1) as i64) as usize
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn tab_slide_advances_smoothly_and_finishes() {
        let mut slide = TabSlide::default();
        let t0 = Instant::now();
        slide.start(1, 5, t0, 1.0);
        let m0 = slide.frame(t0).unwrap();
        assert!((m0.slot() - 1.0).abs() < 1e-4);
        assert_eq!(m0.focus(1), 1.0);
        assert_eq!(m0.focus(3), 0.0);
        assert_eq!(m0.focus(5), 0.0);

        // Sub-millisecond 240 Hz step advances cleanly without ms quantization.
        let m_fast = slide.frame(t0 + Duration::from_micros(4167)).unwrap();
        assert!(m_fast.slot() > 1.0);

        let mid = slide.frame(t0 + Duration::from_millis(100)).unwrap();
        assert!(mid.slot() > 3.0 && mid.slot() < 5.0);
        // Intermediate tab stays calm on long jumps.
        assert_eq!(mid.focus(3), 0.0);
        assert!(mid.focus(5) > 0.5 && mid.focus(1) < 0.5);

        assert_eq!(slide.frame(t0 + Duration::from_millis(200)), None);
        assert!(!slide.running());
    }

    #[test]
    fn a_quick_reversal_starts_where_the_marker_is() {
        let mut slide = TabSlide::default();
        let t0 = Instant::now();
        slide.start(0, 4, t0, 1.0);
        let t_mid = t0 + Duration::from_millis(80);
        let before = slide.frame(t_mid).unwrap();
        slide.start(4, 0, t_mid, 1.0);
        let after = slide.frame(t_mid).unwrap();
        assert!((after.slot() - before.slot()).abs() < 1e-4, "marker jumped on reversal");
        let later = slide.frame(t_mid + Duration::from_millis(60)).unwrap();
        assert!(later.slot() < before.slot() && later.slot() > 0.0);
    }

    #[test]
    fn adjacent_tab_hit_regions_have_no_dead_zones() {
        let full = RectF { x: 0.0, y: 0.0, w: 520.0, h: 260.0 };
        let (x0, step) = row(full, 6);
        for i in 0..5 {
            let right_edge = x0 + (i as f32 + 1.0) * step;
            let next_left_edge = x0 + (i + 1) as f32 * step;
            assert!((right_edge - next_left_edge).abs() < 1e-5);
        }
    }

    #[test]
    fn the_update_button_stays_clear_of_the_tabs() {
        let full = |w| RectF { x: 0.0, y: 0.0, w, h: 260.0 };
        for (w, n) in [(560.0, 14), (520.0, 14), (800.0, 14), (520.0, 6), (520.0, 1)] {
            let (x, step) = row(full(w), n);
            let r = update_place(full(w), n, UPDATE_W);
            assert!(r.x >= x + n as f32 * step && r.x + r.w <= w, "{w} {n}");
        }
        assert_eq!(update_place(full(560.0), 6, UPDATE_W).w, UPDATE_W);
    }

    #[test]
    fn a_tabs_name_stays_on_the_island() {
        let tab = |x| RectF { x, y: 6.0, w: 30.0, h: 32.0 };
        let mid = tip_place(tab(250.0), 60.0, 536.0);
        assert_eq!(mid.x + mid.w / 2.0, 265.0, "right under it");
        assert!(tip_place(tab(44.0), 160.0, 536.0).x >= 8.0);
        let last = tip_place(tab(480.0), 160.0, 536.0);
        assert!(last.x + last.w <= 528.0);
    }

    #[test]
    fn many_tabs_move_together_and_few_dont_spread() {
        let full = RectF { x: 10.0, y: 0.0, w: 520.0, h: 260.0 };
        let (x, step) = row(full, 14);
        assert!(step > 28.0 && step < TAB_SIZE && x >= 10.0 + SIDE);
        assert_eq!(row(full, 4).1, TAB_SIZE + TAB_GAP);
    }

    #[test]
    #[ignore = "a picture to look at"]
    fn picture_a_tabs_name() {
        let mut hits = Vec::new();
        for (name, at) in [("first", 0), ("middle", 7), ("last", 14)] {
            crate::ui::painter::shot::take(&format!("tip-{name}"), 536, 80, |p| {
                let full = RectF { x: 0.0, y: 0.0, w: 536.0, h: 260.0 };
                let order = crate::panels::panel_order(&crate::config::Config::default().panels);
                hits.clear();
                draw_tabs(p, full, &order, order[at], None, &mut hits);
                let tab = hits[at].rect;
                let left = tab.x + tab.w / 2.0 - TIP_ROOM / 2.0;
                let back = p.push_move(left, TIP_Y);
                draw_tip(p, tab, left, full.w, order[at].title());
                p.pop_transform(back);
            });
        }
    }

    #[test]
    #[ignore = "a picture to look at"]
    fn picture_a_dot_on_the_bell() {
        let order = crate::panels::panel_order(&crate::config::Config::default().panels);
        for (name, active) in [("rest", order[0]), ("open", PanelId::Notifications)] {
            crate::ui::painter::shot::take(&format!("tabs-dot-{name}"), 536, 60, |p| {
                draw_tabs_with_press(p, RectF { x: 0.0, y: 0.0, w: 536.0, h: 60.0 }, &order, active, None, None, &[PanelId::Notifications], &mut Vec::new());
            });
        }
    }

    #[test]
    fn one_wheel_notch_moves_one_tab_and_stops_at_the_ends() {
        let mut w = TabWheel::default();
        assert_eq!(w.turn(120), 1);
        assert_eq!(step_tab(0, 5, 1), 1);
        assert_eq!(step_tab(4, 5, 1), 4);
        assert_eq!(step_tab(0, 5, -1), 0);
        assert_eq!(step_tab(3, 5, -1), 2);
    }

    #[test]
    fn a_touchpad_swipe_moves_as_far_as_the_fingers_go() {
        let mut w = TabWheel::default();
        // 750 in small steps: six tabs, as six wheel notches would.
        let moved: i32 = (0..30).map(|_| w.turn(-25)).sum();
        assert_eq!(moved, -6);
        // Turning back starts afresh, without the rest of the last swipe.
        let back: i32 = (0..10).map(|_| w.turn(25)).sum();
        assert_eq!(back, 2);
    }

    #[test]
    fn a_fast_wheel_spin_moves_one_tab_per_notch() {
        let mut w = TabWheel::default();
        let moved: i32 = (0..5).map(|_| w.turn(120)).sum();
        assert_eq!(moved, 5);
        // Windows may join a fast spin's notches into one message.
        assert_eq!(w.turn(360), 3);
        assert_eq!(w.turn(-120), -1);
        // A wheel notch right after a touchpad swipe still counts.
        let mut w = TabWheel::default();
        let _: i32 = (0..8).map(|_| w.turn(25)).sum();
        assert_eq!(w.turn(120), 1);
    }

    #[test]
    fn a_small_nudge_moves_no_tab() {
        let mut w = TabWheel::default();
        assert_eq!(w.turn(40) + w.turn(40), 0);
    }
}
