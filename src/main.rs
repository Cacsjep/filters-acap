//! Filters: Replaces the picture, or an area of it, with a filtered one (edges, a sketch, a pencil
//! drawing), on every stream of the camera.
//!
//! Routes are registered with the lowest user level that may call them. The build reads this
//! table and writes the proxy entries of the manifest from it.
//!
//!   GET  api/view/info          name, version, what is missing
//!   GET  api/view/state         what the filter is doing
//!   GET  api/view/state/watch   the same twice a second, as server-sent events
//!   GET  api/view/area          where on the picture the filter is
//!   GET  api/op/area            the same, for who may place it
//!   PUT  api/op/area            sets it: {"whole":true} or {"whole":false,"x":..,"y":..,"w":..,"h":..}
//!   GET  api/view/filter        the filter and its look, to look at
//!   GET  api/op/filter          the same, for <ak-params>; PUT changes it
//!
//! Who may do what: a viewer sees the live picture and what the filter is doing. An operator
//! switches the filter on and off, places it, chooses its kind and sets its three values. There
//! is nothing else to set: the size and rate of the pictures follow the streams that run.

mod emoji;
mod faces;
mod filter;
mod render;
mod stickers;

use acapkit_axo::Area;
use acapkit_data::{Field, Files, Folder, Limits, Settings};
use acapkit_http::{document, error, send_event, Answer, App, Level};
use acapkit_json as json;
use filter::{Look, Paint};
use render::{Config, Shared};
use std::sync::{Arc, Mutex};
use std::time::Duration;

include!(concat!(env!("OUT_DIR"), "/pages.rs"));

/// The kinds that draw the edges of the picture: they have a strength, a threshold and a colour.
const LINES: [&str; 6] = ["edges", "sketch", "pencil", "outline", "cartoon", "ghibli"];

/// The filter: on or off, its kind, and the few values that belong to the kind; the face filter
/// has a mode, and its values belong to the mode. The
/// form shows a value only while its kind is chosen; all of them are kept.
fn fields() -> Vec<Field> {
    vec![
        Field::flag("on", "Filter").hint("For everyone who watches or records"),
        Field::choice("kind", "Kind", &[("edges", "Edges on black"), ("sketch", "Sketch on white"), ("pencil", "Pencil drawing"), ("outline", "Edges over the picture"), ("cartoon", "Cartoon"), ("ghibli", "Ghibli style"), ("heat", "Heat look"), ("hlc", "Highlights (HLC)"), ("motion", "Motion only"), ("face", "Face filter (Beta)")]),
        Field::number("gain", "Strength", 1.0, 10.0).step(0.5).default(3.0).hint("How strong the edges are").when("kind", &LINES),
        Field::number("least", "Threshold", 0.0, 50.0).unit("%").default(8.0).hint("Weaker edges are left out").when("kind", &LINES),
        Field::choice("ink", "Colour", &[("plain", "Plain"), ("green", "Green"), ("amber", "Amber"), ("cyan", "Cyan"), ("magenta", "Magenta"), ("red", "Red")]).hint("Of the edges").when("kind", &LINES),
        Field::number("contrast", "Contrast", 1.0, 5.0).step(0.25).default(1.0).hint("How fast the colours change").when("kind", &["heat"]),
        Field::number("black", "Black level", 0.0, 50.0).unit("%").default(0.0).hint("Darker than this is black").when("kind", &["heat"]),
        Field::number("bright", "Level", 50.0, 100.0).unit("%").default(85.0).hint("Brighter than this is covered").when("kind", &["hlc"]),
        Field::number("dim", "Strength", 1.0, 10.0).default(6.0).hint("How fast the cover becomes whole").when("kind", &["hlc"]),
        Field::choice("cover", "Cover", &[("black", "Black"), ("grey", "Grey")]).hint("What lies over a bright place").when("kind", &["hlc"]),
        Field::number("sense", "Sensitivity", 1.0, 10.0).default(5.0).hint("10 shows the slightest change").when("kind", &["motion"]),
        Field::choice("mask", "Mode", &[("blur", "Blur"), ("pixels", "Pixelate"), ("emoji", "Emoji"), ("edges", "Edges"), ("glasses", "Glasses"), ("hat", "Hats"), ("moustache", "Moustaches"), ("custom", "Custom pictures")]).hint("What lies over a face").when("kind", &["face"]),
        // Each belongs to some of the modes: what does nothing in a mode is not shown in it.
        Field::number("coarse", "Strength", 1.0, 10.0).default(6.0).hint("10 leaves the least of a face").when("mask", &["blur", "pixels"]),
        Field::number("margin", "Margin", 0.0, 100.0).step(5.0).unit("%").default(30.0).hint("Covered around the head").when("mask", &["blur", "pixels", "emoji", "edges", "custom"]),
        Field::number("size", "Size", 50.0, 200.0).step(10.0).unit("%").default(100.0).hint("Of what the face wears").when("mask", &["glasses", "hat", "moustache"]),
    ]
}

/// Where the filter is: the whole picture, or a rectangle of it. The rectangle is kept while the
/// whole picture is chosen, so that it is still there when the user goes back to it.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Place {
    whole: bool,
    part: Area,
}

impl Place {
    const FIRST: Place = Place { whole: true, part: Area { x: 0.25, y: 0.25, width: 0.5, height: 0.5 } };

    fn area(&self) -> Area {
        if self.whole {
            Area::FULL
        } else {
            self.part
        }
    }

    fn to_json(self) -> String {
        let n = |v: f64| json::number(v, 4);
        format!("{{\"whole\":{},\"x\":{},\"y\":{},\"w\":{},\"h\":{}}}", self.whole, n(self.part.x), n(self.part.y), n(self.part.width), n(self.part.height))
    }

    /// Reads what a page sent, or the file. What is left out stays as it is. A refusal is a
    /// sentence for the user.
    fn read(self, text: &str) -> Result<Place, String> {
        let doc = json::parse(text).map_err(|_| "The place of the filter could not be read".to_string())?;
        let mut place = self;
        if let Some(whole) = doc.get("whole") {
            place.whole = whole.as_bool().ok_or("\"whole\" is true or false")?;
        }
        let mut part = place.part;
        for (key, slot) in [("x", &mut part.x), ("y", &mut part.y), ("w", &mut part.width), ("h", &mut part.height)] {
            if let Some(value) = doc.get(key) {
                let n = value.as_f64().filter(|n| n.is_finite() && (0.0..=1.0).contains(n)).ok_or(format!("\"{key}\" is a number from 0 to 1, a fraction of the picture"))?;
                *slot = n;
            }
        }
        // What hangs over the edge is cut off first: the least size is asked of what is left.
        let part = part.inside();
        if part.width < 0.02 || part.height < 0.02 {
            return Err("The area is too small: make it at least a fiftieth of the picture in each direction".into());
        }
        place.part = part;
        Ok(place)
    }
}

fn colour(name: &str) -> [f32; 3] {
    match name {
        "black" => [0.0, 0.0, 0.0],
        // Greys, which are written with a third of the work of a colour.
        "graphite" => [0.18, 0.18, 0.18],
        "umber" => [0.35, 0.24, 0.18],
        "sheet" => [0.96, 0.96, 0.96],
        "green" => [0.2, 1.0, 0.35],
        "amber" => [1.0, 0.72, 0.1],
        "cyan" => [0.1, 0.9, 1.0],
        "magenta" => [1.0, 0.2, 0.9],
        "red" => [1.0, 0.2, 0.15],
        _ => [1.0, 1.0, 1.0],
    }
}

/// What the render thread works with, put together from what the user sets.
fn config(filter: &Settings, place: Place) -> Config {
    // A kind of filter is a paper and what "plain" ink means on it.
    let kind = filter.text("kind");
    let (paper, plain) = match kind.as_str() {
        "sketch" => ("white", "black"),
        "pencil" => ("sheet", "graphite"),
        // In colour the picture itself is the paper, and the edges are lines on it.
        "cartoon" => ("black", "black"),
        "ghibli" => ("black", "umber"),
        _ => ("black", "white"),
    };
    let ink = filter.text("ink");
    let look = Look::new(filter.number("gain") as f32, (filter.number("least") / 100.0) as f32, colour(if ink == "plain" { plain } else { &ink }), colour(paper), kind == "outline", kind == "pencil");
    let look = match kind.as_str() {
        "cartoon" => look.with(Paint::CARTOON),
        "ghibli" => look.with(Paint::GHIBLI),
        // The brightness times the contrast, from the black level on. The look reads the
        // threshold in quarters, and makes of a strength g a factor of (g + 16) / 32.
        "heat" => Look::bytes((filter.number("black") / 100.0 * 255.0 / 4.0).round() as u8, (filter.number("contrast") * 32.0 - 16.0).round() as u8, false, [0; 3], [0; 3], false).heat(),
        // Covered from the level on. The look reads the threshold in quarters, and makes of a
        // strength g a factor of (g + 16) / 32: 1 for the strength 1, about 8 for the strength 10.
        "hlc" => {
            let factor = 1.0 + (filter.number("dim") - 1.0) * 0.8;
            let shade = if filter.text("cover") == "grey" { [96; 3] } else { [0; 3] };
            Look::bytes((filter.number("bright") / 100.0 * 255.0 / 4.0).round().min(63.0) as u8, (factor * 32.0 - 16.0).round() as u8, false, shade, [0; 3], true).glare()
        }
        // A place moves when it differs by more than 2 for the sensitivity 10, and 2 more
        // for every step below, up to 20; from there it is cut out within a few steps.
        "motion" => Look::bytes((11.0 - filter.number("sense")).round() as u8, 48, false, [0; 3], [0; 3], false).motion(),
        // A head as 13 pieces of colour across for the strength 1, down to 4 for the strength 10.
        "face" => {
            let mask = match filter.text("mask").as_str() {
                "pixels" => filter::Mask::Pixels,
                "emoji" => filter::Mask::Emoji,
                "edges" => filter::Mask::Edges,
                "glasses" => filter::Mask::Glasses,
                "hat" => filter::Mask::Hat,
                "moustache" => filter::Mask::Moustache,
                "custom" => filter::Mask::Custom,
                _ => filter::Mask::Blur,
            };
            look.faces((14.0 - filter.number("coarse")).round() as u8, filter.number("margin").round() as u8, filter.number("size").round() as u8, mask)
        }
        _ => look,
    };
    Config { on: filter.flag("on"), area: place.area(), look, heads: Vec::new(), pictures: Vec::new(), trouble: String::new() }
}

/// The side of one of the user's own pictures, as the page sends it: this many pixels across
/// and down, each red, green, blue and cover.
const PICTURE: usize = 256;
/// How many pictures the user may keep.
const PICTURES: usize = 12;

/// One of the user's pictures from its bytes as the page sent them, in the overlay's own form.
/// None when it is not exactly one picture.
fn picture(bytes: &[u8]) -> Option<filter::Sprite> {
    if bytes.len() != PICTURE * PICTURE * 4 {
        return None;
    }
    let by = |colour: u8, cover: u8| ((colour as u32 * cover as u32 + 127) / 255) as u8;
    let pixels = bytes.chunks_exact(4).map(|p| [by(p[2], p[3]), by(p[1], p[3]), by(p[0], p[3]), p[3]]).collect();
    Some(filter::Sprite { pixels: Arc::new(pixels), width: PICTURE, height: PICTURE })
}

/// The user's pictures as they lie in the folder, by name. A file that is no picture is left out.
fn pictures(files: &Files) -> Vec<filter::Sprite> {
    let mut entries = files.list().unwrap_or_default();
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    entries.iter().filter_map(|e| files.path(&e.name)).filter_map(|path| std::fs::read(path).ok()).filter_map(|bytes| picture(&bytes)).collect()
}

/// Everything the routes and the render thread share.
struct Parts {
    filter: Arc<Settings>,
    place: Arc<Mutex<Place>>,
    /// Where the place is kept, when the app's folder can be used.
    folder: Option<Folder>,
    shared: Arc<Shared>,
    /// Where faces are in the picture, for the face filter.
    faces: Arc<faces::Faces>,
    /// The user's own pictures for the face filter, as files.
    pictures: Arc<Files>,
}

impl Parts {
    /// `folder`: the app's data folder, where there is one.
    fn new(folder: Option<Folder>, said: &mut Vec<String>) -> Parts {
        let filter = Arc::new(match &folder {
            Some(folder) => {
                let (settings, wrong) = Settings::open(fields(), folder, "filter.json");
                said.extend(wrong);
                settings
            }
            None => Settings::new(fields()),
        });
        let kept = folder.as_ref().and_then(|f| f.read("place.json").ok().flatten());
        let place = match kept.map(|text| Place::FIRST.read(&text)) {
            Some(Ok(place)) => place,
            Some(Err(why)) => {
                said.push(format!("The kept place of the filter is not used: {why}"));
                Place::FIRST
            }
            None => Place::FIRST,
        };
        let place = Arc::new(Mutex::new(place));
        let faces = faces::Faces::new();
        // Without a folder of the app's own the pictures last as long as the device is up.
        let files = folder.as_ref().and_then(|f| Files::open(f, "pictures").ok()).or_else(|| Files::at(std::env::temp_dir().join("filters-pictures")).ok());
        let files = Arc::new(files.expect("a folder for pictures").limits(Limits { file: (PICTURE * PICTURE * 4) as u64, total: (PICTURE * PICTURE * 4 * PICTURES) as u64, count: PICTURES, endings: vec!["rgba".into()], reserve: 0 }));
        let loaded = Arc::new(Mutex::new(pictures(&files)));
        {
            let (files, loaded) = (files.clone(), loaded.clone());
            let again = files.clone();
            files.on_change(move || *loaded.lock().unwrap_or_else(|e| e.into_inner()) = pictures(&again));
        }
        let shared = {
            let (filter, place, faces) = (filter.clone(), place.clone(), faces.clone());
            Shared::new(move || {
                let mut config = config(&filter, *place.lock().unwrap_or_else(|e| e.into_inner()));
                if matches!(config.look.scene, filter::Scene::Faces { .. }) {
                    config.heads = faces.heads(std::time::Instant::now());
                    config.trouble = faces.why();
                    if matches!(config.look.scene, filter::Scene::Faces { mask: filter::Mask::Custom, .. }) {
                        config.pictures = loaded.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    }
                }
                config
            })
        };
        Parts { filter, place, folder, shared, faces, pictures: files }
    }
}

/// `missing` is what this device does not have, each with the reason; api/view/info says it.
fn app(parts: Parts, missing: Vec<(String, String)>) -> App {
    let Parts { filter, place, folder, shared, faces: _, pictures } = parts;
    let (for_state, for_watch, for_area, for_op, for_put) = (shared.clone(), shared, place.clone(), place.clone(), place);
    let app = App::new("filters", env!("CARGO_PKG_VERSION"), 3628)
        .overlay()
        .dlpu()
        .pages(Level::Viewer, PAGES)
        .info(missing)
        .get(Level::Viewer, "state", "Says what the filter is doing: its phase, pictures a second, the streams it is drawn on, and why it is not running when it is not.", move |_, _| document(for_state.status().to_json()))
        .get(Level::Viewer, "state/watch", "What the filter is doing, twice a second, as server-sent events.", move |_, _| {
            let shared = for_watch.clone();
            Answer::Stream(Box::new(move |stream| {
                if send_event(stream, Some("ready"), "{}").is_err() {
                    return;
                }
                // Until the page is gone or the app stops.
                while !acapkit_sys::stop::asked() && send_event(stream, None, &shared.status().to_json()).is_ok() {
                    std::thread::sleep(Duration::from_millis(500));
                }
            }))
        })
        .get(Level::Viewer, "area", "Where on the picture the filter is: the whole picture, or a rectangle in fractions of it.", move |_, _| document(for_area.lock().unwrap_or_else(|e| e.into_inner()).to_json()))
        .get(Level::Operator, "area", "The same for a user who may place the filter: a page that can read it here lets the user change it.", move |_, _| document(for_op.lock().unwrap_or_else(|e| e.into_inner()).to_json()))
        .put(Level::Operator, "area", "Places the filter: {\"whole\":true} for the whole picture, or {\"whole\":false,\"x\":..,\"y\":..,\"w\":..,\"h\":..} in fractions of the picture.", move |r, _| {
            let mut place = for_put.lock().unwrap_or_else(|e| e.into_inner());
            match place.read(&String::from_utf8_lossy(&r.body)) {
                Ok(next) => {
                    if let Some(folder) = &folder {
                        if let Err(why) = folder.write("place.json", &next.to_json()) {
                            return error(500, &format!("The place could not be kept: {why}"));
                        }
                    }
                    *place = next;
                    document(next.to_json())
                }
                Err(why) => error(422, &why),
            }
        });
    // For another system (a video management system, a rule of the camera): one address that
    // switches the filter on and one that switches it off, without a body.
    let switch = |filter: &Arc<Settings>, on: bool| match filter.set(&[("on", json::Value::Bool(on))]) {
        Ok(()) => document(format!("{{\"on\":{on}}}")),
        Err(why) => error(500, &why),
    };
    let (for_on, for_off) = (filter.clone(), filter.clone());
    let app = app
        .post(Level::Operator, "on", "Switches the filter on. No body is needed. Kind, strength and area stay as they are set.", move |_, _| switch(&for_on, true))
        .post(Level::Operator, "off", "Switches the filter off: the camera's own picture is back on every stream. No body is needed.", move |_, _| switch(&for_off, false));
    // A viewer may look at the filter; an operator sets it.
    let app = acapkit_data::file_routes_at(app, Level::Viewer, Level::Operator, "pictures", pictures);
    acapkit_data::routes_at(app, Level::Viewer, Level::Operator, "filter", filter)
}

fn main() {
    acapkit_sys::stop::listen();
    // What this device does not have is said in api/view/info, with the reason.
    let mut missing = Vec::new();
    let mut said = Vec::new();
    let folder = Folder::app().map_err(|why| missing.push(("Keeping settings".to_string(), format!("They are lost when the app stops: {why}")))).ok();
    let parts = Parts::new(folder, &mut said);
    for sentence in said {
        eprintln!("filters: {sentence}");
    }
    // `--describe` (the build asks for the routes) starts nothing.
    let describe = std::env::args().any(|a| a == "--describe");
    if !describe {
        // The detector that finds faces, for the face filter.
        parts.faces.watch();
        let (shared, faces) = (parts.shared.clone(), parts.faces.clone());
        match std::thread::Builder::new().name("render".into()).spawn(move || render::run(shared, faces)) {
            // When the camera stops the app, the overlays leave the video before the process ends.
            Ok(thread) => acapkit_sys::stop::then(move || {
                let _ = thread.join();
                eprintln!("filters stops");
            }),
            Err(why) => missing.push(("The filter".to_string(), format!("Its thread could not start: {why}"))),
        }
    }
    if let Err(e) = app(parts, missing).run() {
        eprintln!("filters could not start: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acapkit_http::Request;

    #[test]
    fn a_picture_of_the_user_is_taken_when_it_is_exactly_one_and_its_clear_parts_stay_clear() {
        let mut bytes = vec![0u8; PICTURE * PICTURE * 4];
        bytes[..8].copy_from_slice(&[200, 100, 50, 255, 200, 100, 50, 128]);
        let sprite = picture(&bytes).expect("a picture");
        assert_eq!((sprite.width, sprite.height, sprite.pixels.len()), (PICTURE, PICTURE, PICTURE * PICTURE));
        // Blue, green, red, cover; a half clear pixel has half its colour.
        assert_eq!(sprite.pixels[0], [50, 100, 200, 255]);
        assert_eq!(sprite.pixels[1], [25, 50, 100, 128]);
        assert_eq!(sprite.pixels[2], [0, 0, 0, 0]);
        assert!(picture(&bytes[4..]).is_none());
        assert!(picture(&[]).is_none());
    }

    fn parts() -> Parts {
        Parts::new(None, &mut Vec::new())
    }

    fn app() -> App {
        super::app(parts(), Vec::new())
    }

    const HERE: [(&str, &str); 2] = [("Origin", "https://cam.example"), ("X-Forwarded-Host", "cam.example")];

    fn ask(app: &App, method: &str, path: &str, body: &str) -> (u16, String) {
        match app.handle(Request::new(method, &format!("/local/filters/{path}"), &HERE, body.as_bytes())) {
            Answer::Full(r) => (r.status, String::from_utf8_lossy(&r.body).into_owned()),
            _ => panic!("a whole answer"),
        }
    }

    #[test]
    fn the_app_says_who_it_is() {
        let (status, body) = ask(&app(), "GET", "api/view/info", "");
        assert_eq!(status, 200);
        assert!(body.contains("\"name\":\"filters\""));
    }

    #[test]
    fn the_filter_is_off_until_somebody_switches_it_on() {
        let a = app();
        let (status, body) = ask(&a, "GET", "api/view/state", "");
        assert_eq!(status, 200);
        assert!(body.starts_with("{\"phase\":\"off\""), "{body}");
        let (_, filter) = ask(&a, "GET", "api/view/filter", "");
        assert!(filter.contains("\"on\":false"), "{filter}");
    }

    #[test]
    fn an_operator_sets_the_filter_and_a_viewer_only_looks() {
        let a = app();
        assert_eq!(ask(&a, "PUT", "api/op/filter", "{\"on\":true,\"gain\":4.5}").0, 200);
        assert_eq!(ask(&a, "PUT", "api/op/filter", "{\"kind\":\"pencil\"}").0, 200);
        assert_eq!(ask(&a, "PUT", "api/op/filter", "{\"gain\":40}").0, 422);
        assert_eq!(ask(&a, "PUT", "api/op/filter", "{\"ink\":\"pink\"}").0, 422);
        assert_eq!(ask(&a, "PUT", "api/view/filter", "{\"on\":true}").0, 405);
        assert!(a.proxy().iter().any(|(path, _, access)| path == "api/op" && *access == "operator"));
        assert!(a.describe().contains("\"overlay\":true"));
        // Another system switches it with one address and no body.
        assert_eq!(ask(&a, "POST", "api/op/off", ""), (200, "{\"on\":false}".into()));
        assert!(ask(&a, "GET", "api/view/filter", "").1.contains("\"on\":false"));
        assert_eq!(ask(&a, "POST", "api/op/on", "").0, 200);
        assert!(ask(&a, "GET", "api/view/filter", "").1.contains("\"on\":true"));
        assert_eq!(ask(&a, "GET", "api/op/on", "").0, 405);
        // A page shows the switch, the kind and at most three values that belong to the kind.
        let doc = json::parse(&ask(&a, "GET", "api/view/filter", "").1).unwrap();
        let list = doc.get("fields").and_then(json::Value::as_list).unwrap().to_vec();
        let kinds: Vec<String> = list[1].get("options").and_then(json::Value::as_list).unwrap().iter().map(|o| o.get("value").and_then(json::Value::as_str).unwrap().to_string()).collect();
        assert_eq!(kinds.len(), 10);
        for kind in &kinds {
            let shown: Vec<&str> = list[2..]
                .iter()
                .filter(|f| f.get("when").and_then(|w| w.get("key")).and_then(json::Value::as_str) == Some("kind"))
                .filter(|f| f.get("when").and_then(|w| w.get("in")).and_then(json::Value::as_list).is_some_and(|l| l.iter().any(|v| v.as_str() == Some(kind))))
                .map(|f| f.get("key").and_then(json::Value::as_str).unwrap())
                .collect();
            let want: &[&str] = match kind.as_str() {
                "heat" => &["contrast", "black"],
                "hlc" => &["bright", "dim", "cover"],
                "motion" => &["sense"],
                "face" => &["mask"],
                _ => &["gain", "least", "ink"],
            };
            assert_eq!(shown, want, "{kind}");
        }
        // The values of the face filter belong to its modes, and every mode has one at least.
        let hang = |key: &str| list.iter().find(|f| f.get("key").and_then(json::Value::as_str) == Some(key)).and_then(|f| f.get("when")).map(|w| w.to_json()).unwrap();
        assert_eq!(hang("coarse"), r#"{"key":"mask","in":["blur","pixels"]}"#);
        assert_eq!(hang("margin"), r#"{"key":"mask","in":["blur","pixels","emoji","edges","custom"]}"#);
        assert_eq!(hang("size"), r#"{"key":"mask","in":["glasses","hat","moustache"]}"#);
        // No value is there for every kind.
        assert!(list[2..].iter().all(|f| f.get("when").is_some()));
    }

    #[test]
    fn the_filter_is_placed_in_fractions_of_the_picture() {
        let a = app();
        assert_eq!(ask(&a, "GET", "api/view/area", ""), (200, "{\"whole\":true,\"x\":0.25,\"y\":0.25,\"w\":0.5,\"h\":0.5}".into()));
        assert_eq!(ask(&a, "PUT", "api/op/area", "{\"whole\":false,\"x\":0.5,\"y\":0.1,\"w\":0.8,\"h\":0.3}"), (200, "{\"whole\":false,\"x\":0.5,\"y\":0.1,\"w\":0.5,\"h\":0.3}".into()));
        // Back to the whole picture: the rectangle is kept for the next time.
        assert_eq!(ask(&a, "PUT", "api/op/area", "{\"whole\":true}"), (200, "{\"whole\":true,\"x\":0.5,\"y\":0.1,\"w\":0.5,\"h\":0.3}".into()));
        assert_eq!(ask(&a, "PUT", "api/op/area", "{\"x\":3}").0, 422);
        assert_eq!(ask(&a, "PUT", "api/op/area", "{\"w\":0.001}").0, 422);
        // What is left inside the picture counts, not what was asked for.
        assert_eq!(ask(&a, "PUT", "api/op/area", "{\"whole\":false,\"x\":0.99,\"y\":0.99,\"w\":0.5,\"h\":0.5}").0, 422);
        assert_eq!(ask(&a, "PUT", "api/op/area", "not json").0, 422);
        assert_eq!(ask(&a, "PUT", "api/view/area", "{\"whole\":true}").0, 405);
    }

    #[test]
    fn a_kind_of_filter_is_a_paper_and_an_ink() {
        let p = parts();
        let set = |key: &str, value: &str| p.filter.set(&[(key, json::Value::Text(value.into()))]).unwrap();
        let c = config(&p.filter, Place::FIRST);
        assert_eq!((c.on, c.area), (false, Area::FULL));
        assert_eq!(c.look, Look::bytes(5, 48, false, [255, 255, 255], [0, 0, 0], false));
        // A sketch is dark on white, a pencil drawing graphite on a sheet.
        set("kind", "sketch");
        let look = config(&p.filter, Place::FIRST).look;
        assert_eq!((look.ink, look.paper, look.pencil), ([0, 0, 0], [255, 255, 255], false));
        set("kind", "pencil");
        let look = config(&p.filter, Place::FIRST).look;
        assert_eq!((look.ink, look.paper, look.pencil, look.see), ([46, 46, 46], [245, 245, 245], true, false));
        // In colour the picture is painted and the edges are lines: black, or a warm brown.
        set("kind", "cartoon");
        let look = config(&p.filter, Place::FIRST).look;
        assert_eq!((look.ink, look.paint, look.see), ([0, 0, 0], Some(Paint::CARTOON), false));
        set("kind", "ghibli");
        let look = config(&p.filter, Place::FIRST).look;
        assert_eq!((look.ink, look.paint), ([46, 61, 89], Some(Paint::GHIBLI)));
        // Highlight compensation covers what is brighter than its level and leaves the rest.
        set("kind", "hlc");
        let look = config(&p.filter, Place::FIRST).look;
        assert_eq!((look.scene, look.see, look.least, look.gain, look.ink), (filter::Scene::Glare, true, 54, 144, [0, 0, 0]));
        // Heat and motion have values of their own; strength, threshold and colour are not theirs.
        set("kind", "heat");
        set("ink", "red");
        let look = config(&p.filter, Place::FIRST).look;
        assert_eq!((look.scene, look.least, look.gain), (filter::Scene::Heat, 0, 16));
        p.filter.set(&[("contrast", json::Value::Number(2.0)), ("black", json::Value::Number(10.0))]).unwrap();
        let look = config(&p.filter, Place::FIRST).look;
        assert_eq!((look.least, look.gain), (6, 48));
        set("kind", "motion");
        let look = config(&p.filter, Place::FIRST).look;
        assert_eq!((look.scene, look.least, look.gain), (filter::Scene::Motion, 6, 48));
        p.filter.set(&[("sense", json::Value::Number(10.0))]).unwrap();
        assert_eq!(config(&p.filter, Place::FIRST).look.least, 1);
        p.filter.set(&[("sense", json::Value::Number(1.0))]).unwrap();
        assert_eq!(config(&p.filter, Place::FIRST).look.least, 10);
        set("ink", "plain");
        // The face filter: fewer pieces of colour the stronger, a margin, and blurred or in squares.
        set("kind", "face");
        assert_eq!(config(&p.filter, Place::FIRST).look.scene, filter::Scene::Faces { cells: 8, margin: 30, size: 100, mask: filter::Mask::Blur });
        set("mask", "pixels");
        p.filter.set(&[("coarse", json::Value::Number(10.0)), ("margin", json::Value::Number(0.0))]).unwrap();
        assert_eq!(config(&p.filter, Place::FIRST).look.scene, filter::Scene::Faces { cells: 4, margin: 0, size: 100, mask: filter::Mask::Pixels });
        set("mask", "emoji");
        assert_eq!(config(&p.filter, Place::FIRST).look.scene, filter::Scene::Faces { cells: 4, margin: 0, size: 100, mask: filter::Mask::Emoji });
        set("mask", "edges");
        assert_eq!(config(&p.filter, Place::FIRST).look.scene, filter::Scene::Faces { cells: 4, margin: 0, size: 100, mask: filter::Mask::Edges });
        // The thread is told where heads are, and why not when the camera does not say.
        assert!(p.shared.config().trouble.starts_with("Faces are not hidden"));
        // Over the picture the paper is see-through, and a colour stays a colour.
        set("kind", "outline");
        set("ink", "green");
        let c = config(&p.filter, Place { whole: false, ..Place::FIRST });
        assert_eq!((c.look.ink, c.look.paper, c.look.see, c.area), ([89, 255, 51], [0, 0, 0], true, Place::FIRST.part));
    }
}
