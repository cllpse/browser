//! The desktop's animation timings, so the toolbar moves like the windows
//! around it: the user's Hyprland animation leaves (set in
//! ~/Sites/omarchy-cllpse-macos, `overrides/hypr/looknfeel-decoration.lua`)
//! with Omarchy's curves (`hl.curve` in Omarchy's `looknfeel.lua`). Their
//! durations are whole frames at the display's 165 Hz.
//!
//! | here | Hyprland leaf | frames | curve |
//! |---|---|---|---|
//! | [`RESIZE`]: tabs trading widths | `windows` | 16 | easeOutQuint |
//! | [`OPEN`]: a new tab growing in | `windowsIn` | 17 | easeOutQuint |
//! | [`CLOSE`]: a closed tab shrinking away | `windowsOut` | 10 | linear |
//! | [`FADE`]: hover controls fading | `fadeSwitch` (and the plugins' fades) | 10 | default |

use std::time::Duration;

/// A cubic Bézier from (0, 0) to (1, 1) through two control points, as
/// Hyprland's curves and CSS's `cubic-bezier()`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Curve {
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
}

impl Curve {
    pub const fn new(x1: f32, y1: f32, x2: f32, y2: f32) -> Self {
        Self { x1, y1, x2, y2 }
    }

    fn bezier(a: f32, b: f32, s: f32) -> f32 {
        let r = 1. - s;
        3. * r * r * s * a + 3. * r * s * s * b + s * s * s
    }

    fn slope(a: f32, b: f32, s: f32) -> f32 {
        let r = 1. - s;
        3. * r * r * a + 6. * r * s * (b - a) + 3. * s * s * (1. - b)
    }

    /// The progress at time `t` (0 to 1).
    pub fn ease(&self, t: f32) -> f32 {
        let t = t.clamp(0., 1.);
        // The curve's parameter where its x is `t`: Newton's method, then
        // bisection where the slope is too flat for it.
        let mut s = t;
        for _ in 0..8 {
            let error = Self::bezier(self.x1, self.x2, s) - t;
            if error.abs() < 1e-5 {
                return Self::bezier(self.y1, self.y2, s);
            }
            let slope = Self::slope(self.x1, self.x2, s);
            if slope.abs() < 1e-6 {
                break;
            }
            s = (s - error / slope).clamp(0., 1.);
        }
        let (mut low, mut high) = (0., 1.);
        s = t;
        for _ in 0..30 {
            if Self::bezier(self.x1, self.x2, s) < t {
                low = s;
            } else {
                high = s;
            }
            s = (low + high) / 2.;
        }
        Self::bezier(self.y1, self.y2, s)
    }
}

/// Hyprland's built-in `default`.
pub const DEFAULT: Curve = Curve::new(0., 0.75, 0.15, 1.);
pub const EASE_OUT_QUINT: Curve = Curve::new(0.23, 1., 0.32, 1.);
pub const LINEAR: Curve = Curve::new(0., 0., 1., 1.);

/// An animation's length and curve.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Motion {
    pub duration: Duration,
    pub curve: Curve,
}

impl Motion {
    /// `frames` frames at 165 Hz.
    const fn frames(frames: u64, curve: Curve) -> Self {
        Self {
            duration: Duration::from_nanos(frames * 1_000_000_000 / 165),
            curve,
        }
    }

    /// The progress `elapsed` into the animation (0 to 1).
    pub fn at(&self, elapsed: Duration) -> f32 {
        self.curve.ease(elapsed.as_secs_f32() / self.duration.as_secs_f32())
    }

    /// Whether the animation is over `elapsed` in.
    pub fn done(&self, elapsed: Duration) -> bool {
        elapsed >= self.duration
    }
}

pub const RESIZE: Motion = Motion::frames(16, EASE_OUT_QUINT);
pub const OPEN: Motion = Motion::frames(17, EASE_OUT_QUINT);
pub const CLOSE: Motion = Motion::frames(10, LINEAR);
pub const FADE: Motion = Motion::frames(10, DEFAULT);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eases_along_the_curves() {
        for curve in [DEFAULT, EASE_OUT_QUINT, LINEAR] {
            assert_eq!(curve.ease(0.), 0.);
            assert!((curve.ease(1.) - 1.).abs() < 1e-4);
            // Never backwards.
            let mut last = 0.;
            for step in 1..=100 {
                let value = curve.ease(step as f32 / 100.);
                assert!(value >= last - 1e-4, "{curve:?} at {step}");
                last = value;
            }
        }
        // Against values found by bisection, independently.
        let close = |a: f32, b: f32| (a - b).abs() < 0.002;
        assert!(close(LINEAR.ease(0.3), 0.3));
        assert!(close(EASE_OUT_QUINT.ease(0.1), 0.398));
        assert!(close(EASE_OUT_QUINT.ease(0.25), 0.775));
        assert!(close(EASE_OUT_QUINT.ease(0.5), 0.966));
        assert!(close(DEFAULT.ease(0.1), 0.662));
        assert!(close(DEFAULT.ease(0.25), 0.843));
        assert!(close(DEFAULT.ease(0.75), 0.991));
    }

    #[test]
    fn lasts_whole_frames() {
        assert_eq!(FADE.duration.as_micros(), 60_606);
        assert_eq!(RESIZE.duration.as_micros(), 96_969);
        assert!(OPEN.done(Duration::from_millis(104)));
        assert!(!OPEN.done(Duration::from_millis(100)));
    }
}
