//! The battery as phones draw it, the same in Quick Controls and on the dock:
//! an outline, its level inside, and a bolt over it on the mains.

use windows::Foundation::Numerics::Vector2;

use super::painter::Painter;
use crate::config::{Rgba, Theme};
use crate::layout::RectF;

/// Room it needs with its tip (DIP).
pub const WIDTH: f32 = 27.0;
const W: f32 = 24.0;
const H: f32 = 12.0;
/// A battery this low (per cent) is drawn red.
const LOW: u8 = 20;
const DANGER: Rgba = Rgba(0xFF, 0x45, 0x3A, 0xFF);
/// A charging battery is green, as on a phone; darker on a light theme,
/// where the bright one would be faint.
const CHARGING: Rgba = Rgba(0x34, 0xC7, 0x59, 0xFF);
const CHARGING_ON_LIGHT: Rgba = Rgba(0x24, 0x8A, 0x3D, 0xFF);

/// Its filling: green while it charges, red when it is low, else the text's
/// colour.
fn color(pct: u8, charging: bool, theme: &Theme) -> Rgba {
    let Rgba(r, g, b, _) = theme.text;
    // Dark text means a light theme.
    let on_light = 0.299 * f32::from(r) + 0.587 * f32::from(g) + 0.114 * f32::from(b) < 128.0;
    match (charging, on_light) {
        (false, _) if pct <= LOW => DANGER,
        (false, _) => theme.text,
        (true, false) => CHARGING,
        (true, true) => CHARGING_ON_LIGHT,
    }
}

/// The filled part of a battery whose inside is `r`. An empty one keeps a sliver.
fn fill(r: RectF, pct: u8) -> RectF {
    RectF { w: (r.w * f32::from(pct.min(100)) / 100.0).max(2.0), ..r }
}

/// Draws it in the middle of `r`.
pub fn draw(p: &mut Painter, r: RectF, pct: u8, plugged: bool) {
    let theme = p.theme.clone();
    let body = RectF { x: r.x + ((r.w - WIDTH) / 2.0).round(), y: r.y + (r.h - H) / 2.0, w: W, h: H };
    let shell = Rgba(theme.text.0, theme.text.1, theme.text.2, 0x8C);
    p.round_rect_stroke(body, 3.8, 1.0, shell);
    p.round_rect(RectF { x: body.x + W + 1.2, y: body.y + (H - 4.4) / 2.0, w: 1.7, h: 4.4 }, 0.85, shell);
    let inside = RectF { x: body.x + 2.0, y: body.y + 2.0, w: W - 4.0, h: H - 4.0 };
    p.round_rect(fill(inside, pct), 2.0, color(pct, plugged, &theme));
    if plugged {
        let (cx, cy) = (body.x + W / 2.0, body.y + H / 2.0);
        let bolt = [(1.3, -5.0), (-3.2, 0.9), (-0.3, 0.9), (-1.3, 5.0), (3.2, -0.9), (0.3, -0.9)];
        let pts: Vec<Vector2> = bolt.iter().map(|(x, y)| Vector2 { x: cx + x, y: cy + y }).collect();
        p.fill_polygon(&pts, theme.text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_fills_with_its_level_and_an_empty_one_still_shows() {
        let inside = RectF { x: 5.0, y: 5.0, w: 20.0, h: 8.0 };
        assert_eq!(fill(inside, 100), inside);
        assert_eq!(fill(inside, 50).w, 10.0);
        assert_eq!(fill(inside, 0).w, 2.0);
    }

    #[test]
    fn a_charging_battery_is_green_on_every_theme() {
        let cfg = crate::config::Config::default();
        for (name, theme) in &cfg.themes {
            assert_eq!(color(84, false, theme), theme.text, "{name}");
            assert_eq!(color(12, false, theme), DANGER, "{name}");
            let want = if name == "light" { CHARGING_ON_LIGHT } else { CHARGING };
            assert_eq!(color(12, true, theme), want, "{name}");
        }
    }
}
