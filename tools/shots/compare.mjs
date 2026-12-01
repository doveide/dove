// An app screenshot next to its design: both scaled to one height (box
// filter), written side by side (design left, app right), and a report of
// the mean colour of each side and their mean difference per region, so a
// reviewer can spot colour drift.
//
//   node tools/shots/compare.mjs <shot.png> <design.png> <name> [regions.json]
//
// Regions are `{ "name": [x, y, w, h] }` in the design's logical px (the
// design PNGs are 2x); the default is the whole image and a 4x4 grid.
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { readPng, writePng } from '../reel/lib/png.mjs';

export const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..');
/** Where screenshots, side-by-sides and reports go. */
export const OUT = path.join(REPO, 'target', 'flow-shots');
/** The design PNGs' scale: logical px to their pixels. */
export const DESIGN_SCALE = 2;
const GAP = 16;
const GAP_COLOUR = [64, 64, 64];
/** A region whose mean difference reaches this is marked in the report. */
const NOTABLE = 10;

/**
 * Compare the screenshot `shot` with the design `design` (PNG paths) as
 * `name`: writes `<out>/<name>.side-by-side.png` and `<out>/<name>.report.txt`.
 * `regions`: `{ name: [x, y, w, h] }` in the design's logical px.
 * Returns the files written and the per-region numbers.
 */
export function compare({ shot, design, name, regions, out = OUT, designScale = DESIGN_SCALE }) {
  const app = readPng(shot);
  const des = readPng(design);
  const height = Math.min(app.height, des.height);
  const left = resize(des, Math.max(1, Math.round((des.width * height) / des.height)), height);
  const right = resize(app, Math.max(1, Math.round((app.width * height) / app.height)), height);

  const width = left.width + GAP + right.width;
  const canvas = { width, height, data: Buffer.alloc(width * height * 4) };
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      const o = (y * width + x) * 4;
      let rgb;
      if (x < left.width) rgb = pixel(left, x, y);
      else if (x < left.width + GAP) rgb = GAP_COLOUR;
      else rgb = pixel(right, x - left.width - GAP, y);
      canvas.data[o] = rgb[0];
      canvas.data[o + 1] = rgb[1];
      canvas.data[o + 2] = rgb[2];
      canvas.data[o + 3] = 255;
    }
  }

  // Design logical px -> the common scale.
  const logical = { width: des.width / designScale, height: des.height / designScale };
  const k = height / logical.height;
  const named = Object.entries(regions ?? defaultRegions(logical));
  const results = named.map(([region, rect]) => {
    if (!Array.isArray(rect) || rect.length !== 4 || !rect.every(Number.isFinite)) {
      throw new Error(`region ${region}: want [x, y, w, h], got ${JSON.stringify(rect)}`);
    }
    return { name: region, rect, ...measure(left, right, rect.map((v) => v * k)) };
  });

  fs.mkdirSync(out, { recursive: true });
  const sideBySide = path.join(out, `${name}.side-by-side.png`);
  const report = path.join(out, `${name}.report.txt`);
  writePng(sideBySide, canvas);
  fs.writeFileSync(report, formatReport({ shot, design, app, des, height, left, right, designScale, results }));
  return { sideBySide, report, regions: results };
}

/** The whole design and a 4x4 grid over it, in logical px. */
function defaultRegions({ width, height }) {
  const regions = { whole: [0, 0, width, height] };
  for (let row = 0; row < 4; row++) {
    for (let col = 0; col < 4; col++) {
      const x = Math.round((col * width) / 4);
      const y = Math.round((row * height) / 4);
      regions[`r${row}c${col}`] = [x, y, Math.round(((col + 1) * width) / 4) - x, Math.round(((row + 1) * height) / 4) - y];
    }
  }
  return regions;
}

/** RGB of `img` (scaled: Float32Array RGB) at x, y, rounded. */
function pixel(img, x, y) {
  const i = (y * img.width + x) * 3;
  return [Math.round(img.data[i]), Math.round(img.data[i + 1]), Math.round(img.data[i + 2])];
}

/**
 * Mean colour of each side over `rect` (common-scale px, clipped to each
 * image), and the mean absolute RGB difference where both have pixels.
 */
function measure(left, right, [rx, ry, rw, rh]) {
  const mean = (img) => {
    const x0 = clamp(Math.floor(rx), 0, img.width);
    const y0 = clamp(Math.floor(ry), 0, img.height);
    const x1 = clamp(Math.ceil(rx + rw), 0, img.width);
    const y1 = clamp(Math.ceil(ry + rh), 0, img.height);
    const sum = [0, 0, 0];
    let n = 0;
    for (let y = y0; y < y1; y++) {
      for (let x = x0; x < x1; x++) {
        const i = (y * img.width + x) * 3;
        sum[0] += img.data[i];
        sum[1] += img.data[i + 1];
        sum[2] += img.data[i + 2];
        n++;
      }
    }
    return n ? sum.map((v) => v / n) : null;
  };
  const x0 = clamp(Math.floor(rx), 0, Math.min(left.width, right.width));
  const y0 = clamp(Math.floor(ry), 0, left.height);
  const x1 = clamp(Math.ceil(rx + rw), 0, Math.min(left.width, right.width));
  const y1 = clamp(Math.ceil(ry + rh), 0, left.height);
  let diff = 0;
  let n = 0;
  for (let y = y0; y < y1; y++) {
    for (let x = x0; x < x1; x++) {
      const a = (y * left.width + x) * 3;
      const b = (y * right.width + x) * 3;
      diff += Math.abs(left.data[a] - right.data[b]) + Math.abs(left.data[a + 1] - right.data[b + 1]) + Math.abs(left.data[a + 2] - right.data[b + 2]);
      n += 3;
    }
  }
  return { diff: n ? diff / n : null, design: mean(left), app: mean(right) };
}

const clamp = (v, lo, hi) => Math.min(hi, Math.max(lo, v));

const hex = (rgb) => (rgb ? '#' + rgb.map((v) => Math.round(v).toString(16).padStart(2, '0')).join('') : '-------');

function formatReport({ shot, design, app, des, height, left, right, designScale, results }) {
  const lines = [
    `design ${design}: ${des.width}x${des.height} (${des.width / designScale}x${des.height / designScale} logical at ${designScale}x)`,
    `app    ${shot}: ${app.width}x${app.height}`,
    `both scaled to height ${height}: design ${left.width} wide, app ${right.width} wide` +
      (left.width === right.width ? '' : ' (widths differ: differences cover the overlap from the left)'),
    `diff: mean |design - app| over R, G, B (0-255); delta: app - design per channel; * marks diff >= ${NOTABLE}`,
    '',
  ];
  const widest = Math.max(...results.map((r) => r.name.length), 6);
  lines.push(`  ${'region'.padEnd(widest)}  ${'[x, y, w, h]'.padEnd(24)}  ${'diff'.padStart(6)}  design   app      delta`);
  for (const r of results) {
    const delta = r.design && r.app ? r.app.map((v, i) => sign(Math.round(v - r.design[i]))).join(' ') : '';
    const diff = r.diff === null ? '     -' : r.diff.toFixed(1).padStart(6);
    const mark = r.diff !== null && r.diff >= NOTABLE ? '*' : ' ';
    lines.push(`${mark} ${r.name.padEnd(widest)}  ${JSON.stringify(r.rect).padEnd(24)}  ${diff}  ${hex(r.design)}  ${hex(r.app)}  ${delta}`);
  }
  return lines.join('\n') + '\n';
}

const sign = (v) => (v > 0 ? `+${v}` : `${v}`).padStart(4);

/**
 * `img` (RGBA bytes) scaled to `width` x `height` with a box filter (each
 * output pixel the area-weighted mean of the source pixels it covers);
 * RGB floats, alpha dropped.
 */
export function resize(img, width, height) {
  const xs = taps(img.width, width);
  const ys = taps(img.height, height);
  // Horizontal pass: img.height rows of `width`.
  const mid = new Float32Array(width * img.height * 3);
  for (let y = 0; y < img.height; y++) {
    const row = y * img.width * 4;
    for (let x = 0; x < width; x++) {
      let r = 0;
      let g = 0;
      let b = 0;
      for (const [sx, w] of xs[x]) {
        const i = row + sx * 4;
        r += img.data[i] * w;
        g += img.data[i + 1] * w;
        b += img.data[i + 2] * w;
      }
      const o = (y * width + x) * 3;
      mid[o] = r;
      mid[o + 1] = g;
      mid[o + 2] = b;
    }
  }
  if (height === img.height) return { width, height, data: mid };
  const data = new Float32Array(width * height * 3);
  for (let y = 0; y < height; y++) {
    for (const [sy, w] of ys[y]) {
      const from = sy * width * 3;
      const to = y * width * 3;
      for (let i = 0; i < width * 3; i++) data[to + i] += mid[from + i] * w;
    }
  }
  return { width, height, data };
}

/** For each of `to` output pixels, the source pixels (of `from`) it covers and their weights (summing to 1). */
function taps(from, to) {
  const span = from / to;
  const result = [];
  for (let o = 0; o < to; o++) {
    const start = o * span;
    const end = start + span;
    const list = [];
    for (let s = Math.floor(start); s < Math.min(from, Math.ceil(end)); s++) {
      const w = Math.min(end, s + 1) - Math.max(start, s);
      if (w > 1e-9) list.push([s, w / span]);
    }
    result.push(list);
  }
  return result;
}

function main(args) {
  if (args.length < 3 || args.length > 4) {
    console.error('usage: node tools/shots/compare.mjs <shot.png> <design.png> <name> [regions.json]');
    process.exit(2);
  }
  const [shot, design, name, regionsArg] = args;
  let regions;
  if (regionsArg) regions = JSON.parse(regionsArg.trim().startsWith('{') ? regionsArg : fs.readFileSync(regionsArg, 'utf8'));
  const result = compare({ shot, design, name, regions });
  console.log(fs.readFileSync(result.report, 'utf8'));
  console.log(`side by side: ${result.sideBySide}`);
  console.log(`report:       ${result.report}`);
}

if (process.argv[1] && path.resolve(process.argv[1]).toLowerCase() === path.resolve(fileURLToPath(import.meta.url)).toLowerCase()) {
  main(process.argv.slice(2));
}
