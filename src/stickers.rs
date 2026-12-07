//! What a face can wear: glasses, hats and moustaches, drawn here from simple shapes like the
//! emoji, so that nothing of somebody else is needed. Each is made once, as pixels in the
//! overlay's own form.

use crate::filter::Sprite;
use std::sync::{Arc, OnceLock};

/// The width of a drawn sticker in pixels.
const WIDTH: usize = 256;

/// A colour and how much it covers.
type Paint = ([f32; 3], f32);

const BLACK: [f32; 3] = [0.05, 0.05, 0.07];
const BROWN: [f32; 3] = [0.28, 0.16, 0.08];
const GINGER: [f32; 3] = [0.72, 0.35, 0.10];
const RED: [f32; 3] = [0.85, 0.10, 0.12];
const PINK: [f32; 3] = [1.0, 0.35, 0.60];
const WHITE: [f32; 3] = [1.0, 1.0, 1.0];
const YELLOW: [f32; 3] = [1.0, 0.82, 0.15];
const VIOLET: [f32; 3] = [0.62, 0.25, 0.85];
const GLASS: [f32; 3] = [0.75, 0.90, 1.0];

fn ellipse(x: f32, y: f32, cx: f32, cy: f32, rx: f32, ry: f32) -> bool {
    let (dx, dy) = ((x - cx) / rx, (y - cy) / ry);
    dx * dx + dy * dy <= 1.0
}

fn heart(x: f32, y: f32, cx: f32, cy: f32, size: f32) -> bool {
    let (u, v) = ((x - cx) / size * 1.25, -(y - cy) / size * 1.25 + 0.25);
    let a = u * u + v * v - 1.0;
    a * a * a - u * u * v * v * v <= 0.0
}

/// Glasses: x from -1 to 1, y from -0.375 to 0.375 downwards. The eyes are at a third and two
/// thirds of the width.
fn glasses(which: usize, x: f32, y: f32) -> Option<Paint> {
    let side = x.abs();
    let bridge = side < 0.16 && (y + 0.06).abs() < 0.04;
    match which {
        // Dark ones.
        0 if ellipse(side, y, 0.50, 0.0, 0.40, 0.30) || bridge || (side > 0.85 && (y + 0.10).abs() < 0.04) => Some((BLACK, 1.0)),
        // Round frames with glass in them.
        1 if (ellipse(side, y, 0.50, 0.0, 0.38, 0.33) && !ellipse(side, y, 0.50, 0.0, 0.31, 0.26)) || bridge => Some((BROWN, 1.0)),
        1 if ellipse(side, y, 0.50, 0.0, 0.31, 0.26) => Some((GLASS, 0.3)),
        // Hearts.
        2 if heart(side, y, 0.50, 0.0, 0.34) && !heart(side, y, 0.50, 0.01, 0.26) => Some((RED, 1.0)),
        2 if heart(side, y, 0.50, 0.01, 0.26) => Some((PINK, 0.75)),
        2 if bridge => Some((RED, 1.0)),
        _ => None,
    }
}

/// Moustaches: the same room as glasses, the middle under the nose.
fn moustache(which: usize, x: f32, y: f32) -> Option<Paint> {
    let side = x.abs();
    match which {
        // Two wings with their ends turned up.
        0 if ellipse(side, y, 0.40, 0.05, 0.44, 0.19) || (ellipse(side, y, 0.84, -0.10, 0.13, 0.20) && !ellipse(side, y, 0.74, -0.20, 0.12, 0.16)) => Some((BROWN, 1.0)),
        // A broad one.
        1 if ellipse(x, y, 0.0, 0.0, 0.85, 0.30) && y > -0.12 - 0.10 * (1.0 - side) && !ellipse(x, y, 0.0, 0.36, 0.30, 0.18) => Some((BLACK, 1.0)),
        // A thin one that hangs down at the ends.
        2 if side < 0.92 && (y - (0.30 * side * side - 0.08)).abs() < 0.075 * (1.15 - side) => Some((GINGER, 1.0)),
        _ => None,
    }
}

/// Hats: x from -1 to 1, y from -0.75 to 0.75 downwards; the brim is at the bottom.
fn hat(which: usize, x: f32, y: f32) -> Option<Paint> {
    let side = x.abs();
    match which {
        // A top hat with a band.
        0 if side < 0.56 && y > 0.28 && y < 0.46 => Some((RED, 1.0)),
        0 if (side < 0.56 && y > -0.68 && y < 0.60) || ellipse(x, y, 0.0, 0.58, 0.96, 0.13) => Some((BLACK, 1.0)),
        // A party hat with stripes and a ball on top.
        1 if ellipse(x, y, 0.0, -0.60, 0.13, 0.13) => Some((WHITE, 1.0)),
        1 if y > -0.60 && y < 0.68 && side < 0.52 * (y + 0.62) / 1.30 => Some((if ((y * 5.0 + x * 2.5).floor() as i32) % 2 == 0 { VIOLET } else { YELLOW }, 1.0)),
        // A red cap with a white rim and a ball.
        2 if ellipse(x, y, 0.0, -0.55, 0.17, 0.17) || (ellipse(x, y, 0.0, 0.52, 0.90, 0.20) && y > 0.34) => Some((WHITE, 1.0)),
        2 if ellipse(x, y, 0.0, 0.45, 0.72, 0.95) && y < 0.45 => Some((RED, 1.0)),
        _ => None,
    }
}

fn draw(height: usize, at: impl Fn(f32, f32) -> Option<Paint>) -> Sprite {
    let mut pixels = Vec::with_capacity(WIDTH * height);
    for j in 0..height {
        for i in 0..WIDTH {
            // Nine points of the pixel, so that every edge is soft.
            let (mut sum, mut cover) = ([0f32; 3], 0f32);
            for n in 0..9 {
                let x = (i as f32 + (n % 3) as f32 / 3.0 + 1.0 / 6.0) / WIDTH as f32 * 2.0 - 1.0;
                let y = ((j as f32 + (n / 3) as f32 / 3.0 + 1.0 / 6.0) / height as f32 * 2.0 - 1.0) * height as f32 / WIDTH as f32;
                if let Some((c, a)) = at(x, y) {
                    (sum, cover) = ([sum[0] + c[0] * a, sum[1] + c[1] * a, sum[2] + c[2] * a], cover + a);
                }
            }
            let byte = |v: f32| (v / 9.0 * 255.0).round().clamp(0.0, 255.0) as u8;
            pixels.push([byte(sum[2]), byte(sum[1]), byte(sum[0]), byte(cover)]);
        }
    }
    Sprite { pixels: Arc::new(pixels), width: WIDTH, height }
}

/// The emoji, the glasses, the hats and the moustaches, made when first asked for.
pub struct Stickers {
    pub emoji: Vec<Sprite>,
    pub glasses: Vec<Sprite>,
    pub hats: Vec<Sprite>,
    pub moustaches: Vec<Sprite>,
}

pub fn all() -> &'static Stickers {
    static ALL: OnceLock<Stickers> = OnceLock::new();
    ALL.get_or_init(|| Stickers {
        emoji: crate::emoji::all().iter().map(|pixels| Sprite { pixels: Arc::new(pixels.clone()), width: crate::emoji::SIZE, height: crate::emoji::SIZE }).collect(),
        glasses: (0..3).map(|which| draw(96, |x, y| glasses(which, x, y))).collect(),
        hats: (0..3).map(|which| draw(192, |x, y| hat(which, x, y))).collect(),
        moustaches: (0..3).map(|which| draw(96, |x, y| moustache(which, x, y))).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_sticker_has_its_own_shape_and_leaves_the_rest_clear() {
        let all = all();
        assert_eq!((all.emoji.len(), all.glasses.len(), all.hats.len(), all.moustaches.len()), (8, 3, 3, 3));
        for set in [&all.glasses, &all.hats, &all.moustaches] {
            for (n, sprite) in set.iter().enumerate() {
                assert_eq!(sprite.pixels.len(), sprite.width * sprite.height);
                let covered = sprite.pixels.iter().filter(|p| p[3] > 0).count();
                // Something is drawn, and not everything: the face shows around it.
                assert!(covered > sprite.pixels.len() / 12 && covered < sprite.pixels.len() * 3 / 4, "{n}: {covered}");
                assert!(sprite.pixels.iter().all(|p| p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3]));
                assert_eq!(sprite.pixels[0][3], 0);
                for other in &set[..n] {
                    assert!(sprite.pixels != other.pixels);
                }
            }
        }
        // Glasses have a lens where an eye is and nothing between and below the eyes.
        let dark = &all.glasses[0];
        assert_eq!(dark.pixels[48 * 256 + 64][3], 255);
        assert_eq!(dark.pixels[90 * 256 + 128][3], 0);
        // The glass of the round ones lets the eye through.
        let round = all.glasses[1].pixels[48 * 256 + 64][3];
        assert!(round > 40 && round < 120, "{round}");
        // A hat has its brim at the bottom and air beside its top.
        assert_eq!(all.hats[0].pixels[175 * 256 + 20][3], 255);
        assert_eq!(all.hats[0].pixels[40 * 256 + 20][3], 0);
    }

    /// Writes what a face can wear as raw pictures (blue, green, red, alpha) into the folder
    /// FILTERS_SPRITES, for the illustration on the website: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn the_pictures_for_the_website() {
        let Ok(folder) = std::env::var("FILTERS_SPRITES") else { return };
        let all = all();
        for (name, set) in [("emoji", &all.emoji), ("glasses", &all.glasses), ("hat", &all.hats), ("moustache", &all.moustaches)] {
            for (n, sprite) in set.iter().enumerate() {
                let bytes: Vec<u8> = sprite.pixels.iter().flatten().copied().collect();
                std::fs::write(format!("{folder}/{name}{n}_{}x{}.bgra", sprite.width, sprite.height), bytes).unwrap();
            }
        }
    }
}
