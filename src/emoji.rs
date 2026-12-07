//! The emoji of the face filter: round faces drawn here from circles, arcs and hearts, so that
//! no font and no picture of somebody else is needed. Each is made once, as a square of
//! `SIZE` x `SIZE` pixels in the overlay's own form (blue, green, red, cover; colours already
//! multiplied by the cover).

use std::sync::OnceLock;

/// The side of a drawn emoji in pixels.
pub const SIZE: usize = 256;
/// How many different ones there are.
pub const COUNT: usize = 8;

type Colour = [f32; 3];

const YELLOW: Colour = [1.0, 0.80, 0.20];
const RIM: Colour = [0.85, 0.58, 0.05];
const DARK: Colour = [0.25, 0.15, 0.08];
const WHITE: Colour = [1.0, 1.0, 1.0];
const RED: Colour = [0.90, 0.12, 0.20];
const PINK: Colour = [1.0, 0.45, 0.55];
const GREEN: Colour = [0.45, 0.80, 0.30];
const DEEP: Colour = [0.22, 0.50, 0.15];
const BLACK: Colour = [0.05, 0.05, 0.07];

fn ellipse(x: f32, y: f32, cx: f32, cy: f32, rx: f32, ry: f32) -> bool {
    let (dx, dy) = ((x - cx) / rx, (y - cy) / ry);
    dx * dx + dy * dy <= 1.0
}

/// Both of a pair that lies the same way left and right of the middle.
fn pair(x: f32, y: f32, cx: f32, cy: f32, rx: f32, ry: f32) -> bool {
    ellipse(x.abs(), y, cx, cy, rx, ry)
}

/// The lower part of a ring: a smiling mouth.
fn smile(x: f32, y: f32) -> bool {
    let r = (x * x + (y - 0.05) * (y - 0.05)).sqrt();
    (r - 0.55).abs() <= 0.045 && y > 0.30
}

/// The lower half of a disc: an open mouth.
fn open(x: f32, y: f32, r: f32) -> bool {
    y >= 0.15 && x * x + (y - 0.15) * (y - 0.15) <= r * r
}

fn heart(x: f32, y: f32, cx: f32, cy: f32, size: f32) -> bool {
    let (u, v) = ((x - cx) / size * 1.25, -(y - cy) / size * 1.25 + 0.25);
    let a = u * u + v * v - 1.0;
    a * a * a - u * u * v * v * v <= 0.0
}

/// The colour of one of the emoji at a point (-1 to 1 both ways, y downwards), or nothing
/// outside of it.
fn at(which: usize, x: f32, y: f32) -> Option<Colour> {
    let r = (x * x + y * y).sqrt();
    if r > 0.97 {
        return None;
    }
    let (skin, rim) = if which == 7 { (GREEN, DEEP) } else { (YELLOW, RIM) };
    let base = if r > 0.90 { rim } else { skin };
    let eyes = pair(x, y, 0.33, -0.25, 0.09, 0.14);
    Some(match which {
        // Smiling.
        0 if eyes || smile(x, y) => DARK,
        // Laughing, with teeth.
        1 if eyes => DARK,
        1 if open(x, y, 0.58) => if y < 0.32 { WHITE } else { DARK },
        // Sunglasses.
        2 if pair(x, y, 0.38, -0.20, 0.29, 0.21) || (x.abs() < 0.75 && (y + 0.30).abs() < 0.045) => BLACK,
        2 if smile(x, y) => DARK,
        // A wink.
        3 if ellipse(x, y, -0.33, -0.25, 0.09, 0.14) || (x > 0.18 && x < 0.50 && (y + 0.24).abs() < 0.04) || smile(x, y) => DARK,
        // The tongue out.
        4 if eyes => DARK,
        4 if ellipse(x, y, 0.0, 0.58, 0.17, 0.24) && y > 0.42 => PINK,
        4 if open(x, y, 0.45) && y < 0.45 => DARK,
        // Surprised.
        5 if pair(x, y, 0.33, -0.25, 0.10, 0.10) || ellipse(x, y, 0.0, 0.45, 0.17, 0.24) => DARK,
        5 if pair(x, y, 0.33, -0.25, 0.20, 0.22) => WHITE,
        // Hearts for eyes.
        6 if heart(x.abs(), y, 0.37, -0.20, 0.27) => RED,
        6 if smile(x, y) => DARK,
        // Somebody from far away.
        7 if pair(x * 0.94 + y.abs() * 0.0, y - x.abs() * 0.35, 0.38, -0.30, 0.24, 0.15) => BLACK,
        7 if x.abs() < 0.16 && (y - 0.50).abs() < 0.035 => DEEP,
        _ => base,
    })
}

/// Every emoji as pixels, made when first asked for.
pub fn all() -> &'static [Vec<[u8; 4]>] {
    static ALL: OnceLock<Vec<Vec<[u8; 4]>>> = OnceLock::new();
    ALL.get_or_init(|| (0..COUNT).map(draw).collect())
}

fn draw(which: usize) -> Vec<[u8; 4]> {
    let mut pixels = Vec::with_capacity(SIZE * SIZE);
    for j in 0..SIZE {
        for i in 0..SIZE {
            // Nine points of the pixel, so that every edge is soft.
            let (mut sum, mut hits) = ([0f32; 3], 0f32);
            for n in 0..9 {
                let x = (i as f32 + (n % 3) as f32 / 3.0 + 1.0 / 6.0) / SIZE as f32 * 2.0 - 1.0;
                let y = (j as f32 + (n / 3) as f32 / 3.0 + 1.0 / 6.0) / SIZE as f32 * 2.0 - 1.0;
                if let Some(c) = at(which, x, y) {
                    (sum, hits) = ([sum[0] + c[0], sum[1] + c[1], sum[2] + c[2]], hits + 1.0);
                }
            }
            let byte = |v: f32| (v / 9.0 * 255.0).round().clamp(0.0, 255.0) as u8;
            pixels.push([byte(sum[2]), byte(sum[1]), byte(sum[0]), byte(hits)]);
        }
    }
    pixels
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_emoji_is_a_round_face_of_its_own() {
        let all = all();
        assert_eq!(all.len(), COUNT);
        let pixel = |which: usize, x: usize, y: usize| all[which][y * SIZE + x];
        for which in 0..COUNT {
            // Nothing in the corner, all of it in the middle of the forehead, a rim at the side.
            assert_eq!(pixel(which, 2, 2), [0, 0, 0, 0]);
            assert_eq!(pixel(which, SIZE / 2, 30)[3], 255);
            assert_eq!(pixel(which, 6, SIZE / 2)[3], 255);
            // No colour is brighter than its cover: the form the overlay wants.
            assert!(all[which].iter().all(|p| p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3]));
            for other in 0..which {
                assert!(all[which] != all[other], "{which} is drawn like {other}");
            }
        }
        // Yellow is red and green without blue; the one from far away is green.
        let forehead = pixel(0, SIZE / 2, 30);
        assert!(forehead[2] == 255 && forehead[1] > 180 && forehead[0] < 80, "{forehead:?}");
        let far = pixel(7, SIZE / 2, 30);
        assert!(far[1] > far[2] && far[1] > far[0], "{far:?}");
        // The first one has an eye and a mouth.
        assert!(pixel(0, SIZE / 2 - 42, SIZE / 2 - 32)[2] < 100);
        assert!(pixel(0, SIZE / 2, SIZE / 2 + 77)[2] < 100);
    }
}
