//! The thread that makes the filtered picture.
//!
//! It takes the camera's pictures as pixels (`acapkit-vdo`) and writes the filtered pixels, with
//! NEON, straight into an overlay over the chosen area of every stream (`filter`, and `Stage` of
//! `acapkit-axo`). The pictures are asked for in the size of the largest stream that runs, so
//! that stream is filled in one pass without scaling; above 1920 pixels of width they are asked
//! for at half the size and every pixel is written four times.
//!
//! The video system of a camera goes away now and then: it is restarted for maintenance, and it
//! restarts every stream when the rotation or the capture mode changes. So nothing here is
//! opened once and trusted for good. The stream of pictures is opened again by `Feed`, the
//! overlays are made again by `Stage` when the streams are back, and while no new picture comes
//! the overlays are taken out of the video, so that nobody looks at a picture that stands still
//! and takes it for live. When the overlay library itself stops working, the stage is closed and
//! opened anew.

use crate::filter::{direct, hidden, moved, moving, painted, patches, scaled, tones, Chroma, Look, Luma, Patch, Rect, Scene};
use acapkit_axo::{Area, Stage};
use acapkit_json as json;
use acapkit_vdo::{Feed, Next, Pixels, Stream, Want};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long the last picture may stay in the video when no new one comes.
const STALE: Duration = Duration::from_millis(1000);
/// How long the stage may fail to get an overlay onto any stream before it is opened anew.
const STUCK: Duration = Duration::from_secs(10);
/// The pause before a stage that could not be opened is tried again.
const STAGE_AGAIN: Duration = Duration::from_secs(5);
/// Pictures a second that the camera is asked for. It gives what it has.
const RATE: f64 = 60.0;
/// The widest pictures that are worked on pixel for pixel. A wider stream gets every pixel twice.
const WIDEST: u32 = 1920;

/// What the user has set, as the thread reads it before every picture.
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub on: bool,
    pub area: Area,
    pub look: Look,
    /// The face filter: where heads are right now (left, top, right, bottom in fractions of
    /// the picture), and why they cannot be known when they cannot.
    pub heads: Vec<crate::filter::Head>,
    /// The user's own pictures, for the mask that shows them.
    pub pictures: Vec<crate::filter::Sprite>,
    pub trouble: String,
}

/// What the thread is doing, for the page.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Status {
    /// off, starting, running, idle (nobody watches), restarting (the video system is away) or
    /// unavailable (this device cannot do it).
    pub phase: &'static str,
    /// A sentence that says why it is not running, when it is not.
    pub why: String,
    /// Filtered pictures shown in the last second.
    pub fps: f64,
    /// Milliseconds one picture took, from the camera's pixels to the overlays shown.
    pub ms: f64,
    /// The size of the pictures the camera gives the filter.
    pub capture: Option<(u32, u32)>,
    /// The streams the filter is drawn on: number, width, height.
    pub streams: Vec<(u32, u32, u32)>,
    /// How many times the stream of pictures had to be opened again.
    pub reopened: u64,
    /// The face filter: how many heads are hidden right now. None for every other kind.
    pub faces: Option<usize>,
}

impl Status {
    pub fn to_json(&self) -> String {
        let streams: Vec<String> = self.streams.iter().map(|(id, w, h)| format!("{{\"id\":{id},\"width\":{w},\"height\":{h}}}")).collect();
        let capture = self.capture.map(|(w, h)| format!("{{\"width\":{w},\"height\":{h}}}")).unwrap_or("null".into());
        format!(
            "{{\"phase\":{},\"why\":{},\"fps\":{},\"ms\":{},\"capture\":{capture},\"streams\":{},\"reopened\":{},\"faces\":{}}}",
            json::string(if self.phase.is_empty() { "off" } else { self.phase }),
            json::string(&self.why),
            json::number(self.fps, 1),
            json::number(self.ms, 1),
            json::list(&streams),
            self.reopened,
            self.faces.map(|n| n.to_string()).unwrap_or("null".into())
        )
    }
}

/// What the thread shares with the routes.
pub struct Shared {
    status: Mutex<Status>,
    config: Box<dyn Fn() -> Config + Send + Sync>,
}

impl Shared {
    pub fn new(config: impl Fn() -> Config + Send + Sync + 'static) -> Arc<Shared> {
        Arc::new(Shared { status: Mutex::new(Status { phase: "off", ..Status::default() }), config: Box::new(config) })
    }
    /// What the user has set, as the thread reads it now.
    #[cfg(test)]
    pub fn config(&self) -> Config {
        (self.config)()
    }
    pub fn status(&self) -> Status {
        self.status.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    fn say(&self, change: impl FnOnce(&mut Status)) {
        change(&mut self.status.lock().unwrap_or_else(|e| e.into_inner()));
    }
    /// A phase in which nothing is shown.
    fn rest(&self, phase: &'static str, why: String) {
        self.say(|s| {
            s.phase = phase;
            s.why = why;
            s.fps = 0.0;
            s.ms = 0.0;
            s.streams.clear();
            s.faces = None;
            if phase != "restarting" {
                s.capture = None;
            }
        });
    }
}

/// The size of the pictures to work on for these streams: that of the largest stream, or half
/// of it when it is wider than [`WIDEST`]. Even numbers.
pub fn size_for(streams: &[Stream]) -> (u32, u32) {
    let Some(largest) = streams.iter().max_by_key(|s| s.width as u64 * s.height as u64) else { return (1280, 720) };
    let by = if largest.width > WIDEST { 2 } else { 1 };
    ((largest.width / by).max(2) & !1, (largest.height / by).max(2) & !1)
}

/// How a stream whose overlay is `width` x `height` pixels is filled from pictures in which the
/// area is `area` pixels: pixel for pixel (1), every pixel twice (2), or by the nearest (0). The
/// stream's area and the pictures' area are rounded on their own, so a pixel or two may differ.
fn times(area: (u32, u32), width: usize, height: usize) -> usize {
    let near = |by: usize, slack: usize| width.abs_diff(area.0 as usize * by) <= slack && height.abs_diff(area.1 as usize * by) <= slack && width % by == 0 && height % by == 0;
    if near(1, 2) {
        1
    } else if near(2, 4) {
        2
    } else {
        0
    }
}

/// Waits a moment in steps, so that a request to stop is noticed.
fn nap(time: Duration) {
    let end = Instant::now() + time;
    while !acapkit_sys::stop::asked() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20).min(end.saturating_duration_since(Instant::now())));
    }
}

/// Runs until the app is asked to stop. When it returns, nothing of the app is in the video.
pub fn run(shared: Arc<Shared>, detector: Arc<crate::faces::Faces>) {
    // The tests of the build run on another processor than the camera's: the fast paths are
    // tried here once against the plain ones, and a difference is said.
    if let Err(why) = crate::filter::check() {
        eprintln!("filters: {why}");
    }
    let mut stage: Option<Stage> = None;
    let mut stage_again = Instant::now();
    // Since when no stream took an overlay although somebody watches.
    let mut stuck: Option<Instant> = None;
    // The app's own stream of pictures, also for a while after it was closed: the list of the
    // camera's streams is read only now and then and still names it.
    let mut own: Vec<u32> = Vec::new();
    let mut feed: Option<Feed> = None;
    let mut fresh = Instant::now();
    // The tones of the area, for streams that are neither as large as the pictures nor twice that.
    let mut map: Vec<u8> = Vec::new();
    // The motion look: the picture before, and the area that is of.
    let mut ground: Vec<u8> = Vec::new();
    let mut ground_of: Option<(Rect, usize, usize)> = None;
    // The face filter: the places to hide in this picture.
    let mut hides: Vec<Patch> = Vec::new();
    let (mut second, mut shown, mut spent) = (Instant::now(), 0u32, 0.0f64);
    while !acapkit_sys::stop::asked() {
        let config = (shared.config)();
        if !config.on {
            // Off: the overlays leave the video and the camera's scaler is free again.
            stage = None;
            feed = None;
            shared.rest("off", String::new());
            nap(Duration::from_millis(200));
            continue;
        }
        if stage.is_none() {
            if Instant::now() < stage_again {
                nap(Duration::from_millis(200));
                continue;
            }
            match Stage::open(1) {
                Ok(opened) => {
                    shared.say(|s| {
                        s.phase = "starting";
                        s.why.clear();
                    });
                    stuck = None;
                    stage = Some(opened);
                }
                Err(why) => {
                    eprintln!("filters: the filter cannot run: {why}");
                    shared.rest("unavailable", why);
                    stage_again = Instant::now() + STAGE_AGAIN;
                    continue;
                }
            }
        }
        let Some(now) = stage.as_mut() else { continue };
        now.set_area(config.area);
        // The app's own stream of pictures is listed among the camera's streams: it gets no overlay.
        if let Some(capture) = feed.as_ref().and_then(|f| f.capture()) {
            own = vec![capture.id];
        }
        now.skip(&own);
        if let Some(why) = now.silent() {
            // The video system does not answer, as while it is restarted. Everything is let go;
            // the stage goes on asking and the feed opens again when pictures are wanted.
            now.clear();
            if let Some(feed) = feed.as_mut() {
                feed.close();
            }
            shared.rest("restarting", why);
            nap(Duration::from_millis(200));
            continue;
        }
        let viewers = now.viewers();
        if viewers.is_empty() {
            // Nobody watches or records: no pictures are taken and nothing is drawn.
            now.clear();
            if let Some(feed) = feed.as_mut() {
                feed.close();
            }
            stuck = None;
            shared.rest("idle", String::new());
            nap(Duration::from_millis(200));
            continue;
        }
        let size = size_for(&viewers);
        let want = Want::channel(1).size(size.0, size.1).fps(RATE).pixels(Pixels::Nv12);
        let feed = feed.get_or_insert_with(|| {
            fresh = Instant::now();
            Feed::new(want)
        });
        feed.set(want);
        let frame = match feed.next(Duration::from_millis(100)) {
            Next::Frame(frame) => frame,
            Next::Nothing => {
                if fresh.elapsed() > STALE {
                    now.clear();
                }
                continue;
            }
            Next::Down => {
                // No stream of pictures right now. What is in the video is old: it goes.
                if fresh.elapsed() > STALE {
                    now.clear();
                }
                let why = feed.why();
                let expected = feed.error().is_some_and(|e| e.expected);
                if shared.status().why != why && !expected {
                    eprintln!("filters: no pictures from the camera: {why}");
                }
                shared.rest("restarting", why);
                continue;
            }
        };
        let started = Instant::now();
        fresh = started;
        let Some(capture) = feed.capture() else { continue };
        own = vec![capture.id];
        now.skip(&own);
        let plane = frame.luma();
        let look = &config.look;
        // The colour of the picture, for a filter that paints with it.
        let faces = matches!(look.scene, Scene::Faces { .. });
        let chroma = (look.paint.is_some() || faces).then(|| frame.chroma()).flatten().map(|c| Chroma { data: c.data, pitch: c.pitch as usize });
        let luma = Luma { data: plane.data, pitch: plane.pitch as usize, width: plane.width as usize, height: plane.height as usize, chroma };
        let area = now.area();
        // The area in the pixels of the pictures, as the stage works it out for a stream.
        let inside = area.pixels(&Stream { id: 0, width: plane.width, height: plane.height, channel: 1 });
        // A stream of any other size than the pictures or twice that takes its pixels from the
        // tones of the area. They are worked out once, and then a stream as large as the
        // pictures takes them too: the tones are the dear half of the work.
        let mut mapped: Option<Rect> = None;
        let mut motion: Option<Rect> = None;
        if look.scene == Scene::Motion {
            // Compared with the picture before, once; every stream is filled from that.
            let rect = Rect::of(luma.width, luma.height, area.x, area.y, area.width, area.height);
            let of = Some((rect, luma.width, luma.height));
            match moving(&luma, rect, &mut ground, ground_of != of, look) {
                Ok(()) => (ground_of, motion) = (of, Some(rect)),
                Err(_) => ground_of = None,
            }
        } else {
            ground_of = None;
        }
        if faces {
            // The detector looks at this picture when it is done with the one before.
            detector.offer(&luma);
            patches(&luma, &config.heads, &config.pictures, look, &mut hides);
        }
        if !faces && motion.is_none() && viewers.iter().filter(|s| s.id != capture.id).any(|s| {
            let (width, height) = area.pixels(s);
            times(inside, width as usize, height as usize) == 0
        }) {
            let rect = Rect::of(luma.width, luma.height, area.x, area.y, area.width, area.height);
            if tones(&luma, rect, &mut map, look).is_ok() {
                mapped = Some(rect);
            }
        }
        let drawn = now.write(|out, width, height, pitch| {
            let by = times(inside, width, height);
            if faces {
                return hidden(&hides, [area.x, area.y, area.width, area.height], out, width, height, pitch);
            }
            if let Some(rect) = motion {
                return moved(&ground, rect.width, rect.height, out, width, height, pitch);
            }
            match mapped {
                Some(rect) if by != 2 && look.paint.is_some() => painted(&map, &luma, rect, out, width, height, pitch, look),
                Some(rect) if by != 2 => scaled(&map, rect.width, rect.height, out, width, height, pitch, look),
                _ => {
                    direct(&luma, Rect::at(luma.width, luma.height, area.x, area.y, width / by.max(1), height / by.max(1)), by.max(1), out, width, height, pitch, look);
                }
            }
        });
        // The camera has its memory back.
        drop(frame);
        if drawn.drawn > 0 {
            shown += 1;
            spent += started.elapsed().as_secs_f64() * 1000.0;
        }
        // Somebody watches and no stream takes an overlay: after a while the overlay library is
        // opened anew, which is what helps when it lost its service.
        stuck = if drawn.streams == 0 { stuck.or(Some(Instant::now())) } else { None };
        let said = now.said().map(str::to_string);
        if stuck.is_some_and(|since| since.elapsed() > STUCK) {
            eprintln!("filters: no stream takes an overlay ({}), opening the overlays anew", said.clone().unwrap_or_default());
            stage = None;
            stage_again = Instant::now() + Duration::from_secs(1);
            shared.rest("restarting", said.unwrap_or("The camera's streams take no overlay".into()));
            continue;
        }
        let lasted = second.elapsed().as_secs_f64();
        let (size, reopened) = ((capture.width, capture.height), feed.opened().saturating_sub(1));
        let streams: Vec<(u32, u32, u32)> = viewers.iter().filter(|s| s.id != capture.id).map(|s| (s.id, s.width, s.height)).collect();
        shared.say(|s| {
            s.phase = if drawn.streams > 0 { "running" } else { "starting" };
            s.why = said.unwrap_or_else(|| config.trouble.clone());
            s.capture = Some(size);
            s.streams = streams;
            s.reopened = reopened;
            s.faces = faces.then_some(hides.len());
            if lasted >= 1.0 {
                s.fps = shown as f64 / lasted;
                s.ms = if shown > 0 { spent / shown as f64 } else { 0.0 };
            }
        });
        if lasted >= 1.0 {
            (second, shown, spent) = (Instant::now(), 0, 0.0);
        }
    }
    // The overlays leave the video before the process ends.
    drop(stage);
    shared.rest("off", String::new());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_status_is_a_document_the_page_reads() {
        let s = Status { phase: "running", why: "A \"why\"".into(), fps: 59.96, ms: 7.26, capture: Some((1920, 1080)), streams: vec![(7, 3840, 2160)], reopened: 2, faces: Some(1) };
        assert_eq!(s.to_json(), "{\"phase\":\"running\",\"why\":\"A \\\"why\\\"\",\"fps\":60,\"ms\":7.3,\"capture\":{\"width\":1920,\"height\":1080},\"streams\":[{\"id\":7,\"width\":3840,\"height\":2160}],\"reopened\":2,\"faces\":1}");
        assert!(Status::default().to_json().ends_with(",\"faces\":null}"));
        assert!(Status::default().to_json().starts_with("{\"phase\":\"off\",\"why\":\"\",\"fps\":0,\"ms\":0,\"capture\":null,\"streams\":[]"));
    }

    #[test]
    fn the_pictures_have_the_size_of_the_largest_stream_or_half_of_a_very_large_one() {
        let stream = |width, height| Stream { id: 1, width, height, channel: 1 };
        assert_eq!(size_for(&[stream(1280, 720), stream(1920, 1080), stream(640, 360)]), (1920, 1080));
        assert_eq!(size_for(&[stream(3840, 2160), stream(1280, 720)]), (1920, 1080));
        assert_eq!(size_for(&[stream(2592, 1944)]), (1296, 972));
        assert_eq!(size_for(&[]), (1280, 720));
    }

    #[test]
    fn a_stream_is_filled_pixel_for_pixel_twice_or_by_the_nearest() {
        assert_eq!(times((1920, 1080), 1920, 1080), 1);
        assert_eq!(times((1920, 1080), 3840, 2160), 2);
        assert_eq!(times((1920, 1080), 1280, 720), 0);
        // An area is rounded for the stream and for the pictures on its own.
        assert_eq!(times((640, 360), 1282, 718), 2);
        assert_eq!(times((640, 360), 642, 360), 1);
    }
}
