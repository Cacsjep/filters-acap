# Filters

Replaces the picture, or an area of it, with a filtered one on every stream: edges, a sketch, a
pencil drawing, a cartoon, a Ghibli style picture, a heat look, highlight compensation, motion only, or blurred faces
(found by a detector on the deep learning processor, `acapkit-larod`). The pixels are made on the CPU with NEON.

An app for Axis cameras, built with acapkit. The kit is the submodule `acapkit/`: design, web
components, Rust crates and the one tool. Do what the kit already does with the kit; do not
copy its code into this project, and do not change files under `acapkit/` for this app alone:
what the kit lacks goes to the kit as a pull request (see the end of this file).

## Read first

- `acapkit/CLAUDE.md`: the rules (offline, no caching, no inline scripts, density, motion, texts).
- `acapkit/docs/llms.txt` and `acapkit/docs/components.json`: every tag with its attributes,
  methods, events and routes. Generated, always current.
- `acapkit/reference/README.md`: what is known about the camera platform, with sources. Look
  there before trying something out on a camera.
- `acapkit/reference/compatibility.md`: what each crate and component needs from the device:
  the library, the manifest entry, the lowest AXIS OS, and what was tried. Read it before
  adding a crate, and raise `minOs` in `acap.json` when a part needs a newer AXIS OS.

## Layout

```
acap.json        name, friendly name, vendor, lowest AXIS OS. The manifest is written from it
                 and from the routes. All its keys: `acapkit/docs/llms.txt`, "acap.json".
Cargo.toml       the version of the app lives here, and only here
src/main.rs      the routes, each with the lowest user level that may call it
page/            the pages: index.html, app.js, app.css. The kit's UI is beside them as kit/.
site/            pictures for the website
.github/         build.yml (package, release on a tag) and pages.yml (website)
```

## Commands

```
cargo test                                                 tests on this machine
cargo run -- --addr 127.0.0.1:3628                         the app on this machine, without pages
node acapkit/tools/acap.mjs build .                        pages, tests, cross-build, package (build/*.eap)
node acapkit/tools/acap.mjs deploy . --env camera.env      install and start on the camera
node acapkit/tools/acap.mjs check .                        the pages: nothing inline, nothing from another host, no bare fetch
node acapkit/tools/acap.mjs camcheck . --env camera.env    the page on the camera in a headless browser; it only reads
                                                           (--write also sends a file to <ak-files> and removes it)
node acapkit/tools/acap.mjs testusers . --env camera.env   once: an operator and a viewer test account on the camera (ask the owner first)
node acapkit/tools/acap.mjs levels . --env camera.env      then: every level's address asked as every account
node acapkit/tools/acap.mjs fetch . api/view/info --env camera.env
node acapkit/tools/acap.mjs logs . --env camera.env
node acapkit/tools/acap.mjs site .                         the website into build/site (runs cargo on this machine)
```

The app listens on the local port 3628 (`App::new` in `src/main.rs`). Every app on one camera
needs a port of its own: change it there when another app has the same.

## How things are done here

- A route: `.get(Level::Operator, "events", "One sentence that says what it does.", handler)` in
  `src/main.rs`. It is reachable at `api/op/events` only. Never write proxy entries by hand: the
  build writes the manifest from the route table.
- Inside a handler, `|request, parts|`: a query value is `request.param("name")`, the body
  `request.body` (JSON with `acapkit_json::parse(..)`, then `.get("key")`, `.as_str()`,
  `.as_f64()`, `.as_bool()`), the verified user `request.user()`. Answer with `document(json)`,
  `ok()` or `error(422, "A sentence")`; a stream is `Answer::Stream` with `send_event`. State is
  shared as `Arc<..>`, a clone moved into the closure. `parts` are what matched `*` in the path.
  More: `acapkit/docs/llms.txt`, "Inside a route handler".
- One page for all users: give `<ak-params>` and `<ak-files>` the administrator's address. A
  user who is refused there gets the same address of a lower level and can change nothing, so
  add those routes with a lower read level (`Level::Viewer, Level::Admin`). In a view of your
  own use `getAllowed()` from `./kit/kit.js`, and an `<ak-empty>` when even that is refused.
- Events of the camera: `acapkit-event`. `acapkit_event::routes(app, Level::Operator, Source {
  vapix, events, stand_in })` gives the routes for `<ak-event-picker>` and `<ak-event-log>`;
  `Vapix::open("filters")` lists, `Events::open(..)` watches (`subscribe`, then `next(wait)`)
  and sends (`stateful(..).declare()`, `set(true)`). More: llms.txt, "Events of the camera";
  a whole app: `acapkit/examples/events`.
- A setting: add a `Field` to `fields()` in `src/main.rs` (`Field::text`, `number`, `flag`,
  `choice`, with `.hint()`, `.group()`, `.default()`). The form `<ak-params>` on the page shows it
  without a change to the page, the app checks every change, and the value is kept in
  `localdata/settings.json`. Read it with `settings.text("key")`, `.number(..)`, `.flag(..)`;
  `settings.on_change(..)` tells when the user changed something.
- Camera parameters (shown in the device's own settings page, part of its backup, readable by
  other systems through `param.cgi`): `acapkit-param`. `let params = Params::open("<appName>")?;`
  once. `params.get("Level")` is a parameter of the app, `params.get("root.Brand.ProdShortName")`
  any parameter of the device. Also `set`, `set_all`, `add`, `ensure`, `remove`, `list`,
  `on_change`. The library lets an app read only a few groups of the device and set none:
  `Params::open(..)?.through(vapix)` sends the others through the camera's `param.cgi`. Declare the app's parameters with `.param("Level", "10", &Type::choice(..).to_string())`
  on the `App`: the build writes them into the manifest. To show them as a form:
  `let (form, wrong) = acapkit_param::form(&params, vec![Field::text("Greeting", "Greeting"), ..])`,
  `acapkit_param::form_routes(app, Level::Viewer, Level::Admin, "camera", form)` and
  `<ak-params src="../api/admin/camera">`. A field's key is the parameter's name; a device
  parameter that is only shown gets `.read_only()`. Values are text in the camera: prefer the
  app's own settings file for anything that is not meant to be seen from outside.
- A secret (a password, a token): `Field::secret(key, label)`. It is never sent to a page.
- Another file the app keeps: `Folder::app()?.write("name.json", &text)` from `acapkit-data`. It
  writes beside and renames, so a power cut never leaves half a file.
- Files the user brings (clips, pictures): `Arc::new(Files::open(&folder, "files")?.limits(Limits {
  file, total, count, endings, .. }))` (bytes, bytes, a number, `vec!["mp4".into()]` or empty for
  any), the routes with `acapkit_data::file_routes(app, Level::Viewer, Level::Admin, files)`, and `<ak-files
  src="../api/admin/files">` on the page. `files.path(name)` is where a file lies;
  `files.on_change(..)` tells when the user changed something.
- Files on the SD card: `acapkit-storage`. `let card = Storage::watch(SD_CARD);` once, then
  `card.folder()` whenever the folder is needed: it is the app's folder on the card, or a sentence
  that says why there is none ("No SD card"). Never keep the path. For the user's files there:
  `Files::following(move || card.folder().map(|f| f.join("clips")))` with `Limits { reserve: 32 * 1024 * 1024, .. }`,
  `file_routes_at(app, read, write, "card", files)` and `<ak-files src="../api/admin/card">`.
  Add `.group("storage")` to the `App`. `acapkit_storage::route(app, Level::Viewer, "card",
  card.clone())` adds a route that says how the card stands.
- Drawing into the video: `acapkit-axo`. `Layers::open(1)` once, then
  `layers.add(Layer::at(0.02, 0.04).size(0.3, 0.08), |c, w, h| { ... })` with a closure that draws
  in pixels of its own size (`c.round_rect`, `c.fill`, `c.text_in`, colours with `c.hex("#rrggbbaa")`).
  Places and sizes are fractions of the picture, so a layer is at the same place in every stream.
  `handle.redraw()` after its content changed, `handle.place(x, y)` to move it, `handle.show(false)`
  to hide it. Add `.overlay()` to the `App`, and the crate to `Cargo.toml` like the others.
- The Device Data Hub (scene metadata such as object tracks, the device's processor and memory
  load, or a channel between two apps): `acapkit-datahub`. It needs AXIS OS 12.11: set
  `"minOs": "12.11"` in `acap.json`. Reading a topic of the device: `.data_hub()` on the `App`,
  then `let hub = Hub::connect("filters")?; let reader = hub.subscriber("tracks")?;
  reader.on_data(|sample| ..); reader.subscribe(&Subscription::to("com.axis.scene.object_track.v1"))?;`.
  A listener runs on a thread of the library: copy the sample and return. A topic of the app's
  own: `.data_hub_topic("com.example.filters.state.v1", &[])` on the `App` (the device allows
  exactly the topics the manifest names), `hub.ensure(&Topic::new(name, "What it holds"))?`,
  `let writer = hub.writer("state", name)?; writer.write(None, "{\"people\":3}", None)?`. Data
  is always a JSON object. On a PC use `Hub::stand_in(..)` when `connect` fails and put the
  reason into `info`. Topics of the device, definitions and errors:
  `acapkit/reference/datahub.md`; a whole app: `acapkit/examples/hub`.
- The app's log on a page: `<ak-log app="filters">`. The app writes with `eprintln!`; only an
  administrator may read it.
- Live video: `<ak-live resolutions="camera" codecs="camera">` asks the camera which sizes and
  codecs it has. Shapes on the picture: `<ak-draw slot="overlay">` inside it, with `bar="below"`
  on the live view so the controls do not cover the drawing.
- A page: plain HTML, CSS and modules in `page/`. Paths are relative: `../api/view/...`.
- Every control comes from the kit. Read `acapkit/docs/llms.txt` first: it lists each tag with an
  example (`<ak-switch>`, `<ak-select>`, `<ak-field>`, `<ak-number>`, `<ak-slider>`, `<ak-seg>`,
  `<ak-tabs>`, `<ak-menu>`, `<ak-dialog>`, `<ak-empty>`, `<ak-banner>`, `<ak-event-picker>`,
  `<ak-ptz>` ...)
  and the helpers of `./kit/kit.js` (`get`, `send`, `watch`, `toast`, `confirmDialog`, `data-tip`,
  `data-confirm`). Exact attributes and events: `acapkit/docs/components.json`. Do not build a
  control by hand that the kit has; if one is missing, add it to the kit.
- The design is one idea: a control never floats on a surface, it lies in a piece cut out of it.
  For a pane that is a `.notch` (its name, its tabs, its main button). Inside a pane it is a
  strip with a pocket: a list is `.group` with `.row`s, each row starts with
  `<span class="grow">` (the label, or `.title` over `.sub`) and ends with the control. A kit
  control, a `.pill` or an `<ak-seg>` as the last child of a row gets its pocket by itself;
  several controls go in `<span class="pocket">`; a value that is only read is
  `<span class="val">`. A row that is pressed as a whole is `<button class="row">` with
  `<span class="cut start"><span class="go">icon</span></span>` and the same with `cut end`.
  A caption is `.cap`; with a round add button beside it, `.caprow` holding `.cap` and
  `button.round`. Never put a bare field, a card with a border, or a line between rows on a
  pane. A state is `<span class="badge on">Running</span>` (`on`, `warn`, `bad`): a neutral
  pill with an arc in that tone around its start. As the last child of a row it lies in a pocket. If the pockets are too faint for the place
  the app is used in, put `contrast="strong"` or `"high"` on `<html>`. The gallery's Design
  page shows all of it.
- A button is `<button class="pill">`. Every control gets a `label` for screen readers.
- A view that has nothing to show holds an `<ak-empty>`: nothing there, being read, failed, or
  not allowed. Something that deletes asks first: `data-confirm` or `confirmDialog()`.
- What the user did is confirmed with `toast()`. A failure says what went wrong in a sentence.
- Sizes come from the density tokens and animations from the motion tokens of the kit.
- A camera library is opened at run time with `acapkit-dl`, never linked. The build fails when
  the binary needs a library that not every camera has.
- An error is a sentence a user can read: `error(400, "The name is missing")`.

## When the kit does not work or lacks something

A component without a state you need, a crate without a function, a tool that fails, a sentence
in the docs or the reference that is wrong on your device:

1. Do not work around it in this project and do not copy kit code here.
2. Tell the owner what failed: the exact message, the device model and its AXIS OS.
3. Fix or add it in `acapkit/` on a branch. Run there `node tools/acap.mjs check`,
   `node tools/acap.mjs docs`, `node tools/acap.mjs uicheck` and `cargo test --workspace`.
4. Create a pull request at https://github.com/Cacsjep/acapkit with `gh pr create` (without
   write access `gh repo fork` first): what failed, what changed, how it was tried. A pull
   request is public: ask the owner first, and put no address, serial number, user name or
   password into it.
5. If you cannot fix it, open an issue there with the same facts.
6. Until it is merged, this project's submodule may point to that branch.

## Releasing

1. Set the new version in `Cargo.toml`.
2. Commit, then `git tag v<version>` and push the branch and the tag.
3. `build.yml` builds the package and makes the release; `pages.yml` then republishes the website
   with the new download. Once per repository: Settings, Pages, Source "GitHub Actions".

## Never

- Never commit or print `camera.env`. Never put an address, a serial number or a user name of a
  camera into a file of this repository.
- A camera may be shared with other people and agents. Ask the owner once whether there is a
  lock to take before `deploy`, `camcheck`, `fetch`, `logs` and `levels`, and how; when there is
  one, take it before and give it back after, also after a failure.
- Change nothing on the camera beyond installing this app without asking: no device settings,
  no accounts (`testusers` makes two), no `camcheck --write`.
- No em dashes in texts. No dependency without a reason the owner agreed to.
