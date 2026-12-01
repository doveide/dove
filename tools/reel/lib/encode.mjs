// Frames (from dove's `record`) → the website's clips: a constant-rate
// sequence laid on an exact 1/fps grid from the samples' times, the last
// moments crossfaded into the first frame so the loop has no jump, then
// VP9 WebM, H.264 MP4 (yuv420p, faststart) and a poster PNG, each for the
// whole window and for every crop.
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';

/** ffmpeg: $FFMPEG, PATH, or winget's per-user Gyan.FFmpeg package. */
export function ffmpegPath() {
  if (process.env.FFMPEG) return process.env.FFMPEG;
  if (spawnSync('ffmpeg', ['-version'], { encoding: 'utf8' }).status === 0) return 'ffmpeg';
  const packages = path.join(process.env.LOCALAPPDATA ?? '', 'Microsoft', 'WinGet', 'Packages');
  if (fs.existsSync(packages)) {
    for (const entry of fs.readdirSync(packages).filter((name) => name.startsWith('Gyan.FFmpeg'))) {
      const root = path.join(packages, entry);
      for (const build of fs.readdirSync(root)) {
        const exe = path.join(root, build, 'bin', 'ffmpeg.exe');
        if (fs.existsSync(exe)) return exe;
      }
    }
  }
  throw new Error('ffmpeg not found: install it (winget install --id Gyan.FFmpeg -e --scope user) or set FFMPEG');
}

function ffmpeg(args) {
  const result = spawnSync(ffmpegPath(), ['-hide_banner', '-loglevel', 'error', '-y', ...args], { encoding: 'utf8', maxBuffer: 64 << 20 });
  if (result.status !== 0) throw new Error(`ffmpeg ${args.join(' ')}\n${result.stderr}`);
}

/**
 * The constant-rate frame list for [from, from + length) ms of `dir`'s
 * recording: per output frame the last sample taken at or before its time,
 * as an ffmpeg concat list (runs of one file merged). Returns its path.
 */
function sequence(dir, index, { from, length, fps }) {
  const samples = index.frames;
  const count = Math.round((length / 1000) * fps);
  const picks = [];
  let at = 0;
  for (let n = 0; n < count; n++) {
    const t = from + (n * 1000) / fps;
    while (at + 1 < samples.length && samples[at + 1].t <= t) at++;
    picks.push(samples[at].file);
  }
  const runs = [];
  for (const file of picks) {
    if (runs.length && runs.at(-1).file === file) runs.at(-1).frames++;
    else runs.push({ file, frames: 1 });
  }
  const lines = ['ffconcat version 1.0'];
  for (const run of runs) lines.push(`file '${run.file}'`, `duration ${(run.frames / fps).toFixed(6)}`);
  // The concat demuxer takes the last entry's duration only when the file follows again.
  lines.push(`file '${runs.at(-1).file}'`);
  const list = path.join(dir, `seq-${from}-${length}.ffconcat`);
  fs.writeFileSync(list, lines.join('\n') + '\n');
  return { list, count, picks, distinct: new Set(picks).size };
}

/**
 * Encode `out/<name>.{webm,mp4,png}` and `out/<name>-<crop>.{…}` from the
 * recording in `dir`.
 *   clip: { from, length } ms of the recording; fade: ms crossfaded into the first frame
 *   poster: ms into the clip for the poster frame
 *   crops: { name: { x, y, width, height } } in logical px; scale: physical px per logical px
 *   width: the full clip's width in px (1440); a crop is 2 px per logical px, at most `width`
 *   maxBytes: the size the encoder aims under (raises CRF until it fits)
 */
export function encode({ dir, out, name, clip, scale, fade = 600, poster = 0, crops = {}, width = 1440, maxBytes = 3 << 20 }) {
  const index = JSON.parse(fs.readFileSync(path.join(dir, 'frames.json'), 'utf8'));
  const fps = Math.round(index.fps);
  const { list, count, picks, distinct } = sequence(dir, index, { ...clip, fps });
  fs.mkdirSync(out, { recursive: true });
  const variants = [{ suffix: '', crop: null, width }];
  for (const [crop, rect] of Object.entries(crops)) {
    variants.push({ suffix: `-${crop}`, crop: rect, width: Math.min(width, Math.round(rect.width * 2)) });
  }
  const results = [];
  for (const variant of variants) {
    const base = path.join(out, `${name}${variant.suffix}`);
    const cropFilter = variant.crop
      ? `crop=${Math.round(variant.crop.width * scale)}:${Math.round(variant.crop.height * scale)}:${Math.round(variant.crop.x * scale)}:${Math.round(variant.crop.y * scale)},`
      : '';
    const shape = `${cropFilter}scale=${variant.width}:-2:flags=lanczos,setsar=1`;
    const seconds = count / fps;
    const fadeSeconds = Math.min(fade / 1000, seconds / 3);
    // The clip, and its first frame held for the fade; the clip's last
    // `fadeSeconds` dissolve into that frame, so the loop restarts where it ends.
    const filter = [
      `[0:v]fps=${fps},${shape},split=2[clip][head]`,
      `[head]trim=end_frame=1,loop=loop=${Math.ceil(fadeSeconds * fps) + 1}:size=1:start=0,setpts=N/${fps}/TB,trim=end=${fadeSeconds.toFixed(4)}[still]`,
      `[clip]trim=end=${seconds.toFixed(4)},setpts=PTS-STARTPTS[body]`,
      fadeSeconds > 0
        ? `[body][still]xfade=transition=fade:duration=${fadeSeconds.toFixed(4)}:offset=${(seconds - fadeSeconds).toFixed(4)},format=yuv420p[v]`
        : `[body]null[v]`,
    ].join(';');
    const input = ['-f', 'concat', '-safe', '0', '-i', list];
    // A lossless master once, then the two web encodes from it.
    const master = `${base}.master.mkv`;
    ffmpeg([...input, '-filter_complex', filter, '-map', '[v]', '-c:v', 'ffv1', '-level', '3', '-r', String(fps), master]);
    const fit = (file, encodeAt, crfs) => {
      for (const crf of crfs) {
        encodeAt(crf);
        const bytes = fs.statSync(file).size;
        if (bytes <= maxBytes) return { crf, bytes };
      }
      return { crf: crfs.at(-1), bytes: fs.statSync(file).size, over: true };
    };
    const webm = fit(`${base}.webm`, (crf) =>
      ffmpeg(['-i', master, '-an', '-c:v', 'libvpx-vp9', '-b:v', '0', '-crf', String(crf), '-row-mt', '1', '-deadline', 'good', '-cpu-used', '2', '-g', String(fps * 4), '-pix_fmt', 'yuv420p', `${base}.webm`]),
      [32, 36, 40, 44, 48],
    );
    const mp4 = fit(`${base}.mp4`, (crf) =>
      ffmpeg(['-i', master, '-an', '-c:v', 'libx264', '-preset', 'slow', '-crf', String(crf), '-profile:v', 'high', '-pix_fmt', 'yuv420p', '-movflags', '+faststart', '-g', String(fps * 4), `${base}.mp4`]),
      [22, 25, 28, 31, 34],
    );
    // The poster: that frame at the clip's size, from the frames (not the encode).
    const posterAt = Math.min(count - 1, Math.round((poster / 1000) * fps));
    ffmpeg(['-i', path.join(dir, picks[posterAt]), '-vf', shape, '-frames:v', '1', '-update', '1', `${base}.png`]);
    fs.rmSync(master, { force: true });
    results.push({ name: `${name}${variant.suffix}`, width: variant.width, seconds, frames: count, distinct, webm, mp4 });
  }
  return results;
}

/** Stills from an encoded clip at `times` (s), for looking at. */
export function stills(file, times, prefix) {
  return times.map((t, n) => {
    const png = `${prefix}-${n}.png`;
    ffmpeg(['-ss', String(t), '-i', file, '-frames:v', '1', '-update', '1', png]);
    return png;
  });
}
