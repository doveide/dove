// Windows that float over the desktop, laid over what they float on: a
// screen-sized frame sequence made from dove's other windows (the `record`
// option `others`: each window's frames with where it was on screen) and
// other captures (the test window `computer` drives), all in physical
// screen pixels, over a plain wallpaper. The result is a frames folder as
// `record` writes one (frames.json with each frame's time), for encode.mjs.
import fs from 'node:fs';
import path from 'node:path';
import { readPng, writePng } from './png.mjs';

/**
 * Compose `layers` over `screen` ({ x, y, width, height }, physical px) on
 * a 1/fps grid for [from, to) ms, into `out`.
 *   layers: [{ dir, frames: [{ t, file, rect: [x, y, w, h] | null }] }] bottom first;
 *           a frame with no rect (`record` marks a window closed so) hides the layer
 *   wallpaper: [top-left RGB, bottom-right RGB]
 * Returns the frame count and how many differ.
 */
export function compose({ layers, screen, from, to, fps = 60, out, wallpaper = [[30, 41, 59], [71, 85, 105]] }) {
  fs.rmSync(out, { recursive: true, force: true });
  fs.mkdirSync(out, { recursive: true });
  const { width, height } = screen;
  const background = Buffer.alloc(width * height * 4);
  const [[r0, g0, b0], [r1, g1, b1]] = wallpaper;
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      const k = (x / width + y / height) / 2;
      const i = (y * width + x) * 4;
      background[i] = r0 + (r1 - r0) * k;
      background[i + 1] = g0 + (g1 - g0) * k;
      background[i + 2] = b0 + (b1 - b0) * k;
      background[i + 3] = 255;
    }
  }
  const cache = new Map();
  const image = (file) => {
    if (!cache.has(file)) {
      if (cache.size > 24) cache.delete(cache.keys().next().value);
      cache.set(file, readPng(file));
    }
    return cache.get(file);
  };
  const samples = [];
  let previous = null;
  let written = 0;
  const frame = Buffer.alloc(background.length);
  for (let t = from; t < to; t += 1000 / fps) {
    // What each layer shows at t: its latest frame at or before t, if it has a place.
    const shown = [];
    for (const layer of layers) {
      let pick = null;
      for (const sample of layer.frames) {
        if (sample.t > t) break;
        pick = sample;
      }
      if (!pick || !pick.rect) continue;
      shown.push({ file: path.join(layer.dir, pick.file), rect: pick.rect });
    }
    const key = JSON.stringify(shown);
    if (key !== previous) {
      previous = key;
      background.copy(frame);
      for (const { file, rect } of shown) blend(frame, width, height, image(file), rect[0] - screen.x, rect[1] - screen.y);
      writePng(path.join(out, `frame-${String(written).padStart(5, '0')}.png`), { width, height, data: frame });
      written++;
    }
    samples.push({ t, file: `frame-${String(written - 1).padStart(5, '0')}.png` });
  }
  fs.writeFileSync(path.join(out, 'frames.json'), JSON.stringify({ fps, width, height, frames: samples }));
  return { frames: samples.length, written };
}

/** Lay `source` (straight-alpha RGBA) over `target` (opaque RGBA) with its top left at (`left`, `top`). */
function blend(target, width, height, source, left, top) {
  const x0 = Math.max(0, left);
  const y0 = Math.max(0, top);
  const x1 = Math.min(width, left + source.width);
  const y1 = Math.min(height, top + source.height);
  for (let y = y0; y < y1; y++) {
    let s = ((y - top) * source.width + (x0 - left)) * 4;
    let d = (y * width + x0) * 4;
    for (let x = x0; x < x1; x++, s += 4, d += 4) {
      const a = source.data[s + 3];
      if (a === 0) continue;
      if (a === 255) {
        target[d] = source.data[s];
        target[d + 1] = source.data[s + 1];
        target[d + 2] = source.data[s + 2];
        continue;
      }
      const k = a / 255;
      target[d] += (source.data[s] - target[d]) * k;
      target[d + 1] += (source.data[s + 1] - target[d + 1]) * k;
      target[d + 2] += (source.data[s + 2] - target[d + 2]) * k;
    }
  }
}
