//! Icons growing under the pointer, the nearest most.

/// How much larger the icon right under the pointer gets.
pub const GROWTH: f32 = 0.35;
/// One frame, and how much the effect comes or goes in it.
pub const FRAME_MS: u32 = 8;
const STEP: f32 = 0.08;
/// Units per second at normal pace (matches `STEP` every `FRAME_MS`).
const STEP_PER_SEC: f32 = STEP / (FRAME_MS as f32 / 1000.0);
/// Largest `dt` accepted by a single animation tick (seconds).
const MAX_DT: f32 = 0.05;
/// How much thicker the dock gets with the effect fully in (DIP), so the
/// largest icon keeps its room.
const SWELL: f32 = 10.0;

/// The effect on one dock: the pointer's place along it (DIP), and how far
/// the effect has come in (0 to 1).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Lens {
    pub at: f32,
    pub strength: f32,
    pub on: bool,
}

impl Lens {

    /// Starts and ends gently.
    fn eased(&self) -> f32 {
        self.strength * self.strength * (3.0 - 2.0 * self.strength)
    }

    /// How much thicker the dock is now (DIP).
    pub fn swell(&self) -> f32 {
        SWELL * self.eased()
    }

    /// The effect fully in, right at `centre`.
    pub fn full(centre: f32) -> Lens {
        Lens { at: centre, strength: 1.0, on: true }
    }

    /// Neither in nor coming.
    pub fn at_rest(&self) -> bool {
        !self.on && self.strength <= 0.0
    }

    /// True once `strength` has reached its target (`1.0` when `on`, `0.0` when off).
    pub fn is_settled(&self) -> bool {
        let to = if self.on { 1.0 } else { 0.0 };
        (self.strength - to).abs() <= f32::EPSILON
    }

    /// Advances by `dt` seconds; `None` when already settled.
    /// When `animate` is `false` (reduced motion), snaps directly to target.
    pub fn step_dt(self, dt: f32, pace: f32, animate: bool) -> Option<Lens> {
        if self.is_settled() {
            return None;
        }
        let to = if self.on { 1.0 } else { 0.0 };
        if !animate {
            return Some(Lens { strength: to, ..self });
        }
        let dt = dt.clamp(0.0, MAX_DT);
        let by = (STEP_PER_SEC / pace.max(0.1)) * dt;
        let strength = if self.on { (self.strength + by).min(1.0) } else { (self.strength - by).max(0.0) };
        Some(Lens { strength, ..self })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_dock_swells_with_its_icons() {
        assert_eq!(Lens::default().swell(), 0.0);
        assert_eq!(Lens::full(0.0).swell(), SWELL);
        let half = Lens { strength: 0.5, ..Lens::full(0.0) };
        assert!((half.swell() - SWELL / 2.0).abs() < 1e-4);
        assert!(Lens::default().at_rest() && !half.at_rest());
    }

    #[test]
    fn step_dt_is_frame_rate_independent_and_respects_pace_and_reduced_motion() {
        // Two 8 ms steps match one 16 ms step.
        let start = Lens { at: 10.0, strength: 0.0, on: true };
        let one = start.step_dt(0.016, 1.0, true).unwrap();
        let two = start.step_dt(0.008, 1.0, true).unwrap().step_dt(0.008, 1.0, true).unwrap();
        assert!((one.strength - two.strength).abs() < 1e-5, "{one:?} vs {two:?}");

        // Quick (0.6) advances faster than Normal (1.0), which advances faster than Calm (1.5).
        let quick = start.step_dt(0.016, 0.6, true).unwrap().strength;
        let normal = start.step_dt(0.016, 1.0, true).unwrap().strength;
        let calm = start.step_dt(0.016, 1.5, true).unwrap().strength;
        assert!(quick > normal && normal > calm, "{quick} > {normal} > {calm}");

        // Reduced motion snaps straight to target in a single step, then settles.
        let snapped = start.step_dt(0.0, 1.0, false).unwrap();
        assert_eq!(snapped.strength, 1.0);
        assert!(snapped.is_settled());
        assert!(snapped.step_dt(0.016, 1.0, false).is_none());
    }
}
