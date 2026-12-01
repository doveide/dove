// A screenshot beside its design, for review (flow-design.md §6.2): both
// scaled to one height and laid side by side on a neutral ground, plus a
// per-region report (mean colour and how far apart the two are in each cell
// of a grid). The designs are mockups: this is for looking, not for pixel
// equality.
//
//   node tools/shots/compare.mjs <shot.png> <design.png> --name flows
//        [--crop x,y,w,h]        a region of the design (its pixels)
//        [--shot-crop x,y,w,h]   a region of the screenshot (its pixels)
//        [--height 1000]         the height both are drawn at
//        [--grid 4x4] [--out target/flow-shots]
//
// Writes <out>/<name>.side-by-side.png and <out>/<name>.report.txt.
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { readPng, writePng } from '../reel/lib/png.mjs';

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..');

function args(argv) {
  const out = { files: [], name: null, crop: null, shotCrop: null, height: 1000, grid: [4, 4], out: path.join(REPO, 'target', 'flow-shots') };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    const rect = (text) => {
      const [x, y, width, height] = text.split(',').map(Number);
      return { x, y, width, height };
    };
    if (arg === '--name') out.name = argv[++i];
    else if (arg === '--crop') out.crop = rect(argv[++i]);
    else if (arg === '--shot-crop') out.shotCrop = rect(argv[++i]);
    else if (arg === '--height') out.height = Number(argv[++i]);
    else if (arg === '--grid') out.grid = argv[++i].split('x').map(Number);
    else if (arg === '--out') out.out = path.resolve(argv[++i]);
    else out.files.push(arg);
  }
  if (out.files.length !== 2) throw new Error('usage: compare.mjs <shot.png> <design.png> --name <name> [--crop x,y,w,h] [--shot-crop x,y,w,h]');
  out.name ??= path.basename(out.files[0], '.png');
  return out;
}

/** `image` cut to `rect` (clamped to it). */
function crop(image, rect) {
  if (!rect) return image;
  const x0 = Math.max(0, Math.min(image.width, Math.round(rect.x)));
  const y0 = Math.max(0, Math.min(image.height, Math.round(rect.y)));
  const width = Math.max(1, Math.min(image.width - x0, Math.round(rect.width)));
  const height = Math.max(1, Math.min(image.height - y0, Math.round(rect.height)));
  const data = Buffer.alloc(width * height * 4);
  for (let y = 0; y < height; y++) {
    image.data.copy(data, y * width * 4, ((y0 + y) * image.width + x0) * 4, ((y0 + y) * image.width + x0 + width) * 4);
  }
  return { width, height, data };
}

/** `image` scaled to `width` x `height` (an area average when shrinking, bilinear when growing). */
function resize(image, width, height) {
  const data = Buffer.alloc(width * height * 4);
  const sx = image.width / width;
  const sy = image.height / height;
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      const o = (y * width + x) * 4;
      if (sx >= 1 && sy >= 1) {
        const x0 = Math.floor(x * sx);
        const y0 = Math.floor(y * sy);
        const x1 = Math.max(x0 + 1, Math.floor((x + 1) * sx));
        const y1 = Math.max(y0 + 1, Math.floor((y + 1) * sy));
        const sum = [0, 0, 0, 0];
        for (let yy = y0; yy < y1; yy++) {
          for (let xx = x0; xx < x1; xx++) {
            const i = (yy * image.width + xx) * 4;
            for (let c = 0; c < 4; c++) sum[c] += image.data[i + c];
          }
        }
        const n = (x1 - x0) * (y1 - y0);
        for (let c = 0; c < 4; c++) data[o + c] = Math.round(sum[c] / n);
      } else {
        const fx = Math.min(image.width - 1, (x + 0.5) * sx - 0.5);
        const fy = Math.min(image.height - 1, (y + 0.5) * sy - 0.5);
        const x0 = Math.max(0, Math.floor(fx));
        const y0 = Math.max(0, Math.floor(fy));
        const x1 = Math.min(image.width - 1, x0 + 1);
        const y1 = Math.min(image.height - 1, y0 + 1);
        const tx = Math.max(0, fx - x0);
        const ty = Math.max(0, fy - y0);
        for (let c = 0; c < 4; c++) {
          const at = (xx, yy) => image.data[(yy * image.width + xx) * 4 + c];
          const top = at(x0, y0) * (1 - tx) + at(x1, y0) * tx;
          const bottom = at(x0, y1) * (1 - tx) + at(x1, y1) * tx;
          data[o + c] = Math.round(top * (1 - ty) + bottom * ty);
        }
      }
    }
  }
  return { width, height, data };
}

/** Mean RGB of `image` in `rect`. */
function mean(image, rect) {
  const sum = [0, 0, 0];
  let n = 0;
  for (let y = rect.y; y < rect.y + rect.height; y++) {
    for (let x = rect.x; x < rect.x + rect.width; x++) {
      const i = (y * image.width + x) * 4;
      sum[0] += image.data[i];
      sum[1] += image.data[i + 1];
      sum[2] += image.data[i + 2];
      n++;
    }
  }
  return sum.map((value) => value / Math.max(1, n));
}

/** Mean absolute per-pixel difference (0..255) of two same-size images in `rect`. */
function difference(a, b, rect) {
  let sum = 0;
  let n = 0;
  for (let y = rect.y; y < rect.y + rect.height; y++) {
    for (let x = rect.x; x < rect.x + rect.width; x++) {
      const i = (y * a.width + x) * 4;
      sum += (Math.abs(a.data[i] - b.data[i]) + Math.abs(a.data[i + 1] - b.data[i + 1]) + Math.abs(a.data[i + 2] - b.data[i + 2])) / 3;
      n++;
    }
  }
  return sum / Math.max(1, n);
}

const hex = ([r, g, b]) => '#' + [r, g, b].map((value) => Math.round(value).toString(16).padStart(2, '0')).join('');

function main() {
  const options = args(process.argv.slice(2));
  const shot = crop(readPng(options.files[0]), options.shotCrop);
  const design = crop(readPng(options.files[1]), options.crop);
  const height = options.height;
  const shotWidth = Math.round((shot.width * height) / shot.height);
  const designWidth = Math.round((design.width * height) / design.height);
  const left = resize(shot, shotWidth, height);
  const right = resize(design, designWidth, height);

  // Side by side: shot | design, 24 px apart, on a neutral grey.
  const gap = 24;
  const width = shotWidth + gap + designWidth;
  const data = Buffer.alloc(width * height * 4);
  for (let i = 0; i < data.length; i += 4) data.set([128, 128, 128, 255], i);
  for (let y = 0; y < height; y++) {
    left.data.copy(data, y * width * 4, y * shotWidth * 4, (y + 1) * shotWidth * 4);
    right.data.copy(data, (y * width + shotWidth + gap) * 4, y * designWidth * 4, (y + 1) * designWidth * 4);
  }
  fs.mkdirSync(options.out, { recursive: true });
  const sideBySide = path.join(options.out, `${options.name}.side-by-side.png`);
  writePng(sideBySide, { width, height, data });

  // The report compares the two at the design's aspect (the shot stretched
  // to it), cell by cell.
  const same = resize(shot, designWidth, height);
  const [cols, rows] = options.grid;
  const lines = [
    `${options.name}: shot ${options.files[0]} (${shot.width}x${shot.height}) vs design ${options.files[1]} (${design.width}x${design.height})`,
    `aspect: shot ${(shot.width / shot.height).toFixed(3)}, design ${(design.width / design.height).toFixed(3)}`,
    `cell (col,row)  shot mean  design mean  mean |diff| (0-255)`,
  ];
  let total = 0;
  for (let row = 0; row < rows; row++) {
    for (let col = 0; col < cols; col++) {
      const rect = {
        x: Math.floor((col * designWidth) / cols),
        y: Math.floor((row * height) / rows),
        width: Math.floor(((col + 1) * designWidth) / cols) - Math.floor((col * designWidth) / cols),
        height: Math.floor(((row + 1) * height) / rows) - Math.floor((row * height) / rows),
      };
      const diff = difference(same, right, rect);
      total += diff;
      lines.push(`(${col},${row})          ${hex(mean(same, rect))}    ${hex(mean(right, rect))}      ${diff.toFixed(1)}`);
    }
  }
  lines.push(`overall mean |diff|: ${(total / (cols * rows)).toFixed(1)}`);
  const report = path.join(options.out, `${options.name}.report.txt`);
  fs.writeFileSync(report, lines.join('\n') + '\n');
  console.log(`${sideBySide}\n${report}`);
}

main();
