//! Logos of the services the island points to (see res/brands/LICENSE.txt).

use std::collections::HashMap;

use windows::Win32::Graphics::Direct2D::ID2D1SvgDocument;

use crate::config::Rgba;
use crate::layout::RectF;
use crate::ui::painter::Painter;

macro_rules! brands {
    ($($name:ident $file:literal),* $(,)?) => {
        #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
        pub enum Brand { $($name),* }

        impl Brand {
            #[cfg(test)]
            const ALL: &[Brand] = &[$(Brand::$name),*];

            fn svg(self) -> &'static str {
                match self { $(Brand::$name => include_str!(concat!("../../res/brands/", $file, ".svg"))),* }
            }
        }
    };
}

brands! {
    ChatGpt "chatgpt", Claude "claude", Gemini "gemini", Perplexity "perplexity", Copilot "copilot", Grok "grok", DeepSeek "deepseek",
    MetaAi "metaai", Mistral "mistral", Qwen "qwen", Kimi "kimi", NotebookLm "notebooklm", Poe "poe", HuggingFace "huggingface",
    YouTube "youtube", YouTubeMusic "youtubemusic",
}

/// The logos drawn so far, ready to be drawn again. One-coloured ones take
/// the text's colour.
#[derive(Default)]
pub struct Brands(HashMap<(Brand, Rgba), Option<ID2D1SvgDocument>>);

impl Brands {
    pub fn draw(&mut self, p: &mut Painter, brand: Brand, r: RectF) {
        let c = p.theme.text;
        let ready = self.0.entry((brand, c)).or_insert_with(|| {
            let svg = brand.svg().replace("currentColor", &format!("#{:02x}{:02x}{:02x}", c.0, c.1, c.2));
            p.load_svg(&svg).inspect_err(|e| crate::log::debug(&format!("logo {brand:?}: {e}"))).ok()
        });
        if let Some(doc) = ready {
            p.svg(doc, r);
        }
    }
}

/// Skerrin's own logo, as in scripts\make-icon.py.
const OWN: &str = include_str!("../../res/skerrin.svg");

/// Draws our own logo in `r`. Only for windows that are rarely open, so it
/// isn't kept.
pub fn own(p: &mut Painter, r: RectF) {
    match p.load_svg(OWN) {
        Ok(doc) => p.svg(&doc, r),
        Err(e) => crate::log::debug(&format!("own logo: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::painter::shot;

    #[test]
    fn windows_can_draw_our_own_logo() {
        let px = shot::drawn(&shot::device(), (48, 48), 1.0, (0, 0), Rgba(0, 0, 0, 0), |p| own(p, RectF { x: 0.0, y: 0.0, w: 48.0, h: 48.0 }));
        let at = |x: usize, y: usize| &px[(y * 48 + x) * 4..][..4];
        assert_eq!(at(0, 0)[3], 0, "round corners");
        assert!(at(24, 20)[..3].iter().all(|c| *c > 200), "the light island: {:?}", at(24, 20));
        assert!(at(6, 42)[0] > at(6, 42)[2], "the water: {:?}", at(6, 42));
    }

    #[test]
    fn windows_can_draw_every_logo() {
        const SIZE: u32 = 48;
        let dev = shot::device();
        for b in Brand::ALL {
            let px = shot::drawn(&dev, (SIZE, SIZE), 1.0, (0, 0), Rgba(0, 0, 0, 0), |p| {
                assert!(p.load_svg(b.svg()).is_ok(), "{b:?}");
                Brands::default().draw(p, *b, RectF { x: 0.0, y: 0.0, w: SIZE as f32, h: SIZE as f32 });
            });
            let covered = px.chunks_exact(4).filter(|p| p[3] > 128).count();
            assert!(covered > (SIZE * SIZE / 10) as usize, "{b:?}: {covered}");
        }
    }
}
