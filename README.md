# Filters

Replaces the picture, or an area of it, with a filtered one on every stream of an Axis camera.

| Kind | What you see |
| --- | --- |
| Edges on black | White edges, nothing else |
| Sketch on white | Black edges on white |
| Pencil drawing | Graphite edges over a lightened picture |
| Edges over the picture | The camera's picture with its edges drawn on it |
| Cartoon | Flat bands of brightness, strong colours, black lines |
| Ghibli style | Soft and light, warm colours, brown lines |
| Heat look | The brightness on a scale from black over blue, red and yellow to white. It is not thermal. |
| Highlights (HLC) | The camera's own picture, with what is brighter than a level covered in black or grey: headlights, lamps, a window. It covers the glare; it does not change the exposure. |
| Motion only | Black, except what changed since the picture before |
| Face filter (Beta) | The camera's own picture, with every face blurred, pixelated, shown as edges, or covered by an emoji or a picture of your own; or wearing glasses, a hat or a moustache. A face detector runs on the camera's deep learning processor |

Every kind has at most three values of its own, and the page shows only those: strength,
threshold and colour for the kinds that draw edges, contrast and black level for heat, level, strength and cover for highlight compensation, a
sensitivity for motion, and for the face filter a mode with what belongs to it: strength for blur and pixels, margin for what covers a face, size for glasses, hats and moustaches. Pictures of your own are added on the page: each is cut to a square there, up to twelve are kept, and with several each face gets one by chance. The face filter is as
good as its detector: a face it does not find is not hidden, and the state says when the
detector cannot run. The processor is shared: with AXIS Object Analytics running the detector
looks at about 11 pictures a second instead of every other one. The pixels are made on the camera's processor with NEON; the
picture size and rate follow the streams that run.

## Download and install

The package is on the [releases page](https://github.com/Cacsjep/filters-acap/releases/latest), and the
[website](https://cacsjep.github.io/filters-acap/) shows what it looks like. On the camera: Apps, Add app,
choose the `.eap` file, start it and open it.

It needs an Axis camera with an ARTPEC-8 or ARTPEC-9 processor and AXIS OS 12.11 or newer. It was
tried on an ARTPEC-8 camera with AXIS OS 12.11; the face detector for ARTPEC-9 is included and not
yet tried on a device. The release holds a signed package (`signed_...eap`) and the plain one; the plain one needs
"Allow unsigned apps" switched on in the camera.

## Switching it from another system

With an operator account of the camera:

```
POST /local/filters/api/op/on        on, as it is set
POST /local/filters/api/op/off       off: the camera's own picture
PUT  /local/filters/api/op/filter    {"on":true,"kind":"heat","contrast":2,"black":10}, any part of it
PUT  /local/filters/api/op/area      {"whole":true} or {"whole":false,"x":0.25,"y":0.25,"w":0.5,"h":0.5}
GET  /local/filters/api/view/state   what it is doing, and why not when it is not
```

An app for Axis cameras (ACAP, aarch64), built with [acapkit](acapkit/).

```
git clone --recurse-submodules <this repository>
node acapkit/tools/acap.mjs build .                        the package: build/*.eap
node acapkit/tools/acap.mjs deploy . --env camera.env      install and start on a camera
```

`camera.env` holds `ip`, `username` and `password` of a camera. It is never committed.
