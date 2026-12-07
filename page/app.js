// "?fake=running" (or off, starting, idle, restarting, unavailable, viewer, operator, error)
// answers every request from made-up data: each state of this page without a camera.
import './fake.js';
import { getAllowed, getBytes, send, watch, toast } from './kit/kit.js';

const $ = (id) => document.getElementById(id);
const [draw, banner, nostate, state, phase, why, where, areasaid] = ['draw', 'banner', 'nostate', 'state', 'phase', 'why', 'where', 'areasaid'].map($);

// ---------- what the filter is doing

const PHASES = {
  off: ['Off', '', 'The filter is off'],
  starting: ['Starting', 'warn', 'Waiting for the first filtered picture'],
  running: ['Running', 'on', ''],
  idle: ['Waiting', '', 'Nobody watches or records, so nothing is drawn'],
  restarting: ['Restarting', 'warn', 'The camera gives no pictures right now. The filter comes back by itself.'],
  unavailable: ['Not possible', 'bad', 'This camera cannot run the filter'],
};

function show(s) {
  const [word, tone, text] = PHASES[s.phase] || [s.phase, '', ''];
  nostate.hidden = true;
  state.hidden = false;
  phase.textContent = word;
  phase.className = 'badge' + (tone ? ' ' + tone : '');
  const streams = s.streams.length === 1 ? 'one stream' : `${s.streams.length} streams`;
  // While it runs, a sentence of the filter is something that does not work as set.
  why.textContent = s.phase === 'running' ? `${Math.round(s.fps)} pictures a second on ${streams}${s.faces == null ? '' : s.faces === 1 ? ', one face hidden' : `, ${s.faces} faces hidden`}${s.why ? `. ${s.why}` : ''}` : (s.why || text);
  // Something the user should know as long as it is true: the picture is not filtered although the filter is on.
  const trouble = s.phase === 'restarting' || s.phase === 'unavailable';
  banner.hidden = !trouble;
  if (trouble) {
    banner.setAttribute('kind', s.phase === 'unavailable' ? 'bad' : 'warn');
    $('trouble').textContent = s.phase === 'unavailable' ? `The filter cannot run on this camera. ${s.why}` : `The picture is not filtered right now: the camera's video is restarting. The filter comes back by itself. ${s.why}`;
  }
}

watch('../api/view/state/watch', show, (how, error) => {
  if (how === 'open') return;
  state.hidden = true;
  banner.hidden = true;
  nostate.hidden = false;
  const denied = error && (error.status === 401 || error.status === 403);
  nostate.setAttribute('kind', how === 'waiting' ? 'loading' : 'error');
  nostate.setAttribute('heading', how === 'waiting' ? 'The app does not answer' : denied ? 'Not allowed' : 'The filter could not be asked');
  nostate.setAttribute('text', how === 'waiting' ? 'Trying again. It may be starting or stopped.' : denied ? 'Your user may not see what the filter is doing.' : (error?.message || 'The app did not answer.'));
});

// ---------- where the filter is

let place = { whole: true, x: 0.25, y: 0.25, w: 0.5, h: 0.5 };
let may = false;

function paint() {
  where.value = place.whole ? 'whole' : 'part';
  areasaid.textContent = place.whole ? 'The whole picture' : may ? 'Move and size the area on the picture' : 'An area of the picture';
  draw.value = place.whole ? [] : [{ id: 'area', type: 'rect', x: place.x, y: place.y, w: place.w, h: place.h }];
  draw.toggleAttribute('readonly', !may || place.whole);
}

async function put(change, done) {
  try {
    place = await send('PUT', '../api/op/area', change);
    if (done) toast(done);
  } catch (e) {
    toast(e.message, { kind: 'bad' });
  }
  paint();
}

try {
  // An operator may place it; a viewer reads the same at a lower level and sees where it is.
  const { doc, lowered } = await getAllowed('../api/op/area');
  place = doc;
  may = !lowered;
  where.disabled = !may;
  paint();
} catch (e) {
  areasaid.textContent = e.status === 401 || e.status === 403 ? 'Your user may not see where the filter is' : e.message;
}

where.addEventListener('change', () => put({ whole: where.value === 'whole' }, where.value === 'whole' ? 'The filter covers the whole picture' : 'The filter covers an area'));
draw.addEventListener('change', () => {
  const shape = draw.value[0];
  // The area taken away on the picture: back to the whole picture.
  if (!shape) return put({ whole: true }, 'The filter covers the whole picture');
  return put({ whole: false, x: shape.x, y: shape.y, w: shape.w, h: shape.h }, 'The area is set');
});

// ---------- the user's own pictures for the face filter

const SIDE = 256; // the app keeps a picture as this many pixels across and down
const LARGEST = 30 * 1024 * 1024; // a file beyond this is not opened
const [form, pictures, piclist, nopics, add, file, cropper, crop, cropsaid, picname, skip, keep, round] = ['filter', 'pictures', 'piclist', 'nopics', 'add', 'file', 'cropper', 'crop', 'cropsaid', 'picname', 'skip', 'keep', 'round'].map($);
let solid = false; // the picture in the dialog has no clear parts
let shelf = { files: [], limits: { count: 12 } };
let from = '../api/op/pictures'; // the address that answered: a viewer reads a lower one
let mayAdd = false;
let waiting = []; // the files still to be cut, the first one is in the dialog

/** The list is there for the mode that uses it. */
function wanted() {
  const v = form.values;
  const on = v.kind === 'face' && v.mask === 'custom';
  if (on && pictures.hidden) listPictures();
  pictures.hidden = !on;
}
form.addEventListener('loaded', wanted);
form.addEventListener('change', wanted);
// The form may have been read before this line was reached.
wanted();

const shown = (name) => name.replace(/\.rgba$/, '');

const thumbs = new Map(); // the small pictures drawn so far, by name, time and size

async function listPictures() {
  try {
    const { doc, path, lowered } = await getAllowed('../api/op/pictures');
    [shelf, from, mayAdd] = [doc, path, !lowered];
  } catch (e) {
    piclist.replaceChildren();
    nopics.hidden = false;
    nopics.setAttribute('kind', 'error');
    nopics.setAttribute('heading', e.status === 401 || e.status === 403 ? 'Not allowed' : 'Your pictures could not be read');
    nopics.setAttribute('text', e.status === 401 || e.status === 403 ? 'Your user may not see the pictures.' : e.message);
    add.disabled = true;
    return;
  }
  const full = shelf.files.length >= shelf.limits.count;
  add.disabled = !mayAdd || full;
  add.dataset.tip = !mayAdd ? 'Your user may not add pictures' : full ? `There may be ${shelf.limits.count} pictures at most` : 'Add pictures';
  nopics.hidden = shelf.files.length > 0;
  nopics.setAttribute('kind', 'empty');
  nopics.setAttribute('heading', 'No picture yet');
  nopics.setAttribute('text', mayAdd ? 'Until you add one, faces wear an emoji. With several, each face gets one of them by chance.' : 'Faces wear an emoji until somebody adds one.');
  piclist.replaceChildren(...shelf.files.map((f) => {
    const row = document.createElement('div');
    row.className = 'row';
    const lead = document.createElement('span');
    lead.className = 'grow pic';
    // A picture that is drawn already is kept: the camera refuses a browser that asks the
    // same address too often.
    const key = `${f.name}:${f.time}:${f.size}`;
    const drawn = thumbs.get(key);
    const thumb = drawn || document.createElement('canvas');
    if (!drawn) thumb.width = thumb.height = SIDE;
    thumb.setAttribute('role', 'img');
    thumb.setAttribute('aria-label', `The picture ${shown(f.name)}`);
    const title = document.createElement('span');
    title.className = 'title';
    title.textContent = shown(f.name);
    lead.append(thumb, title);
    row.append(lead);
    if (mayAdd) {
      const remove = document.createElement('button');
      remove.type = 'button';
      remove.className = 'pill';
      remove.textContent = 'Remove';
      remove.dataset.confirm = 'Really remove?';
      remove.addEventListener('click', () => removePicture(f.name));
      row.append(remove);
    }
    if (!drawn) {
      getBytes(`${from}/${encodeURIComponent(f.name)}`).then((bytes) => {
        if (bytes.length !== SIDE * SIDE * 4) return;
        thumb.getContext('2d').putImageData(new ImageData(new Uint8ClampedArray(bytes), SIDE, SIDE), 0, 0);
        thumbs.set(key, thumb);
      }).catch(() => {});
    }
    return row;
  }));
}

async function removePicture(name) {
  try {
    await send('DELETE', `../api/op/pictures/${encodeURIComponent(name)}`);
    toast(`${shown(name)} is removed`);
  } catch (e) {
    toast(e.message, { kind: 'bad' });
  }
  listPictures();
}

add.addEventListener('click', () => file.click());
file.addEventListener('change', () => {
  const room = shelf.limits.count - shelf.files.length;
  const chosen = [...file.files];
  file.value = '';
  if (chosen.length > room) toast(`Only ${room === 1 ? 'one more picture fits' : `${room} more pictures fit`}: the first ${room === 1 ? 'one is' : `${room} are`} taken`, { kind: 'warn' });
  waiting = chosen.slice(0, room);
  next();
});

let added = false; // a picture was added since the list was last read

/** Opens the next file in the dialog, or closes it when none is left. */
async function next() {
  const f = waiting[0];
  if (!f) {
    cropper.close();
    crop.clear();
    // Whatever ended the row of files: the list shows what was added.
    if (added) { added = false; listPictures(); }
    return;
  }
  const skipIt = (why) => { toast(`${f.name}: ${why}`, { kind: 'bad' }); waiting.shift(); return next(); };
  if (f.type && !f.type.startsWith('image/')) return skipIt('this is not a picture');
  if (f.size > LARGEST) return skipIt('the file is larger than 30 MB');
  try {
    await crop.load(f);
  } catch (e) {
    return skipIt(e.message);
  }
  // A name the app takes, and one that is not there yet.
  const base = f.name.replace(/\.[^.]*$/, '').replace(/[^A-Za-z0-9 _-]+/g, ' ').trim().slice(0, 36) || 'Picture';
  const taken = new Set(shelf.files.map((x) => shown(x.name).toLowerCase()));
  let name = base;
  for (let n = 2; taken.has(name.toLowerCase()); n += 1) name = `${base} ${n}`;
  picname.value = name;
  picname.removeAttribute('error');
  cropper.setAttribute('label', waiting.length > 1 ? `Add a picture (${waiting.length} to go)` : 'Add a picture');
  skip.textContent = waiting.length > 1 ? 'Skip' : 'Cancel';
  // A picture without clear parts would lie on a face as a square: round is the better start.
  const whole = crop.picture(64);
  solid = !whole.data.some((v, i) => i % 4 === 3 && v < 250);
  round.checked = solid;
  crop.setAttribute('shape', solid ? 'round' : 'square');
  say();
  if (!cropper.isOpen) cropper.open();
}

/** What the user should know about the picture as it lies in the frame. */
function say() {
  const size = crop.natural;
  if (!size) return;
  const soft = crop.detail < 0.99;
  const shape = !solid ? '' : round.checked ? ' It has no clear background, so it is cut round.' : ' It has no clear background (a checked pattern that is part of the picture is not one): it lies on a face as a square.';
  cropsaid.textContent = `${size.width} x ${size.height} pixels. ${soft ? 'Shown this large it looks soft: zoom out, or take a larger picture.' : 'Drag it and zoom until the frame shows what a face should wear.'}${shape}`;
}
crop.addEventListener('change', say);
round.addEventListener('change', () => { crop.setAttribute('shape', round.checked ? 'round' : 'square'); say(); });

skip.addEventListener('click', () => { waiting.shift(); next(); });
cropper.addEventListener('close', () => { waiting = []; });

keep.addEventListener('click', async () => {
  const name = picname.value.trim();
  if (!/^[A-Za-z0-9][A-Za-z0-9 _-]{0,39}$/.test(name)) return picname.setAttribute('error', 'Letters, digits, spaces, - and _, beginning with a letter or digit.');
  if (shelf.files.some((x) => shown(x.name).toLowerCase() === name.toLowerCase())) return picname.setAttribute('error', 'There is a picture of this name already.');
  const image = crop.picture(SIDE);
  if (!image) return;
  if (round.checked) {
    // Clear outside the circle, with an edge of one soft pixel.
    for (let y = 0; y < SIDE; y += 1) {
      for (let x = 0; x < SIDE; x += 1) {
        const inside = SIDE / 2 - Math.hypot(x + 0.5 - SIDE / 2, y + 0.5 - SIDE / 2);
        if (inside < 1) image.data[(y * SIDE + x) * 4 + 3] *= Math.max(0, inside);
      }
    }
  }
  // Nothing else in the dialog while the picture is on its way.
  keep.disabled = true;
  skip.disabled = true;
  try {
    await send('PUT', `../api/op/pictures/${encodeURIComponent(name)}.rgba?at=0&size=${image.data.length}`, new Blob([image.data]));
    toast(`${name} is added`);
    shelf.files.push({ name: `${name}.rgba` });
    added = true;
    waiting.shift();
    await next();
  } catch (e) {
    toast(e.message, { kind: 'bad' });
  }
  keep.disabled = false;
  skip.disabled = false;
});
