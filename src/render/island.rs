//! The compositor visual tree for the island.
//!
//! ```text
//! root (ContainerVisual, window-sized)
//! └── island (ContainerVisual, rounded geometric clip)
//!     ├── backdrop  (SpriteVisual: host-backdrop blur, or solid colour)
//!     ├── tint      (SpriteVisual: theme tint colour over the blur)
//!     ├── sheen     (SpriteVisual: subtle top-down glass specular highlight)
//!     ├── hl_layer  (ContainerVisual, pinned to the window like content)
//!     │   └── hl    (SpriteVisual: rounded hover highlight; taskbar/island)
//!     ├── content_group (ContainerVisual, pinned to window; fades on expand/collapse)
//!     │   └── content_motion (ContainerVisual: subtle GPU entrance settle)
//!     │       ├── content   (SpriteVisual: tab bar or closed/popup D2D surface)
//!     │       └── panel_clip (ContainerVisual: clipped below tab bar)
//!     │           ├── panel_back (SpriteVisual: the page leaving while tabs change)
//!     │           └── panel (SpriteVisual: active panel D2D surface, GPU tab transitions)
//!     ├── bars      (ContainerVisual: rounded music equaliser bars)
//!     ├── bar_layer (ContainerVisual: thin scrollbar)
//!     └── rim       (ShapeVisual: 1px live contour stroke tracking clip geometry)
//! └── shoulders (two corner pieces for the hanging notch; see shoulder.rs)
//! ```
//!
//! Size, offset and corner radius are animated by the compositor itself
//! (spring animations), so the app does no per-frame work.

use windows::Foundation::Numerics::{Vector2, Vector3};
use windows::Foundation::{IReference, TimeSpan, TypedEventHandler};
use windows::UI::Color;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{
    AnimationIterationBehavior, CompositionBatchTypes, CompositionBrush, CompositionColorGradientStop, CompositionDrawingSurface, CompositionEasingFunction,
    CompositionMappingMode, CompositionPropertySet, CompositionRoundedRectangleGeometry, CompositionSpriteShape, CompositionStretch, CompositionSurfaceBrush,
    Compositor, ContainerVisual, ShapeVisual, SpriteVisual, Vector2KeyFrameAnimation, Vector3KeyFrameAnimation,
};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows::core::{HSTRING, Interface, Result};

use crate::config::{Backdrop, Rgba, Theme};
use crate::events::WM_APP_ANIM_DONE;
use crate::render::device::RenderDevice;
use crate::render::shoulder::{Edge, Shoulders, body_clip};
use crate::ui::painter::{TextCache, draw_on};
use crate::ui::ticker::{self, Ease, Ticker, Way};

/// Spring feel: critically-leaning damped spring, snappy and settled.
const SPRING_DAMPING: f32 = 0.92;
const SPRING_PERIOD_100NS: i64 = 380_000; // 38 ms
/// Asymmetric island shape springs: lively, non-bouncy unfurl when growing,
/// crisp critically-settled tuck when shrinking (zero undershoot on `Slim`).
const GROW_DAMPING: f32 = 0.90;
const GROW_PERIOD_100NS: i64 = 360_000; // 36 ms
/// How long the name of a tab stays.
const TIP_MS: i64 = 1600;
const SHRINK_DAMPING: f32 = 0.96;
const SHRINK_PERIOD_100NS: i64 = 320_000; // 32 ms

/// A sliding title: the text on a surface of its own, moved under a mask that
/// lets its ends fade.
struct Slider {
    of: Ticker,
    on_page: bool,
    scale: f32,
    visual: SpriteVisual,
}

impl Slider {
    fn new(dev: &RenderDevice, text: &TextCache, parent: &SpriteVisual, t: Ticker, on_page: bool, scale: f32) -> Result<Slider> {
        let c = &dev.compositor;
        let r = t.rect;
        // Whole pixels, so that it is sharp while it rests.
        let (x, y) = (((r.x - ticker::LEAN) * scale).round(), (r.y * scale).round());
        let (w, h) = (((r.w + 2.0 * ticker::LEAN) * scale).round(), (r.h * scale).ceil());
        let all = ((t.text_w + 2.0 * ticker::LEAN) * scale).ceil();
        let surface = dev.create_surface(all, h)?;
        draw_on(&surface, &dev.dwrite, text, &ticker::theme(), scale, |p| ticker::draw(p, &t))?;
        let brush = panel_brush(c, &surface)?;
        let (from, to) = if t.rtl { (w - all, 0.0) } else { (0.0, w - all) };

        let plan = t.plan();
        let bezier = |a: (f32, f32), b: (f32, f32)| c.CreateCubicBezierEasingFunction(Vector2 { x: a.0, y: a.1 }, Vector2 { x: b.0, y: b.1 });
        let even = c.CreateLinearEasingFunction()?;
        let ease = |e: Ease| -> Result<CompositionEasingFunction> {
            // A parabola each, so its speed meets that of the even part.
            match e {
                Ease::Even => even.cast(),
                Ease::Off => bezier((1.0 / 3.0, 0.0), (2.0 / 3.0, 1.0 / 3.0))?.cast(),
                Ease::Stop => bezier((1.0 / 3.0, 2.0 / 3.0), (2.0 / 3.0, 1.0))?.cast(),
                Ease::Both => bezier((0.45, 0.0), (0.2, 1.0))?.cast(),
            }
        };
        let time = TimeSpan { duration: (plan.ms * 10_000.0) as i64 };
        let slide = c.CreateScalarKeyFrameAnimation()?;
        for k in &plan.keys {
            slide.InsertKeyFrameWithEasingFunction(k.at, from + (to - from) * k.gone, &ease(k.ease)?)?;
        }
        slide.SetDuration(time)?;

        // An end fades while there is more of the title behind it.
        let mask = c.CreateLinearGradientBrush()?;
        mask.SetStartPoint(Vector2 { x: 0.0, y: 0.0 })?;
        mask.SetEndPoint(Vector2 { x: 1.0, y: 0.0 })?;
        let part = (ticker::FADE * scale / w.max(1.0)).min(0.4);
        let shade = |a: f32| Color { A: (a.clamp(0.0, 1.0) * 255.0) as u8, R: 255, G: 255, B: 255 };
        let stop = |at: f32, a: f32| -> Result<CompositionColorGradientStop> {
            let s = c.CreateColorGradientStopWithOffsetAndColor(at, shade(a))?;
            mask.ColorStops()?.Append(&s)?;
            Ok(s)
        };
        let first = stop(0.0, 1.0)?;
        stop(part, 1.0)?;
        stop(1.0 - part, 1.0)?;
        let last = stop(1.0, 0.0)?;
        let (start_end, far_end) = if t.rtl { (last, first) } else { (first, last) };
        let fades = [(start_end, false), (far_end, true)]
            .into_iter()
            .map(|(s, far)| {
                let a = c.CreateColorKeyFrameAnimation()?;
                for (at, shows) in plan.shades(t.over(), far) {
                    a.InsertKeyFrameWithEasingFunction(at, shade(shows), &even)?;
                }
                a.SetDuration(time)?;
                Ok((s, a))
            })
            .collect::<Result<Vec<_>>>()?;
        if t.way == Way::Loop {
            slide.SetIterationBehavior(AnimationIterationBehavior::Forever)?;
            for (_, a) in &fades {
                a.SetIterationBehavior(AnimationIterationBehavior::Forever)?;
            }
        }

        let masked = c.CreateMaskBrush()?;
        masked.SetSource(&brush)?;
        masked.SetMask(&mask)?;
        let visual = c.CreateSpriteVisual()?;
        visual.SetSize(Vector2 { x: w, y: h })?;
        visual.SetOffset(Vector3 { x, y, z: 0.0 })?;
        visual.SetBrush(&masked)?;
        parent.Children()?.InsertAtTop(&visual)?;
        brush.StartAnimation(&HSTRING::from("Offset.X"), &slide)?;
        for (s, a) in &fades {
            s.StartAnimation(&HSTRING::from("Color"), a)?;
        }
        Ok(Slider { of: t, on_page, scale, visual })
    }

    fn remove(self) {
        if let Ok(p) = self.visual.Parent() {
            let _ = p.Children().and_then(|k| k.Remove(&self.visual));
        }
    }
}

pub struct IslandVisual {
    _target: DesktopWindowTarget,
    root: ContainerVisual,
    island: ContainerVisual,
    geometry: CompositionRoundedRectangleGeometry,
    backdrop: SpriteVisual,
    tint: SpriteVisual,
    /// Subtle top-down glass sheen, stretched live by the compositor.
    sheen: SpriteVisual,
    /// 1 physical-pixel contour rim whose geometry tracks `geometry` live.
    rim: ShapeVisual,
    rim_shape: CompositionSpriteShape,
    glass_shell: bool,
    shell_frame: bool,
    content_group: ContainerVisual,
    content_motion: ContainerVisual,
    content: SpriteVisual,
    panel_clip: ContainerVisual,
    panel_clip_geo: CompositionRoundedRectangleGeometry,
    panel: SpriteVisual,
    panel_surface: Option<CompositionDrawingSurface>,
    /// The page that is leaving while the next one comes in. It has a surface
    /// only once tabs were changed, and until the island's size changes.
    panel_back: SpriteVisual,
    panel_back_surface: Option<CompositionDrawingSurface>,
    panel_visible: bool,
    /// The title that slides by (see `ui::ticker`), and the one on the page that
    /// is leaving.
    ticker: Option<Slider>,
    ticker_back: Option<Slider>,
    /// The glass highlight under the hovered taskbar icon.
    hl: SpriteVisual,
    hl_geo: CompositionRoundedRectangleGeometry,
    hl_on: bool,
    hl_sprung: bool,
    /// How much longer than the rest the highlight takes (see `soften_highlight`).
    hl_slow: f32,
    hl_col: Option<Rgba>,
    hl_off_at: Option<std::time::Instant>,
    /// The thin scrollbar over a scrolling tab.
    bar: SpriteVisual,
    bar_geo: CompositionRoundedRectangleGeometry,
    /// The name under the tab that is pointed at, over all else.
    tip_layer: ContainerVisual,
    tip: Option<SpriteVisual>,
    /// Whether the island is drawn (see `set_seen`).
    seen: bool,
    surface: CompositionDrawingSurface,
    /// Equaliser bars shown on the closed island while music plays; animated
    /// by the compositor so the app does no per-frame work.
    bars: ContainerVisual,
    bar_sprites: Vec<(SpriteVisual, CompositionRoundedRectangleGeometry)>,
    /// They follow a voice (`set_voice`) and don't sway by themselves.
    bars_follow: bool,
    bars_on: bool,
    bars_visible: bool,
    hwnd: isize,
    dev_compositor: windows::UI::Composition::Compositor,
    shoulders: Shoulders,
    /// `at`: where the content's corner is in the window. The content stays
    /// there while the island's offset springs.
    anchor: CompositionPropertySet,
    /// The content is drawn from the island's corner (see
    /// `content_from_island`), not the window's.
    content_from_island: bool,
    /// Where the content goes once a shrink has settled (`settle_content`):
    /// it stays put while it fades out.
    content_after: Option<Vector3>,
    /// The next shape goes with its content at once (see
    /// `snap_content_next_shape`).
    snap_content: bool,
    /// How much slower than usual the shape last moved, or will next.
    ease: f32,
    /// The island's size as last set.
    shape_size: Vector2,
    /// Monotonic counter incremented on every `set_shape` call so stale
    /// `WM_APP_ANIM_DONE` callbacks from interrupted springs can be ignored.
    anim_gen: u64,
    /// How long its animations take next to the usual ones.
    pace: f32,
}

fn color(c: Rgba) -> Color {
    Color { A: c.3, R: c.0, G: c.1, B: c.2 }
}

/// The closed island's fade when it is hidden, and back.
const SEEN_IN_MS: i64 = 80;
const SEEN_OUT_MS: i64 = 250;
/// The hover highlight's fade in and out.
const HIGHLIGHT_FADE_MS: i64 = 120;
/// A popup's entrance: it grows from this scale while fading in, and leaves
/// shrinking back to it while fading out (ms).
const POP_SCALE: f32 = 0.92;
const POP_IN_MS: i64 = 140;
const POP_OUT_MS: i64 = 120;
/// The shortest an animation can be.
const AT_ONCE: TimeSpan = TimeSpan { duration: 10_000 };
/// A sliding dock's fade.
const SLIDE_FADE_MS: i64 = 200;

/// Puts a property somewhere at once. Setting it plainly is ignored while a
/// spring still moves it, even after `StopAnimation`: it stays wherever the
/// spring had taken it. An animation that stands still takes over for sure,
/// but a spring started at once after it starts from the plain value: set
/// both.
fn at_once2(c: &Compositor, v: Vector2) -> Result<Vector2KeyFrameAnimation> {
    let a = c.CreateVector2KeyFrameAnimation()?;
    a.InsertKeyFrame(0.0, v)?;
    a.InsertKeyFrame(1.0, v)?;
    a.SetDuration(AT_ONCE)?;
    Ok(a)
}

fn at_once3(c: &Compositor, v: Vector3) -> Result<Vector3KeyFrameAnimation> {
    let a = c.CreateVector3KeyFrameAnimation()?;
    a.InsertKeyFrame(0.0, v)?;
    a.InsertKeyFrame(1.0, v)?;
    a.SetDuration(AT_ONCE)?;
    Ok(a)
}

/// A spring's period, `pace` times the usual.
fn period(pace: f32) -> TimeSpan {
    TimeSpan { duration: (SPRING_PERIOD_100NS as f32 * pace) as i64 }
}

fn spring2(c: &windows::UI::Composition::Compositor, pace: f32, v: Vector2) -> Result<windows::UI::Composition::SpringVector2NaturalMotionAnimation> {
    let a = c.CreateSpringVector2Animation()?;
    a.SetFinalValue(&IReference::from(v))?;
    a.SetDampingRatio(SPRING_DAMPING)?;
    a.SetPeriod(period(pace))?;
    Ok(a)
}

fn spring3(c: &windows::UI::Composition::Compositor, pace: f32, v: Vector3) -> Result<windows::UI::Composition::SpringVector3NaturalMotionAnimation> {
    let a = c.CreateSpringVector3Animation()?;
    a.SetFinalValue(&IReference::from(v))?;
    a.SetDampingRatio(SPRING_DAMPING)?;
    a.SetPeriod(period(pace))?;
    Ok(a)
}

fn shape_spring2(c: &Compositor, pace: f32, growing: bool, v: Vector2) -> Result<windows::UI::Composition::SpringVector2NaturalMotionAnimation> {
    let (damp, p) = if growing { (GROW_DAMPING, GROW_PERIOD_100NS) } else { (SHRINK_DAMPING, SHRINK_PERIOD_100NS) };
    let a = c.CreateSpringVector2Animation()?;
    a.SetFinalValue(&IReference::from(v))?;
    a.SetDampingRatio(damp)?;
    a.SetPeriod(TimeSpan { duration: (p as f32 * pace) as i64 })?;
    Ok(a)
}

fn shape_spring3(c: &Compositor, pace: f32, growing: bool, v: Vector3) -> Result<windows::UI::Composition::SpringVector3NaturalMotionAnimation> {
    let (damp, p) = if growing { (GROW_DAMPING, GROW_PERIOD_100NS) } else { (SHRINK_DAMPING, SHRINK_PERIOD_100NS) };
    let a = c.CreateSpringVector3Animation()?;
    a.SetFinalValue(&IReference::from(v))?;
    a.SetDampingRatio(damp)?;
    a.SetPeriod(TimeSpan { duration: (p as f32 * pace) as i64 })?;
    Ok(a)
}

/// Crisp, non-bouncy spring for gliding hover highlights between adjacent controls.
/// How large the hover light starts, next to its button.
const HOVER_FROM: f32 = 0.84;

fn hover_spring2(c: &Compositor, pace: f32, v: Vector2) -> Result<windows::UI::Composition::SpringVector2NaturalMotionAnimation> {
    let a = c.CreateSpringVector2Animation()?;
    a.SetFinalValue(&IReference::from(v))?;
    a.SetDampingRatio(0.94)?;
    a.SetPeriod(TimeSpan { duration: (240_000.0 * pace) as i64 })?;
    Ok(a)
}

fn hover_spring3(c: &Compositor, pace: f32, v: Vector3) -> Result<windows::UI::Composition::SpringVector3NaturalMotionAnimation> {
    let a = c.CreateSpringVector3Animation()?;
    a.SetFinalValue(&IReference::from(v))?;
    a.SetDampingRatio(0.94)?;
    a.SetPeriod(TimeSpan { duration: (240_000.0 * pace) as i64 })?;
    Ok(a)
}

/// Smooth decelerate curve for entrances / fade-ins.
fn ease_enter(c: &Compositor) -> Result<CompositionEasingFunction> {
    c.CreateCubicBezierEasingFunction(Vector2 { x: 0.16, y: 1.0 }, Vector2 { x: 0.30, y: 1.0 })?.cast()
}

/// How a page's text comes and goes when tabs change: even, so neither end of
/// the fade looks like a blink.
fn ease_page(c: &Compositor) -> Result<CompositionEasingFunction> {
    c.CreateCubicBezierEasingFunction(Vector2 { x: 0.33, y: 0.0 }, Vector2 { x: 0.67, y: 1.0 })?.cast()
}

/// Shows `s` at its own size from the top left corner.
fn panel_brush(c: &Compositor, s: &CompositionDrawingSurface) -> Result<CompositionSurfaceBrush> {
    let b = c.CreateSurfaceBrushWithSurface(s)?;
    b.SetStretch(CompositionStretch::None)?;
    b.SetHorizontalAlignmentRatio(0.0)?;
    b.SetVerticalAlignmentRatio(0.0)?;
    Ok(b)
}

/// Changing tabs (ms at the normal pace, DIP): how long both pages move, how
/// far each goes, how fast the old one fades, and when the new one starts to
/// show and is all there.
const PAGE_MS: f32 = 340.0;
const PAGE_IN_DIP: f32 = 30.0;
const PAGE_OUT_DIP: f32 = 22.0;
const PAGE_OUT_MS: f32 = 100.0;
const PAGE_WAIT_MS: f32 = 20.0;
const PAGE_IN_MS: f32 = 190.0;

/// Crisp smooth curve for exits / fade-outs.
fn ease_exit(c: &Compositor) -> Result<CompositionEasingFunction> {
    c.CreateCubicBezierEasingFunction(Vector2 { x: 0.40, y: 0.0 }, Vector2 { x: 0.20, y: 1.0 })?.cast()
}

/// Most of the way in the middle, but slowly enough to be followed.
fn ease_even(c: &Compositor) -> Result<CompositionEasingFunction> {
    c.CreateCubicBezierEasingFunction(Vector2 { x: 0.33, y: 0.0 }, Vector2 { x: 0.67, y: 1.0 })?.cast()
}

/// How long Start takes to go at `pace`. Never so short that it seems to go at
/// once: at the quick speed it did.
pub fn start_exit_ms(pace: f32) -> i64 {
    if pace <= 0.0 { 1 } else { ((300.0 * pace) as i64).max(220) }
}

fn fade(c: &windows::UI::Composition::Compositor, pace: f32, to: f32, ms: i64) -> Result<windows::UI::Composition::ScalarKeyFrameAnimation> {
    let a = c.CreateScalarKeyFrameAnimation()?;
    let scaled = ((ms as f32 * pace) as i64).max(1);
    if scaled <= 1 {
        a.InsertKeyFrame(1.0, to)?;
    } else {
        let ease = if to > 0.5 { ease_enter(c)? } else { ease_exit(c)? };
        a.InsertKeyFrameWithEasingFunction(1.0, to, &ease)?;
    }
    a.SetDuration(TimeSpan { duration: scaled * 10_000 })?;
    Ok(a)
}

impl IslandVisual {
    pub fn new(dev: &RenderDevice, hwnd: HWND) -> Result<Self> {
        Self::build(dev, hwnd, true)
    }

    /// Drawn beneath what Windows itself puts on the window (live previews
    /// of other windows).
    pub fn beneath(dev: &RenderDevice, hwnd: HWND) -> Result<Self> {
        Self::build(dev, hwnd, false)
    }

    fn build(dev: &RenderDevice, hwnd: HWND, topmost: bool) -> Result<Self> {
        let c = &dev.compositor;
        let interop: ICompositorDesktopInterop = c.cast()?;
        let target = unsafe { interop.CreateDesktopWindowTarget(hwnd, topmost)? };

        let root = c.CreateContainerVisual()?;
        root.SetRelativeSizeAdjustment(Vector2 { x: 1.0, y: 1.0 })?;
        target.SetRoot(&root)?;

        let island = c.CreateContainerVisual()?;
        let geometry = c.CreateRoundedRectangleGeometry()?;
        let clip = c.CreateGeometricClipWithGeometry(&geometry)?;
        island.SetClip(&clip)?;
        root.Children()?.InsertAtTop(&island)?;

        let full = Vector2 { x: 1.0, y: 1.0 };
        let backdrop = c.CreateSpriteVisual()?;
        backdrop.SetRelativeSizeAdjustment(full)?;
        let tint = c.CreateSpriteVisual()?;
        tint.SetRelativeSizeAdjustment(full)?;
        let sheen = c.CreateSpriteVisual()?;
        sheen.SetRelativeSizeAdjustment(full)?;
        sheen.SetIsVisible(false)?;
        let rim = c.CreateShapeVisual()?;
        rim.SetRelativeSizeAdjustment(full)?;
        rim.SetIsVisible(false)?;
        let rim_geo = c.CreateRoundedRectangleGeometry()?;
        let rim_shape = c.CreateSpriteShapeWithGeometry(&rim_geo)?;
        rim_shape.SetStrokeThickness(1.0)?;
        rim.Shapes()?.Append(&rim_shape)?;
        // Track `geometry` inset by 0.5 physical px so the 1px stroke hugs
        // the live springing contour (and skips the top edge on hanging notches).
        let rim_size = c.CreateExpressionAnimationWithExpression(&HSTRING::from("Vector2(Max(geo.Size.X - 1.0, 0.0), Max(geo.Size.Y - 1.0, 0.0))"))?;
        rim_size.SetReferenceParameter(&HSTRING::from("geo"), &geometry)?;
        rim_geo.StartAnimation(&HSTRING::from("Size"), &rim_size)?;
        let rim_off = c.CreateExpressionAnimationWithExpression(&HSTRING::from("Vector2(geo.Offset.X + 0.5, geo.Offset.Y + 0.5)"))?;
        rim_off.SetReferenceParameter(&HSTRING::from("geo"), &geometry)?;
        rim_geo.StartAnimation(&HSTRING::from("Offset"), &rim_off)?;
        let rim_rad = c.CreateExpressionAnimationWithExpression(&HSTRING::from("Vector2(Max(geo.CornerRadius.X - 0.5, 0.0), Max(geo.CornerRadius.Y - 0.5, 0.0))"))?;
        rim_rad.SetReferenceParameter(&HSTRING::from("geo"), &geometry)?;
        rim_geo.StartAnimation(&HSTRING::from("CornerRadius"), &rim_rad)?;

        let content_group = c.CreateContainerVisual()?;
        let content_motion = c.CreateContainerVisual()?;
        let content = c.CreateSpriteVisual()?;
        let panel_clip = c.CreateContainerVisual()?;
        let panel_clip_geo = c.CreateRoundedRectangleGeometry()?;
        panel_clip.SetClip(&c.CreateGeometricClipWithGeometry(&panel_clip_geo)?)?;
        panel_clip.SetIsVisible(false)?;
        let panel = c.CreateSpriteVisual()?;
        let panel_back = c.CreateSpriteVisual()?;
        panel_back.SetOpacity(0.0)?;
        panel_clip.Children()?.InsertAtTop(&panel_back)?;
        panel_clip.Children()?.InsertAtTop(&panel)?;
        let motion_kids = content_motion.Children()?;
        motion_kids.InsertAtTop(&content)?;
        motion_kids.InsertAtTop(&panel_clip)?;
        content_group.Children()?.InsertAtTop(&content_motion)?;

        let hl_layer = c.CreateContainerVisual()?;
        let hl = c.CreateSpriteVisual()?;
        hl.SetOpacity(0.0)?;
        let hl_geo = c.CreateRoundedRectangleGeometry()?;
        hl.SetClip(&c.CreateGeometricClipWithGeometry(&hl_geo)?)?;
        // The clip follows the highlight's (animated) size.
        let follow = c.CreateExpressionAnimationWithExpression(&HSTRING::from("hl.Size"))?;
        follow.SetReferenceParameter(&HSTRING::from("hl"), &hl)?;
        hl_geo.StartAnimation(&HSTRING::from("Size"), &follow)?;
        hl_layer.Children()?.InsertAtTop(&hl)?;
        let kids = island.Children()?;
        kids.InsertAtTop(&backdrop)?;
        kids.InsertAtTop(&tint)?;
        kids.InsertAtTop(&sheen)?;
        kids.InsertAtTop(&hl_layer)?;
        kids.InsertAtTop(&content_group)?;
        let bars = c.CreateContainerVisual()?;
        bars.SetIsVisible(false)?;
        kids.InsertAtTop(&bars)?;
        // The scrollbar lies over the content, in the content's frame.
        let bar_layer = c.CreateContainerVisual()?;
        let bar = c.CreateSpriteVisual()?;
        bar.SetOpacity(0.0)?;
        let bar_geo = c.CreateRoundedRectangleGeometry()?;
        bar.SetClip(&c.CreateGeometricClipWithGeometry(&bar_geo)?)?;
        let follow_bar = c.CreateExpressionAnimationWithExpression(&HSTRING::from("bar.Size"))?;
        follow_bar.SetReferenceParameter(&HSTRING::from("bar"), &bar)?;
        bar_geo.StartAnimation(&HSTRING::from("Size"), &follow_bar)?;
        bar_layer.Children()?.InsertAtTop(&bar)?;
        kids.InsertAtTop(&bar_layer)?;
        let tip_layer = c.CreateContainerVisual()?;
        kids.InsertAtTop(&tip_layer)?;
        kids.InsertAtTop(&rim)?;

        let surface = dev.create_surface(1.0, 1.0)?;
        let brush = c.CreateSurfaceBrushWithSurface(&surface)?;
        brush.SetStretch(CompositionStretch::None)?;
        brush.SetHorizontalAlignmentRatio(0.0)?;
        brush.SetVerticalAlignmentRatio(0.0)?;
        content.SetBrush(&brush)?;

        // Keep the content where the island is going while the island's
        // offset animates, so the clip reveals/hides it instead of sliding it.
        let shoulders = Shoulders::new(c, &dev.d2d_factory, &root, &island, &geometry)?;
        let anchor = c.CreatePropertySet()?;
        anchor.InsertVector3(&HSTRING::from("at"), Vector3::default())?;
        let pin = c.CreateExpressionAnimationWithExpression(&HSTRING::from("anchor.at - island.Offset"))?;
        pin.SetReferenceParameter(&HSTRING::from("island"), &island)?;
        pin.SetReferenceParameter(&HSTRING::from("anchor"), &anchor)?;
        content_group.StartAnimation(&HSTRING::from("Offset"), &pin)?;
        hl_layer.StartAnimation(&HSTRING::from("Offset"), &pin)?;
        bar_layer.StartAnimation(&HSTRING::from("Offset"), &pin)?;
        tip_layer.StartAnimation(&HSTRING::from("Offset"), &pin)?;

        Ok(Self {
            _target: target,
            root,
            island,
            geometry,
            backdrop,
            tint,
            sheen,
            rim,
            rim_shape,
            glass_shell: false,
            shell_frame: true,
            content_group,
            content_motion,
            content,
            panel_clip,
            panel_clip_geo,
            panel,
            panel_surface: None,
            panel_back,
            panel_back_surface: None,
            panel_visible: false,
            ticker: None,
            ticker_back: None,
            hl,
            hl_geo,
            hl_on: false,
            hl_sprung: false,
            hl_slow: 1.0,
            hl_col: None,
            hl_off_at: None,
            bar,
            bar_geo,
            tip_layer,
            tip: None,
            seen: true,
            surface,
            bars,
            bar_sprites: Vec::new(),
            bars_follow: false,
            bars_on: false,
            bars_visible: false,
            hwnd: hwnd.0 as isize,
            dev_compositor: c.clone(),
            shoulders,
            anchor,
            content_from_island: false,
            content_after: None,
            snap_content: false,
            ease: 1.0,
            shape_size: Vector2 { x: 0.0, y: 0.0 },
            anim_gen: 0,
            pace: 1.0,
        })
    }

    /// Makes its animations take `pace` times as long (1 is the usual).
    /// The content is drawn from the island's own corner and goes where the
    /// island goes (the notch, whose window has room for every size). Others
    /// draw from the window's corner.
    pub fn content_from_island(&mut self) {
        self.content_from_island = true;
    }

    /// How much slower than usual the shape moves from now on.
    pub fn set_ease(&mut self, ease: f32) {
        self.ease = ease;
    }

    /// The pace its shape moves at.
    pub fn shape_pace(&self) -> f32 {
        self.pace * self.ease
    }

    /// The next `set_shape` moves the content to its new place at once, even
    /// when the shape shrinks. For new content (a popup) drawn for the new
    /// size: waiting for the shrink would show it at the old place first.
    pub fn snap_content_next_shape(&mut self) {
        self.snap_content = true;
    }

    /// Enables compositor-native glass sheen, contour rim, and dark glass
    /// neutralizer (used by the Dynamic Island so framing tracks springs live
    /// without flickering with `content`).
    pub fn enable_glass_shell(&mut self) {
        self.glass_shell = true;
    }

    /// Shows or hides the glass sheen and contour rim (off on the thin `Slim`
    /// line so it stays clean and unobtrusive).
    pub fn set_shell_frame(&mut self, visible: bool, animate: bool) -> Result<()> {
        if !self.glass_shell || visible == self.shell_frame {
            return Ok(());
        }
        self.shell_frame = visible;
        let to = if visible { 1.0 } else { 0.0 };
        let ms = if !animate { 1 } else if visible { 120 } else { 80 };
        let c = &self.dev_compositor;
        self.sheen.StartAnimation(&HSTRING::from("Opacity"), &fade(c, self.pace, to, ms)?)?;
        self.rim.StartAnimation(&HSTRING::from("Opacity"), &fade(c, self.pace, to, ms)?)
    }

    /// Current shape animation generation counter.
    pub fn anim_gen(&self) -> u64 {
        self.anim_gen
    }

    /// Whether a `WM_APP_ANIM_DONE` message belongs to the latest `set_shape`.
    pub fn is_current_anim(&self, wp: WPARAM) -> bool {
        wp.0 == self.anim_gen as usize
    }

    pub fn pace(&self) -> f32 {
        self.pace
    }

    /// A shrink has settled: the content goes where the island now is.
    pub fn settle_content(&mut self) -> Result<()> {
        match self.content_after.take() {
            Some(at) => self.anchor.InsertVector3(&HSTRING::from("at"), at),
            None => Ok(()),
        }
    }

    /// Hides shoulders and fading-out equaliser bars once an animated shrink
    /// has settled.
    pub fn settle_shoulders(&mut self) -> Result<()> {
        if !self.bars_on && self.bars_visible {
            self.bars.StopAnimation(&HSTRING::from("Opacity"))?;
            self.bars.SetOpacity(0.0)?;
            self.bars.SetIsVisible(false)?;
            self.bars_visible = false;
        }
        self.shoulders.hide_if_empty()
    }

    /// The highlight comes, glides and goes `by` times slower: on the dock it
    /// keeps step with the icon growing on it.
    pub fn soften_highlight(&mut self, by: f32) {
        self.hl_slow = by;
    }

    pub fn set_pace(&mut self, pace: f32) {
        self.pace = pace.clamp(0.25, 4.0);
    }

    pub fn set_theme(&mut self, t: &Theme) -> Result<()> {
        let c = &self.dev_compositor;
        let effective_tint = if self.glass_shell && t.backdrop == Backdrop::Glass {
            super::island_glass_tint(t)
        } else {
            t.tint
        };
        match t.backdrop {
            // Transparency effects off: Windows would paint the blur as a flat
            // colour, so show the desktop through a denser tint instead.
            Backdrop::Glass if !super::transparency_enabled() => {
                let tint: CompositionBrush = c.CreateColorBrushWithColor(color(super::glass_tint(effective_tint, t.chosen)))?.cast()?;
                self.backdrop.SetBrush(None::<&CompositionBrush>)?;
                self.tint.SetBrush(&tint)?;
                self.shoulders.set_brushes(&tint, None)?;
            }
            Backdrop::Glass => {
                let back: CompositionBrush = c.CreateHostBackdropBrush()?.cast()?;
                let tint: CompositionBrush = c.CreateColorBrushWithColor(color(effective_tint))?.cast()?;
                self.backdrop.SetBrush(&back)?;
                self.tint.SetBrush(&tint)?;
                self.shoulders.set_brushes(&back, Some(&tint))?;
            }
            Backdrop::Solid => {
                let back: CompositionBrush = c.CreateColorBrushWithColor(color(t.tint))?.cast()?;
                self.backdrop.SetBrush(&back)?;
                self.tint.SetBrush(None::<&CompositionBrush>)?;
                self.shoulders.set_brushes(&back, None)?;
            }
        }
        if self.glass_shell {
            let dark = super::is_dark_theme(t);
            let show_sheen = t.backdrop == Backdrop::Glass;
            if show_sheen {
                let grad = c.CreateLinearGradientBrush()?;
                grad.SetMappingMode(CompositionMappingMode::Relative)?;
                grad.SetStartPoint(Vector2 { x: 0.0, y: 0.0 })?;
                grad.SetEndPoint(Vector2 { x: 0.0, y: 1.0 })?;
                let stops = grad.ColorStops()?;
                if dark {
                    stops.Append(&c.CreateColorGradientStopWithOffsetAndColor(0.0, color(Rgba(0xFF, 0xFF, 0xFF, 20)))?)?;
                    stops.Append(&c.CreateColorGradientStopWithOffsetAndColor(0.38, color(Rgba(0xFF, 0xFF, 0xFF, 6)))?)?;
                    stops.Append(&c.CreateColorGradientStopWithOffsetAndColor(1.0, color(Rgba(0xFF, 0xFF, 0xFF, 0)))?)?;
                } else {
                    stops.Append(&c.CreateColorGradientStopWithOffsetAndColor(0.0, color(Rgba(0xFF, 0xFF, 0xFF, 54)))?)?;
                    stops.Append(&c.CreateColorGradientStopWithOffsetAndColor(0.45, color(Rgba(0xFF, 0xFF, 0xFF, 14)))?)?;
                    stops.Append(&c.CreateColorGradientStopWithOffsetAndColor(1.0, color(Rgba(0xFF, 0xFF, 0xFF, 0)))?)?;
                }
                self.sheen.SetBrush(&grad)?;
            } else {
                self.sheen.SetBrush(None::<&CompositionBrush>)?;
            }
            self.sheen.SetIsVisible(show_sheen)?;
            self.sheen.SetOpacity(if self.shell_frame { 1.0 } else { 0.0 })?;

            let rim_col = match (t.backdrop, dark) {
                (Backdrop::Glass, true) => Rgba(0xFF, 0xFF, 0xFF, 0x2A),
                (Backdrop::Glass, false) => Rgba(0x00, 0x00, 0x00, 0x22),
                (Backdrop::Solid, true) => Rgba(0xFF, 0xFF, 0xFF, 0x1E),
                (Backdrop::Solid, false) => Rgba(0x00, 0x00, 0x00, 0x1A),
            };
            self.rim_shape.SetStrokeBrush(&c.CreateColorBrushWithColor(color(rim_col))?)?;
            self.rim.SetIsVisible(true)?;
            self.rim.SetOpacity(if self.shell_frame { 1.0 } else { 0.0 })?;
        }
        Ok(())
    }

    /// Shows or hides the whole island (fullscreen apps, tray "Pause").
    pub fn set_visible(&self, visible: bool) -> Result<()> {
        self.root.SetIsVisible(visible)
    }

    pub fn is_seen(&self) -> bool {
        self.seen
    }

    /// Fades the whole island out or in; its window stays, so the pointer can
    /// still call it. Without `animate`, at once.
    pub fn set_seen(&mut self, seen: bool, animate: bool) -> Result<()> {
        if seen == self.seen {
            return Ok(());
        }
        self.seen = seen;
        // Coming back is quick: a popup or the open island is on its way.
        let ms = if !animate { 1 } else if seen { SEEN_IN_MS } else { SEEN_OUT_MS };
        self.root.StartAnimation(&HSTRING::from("Opacity"), &fade(&self.dev_compositor, self.pace, if seen { 1.0 } else { 0.0 }, ms)?)
    }

    /// Sets the island's size, its offset inside the window and its corner
    /// radius (all physical pixels). An island that `hang`s from an edge has
    /// square corners on that edge (flush with the screen) and, with
    /// `shoulder` > 0, curved shoulders at both ends of the body there.
    /// With `animate`, the compositor springs to the new values and
    /// `WM_APP_ANIM_DONE` is posted when it settles.
    pub fn set_shape(&mut self, size: Vector2, offset: Vector2, radius: f32, hang: Option<Edge>, shoulder: f32, animate: bool) -> Result<()> {
        let pace = self.shape_pace();
        let r = Vector2 { x: radius, y: radius };
        let off3 = Vector3 { x: offset.x, y: offset.y, z: 0.0 };
        let (geo_off, geo_size) = body_clip(hang, size, radius, shoulder);
        let sh = if hang.is_some() { shoulder } else { 0.0 };
        self.shoulders.set_size(hang.unwrap_or(Edge::Top), sh, animate, pace)?;
        let growing = size.x * size.y >= self.shape_size.x * self.shape_size.y;
        let snap = std::mem::take(&mut self.snap_content);
        if self.content_from_island {
            let shrinks = animate && !snap && !growing;
            if shrinks {
                self.content_after = Some(off3);
            } else {
                self.content_after = None;
                self.anchor.InsertVector3(&HSTRING::from("at"), off3)?;
            }
        }
        self.shape_size = size;
        self.anim_gen = self.anim_gen.wrapping_add(1);
        let seq = self.anim_gen;
        let c = &self.dev_compositor;
        if !animate {
            self.island.SetSize(size)?;
            self.island.SetOffset(off3)?;
            self.geometry.SetSize(geo_size)?;
            self.geometry.SetOffset(geo_off)?;
            self.geometry.SetCornerRadius(r)?;
            self.island.StartAnimation(&HSTRING::from("Size"), &at_once2(c, size)?)?;
            self.island.StartAnimation(&HSTRING::from("Offset"), &at_once3(c, off3)?)?;
            self.geometry.StartAnimation(&HSTRING::from("Size"), &at_once2(c, geo_size)?)?;
            self.geometry.StartAnimation(&HSTRING::from("Offset"), &at_once2(c, geo_off)?)?;
            return self.geometry.StartAnimation(&HSTRING::from("CornerRadius"), &at_once2(c, r)?);
        }

        let batch = c.CreateScopedBatch(CompositionBatchTypes::Animation)?;
        self.island.StartAnimation(&HSTRING::from("Size"), &shape_spring2(c, pace, growing, size)?)?;
        self.island.StartAnimation(&HSTRING::from("Offset"), &shape_spring3(c, pace, growing, off3)?)?;
        self.geometry.StartAnimation(&HSTRING::from("Size"), &shape_spring2(c, pace, growing, geo_size)?)?;
        self.geometry.StartAnimation(&HSTRING::from("Offset"), &shape_spring2(c, pace, growing, geo_off)?)?;
        self.geometry.StartAnimation(&HSTRING::from("CornerRadius"), &shape_spring2(c, pace, growing, r)?)?;
        batch.End()?;

        let hwnd = self.hwnd;
        batch.Completed(&TypedEventHandler::new(move |_, _| {
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_APP_ANIM_DONE, WPARAM(seq as usize), LPARAM(0));
            }
            Ok(())
        }))?;
        Ok(())
    }

    /// Moves the hover highlight to `r` (physical px, window coordinates),
    /// gliding there with the island's spring if it is already showing;
    /// `None` fades it out.
    pub fn set_highlight(&mut self, r: Option<crate::layout::RectF>, radius: f32, col: Rgba) -> Result<()> {
        self.highlight(r, radius, col, true)
    }

    /// As `set_highlight`, but it jumps to its new place at once instead of
    /// gliding: a menu's row keeps up with a pointer run down its lines.
    pub fn set_highlight_now(&mut self, r: Option<crate::layout::RectF>, radius: f32, col: Rgba) -> Result<()> {
        self.highlight(r, radius, col, false)
    }

    /// The highlight under the pointer in the open island: it appears where
    /// the pointer is and never travels. Without `animate` (Windows' own
    /// animation switch is off) it also appears and goes at once.
    pub fn set_hover(&mut self, r: Option<crate::layout::RectF>, radius: f32, col: Rgba, animate: bool) -> Result<()> {
        self.set_hover_ms(r, radius, col, if animate { HIGHLIGHT_FADE_MS } else { 1 })
    }

    /// Like `set_hover`, with explicit glide control and fade duration (ms):
    /// tracks a scrolling control 1:1 when `glide == false`, and smoothly glides
    /// between adjacent controls (including across brief inter-row scroll gaps)
    /// when `glide == true`.
    pub fn set_hover_smooth(&mut self, r: Option<crate::layout::RectF>, radius: f32, col: Rgba, glide: bool, fade_ms: i64) -> Result<()> {
        let c = &self.dev_compositor;
        let Some(r) = r else {
            if self.hl_on {
                self.hl_on = false;
                self.hl_off_at = Some(std::time::Instant::now());
                self.hl.StartAnimation(&HSTRING::from("Opacity"), &fade(c, self.pace, 0.0, fade_ms)?)?;
            }
            return Ok(());
        };
        if self.hl_col != Some(col) {
            self.hl.SetBrush(&c.CreateColorBrushWithColor(color(col))?)?;
            self.hl_col = Some(col);
        }
        let rad = Vector2 { x: radius, y: radius };
        let off = Vector3 { x: r.x, y: r.y, z: 0.0 };
        let size = Vector2 { x: r.w, y: r.h };
        let recently_on = self.hl_on || self.hl_off_at.is_some_and(|t| t.elapsed().as_millis() <= 80);
        if glide && recently_on {
            self.hl_sprung = true;
            self.hl_geo.SetCornerRadius(rad)?;
            self.hl.StartAnimation(&HSTRING::from("Offset"), &hover_spring3(c, self.pace, off)?)?;
            self.hl.StartAnimation(&HSTRING::from("Size"), &hover_spring2(c, self.pace, size)?)?;
            if !self.hl_on {
                self.hl.StartAnimation(&HSTRING::from("Opacity"), &fade(c, self.pace, 1.0, fade_ms)?)?;
            }
        } else {
            self.hl_geo.SetCornerRadius(rad)?;
            // Coming up from nothing it opens out of the button's middle.
            let opens = !self.hl_on && fade_ms > 1;
            if opens || self.hl_sprung {
                self.hl_sprung = opens;
                let k = if opens { HOVER_FROM } else { 1.0 };
                let from = Vector2 { x: size.x * k, y: size.y * k };
                let at = Vector3 { x: off.x + (size.x - from.x) / 2.0, y: off.y + (size.y - from.y) / 2.0, z: 0.0 };
                self.hl.StartAnimation(&HSTRING::from("Offset"), &at_once3(c, at)?)?;
                self.hl.StartAnimation(&HSTRING::from("Size"), &at_once2(c, from)?)?;
                if opens {
                    self.hl.SetOffset(at)?;
                    self.hl.SetSize(from)?;
                    self.hl.StartAnimation(&HSTRING::from("Offset"), &hover_spring3(c, self.pace, off)?)?;
                    self.hl.StartAnimation(&HSTRING::from("Size"), &hover_spring2(c, self.pace, size)?)?;
                }
            }
            if !opens {
                self.hl.SetOffset(off)?;
                self.hl.SetSize(size)?;
            }
            if !self.hl_on {
                self.hl.StartAnimation(&HSTRING::from("Opacity"), &fade(c, self.pace, 1.0, fade_ms)?)?;
            }
        }
        self.hl_on = true;
        self.hl_off_at = None;
        Ok(())
    }

    pub fn set_hover_ms(&mut self, r: Option<crate::layout::RectF>, radius: f32, col: Rgba, fade_ms: i64) -> Result<()> {
        self.highlight_fading(r, radius, col, false, fade_ms)
    }

    /// Shows a name drawn by `draw` in `r` (px) for a while, or takes it away.
    /// Another one takes its place at once: the pointer goes from tab to tab.
    pub fn set_tip(&mut self, dev: &RenderDevice, tip: Option<(crate::layout::RectF, impl FnOnce(&CompositionDrawingSurface) -> Result<()>)>, animate: bool) -> Result<()> {
        let c = &self.dev_compositor;
        let opacity = HSTRING::from("Opacity");
        let Some((r, draw)) = tip else {
            // It is let go of when the next one comes.
            return self.tip.as_ref().map_or(Ok(()), |t| t.StartAnimation(&opacity, &fade(c, self.pace, 0.0, if animate { HIGHLIGHT_FADE_MS } else { 1 })?));
        };
        let surface = dev.create_surface(r.w, r.h)?;
        draw(&surface)?;
        let v = c.CreateSpriteVisual()?;
        v.SetSize(Vector2 { x: r.w, y: r.h })?;
        v.SetOffset(Vector3 { x: r.x, y: r.y, z: 0.0 })?;
        v.SetBrush(&panel_brush(c, &surface)?)?;
        let before = self.tip.replace(v.clone());
        let kids = self.tip_layer.Children()?;
        kids.RemoveAll()?;
        kids.InsertAtTop(&v)?;
        let a = c.CreateScalarKeyFrameAnimation()?;
        let (begin, stays) = if animate { (if before.is_some() { 0.6 } else { 0.0 }, 0.88) } else { (1.0, 0.999) };
        a.InsertKeyFrame(0.0, begin)?;
        a.InsertKeyFrame(0.07, 1.0)?;
        a.InsertKeyFrame(stays, 1.0)?;
        a.InsertKeyFrame(1.0, 0.0)?;
        a.SetDuration(TimeSpan { duration: TIP_MS * 10_000 })?;
        v.StartAnimation(&opacity, &a)
    }

    /// Puts the scrollbar's thumb at `r` (physical px, from the content's
    /// corner), or hides it. With `wake` it shows at once and fades out again
    /// a moment later; without, it keeps what it is doing. The compositor
    /// does the fading, so the app has no timer for it.
    pub fn set_scrollbar(&self, r: Option<crate::layout::RectF>, radius: f32, col: Rgba, wake: bool, animate: bool) -> Result<()> {
        let c = &self.dev_compositor;
        let opacity = HSTRING::from("Opacity");
        let Some(r) = r else {
            return self.bar.StartAnimation(&opacity, &fade(c, self.pace, 0.0, if animate { HIGHLIGHT_FADE_MS } else { 1 })?);
        };
        let off = Vector3 { x: r.x, y: r.y, z: 0.0 };
        let size = Vector2 { x: r.w, y: r.h };
        self.bar.SetBrush(&c.CreateColorBrushWithColor(color(col))?)?;
        self.bar_geo.SetCornerRadius(Vector2 { x: radius, y: radius })?;
        self.bar.SetOffset(off)?;
        self.bar.SetSize(size)?;
        self.bar.StartAnimation(&HSTRING::from("Offset"), &at_once3(c, off)?)?;
        self.bar.StartAnimation(&HSTRING::from("Size"), &at_once2(c, size)?)?;
        if wake {
            // Fully there for a while, then gone.
            let ms = if animate { 1300 } else { 600 };
            let a = c.CreateScalarKeyFrameAnimation()?;
            a.InsertKeyFrame(0.0, 1.0)?;
            a.InsertKeyFrame(if animate { 0.7 } else { 0.999 }, 1.0)?;
            a.InsertKeyFrame(1.0, 0.0)?;
            a.SetDuration(TimeSpan { duration: ms * 10_000 })?;
            self.bar.StartAnimation(&opacity, &a)?;
        }
        Ok(())
    }

    fn highlight(&mut self, r: Option<crate::layout::RectF>, radius: f32, col: Rgba, glide: bool) -> Result<()> {
        self.highlight_fading(r, radius, col, glide, HIGHLIGHT_FADE_MS)
    }

    fn highlight_fading(&mut self, r: Option<crate::layout::RectF>, radius: f32, col: Rgba, glide: bool, fade_ms: i64) -> Result<()> {
        let c = &self.dev_compositor;
        let pace = self.pace * self.hl_slow;
        let Some(r) = r else {
            if self.hl_on {
                self.hl_on = false;
                self.hl.StartAnimation(&HSTRING::from("Opacity"), &fade(c, pace, 0.0, fade_ms)?)?;
            }
            return Ok(());
        };
        if self.hl_col != Some(col) {
            self.hl.SetBrush(&c.CreateColorBrushWithColor(color(col))?)?;
            self.hl_col = Some(col);
        }
        self.hl_geo.SetCornerRadius(Vector2 { x: radius, y: radius })?;
        let off = Vector3 { x: r.x, y: r.y, z: 0.0 };
        let size = Vector2 { x: r.w, y: r.h };
        if self.hl_on && glide {
            self.hl_sprung = true;
            self.hl.StartAnimation(&HSTRING::from("Offset"), &spring3(c, pace, off)?)?;
            self.hl.StartAnimation(&HSTRING::from("Size"), &spring2(c, pace, size)?)?;
        } else {
            self.hl.SetOffset(off)?;
            self.hl.SetSize(size)?;
            if self.hl_sprung {
                self.hl_sprung = false;
                self.hl.StartAnimation(&HSTRING::from("Offset"), &at_once3(c, off)?)?;
                self.hl.StartAnimation(&HSTRING::from("Size"), &at_once2(c, size)?)?;
            }
            if !self.hl_on {
                self.hl.StartAnimation(&HSTRING::from("Opacity"), &fade(c, pace, 1.0, fade_ms)?)?;
            }
            self.hl_on = true;
        }
        Ok(())
    }

    /// Puts the whole visual `by` px from its place, `opacity` strong. For one
    /// that is moved frame by frame, in step with pictures Windows draws on it.
    pub fn put(&self, by: Vector2, opacity: f32) -> Result<()> {
        self.root.SetOffset(Vector3 { x: by.x, y: by.y, z: 0.0 })?;
        self.root.SetOpacity(opacity)
    }

    /// Where the content's (and the highlight's) corner is in the window (px).
    pub fn put_content(&self, at: Vector2) -> Result<()> {
        self.anchor.InsertVector3(&HSTRING::from("at"), Vector3 { x: at.x, y: at.y, z: 0.0 })
    }

    /// Springs the whole visual to `by` px from its place, fading to
    /// `opacity`. With `notify`, `WM_APP_ANIM_DONE` is posted when it
    /// settles.
    pub fn slide(&self, by: Vector2, opacity: f32, notify: bool) -> Result<()> {
        let c = &self.dev_compositor;
        let to = Vector3 { x: by.x, y: by.y, z: 0.0 };
        let batch = c.CreateScopedBatch(CompositionBatchTypes::Animation)?;
        self.root.StartAnimation(&HSTRING::from("Offset"), &spring3(c, self.pace, to)?)?;
        self.root.StartAnimation(&HSTRING::from("Opacity"), &fade(c, self.pace, opacity, SLIDE_FADE_MS)?)?;
        batch.End()?;
        if notify {
            let hwnd = self.hwnd;
            batch.Completed(&TypedEventHandler::new(move |_, _| {
                unsafe {
                    let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_APP_ANIM_DONE, WPARAM(0), LPARAM(0));
                }
                Ok(())
            }))?;
        }
        Ok(())
    }

    /// Springs the whole visual in from `origin` (px, from the window's
    /// corner), growing and fading in; with `open` false, shrinks it back
    /// toward `origin` and fades it out.
    pub fn pop(&self, origin: Vector2, open: bool) -> Result<()> {
        let c = &self.dev_compositor;
        self.root.SetCenterPoint(Vector3 { x: origin.x, y: origin.y, z: 0.0 })?;
        let small = Vector3 { x: POP_SCALE, y: POP_SCALE, z: 1.0 };
        if open {
            self.root.SetOpacity(0.0)?;
            self.root.SetScale(small)?;
            self.root.StartAnimation(&HSTRING::from("Scale"), &spring3(c, self.pace, Vector3 { x: 1.0, y: 1.0, z: 1.0 })?)?;
            self.root.StartAnimation(&HSTRING::from("Opacity"), &fade(c, self.pace, 1.0, POP_IN_MS)?)
        } else {
            self.root.StartAnimation(&HSTRING::from("Scale"), &spring3(c, self.pace, small)?)?;
            self.root.StartAnimation(&HSTRING::from("Opacity"), &fade(c, self.pace, 0.0, POP_OUT_MS)?)
        }
    }

    /// Smooth rise-and-scale entrance / glide-down exit for the Start menu.
    pub fn pop_start(&self, origin: Vector2, slide_y: f32, open: bool) -> Result<()> {
        let c = &self.dev_compositor;
        self.root.SetCenterPoint(Vector3 { x: origin.x, y: origin.y, z: 0.0 })?;
        let small = Vector3 { x: 0.94, y: 0.94, z: 1.0 };
        let shifted = Vector3 { x: 0.0, y: slide_y, z: 0.0 };
        let normal = Vector3 { x: 1.0, y: 1.0, z: 1.0 };
        let zero = Vector3 { x: 0.0, y: 0.0, z: 0.0 };

        if open {
            self.root.SetOpacity(0.0)?;
            self.root.SetScale(small)?;
            self.root.SetOffset(shifted)?;
            self.root.StartAnimation(&HSTRING::from("Scale"), &spring3(c, self.pace, normal)?)?;
            self.root.StartAnimation(&HSTRING::from("Offset"), &spring3(c, self.pace, zero)?)?;
            self.root.StartAnimation(&HSTRING::from("Opacity"), &fade(c, self.pace, 1.0, 180)?)
        } else {
            let scaled_ms = start_exit_ms(self.pace);
            let dur = TimeSpan { duration: scaled_ms * 10_000 };
            let ease = if scaled_ms <= 1 { None } else { Some(ease_even(c)?) };

            let scale_out = c.CreateVector3KeyFrameAnimation()?;
            if let Some(e) = &ease {
                scale_out.InsertKeyFrameWithEasingFunction(1.0, small, e)?;
            } else {
                scale_out.InsertKeyFrame(1.0, small)?;
            }
            scale_out.SetDuration(dur)?;

            let off_out = c.CreateVector3KeyFrameAnimation()?;
            if let Some(e) = &ease {
                off_out.InsertKeyFrameWithEasingFunction(1.0, shifted, e)?;
            } else {
                off_out.InsertKeyFrame(1.0, shifted)?;
            }
            off_out.SetDuration(dur)?;

            self.root.StartAnimation(&HSTRING::from("Scale"), &scale_out)?;
            self.root.StartAnimation(&HSTRING::from("Offset"), &off_out)?;
            let gone = c.CreateScalarKeyFrameAnimation()?;
            if let Some(e) = &ease {
                gone.InsertKeyFrameWithEasingFunction(1.0, 0.0, e)?;
            } else {
                gone.InsertKeyFrame(1.0, 0.0)?;
            }
            gone.SetDuration(dur)?;
            self.root.StartAnimation(&HSTRING::from("Opacity"), &gone)
        }
    }

    /// Sets the content layer's opacity at once (stops any running fade).
    pub fn set_content_opacity(&self, v: f32) -> Result<()> {
        self.content_group.StopAnimation(&HSTRING::from("Opacity"))?;
        self.content_group.SetOpacity(v)
    }

    /// Fades the content layer to `to` over `duration_ms`, after `delay_ms`,
    /// scaled by `self.pace` with smooth cubic-bezier easing.
    pub fn fade_content(&self, to: f32, duration_ms: i64, delay_ms: i64) -> Result<()> {
        let c = &self.dev_compositor;
        let a = c.CreateScalarKeyFrameAnimation()?;
        let dur = ((duration_ms as f32 * self.pace) as i64).max(1);
        let delay = ((delay_ms as f32 * self.pace) as i64).max(0);
        if dur <= 1 {
            a.InsertKeyFrame(1.0, to)?;
        } else {
            let ease = if to > 0.5 { ease_enter(c)? } else { ease_exit(c)? };
            a.InsertKeyFrameWithEasingFunction(1.0, to, &ease)?;
        }
        a.SetDuration(TimeSpan { duration: dur * 10_000 })?;
        if delay > 0 {
            a.SetDelayTime(TimeSpan { duration: delay * 10_000 })?;
        }
        self.content_group.StartAnimation(&HSTRING::from("Opacity"), &a)
    }

    /// Shows or hides the dedicated GPU panel layer and sets its clip rect
    /// (physical px, island-relative) so tab transitions never overlap the tab bar.
    pub fn set_panel_layer(&mut self, clip_px: Option<crate::layout::RectF>) -> Result<()> {
        match clip_px {
            Some(r) => {
                self.panel_clip_geo.SetOffset(Vector2 { x: r.x, y: r.y })?;
                self.panel_clip_geo.SetSize(Vector2 { x: r.w, y: r.h })?;
                if !self.panel_visible {
                    self.panel_clip.SetIsVisible(true)?;
                    self.panel_visible = true;
                }
            }
            None => {
                if self.panel_visible {
                    self.panel_clip.SetIsVisible(false)?;
                    self.panel_visible = false;
                }
            }
        }
        Ok(())
    }

    /// Puts the page that shows aside, still visible, and gives the next one
    /// the other surface to draw on. `animate_panel_enter` then moves both.
    pub fn turn_panel(&mut self, dev: &RenderDevice) -> Result<()> {
        if self.panel_surface.is_none() {
            return Ok(());
        }
        if self.panel_back_surface.is_none() {
            let sz = self.panel.Size()?;
            let s = dev.create_surface(sz.x, sz.y)?;
            self.panel_back.SetBrush(&panel_brush(&self.dev_compositor, &s)?)?;
            self.panel_back.SetSize(sz)?;
            self.panel_back_surface = Some(s);
        }
        std::mem::swap(&mut self.panel, &mut self.panel_back);
        std::mem::swap(&mut self.panel_surface, &mut self.panel_back_surface);
        // Its title leaves with it.
        if let Some(old) = std::mem::replace(&mut self.ticker_back, self.ticker.take()) {
            old.remove();
        }
        Ok(())
    }

    /// Has a title slide by on the tab's page, or else on the closed island's
    /// content; `None` takes it away. The same one again goes on undisturbed.
    pub fn set_ticker(&mut self, dev: &RenderDevice, dwrite: &TextCache, want: Option<Ticker>, on_page: bool, scale: f32) -> Result<()> {
        if want.as_ref() == self.ticker.as_ref().map(|s| &s.of)
            && self.ticker.as_ref().is_none_or(|s| s.on_page == on_page && s.scale == scale)
        {
            return Ok(());
        }
        if let Some(old) = self.ticker.take() {
            old.remove();
        }
        if let Some(t) = want {
            let parent = if on_page { &self.panel } else { &self.content };
            self.ticker = Some(Slider::new(dev, dwrite, parent, t, on_page, scale)?);
        }
        Ok(())
    }

    /// Snaps the panel visual back to resting `(0, 0)` offset and full opacity.
    pub fn reset_panel_motion(&self) -> Result<()> {
        let c = &self.dev_compositor;
        self.panel_back.StopAnimation(&HSTRING::from("Opacity"))?;
        self.panel_back.SetOpacity(0.0)?;
        self.panel_back.StartAnimation(&HSTRING::from("Opacity"), &fade(c, 1.0, 0.0, 1)?)?;
        let zero = Vector3::default();
        self.panel.StopAnimation(&HSTRING::from("Offset"))?;
        self.panel.SetOffset(zero)?;
        self.panel.StartAnimation(&HSTRING::from("Offset"), &at_once3(c, zero)?)?;
        self.panel.StopAnimation(&HSTRING::from("Opacity"))?;
        self.panel.SetOpacity(1.0)?;
        self.panel.StartAnimation(&HSTRING::from("Opacity"), &fade(c, 1.0, 1.0, 1)?)
    }

    /// The change of tabs: the old page (`turn_panel`) goes on the way the tabs
    /// went and is gone soon, the new one follows it in and lands softly. They
    /// overlap for a moment, so the island is never empty, but the new page's
    /// text only shows once the old one's is nearly gone. Another change in the
    /// middle takes the page that was coming in from where it is.
    pub fn animate_panel_enter(&self, dir: f32, scale: f32, animate: bool) -> Result<()> {
        if !animate || dir == 0.0 || self.panel_surface.is_none() {
            return self.reset_panel_motion();
        }
        let c = &self.dev_compositor;
        let ms = |ms: f32| TimeSpan { duration: ((ms * self.pace) as i64).max(1) * 10_000 };
        let ease = ease_enter(c)?;
        let dx = dir * PAGE_IN_DIP * scale;

        // No first key frame: it leaves from where it is.
        let away = c.CreateVector3KeyFrameAnimation()?;
        away.InsertKeyFrameWithEasingFunction(1.0, Vector3 { x: -dir * PAGE_OUT_DIP * scale, y: 0.0, z: 0.0 }, &ease)?;
        away.SetDuration(ms(PAGE_MS))?;
        let gone = c.CreateScalarKeyFrameAnimation()?;
        gone.InsertKeyFrameWithEasingFunction(1.0, 0.0, &ease_page(c)?)?;
        gone.SetDuration(ms(PAGE_OUT_MS))?;
        self.panel_back.StartAnimation(&HSTRING::from("Offset"), &away)?;
        self.panel_back.StartAnimation(&HSTRING::from("Opacity"), &gone)?;

        let off = c.CreateVector3KeyFrameAnimation()?;
        off.InsertKeyFrame(0.0, Vector3 { x: dx, y: 0.0, z: 0.0 })?;
        off.InsertKeyFrameWithEasingFunction(1.0, Vector3::default(), &ease)?;
        off.SetDuration(ms(PAGE_MS))?;

        let op = c.CreateScalarKeyFrameAnimation()?;
        op.InsertKeyFrame(0.0, 0.0)?;
        // A wait inside the animation: with a delay the page would show first.
        op.InsertKeyFrame(PAGE_WAIT_MS / PAGE_IN_MS, 0.0)?;
        // Quick at first, so the island isn't dim while the two pass.
        let come = c.CreateCubicBezierEasingFunction(Vector2 { x: 0.25, y: 0.1 }, Vector2 { x: 0.25, y: 1.0 })?;
        op.InsertKeyFrameWithEasingFunction(1.0, 1.0, &come)?;
        op.SetDuration(ms(PAGE_IN_MS))?;

        self.panel.SetOffset(Vector3::default())?;
        self.panel.SetOpacity(1.0)?;
        self.panel.StartAnimation(&HSTRING::from("Offset"), &off)?;
        self.panel.StartAnimation(&HSTRING::from("Opacity"), &op)
    }

    /// Snaps the content motion container back to resting `(0, 0)` offset.
    pub fn reset_content_motion(&self) -> Result<()> {
        let c = &self.dev_compositor;
        let zero = Vector3::default();
        self.content_motion.StopAnimation(&HSTRING::from("Offset"))?;
        self.content_motion.SetOffset(zero)?;
        self.content_motion.StartAnimation(&HSTRING::from("Offset"), &at_once3(c, zero)?)
    }

    /// Runs a subtle GPU vertical settle (`dy_dip * scale -> 0`) on the content
    /// layer when expanding or presenting a popup, keeping `content_group`'s
    /// anchor pin expression untouched.
    pub fn animate_content_enter(&self, dy_dip: f32, scale: f32, animate: bool) -> Result<()> {
        if !animate || dy_dip.abs() < 0.01 {
            return self.reset_content_motion();
        }
        let c = &self.dev_compositor;
        let ease = ease_enter(c)?;
        let off = c.CreateVector3KeyFrameAnimation()?;
        off.InsertKeyFrame(0.0, Vector3 { x: 0.0, y: dy_dip * scale, z: 0.0 })?;
        off.InsertKeyFrameWithEasingFunction(1.0, Vector3::default(), &ease)?;
        off.SetDuration(TimeSpan { duration: ((165.0 * self.shape_pace()) as i64).max(1) * 10_000 })?;
        self.content_motion.SetOffset(Vector3::default())?;
        self.content_motion.StartAnimation(&HSTRING::from("Offset"), &off)
    }

    /// Lets the content drift away by `dy_dip` as it fades out;
    /// `reset_content_motion` puts it back.
    pub fn animate_content_leave(&self, dy_dip: f32, scale: f32, ms: i64) -> Result<()> {
        let c = &self.dev_compositor;
        let off = c.CreateVector3KeyFrameAnimation()?;
        off.InsertKeyFrameWithEasingFunction(1.0, Vector3 { x: 0.0, y: dy_dip * scale, z: 0.0 }, &ease_exit(c)?)?;
        off.SetDuration(TimeSpan { duration: ((ms as f32 * self.pace) as i64).max(1) * 10_000 })?;
        self.content_motion.StartAnimation(&HSTRING::from("Offset"), &off)
    }

    /// Whether the bars follow a voice; call before `set_bars_fading`.
    pub fn bars_follow_voice(&mut self, on: bool) {
        if self.bars_follow != on {
            self.bars_follow = on;
            // Put up again, moving the other way.
            self.bars_on = false;
        }
    }

    /// How high the bars stand (0 to 1), reached within `ms`.
    pub fn set_voice(&self, heights: [f32; 4], ms: i64) -> Result<()> {
        if !self.bars_follow || !self.bars_on {
            return Ok(());
        }
        for ((b, _), h) in self.bar_sprites.iter().zip(heights) {
            let a = self.dev_compositor.CreateScalarKeyFrameAnimation()?;
            a.InsertKeyFrame(1.0, h)?;
            a.SetDuration(TimeSpan { duration: ms * 10_000 })?;
            b.StartAnimation(&HSTRING::from("Scale.Y"), &a)?;
        }
        Ok(())
    }

    /// Shows animated equaliser bars at `(x, y)` (physical px, island-relative),
    /// `h` tall, in `color`; `None` hides and stops them.
    pub fn set_bars(&mut self, place: Option<(f32, f32, f32, f32, Rgba)>) -> Result<()> {
        self.set_bars_fading(place, false)
    }

    /// Like `set_bars`, fading smoothly in/out when `animate` is true and
    /// snapping cleanly when Windows animations are disabled or hiding abruptly.
    pub fn set_bars_fading(&mut self, place: Option<(f32, f32, f32, f32, Rgba)>, animate: bool) -> Result<()> {
        const DURATIONS_MS: [i64; 4] = [820, 640, 960, 720];
        let c = &self.dev_compositor;
        let Some((x, y, h, scale, col)) = place else {
            if self.bars_on || self.bars_visible {
                for (b, _) in &self.bar_sprites {
                    b.StopAnimation(&HSTRING::from("Scale.Y"))?;
                }
                self.bars_on = false;
                if animate && self.bars_visible {
                    self.bars.StartAnimation(&HSTRING::from("Opacity"), &fade(c, self.pace, 0.0, 65)?)?;
                } else {
                    self.bars.StopAnimation(&HSTRING::from("Opacity"))?;
                    self.bars.SetOpacity(0.0)?;
                    self.bars.SetIsVisible(false)?;
                    self.bars_visible = false;
                }
            }
            return Ok(());
        };
        while self.bar_sprites.len() < DURATIONS_MS.len() {
            let b = c.CreateSpriteVisual()?;
            let geo = c.CreateRoundedRectangleGeometry()?;
            b.SetClip(&c.CreateGeometricClipWithGeometry(&geo)?)?;
            self.bars.Children()?.InsertAtTop(&b)?;
            self.bar_sprites.push((b, geo));
        }
        let (w, gap) = (3.0 * scale, 2.5 * scale);
        let r = Vector2 { x: w / 2.0, y: w / 2.0 };
        self.bars.SetOffset(Vector3 { x, y, z: 0.0 })?;
        for (i, (b, geo)) in self.bar_sprites.iter().enumerate() {
            b.SetBrush(&c.CreateColorBrushWithColor(color(col))?)?;
            b.SetSize(Vector2 { x: w, y: h })?;
            geo.SetSize(Vector2 { x: w, y: h })?;
            geo.SetCornerRadius(r)?;
            b.SetOffset(Vector3 { x: i as f32 * (w + gap), y: 0.0, z: 0.0 })?;
            b.SetCenterPoint(Vector3 { x: w / 2.0, y: h / 2.0, z: 0.0 })?;
            if !self.bars_on && self.bars_follow {
                let a = c.CreateScalarKeyFrameAnimation()?;
                a.InsertKeyFrame(1.0, 0.22)?;
                a.SetDuration(TimeSpan { duration: 200 * 10_000 })?;
                b.StartAnimation(&HSTRING::from("Scale.Y"), &a)?;
            } else if !self.bars_on {
                let a = c.CreateScalarKeyFrameAnimation()?;
                a.InsertKeyFrame(0.0, 0.3)?;
                a.InsertKeyFrame(0.5, 1.0)?;
                a.InsertKeyFrame(1.0, 0.3)?;
                a.SetDuration(TimeSpan { duration: DURATIONS_MS[i] * 10_000 })?;
                a.SetIterationBehavior(AnimationIterationBehavior::Forever)?;
                b.StartAnimation(&HSTRING::from("Scale.Y"), &a)?;
            }
        }
        if !self.bars_on {
            if !self.bars_visible {
                self.bars.SetOpacity(0.0)?;
                self.bars.SetIsVisible(true)?;
                self.bars_visible = true;
            }
            let ms = if animate { 140 } else { 1 };
            self.bars.StartAnimation(&HSTRING::from("Opacity"), &fade(c, self.pace, 1.0, ms)?)?;
        } else {
            self.bars.SetIsVisible(true)?;
            self.bars_visible = true;
        }
        self.bars_on = true;
        Ok(())
    }

    /// Resizes the content drawing surface (physical pixels) and the visual showing it.
    pub fn resize_content(&mut self, dev: &RenderDevice, w: f32, h: f32) -> Result<()> {
        let sz = Vector2 { x: w, y: h };
        self.surface = dev.create_surface(w, h)?;
        let brush = self.dev_compositor.CreateSurfaceBrushWithSurface(&self.surface)?;
        brush.SetStretch(CompositionStretch::None)?;
        brush.SetHorizontalAlignmentRatio(0.0)?;
        brush.SetVerticalAlignmentRatio(0.0)?;
        self.content.SetBrush(&brush)?;
        self.content.SetSize(sz)?;
        self.content_motion.SetSize(sz)?;
        self.content_group.SetSize(sz)?;
        if self.glass_shell {
            let ps = dev.create_surface(w, h)?;
            self.panel.SetBrush(&panel_brush(&self.dev_compositor, &ps)?)?;
            // The other page's surface has the old size.
            self.panel_back.SetBrush(None)?;
            self.panel_back_surface = None;
            self.panel.SetSize(sz)?;
            self.panel_clip.SetSize(sz)?;
            self.panel_surface = Some(ps);
        }
        Ok(())
    }

    pub fn content_surface(&self) -> &CompositionDrawingSurface {
        &self.surface
    }

    pub fn panel_surface(&self) -> Option<&CompositionDrawingSurface> {
        self.panel_surface.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{RectF, RectI};
    use std::time::{Duration, Instant};
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::w;

    const W: i32 = 420;
    const H: i32 = 60;

    /// Lets the compositor work for `ms`.
    fn wait(ms: u64) {
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end {
            unsafe {
                let mut m = MSG::default();
                while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&m);
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// The box around everything red in the window.
    fn red(at: RectI) -> Option<(i32, i32, i32, i32)> {
        let shot = crate::tools::capture::grab(at).unwrap();
        let mut b: Option<(i32, i32, i32, i32)> = None;
        for (k, p) in shot.px.chunks_exact(4).enumerate() {
            if p[2] > 200 && p[1] < 60 && p[0] < 60 {
                let (x, y) = (k as i32 % W, k as i32 / W);
                b = Some(b.map_or((x, y, x + 1, y + 1), |b| (b.0.min(x), b.1.min(y), b.2.max(x + 1), b.3.max(y + 1))));
            }
        }
        b
    }

    /// A small black window with nothing in it, in the corner of the screen.
    struct Stage {
        dev: RenderDevice,
        hwnd: HWND,
        at: RectI,
        _queue: windows::System::DispatcherQueueController,
    }

    impl Stage {
        fn new() -> (Stage, IslandVisual) {
            let _queue = crate::ui_thread().unwrap();
            let dev = RenderDevice::new().unwrap();
            let at = RectI { left: 40, top: 200, right: 40 + W, bottom: 200 + H };
            let ex = WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_NOREDIRECTIONBITMAP;
            let hwnd =
                unsafe { CreateWindowExW(ex, w!("Static"), w!("Skerrin test"), WS_POPUP, at.left, at.top, W, H, None, None, None, None).unwrap() };
            let mut v = IslandVisual::new(&dev, hwnd).unwrap();
            v.resize_content(&dev, W as f32, H as f32).unwrap();
            unsafe {
                SetWindowPos(hwnd, Some(HWND_TOPMOST), at.left, at.top, W, H, SWP_SHOWWINDOW | SWP_NOACTIVATE).unwrap();
            }
            (Stage { dev, hwnd, at, _queue }, v)
        }
    }

    impl Drop for Stage {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }

    fn solid(c: Rgba) -> Theme {
        Theme { backdrop: Backdrop::Solid, tint: c, ..Theme::default() }
    }

    const RED: Rgba = Rgba(255, 0, 0, 255);

    /// A small piece of clear glass, made as the island's window or the dock's.
    fn pane(dev: &RenderDevice, x: i32, layered: bool) -> (HWND, IslandVisual) {
        let ex = WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP | if layered { WS_EX_LAYERED } else { Default::default() };
        unsafe {
            let hwnd = CreateWindowExW(ex, w!("Static"), w!("Skerrin test"), WS_POPUP, x, 205, 40, 40, None, None, None, None).unwrap();
            if layered {
                SetLayeredWindowAttributes(hwnd, windows::Win32::Foundation::COLORREF(0), 255, LWA_ALPHA).unwrap();
            }
            let on = windows::core::BOOL(1);
            windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(hwnd, windows::Win32::Graphics::Dwm::DWMWA_USE_HOSTBACKDROPBRUSH, (&on as *const windows::core::BOOL).cast(), 4).ok().unwrap();
            let mut v = IslandVisual::new(dev, hwnd).unwrap();
            v.set_theme(&Theme { backdrop: Backdrop::Glass, tint: Rgba(0, 0, 0, 0), ..Theme::default() }).unwrap();
            v.set_shape(Vector2 { x: 40.0, y: 40.0 }, Vector2 { x: 0.0, y: 0.0 }, 0.0, None, 0.0, false).unwrap();
            SetWindowPos(hwnd, Some(HWND_TOPMOST), x, 205, 40, 40, SWP_SHOWWINDOW | SWP_NOACTIVATE).unwrap();
            (hwnd, v)
        }
    }

    /// For a task at sign-in: which windows get the glass, by when they were
    /// made (0: black), and what gives it to those without. Writes `glass.txt`
    /// next to itself. Only a sign-in within seconds of Windows' start shows it.
    #[test]
    #[ignore = "for a real sign-in; shows small windows for a while"]
    fn live_glass_by_the_moment_it_was_made() {
        use std::fmt::Write;
        use windows::Win32::System::StationsAndDesktops::{CloseDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS, OpenInputDesktop};
        let from = Instant::now();
        let file = std::env::current_exe().unwrap().with_file_name("glass.txt");
        let mut log = format!("started {}\n", chrono::Local::now().format("%H:%M:%S%.3f"));
        let _queue = crate::ui_thread().unwrap();
        let dev = RenderDevice::new().unwrap();
        writeln!(log, "device at {} ms, Windows up for {} ms", from.elapsed().as_millis(), unsafe { windows::Win32::System::SystemInformation::GetTickCount64() }).unwrap();
        let state = || unsafe {
            let ours = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS).map(|d| CloseDesktop(d)).is_ok();
            let bar = crate::taskbar::explorer::explorer_main_tray().is_some();
            (!GetShellWindow().is_invalid(), bar, ours, crate::render::transparency_enabled())
        };
        let (mut last, mut panes) = (None, Vec::new());
        let mut seen_at = None;
        let mut next = Duration::ZERO;
        while from.elapsed() < Duration::from_secs(40) && seen_at.is_none_or(|t: Instant| t.elapsed() < Duration::from_secs(4)) {
            let now = state();
            if last != Some(now) {
                writeln!(log, "{} ms: (desktop, taskbar, sign-in screen gone, transparency) {now:?}", from.elapsed().as_millis()).unwrap();
                last = Some(now);
            }
            if now.2 && seen_at.is_none() {
                seen_at = Some(Instant::now());
            }
            if from.elapsed() >= next && panes.len() < 34 {
                next = from.elapsed() + Duration::from_millis(if panes.len() < 16 { 80 } else { 250 });
                let k = panes.len() as i32;
                let (h, v) = pane(&dev, 100 + k * 45, k % 2 == 1);
                panes.push((from.elapsed().as_millis(), h, v));
            }
            wait(10);
        }
        // Something white beneath them all.
        let back = unsafe { CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP, w!("Static"), w!("Skerrin test"), WS_POPUP, 90, 195, 1560, 60, None, None, None, None).unwrap() };
        let mut white = IslandVisual::new(&dev, back).unwrap();
        white.set_theme(&solid(Rgba(255, 255, 255, 255))).unwrap();
        white.set_shape(Vector2 { x: 1560.0, y: 60.0 }, Vector2 { x: 0.0, y: 0.0 }, 0.0, None, 0.0, false).unwrap();
        unsafe {
            SetWindowPos(back, Some(HWND_TOPMOST), 90, 195, 1560, 60, SWP_SHOWWINDOW | SWP_NOACTIVATE).unwrap();
            for (_, h, _) in &panes {
                SetWindowPos(*h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE).unwrap();
            }
        }
        let lit = |k: usize| {
            wait(300);
            let x = 100 + k as i32 * 45 + 20;
            crate::tools::capture::grab(RectI { left: x, top: 225, right: x + 1, bottom: 226 }).unwrap().px[0]
        };
        wait(700);
        let mut black = Vec::new();
        for k in 0..panes.len() {
            let c = lit(k);
            writeln!(log, "made at {} ms, {}: {c}", panes[k].0, if k % 2 == 1 { "layered" } else { "plain" }).unwrap();
            if c < 8 {
                black.push(k);
            }
        }
        let clear = Theme { backdrop: Backdrop::Glass, tint: Rgba(0, 0, 0, 0), ..Theme::default() };
        let full = Vector2 { x: 40.0, y: 40.0 };
        // Each cure in turn on the same window, until one works.
        for k in black.into_iter().take(5) {
            for cure in ["new glass visual", "new target", "new window"] {
                let h = panes[k].1;
                match cure {
                    "new glass visual" => {
                        let g = dev.compositor.CreateSpriteVisual().unwrap();
                        g.SetSize(full).unwrap();
                        g.SetBrush(&dev.compositor.CreateHostBackdropBrush().unwrap()).unwrap();
                        panes[k].2.root.Children().unwrap().InsertAtTop(&g).unwrap();
                    }
                    "new target" => {
                        drop(std::mem::replace(&mut panes[k].2, IslandVisual::beneath(&dev, h).unwrap()));
                        panes[k].2 = IslandVisual::new(&dev, h).unwrap();
                        panes[k].2.set_theme(&clear).unwrap();
                        panes[k].2.set_shape(full, Vector2 { x: 0.0, y: 0.0 }, 0.0, None, 0.0, false).unwrap();
                    }
                    _ => {
                        unsafe {
                            let _ = DestroyWindow(h);
                        }
                        (panes[k].1, panes[k].2) = pane(&dev, 100 + k as i32 * 45, k % 2 == 1);
                    }
                }
                let c = lit(k);
                writeln!(log, "black one of {} ms, {cure}: {c}", panes[k].0).unwrap();
                if c >= 8 {
                    break;
                }
            }
        }
        writeln!(log, "done").unwrap();
        std::fs::write(file, log).unwrap();
    }

    #[test]
    #[ignore = "shows a window and reads its pixels"]
    fn live_highlight_is_where_it_was_put() {
        let (stage, mut v) = Stage::new();
        v.set_theme(&solid(Rgba(0, 0, 0, 255))).unwrap();
        v.set_shape(Vector2 { x: W as f32, y: H as f32 }, Vector2 { x: 0.0, y: 0.0 }, 0.0, None, 0.0, false).unwrap();
        let mut show = |r: Option<(f32, f32, f32)>, ms: u64| {
            v.set_highlight(r.map(|(x, y, side)| RectF { x, y, w: side, h: side }), 8.0, RED).unwrap();
            wait(ms);
        };
        let mut wrong = Vec::new();
        // On one button, on to the next, off it for a moment, on a third.
        for (rest, gap) in [(0, 0), (0, 30), (0, 125), (130, 0), (130, 30), (130, 125), (400, 0), (400, 125)] {
            show(Some((20.0, 4.0, 48.0)), 300);
            show(Some((100.0, 4.0, 48.0)), rest);
            show(None, gap);
            show(Some((170.0, 12.0, 34.0)), 450);
            let seen = red(stage.at);
            if seen != Some((170, 12, 204, 46)) {
                wrong.push((rest, gap, seen));
            }
            show(None, 150);
        }
        assert!(wrong.is_empty(), "(rested, gap, seen): {wrong:?}");
    }

    /// The pointer going along the dock a hundred times at each speed. Takes
    /// six minutes.
    #[test]
    #[ignore = "shows a window and reads its pixels"]
    fn live_highlight_follows_the_pointer_at_every_speed() {
        let (stage, mut v) = Stage::new();
        v.set_theme(&solid(Rgba(0, 0, 0, 255))).unwrap();
        v.set_shape(Vector2 { x: W as f32, y: H as f32 }, Vector2 { x: 0.0, y: 0.0 }, 0.0, None, 0.0, false).unwrap();
        // Xorshift: the same moves every time.
        let mut seed = 0x2545_F491u32;
        let mut pick = |n: u32| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed % n
        };
        let mut wrong = Vec::new();
        // How long it stays on a button, or between two (ms).
        let speeds = [("fast", 0, 60, 12), ("medium", 60, 190, 6), ("slow", 250, 650, 3)];
        for (speed, least, more, steps) in speeds.iter().flat_map(|s| std::iter::repeat_n(*s, 100)) {
            let mut last = None;
            for _ in 0..2 + pick(steps) {
                last = (pick(4) > 0).then(|| {
                    let (k, side) = (pick(8) as i32, if pick(2) == 0 { 34 } else { 48 });
                    (10 + k * 50, (H - side) / 2, side)
                });
                v.set_highlight(last.map(|(x, y, s)| RectF { x: x as f32, y: y as f32, w: s as f32, h: s as f32 }), 8.0, RED).unwrap();
                wait(u64::from(least + pick(more)));
            }
            wait(500);
            let seen = red(stage.at);
            if seen != last.map(|(x, y, s)| (x, y, x + s, y + s)) {
                wrong.push((speed, last, seen));
            }
        }
        assert!(wrong.is_empty(), "(speed, wanted, seen): {wrong:?}");
    }

    /// Put somewhere, then sprung on from there at once (the island opening
    /// from its slim line): it never starts from anywhere else.
    #[test]
    #[ignore = "shows a window and reads its pixels"]
    fn live_a_spring_starts_where_the_shape_was_put() {
        let (stage, mut v) = Stage::new();
        v.set_theme(&solid(RED)).unwrap();
        let mut wrong = Vec::new();
        for settled in [true, false] {
            v.set_shape(Vector2 { x: 60.0, y: 20.0 }, Vector2 { x: 300.0, y: 30.0 }, 0.0, None, 0.0, false).unwrap();
            wait(if settled { 300 } else { 0 });
            v.set_shape(Vector2 { x: 80.0, y: 10.0 }, Vector2 { x: 200.0, y: 40.0 }, 0.0, None, 0.0, false).unwrap();
            v.set_shape(Vector2 { x: 200.0, y: 50.0 }, Vector2 { x: 100.0, y: 5.0 }, 0.0, None, 0.0, true).unwrap();
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(400) {
                // It goes from 200 to 100, overshooting a little. Until the next
                // frame (60 Hz) the screen may still show what was there.
                let before = settled && start.elapsed() < Duration::from_millis(17);
                if let Some(seen) = red(stage.at).filter(|s| (s.0 < 85 || s.0 > 201) && !(before && s.0 == 300)) {
                    wrong.push((settled, start.elapsed().as_millis(), seen));
                }
                wait(4);
            }
            wait(600);
        }
        assert!(wrong.is_empty(), "(settled, ms, seen): {wrong:?}");
    }

    #[test]
    #[ignore = "shows a window and reads its pixels"]
    fn live_shape_is_where_it_was_put() {
        let (stage, mut v) = Stage::new();
        v.set_theme(&solid(RED)).unwrap();
        let mut shape = |x: f32, y: f32, w: f32, h: f32, animate: bool, ms: u64| {
            v.set_shape(Vector2 { x: w, y: h }, Vector2 { x, y }, 0.0, None, 0.0, animate).unwrap();
            wait(ms);
        };
        let mut wrong = Vec::new();
        for gap in [0, 30, 125, 300, 600] {
            shape(20.0, 4.0, 100.0, 40.0, false, 100);
            shape(120.0, 4.0, 140.0, 40.0, true, gap);
            shape(200.0, 14.0, 90.0, 36.0, false, 450);
            let seen = red(stage.at);
            if seen != Some((200, 14, 290, 50)) {
                wrong.push((gap, seen));
            }
            // To the very place a spring is heading for.
            shape(60.0, 8.0, 120.0, 30.0, true, gap);
            shape(60.0, 8.0, 120.0, 30.0, false, 450);
            let seen = red(stage.at);
            if seen != Some((60, 8, 180, 38)) {
                wrong.push((gap, seen));
            }
        }
        assert!(wrong.is_empty(), "(gap, seen): {wrong:?}");
    }

    /// Pages change as tabs do: a green square for one, a red one for the next.
    #[test]
    #[ignore = "shows a window and reads its pixels"]
    fn live_a_page_leaves_while_the_next_comes_and_only_that_one_stays() {
        let (stage, mut v) = Stage::new();
        v.set_theme(&solid(Rgba(0, 0, 0, 255))).unwrap();
        v.enable_glass_shell();
        v.resize_content(&stage.dev, W as f32, H as f32).unwrap();
        v.set_content_opacity(1.0).unwrap();
        v.set_shape(Vector2 { x: W as f32, y: H as f32 }, Vector2 { x: 0.0, y: 0.0 }, 0.0, None, 0.0, false).unwrap();
        v.set_panel_layer(Some(RectF { x: 0.0, y: 0.0, w: W as f32, h: H as f32 })).unwrap();
        v.reset_panel_motion().unwrap();
        let (text, theme) = (crate::ui::painter::TextCache::default(), solid(RED));
        let draw = |v: &IslandVisual, x: f32, c: Rgba| {
            crate::ui::painter::draw_on(v.panel_surface().unwrap(), &stage.dev.dwrite, &text, &theme, 1.0, |p| {
                p.round_rect(RectF { x, y: 10.0, w: 40.0, h: 40.0 }, 0.0, c);
            })
            .unwrap();
        };
        // The brightest green and red anywhere.
        let seen = || {
            let shot = crate::tools::capture::grab(stage.at).unwrap();
            shot.px.chunks_exact(4).fold((0, 0), |(g, r), p| (g.max(p[1]), r.max(p[2])))
        };
        let green = Rgba(0, 255, 0, 255);
        draw(&v, 60.0, green);
        wait(400);
        assert_eq!(seen(), (255, 0), "the first page is there");

        v.turn_panel(&stage.dev).unwrap();
        draw(&v, 200.0, RED);
        v.animate_panel_enter(1.0, 1.0, true).unwrap();
        let start = Instant::now();
        let mut frames = Vec::new();
        while start.elapsed() < Duration::from_millis(450) {
            wait(4);
            frames.push((start.elapsed().as_millis(), seen()));
        }
        println!("ms, (old, new): {frames:?}");
        assert!(frames.iter().any(|(_, (g, _))| (20..235).contains(g)), "the old page fades, it isn't cut off");
        assert!(frames.iter().any(|(_, (_, r))| (20..235).contains(r)), "the new one comes in softly");
        assert!(frames.iter().all(|(_, (g, r))| *g.max(r) > 60), "never an empty island");
        assert_eq!((seen(), red(stage.at)), ((0, 255), Some((200, 10, 240, 50))));

        // Through the tabs faster than they move, both ways, ending on red.
        for gap in [0, 15, 60, 130] {
            for (i, dir) in [1.0, 1.0, -1.0, 1.0].into_iter().enumerate() {
                v.turn_panel(&stage.dev).unwrap();
                let (x, c) = if i == 3 { (200.0, RED) } else { (60.0, green) };
                draw(&v, x, c);
                v.animate_panel_enter(dir, 1.0, true).unwrap();
                wait(gap);
            }
            wait(500);
            assert_eq!((seen(), red(stage.at)), ((0, 255), Some((200, 10, 240, 50))), "after {gap} ms apart");
        }
        // Closed in the middle of a change: the page is in its place at once.
        v.turn_panel(&stage.dev).unwrap();
        draw(&v, 200.0, RED);
        v.animate_panel_enter(-1.0, 1.0, true).unwrap();
        wait(40);
        v.reset_panel_motion().unwrap();
        wait(60);
        assert_eq!((seen(), red(stage.at)), ((0, 255), Some((200, 10, 240, 50))));
    }

    /// The running app's island, opened by putting the pointer on it for a
    /// moment (it goes back after): it grows where it is, never first moving
    /// aside. Prints edges only.
    #[test]
    #[ignore = "shows a small window"]
    fn live_a_long_title_slides_evenly_and_fades_at_its_ends() {
        let (stage, mut v) = Stage::new();
        let dev = stage.dev.clone();
        v.set_theme(&solid(Rgba(0, 0, 0, 255))).unwrap();
        v.set_shape(Vector2 { x: W as f32, y: H as f32 }, Vector2::default(), 0.0, None, 0.0, false).unwrap();
        v.set_content_opacity(1.0).unwrap();
        let text = TextCache::default();
        // Bars instead of letters: their edges can be measured.
        let t = Ticker {
            text: "\u{2588}    ".repeat(40),
            style: crate::ui::painter::TextStyle { size: 14.0, color: Rgba(255, 255, 255, 255), ..Default::default() },
            rect: crate::layout::RectF { x: 20.0, y: 8.0, w: 200.0, h: 20.0 },
            text_w: 1000.0,
            rtl: false,
            way: Way::Loop,
        };
        v.set_ticker(&dev, &text, Some(t.clone()), false, 1.0).unwrap();
        wait(400);
        let row = || -> Vec<i32> {
            let g = crate::tools::capture::grab(RectI { top: stage.at.top + 17, bottom: stage.at.top + 19, ..stage.at }).unwrap();
            (0..W as usize).map(|x| i32::from(g.px[x * 4 + 2])).collect()
        };
        let still = row();
        assert!(still[..16].iter().chain(&still[224..300]).all(|p| *p < 40), "nothing beside its place: {still:?}");
        assert!(still[18..40].iter().any(|p| *p > 200), "not faded where it starts: {still:?}");
        // Where the bars are, by the phase of their repeating pattern.
        let lit = |r: &[i32]| -> f32 {
            let first = (60..180).find(|x| r[*x] < 128 && r[*x + 1] >= 128).unwrap();
            first as f32 + (128 - r[first]) as f32 / (r[first + 1] - r[first]) as f32
        };
        wait(2000);
        // The same again must not start it over.
        v.set_ticker(&dev, &text, Some(t), false, 1.0).unwrap();
        let begun = std::time::Instant::now();
        let mut seen = Vec::new();
        while begun.elapsed().as_millis() < 700 {
            seen.push((begun.elapsed().as_secs_f32(), lit(&row())));
            wait(4);
        }
        let shades: Vec<i32> = row();
        println!("{} looks: {:?}\nends {:?} .. {:?}", seen.len(), &seen[..12.min(seen.len())], &shades[18..40], &shades[200..224]);
        // Between two looks it goes left by its speed, but for a bar's wrap.
        let speeds: Vec<f32> = seen.windows(2).filter(|w| w[1].1 < w[0].1 + 0.3).map(|w| w[0].1 - w[1].1).collect();
        let all: f32 = speeds.iter().sum();
        println!("{all} px in {} s", seen.last().unwrap().0);
        assert!((18.0..36.0).contains(&all), "{all}");
        v.set_ticker(&dev, &text, None, false, 1.0).unwrap();
        wait(200);
        assert!(row().iter().all(|p| *p < 10), "gone");
        // On its way the end it left is dark: nothing stands there cut off.
        assert!(shades[17..20].iter().all(|p| *p < 60), "{:?}", &shades[17..40]);
    }

    #[test]
    #[ignore = "moves the pointer onto the running app's island"]
    fn live_the_running_island_opens_where_it_is() {
        use windows::Win32::Foundation::{POINT, RECT};
        let hwnd = unsafe { FindWindowW(crate::window::overlay::CLASS_NAME, None) }.expect("Skerrin is running");
        let mut r = RECT::default();
        unsafe { GetWindowRect(hwnd, &mut r).unwrap() };
        let at = RectI { left: r.left - 40, top: r.top, right: r.right + 40, bottom: r.top + 70 };
        // The island against the wallpaper: brighter than black.
        let edges = || {
            let shot = crate::tools::capture::grab(at).unwrap();
            let w = at.width() as usize;
            let mut cols = (0..w).filter(|x| (0..70usize).any(|y| {
                let p = &shot.px[(y * w + x) * 4..][..4];
                p[0].max(p[1]).max(p[2]) > 14
            }));
            let left = cols.next();
            (left, cols.last().or(left))
        };
        let mut was = POINT::default();
        unsafe { GetCursorPos(&mut was).unwrap() };
        let before = edges();
        let centre = ((r.left + r.right) / 2, r.top + 12);
        unsafe { SetCursorPos(centre.0, centre.1).unwrap() };
        let start = Instant::now();
        let mut seen = Vec::new();
        while start.elapsed() < Duration::from_millis(500) {
            seen.push((start.elapsed().as_millis(), edges()));
        }
        unsafe { SetCursorPos(was.x, was.y).unwrap() };
        println!("closed: {before:?}");
        let (Some(l0), Some(r0)) = before else { panic!("no island seen") };
        let mut jumped = Vec::new();
        for (ms, e) in &seen {
            if let (Some(l), Some(rt)) = e {
                if *rt + 6 < r0 || *l > l0 + 6 {
                    jumped.push((*ms, *l, *rt));
                }
            }
        }
        println!("frames: {}, last: {:?}, aside: {jumped:?}", seen.len(), seen.last());
        assert!(jumped.is_empty(), "moved aside: (ms, left, right) {jumped:?}");
    }
}
