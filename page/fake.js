// Made-up answers for every request of the page, so that each of its states can be built and
// looked at without a camera. Used only when the page is opened with "?fake=<state>":
//   running, off, starting, idle, restarting, unavailable   what the filter is doing (as an administrator)
//   operator, viewer                                        the page as a user of that level
//   error                                                   the app does not answer
// This module is imported before the kit, so the answers are in place before any component asks.
import { setFake } from './kit/core/http.js';

const wait = (ms) => new Promise((done) => setTimeout(done, ms));
const refused = () => Object.assign(new Error('Your user may not do this'), { status: 403 });

const STATES = {
  running: (i) => ({ phase: 'running', why: '', fps: 59.8 + (i % 3) * 0.1, ms: 17 + (i % 4) / 2, capture: { width: 1920, height: 1080 }, streams: [{ id: 7, width: 1920, height: 1080 }, { id: 9, width: 1280, height: 720 }], reopened: 0 }),
  off: () => ({ phase: 'off', why: '', fps: 0, ms: 0, capture: null, streams: [], reopened: 0 }),
  starting: () => ({ phase: 'starting', why: '', fps: 0, ms: 0, capture: { width: 1920, height: 1080 }, streams: [], reopened: 0 }),
  idle: () => ({ phase: 'idle', why: '', fps: 0, ms: 0, capture: null, streams: [], reopened: 2 }),
  restarting: () => ({ phase: 'restarting', why: 'The video service of the camera is down.', fps: 0, ms: 0, capture: { width: 1920, height: 1080 }, streams: [], reopened: 3 }),
  unavailable: () => ({ phase: 'unavailable', why: 'libEGL.so.1 could not be opened.', fps: 0, ms: 0, capture: null, streams: [], reopened: 0 }),
};

// The kinds that draw edges: they have a strength, a threshold and a colour.
const LINES = { key: 'kind', in: ['edges', 'sketch', 'pencil', 'outline', 'cartoon', 'ghibli'] };
const filter = {
  fields: [
    { key: 'on', label: 'Filter', hint: 'For everyone who watches or records', kind: 'flag', default: false },
    { key: 'kind', label: 'Kind', kind: 'choice', options: [{ value: 'edges', label: 'Edges on black' }, { value: 'sketch', label: 'Sketch on white' }, { value: 'pencil', label: 'Pencil drawing' }, { value: 'outline', label: 'Edges over the picture' }, { value: 'cartoon', label: 'Cartoon' }, { value: 'ghibli', label: 'Ghibli style' }, { value: 'heat', label: 'Heat look' }, { value: 'hlc', label: 'Highlights (HLC)' }, { value: 'motion', label: 'Motion only' }, { value: 'face', label: 'Face filter (Beta)' }], default: 'edges' },
    { key: 'gain', label: 'Strength', hint: 'How strong the edges are', kind: 'number', min: 1, max: 10, step: 0.5, default: 3, when: LINES },
    { key: 'least', label: 'Threshold', hint: 'Weaker edges are left out', kind: 'number', min: 0, max: 50, step: 1, unit: '%', default: 8, when: LINES },
    { key: 'ink', label: 'Colour', hint: 'Of the edges', kind: 'choice', options: ['Plain', 'Green', 'Amber', 'Cyan', 'Magenta', 'Red'].map((l) => ({ value: l.toLowerCase(), label: l })), default: 'plain', when: LINES },
    { key: 'bright', label: 'Level', hint: 'Brighter than this is covered', kind: 'number', min: 50, max: 100, step: 1, unit: '%', default: 85, when: { key: 'kind', in: ['hlc'] } },
    { key: 'dim', label: 'Strength', hint: 'How fast the cover becomes whole', kind: 'number', min: 1, max: 10, step: 1, default: 6, when: { key: 'kind', in: ['hlc'] } },
    { key: 'cover', label: 'Cover', hint: 'What lies over a bright place', kind: 'choice', options: [{ value: 'black', label: 'Black' }, { value: 'grey', label: 'Grey' }], default: 'black', when: { key: 'kind', in: ['hlc'] } },
    { key: 'contrast', label: 'Contrast', hint: 'How fast the colours change', kind: 'number', min: 1, max: 5, step: 0.25, default: 1, when: { key: 'kind', in: ['heat'] } },
    { key: 'black', label: 'Black level', hint: 'Darker than this is black', kind: 'number', min: 0, max: 50, step: 1, unit: '%', default: 0, when: { key: 'kind', in: ['heat'] } },
    { key: 'sense', label: 'Sensitivity', hint: '10 shows the slightest change', kind: 'number', min: 1, max: 10, step: 1, default: 5, when: { key: 'kind', in: ['motion'] } },
    { key: 'mask', label: 'Mode', hint: 'What lies over a face', kind: 'choice', options: [{ value: 'blur', label: 'Blur' }, { value: 'pixels', label: 'Pixelate' }, { value: 'emoji', label: 'Emoji' }, { value: 'edges', label: 'Edges' }, { value: 'glasses', label: 'Glasses' }, { value: 'hat', label: 'Hats' }, { value: 'moustache', label: 'Moustaches' }, { value: 'custom', label: 'Custom pictures' }], default: 'blur', when: { key: 'kind', in: ['face'] } },
    { key: 'coarse', label: 'Strength', hint: '10 leaves the least of a face', kind: 'number', min: 1, max: 10, step: 1, default: 6, when: { key: 'mask', in: ['blur', 'pixels'] } },
    { key: 'margin', label: 'Margin', hint: 'Covered around the head', kind: 'number', min: 0, max: 100, step: 5, unit: '%', default: 30, when: { key: 'mask', in: ['blur', 'pixels', 'emoji', 'edges', 'custom'] } },
    { key: 'size', label: 'Size', hint: 'Of what the face wears', kind: 'number', min: 50, max: 200, step: 10, unit: '%', default: 100, when: { key: 'mask', in: ['glasses', 'hat', 'moustache'] } },
  ],
  values: { on: true, kind: 'edges', gain: 3, least: 8, ink: 'plain', contrast: 1, black: 0, bright: 85, dim: 6, cover: 'black', sense: 5, mask: 'blur', coarse: 6, margin: 30, size: 100 },
};
let shelf = ['Santa.rgba', 'Grinch.rgba'];
let area = { whole: false, x: 0.3, y: 0.2, w: 0.4, h: 0.5 };

/** The function for setFake(): answers as the app would in the state `which`. */
function answers(which) {
  // What the user of this run may reach: 0 viewer, 1 operator, 2 administrator.
  const level = which === 'viewer' ? 0 : which === 'operator' ? 1 : 2;
  const needs = { view: 0, op: 1, admin: 2 };
  const make = STATES[which] || STATES.running;
  if (which === 'off') filter.values.on = false;
  return async (method, path, data) => {
    const name = path.split('?')[0];
    const m = /^\.\.\/api\/(view|op|admin)\/(.+)$/.exec(name);
    if (!m) return undefined;
    await wait(150);
    if (which === 'error') return new Error('The app did not answer');
    if (needs[m[1]] > level) return refused();
    const what = m[2];
    if (method === 'WATCH' && what === 'state/watch') return { every: 500, make };
    if (what === 'info') return { name: 'filters', version: '0.1.0', missing: which === 'unavailable' ? [{ what: 'The filter', why: 'libEGL.so.1 could not be opened' }] : [] };
    if (what === 'area') { if (method === 'PUT') area = { ...area, ...data }; return { ...area }; }
    if (what === 'pictures') return { files: shelf.map((name) => ({ name, size: 262144, time: 0 })), used: shelf.length * 262144, limits: { file: 262144, total: 3145728, count: 12, piece: 2097152, endings: ['rgba'] } };
    if (what.startsWith('pictures/')) {
      const file = decodeURIComponent(what.slice(9));
      if (method === 'PUT') { if (!shelf.includes(file)) shelf.push(file); return { have: 262144 }; }
      if (method === 'DELETE') { shelf = shelf.filter((x) => x !== file); return { ok: true }; }
      // A picture of one colour that fades out towards the bottom.
      const bytes = new Uint8Array(262144);
      for (let i = 0; i < 65536; i += 1) bytes.set([200, 40 + (file.length * 37) % 180, 60, 255 - (i >> 8)], i * 4);
      return bytes;
    }
    const form = what === 'filter' ? filter : null;
    if (!form) return undefined;
    if (method === 'PUT') Object.assign(form.values, data);
    return { fields: form.fields, values: { ...form.values } };
  };
}

const which = new URLSearchParams(location.search).get('fake');
if (which !== null) {
  setFake(answers(which || 'running'));
  document.getElementById('live').setAttribute('demo', 'playing');
}
