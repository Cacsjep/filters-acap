//! Where the faces in the picture are, found by a face detector that runs on the camera's deep
//! learning processor through larod.
//!
//! The detector takes a picture of 320 x 320 pixels (red, green, blue), so the camera's picture
//! is made smaller and laid into the middle of that square. It answers for every cell of three
//! grids (8, 16 and 32 pixels wide) how sure it is that a face has its middle there, and where
//! the face is. The render thread hands over a picture whenever the detector is free; a face is
//! kept for a moment after it was last found, since the detector misses one now and then.
//!
//! The model is made for one chip each: ARTPEC-9 works out the plain model wrongly without
//! saying so, and has a model of its own with more outputs.

use crate::filter::{Head, Luma};
use acapkit_larod::Larod;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// The side of the detector's picture.
pub const SIDE: usize = 320;
/// How sure the detector must be of a face that is already followed, and of one that is new.
/// A known face may be found weakly for a while; a weak find somewhere else is mostly no face.
const SURE: f32 = 0.35;
const NEW: f32 = 0.55;
/// Two rectangles that share more than this of their joined area are the same face.
const SAME: f32 = 0.3;
/// How long a face stays hidden after the detector last found it.
const HOLD: Duration = Duration::from_millis(400);
/// The least time between two pictures for the detector: 30 a second are enough to follow a face.
const APART: Duration = Duration::from_millis(30);
/// The pause before the detector is loaded again after it failed.
const AGAIN: Duration = Duration::from_secs(5);
/// How many different numbers a face can get; what it wears is chosen from that.
const MARKS: usize = 24;

/// A rectangle in fractions of the picture: left, top, right, bottom.
pub type Place = [f32; 4];

/// One output of the model: where it is in the model's order, and what a byte of it means.
#[derive(Clone, Copy)]
struct Out {
    index: usize,
    scale: f32,
    zero: i32,
}

/// One grid of the detector: its cells are `stride` pixels wide.
struct Level {
    stride: usize,
    /// How sure of a face, how sure of anything, and the rectangle (four values a cell).
    class: Out,
    thing: Out,
    place: Out,
    /// Its eyes, nose and the corners of its mouth: ten values a cell.
    points: Out,
}

/// A model file and how its outputs are laid out.
pub struct Kind {
    pub name: &'static str,
    device: &'static str,
    file: &'static [u8],
    outputs: usize,
    levels: [Level; 3],
}

const fn levels(index: [[usize; 4]; 3]) -> [Level; 3] {
    [
        Level { stride: 8, class: Out { index: index[0][0], scale: 0.046796601, zero: 43 }, thing: Out { index: index[0][1], scale: 0.046796586, zero: 43 }, place: Out { index: index[0][2], scale: 0.060348459, zero: -6 }, points: Out { index: index[0][3], scale: 0.079613835, zero: -54 } },
        Level { stride: 16, class: Out { index: index[1][0], scale: 0.046447549, zero: 44 }, thing: Out { index: index[1][1], scale: 0.046447556, zero: 44 }, place: Out { index: index[1][2], scale: 0.061216399, zero: 3 }, points: Out { index: index[1][3], scale: 0.13277052, zero: -22 } },
        Level { stride: 32, class: Out { index: index[2][0], scale: 0.031372551, zero: 127 }, thing: Out { index: index[2][1], scale: 0.031372551, zero: 127 }, place: Out { index: index[2][2], scale: 0.077010177, zero: 80 }, points: Out { index: index[2][3], scale: 0.21270102, zero: 22 } },
    ]
}

/// The detector for ARTPEC-8, which also runs on a processor without help (slowly).
pub static PLAIN: Kind = Kind { name: "det_v7", device: "axis-a8-dlpu-tflite", file: include_bytes!("../model/det_v7.tflite"), outputs: 12, levels: levels([[0, 11, 6, 3], [10, 8, 9, 7], [5, 4, 1, 2]]) };
/// The detector for ARTPEC-9: the same, with eight outputs more that make the chip count right.
pub static A9: Kind = Kind { name: "det_v7_a9", device: "a9-dlpu-tflite", file: include_bytes!("../model/det_v7_a9.tflite"), outputs: 20, levels: levels([[2, 18, 10, 6], [17, 14, 15, 11], [9, 7, 3, 4]]) };

impl Kind {
    /// The model and the device for a camera that has these devices.
    pub fn of(devices: &[String]) -> Option<(&'static Kind, &'static str)> {
        let has = |name: &str| devices.iter().any(|d| d == name);
        if has(PLAIN.device) {
            Some((&PLAIN, PLAIN.device))
        } else if has(A9.device) {
            Some((&A9, A9.device))
        } else if has("cpu-tflite") {
            Some((&PLAIN, "cpu-tflite"))
        } else {
            None
        }
    }

    /// Whether a loaded model has the outputs this layout expects, by their sizes.
    fn fits(&self, sizes: &[usize]) -> Result<(), String> {
        if sizes.len() != self.outputs {
            return Err(format!("the model has {} outputs, not {}", sizes.len(), self.outputs));
        }
        for level in &self.levels {
            let cells = (SIDE / level.stride) * (SIDE / level.stride);
            for (out, want) in [(level.class, cells), (level.thing, cells), (level.place, cells * 4), (level.points, cells * 10)] {
                if sizes[out.index] != want {
                    return Err(format!("output {} of the model has {} bytes, not {want}", out.index, sizes[out.index]));
                }
            }
        }
        Ok(())
    }

    /// The faces in the outputs of one run: how sure, and the rectangle in pixels of the
    /// detector's picture (left, top, right, bottom), with its eyes, nose and mouth corners.
    /// The surest first, none twice.
    pub fn faces(&self, outputs: &[&[u8]]) -> Vec<(f32, Place, [[f32; 2]; 5])> {
        let mut found: Vec<(f32, Place, [[f32; 2]; 5])> = Vec::new();
        for level in &self.levels {
            let across = SIDE / level.stride;
            let value = |out: Out, at: usize| out.scale * (outputs[out.index][at] as i8 as i32 - out.zero) as f32;
            let sure = |out: Out, at: usize| 1.0 / (1.0 + (-value(out, at)).exp());
            for cell in 0..across * across {
                let score = (sure(level.class, cell) * sure(level.thing, cell)).sqrt();
                if score < SURE {
                    continue;
                }
                let (row, column) = (cell / across, cell % across);
                let stride = level.stride as f32;
                let x = (column as f32 + value(level.place, cell * 4)) * stride;
                let y = (row as f32 + value(level.place, cell * 4 + 1)) * stride;
                let width = value(level.place, cell * 4 + 2).exp() * stride;
                let height = value(level.place, cell * 4 + 3).exp() * stride;
                if !(width > 0.0 && height > 0.0 && width.is_finite() && height.is_finite() && x.is_finite() && y.is_finite()) {
                    continue;
                }
                let mut points = [[0f32; 2]; 5];
                for (n, point) in points.iter_mut().enumerate() {
                    *point = [(value(level.points, cell * 10 + n * 2) + column as f32) * stride, (value(level.points, cell * 10 + n * 2 + 1) + row as f32) * stride];
                }
                found.push((score, [x - width / 2.0, y - height / 2.0, x + width / 2.0, y + height / 2.0], points));
            }
        }
        found.sort_by(|a, b| b.0.total_cmp(&a.0));
        let mut kept: Vec<(f32, Place, [[f32; 2]; 5])> = Vec::new();
        for face in found {
            if !kept.iter().any(|k| shared(&k.1, &face.1) > SAME) {
                kept.push(face);
            }
        }
        kept
    }
}

/// How much of their joined area two rectangles share: 0 to 1.
fn shared(a: &Place, b: &Place) -> f32 {
    let width = a[2].min(b[2]) - a[0].max(b[0]);
    let height = a[3].min(b[3]) - a[1].max(b[1]);
    if width <= 0.0 || height <= 0.0 {
        return 0.0;
    }
    let both = width * height;
    let joined = (a[2] - a[0]) * (a[3] - a[1]) + (b[2] - b[0]) * (b[3] - b[1]) - both;
    if joined <= 0.0 { 0.0 } else { (both / joined).min(1.0) }
}

/// Where the camera's picture lies in the detector's square: its size there and its corner.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Fit {
    pub width: usize,
    pub height: usize,
    pub left: usize,
    pub top: usize,
}

impl Fit {
    /// The whole picture as large as it fits, in the middle.
    pub fn of(width: usize, height: usize) -> Fit {
        let by = (SIDE as f32 / width.max(1) as f32).min(SIDE as f32 / height.max(1) as f32);
        let w = ((width as f32 * by).round() as usize).clamp(1, SIDE);
        let h = ((height as f32 * by).round() as usize).clamp(1, SIDE);
        Fit { width: w, height: h, left: (SIDE - w) / 2, top: (SIDE - h) / 2 }
    }

    /// A rectangle of the detector's picture in fractions of the camera's picture.
    pub fn back(&self, at: &Place) -> Place {
        let x = |v: f32| ((v - self.left as f32) / self.width as f32).clamp(0.0, 1.0);
        let y = |v: f32| ((v - self.top as f32) / self.height as f32).clamp(0.0, 1.0);
        [x(at[0]), y(at[1]), x(at[2]), y(at[3])]
    }

    /// A point of the detector's picture in fractions of the camera's picture.
    pub fn point(&self, at: [f32; 2]) -> [f32; 2] {
        [(at[0] - self.left as f32) / self.width as f32, (at[1] - self.top as f32) / self.height as f32]
    }
}

/// Makes the detector's picture from the camera's: `SIDE` x `SIDE` pixels of red, green and
/// blue, each byte as the model wants it (the value less 128, as a signed byte). A pixel is the
/// mean of up to nine points of the part of the picture it stands for; its colour is the one in
/// the middle of that part. Around the picture it is black.
pub fn shrink(luma: &Luma, out: &mut [u8]) -> Fit {
    let fit = Fit::of(luma.width, luma.height);
    out[..SIDE * SIDE * 3].fill(0x80);
    if luma.width == 0 || luma.height == 0 {
        return fit;
    }
    // Three points across a part: a quarter, a half and three quarters of the way.
    let points = |i: usize, parts: usize, size: usize| {
        let (from, to) = (i * size / parts, ((i + 1) * size / parts).max(i * size / parts + 1).min(size));
        let span = to - from;
        [from + span / 4, from + span / 2, (from + span * 3 / 4).min(to - 1)]
    };
    let columns: Vec<[usize; 3]> = (0..fit.width).map(|i| points(i, fit.width, luma.width)).collect();
    for j in 0..fit.height {
        let rows = points(j, fit.height, luma.height);
        let lines = rows.map(|y| &luma.data[y * luma.pitch..y * luma.pitch + luma.width]);
        let colour = luma.chroma.map(|c| &c.data[(rows[1] / 2) * c.pitch..]);
        let row = &mut out[((fit.top + j) * SIDE + fit.left) * 3..][..fit.width * 3];
        for (pixel, xs) in row.chunks_exact_mut(3).zip(&columns) {
            let mut sum = 0u32;
            for line in &lines {
                sum += line[xs[0]] as u32 + line[xs[1]] as u32 + line[xs[2]] as u32;
            }
            let y = ((sum * 7282 + 32768) >> 16) as i32;
            let (u, v) = match colour {
                Some(c) => (c[xs[1] & !1] as i32 - 128, c[xs[1] | 1] as i32 - 128),
                None => (0, 0),
            };
            let red = (y + ((90 * v) >> 6)).clamp(0, 255) as u8;
            let green = (y - ((22 * u + 46 * v) >> 6)).clamp(0, 255) as u8;
            let blue = (y + ((113 * u) >> 6)).clamp(0, 255) as u8;
            pixel.copy_from_slice(&[red ^ 0x80, green ^ 0x80, blue ^ 0x80]);
        }
    }
    fit
}

/// A One-Euro filter (Casiez, Roussel, Vogel 2012): it smooths hard while a value hardly
/// moves and lets it through while it moves fast, so a face that holds still does not tremble
/// and one that walks is not left behind.
#[derive(Clone, Copy, Default)]
struct Calm {
    value: f32,
    speed: f32,
    begun: bool,
}

impl Calm {
    /// The cutoff at rest and of the speed, in a second; how much speed opens the filter.
    const REST: f32 = 1.0;
    const OPEN: f32 = 1.5;

    fn weight(cutoff: f32, time: f32) -> f32 {
        1.0 / (1.0 + 1.0 / (2.0 * std::f32::consts::PI * cutoff) / time)
    }

    fn take(&mut self, value: f32, time: f32) -> f32 {
        if !self.begun || !(time > 0.0) {
            (self.value, self.speed, self.begun) = (value, 0.0, true);
            return value;
        }
        let by = Calm::weight(Calm::REST, time);
        self.speed = by * (value - self.value) / time + (1.0 - by) * self.speed;
        let by = Calm::weight(Calm::REST + Calm::OPEN * self.speed.abs(), time);
        self.value = by * value + (1.0 - by) * self.value;
        self.value
    }
}

struct Face {
    /// Where the detector last found it, and where it is shown: its middle and its size are
    /// calmed each on its own.
    at: Place,
    shown: Head,
    calm: [Calm; 14],
    seen: Instant,
    /// The emoji that is this face's own for as long as it is followed.
    mark: u8,
}

struct State {
    faces: Vec<Face>,
    /// What the next emoji is drawn from.
    luck: u32,
    /// Why no face can be found, when the detector could not be loaded or run.
    refused: String,
    /// The detector is loaded and takes pictures.
    ready: bool,
    /// The picture that waits for the detector, and where the camera's picture lies in it.
    picture: Vec<u8>,
    fit: Fit,
    waiting: bool,
    working: bool,
    /// When the detector last got a picture.
    offered: Option<Instant>,
}

impl Face {
    /// Moves what is shown towards where the detector found the face, `time` seconds after
    /// the last time.
    fn settle(&mut self, head: &Head, time: f32) {
        let at = &head.at;
        let x = self.calm[0].take((at[0] + at[2]) / 2.0, time);
        let y = self.calm[1].take((at[1] + at[3]) / 2.0, time);
        let w = self.calm[2].take(at[2] - at[0], time);
        let h = self.calm[3].take(at[3] - at[1], time);
        self.shown.at = [x - w / 2.0, y - h / 2.0, x + w / 2.0, y + h / 2.0];
        for (n, point) in head.points.iter().enumerate() {
            self.shown.points[n] = [self.calm[4 + n * 2].take(point[0], time), self.calm[5 + n * 2].take(point[1], time)];
        }
    }
}

/// The faces in the picture right now.
pub struct Faces {
    state: Mutex<State>,
    wake: Condvar,
}

impl Faces {
    pub fn new() -> Arc<Faces> {
        Arc::new(Faces { state: Mutex::new(State { faces: Vec::new(), luck: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.subsec_nanos() | 1), refused: String::new(), ready: false, picture: vec![0x80; SIDE * SIDE * 3], fit: Fit::default(), waiting: false, working: false, offered: None }), wake: Condvar::new() })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Hands the detector a picture when it is free for one. Never waits for it.
    pub fn offer(&self, luma: &Luma) {
        let mut state = self.state();
        // Not more often than it helps: making its picture costs the render thread time.
        if !state.ready || state.waiting || state.working || state.offered.is_some_and(|at| at.elapsed() < APART) {
            return;
        }
        state.offered = Some(Instant::now());
        state.fit = shrink(luma, &mut state.picture);
        state.waiting = true;
        drop(state);
        self.wake.notify_one();
    }

    /// Takes what the detector found in a picture at `now`, in fractions of the camera's
    /// picture. A face near one that is known is that face, somewhere else now.
    #[cfg(test)]
    pub fn take(&self, found: &[Head], now: Instant) {
        self.weigh(&found.iter().map(|head| (1.0, *head)).collect::<Vec<_>>(), now);
    }

    /// The same, each with how sure the detector is of it.
    pub fn weigh(&self, found: &[(f32, Head)], now: Instant) {
        let mut state = self.state();
        // A face that is found again is the known one whose rectangle it shares most with, or
        // whose middle it holds; each known face is taken once.
        let mut taken = vec![false; state.faces.len()];
        for (score, head) in found {
            let at = &head.at;
            let middle = [(at[0] + at[2]) / 2.0, (at[1] + at[3]) / 2.0];
            let near = |f: &Face| shared(&f.at, at) > SAME || (middle[0] > f.at[0] && middle[0] < f.at[2] && middle[1] > f.at[1] && middle[1] < f.at[3]);
            let known = (0..taken.len()).filter(|i| !taken[*i] && near(&state.faces[*i])).max_by(|a, b| shared(&state.faces[*a].at, at).total_cmp(&shared(&state.faces[*b].at, at)));
            match known {
                Some(i) => {
                    taken[i] = true;
                    let face = &mut state.faces[i];
                    let time = now.saturating_duration_since(face.seen).as_secs_f32();
                    face.settle(head, time);
                    (face.at, face.seen) = (*at, now);
                }
                None if *score < NEW => {}
                None => {
                    // By chance, and not one that another face in the picture has, while there are enough.
                    let count = MARKS as u32;
                    state.luck ^= state.luck << 13;
                    state.luck ^= state.luck >> 17;
                    state.luck ^= state.luck << 5;
                    let first = state.luck % count;
                    let mark = (0..count).map(|n| ((first + n) % count) as u8).find(|m| !state.faces.iter().any(|f| f.mark == *m)).unwrap_or(first as u8);
                    let mut face = Face { at: *at, shown: Head { mark, ..*head }, calm: [Calm::default(); 14], seen: now, mark };
                    face.settle(head, 0.0);
                    face.shown = Head { mark, ..*head };
                    state.faces.push(face);
                }
            }
        }
        state.faces.retain(|f| now.saturating_duration_since(f.seen) <= HOLD);
    }

    /// Where faces are at `now`: every face found within the last moment.
    /// Each with the number that is its own.
    pub fn heads(&self, now: Instant) -> Vec<Head> {
        self.state().faces.iter().filter(|f| now.saturating_duration_since(f.seen) <= HOLD).map(|f| f.shown).collect()
    }

    /// Why faces are not hidden right now, when they are not: a sentence, or nothing.
    pub fn why(&self) -> String {
        let state = self.state();
        if !state.refused.is_empty() {
            format!("Faces are not hidden: {}", state.refused)
        } else if !state.ready {
            "Faces are not hidden yet: the detector is being loaded".to_string()
        } else {
            String::new()
        }
    }

    /// Runs the detector on a thread of its own until the app is asked to stop. A detector that
    /// cannot be loaded or fails is loaded again after a pause.
    pub fn watch(self: &Arc<Faces>) {
        let faces = self.clone();
        let started = std::thread::Builder::new().name("faces".into()).spawn(move || {
            while !acapkit_sys::stop::asked() {
                let refused = faces.detect().err().unwrap_or_default();
                let mut state = faces.state();
                if !refused.is_empty() && state.refused != refused {
                    eprintln!("filters: no faces: {refused}");
                }
                (state.ready, state.waiting, state.working, state.refused) = (false, false, false, refused);
                drop(state);
                let end = Instant::now() + AGAIN;
                while !acapkit_sys::stop::asked() && Instant::now() < end {
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        });
        if let Err(why) = started {
            self.state().refused = format!("the detector's thread could not start: {why}");
        }
    }

    /// Loads the detector and runs it on every picture that is handed over. Returns when the
    /// app is asked to stop, or with the reason when something failed.
    fn detect(&self) -> Result<(), String> {
        let larod = Larod::connect()?;
        let devices = larod.devices()?;
        let (kind, device) = Kind::of(&devices).ok_or_else(|| format!("this camera has no device the detector runs on (it has {})", devices.join(", ")))?;
        let began = Instant::now();
        let mut model = larod.load(device, "faces", kind.file)?;
        let sizes: Vec<usize> = model.outputs().iter().map(|t| t.len()).collect();
        kind.fits(&sizes)?;
        if model.inputs().len() != 1 || model.inputs()[0].len() != SIDE * SIDE * 3 {
            return Err("the model does not take one picture of 320 x 320".into());
        }
        // The first run pays for what the service sets up late.
        model.input(0).fill(0x80);
        model.run()?;
        eprintln!("filters: faces by {} on {device}, loaded in {} ms", kind.name, began.elapsed().as_millis());
        let mut picture = vec![0x80u8; SIDE * SIDE * 3];
        let (mut runs, mut spent, mut least) = (0u32, Duration::ZERO, Duration::MAX);
        {
            let mut state = self.state();
            state.refused.clear();
            state.ready = true;
        }
        while !acapkit_sys::stop::asked() {
            let mut state = self.state();
            if !state.waiting {
                state = self.wake.wait_timeout(state, Duration::from_millis(100)).unwrap_or_else(|e| e.into_inner()).0;
                if !state.waiting {
                    continue;
                }
            }
            std::mem::swap(&mut state.picture, &mut picture);
            let fit = state.fit;
            (state.waiting, state.working) = (false, true);
            drop(state);
            model.input(0).copy_from_slice(&picture);
            let started = Instant::now();
            let ran = model.run();
            let took = started.elapsed();
            if ran.is_ok() {
                let outputs: Vec<&[u8]> = (0..sizes.len()).map(|i| model.output(i)).collect();
                let found: Vec<(f32, Head)> = kind.faces(&outputs).iter().map(|(score, at, points)| (*score, Head { at: fit.back(at), points: points.map(|p| fit.point(p)), mark: 0 })).collect();
                self.weigh(&found, Instant::now());
            }
            self.state().working = false;
            ran?;
            (runs, spent, least) = (runs + 1, spent + took, least.min(took));
            if runs == 200 {
                // The processor is shared: a run waits while the camera's own analytics use it.
                eprintln!("filters: the detector takes {:.1} ms a picture, {:.1} when nothing else uses the processor", spent.as_secs_f64() * 1000.0 / runs as f64, least.as_secs_f64() * 1000.0);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filter::Chroma;

    /// Outputs in which nothing is found: every byte the lowest value.
    fn nothing(kind: &Kind) -> Vec<Vec<u8>> {
        let mut outs = vec![vec![0x80u8; 1]; kind.outputs];
        for level in &kind.levels {
            let cells = (SIDE / level.stride) * (SIDE / level.stride);
            outs[level.class.index] = vec![0x80; cells];
            outs[level.thing.index] = vec![0x80; cells];
            outs[level.place.index] = vec![0x80; cells * 4];
            outs[level.points.index] = vec![0x80; cells * 10];
        }
        outs
    }

    /// Writes a value into an output as the byte the model would give for it.
    fn put(outs: &mut [Vec<u8>], out: Out, at: usize, value: f32) {
        outs[out.index][at] = ((value / out.scale).round() as i32 + out.zero).clamp(-128, 127) as i8 as u8;
    }

    #[test]
    fn a_face_is_a_cell_that_is_sure_and_says_where_it_is() {
        for kind in [&PLAIN, &A9] {
            let mut outs = nothing(kind);
            let refs = |outs: &Vec<Vec<u8>>| kind.faces(&outs.iter().map(|o| o.as_slice()).collect::<Vec<_>>());
            assert_eq!(refs(&outs), vec![]);
            assert_eq!(kind.fits(&outs.iter().map(Vec::len).collect::<Vec<_>>()), Ok(()));
            // Grid of 8 pixels, row 10, column 20: half a cell further right, 32 x 48 pixels.
            let level = &kind.levels[0];
            let cell = 10 * 40 + 20;
            put(&mut outs, level.class, cell, 3.0);
            put(&mut outs, level.thing, cell, 3.0);
            put(&mut outs, level.place, cell * 4, 0.5);
            put(&mut outs, level.place, cell * 4 + 1, 0.0);
            put(&mut outs, level.place, cell * 4 + 2, 4f32.ln());
            put(&mut outs, level.place, cell * 4 + 3, 6f32.ln());
            put(&mut outs, level.points, cell * 10, -0.5);
            put(&mut outs, level.points, cell * 10 + 1, -0.5);
            // The cell beside it sees the same face, less surely: it is not a second face.
            put(&mut outs, level.class, cell + 1, 1.0);
            put(&mut outs, level.thing, cell + 1, 1.0);
            put(&mut outs, level.place, (cell + 1) * 4, -0.5);
            put(&mut outs, level.place, (cell + 1) * 4 + 1, 0.0);
            put(&mut outs, level.place, (cell + 1) * 4 + 2, 4f32.ln());
            put(&mut outs, level.place, (cell + 1) * 4 + 3, 6f32.ln());
            // Sure of a face but not of a thing at all: nothing.
            put(&mut outs, kind.levels[1].class, 5, 4.0);
            let found = refs(&outs);
            assert_eq!(found.len(), 1, "{}: {found:?}", kind.name);
            // Its left eye a little left of and above the middle of the cell.
            let (score, at, points) = found[0];
            assert!((points[0][0] - 156.0).abs() < 1.0 && (points[0][1] - 76.0).abs() < 1.0, "{points:?}");
            assert!((score - 0.95).abs() < 0.01, "{score}");
            for (got, want) in at.iter().zip([148.0, 56.0, 180.0, 104.0]) {
                assert!((got - want).abs() < 1.5, "{}: {at:?}", kind.name);
            }
        }
        // A model with other outputs is refused with what is wrong.
        assert!(PLAIN.fits(&[1; 20]).unwrap_err().contains("20 outputs"));
        assert!(PLAIN.fits(&[1; 12]).unwrap_err().contains("bytes"));
    }

    #[test]
    fn the_model_follows_the_devices_of_the_camera() {
        let names = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let of = |list: &[&str]| Kind::of(&names(list)).map(|(kind, device)| (kind.name, device));
        assert_eq!(of(&["cpu-tflite", "axis-a8-dlpu-tflite"]), Some(("det_v7", "axis-a8-dlpu-tflite")));
        assert_eq!(of(&["cpu-tflite", "a9-dlpu-tflite", "a9-gpu-proc"]), Some(("det_v7_a9", "a9-dlpu-tflite")));
        assert_eq!(of(&["cpu-tflite", "cpu-proc"]), Some(("det_v7", "cpu-tflite")));
        assert_eq!(of(&["cpu-proc"]), None);
    }

    #[test]
    fn the_picture_is_laid_into_the_middle_of_the_square_in_its_colours() {
        // 640 x 360: grey, with a red part in the right half below the middle.
        let (w, h) = (640usize, 360usize);
        let mut y = vec![100u8; w * h];
        let mut c = vec![128u8; w * h / 2];
        for row in 180..360 {
            for column in 320..640 {
                y[row * w + column] = 81;
                c[(row / 2) * w + (column & !1)] = 90;
                c[(row / 2) * w + (column | 1)] = 240;
            }
        }
        let luma = Luma { data: &y, pitch: w, width: w, height: h, chroma: Some(Chroma { data: &c, pitch: w }) };
        let mut out = vec![0u8; SIDE * SIDE * 3];
        let fit = shrink(&luma, &mut out);
        assert_eq!(fit, Fit { width: 320, height: 180, left: 0, top: 70 });
        let pixel = |x: usize, y: usize| [out[(y * SIDE + x) * 3] ^ 0x80, out[(y * SIDE + x) * 3 + 1] ^ 0x80, out[(y * SIDE + x) * 3 + 2] ^ 0x80];
        // Black above and below, grey in the picture, red where the red is.
        assert_eq!(pixel(10, 0), [0, 0, 0]);
        assert_eq!(pixel(10, 69), [0, 0, 0]);
        assert_eq!(pixel(10, 250), [0, 0, 0]);
        assert_eq!(pixel(10, 70), [100, 100, 100]);
        assert_eq!(pixel(100, 200), [100, 100, 100]);
        let red = pixel(240, 200);
        assert!(red[0] > 220 && red[1] < 30 && red[2] < 30, "{red:?}");
        // A rectangle of the square, back in fractions of the picture.
        let back = fit.back(&[160.0, 70.0, 320.0, 160.0]);
        assert_eq!(back, [0.5, 0.0, 1.0, 0.5]);
        // A picture that is higher than wide lies between two black sides; without colour, grey.
        let tall = Luma { data: &y, pitch: 360, width: 360, height: 640, chroma: None };
        assert_eq!(shrink(&tall, &mut out), Fit { width: 180, height: 320, left: 70, top: 0 });
    }

    #[test]
    fn a_face_is_kept_for_a_moment_and_moves_with_what_is_found() {
        let faces = Faces::new();
        let start = Instant::now();
        let one = |at: Place| [Head::plain(at)];
        let places = |at: Instant| faces.heads(at).iter().map(|h| h.at).collect::<Vec<_>>();
        assert!(faces.why().contains("being loaded"));
        faces.state().ready = true;
        assert_eq!(faces.why(), "");
        faces.take(&one([0.25, 0.25, 0.375, 0.5]), start);
        assert_eq!(places(start), vec![[0.25, 0.25, 0.375, 0.5]]);
        let first = faces.heads(start)[0];
        assert_eq!(first.points, Head::plain([0.25, 0.25, 0.375, 0.5]).points);
        // The same face a little further on is one face, and another one somewhere else is two.
        faces.take(&[Head::plain([0.26, 0.25, 0.385, 0.5]), Head::plain([0.7, 0.1, 0.8, 0.3])], start + Duration::from_millis(40));
        let now = faces.heads(start + Duration::from_millis(40));
        // The first has moved a part of the way, calmly; the new one is where it was found.
        assert!(now[0].at[0] > 0.25 && now[0].at[0] < 0.26, "{now:?}");
        assert!(now[0].points[0][0] > first.points[0][0] && now[0].points[0][0] < first.points[0][0] + 0.01);
        assert_eq!(now[1].at, [0.7, 0.1, 0.8, 0.3]);
        // The face keeps its number, and the other one has another.
        assert!(now[0].mark == first.mark && now[1].mark != first.mark && (now[1].mark as usize) < MARKS);
        // The detector misses them: they stay hidden for a moment, then they are gone.
        faces.take(&[], start + Duration::from_millis(300));
        assert_eq!(places(start + Duration::from_millis(300)).len(), 2);
        assert_eq!(places(start + Duration::from_millis(500)).len(), 0);
        faces.take(&[], start + Duration::from_millis(500));
        assert_eq!(faces.state().faces.len(), 0);
        // A face that trembles is shown still, one that walks is followed, and a rectangle
        // that only holds the middle of a known face is that face, not another.
        let faces = Faces::new();
        let mut at = start;
        for n in 0..50 {
            at += Duration::from_millis(40);
            let shake = if n % 2 == 0 { 0.004 } else { -0.004 };
            faces.take(&one([0.4 + shake, 0.4, 0.5 + shake, 0.55]), at);
        }
        let still = faces.heads(at)[0].at;
        assert!((still[0] - 0.4).abs() < 0.002, "{still:?}");
        for n in 1..=25 {
            at += Duration::from_millis(40);
            faces.take(&one([0.4 + n as f32 * 0.016, 0.4, 0.5 + n as f32 * 0.016, 0.55]), at);
        }
        let walked = faces.heads(at);
        assert_eq!(walked.len(), 1);
        assert!((walked[0].at[0] - 0.8).abs() < 0.03, "{walked:?}");
        faces.take(&one([0.83, 0.44, 0.87, 0.50]), at + Duration::from_millis(40));
        assert_eq!(faces.heads(at + Duration::from_millis(40)).len(), 1);
        // Something the detector is only weakly sure of begins no face, but keeps one.
        let faces = Faces::new();
        faces.weigh(&[(0.45, Head::plain([0.1, 0.1, 0.2, 0.3]))], start);
        assert_eq!(faces.heads(start).len(), 0);
        faces.weigh(&[(0.6, Head::plain([0.1, 0.1, 0.2, 0.3]))], start);
        faces.weigh(&[(0.4, Head::plain([0.1, 0.1, 0.2, 0.3]))], start + Duration::from_millis(350));
        assert_eq!(faces.heads(start + Duration::from_millis(700)).len(), 1);
        // A detector that cannot run is said.
        faces.state().refused = "this camera has no device the detector runs on (it has cpu-proc)".into();
        assert!(faces.why().starts_with("Faces are not hidden: this camera"));
    }
}
