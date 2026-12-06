//! Keeps the page square where its corners aren't the window's.
//!
//! Hyprland rounds the corners of every surface in a window, not only the
//! window's own (each surface is drawn with the window's rounding, in
//! `ElementRenderer.cpp`, Hyprland 0.56). So the page's subsurface gets its
//! corners cut wherever they are: under the toolbar too, where the desktop
//! showed through. GPUI draws nothing under the page (see `subsurface.rs`),
//! except there: in the pixels Hyprland's rounding makes even partly
//! transparent, it draws the page's own frame, beneath the subsurface.
//! Those few pixels are all it draws, so a translucent (unfocused) window
//! shows the desktop through the page evenly.
//!
//! The pixels are those of Hyprland's shader (`rounding.glsl`), from its
//! settings: `decoration:rounding` and `decoration:rounding_power`, asked
//! once at startup. A window rule that rounds this window differently isn't
//! seen. Fullscreen windows aren't rounded.

use std::{process::Command, sync::OnceLock};

/// Hyprland's `decoration:rounding` and `decoration:rounding_power`; `None`
/// when not on Hyprland or it didn't say.
static ROUNDING: OnceLock<Option<(f32, f32)>> = OnceLock::new();

/// Half the width of Hyprland's anti-aliased edge (`SMOOTHING_CONSTANT`).
const SMOOTHING: f32 = std::f32::consts::PI / 5.346_658;

/// How far past the edge to draw, in device pixels, for rounding in the
/// surfaces' positions. The page covers the overlap.
const MARGIN: f32 = 1.;

/// Asks Hyprland for its rounding, off the main thread.
pub fn init() {
    if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_none() {
        let _ = ROUNDING.set(None);
        return;
    }
    std::thread::spawn(|| {
        let _ = ROUNDING.set(query());
    });
}

fn option(name: &str) -> Option<serde_json::Value> {
    let output = Command::new("hyprctl").args(["-j", "getoption", name]).output().ok()?;
    serde_json::from_slice(&output.stdout).ok()
}

fn query() -> Option<(f32, f32)> {
    let rounding = option("decoration:rounding")?.get("int")?.as_f64()? as f32;
    let power = option("decoration:rounding_power")?.get("float")?.as_f64()? as f32;
    Some((rounding, power.clamp(1., 10.)))
}

/// The corner radius Hyprland draws, in device pixels, at display scale
/// `scale`: it scales the setting by `power / 2` (for the same perceived
/// roundness at any power) and takes a pixel off.
fn radius(rounding: f32, power: f32, scale: f32) -> f32 {
    rounding * power / 2. * scale - 1.
}

/// Whether Hyprland's rounding leaves the pixel `(i, j)` from a corner
/// (in device pixels, along and away from either edge) less than opaque,
/// give or take `MARGIN`.
fn cut(i: u32, j: u32, radius: f32, power: f32) -> bool {
    // From the corner's centre, towards the corner, as the shader measures.
    let x = (radius - (i as f32 + 0.5)).max(0.);
    let y = (radius - (j as f32 + 0.5)).max(0.);
    let distance = (x.powf(power) + y.powf(power)).powf(1. / power);
    x + y > radius - MARGIN && distance > radius - SMOOTHING - MARGIN
}

/// For each row of device pixels from a corner, how many pixels from the
/// edge to draw.
fn rows(radius: f32, power: f32) -> Vec<u32> {
    if radius <= 0. {
        return Vec::new();
    }
    let extent = radius.ceil() as u32 + 1;
    let mut rows: Vec<u32> = (0..extent)
        .map(|j| (0..extent).take_while(|&i| cut(i, j, radius, power)).count() as u32)
        .collect();
    while rows.last() == Some(&0) {
        rows.pop();
    }
    rows
}

/// What to draw at each of the page's corners that isn't the window's.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Patches {
    /// Top left, top right, bottom left, bottom right.
    pub corners: [bool; 4],
    /// Runs of rows from the corner, in device pixels: `(first row, rows,
    /// pixels from the edge)`.
    pub runs: Vec<(u32, u32, u32)>,
    /// The square each corner's patch fits in, in device pixels.
    pub extent: u32,
}

impl Patches {
    /// The patches for a page in `bounds` (left, top, right, bottom) of a
    /// window `window` (width, height) in GPUI's pixels.
    pub fn new(bounds: [f32; 4], window: (f32, f32), scale: f32, fullscreen: bool) -> Self {
        let Some(Some((rounding, power))) = ROUNDING.get().copied() else {
            return Self::default();
        };
        if fullscreen {
            return Self::default();
        }
        Self::with(rounding, power, bounds, window, scale)
    }

    fn with(rounding: f32, power: f32, bounds: [f32; 4], window: (f32, f32), scale: f32) -> Self {
        let [left, top, right, bottom] = bounds;
        let at = |a: f32, b: f32| (a - b).abs() < 0.5;
        let (left, top) = (at(left, 0.), at(top, 0.));
        let (right, bottom) = (at(right, window.0), at(bottom, window.1));
        let corners = [!(left && top), !(right && top), !(left && bottom), !(right && bottom)];
        if !corners.contains(&true) {
            return Self::default();
        }
        let rows = rows(radius(rounding, power, scale), power);
        let extent = rows.len().max(rows.first().copied().unwrap_or(0) as usize) as u32;
        let mut runs: Vec<(u32, u32, u32)> = Vec::new();
        for (j, &width) in rows.iter().enumerate() {
            match runs.last_mut() {
                Some((_, count, last)) if *last == width => *count += 1,
                _ => runs.push((j as u32, 1, width)),
            }
        }
        Self { corners, runs, extent }
    }

    pub fn is_empty(&self) -> bool {
        self.runs.is_empty()
    }

    /// The squares the patches fit in, in a frame of `size` device pixels:
    /// a frame that changes in one of them changes what's drawn.
    pub fn squares(&self, size: (i32, i32)) -> Vec<(i32, i32, i32, i32)> {
        let e = self.extent as i32;
        let (w, h) = size;
        let all = [(0, 0), (w - e, 0), (0, h - e), (w - e, h - e)];
        self.corners
            .iter()
            .zip(all)
            .filter(|(patched, _)| **patched)
            .map(|(_, (x, y))| (x, y, e, e))
            .collect()
    }
}

/// Whether two rectangles (x, y, width, height) overlap.
pub fn overlap(a: (i32, i32, i32, i32), b: (i32, i32, i32, i32)) -> bool {
    a.0 < b.0 + b.2 && b.0 < a.0 + a.2 && a.1 < b.1 + b.3 && b.1 < a.1 + a.3
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The opacity Hyprland's `rounding()` leaves the pixel `(i, j)` from a
    /// corner: the shader, transcribed.
    fn shader(i: u32, j: u32, radius: f32, power: f32) -> f32 {
        let x = radius - (i as f32 + 0.5);
        let y = radius - (j as f32 + 0.5);
        if x + y <= radius {
            return 1.;
        }
        let distance = (x.max(0.).powf(power) + y.max(0.).powf(power)).powf(1. / power);
        if distance > radius + SMOOTHING {
            return 0.;
        }
        let t = ((distance - radius + SMOOTHING) / (SMOOTHING * 2.)).clamp(0., 1.);
        1. - t * t * (3. - 2. * t)
    }

    #[test]
    fn matches_hyprlands_radius() {
        // The user's settings: 18, power 2.05.
        assert!((radius(18., 2.05, 1.) - 17.45).abs() < 1e-4);
        assert!((radius(18., 2., 2.) - 35.).abs() < 1e-4);
    }

    #[test]
    fn covers_every_pixel_the_rounding_cuts() {
        for (radius, power) in [(17.45, 2.05), (35., 2.), (8., 4.), (2., 2.)] {
            let rows = rows(radius, power);
            for j in 0..radius as u32 + 3 {
                let width = rows.get(j as usize).copied().unwrap_or(0);
                for i in 0..radius as u32 + 3 {
                    if shader(i, j, radius, power) < 1. {
                        assert!(i < width, "({i}, {j}) at radius {radius}, power {power}");
                    }
                }
            }
        }
    }

    #[test]
    fn draws_little_more_than_the_cut() {
        let rows = rows(17.45, 2.05);
        // Widest along the edge, narrowing towards the arc's middle.
        assert!(rows.windows(2).all(|pair| pair[0] >= pair[1]), "{rows:?}");
        assert!(rows[0] <= 19 && rows.len() <= 19, "{rows:?}");
        // The cut itself is about 1 - π/4 of the square; the edge and the
        // margin add about two pixels along the arc.
        let drawn: u32 = rows.iter().sum();
        assert!(drawn < 140, "{drawn}");
    }

    #[test]
    fn patches_only_corners_that_arent_the_windows() {
        // A page under a 70 px toolbar, filling the rest of the window.
        let page = Patches::with(18., 2.05, [0., 70., 1000., 800.], (1000., 800.), 1.);
        assert_eq!(page.corners, [true, true, false, false]);
        assert_eq!(page.runs.iter().map(|run| run.1).sum::<u32>() as usize, page.extent as usize);
        assert_eq!(page.squares((1000, 730)), [(0, 0, 19, 19), (981, 0, 19, 19)]);
        // A page filling the window has only the window's corners.
        let whole = Patches::with(18., 2.05, [0., 0., 1000., 800.], (1000., 800.), 1.);
        assert!(whole.is_empty());
    }

    #[test]
    fn finds_overlaps() {
        assert!(overlap((0, 0, 10, 10), (9, 9, 5, 5)));
        assert!(!overlap((0, 0, 10, 10), (10, 0, 5, 5)));
    }
}
