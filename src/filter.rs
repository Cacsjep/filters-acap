//! The filters, on the CPU: the brightness of the camera's picture becomes a tone per pixel
//! (how much ink lies there), and the tone becomes a pixel of a stream's overlay, written
//! straight into the overlay's memory. On the camera (aarch64) sixteen pixels are worked at a
//! time with NEON, and the rows are shared among threads.
//!
//! The filters in colour (cartoon, Ghibli style) take the picture's own colour: its brightness
//! softened, set in bands and lifted, its colour made stronger, and the edges drawn on it as
//! lines. The others are the same two steps, so each of them costs the same:
//! - the tone: the strength of the edge at the pixel (Sobel, |gx| + |gy|), less a threshold,
//!   times a gain; for the pencil look that is laid as graphite over a lightened picture.
//!   The Sobel sums are made of means of bytes (a quarter of the sums, never wider than a
//!   byte), which is a third of the work of sums in sixteen bits: on the Cortex-A53 of an
//!   ARTPEC-8 the arithmetic is what costs, not the memory.
//! - the pixel: between the colour of the paper and the colour of the ink by the tone, or the
//!   ink alone with the tone as alpha when the camera's own picture is the paper.
//!
//! The way is chosen per stream by how its size stands to the camera's pictures: the same size
//! (one pass, nothing scaled), exactly twice the size (each pixel written four times, which is
//! how a 3840 x 2160 stream is filled from pictures of 1920 x 1080), or any other (the tones
//! are worked out once and each stream takes the nearest).
//!
//! Measured on an AXIS P3265-V (ARTPEC-8, four Cortex-A53, AXIS OS 12.11) that was 54 % busy
//! with its own work: a 1920 x 1080 stream from pictures of the same size takes 8 ms a picture,
//! at the 50 pictures a second that camera has. Filling 3840 x 2160 from pictures of
//! 1920 x 1080 took 10 to 14 ms for every kind of filter, in memory of the app: that camera has
//! no stream of that size, so on a real one it is not tried. Its GPU needs about 17 ms to fill
//! a 1920 x 1080 overlay whatever the shader does, which is why nothing here is a shader.

/// Rows are shared among threads when there are more pixels than this.
const SHARE_ABOVE: usize = 200_000;
const THREADS: usize = 4;

/// A rectangle of a picture, in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

impl Rect {
    /// The part of a picture of `width` x `height` pixels that the fractions name. Never empty,
    /// never beyond the picture.
    pub fn of(width: usize, height: usize, x: f64, y: f64, w: f64, h: f64) -> Rect {
        let (width, height) = (width.max(1), height.max(1));
        let rw = ((w * width as f64).round() as usize).clamp(1, width);
        let rh = ((h * height as f64).round() as usize).clamp(1, height);
        Rect::at(width, height, x, y, rw, rh)
    }

    /// A rectangle of a given size (cut to the picture) whose corner the fractions name.
    pub fn at(width: usize, height: usize, x: f64, y: f64, rw: usize, rh: usize) -> Rect {
        let (rw, rh) = (rw.clamp(1, width.max(1)), rh.clamp(1, height.max(1)));
        Rect { x: ((x * width as f64).round() as usize).min(width.max(1) - rw), y: ((y * height as f64).round() as usize).min(height.max(1) - rh), width: rw, height: rh }
    }
}

/// The brightness plane of a picture: `height` rows of `width` bytes, `pitch` bytes apart.
#[derive(Clone, Copy)]
pub struct Luma<'a> {
    pub data: &'a [u8],
    pub pitch: usize,
    pub width: usize,
    pub height: usize,
    /// The colour that belongs to it, when the filter needs it.
    pub chroma: Option<Chroma<'a>>,
}

/// The colour plane of an NV12 picture: rows of (cb, cr) pairs, `pitch` bytes apart, one pair
/// for two by two pixels.
#[derive(Clone, Copy)]
pub struct Chroma<'a> {
    pub data: &'a [u8],
    pub pitch: usize,
}

impl Luma<'_> {
    fn whole(&self) -> bool {
        self.width > 0 && self.height > 0 && self.pitch >= self.width && self.data.len() >= self.pitch * (self.height - 1) + self.width
    }
    fn holds(&self, rect: Rect) -> bool {
        rect.width > 0 && rect.height > 0 && rect.x + rect.width <= self.width && rect.y + rect.height <= self.height
    }
    fn row(&self, y: usize) -> &[u8] {
        &self.data[y * self.pitch..][..self.width]
    }
    /// The colour of the row `y`: the pair for the pixels 2n and 2n + 1 lies at 2n. None when
    /// the picture has no colour, or less of it than it has rows.
    fn colour_row(&self, y: usize) -> Option<&[u8]> {
        let chroma = self.chroma?;
        chroma.data.get((y / 2) * chroma.pitch..)?.get(..self.width.div_ceil(2) * 2)
    }
}

/// A filter in colour: what becomes of the picture's brightness and colour under the lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Paint {
    /// The bands the brightness is set in: the bits that stay, and half a band.
    mask: u8,
    half: u8,
    /// Added to three quarters of the brightness: a picture without deep shadows. 0 leaves it.
    lift: u8,
    /// Colour to red, to green (from cb and from cr) and to blue, in sixty-fourths, with the
    /// strength of the colour in them.
    k: [i16; 4],
    /// Added to cb and cr: a picture that is warmer or cooler as a whole.
    bias: [i16; 2],
}

impl Paint {
    /// Four flat bands of brightness and colours half as strong again.
    pub const CARTOON: Paint = Paint { mask: 0xC0, half: 0x20, lift: 0, k: [135, 33, 69, 170], bias: [0, 0] };
    /// Soft and light: eight gentle bands, no deep shadows, strong and slightly warm colours.
    pub const GHIBLI: Paint = Paint { mask: 0xE0, half: 0x10, lift: 48, k: [126, 31, 64, 159], bias: [-5, 4] };

    /// The brightness under the lines, from the softened brightness of the picture.
    fn base(&self, blur: u8) -> u8 {
        let banded = (blur & self.mask) | self.half;
        let y = ((banded as u32 + blur as u32 + 1) >> 1) as u8;
        if self.lift == 0 {
            y
        } else {
            (y - (y >> 2)).saturating_add(self.lift)
        }
    }

    /// One pixel: blue, green, red, alpha. A line takes its tone off the colour, down to the ink.
    fn pixel(&self, base: u8, tone: u8, cb: u8, cr: u8, ink: [u8; 3]) -> [u8; 4] {
        let (cb, cr) = (cb as i32 - 128 + self.bias[0] as i32, cr as i32 - 128 + self.bias[1] as i32);
        let k = self.k.map(|k| k as i32);
        let y = base as i32;
        let colours = [y + ((cb * k[3]) >> 6), y - ((cb * k[1] + cr * k[2]) >> 6), y + ((cr * k[0]) >> 6)];
        let lined = |n: usize| {
            let c = colours[n].clamp(0, 255) as u8;
            c.saturating_sub(tone).max(c.min(ink[n]))
        };
        [lined(0), lined(1), lined(2), 255]
    }
}

/// How a tone becomes a colour, from the cheapest way to the dearest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    /// White ink on black or see-through paper: the tone is the colour.
    Same,
    /// Black ink on white paper: the colour is what the tone leaves.
    Inverse,
    /// Ink and paper are greys: one sum for the three colours.
    Grey,
    /// Any ink on any paper: a sum per colour.
    Full,
}

/// What a tone is made of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scene {
    /// The edges of the picture.
    Edges,
    /// Its brightness, shown on a scale of colours from black over blue, red and yellow to white.
    Heat,
    /// Highlight compensation: what is brighter than a level is covered, the brighter the more,
    /// and the rest is the camera's own picture. The tone is the heat look's, the pixel the ink's.
    Glare,
    /// What differs from the picture before: see [`moving`].
    Motion,
    /// The heads in the picture, hidden: see [`patches`]. `cells` is how many pieces of colour
    /// a head is made of across, `margin` how much more than the head is hidden on every side,
    /// in hundredths of its size, and `smooth` whether the pieces run into each other (a blur)
    /// or stay squares.
    Faces { cells: u8, margin: u8, size: u8, mask: Mask },
}

/// A filter and how it looks, as the bytes the work is done with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Look {
    /// Edges weaker than this are left out, in quarters (0 to 63).
    pub least: u8,
    /// How much an edge is brightened, in sixteenths: 16 leaves it as it is.
    pub gain: u8,
    /// The pencil look: the edges are graphite over a lightened picture.
    pub pencil: bool,
    /// The colour of the ink and of the paper: blue, green, red.
    pub ink: [u8; 3],
    pub paper: [u8; 3],
    /// The paper is see-through: the camera's own picture shows where no ink is.
    pub see: bool,
    pub way: Way,
    /// A filter in colour: the edges are lines of ink on the painted picture.
    pub paint: Option<Paint>,
    pub scene: Scene,
}

impl Look {
    /// From the settings: `gain` 1 to 10, `least` 0 to 1, colours as red, green, blue from 0 to 1.
    pub fn new(gain: f32, least: f32, ink: [f32; 3], paper: [f32; 3], see: bool, pencil: bool) -> Look {
        let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        let bgr = |c: [f32; 3]| [byte(c[2]), byte(c[1]), byte(c[0])];
        Look::bytes((least.clamp(0.0, 1.0) * 255.0 / 4.0).round() as u8, (gain.clamp(1.0, 15.9) * 16.0).round() as u8, pencil, bgr(ink), bgr(paper), see)
    }

    /// From the bytes themselves. A see-through paper has no colour.
    pub fn bytes(least: u8, gain: u8, pencil: bool, ink: [u8; 3], paper: [u8; 3], see: bool) -> Look {
        let paper = if see { [0; 3] } else { paper };
        let grey = |c: [u8; 3]| c[0] == c[1] && c[1] == c[2];
        let way = match (ink, paper) {
            ([255, 255, 255], [0, 0, 0]) => Way::Same,
            ([0, 0, 0], [255, 255, 255]) => Way::Inverse,
            _ if grey(ink) && grey(paper) => Way::Grey,
            _ => Way::Full,
        };
        Look { least, gain, pencil, ink, paper, see, way, paint: None, scene: Scene::Edges }
    }

    /// The same edges as lines of the ink on the picture in colour.
    pub fn with(self, paint: Paint) -> Look {
        Look { pencil: false, see: false, paint: Some(paint), scene: Scene::Edges, ..self }
    }

    /// The brightness on a scale of colours. The threshold is where black ends, the strength
    /// how fast the scale is run through.
    pub fn heat(self) -> Look {
        Look { pencil: false, see: false, paint: None, scene: Scene::Heat, ..self }
    }

    /// Bright places are covered with the ink. The threshold is the brightness where the cover
    /// begins, the strength how fast it becomes whole. Make the look with a see-through paper.
    pub fn glare(self) -> Look {
        Look { pencil: false, see: true, paint: None, scene: Scene::Glare, ..self }
    }

    /// Only what moves keeps its picture. The threshold is how much a place must differ, the
    /// strength how sharply it is cut out.
    pub fn motion(self) -> Look {
        Look { pencil: false, see: false, paint: None, scene: Scene::Motion, ..self }
    }

    /// The heads are hidden and nothing else is touched.
    /// `size` is how large glasses, a hat or a moustache are, in percent of what fits the face.
    pub fn faces(self, cells: u8, margin: u8, size: u8, mask: Mask) -> Look {
        Look { pencil: false, see: false, paint: None, scene: Scene::Faces { cells: cells.clamp(2, 32), margin: margin.min(100), size: size.clamp(50, 200), mask }, ..self }
    }

    /// The tone of the heat look from the brightness of a pixel.
    fn heat_tone(&self, luma: u8) -> u8 {
        ((luma.saturating_sub(self.least.saturating_mul(4)) as u32 * self.heat_gain() as u32) >> 4).min(255) as u8
    }

    /// In sixteenths: the strength 1 leaves the brightness as it is, 3 doubles it.
    fn heat_gain(&self) -> u8 {
        (self.gain >> 1) + 8
    }

    /// The colour of a tone on the scale of the heat look: blue, green, red, alpha. Made of sums
    /// that stop at 255, which is what sixteen at a time can do without a table.
    fn heat_pixel(v: u8) -> [u8; 4] {
        let twice = |x: u8| x.saturating_add(x);
        let red = v.saturating_sub(32);
        let red = twice(red).saturating_add(red);
        let green = twice(v.saturating_sub(112));
        let blue = twice(twice(v)).min(twice(160u8.saturating_sub(v))).max(twice(twice(v.saturating_sub(208))));
        [blue, green, red, 255]
    }

    /// How much a place moves: how far its softened brightness is from what it was in the
    /// picture before.
    fn motion_of(&self, soft: u8, before: u8) -> u8 {
        let rest = soft.abs_diff(before).saturating_sub(self.least.saturating_mul(2));
        ((rest as u32 * self.gain as u32) >> 2).min(255) as u8
    }

    /// A pixel of the motion look: black where nothing moves, and nothing at all (the camera's
    /// own picture) where something does.
    fn motion_pixel(tone: u8) -> [u8; 4] {
        [0, 0, 0, 255 - tone]
    }

    /// The tone of a pixel from a quarter of the strength of its edge (0 to 255) and its brightness.
    fn tone_of(&self, edge: u32, luma: u8) -> u8 {
        let v = (((edge.min(255) as u8).saturating_sub(self.least) as u32 * self.gain as u32) >> 2).min(255);
        if !self.pencil {
            return v as u8;
        }
        // The picture a quarter as dark as it is, and the graphite takes its share of that light.
        let shade = 255 - ((255 - luma as u32) >> 2);
        let k = shade * (255 - v) + 128;
        (255 - ((k + (k >> 8)) >> 8)) as u8
    }

    /// The tone of the pixel `x` of the row `mid`, which has a neighbour on every side. The
    /// Sobel sums as means of bytes: the mean of three neighbours with the middle one counted
    /// twice is a quarter of the sum, and the difference of two such means a quarter of gx or gy.
    #[cfg(test)]
    fn tone(&self, up: &[u8], mid: &[u8], down: &[u8], x: usize) -> u8 {
        self.tone_of(Look::edge(up, mid, down, x).0, mid[x])
    }

    /// A quarter of the strength of the edge at the pixel `x`, and the brightness around it
    /// softened: the mean of the four means the edge is made of.
    fn edge(up: &[u8], mid: &[u8], down: &[u8], x: usize) -> (u32, u8) {
        let p = |row: &[u8], at: usize| row[at] as u32;
        // (a + 2 m + b) / 4, as the halving sums of NEON round it.
        let mean = |a: u32, m: u32, b: u32| (((a + b) >> 1) + m + 1) >> 1;
        let left = mean(p(up, x - 1), p(mid, x - 1), p(down, x - 1));
        let right = mean(p(up, x + 1), p(mid, x + 1), p(down, x + 1));
        let above = mean(p(up, x - 1), p(up, x), p(up, x + 1));
        let below = mean(p(down, x - 1), p(down, x), p(down, x + 1));
        let half = |a: u32, b: u32| (a + b + 1) >> 1;
        (right.abs_diff(left) + below.abs_diff(above), half(half(left, right), half(above, below)) as u8)
    }

    /// One pixel from its tone: blue, green, red, alpha, the colours multiplied by alpha.
    fn pixel(&self, tone: u8) -> [u8; 4] {
        if self.scene == Scene::Heat {
            return Look::heat_pixel(tone);
        }
        let v = tone as u32;
        let mix = |ink: u8, paper: u8| {
            let t = v * ink as u32 + (255 - v) * paper as u32 + 128;
            ((t + (t >> 8)) >> 8) as u8
        };
        [mix(self.ink[0], self.paper[0]), mix(self.ink[1], self.paper[1]), mix(self.ink[2], self.paper[2]), if self.see { tone } else { 255 }]
    }
}

/// The tones of the pixels `x0..x0 + out.len()` of the picture's row `y`. The outermost pixels of
/// the picture have no neighbours on one side: they count as no edge. For a filter in colour
/// `base` takes the brightness under the lines, when it is as long as `out`.
fn tone_row(luma: &Luma, y: usize, x0: usize, out: &mut [u8], base: &mut [u8], look: &Look) {
    let mid = luma.row(y);
    if matches!(look.scene, Scene::Heat | Scene::Glare) {
        // The brightness alone: no neighbours.
        let from = &mid[x0..x0 + out.len()];
        #[cfg_attr(not(target_arch = "aarch64"), allow(unused_mut))]
        let mut i = 0;
        #[cfg(target_arch = "aarch64")]
        while i + 16 <= from.len() {
            // Sixteen bytes read and written at i, inside both.
            unsafe { neon::heat_tone(from.as_ptr().add(i), out.as_mut_ptr().add(i), look) };
            i += 16;
        }
        for (to, luma) in out[i..].iter_mut().zip(&from[i..]) {
            *to = look.heat_tone(*luma);
        }
        return;
    }
    let paint = look.paint.filter(|_| base.len() == out.len());
    let flat = |out: &mut [u8], base: &mut [u8], from: usize| {
        for (i, to) in out.iter_mut().enumerate() {
            *to = look.tone_of(0, mid[x0 + from + i]);
            if let Some(paint) = paint {
                base[from + i] = paint.base(mid[x0 + from + i]);
            }
        }
    };
    if y == 0 || y + 1 >= luma.height || luma.width < 3 {
        flat(out, base, 0);
        return;
    }
    let (up, down) = (luma.row(y - 1), luma.row(y + 1));
    // The pixels that have a neighbour on both sides.
    let len = out.len();
    let lo = usize::from(x0 == 0).min(len);
    let hi = len.min(luma.width - 1 - x0).max(lo);
    flat(&mut out[..lo], base, 0);
    flat(&mut out[hi..], base, hi);
    let mut i = lo;
    #[cfg(target_arch = "aarch64")]
    {
        let soft = if paint.is_some() { base.as_mut_ptr() } else { std::ptr::null_mut() };
        // Sixteen at a time, as long as all sixteen have a right neighbour.
        while i + 16 <= hi {
            // The rows hold `width` pixels and x0 + i + 16 <= width - 1, so the loads at
            // x0 + i - 1, x0 + i and x0 + i + 1 stay inside them; `out` and `base` hold i + 16 bytes.
            unsafe { neon::tone(up.as_ptr().add(x0 + i), mid.as_ptr().add(x0 + i), down.as_ptr().add(x0 + i), out.as_mut_ptr().add(i), soft.wrapping_add(i), look) };
            i += 16;
        }
    }
    while i < hi {
        let (edge, blur) = Look::edge(up, mid, down, x0 + i);
        out[i] = look.tone_of(edge, mid[x0 + i]);
        if let Some(paint) = paint {
            base[i] = paint.base(blur);
        }
        i += 1;
    }
}

/// A row of a filter in colour: the tones and the brightness under them, with the colour of the
/// picture's row (`colour`, the pair of pixel x at x & !1), as pixels each `times` wide.
fn paint_row(line: &[u8], base: &[u8], colour: &[u8], x0: usize, row: &mut [u8], times: usize, ink: [u8; 3], paint: &Paint) {
    let one = |i: usize, row: &mut [u8]| {
        let at = (x0 + i) & !1;
        let pixel = paint.pixel(base[i], line[i], colour[at], colour[at + 1], ink);
        let to = &mut row[i * 4 * times..][..4 * times];
        to[..4].copy_from_slice(&pixel);
        if times == 2 {
            to[4..].copy_from_slice(&pixel);
        }
    };
    #[cfg_attr(not(target_arch = "aarch64"), allow(unused_mut))]
    let mut i = 0;
    #[cfg(target_arch = "aarch64")]
    {
        // Sixteen at a time from a pixel that begins a pair of colour.
        if (x0 + i) % 2 == 1 && i < line.len() {
            one(i, row);
            i += 1;
        }
        while i + 16 <= line.len() {
            // Sixteen bytes are read from the tones and the brightness at i and from the colour at
            // x0 + i, which holds the picture's width rounded up to pairs; 64 x times bytes are written.
            unsafe { neon::paint(line.as_ptr().add(i), base.as_ptr().add(i), colour.as_ptr().add(x0 + i), row.as_mut_ptr().add(i * 4 * times), times == 2, ink, paint) };
            i += 16;
        }
    }
    while i < line.len() {
        one(i, row);
        i += 1;
    }
}

/// A row of tones as pixels, each `times` wide (1 or 2): `line.len() * times` pixels into `row`.
fn pixel_row(line: &[u8], row: &mut [u8], times: usize, look: &Look) {
    #[cfg_attr(not(target_arch = "aarch64"), allow(unused_mut))]
    let mut i = 0;
    #[cfg(target_arch = "aarch64")]
    {
        while i + 16 <= line.len() {
            // Sixteen tones are read at i and 64 x times bytes written at i x 4 x times, inside both.
            unsafe { neon::pixels(line.as_ptr().add(i), row.as_mut_ptr().add(i * 4 * times), times == 2, look) };
            i += 16;
        }
    }
    for (tone, to) in line[i..].iter().zip(row[i * 4 * times..].chunks_exact_mut(4 * times)) {
        let pixel = look.pixel(*tone);
        to[..4].copy_from_slice(&pixel);
        if times == 2 {
            to[4..].copy_from_slice(&pixel);
        }
    }
}

/// Which byte of a row each byte of another row takes: how a stream of any size takes the
/// nearest tone. Eight at a time with a table where the eight lie within sixteen bytes, which
/// they do down to half the size; one at a time takes several times as long.
struct Gather {
    at: Vec<u32>,
    /// For every eight: where the sixteen bytes start and which of them are taken. None when
    /// they lie further apart.
    #[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
    eights: Vec<Option<(u32, [u8; 8])>>,
}

impl Gather {
    fn new(count: usize, at: impl Fn(usize) -> usize) -> Gather {
        let at: Vec<u32> = (0..count).map(|n| at(n) as u32).collect();
        let eights = at
            .chunks_exact(8)
            .map(|eight| {
                let first = *eight.iter().min()?;
                let mut which = [0u8; 8];
                for (to, from) in which.iter_mut().zip(eight) {
                    *to = u8::try_from(from - first).ok().filter(|n| *n < 16)?;
                }
                Some((first, which))
            })
            .collect();
        Gather { at, eights }
    }

    /// One byte at a time: what [`Gather::run`] is compared with.
    fn plain(&self, from: &[u8], out: &mut [u8]) {
        for (to, at) in out.iter_mut().zip(&self.at) {
            *to = from[*at as usize];
        }
    }

    fn run(&self, from: &[u8], out: &mut [u8]) {
        #[cfg(target_arch = "aarch64")]
        {
            let out = &mut out[..self.at.len()];
            for ((to, at), eight) in out.chunks_exact_mut(8).zip(self.at.chunks_exact(8)).zip(&self.eights) {
                match eight {
                    // Sixteen bytes are read from `first`, inside `from`, and eight written.
                    Some((first, which)) if *first as usize + 16 <= from.len() => unsafe { neon::gather(from.as_ptr().add(*first as usize), which, to.as_mut_ptr()) },
                    _ => {
                        for (to, at) in to.iter_mut().zip(at) {
                            *to = from[*at as usize];
                        }
                    }
                }
            }
            let done = self.at.len() / 8 * 8;
            for (to, at) in out[done..].iter_mut().zip(&self.at[done..]) {
                *to = from[*at as usize];
            }
        }
        #[cfg(not(target_arch = "aarch64"))]
        self.plain(from, out);
    }
}

/// Runs `rows(first row, part)` over `out` in parts of whole rows, on threads when it is large.
/// A part has a number of rows that `step` divides.
fn share(out: &mut [u8], pitch: usize, height: usize, pixels: usize, step: usize, rows: impl Fn(usize, &mut [u8]) + Sync) {
    if pixels <= SHARE_ABOVE {
        rows(0, out);
        return;
    }
    let each = height.div_ceil(THREADS).next_multiple_of(step);
    std::thread::scope(|scope| {
        let mut parts = out.chunks_mut(each * pitch).enumerate();
        // The first part is worked here, the others on threads of their own.
        let mine = parts.next();
        for (n, part) in parts {
            let rows = &rows;
            scope.spawn(move || rows(n * each, part));
        }
        if let Some((_, part)) = mine {
            rows(0, part);
        }
    });
}

/// Fills a stream's overlay from the picture itself, when the stream is as large as the area
/// of the picture (`times` 1) or exactly twice as large (`times` 2). `out` holds `height` rows,
/// `pitch` bytes apart, of `width` pixels of four bytes; it is only written, front to back.
/// False, and nothing written, when the sizes do not fit.
pub fn direct(luma: &Luma, rect: Rect, times: usize, out: &mut [u8], width: usize, height: usize, pitch: usize, look: &Look) -> bool {
    if !(times == 1 || times == 2) || !luma.whole() || !luma.holds(rect) || rect.width * times != width || rect.height * times != height || pitch < width * 4 || out.len() < pitch * (height - 1) + width * 4 {
        return false;
    }
    share(out, pitch, height, width * height, times, |first, part| {
        // The tones of one row lie in ordinary memory, small enough to stay close to the processor.
        let mut line = vec![0u8; rect.width];
        let mut base = vec![0u8; if look.paint.is_some() { rect.width } else { 0 }];
        // A picture without colour is painted as a grey one.
        let grey = vec![128u8; if look.paint.is_some() { luma.width + 1 } else { 0 }];
        for (i, rows) in part.chunks_mut(pitch * times).enumerate() {
            let y = rect.y + first / times + i;
            tone_row(luma, y, rect.x, &mut line, &mut base, look);
            for row in rows.chunks_mut(pitch) {
                match &look.paint {
                    Some(paint) => paint_row(&line, &base, luma.colour_row(y).unwrap_or(&grey), rect.x, &mut row[..width * 4], times, look.ink, paint),
                    None => pixel_row(&line, &mut row[..width * 4], times, look),
                }
            }
        }
    });
    true
}

/// Fills `out` with the tones of `rect`, one byte per pixel, rows of `rect.width` bytes: for
/// streams of any other size, which take them with [`scaled`]. For a filter in colour every row
/// is followed by the brightness under its lines, and the streams take both with [`painted`].
pub fn tones(luma: &Luma, rect: Rect, out: &mut Vec<u8>, look: &Look) -> Result<(), String> {
    if !luma.whole() {
        return Err(format!("{} bytes in rows of {} are not a picture of {} x {} pixels", luma.data.len(), luma.pitch, luma.width, luma.height));
    }
    if !luma.holds(rect) {
        return Err(format!("The area {rect:?} is not inside the picture of {} x {} pixels", luma.width, luma.height));
    }
    let planes = if look.paint.is_some() { 2 } else { 1 };
    out.resize(rect.width * rect.height * planes, 0);
    share(out, rect.width * planes, rect.height, rect.width * rect.height, 1, |first, part| {
        for (i, row) in part.chunks_exact_mut(rect.width * planes).enumerate() {
            let (line, base) = row.split_at_mut(rect.width);
            tone_row(luma, rect.y + first + i, rect.x, line, base, look);
        }
    });
    Ok(())
}

/// Fills a stream's overlay with a filter in colour from what [`tones`] made of `rect`: each
/// pixel takes the nearest tone and brightness, and the colour of the picture there (one
/// colour for two pixels of a row, as in the picture). `out` as for [`direct`].
pub fn painted(map: &[u8], luma: &Luma, rect: Rect, out: &mut [u8], width: usize, height: usize, pitch: usize, look: &Look) {
    let Some(paint) = &look.paint else { return };
    let (tw, th) = (rect.width, rect.height);
    if !luma.whole() || !luma.holds(rect) || width == 0 || height == 0 || map.len() < tw * th * 2 || pitch < width * 4 || out.len() < pitch * (height - 1) + width * 4 {
        return;
    }
    let nearest = |x: usize| (((2 * x + 1) * tw) / (2 * width)).min(tw - 1);
    // The tones and the brightness by the nearest pixel, and for every two pixels the pair of
    // colour of the first one's nearest.
    let across: Option<(Gather, Gather)> = (tw != width).then(|| (Gather::new(width, nearest), Gather::new(width.next_multiple_of(2), |n| ((rect.x + nearest(n & !1)) & !1) + (n & 1))));
    share(out, pitch, height, width * height, 1, |first, part| {
        let grey = vec![128u8; luma.width + 1];
        let (mut line, mut base, mut pairs) = (vec![0u8; width], vec![0u8; width], vec![128u8; width + 1]);
        let mut have = usize::MAX;
        for (i, row) in part.chunks_mut(pitch).enumerate() {
            let from = (((2 * (first + i) + 1) * th) / (2 * height)).min(th - 1);
            let (tones, under) = map[from * tw * 2..][..tw * 2].split_at(tw);
            let colour = luma.colour_row(rect.y + from).unwrap_or(&grey);
            match &across {
                Some(across) => {
                    // A stream taller than the tones shows the same row several times.
                    if from != have {
                        have = from;
                        across.0.run(tones, &mut line);
                        across.0.run(under, &mut base);
                        across.1.run(colour, &mut pairs);
                    }
                    paint_row(&line, &base, &pairs, 0, &mut row[..width * 4], 1, look.ink, paint);
                }
                None => paint_row(tones, under, colour, rect.x, &mut row[..width * 4], 1, look.ink, paint),
            }
        }
    });
}

/// Fills a stream's overlay from tones of another size (`tw` x `th`): each pixel takes the
/// nearest tone. `out` as for [`direct`].
pub fn scaled(tones: &[u8], tw: usize, th: usize, out: &mut [u8], width: usize, height: usize, pitch: usize, look: &Look) {
    if tw == 0 || th == 0 || width == 0 || height == 0 || tones.len() < tw * th || pitch < width * 4 || out.len() < pitch * (height - 1) + width * 4 {
        return;
    }
    // Which tone each pixel of a row shows. None when the widths are the same.
    let across: Option<Gather> = (tw != width).then(|| Gather::new(width, |x| (((2 * x + 1) * tw) / (2 * width)).min(tw - 1)));
    share(out, pitch, height, width * height, 1, |first, part| {
        let mut line = vec![0u8; width];
        let mut have = usize::MAX;
        for (i, row) in part.chunks_mut(pitch).enumerate() {
            let from = (((2 * (first + i) + 1) * th) / (2 * height)).min(th - 1);
            let source = &tones[from * tw..][..tw];
            let line: &[u8] = match &across {
                Some(across) => {
                    // A stream taller than the tones shows the same row several times.
                    if from != have {
                        have = from;
                        across.run(source, &mut line);
                    }
                    &line
                }
                None => source,
            };
            pixel_row(line, &mut row[..width * 4], 1, look);
        }
    });
}

/// One row of the motion look: how much every pixel of the picture's row `y` from `x0` on
/// moves (`line`), and the row softened
/// (`ground`), which is what the next picture is compared with. `first`: there is none before.
fn motion_row(luma: &Luma, y: usize, x0: usize, line: &mut [u8], ground: &mut [u8], first: bool, look: &Look) {
    let mid = luma.row(y);
    let len = line.len();
    let inner = y > 0 && y + 1 < luma.height && luma.width >= 3;
    let (lo, hi) = if inner { (usize::from(x0 == 0).min(len), len.min(luma.width - 1 - x0).max(usize::from(x0 == 0).min(len))) } else { (len, len) };
    let one = |i: usize, soft: u8, line: &mut [u8], ground: &mut [u8]| {
        line[i] = look.motion_of(soft, if first { soft } else { ground[i] });
        ground[i] = soft;
    };
    // The outermost pixels have no neighbours to be softened with.
    for i in (0..lo).chain(hi..len) {
        one(i, mid[x0 + i], line, ground);
    }
    if !inner {
        return;
    }
    let (up, down) = (luma.row(y - 1), luma.row(y + 1));
    let mut i = lo;
    #[cfg(target_arch = "aarch64")]
    while i + 16 <= hi {
        // As in `tone_row`: the loads stay inside the rows, and the two outputs hold i + 16 bytes.
        unsafe { neon::motion(up.as_ptr().add(x0 + i), mid.as_ptr().add(x0 + i), down.as_ptr().add(x0 + i), line.as_mut_ptr().add(i), ground.as_mut_ptr().add(i), first, look) };
        i += 16;
    }
    while i < hi {
        one(i, Look::edge(up, mid, down, x0 + i).1, line, ground);
        i += 1;
    }
}

/// The motion look, first half: compares `rect` of the picture with the picture before, which
/// is kept in `map`, and keeps what [`moved`] shows. Nothing is carried further than one
/// picture: what stops moving is still at once. `first` says there is no picture before; a
/// `map` of another size says the same. Once per picture, whatever the number of streams.
pub fn moving(luma: &Luma, rect: Rect, map: &mut Vec<u8>, first: bool, look: &Look) -> Result<(), String> {
    if !luma.whole() || !luma.holds(rect) {
        return Err(format!("The area {rect:?} is not inside a picture of {} x {} pixels in {} bytes", luma.width, luma.height, luma.data.len()));
    }
    let width = rect.width;
    let first = first || map.len() != width * rect.height * 2;
    map.resize(width * rect.height * 2, 0);
    share(map, width * 2, rect.height, width * rect.height, 1, |from, part| {
        for (i, row) in part.chunks_exact_mut(width * 2).enumerate() {
            let (line, ground) = row.split_at_mut(width);
            motion_row(luma, rect.y + from + i, rect.x, line, ground, first, look);
        }
    });
    Ok(())
}

/// The motion look, second half: fills a stream's overlay from what [`moving`] kept of an area
/// of `tw` x `th` pixels, each pixel from the nearest. `out` as for [`direct`].
pub fn moved(map: &[u8], tw: usize, th: usize, out: &mut [u8], width: usize, height: usize, pitch: usize) {
    if tw == 0 || th == 0 || width == 0 || height == 0 || map.len() < tw * th * 2 || pitch < width * 4 || out.len() < pitch * (height - 1) + width * 4 {
        return;
    }
    let across: Option<Gather> = (tw != width).then(|| Gather::new(width, |x| (((2 * x + 1) * tw) / (2 * width)).min(tw - 1)));
    share(out, pitch, height, width * height, 1, |first, part| {
        let mut line = vec![0u8; width];
        let mut have = usize::MAX;
        for (i, row) in part.chunks_mut(pitch).enumerate() {
            let from = (((2 * (first + i) + 1) * th) / (2 * height)).min(th - 1);
            let tones = &map[from * tw * 2..][..tw];
            let tones: &[u8] = match &across {
                Some(across) => {
                    if from != have {
                        have = from;
                        across.run(tones, &mut line);
                    }
                    &line
                }
                None => tones,
            };
            #[cfg_attr(not(target_arch = "aarch64"), allow(unused_mut))]
            let mut i = 0;
            #[cfg(target_arch = "aarch64")]
            while i + 16 <= width {
                // Sixteen bytes read at i, 64 written at i x 4, inside the row.
                unsafe { neon::moved(tones.as_ptr().add(i), row.as_mut_ptr().add(i * 4)) };
                i += 16;
            }
            for (tone, to) in tones[i..].iter().zip(row[i * 4..width * 4].chunks_exact_mut(4)) {
                to.copy_from_slice(&Look::motion_pixel(*tone));
            }
        }
    });
}

/// What lies over a head.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mask {
    /// A few pieces of its colour, running into each other.
    Blur,
    /// The same pieces as squares.
    Pixels,
    /// An emoji that is the head's own.
    Emoji,
    /// One of the user's own pictures. An emoji while there is none.
    Custom,
    /// The face stays, and wears glasses, a hat or a moustache.
    Glasses,
    Hat,
    Moustache,
    /// Its edges, white on black.
    Edges,
}

/// A drawn picture: pixels in the overlay's own form (blue, green, red, cover; the colours
/// already multiplied by the cover).
#[derive(Debug, Clone, PartialEq)]
pub struct Sprite {
    pub pixels: std::sync::Arc<Vec<[u8; 4]>>,
    pub width: usize,
    pub height: usize,
}

/// A head as the detector found it: its rectangle (left, top, right, bottom), its eyes (the
/// left one in the picture first), the tip of its nose and the corners of its mouth, all in
/// fractions of the picture; and a number of its own that chooses what it wears.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Head {
    pub at: [f32; 4],
    pub points: [[f32; 2]; 5],
    pub mark: u8,
}

impl Head {
    /// A head of which only the rectangle is known: the points where a face that looks into
    /// the camera has them.
    #[cfg(test)]
    pub fn plain(at: [f32; 4]) -> Head {
        let (w, h) = (at[2] - at[0], at[3] - at[1]);
        let point = |x: f32, y: f32| [at[0] + w * x, at[1] + h * y];
        Head { at, points: [point(0.3, 0.4), point(0.7, 0.4), point(0.5, 0.6), point(0.35, 0.8), point(0.65, 0.8)], mark: 0 }
    }
}

/// A sprite on the picture: its middle in fractions of the picture, half its width as a
/// fraction of the picture's width, and how far it is turned.
#[derive(Debug, Clone, PartialEq)]
pub struct Stamp {
    sprite: Sprite,
    centre: [f32; 2],
    half: f32,
    turn: f32,
}

impl Stamp {
    /// What this head wears for a mask, in a picture of `width` x `height` pixels. `at` is the
    /// head's rectangle with the margin around it. Glasses lie on the eyes, a moustache under
    /// the nose, a hat above the eyes, and all of them turn with the line of the eyes.
    fn of(mask: Mask, head: &Head, at: &[f32; 4], size: f32, width: f32, height: f32, pictures: &[Sprite]) -> Option<Stamp> {
        let all = crate::stickers::all();
        let pick = |set: &[Sprite]| (!set.is_empty()).then(|| set[head.mark as usize % set.len()].clone());
        let pixels = |p: [f32; 2]| [p[0] * width, p[1] * height];
        let between = |a: [f32; 2], b: [f32; 2], by: f32| [a[0] + (b[0] - a[0]) * by, a[1] + (b[1] - a[1]) * by];
        let (left, right, nose) = (pixels(head.points[0]), pixels(head.points[1]), pixels(head.points[2]));
        let mouth = between(pixels(head.points[3]), pixels(head.points[4]), 0.5);
        let (ex, ey) = (right[0] - left[0], right[1] - left[1]);
        let apart = (ex * ex + ey * ey).sqrt();
        let whole = ([(at[0] + at[2]) / 2.0 * width, (at[1] + at[3]) / 2.0 * height], ((at[2] - at[0]) * width).max((at[3] - at[1]) * height) / 2.0);
        if !(apart >= 1.0) {
            // No line between the eyes to turn with. What covers the head covers it upright;
            // what sits on the eyes, the nose or the hair has no place.
            let sprite = match mask {
                Mask::Custom if !pictures.is_empty() => pick(pictures)?,
                Mask::Emoji | Mask::Custom => pick(&all.emoji)?,
                _ => return None,
            };
            return Some(Stamp { sprite, centre: [whole.0[0] / width, whole.0[1] / height], half: whole.1 / width, turn: 0.0 });
        }
        let eyes = between(left, right, 0.5);
        // Towards the top of the head.
        let up = [ey / apart, -ex / apart];
        // A head turned to the side shows its eyes close together: the size then comes from
        // how wide the face is.
        let apart = apart.max((head.at[2] - head.at[0]).clamp(0.0, 1.0) * width * 0.38);
        let (sprite, centre, half) = match mask {
            Mask::Glasses => (pick(&all.glasses)?, eyes, apart * size),
            Mask::Moustache => (pick(&all.moustaches)?, between(nose, mouth, 0.55), apart * 0.8 * size),
            // A larger hat still sits on the head: its middle goes up with its size.
            Mask::Hat => (pick(&all.hats)?, [eyes[0] + up[0] * apart * (0.7 + 1.1 * size), eyes[1] + up[1] * apart * (0.7 + 1.1 * size)], apart * 1.5 * size),
            Mask::Custom if !pictures.is_empty() => (pick(pictures)?, whole.0, whole.1),
            _ => (pick(&all.emoji)?, whole.0, whole.1),
        };
        Some(Stamp { sprite, centre: [centre[0] / width, centre[1] / height], half: half / width, turn: ey.atan2(ex) })
    }
}

/// A place of the picture to hide, and the few pieces of colour that are shown instead of it.
#[derive(Debug, Clone, PartialEq)]
pub struct Patch {
    /// Left, top, right, bottom in fractions of the picture. It may reach beyond the picture.
    at: [f32; 4],
    /// The pieces across and down, and of each its brightness and colour (y, cb, cr).
    across: usize,
    down: usize,
    cells: Vec<[f32; 3]>,
    smooth: bool,
    /// The picture that lies over it or on it, when one does.
    stamp: Option<Stamp>,
    /// Its edges, `across` x `down` tones, when they are what is shown.
    tones: Vec<u8>,
}

/// The face filter, first half: for every head (left, top, right, bottom in fractions of the
/// picture) the place to hide, which is the head and a margin around it, and what the picture
/// is there as a few pieces of colour. Nothing finer than a piece is kept, so nothing finer
/// can be shown. Once per picture, whatever the number of streams.
/// `pictures` are the user's own, for the mask that shows them.
pub fn patches(luma: &Luma, heads: &[Head], pictures: &[Sprite], look: &Look, out: &mut Vec<Patch>) {
    out.clear();
    let Scene::Faces { cells, margin, size, mask } = look.scene else { return };
    let smooth = mask == Mask::Blur;
    if !luma.whole() {
        return;
    }
    let (width, height) = (luma.width as f32, luma.height as f32);
    let grey = vec![128u8; luma.width + 1];
    for face in heads {
        let head = &face.at;
        let (w, h) = (head[2] - head[0], head[3] - head[1]);
        if !(w > 0.0 && h > 0.0 && w <= 1.0 && h <= 1.0) {
            continue;
        }
        let (mx, my) = (w * margin as f32 / 100.0, h * margin as f32 / 100.0);
        let at = [head[0] - mx, head[1] - my, head[2] + mx, head[3] + my];
        if mask == Mask::Edges {
            // The edges of the place, at most 240 across: a point for every few pixels.
            let (pw, ph) = ((at[2] - at[0]) * width, (at[3] - at[1]) * height);
            let across = (pw as usize).clamp(2, 240);
            let down = ((ph * across as f32 / pw) as usize).clamp(2, 480);
            let step = (pw / across as f32).max(1.0);
            // Where the points and their neighbours lie, worked out once: the rest is whole numbers.
            let column = |x: f32| (x as isize).clamp(0, luma.width as isize - 1) as usize;
            let line = |y: f32| (y as isize).clamp(0, luma.height as isize - 1) as usize;
            let columns: Vec<[usize; 3]> = (0..across).map(|i| (at[0] + (at[2] - at[0]) * (i as f32 + 0.5) / across as f32) * width).map(|x| [column(x - step), column(x), column(x + step)]).collect();
            let mut tones = Vec::with_capacity(across * down);
            for j in 0..down {
                let y = (at[1] + (at[3] - at[1]) * (j as f32 + 0.5) / down as f32) * height;
                let (up, mid, low) = (luma.row(line(y - step)), luma.row(line(y)), luma.row(line(y + step)));
                for [l, m, r] in &columns {
                    let p = |row: &[u8], at: &usize| row[*at] as i32;
                    let gx = p(up, r) + 2 * p(mid, r) + p(low, r) - p(up, l) - 2 * p(mid, l) - p(low, l);
                    let gy = p(low, l) + 2 * p(low, m) + p(low, r) - p(up, l) - 2 * p(up, m) - p(up, r);
                    tones.push(((gx.abs() + gy.abs() - 24).max(0) * 3 / 2).min(255) as u8);
                }
            }
            out.push(Patch { at, across, down, cells: Vec::new(), smooth, stamp: None, tones });
            continue;
        }
        if matches!(mask, Mask::Emoji | Mask::Custom | Mask::Glasses | Mask::Hat | Mask::Moustache) {
            if let Some(stamp) = Stamp::of(mask, face, &at, size as f32 / 100.0, width, height, pictures) {
                out.push(Patch { at, across: 1, down: 1, cells: Vec::new(), smooth, stamp: Some(stamp), tones: Vec::new() });
            }
            continue;
        }
        let across = cells as usize;
        // Pieces that are square in the picture.
        let down = ((across as f32 * (at[3] - at[1]) * height / ((at[2] - at[0]) * width)).round() as usize).clamp(1, 64);
        let mut made = Vec::with_capacity(across * down);
        for j in 0..down {
            for i in 0..across {
                // The pixels of the piece, as far as they lie in the picture; at least one.
                let edge = |n: usize, of: usize, from: f32, to: f32, size: f32, most: usize| (((from + (to - from) * n as f32 / of as f32) * size) as isize).clamp(0, most as isize) as usize;
                let (x0, x1) = (edge(i, across, at[0], at[2], width, luma.width - 1), edge(i + 1, across, at[0], at[2], width, luma.width));
                let (y0, y1) = (edge(j, down, at[1], at[3], height, luma.height - 1), edge(j + 1, down, at[1], at[3], height, luma.height));
                let (x1, y1) = (x1.max(x0 + 1), y1.max(y0 + 1));
                // A handful of pixels of it say what it is like.
                let (step_x, step_y) = (((x1 - x0) / 6).max(1), ((y1 - y0) / 6).max(1));
                let (mut sum, mut count) = ([0u32; 3], 0u32);
                for y in (y0..y1).step_by(step_y) {
                    let (row, colour) = (luma.row(y), luma.colour_row(y).unwrap_or(&grey));
                    for x in (x0..x1).step_by(step_x) {
                        sum[0] += row[x] as u32;
                        sum[1] += colour[x & !1] as u32;
                        sum[2] += colour[x | 1] as u32;
                        count += 1;
                    }
                }
                made.push(sum.map(|s| s as f32 / count as f32));
            }
        }
        out.push(Patch { at, across, down, cells: made, smooth, stamp: None, tones: Vec::new() });
    }
}

/// The face filter, second half: fills a stream's overlay, which lies over `area` (x, y, width,
/// height in fractions of the picture), with nothing at all, and with the pieces of colour in
/// an ellipse over every place to hide. `out` as for [`direct`].
pub fn hidden(patches: &[Patch], area: [f64; 4], out: &mut [u8], width: usize, height: usize, pitch: usize) {
    if width == 0 || height == 0 || pitch < width * 4 || out.len() < pitch * (height - 1) + width * 4 || !(area[2] > 0.0 && area[3] > 0.0) {
        return;
    }
    // Nothing anywhere first: on the four cores, since it is all of the overlay.
    share(out, pitch, height, width * height, 1, |_, part| {
        for row in part.chunks_mut(pitch) {
            let pixels = (width * 4).min(row.len());
            row[..pixels].fill(0);
        }
    });
    for patch in patches {
        // The place in the pixels of this overlay.
        let to_x = |f: f32| (f as f64 - area[0]) / area[2] * width as f64;
        let to_y = |f: f32| (f as f64 - area[1]) / area[3] * height as f64;
        let (left, top, right, bottom) = (to_x(patch.at[0]), to_y(patch.at[1]), to_x(patch.at[2]), to_y(patch.at[3]));
        let (cx, cy, rx, ry) = ((left + right) / 2.0, (top + bottom) / 2.0, (right - left) / 2.0, (bottom - top) / 2.0);
        if !(rx > 0.0 && ry > 0.0) {
            continue;
        }
        let whole = |v: f64, most: usize| v.clamp(0.0, most as f64) as usize;
        if let Some(stamp) = &patch.stamp {
            // Overlay pixels for the width of the whole picture; a pixel is as wide as high.
            let scale = width as f64 / area[2];
            let (sprite, middle) = (&stamp.sprite, [to_x(stamp.centre[0]), to_y(stamp.centre[1])]);
            let half_w = stamp.half as f64 * scale;
            let half_h = half_w * sprite.height as f64 / sprite.width as f64;
            if !(half_w >= 0.5) || sprite.pixels.len() < sprite.width * sprite.height {
                continue;
            }
            let (sin, cos) = (stamp.turn as f64).sin_cos();
            let reach = half_w.hypot(half_h);
            let (first, last) = (whole((middle[0] - reach).floor(), width), whole((middle[0] + reach).ceil(), width));
            // Across a row the place in the sticker, which may be turned, moves by the same
            // step from pixel to pixel: in pixels of the sticker, from its corner.
            let (sw, sh) = (sprite.width as f32, sprite.height as f32);
            let (step_u, step_v) = ((cos / half_w) as f32 * sw / 2.0, (-sin / half_h) as f32 * sh / 2.0);
            for y in whole((middle[1] - reach).floor(), height)..whole((middle[1] + reach).ceil(), height) {
                let (dx, dy) = (first as f64 + 0.5 - middle[0], y as f64 + 0.5 - middle[1]);
                let mut u = (((dx * cos + dy * sin) / half_w + 1.0) / 2.0) as f32 * sw;
                let mut v = (((dy * cos - dx * sin) / half_h + 1.0) / 2.0) as f32 * sh;
                let row = &mut out[y * pitch..][..width * 4];
                for x in first..last {
                    let (pu, pv) = (u, v);
                    u += step_u;
                    v += step_v;
                    if !(pu >= 0.0 && pu < sw && pv >= 0.0 && pv < sh) {
                        continue;
                    }
                    let pixel = sprite.pixels[pv as usize * sprite.width + pu as usize];
                    // Written, never read back: the overlay is device memory. The colours are
                    // multiplied by alpha already, so a soft edge or glass lies right on the
                    // camera's picture; where two stickers meet, the later one wins.
                    if pixel[3] > 0 {
                        row[x * 4..x * 4 + 4].copy_from_slice(&pixel);
                    }
                }
            }
            continue;
        }
        // The rows of the place, worked on the four cores when it is large: `rows(y, row)` fills one.
        let (first_y, last_y) = (whole(top.floor(), height), whole(bottom.ceil(), height));
        let (first_x, last_x) = (whole(left.floor(), width), whole(right.ceil(), width));
        if first_y >= last_y || first_x >= last_x {
            continue;
        }
        // From where to where the oval reaches in the row `y`, when it does.
        let reach = |y: usize| {
            let dy = (y as f64 + 0.5 - cy) / ry;
            (dy * dy < 1.0).then(|| {
                let half = (1.0 - dy * dy).sqrt() * rx;
                (whole((cx - half).round(), width).max(first_x), whole((cx + half).round(), width).min(last_x))
            })
        };
        let mut each = |rows: &(dyn Fn(usize, &mut [u8]) + Sync)| {
            let end = (last_y * pitch).min(out.len());
            share(&mut out[first_y * pitch..end], pitch, last_y - first_y, (last_x - first_x) * (last_y - first_y), 1, |first, part| {
                for (n, row) in part.chunks_mut(pitch).enumerate().take_while(|(n, _)| first + n < last_y - first_y) {
                    rows(first_y + first + n, &mut row[..width * 4]);
                }
            });
        };
        if !patch.tones.is_empty() {
            // Which tone a column takes, once for all rows.
            let columns: Vec<u32> = (first_x..last_x).map(|x| (((x as f64 + 0.5 - left) / (right - left) * patch.across as f64) as usize).min(patch.across - 1) as u32).collect();
            each(&|y, row| {
                let Some((from, to)) = reach(y) else { return };
                let tones = &patch.tones[(((y as f64 + 0.5 - top) / (bottom - top) * patch.down as f64) as usize).min(patch.down - 1) * patch.across..][..patch.across];
                for (pixel, column) in row[from * 4..to.max(from) * 4].chunks_exact_mut(4).zip(&columns[from - first_x..]) {
                    let tone = tones[*column as usize];
                    pixel.copy_from_slice(&[tone, tone, tone, 255]);
                }
            });
            continue;
        }
        // Which piece a pixel lies in, and how far towards the next one.
        let piece = |at: f64, from: f64, size: f64, count: usize| {
            let p = ((at + 0.5 - from) / size * count as f64 - 0.5).clamp(0.0, (count - 1) as f64);
            let first = (p as usize).min(count - 1);
            (first, (first + 1).min(count - 1), if patch.smooth { (p - first as f64) as f32 } else { f32::from(p - first as f64 >= 0.5) })
        };
        let columns: Vec<(usize, usize, f32)> = (first_x..last_x).map(|x| piece(x as f64, left, right - left, patch.across)).collect();
        each(&|y, row| {
            let Some((from, to)) = reach(y) else { return };
            // The pieces above and below run into each other first: one row of colours for this row.
            let (upper, lower, down) = piece(y as f64, top, bottom - top, patch.down);
            let mut line = [[0f32; 3]; 32];
            for (i, mixed) in line.iter_mut().enumerate().take(patch.across) {
                let (up, low) = (patch.cells[upper * patch.across + i], patch.cells[lower * patch.across + i]);
                *mixed = [0, 1, 2].map(|n| up[n] + (low[n] - up[n]) * down);
            }
            for (pixel, (a, b, along)) in row[from * 4..to.max(from) * 4].chunks_exact_mut(4).zip(&columns[from - first_x..]) {
                let (a, b) = (line[*a], line[*b]);
                let mix = |n: usize| (a[n] + (b[n] - a[n]) * along) as i32;
                // Brightness and colour to blue, green, red, in sixty-fourths as the camera's
                // pictures are read elsewhere here.
                let (luma, cb, cr) = (mix(0), mix(1) - 128, mix(2) - 128);
                pixel.copy_from_slice(&[(luma + ((cb * 113) >> 6)).clamp(0, 255) as u8, (luma - ((cb * 22 + cr * 46) >> 6)).clamp(0, 255) as u8, (luma + ((cr * 90) >> 6)).clamp(0, 255) as u8, 255]);
            }
        });
    }
}

/// One pixel of the filtered picture, worked out alone: what the fast paths are compared with.
fn plain(luma: &Luma, x: usize, y: usize, look: &Look) -> [u8; 4] {
    let mid = luma.row(y);
    let (edge, blur) = if x == 0 || y == 0 || x + 1 >= luma.width || y + 1 >= luma.height || luma.width < 3 { (0, mid[x]) } else { Look::edge(luma.row(y - 1), mid, luma.row(y + 1), x) };
    let tone = if matches!(look.scene, Scene::Heat | Scene::Glare) { look.heat_tone(mid[x]) } else { look.tone_of(edge, mid[x]) };
    match &look.paint {
        Some(paint) => {
            let (cb, cr) = luma.colour_row(y).map(|c| (c[x & !1], c[x | 1])).unwrap_or((128, 128));
            paint.pixel(paint.base(blur), tone, cb, cr, look.ink)
        }
        None => look.pixel(tone),
    }
}

/// Tries the sixteen-at-a-time paths against one pixel at a time, on the processor the app runs
/// on: the tests of the build run on another one. A sentence when they differ.
pub fn check() -> Result<(), String> {
    let (width, height) = (83usize, 7usize);
    let data: Vec<u8> = (0..width * height).map(|i| ((i * 37 + (i / width) * 91 + i * i % 23 * 11) % 256) as u8).collect();
    let colour: Vec<u8> = (0..84 * 4).map(|i| ((i * 53 + i * i % 17 * 13) % 256) as u8).collect();
    let luma = Luma { data: &data, pitch: width, width, height, chroma: Some(Chroma { data: &colour, pitch: 84 }) };
    let looks = [
        Look::bytes(5, 48, false, [255, 255, 255], [0, 0, 0], false),
        Look::bytes(3, 30, false, [0, 0, 0], [255, 255, 255], false),
        Look::bytes(2, 40, true, [46, 46, 46], [245, 245, 245], false),
        Look::bytes(0, 160, false, [26, 184, 255], [200, 240, 255], false),
        Look::bytes(9, 16, true, [89, 255, 51], [0, 0, 0], true),
        Look::bytes(2, 48, false, [0, 0, 0], [0, 0, 0], false).with(Paint::CARTOON),
        Look::bytes(1, 24, false, [46, 61, 89], [0, 0, 0], false).with(Paint::GHIBLI),
        Look::bytes(5, 48, false, [255, 255, 255], [0, 0, 0], false).heat(),
    ];
    // The motion look: three pictures, the fast way against one pixel at a time.
    let look = Look::bytes(2, 48, false, [0; 3], [0; 3], false).motion();
    let rect = Rect { x: 1, y: 0, width: width - 1, height };
    let (mut map, mut ground) = (Vec::new(), vec![0u8; rect.width * rect.height]);
    for round in 0..3usize {
        let moved_on: Vec<u8> = data.iter().enumerate().map(|(i, v)| v.wrapping_add((i * round % 7 * 9) as u8)).collect();
        let now = Luma { data: &moved_on, chroma: None, ..luma };
        moving(&now, rect, &mut map, round == 0, &look)?;
        let mut out = vec![0u8; rect.width * 4 * rect.height];
        moved(&map, rect.width, rect.height, &mut out, rect.width, rect.height, rect.width * 4);
        for y in 0..rect.height {
            for x in 0..rect.width {
                let (px, mid) = (rect.x + x, now.row(y));
                let soft = if px == 0 || y == 0 || px + 1 >= width || y + 1 >= height { mid[px] } else { Look::edge(now.row(y - 1), mid, now.row(y + 1), px).1 };
                let at = y * rect.width + x;
                let tone = look.motion_of(soft, if round == 0 { soft } else { ground[at] });
                ground[at] = soft;
                if out[at * 4..][..4] != Look::motion_pixel(tone) || map[y * rect.width * 2 + rect.width + x] != soft {
                    return Err(format!("The fast path of the motion look differs from the plain one (picture {round}, at {x}, {y})"));
                }
            }
        }
    }
    // Taking the nearest eight at a time: smaller, larger, and too far apart for the table.
    for count in [29usize, 55, 120, 200] {
        let gather = Gather::new(count, |n| ((2 * n + 1) * data.len()) / (2 * count));
        let (mut fast, mut slow) = (vec![0u8; count], vec![0u8; count]);
        gather.run(&data, &mut fast);
        gather.plain(&data, &mut slow);
        if fast != slow {
            return Err(format!("Taking the nearest of {} for {count} differs from the plain way", data.len()));
        }
    }
    for (n, look) in looks.iter().enumerate() {
        // The whole picture, and a part that begins in the middle of a pair of colour.
        for rect in [Rect { x: 0, y: 0, width, height }, Rect { x: 1, y: 1, width: width - 2, height: height - 2 }] {
            for times in [1usize, 2] {
                let (w, h) = (rect.width * times, rect.height * times);
                let mut out = vec![0u8; w * 4 * h];
                if !direct(&luma, rect, times, &mut out, w, h, w * 4, look) {
                    return Err("The filter did not take its own test picture".into());
                }
                for y in 0..h {
                    for x in 0..w {
                        if out[(y * w + x) * 4..][..4] != plain(&luma, rect.x + x / times, rect.y + y / times, look) {
                            return Err(format!("The fast path of the filter differs from the plain one (look {n}, x{times}, at {x}, {y} of {rect:?})"));
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

/// The same sums as [`Look::tone`] and [`Look::pixel`], sixteen pixels at a time.
#[cfg(target_arch = "aarch64")]
mod neon {
    use super::{Look, Paint, Scene, Way};
    use core::arch::aarch64::*;

    /// (a * b + 128) / 255 rounded, for bytes: at most 65025 + 128 before the division.
    #[inline(always)]
    unsafe fn over255(t: uint16x8_t) -> uint8x8_t {
        let t = vaddq_u16(t, vdupq_n_u16(128));
        vshrn_n_u16::<8>(vsraq_n_u16::<8>(t, t))
    }

    /// Sixteen tones. The pointers are at the first pixel in the row above, the row itself and
    /// the row below; one byte before and sixteen after each must be readable. For a filter in
    /// colour `base` takes the brightness under the lines, unless it is null.
    #[inline(always)]
    pub unsafe fn tone(up: *const u8, mid: *const u8, down: *const u8, out: *mut u8, base: *mut u8, look: &Look) {
        let (tl, t, tr) = (vld1q_u8(up.sub(1)), vld1q_u8(up), vld1q_u8(up.add(1)));
        let (l, r) = (vld1q_u8(mid.sub(1)), vld1q_u8(mid.add(1)));
        let (bl, b, br) = (vld1q_u8(down.sub(1)), vld1q_u8(down), vld1q_u8(down.add(1)));
        // (a + 2 m + b) / 4 in bytes: the half of a and b, then the rounded half of that and m.
        let left = vrhaddq_u8(vhaddq_u8(tl, bl), l);
        let right = vrhaddq_u8(vhaddq_u8(tr, br), r);
        let above = vrhaddq_u8(vhaddq_u8(tl, tr), t);
        let below = vrhaddq_u8(vhaddq_u8(bl, br), b);
        let edge = vqaddq_u8(vabdq_u8(right, left), vabdq_u8(below, above));
        let rest = vqsubq_u8(edge, vdupq_n_u8(look.least));
        let gain = vdup_n_u8(look.gain);
        // A quarter of at most 255 x 255, and 255 at most as a byte.
        let mut v = vcombine_u8(vqshrn_n_u16::<2>(vmull_u8(vget_low_u8(rest), gain)), vqshrn_n_u16::<2>(vmull_u8(vget_high_u8(rest), gain)));
        if look.pencil {
            let shade = vmvnq_u8(vshrq_n_u8::<2>(vmvnq_u8(vld1q_u8(mid))));
            let rest = vmvnq_u8(v);
            v = vmvnq_u8(vcombine_u8(over255(vmull_u8(vget_low_u8(shade), vget_low_u8(rest))), over255(vmull_u8(vget_high_u8(shade), vget_high_u8(rest)))));
        }
        vst1q_u8(out, v);
        if let (Some(paint), false) = (&look.paint, base.is_null()) {
            let blur = vrhaddq_u8(vrhaddq_u8(left, right), vrhaddq_u8(above, below));
            let banded = vorrq_u8(vandq_u8(blur, vdupq_n_u8(paint.mask)), vdupq_n_u8(paint.half));
            let mut y = vrhaddq_u8(banded, blur);
            if paint.lift != 0 {
                y = vqaddq_u8(vsubq_u8(y, vshrq_n_u8::<2>(y)), vdupq_n_u8(paint.lift));
            }
            vst1q_u8(base, y);
        }
    }

    /// Sixteen pixels of a filter in colour, or thirty-two when each is written twice: the
    /// brightness under the lines, the eight pairs of colour that belong to it, and the lines.
    #[inline(always)]
    pub unsafe fn paint(line: *const u8, base: *const u8, colour: *const u8, row: *mut u8, twice: bool, ink: [u8; 3], paint: &Paint) {
        let tone = vld1q_u8(line);
        let y = vld1q_u8(base);
        let pairs = vld1q_u8(colour);
        // cb and cr around nothing, eight of each: at most 128 + the bias, times at most 170.
        let around = |c: uint8x16_t, bias: i16| vaddq_s16(vreinterpretq_s16_u16(vmovl_u8(vget_low_u8(c))), vdupq_n_s16(bias - 128));
        let (cb, cr) = (around(vuzp1q_u8(pairs, pairs), paint.bias[0]), around(vuzp2q_u8(pairs, pairs), paint.bias[1]));
        let red = vshrq_n_s16::<6>(vmulq_n_s16(cr, paint.k[0]));
        let green = vshrq_n_s16::<6>(vaddq_s16(vmulq_n_s16(cb, paint.k[1]), vmulq_n_s16(cr, paint.k[2])));
        let blue = vshrq_n_s16::<6>(vmulq_n_s16(cb, paint.k[3]));
        let (low, high) = (vreinterpretq_s16_u16(vmovl_u8(vget_low_u8(y))), vreinterpretq_s16_u16(vmovl_u8(vget_high_u8(y))));
        // Every pair of colour belongs to two pixels.
        let more = |d: int16x8_t| vcombine_u8(vqmovun_s16(vaddq_s16(low, vzip1q_s16(d, d))), vqmovun_s16(vaddq_s16(high, vzip2q_s16(d, d))));
        let less = |d: int16x8_t| vcombine_u8(vqmovun_s16(vsubq_s16(low, vzip1q_s16(d, d))), vqmovun_s16(vsubq_s16(high, vzip2q_s16(d, d))));
        let lined = |c: uint8x16_t, ink: u8| vmaxq_u8(vqsubq_u8(c, tone), vminq_u8(c, vdupq_n_u8(ink)));
        store(lined(more(blue), ink[0]), lined(less(green), ink[1]), lined(more(red), ink[2]), vdupq_n_u8(255), row, twice);
    }

    /// Sixteen tones of the heat look from sixteen pixels' brightness.
    #[inline(always)]
    pub unsafe fn heat_tone(from: *const u8, out: *mut u8, look: &Look) {
        let rest = vqsubq_u8(vld1q_u8(from), vdupq_n_u8(look.least.saturating_mul(4)));
        let gain = vdup_n_u8(look.heat_gain());
        vst1q_u8(out, vcombine_u8(vqshrn_n_u16::<4>(vmull_u8(vget_low_u8(rest), gain)), vqshrn_n_u16::<4>(vmull_u8(vget_high_u8(rest), gain))));
    }

    /// Sixteen pixels of the motion look: see `motion_row`. The pointers as for [`tone`].
    #[inline(always)]
    pub unsafe fn motion(up: *const u8, mid: *const u8, down: *const u8, line: *mut u8, ground: *mut u8, first: bool, look: &Look) {
        let (tl, t, tr) = (vld1q_u8(up.sub(1)), vld1q_u8(up), vld1q_u8(up.add(1)));
        let (l, r) = (vld1q_u8(mid.sub(1)), vld1q_u8(mid.add(1)));
        let (bl, b, br) = (vld1q_u8(down.sub(1)), vld1q_u8(down), vld1q_u8(down.add(1)));
        let left = vrhaddq_u8(vhaddq_u8(tl, bl), l);
        let right = vrhaddq_u8(vhaddq_u8(tr, br), r);
        let above = vrhaddq_u8(vhaddq_u8(tl, tr), t);
        let below = vrhaddq_u8(vhaddq_u8(bl, br), b);
        let soft = vrhaddq_u8(vrhaddq_u8(left, right), vrhaddq_u8(above, below));
        let was = if first { soft } else { vld1q_u8(ground) };
        let rest = vqsubq_u8(vabdq_u8(soft, was), vdupq_n_u8(look.least.saturating_mul(2)));
        let gain = vdup_n_u8(look.gain);
        vst1q_u8(line, vcombine_u8(vqshrn_n_u16::<2>(vmull_u8(vget_low_u8(rest), gain)), vqshrn_n_u16::<2>(vmull_u8(vget_high_u8(rest), gain))));
        vst1q_u8(ground, soft);
    }

    /// Sixteen pixels of the motion look from their tones: black, and the less of it the more moves.
    #[inline(always)]
    pub unsafe fn moved(line: *const u8, row: *mut u8) {
        let black = vdupq_n_u8(0);
        store(black, black, black, vmvnq_u8(vld1q_u8(line)), row, false);
    }

    /// Sixteen tones as sixteen pixels, or as thirty-two when each is written twice.
    #[inline(always)]
    pub unsafe fn pixels(line: *const u8, row: *mut u8, twice: bool, look: &Look) {
        let v = vld1q_u8(line);
        if look.scene == Scene::Heat {
            // The scale of colours, as `Look::heat_pixel` makes it.
            let twofold = |x: uint8x16_t| vqaddq_u8(x, x);
            let red = vqsubq_u8(v, vdupq_n_u8(32));
            let red = vqaddq_u8(twofold(red), red);
            let green = twofold(vqsubq_u8(v, vdupq_n_u8(112)));
            let blue = vmaxq_u8(vminq_u8(twofold(twofold(v)), twofold(vqsubq_u8(vdupq_n_u8(160), v))), twofold(twofold(vqsubq_u8(v, vdupq_n_u8(208)))));
            store(blue, green, red, vdupq_n_u8(255), row, twice);
            return;
        }
        let rest = vmvnq_u8(v);
        let mix = |ink: u8, paper: u8| {
            let (ink, paper) = (vdup_n_u8(ink), vdup_n_u8(paper));
            let half = |v: uint8x8_t, rest: uint8x8_t| over255(vmlal_u8(vmull_u8(v, ink), rest, paper));
            vcombine_u8(half(vget_low_u8(v), vget_low_u8(rest)), half(vget_high_u8(v), vget_high_u8(rest)))
        };
        let (b, g, r) = match look.way {
            Way::Same => (v, v, v),
            Way::Inverse => (rest, rest, rest),
            Way::Grey => {
                let grey = mix(look.ink[0], look.paper[0]);
                (grey, grey, grey)
            }
            Way::Full => (mix(look.ink[0], look.paper[0]), mix(look.ink[1], look.paper[1]), mix(look.ink[2], look.paper[2])),
        };
        store(b, g, r, if look.see { v } else { vdupq_n_u8(255) }, row, twice);
    }

    /// Eight bytes out of sixteen, by their places.
    #[inline(always)]
    pub unsafe fn gather(from: *const u8, which: &[u8; 8], to: *mut u8) {
        vst1_u8(to, vqtbl1_u8(vld1q_u8(from), vld1_u8(which.as_ptr())));
    }

    /// Sixteen pixels of four bytes, or each of them twice. Woven by hand: the one instruction
    /// that stores four vectors interleaved is slow on a Cortex-A53.
    #[inline(always)]
    unsafe fn store(b: uint8x16_t, g: uint8x16_t, r: uint8x16_t, a: uint8x16_t, row: *mut u8, twice: bool) {
        let (bg_low, bg_high) = (vreinterpretq_u16_u8(vzip1q_u8(b, g)), vreinterpretq_u16_u8(vzip2q_u8(b, g)));
        let (ra_low, ra_high) = (vreinterpretq_u16_u8(vzip1q_u8(r, a)), vreinterpretq_u16_u8(vzip2q_u8(r, a)));
        let four = [vzip1q_u16(bg_low, ra_low), vzip2q_u16(bg_low, ra_low), vzip1q_u16(bg_high, ra_high), vzip2q_u16(bg_high, ra_high)];
        let row = row as *mut u32;
        if twice {
            for (n, pixels) in four.into_iter().enumerate() {
                let pixels = vreinterpretq_u32_u16(pixels);
                vst1q_u32(row.add(n * 8), vzip1q_u32(pixels, pixels));
                vst1q_u32(row.add(n * 8 + 4), vzip2q_u32(pixels, pixels));
            }
        } else {
            for (n, pixels) in four.into_iter().enumerate() {
                vst1q_u32(row.add(n * 4), vreinterpretq_u32_u16(pixels));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edges() -> Look {
        Look::bytes(5, 48, false, [255, 255, 255], [0, 0, 0], false)
    }
    fn pencil() -> Look {
        Look::bytes(2, 40, true, [60, 50, 40], [240, 248, 250], false)
    }
    fn outline() -> Look {
        Look::bytes(0, 16, false, [0, 255, 0], [9, 9, 9], true)
    }
    /// One of every way a tone becomes a colour.
    fn looks() -> [Look; 8] {
        [edges(), pencil(), outline(), Look::bytes(3, 30, false, [0, 0, 0], [255, 255, 255], false), Look::bytes(3, 30, true, [45, 45, 45], [246, 246, 246], false), Look::bytes(0, 16, false, [255, 255, 255], [0, 0, 0], true), Look::bytes(40, 144, false, [0; 3], [0; 3], true).glare(), Look::bytes(54, 80, false, [96; 3], [0; 3], true).glare()]
    }

    /// A picture with a pitch wider than itself, made from a function of the place.
    fn picture(width: usize, height: usize, pitch: usize, f: impl Fn(usize, usize) -> u8) -> Vec<u8> {
        let mut data = vec![7u8; pitch * height];
        for y in 0..height {
            for x in 0..width {
                data[y * pitch + x] = f(x, y);
            }
        }
        data
    }

    /// The tone of one pixel the plain way, to compare with.
    fn plain_tone(luma: &Luma, x: usize, y: usize, look: &Look) -> u8 {
        if look.scene == Scene::Glare {
            return look.heat_tone(luma.row(y)[x]);
        }
        if x == 0 || y == 0 || x + 1 >= luma.width || y + 1 >= luma.height {
            return look.tone_of(0, luma.row(y)[x]);
        }
        look.tone(luma.row(y - 1), luma.row(y), luma.row(y + 1), x)
    }

    #[test]
    fn the_settings_become_bytes() {
        assert_eq!(Look::new(3.0, 0.08, [1.0, 1.0, 1.0], [0.0, 0.0, 0.0], false, false), edges());
        assert_eq!(edges().way, Way::Same);
        // Red, green, blue in; blue, green, red out. A see-through paper has no colour.
        let look = Look::new(1.0, 0.0, [1.0, 0.5, 0.0], [1.0, 1.0, 1.0], true, false);
        assert_eq!((look.least, look.gain, look.ink, look.paper, look.see, look.way), (0, 16, [0, 128, 255], [0, 0, 0], true, Way::Full));
        assert_eq!(looks().map(|l| l.way), [Way::Same, Way::Full, Way::Full, Way::Inverse, Way::Grey, Way::Same, Way::Grey, Way::Grey]);
    }

    #[test]
    fn an_edge_is_left_out_brightened_and_coloured() {
        let look = edges();
        assert_eq!((look.tone_of(5, 0), look.tone_of(15, 0), look.tone_of(255, 0)), (0, 120, 255));
        assert_eq!(look.pixel(0), [0, 0, 0, 255]);
        assert_eq!(look.pixel(120), [120, 120, 120, 255]);
        assert_eq!(look.pixel(255), [255, 255, 255, 255]);
        // See-through: no edge is nothing at all, and the colour is multiplied by alpha.
        assert_eq!(outline().pixel(0), [0, 0, 0, 0]);
        assert_eq!(outline().pixel(128), [0, 128, 0, 128]);
    }

    #[test]
    fn a_pencil_shades_lightly_and_draws_the_edges_dark() {
        let look = pencil();
        // No edge: white stays paper, black is a quarter of the way to the ink.
        assert_eq!((look.tone_of(0, 255), look.tone_of(0, 0)), (0, 63));
        assert_eq!(look.pixel(0), [240, 248, 250, 255]);
        // A strong edge is all ink, whatever lies under it.
        assert_eq!((look.tone_of(255, 255), look.tone_of(255, 0)), (255, 255));
        assert_eq!(look.pixel(255), [60, 50, 40, 255]);
    }

    #[test]
    fn a_step_in_brightness_is_an_edge_and_a_flat_place_is_none() {
        // Dark on the left, 20 brighter from column 4 on: beside the step the sums are 4 x 20.
        let data = picture(8, 5, 12, |x, _| if x < 4 { 10 } else { 30 });
        let luma = Luma { data: &data, pitch: 12, width: 8, height: 5, chroma: None };
        let look = Look::bytes(0, 16, false, [255, 255, 255], [0, 0, 0], false);
        let mut out = Vec::new();
        tones(&luma, Rect { x: 0, y: 0, width: 8, height: 5 }, &mut out, &look).unwrap();
        assert_eq!(&out[8..16], &[0, 0, 0, 80, 80, 0, 0, 0]);
        assert_eq!(&out[0..8], &[0; 8]);
    }

    #[test]
    fn every_way_gives_what_one_pixel_at_a_time_gives() {
        // Wide enough for sixteen at a time and a rest, and large enough for threads.
        for look in looks() {
            for (width, height, pitch) in [(3, 3, 3), (17, 4, 20), (67, 30, 80), (800, 500, 832)] {
                let data = picture(width, height, pitch, |x, y| ((x * 31 + y * 17 + (x * y) % 13 * 9) % 256) as u8);
                let luma = Luma { data: &data, pitch, width, height, chroma: None };
                for rect in [Rect { x: 0, y: 0, width, height }, Rect { x: width / 3, y: height / 3, width: width - width / 3, height: height / 2 }] {
                    let mut map = vec![9u8; 5];
                    tones(&luma, rect, &mut map, &look).unwrap();
                    for times in [1, 2] {
                        // Rows with padding, which must stay as it was.
                        let (w, h) = (rect.width * times, rect.height * times);
                        let out_pitch = w * 4 + 8;
                        let mut out = vec![3u8; out_pitch * h];
                        assert!(direct(&luma, rect, times, &mut out, w, h, out_pitch, &look));
                        let mut same = vec![3u8; out_pitch * h];
                        scaled(&map, rect.width, rect.height, &mut same, w, h, out_pitch, &look);
                        assert!(out == same, "direct and scaled differ: {width} x {height}, {rect:?}, x{times}");
                        for y in 0..h {
                            for x in 0..w {
                                let tone = plain_tone(&luma, rect.x + x / times, rect.y + y / times, &look);
                                assert_eq!(map[(y / times) * rect.width + x / times], tone);
                                assert_eq!(out[y * out_pitch + x * 4..][..4], look.pixel(tone), "{width} x {height}, {rect:?}, x{times} at {x}, {y}");
                            }
                            assert_eq!(out[y * out_pitch + w * 4..][..8], [3; 8]);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_filter_in_colour_paints_the_picture_and_draws_lines_on_it() {
        let cartoon = Look::bytes(0, 16, false, [0, 0, 0], [9, 9, 9], true).with(Paint::CARTOON);
        assert_eq!((cartoon.see, cartoon.pencil), (false, false));
        // Brightness in four bands, softened by the brightness itself.
        assert_eq!([0u8, 63, 64, 200, 255].map(|y| Paint::CARTOON.base(y)), [16, 48, 80, 212, 240]);
        // No deep shadows and no glare in the soft look.
        assert_eq!([0u8, 255].map(|y| Paint::GHIBLI.base(y)), [54, 234]);
        // No colour is grey, a colour is made stronger, and a line goes down to the ink.
        assert_eq!(Paint::CARTOON.pixel(100, 0, 128, 128, [0; 3]), [100, 100, 100, 255]);
        assert_eq!(Paint::CARTOON.pixel(100, 0, 128, 178, [0; 3]), [100, 47, 205, 255]);
        assert_eq!(Paint::CARTOON.pixel(100, 60, 128, 128, [0; 3]), [40, 40, 40, 255]);
        assert_eq!(Paint::CARTOON.pixel(100, 255, 128, 128, [30, 60, 120]), [30, 60, 100, 255]);
        // Every way through the code gives what one pixel alone gives, also from the middle
        // of a pair of colour, twice as large, and without any colour.
        for look in [cartoon, Look::bytes(2, 40, false, [46, 61, 89], [0; 3], false).with(Paint::GHIBLI)] {
            for (width, height, pitch) in [(3, 3, 4), (37, 6, 40), (800, 500, 832)] {
                let data = picture(width, height, pitch, |x, y| ((x * 31 + y * 17 + (x * y) % 13 * 9) % 256) as u8);
                let colour = picture(width + 1, height.div_ceil(2), pitch, |x, y| ((x * 23 + y * 71 + (x * y) % 7 * 30) % 256) as u8);
                for chroma in [Some(Chroma { data: &colour, pitch }), None] {
                    let luma = Luma { data: &data, pitch, width, height, chroma };
                    for rect in [Rect { x: 0, y: 0, width, height }, Rect { x: 1, y: 1, width: width - 1, height: height - 1 }] {
                        for times in [1, 2] {
                            let (w, h) = (rect.width * times, rect.height * times);
                            let mut out = vec![3u8; (w * 4 + 8) * h];
                            assert!(direct(&luma, rect, times, &mut out, w, h, w * 4 + 8, &look));
                            for y in 0..h {
                                for x in 0..w {
                                    assert_eq!(out[y * (w * 4 + 8) + x * 4..][..4], plain(&luma, rect.x + x / times, rect.y + y / times, &look), "{width} x {height}, {rect:?}, x{times} at {x}, {y}");
                                }
                                assert_eq!(out[y * (w * 4 + 8) + w * 4..][..8], [3; 8]);
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_filter_in_colour_reaches_a_stream_of_any_size() {
        let look = Look::bytes(1, 40, false, [0, 0, 0], [0; 3], false).with(Paint::CARTOON);
        let (width, height, pitch) = (801, 451, 832);
        let data = picture(width, height, pitch, |x, y| ((x * 31 + y * 17 + (x * y) % 13 * 9) % 256) as u8);
        let colour = picture(width + 1, height.div_ceil(2), pitch, |x, y| ((x * 23 + y * 71 + (x * y) % 7 * 30) % 256) as u8);
        let luma = Luma { data: &data, pitch, width, height, chroma: Some(Chroma { data: &colour, pitch }) };
        for rect in [Rect { x: 0, y: 0, width, height }, Rect { x: 101, y: 33, width: 600, height: 300 }] {
            let mut map = Vec::new();
            tones(&luma, rect, &mut map, &look).unwrap();
            assert_eq!(map.len(), rect.width * rect.height * 2);
            // The same size: what the one pass gives.
            let (mut one, mut two) = (vec![0u8; rect.width * 4 * rect.height], vec![0u8; rect.width * 4 * rect.height]);
            assert!(direct(&luma, rect, 1, &mut one, rect.width, rect.height, rect.width * 4, &look));
            painted(&map, &luma, rect, &mut two, rect.width, rect.height, rect.width * 4, &look);
            assert!(one == two, "{rect:?}");
            // Smaller and larger: the nearest pixel's lines and brightness, and the colour of
            // the pixel that begins the pair.
            for (w, h) in [(320, 180), (rect.width + 150, rect.height + 90)] {
                let mut out = vec![7u8; (w * 4 + 4) * h];
                painted(&map, &luma, rect, &mut out, w, h, w * 4 + 4, &look);
                let source = |n: usize, of: usize, from: usize| ((2 * n + 1) * from) / (2 * of);
                for (x, y) in [(0, 0), (1, 0), (w - 1, h - 1), (w / 2 + 1, h / 3), (17, h - 2)] {
                    let (sx, sy) = (rect.x + source(x, w, rect.width), rect.y + source(y, h, rect.height));
                    let pair = (rect.x + source(x & !1, w, rect.width)) & !1;
                    let row = luma.colour_row(sy).unwrap();
                    let at = ((sy - rect.y) * rect.width * 2, sx - rect.x);
                    let pixel = Paint::CARTOON.pixel(map[at.0 + rect.width + at.1], map[at.0 + at.1], row[pair], row[pair + 1], look.ink);
                    assert_eq!(out[y * (w * 4 + 4) + x * 4..][..4], pixel, "{rect:?} onto {w} x {h} at {x}, {y}");
                }
                assert_eq!(out[w * 4..][..4], [7; 4]);
            }
        }
    }

    #[test]
    fn highlight_compensation_covers_what_is_bright_and_leaves_the_rest() {
        // From the brightness 216 on, whole about 32 steps further.
        let look = Look::bytes(54, 144, false, [0; 3], [0; 3], true).glare();
        assert_eq!((look.see, look.scene), (true, Scene::Glare));
        let data = picture(40, 4, 40, |x, _| [0u8, 120, 216, 224, 255][x % 5]);
        let luma = Luma { data: &data, pitch: 40, width: 40, height: 4, chroma: None };
        let mut out = vec![7u8; 40 * 4 * 4];
        assert!(direct(&luma, Rect { x: 0, y: 0, width: 40, height: 4 }, 1, &mut out, 40, 4, 160, &look));
        // Nothing where the picture is dark or just at the level, black the more the brighter.
        assert_eq!(out[..20], [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 40, 0, 0, 0, 195]);
        // A grey cover is grey by as much as it covers.
        let grey = Look::bytes(54, 255, false, [96; 3], [0; 3], true).glare();
        assert_eq!(grey.pixel(grey.heat_tone(255)), [96, 96, 96, 255]);
        assert_eq!(grey.pixel(grey.heat_tone(100)), [0, 0, 0, 0]);
    }

    #[test]
    fn the_heat_look_runs_from_black_over_blue_red_and_yellow_to_white() {
        let look = Look::bytes(0, 16, false, [9; 3], [9; 3], true).heat();
        assert_eq!((look.see, look.scene), (false, Scene::Heat));
        // Blue, green, red.
        assert_eq!([0u8, 40, 128, 160, 208, 255].map(|v| look.pixel(v)), [[0, 0, 0, 255], [160, 0, 24, 255], [64, 32, 255, 255], [0, 96, 255, 255], [0, 192, 255, 255], [188, 255, 255, 255]]);
        // The strength 1 leaves the brightness, 3 doubles it; the threshold is where black ends.
        assert_eq!([0u8, 100, 255].map(|y| look.heat_tone(y)), [0, 100, 255]);
        let look = Look::bytes(5, 48, false, [0; 3], [0; 3], false).heat();
        assert_eq!([20u8, 70, 148, 255].map(|y| look.heat_tone(y)), [0, 100, 255, 255]);
        let data = picture(67, 9, 80, |x, y| ((x * 31 + y * 17) % 256) as u8);
        let luma = Luma { data: &data, pitch: 80, width: 67, height: 9, chroma: None };
        for times in [1, 2] {
            let mut out = vec![0u8; 67 * times * 4 * 9 * times];
            assert!(direct(&luma, Rect { x: 0, y: 0, width: 67, height: 9 }, times, &mut out, 67 * times, 9 * times, 67 * times * 4, &look));
            for (x, y) in [(0, 0), (66, 8), (30, 4)] {
                assert_eq!(out[(y * times * 67 * times + x * times) * 4..][..4], Look::heat_pixel(look.heat_tone(data[y * 80 + x])));
            }
        }
    }

    #[test]
    fn only_what_moves_keeps_its_picture() {
        let look = Look::bytes(5, 48, false, [0; 3], [0; 3], false).motion();
        // The first picture has none before it: nothing moves, all of it is black.
        let still = picture(40, 12, 40, |x, _| 100 + (x % 2) as u8);
        let luma = Luma { data: &still, pitch: 40, width: 40, height: 12, chroma: None };
        let rect = Rect { x: 0, y: 0, width: 40, height: 12 };
        let mut map = vec![1u8; 7];
        moving(&luma, rect, &mut map, false, &look).unwrap();
        let mut out = vec![0u8; 40 * 4 * 12];
        moved(&map, 40, 12, &mut out, 40, 12, 160);
        assert!(out.chunks_exact(4).all(|p| p == [0, 0, 0, 255]), "{:?}", &out[..8]);
        // Something bright comes into the middle: there the camera's own picture shows.
        let other = picture(40, 12, 40, |x, y| if (16..24).contains(&x) && (4..8).contains(&y) { 200 } else { 100 + (x % 2) as u8 });
        let luma = Luma { data: &other, ..luma };
        moving(&luma, rect, &mut map, false, &look).unwrap();
        moved(&map, 40, 12, &mut out, 40, 12, 160);
        assert_eq!(out[(6 * 40 + 20) * 4..][..4], [0, 0, 0, 0]);
        assert_eq!(out[(6 * 40 + 2) * 4..][..4], [0, 0, 0, 255]);
        // Only one picture back: it stays where it is, and at once it no longer moves.
        moving(&luma, rect, &mut map, false, &look).unwrap();
        moved(&map, 40, 12, &mut out, 40, 12, 160);
        assert_eq!(out[(6 * 40 + 20) * 4..][..4], [0, 0, 0, 255]);
        // A stream of another size takes the nearest, and a new area starts anew.
        let mut small = vec![9u8; 20 * 4 * 6];
        moved(&map, 40, 12, &mut small, 20, 6, 80);
        assert_eq!(small[(3 * 20 + 10) * 4..][..4], [0, 0, 0, 255]);
        moving(&luma, Rect { x: 4, y: 2, width: 30, height: 8 }, &mut map, false, &look).unwrap();
        assert_eq!(map.len(), 30 * 8 * 2);
        assert!(map.chunks_exact(60).all(|row| row[..30].iter().all(|t| *t == 0)));
    }

    #[test]
    fn what_a_face_wears_lies_on_its_eyes_nose_and_head_and_turns_with_it() {
        let (w, h) = (400usize, 400usize);
        let data = vec![90u8; w * h];
        let luma = Luma { data: &data, pitch: w, width: w, height: h, chroma: None };
        let look = Look::bytes(0, 16, false, [0; 3], [0; 3], false);
        // Eyes 80 pixels apart on one height, the nose and mouth below them.
        let level = Head { at: [0.3, 0.25, 0.7, 0.75], points: [[0.4, 0.45], [0.6, 0.45], [0.5, 0.55], [0.43, 0.65], [0.57, 0.65]], mark: 0 };
        let draw = |mask: Mask, head: Head, pictures: &[Sprite]| {
            let mut made = Vec::new();
            patches(&luma, &[head], pictures, &look.faces(4, 0, 100, mask), &mut made);
            let mut out = vec![0u8; w * h * 4];
            hidden(&made, [0.0, 0.0, 1.0, 1.0], &mut out, w, h, w * 4);
            move |x: usize, y: usize| -> [u8; 4] { out[(y * w + x) * 4..][..4].try_into().unwrap() }
        };
        // Dark glasses: a lens on each eye, the nose free, and the rest of the face too.
        let glasses = draw(Mask::Glasses, level, &[]);
        assert_eq!(glasses(160, 180)[3], 255);
        assert_eq!(glasses(240, 180)[3], 255);
        assert_eq!(glasses(200, 225)[3], 0);
        assert_eq!(glasses(200, 280)[3], 0);
        // A moustache between nose and mouth, nothing on the eyes.
        let moustache = draw(Mask::Moustache, level, &[]);
        assert_eq!(moustache(180, 244)[3], 255);
        assert_eq!(moustache(160, 180)[3], 0);
        // A hat above the eyes, nothing on them.
        let hat = draw(Mask::Hat, level, &[]);
        assert_eq!(hat(200, 60)[3], 255);
        assert_eq!(hat(160, 180)[3], 0);
        // The head on its side (the eyes one above the other): the glasses stand upright.
        let side = Head { at: [0.3, 0.25, 0.7, 0.75], points: [[0.5, 0.4], [0.5, 0.6], [0.4, 0.5], [0.3, 0.45], [0.3, 0.55]], mark: 0 };
        let turned = draw(Mask::Glasses, side, &[]);
        assert_eq!(turned(200, 160)[3], 255);
        assert_eq!(turned(200, 240)[3], 255);
        assert_eq!(turned(160, 180)[3], 0);
        // A picture of the user's own covers the head; without one it is an emoji.
        let blue = Sprite { pixels: std::sync::Arc::new(vec![[255, 0, 0, 255]; 16]), width: 4, height: 4 };
        assert_eq!(draw(Mask::Custom, level, &[blue])(200, 200), [255, 0, 0, 255]);
        let none = draw(Mask::Custom, level, &[])(200, 130);
        assert!(none[2] == 255 && none[0] < 80, "{none:?}");
    }

    #[test]
    fn a_head_without_a_line_between_its_eyes_is_still_covered() {
        let data = vec![90u8; 64 * 64];
        let luma = Luma { data: &data, pitch: 64, width: 64, height: 64, chroma: None };
        let look = Look::bytes(0, 16, false, [0; 3], [0; 3], false);
        // Seen from the side on a small picture: both eyes on one pixel.
        let head = Head { at: [0.3, 0.3, 0.7, 0.7], points: [[0.5, 0.45]; 5], mark: 0 };
        let mut made = Vec::new();
        for (mask, count) in [(Mask::Emoji, 1), (Mask::Custom, 1), (Mask::Glasses, 0), (Mask::Hat, 0), (Mask::Moustache, 0)] {
            patches(&luma, &[head], &[], &look.faces(4, 0, 100, mask), &mut made);
            assert_eq!(made.len(), count, "{mask:?}");
        }
        let mut out = vec![0u8; 64 * 64 * 4];
        patches(&luma, &[head], &[], &look.faces(4, 0, 100, Mask::Emoji), &mut made);
        hidden(&made, [0.0, 0.0, 1.0, 1.0], &mut out, 64, 64, 256);
        assert_eq!(out[(32 * 64 + 32) * 4 + 3], 255);
    }

    #[test]
    fn a_head_can_wear_an_emoji_or_show_only_its_edges() {
        // Dark on the left, bright on the right: one edge down the middle.
        let (w, h) = (200usize, 200usize);
        let data: Vec<u8> = (0..w * h).map(|i| if i % w < 100 { 40 } else { 200 }).collect();
        let luma = Luma { data: &data, pitch: w, width: w, height: h, chroma: None };
        let head = [0.3, 0.3, 0.7, 0.7];
        let look = Look::bytes(0, 16, false, [0; 3], [0; 3], false);
        let draw = |mask: Mask, mark: u8, size: usize| {
            let mut made = Vec::new();
            patches(&luma, &[Head { mark, ..Head::plain(head) }], &[], &look.faces(4, 0, 100, mask), &mut made);
            assert_eq!(made.len(), 1);
            let mut out = vec![9u8; size * size * 4];
            hidden(&made, [0.0, 0.0, 1.0, 1.0], &mut out, size, size, size * 4);
            move |x: usize, y: usize| -> [u8; 4] { out[(y * size + x) * 4..][..4].try_into().unwrap() }
        };
        for size in [200, 100] {
            let at = |v: usize| v * size / 200;
            // Edges: white where the picture has its edge, black beside it, nothing around.
            let edges = draw(Mask::Edges, 0, size);
            assert_eq!(edges(at(99), at(100)), [255, 255, 255, 255]);
            assert_eq!(edges(at(80), at(100)), [0, 0, 0, 255]);
            assert_eq!(edges(at(124), at(100)), [0, 0, 0, 255]);
            assert_eq!(edges(at(62), at(62)), [0, 0, 0, 0]);
            assert_eq!(edges(at(10), at(10)), [0, 0, 0, 0]);
            // An emoji: yellow in the middle of its forehead, nothing in its corner, and
            // another one for another mark.
            let emoji = draw(Mask::Emoji, 0, size);
            let forehead = emoji(at(100), at(70));
            assert!(forehead[3] == 255 && forehead[2] == 255 && forehead[0] < 80, "{forehead:?}");
            assert_eq!(emoji(at(62), at(62)), [0, 0, 0, 0]);
            assert_eq!(emoji(at(10), at(10)), [0, 0, 0, 0]);
            let far = draw(Mask::Emoji, 7, size)(at(100), at(70));
            assert!(far[1] > far[2], "{far:?}");
        }
    }

    #[test]
    fn a_head_is_hidden_under_a_few_pieces_of_colour_and_nothing_else_is_touched() {
        // A grey picture with a bright, reddish square where the head is.
        let (width, height) = (200usize, 100usize);
        let inside = |x: usize, y: usize| (80..120).contains(&x) && (30..70).contains(&y);
        let data = picture(width, height, width, |x, y| if inside(x, y) { 200 } else { 60 });
        let colour = picture(width, height / 2, width, |x, y| if inside(x, y * 2) { if x % 2 == 0 { 118 } else { 168 } } else { 128 });
        let luma = Luma { data: &data, pitch: width, width, height, chroma: Some(Chroma { data: &colour, pitch: width }) };
        let head = [0.4, 0.3, 0.6, 0.7];
        let look = Look::bytes(0, 16, false, [0; 3], [0; 3], false).faces(4, 25, 100, Mask::Pixels);
        let mut made = Vec::new();
        patches(&luma, &[Head::plain(head), Head::plain([0.5, 0.5, 0.5, 0.9])], &[], &look, &mut made);
        // A head without a size is none. The place is the head and a quarter more on every side.
        assert_eq!(made.len(), 1);
        assert!(made[0].at.iter().zip([0.35, 0.2, 0.65, 0.8]).all(|(a, b)| (a - b).abs() < 1e-5), "{:?}", made[0].at);
        assert_eq!((made[0].across, made[0].down), (4, 4));
        assert_eq!(made[0].cells[5], [200.0, 118.0, 168.0]);
        // The piece in the corner holds margin and a little of the head.
        assert!(made[0].cells[0][0] > 60.0 && made[0].cells[0][0] < 200.0);
        // The whole picture as one stream, with padding that stays.
        let mut out = vec![7u8; (width * 4 + 8) * height];
        hidden(&made, [0.0, 0.0, 1.0, 1.0], &mut out, width, height, width * 4 + 8);
        let at = |out: &[u8], x: usize, y: usize| out[y * (width * 4 + 8) + x * 4..][..4].to_vec();
        assert_eq!(at(&out, 100, 50), [182, 175, 255, 255]);
        assert_eq!(at(&out, 100, 50), at(&out, 90, 40));
        // Outside the ellipse: its corner, and anywhere else.
        assert_eq!(at(&out, 71, 21), [0, 0, 0, 0]);
        assert_eq!(at(&out, 10, 50), [0, 0, 0, 0]);
        assert_eq!(at(&out, 100, 21)[3], 255);
        assert_eq!(out[width * 4..][..8], [7; 8]);
        // A stream twice as large over the right half of the picture: the same place.
        let mut half = vec![0u8; 200 * 4 * 200];
        hidden(&made, [0.5, 0.0, 0.5, 1.0], &mut half, 200, 200, 800);
        assert_eq!(half[(100 * 200 + 2) * 4..][..4], [182, 175, 255, 255]);
        assert_eq!(half[(100 * 200 + 120) * 4..][..4], [0, 0, 0, 0]);
        // Blurred: between two pieces lies what is between their colours.
        let smooth = look.faces(4, 25, 100, Mask::Blur);
        patches(&luma, &[Head::plain(head)], &[], &smooth, &mut made);
        hidden(&made, [0.0, 0.0, 1.0, 1.0], &mut out, width, height, width * 4 + 8);
        let (edge, middle) = (at(&out, 72, 50)[1], at(&out, 100, 50)[1]);
        let between = at(&out, 79, 50)[1];
        assert!(edge < between && between < middle, "{edge} {between} {middle}");
        // No heads: nothing at all.
        patches(&luma, &[], &[], &smooth, &mut made);
        hidden(&made, [0.0, 0.0, 1.0, 1.0], &mut out, width, height, width * 4 + 8);
        assert!((0..height).all(|y| (0..width).all(|x| at(&out, x, y) == [0, 0, 0, 0])));
    }

    #[test]
    fn the_nearest_are_taken_eight_at_a_time_where_they_lie_close() {
        let data: Vec<u8> = (0..600).map(|i| (i * 7 % 251) as u8).collect();
        // Two thirds of the size: every eight within sixteen. A tenth: none.
        let close = Gather::new(400, |n| ((2 * n + 1) * 600) / 800);
        assert!(close.eights.len() == 50 && close.eights.iter().all(|e| e.is_some()));
        assert_eq!(close.eights[1], Some((12, [0, 2, 3, 5, 6, 8, 9, 11])));
        assert!(Gather::new(60, |n| n * 10).eights.iter().all(|e| e.is_none()));
        for gather in [close, Gather::new(60, |n| n * 10), Gather::new(1001, |n| n * 600 / 1001)] {
            let (mut fast, mut slow) = (vec![0u8; gather.at.len()], vec![0u8; gather.at.len()]);
            gather.run(&data, &mut fast);
            gather.plain(&data, &mut slow);
            assert_eq!(fast, slow);
        }
    }

    #[test]
    fn any_other_size_takes_the_nearest_tone() {
        // Two by two tones onto a stream of 4 x 4 pixels in rows of 5 pixels.
        let look = Look::bytes(0, 16, false, [255, 255, 255], [0, 0, 0], false);
        let mut out = vec![9u8; 20 * 4];
        scaled(&[0, 255, 255, 0], 2, 2, &mut out, 4, 4, 20, &look);
        let row = |y: usize| out[y * 20..][..20].to_vec();
        let (dark, bright) = ([0, 0, 0, 255], [255, 255, 255, 255]);
        assert_eq!(row(0), [dark, dark, bright, bright, [9, 9, 9, 9]].concat());
        assert_eq!(row(1), row(0));
        assert_eq!(row(2), [bright, bright, dark, dark, [9, 9, 9, 9]].concat());
        // Smaller than the tones, too.
        let tones: Vec<u8> = (0..800 * 450).map(|i| (i * 7 % 256) as u8).collect();
        let mut out = vec![0u8; 640 * 4 * 360];
        scaled(&tones, 800, 450, &mut out, 640, 360, 640 * 4, &look);
        for (x, y) in [(0, 0), (639, 359), (320, 7)] {
            assert_eq!(out[(y * 640 + x) * 4..][..4], look.pixel(tones[((2 * y + 1) * 450 / 720) * 800 + (2 * x + 1) * 800 / 1280]));
        }
    }

    #[test]
    fn what_does_not_fit_is_refused() {
        let data = [0u8; 12];
        let luma = Luma { data: &data, pitch: 4, width: 4, height: 3, chroma: None };
        let mut out = Vec::new();
        assert!(tones(&Luma { data: &data[..10], ..luma }, Rect { x: 0, y: 0, width: 4, height: 3 }, &mut out, &edges()).is_err());
        assert!(tones(&luma, Rect { x: 2, y: 0, width: 4, height: 3 }, &mut out, &edges()).is_err());
        let mut pixels = vec![0u8; 4 * 4 * 3];
        assert!(!direct(&luma, Rect { x: 0, y: 0, width: 4, height: 3 }, 3, &mut pixels, 4, 3, 16, &edges()));
        assert!(!direct(&luma, Rect { x: 0, y: 0, width: 4, height: 3 }, 2, &mut pixels, 4, 3, 16, &edges()));
        assert!(direct(&luma, Rect { x: 0, y: 0, width: 4, height: 3 }, 1, &mut pixels, 4, 3, 16, &edges()));
    }

    #[test]
    fn an_area_in_fractions_is_a_rectangle_inside_the_picture() {
        assert_eq!(Rect::of(1280, 720, 0.0, 0.0, 1.0, 1.0), Rect { x: 0, y: 0, width: 1280, height: 720 });
        assert_eq!(Rect::of(1280, 720, 0.25, 0.5, 0.5, 0.5), Rect { x: 320, y: 360, width: 640, height: 360 });
        assert_eq!(Rect::of(100, 100, 0.999, 0.999, 0.0001, 0.5), Rect { x: 99, y: 50, width: 1, height: 50 });
        assert_eq!(Rect::at(1920, 1080, 0.5, 0.5, 960, 600), Rect { x: 960, y: 480, width: 960, height: 600 });
    }
}
