pub mod device;
pub mod image;
pub mod island;
pub mod shoulder;

use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::core::w;

use crate::config::Rgba;

/// Tint opacity for glass when Windows draws no blur behind it.
const GLASS_NO_BLUR_ALPHA: u8 = 0xAC;

/// Windows' "Transparency effects" switch (Settings > Personalisation >
/// Colours). When it is off, Windows draws every blur as a flat colour.
pub fn transparency_enabled() -> bool {
    let mut v = 1u32;
    let mut len = size_of::<u32>() as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("EnableTransparency"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut v as *mut u32).cast()),
            Some(&mut len),
        )
    };
    r.is_err() || v != 0
}

/// The glass tint to use. With Windows' transparency effects off there is no
/// blur behind it, so the tint gets denser to keep text readable, unless the
/// user chose how dense it is.
pub fn glass_tint(tint: Rgba, as_is: bool) -> Rgba {
    if as_is { tint } else { Rgba(tint.0, tint.1, tint.2, tint.3.max(GLASS_NO_BLUR_ALPHA)) }
}

/// How far the island's tint leans towards the music's colour.
const MUSIC_MIX: f32 = 0.45;

/// Subtle dark veil folded into dark glass tints so colourful wallpapers don't
/// muddy text readability while keeping Windows' host-backdrop blur alive.
const DARK_NEUTRALIZER: Rgba = Rgba(0x0A, 0x0C, 0x12, 0x48);

/// Standard Porter-Duff source-over composite of `fg` on top of `bg`.
pub fn composite_over(fg: Rgba, bg: Rgba) -> Rgba {
    let af = f32::from(fg.3) / 255.0;
    let ab = f32::from(bg.3) / 255.0;
    let ao = af + ab * (1.0 - af);
    if ao <= 0.0 {
        return Rgba(0, 0, 0, 0);
    }
    let ch = |f: u8, b: u8| -> u8 {
        ((f32::from(f) * af + f32::from(b) * ab * (1.0 - af)) / ao).round().clamp(0.0, 255.0) as u8
    };
    Rgba(ch(fg.0, bg.0), ch(fg.1, bg.1), ch(fg.2, bg.2), (ao * 255.0).round().clamp(0.0, 255.0) as u8)
}

/// Whether `t` is a dark theme (light text on a dark surface).
pub fn is_dark_theme(t: &crate::config::Theme) -> bool {
    t.text.0 > 0x80
}

/// Effective glass tint for the Dynamic Island shell (body and shoulders):
/// folds the dark neutralizer directly into the compositor tint so it never
/// flickers with the content surface and stays seamless across the shoulders.
pub fn island_glass_tint(t: &crate::config::Theme) -> Rgba {
    if is_dark_theme(t) && !t.chosen {
        composite_over(DARK_NEUTRALIZER, t.tint)
    } else {
        t.tint
    }
}

/// The island's tint while music plays: leaning towards the music's colour,
/// just as see-through as `base`.
pub fn music_tint(base: Rgba, music: Rgba) -> Rgba {
    let mix = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * MUSIC_MIX).round() as u8;
    Rgba(mix(base.0, music.0), mix(base.1, music.1), mix(base.2, music.2), base.3)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn music_leans_the_tint_towards_its_colour_and_keeps_the_glass() {
        let base = Rgba(0x10, 0x10, 0x10, 0x99);
        let red = Rgba(0xF0, 0x20, 0x20, 0xFF);
        let t = music_tint(base, red);
        assert_eq!(t.3, base.3, "as see-through as before");
        assert!(t.0 > base.0 && t.0 < red.0 && t.1 > base.1 && t.1 < red.1 && t.2 > base.2 && t.2 < red.2, "{t:?}");
        // Red stays the strongest.
        assert!(t.0 > t.1 && t.0 > t.2);
        // White music (no picture) gives a light grey, never pure white.
        let w = music_tint(base, Rgba(0xFF, 0xFF, 0xFF, 0xFF));
        assert!(w.0 < 0xA0 && w.0 == w.1 && w.1 == w.2, "{w:?}");
    }

    #[test]
    fn tint_gets_denser_without_blur() {
        let t = Rgba(0x1C, 0x1C, 0x1E, 0x99);
        assert_eq!(glass_tint(t, true), t);
        assert_eq!(glass_tint(t, false), Rgba(0x1C, 0x1C, 0x1E, GLASS_NO_BLUR_ALPHA));
        assert_eq!(glass_tint(Rgba(1, 2, 3, 0xFF), false).3, 0xFF);
    }

    #[test]
    fn dark_glass_neutralizer_deepens_tint_without_overriding_user_opacity_or_light_themes() {
        let dark = crate::config::Theme::default();
        let neutralized = island_glass_tint(&dark);
        assert!(neutralized.3 > dark.tint.3, "dark glass gets a slightly deeper tint");
        assert!(neutralized.0 < dark.tint.0, "neutralizer cools/darkens bright tints");

        let chosen = crate::config::Theme { chosen: true, ..dark.clone() };
        assert_eq!(island_glass_tint(&chosen), chosen.tint, "user-chosen opacity stays exact");

        let light = crate::config::Theme { text: Rgba(0x1C, 0x1C, 0x1E, 0xFF), ..dark };
        assert_eq!(island_glass_tint(&light), light.tint, "light themes are not darkened");
    }
}
pub mod picture;
