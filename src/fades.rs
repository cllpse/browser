//! Controls shown only while their tab is hovered (close buttons, the
//! bookmark toggle) fade in and out as the desktop's focus fade does
//! ([`motion::FADE`]), crossfading with the favicon they cover. With reduced
//! motion, they show and hide at once.

use crate::motion;
use std::{
    collections::{HashMap, HashSet},
    time::Instant,
};

const DURATION: std::time::Duration = motion::FADE.duration;

/// An opacity on its way to 0 or 1.
#[derive(Clone, Copy)]
struct Fade {
    shown: bool,
    from: f32,
    start: Instant,
}

impl Fade {
    fn done(&self, now: Instant) -> bool {
        motion::FADE.done(now.saturating_duration_since(self.start))
    }

    fn value(&self, now: Instant) -> f32 {
        let to = if self.shown { 1. } else { 0. };
        let eased = motion::FADE.at(now.saturating_duration_since(self.start));
        self.from + (to - self.from) * eased
    }
}

/// Fades by key: one per set of controls drawn in a frame.
#[derive(Default)]
pub struct Fades {
    fades: HashMap<u64, Fade>,
    used: HashSet<u64>,
    snap: bool,
}

impl Fades {
    pub fn begin(&mut self, reduce_motion: bool) {
        self.snap = reduce_motion;
        self.used.clear();
    }

    /// The opacity of `key`'s controls this frame, heading for `shown`.
    /// Controls not drawn last frame start hidden.
    pub fn opacity(&mut self, key: u64, shown: bool, now: Instant) -> f32 {
        self.used.insert(key);
        let fade = self.fades.entry(key).or_insert(Fade {
            shown: false,
            from: 0.,
            start: now - DURATION,
        });
        if self.snap {
            *fade = Fade {
                shown,
                from: if shown { 1. } else { 0. },
                start: now - DURATION,
            };
        } else if fade.shown != shown {
            *fade = Fade {
                shown,
                from: fade.value(now),
                start: now,
            };
        }
        fade.value(now)
    }

    /// Ends the frame: forgets controls not drawn. Returns whether any are
    /// still fading.
    pub fn end(&mut self, now: Instant) -> bool {
        let used = &self.used;
        self.fades.retain(|key, _| used.contains(key));
        self.fades.values().any(|fade| !fade.done(now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fades_in_and_out() {
        let start = Instant::now();
        let mut fades = Fades::default();
        fades.begin(false);
        assert_eq!(fades.opacity(1, false, start), 0.);
        assert!(!fades.end(start));

        fades.begin(false);
        assert_eq!(fades.opacity(1, true, start), 0.);
        assert!(fades.end(start));
        let halfway = fades.opacity(1, true, start + DURATION / 2);
        assert!(halfway > 0.5 && halfway < 1., "{halfway}");
        // Fading out starts from where it got to.
        let out = fades.opacity(1, false, start + DURATION / 2);
        assert_eq!(out, halfway);
        assert_eq!(fades.opacity(1, false, start + DURATION * 2), 0.);
    }

    #[test]
    fn forgets_controls_not_drawn() {
        let start = Instant::now();
        let mut fades = Fades::default();
        fades.begin(false);
        fades.opacity(1, true, start - DURATION);
        fades.end(start);
        fades.begin(false);
        fades.end(start);
        // Drawn again, it starts hidden, not shown.
        fades.begin(false);
        assert_eq!(fades.opacity(1, false, start), 0.);
    }

    #[test]
    fn snaps_with_reduced_motion() {
        let start = Instant::now();
        let mut fades = Fades::default();
        fades.begin(true);
        assert_eq!(fades.opacity(1, true, start), 1.);
        assert!(!fades.end(start));
    }
}
