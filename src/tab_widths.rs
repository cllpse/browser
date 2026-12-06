//! How wide the tabs are, and how they move between widths.
//!
//! Widths depend only on how many tabs there are and the room for them, never
//! on titles, so a page loading or retitling doesn't move anything:
//!
//! - Inactive tabs all get the same width, as wide as the room allows up to
//!   [`MAX`], and down to [`MIN`]. Below [`TITLED_MIN`] they show only their
//!   favicons.
//! - The active tab (the smart search field) gets the rest of the room, and
//!   never less than [`ACTIVE_MIN`].
//! - After a tab is closed with the pointer, the widths stay as they were
//!   until the pointer leaves the tabs (as in Chrome), so the next tab's close
//!   button lands under the pointer: see `Browser::freeze_tab_widths`.
//!
//! Changes in width animate with the desktop's window timings (see
//! `motion.rs`): a new tab grows from nothing as a window opens, a closed one
//! shrinks away as a window closes (see [`Closing`]), and tabs trade widths
//! (switching tabs, others opening or closing) as windows move. Resizing the
//! window snaps, as do all changes when the desktop asks for reduced motion.
//! Every width is a whole number of pixels, so edges stay sharp.

use crate::motion::{self, Motion};
use std::{collections::HashMap, time::Instant};

/// The active tab's narrowest.
pub const ACTIVE_MIN: f32 = 300.;
/// An inactive tab's narrowest and widest.
pub const MIN: f32 = 50.;
pub const MAX: f32 = 300.;
/// Below this, a title shows too little to recognize: favicons only.
pub const TITLED_MIN: f32 = 90.;

/// The widths tabs head for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Target {
    pub active: f32,
    pub inactive: f32,
}

/// The widths for `tabs` tabs in `room` pixels, with `gap` between tabs.
pub fn target(room: f32, tabs: usize, gap: f32) -> Target {
    let inactive_tabs = tabs.saturating_sub(1) as f32;
    let room = room - inactive_tabs * gap;
    let inactive = if inactive_tabs > 0. {
        ((room - ACTIVE_MIN) / inactive_tabs).clamp(MIN, MAX).floor()
    } else {
        MAX
    };
    Target {
        active: (room - inactive_tabs * inactive).floor().max(ACTIVE_MIN),
        inactive,
    }
}

/// A width on its way from `from` to `to`.
#[derive(Clone, Copy)]
struct Tween {
    from: f32,
    to: f32,
    start: Instant,
    motion: Motion,
}

impl Tween {
    fn new(from: f32, to: f32, now: Instant, motion: Motion) -> Self {
        Self {
            from,
            to,
            start: now,
            motion,
        }
    }

    fn still(width: f32, now: Instant) -> Self {
        Self::new(width, width, now, motion::RESIZE)
    }

    fn value(&self, now: Instant) -> f32 {
        let eased = self.motion.at(now.saturating_duration_since(self.start));
        (self.from + (self.to - self.from) * eased).round()
    }

    fn done(&self, now: Instant) -> bool {
        self.from == self.to || self.motion.done(now.saturating_duration_since(self.start))
    }
}

/// A closed tab's space, shrinking away before the tab now in its place
/// (`before`, a tab's id; `None` at the end).
pub struct Closing {
    pub before: Option<u64>,
    tween: Tween,
}

/// The tabs' widths over time, by tab id.
#[derive(Default)]
pub struct Animator {
    tweens: HashMap<u64, Tween>,
    closing: Vec<Closing>,
    room: f32,
    /// Whether the tabs have been laid out before: the first tabs appear
    /// at their widths, not growing.
    shown: bool,
    /// Whether this frame's widths snap to their targets.
    snap: bool,
}

impl Animator {
    /// Starts a frame with `room` for the tabs. A changed room (a resized
    /// window) snaps, as does `reduce_motion`.
    pub fn begin(&mut self, room: f32, reduce_motion: bool) {
        self.snap = !self.shown || reduce_motion || (room - self.room).abs() >= 0.5;
        self.room = room;
        if self.snap {
            self.closing.clear();
        }
    }

    /// The width to draw tab `id` at, heading for `to`.
    pub fn width(&mut self, id: u64, to: f32, now: Instant) -> f32 {
        let snap = self.snap;
        // A new tab grows from nothing.
        let tween = self
            .tweens
            .entry(id)
            .or_insert_with(|| Tween::new(if snap { to } else { 0. }, to, now, motion::OPEN));
        if snap {
            *tween = Tween::still(to, now);
        } else if (tween.to - to).abs() >= 0.5 {
            *tween = Tween::new(tween.value(now), to, now, motion::RESIZE);
        }
        tween.value(now)
    }

    /// Tab `id` closed while `width` wide (with the gap after it), and the
    /// tab with id `before` (if any) took its place.
    pub fn closed(&mut self, id: u64, width: f32, before: Option<u64>, now: Instant) {
        self.tweens.remove(&id);
        if self.shown {
            self.closing.push(Closing {
                before,
                tween: Tween::new(width, 0., now, motion::CLOSE),
            });
        }
    }

    /// The space closed tabs leave before tab `before`, shrinking.
    pub fn closing_before(&self, before: Option<u64>, now: Instant) -> f32 {
        self.closing
            .iter()
            .filter(|closing| closing.before == before)
            .map(|closing| closing.tween.value(now))
            .sum()
    }

    /// Ends the frame: forgets tabs that are gone and spaces that have
    /// shrunk away. Returns whether anything is still moving.
    pub fn end(&mut self, ids: &[u64], now: Instant) -> bool {
        self.shown = true;
        self.tweens.retain(|id, _| ids.contains(id));
        self.closing.retain(|closing| {
            !closing.tween.done(now) && closing.before.is_none_or(|before| ids.contains(&before))
        });
        !self.closing.is_empty() || self.tweens.values().any(|tween| !tween.done(now))
    }

    /// The width tab `id` was last drawn at.
    pub fn current(&self, id: u64, now: Instant) -> Option<f32> {
        self.tweens.get(&id).map(|tween| tween.value(now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shares_the_room_equally() {
        // Few tabs: inactive ones at their widest, the active one the rest.
        assert_eq!(
            target(2000., 3, 8.),
            Target {
                active: 2000. - 16. - 600.,
                inactive: 300.
            }
        );
        // Many: they shrink alike, leaving the active tab its narrowest.
        let many = target(2000., 21, 8.);
        assert_eq!(many.inactive, ((2000f32 - 160. - 300.) / 20.).floor());
        assert!(many.active >= ACTIVE_MIN);
        // Too many: inactive tabs stop at their narrowest.
        assert_eq!(target(2000., 100, 8.).inactive, MIN);
        // Alone: the active tab takes it all.
        assert_eq!(target(2000., 1, 8.).active, 2000.);
    }

    #[test]
    fn eases_new_tabs_in_but_not_the_first() {
        let start = Instant::now();
        let mut animator = Animator::default();
        animator.begin(1000., false);
        assert_eq!(animator.width(1, 300., start), 300.);
        assert!(!animator.end(&[1], start));

        animator.begin(1000., false);
        assert_eq!(animator.width(2, 300., start), 0.);
        let later = start + motion::OPEN.duration / 2;
        let halfway = animator.width(2, 300., later);
        assert!(halfway > 150. && halfway < 300., "{halfway}");
        assert!(animator.end(&[1, 2], later));
        assert_eq!(animator.width(2, 300., start + motion::OPEN.duration), 300.);
    }

    #[test]
    fn snaps_when_the_window_resizes() {
        let start = Instant::now();
        let mut animator = Animator::default();
        animator.begin(1000., false);
        animator.width(1, 300., start);
        animator.end(&[1], start);
        animator.begin(1200., false);
        assert_eq!(animator.width(1, 400., start), 400.);
    }

    #[test]
    fn shrinks_closed_tabs_away() {
        let start = Instant::now();
        let mut animator = Animator::default();
        animator.begin(1000., false);
        animator.width(1, 300., start);
        animator.width(2, 300., start);
        animator.end(&[1, 2], start);
        animator.closed(1, 308., Some(2), start);
        assert_eq!(animator.closing_before(Some(2), start), 308.);
        // Linear, as a window closing.
        let halfway = start + motion::CLOSE.duration / 2;
        assert_eq!(animator.closing_before(Some(2), halfway), 154.);
        let done = start + motion::CLOSE.duration;
        assert_eq!(animator.closing_before(Some(2), done), 0.);
        assert!(!animator.end(&[2], done));
    }
}
