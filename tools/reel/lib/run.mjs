// One scenario end to end: its project and scripted model, a test dove,
// the steps played while dove records itself, then the clips.
import fs from 'node:fs';
import path from 'node:path';
import { WORK, launch, makeHome, sleep } from './dove.mjs';
import { serve } from './model.mjs';
import { encode } from './encode.mjs';

/** The window every clip is recorded at, in logical px (at the monitor's scale, 2.5 here). */
export const WINDOW = { width: 1440, height: 900 };

/**
 * A scenario module exports:
 *   name, about                     the clip's name and a line about it
 *   needs?(): string | null         why it can't record on this build (a missing feature), else null
 *   project(dir): folder            make the test project under `dir`; the folder dove opens
 *   reply?(request)                 the scripted model (lib/model.mjs), when the scenario runs an agent
 *   plain?(request)                 its answer to a request without tools (a title, a run's summary); else "Scripted"
 *   catalog?                        bundled models it answers as too: { provider: [model id…] } (lib/dove.mjs makeHome)
 *   config?                         agent config.json fields over the scripted defaults (e.g. `roles` on catalog models, for prices)
 *   settings?, env?                 settings.json fields and environment for the test dove
 *   agents?                         Flock agent definitions for its profile: { name: markdown }
 *   prepare?(dove, ctx)             layout and setup before recording starts
 *   play(dove, ctx)                 the recorded steps; ctx.mark(name) notes when something happens,
 *                                   ctx.probe(name) saves a screenshot to <work>/probe/ under REEL_PROBE=1
 *   clip(marks): { from, length }   the clip's span, ms from the recording's start
 *   poster?, fade?                  ms into the clip for the poster; ms crossfaded into the first frame
 *   crops?                          { name: { x, y, width, height } } logical px, or (ctx) => that
 *   maxSeconds?                     the longest the recording may run (default 40)
 *   others?                         record dove's other windows too (the driving windows), see `record`
 *   compose?(recorded, ctx)         make the frames the clips come from out of the recording:
 *                                   recorded = { dir, index, summary }; returns { dir, scale }
 *   cleanup?(ctx)                   after the run, whatever happened (stop helper processes)
 */
export async function run(scenario, { exe, out, keepFrames = false, log = console.log }) {
  const work = path.join(WORK, scenario.name);
  fs.rmSync(work, { recursive: true, force: true });
  fs.mkdirSync(work, { recursive: true });
  const home = path.join(work, 'home');
  const frames = path.join(work, 'frames');
  const folder = await scenario.project(path.join(work, 'project'));
  const model = scenario.reply ? await serve(scenario.reply, { log: path.join(work, 'model.log'), plain: scenario.plain }) : null;
  makeHome(home, {
    settings: scenario.settings,
    agents: scenario.agents,
    model: model && { port: model.port, id: 'opus', name: 'Claude Opus', catalog: scenario.catalog, config: scenario.config },
  });
  const marks = {};
  const ctx = {
    work,
    folder,
    marks,
    sleep,
    log,
    /** Note when `name` happened (ms since the recording started; before it: since launch). */
    mark(name) {
      marks[name] = Date.now();
      return marks[name];
    },
    /** Under REEL_PROBE=1, the window now as <work>/probe/<name>.png (for reading positions off). */
    async probe(name) {
      if (process.env.REEL_PROBE !== '1') return;
      const file = path.join(work, 'probe', `${name}.png`);
      fs.mkdirSync(path.dirname(file), { recursive: true });
      await ctx.dove.screenshot(file).catch((error) => log(`probe ${name}: ${error.message}`));
    },
  };
  const dove = await launch({ exe, home, folder, ...WINDOW, env: scenario.env ?? {}, log: path.join(work, 'dove.stderr.log') });
  ctx.dove = dove;
  let summary;
  try {
    ctx.window = (await dove.state()).window;
    if (scenario.prepare) await scenario.prepare(dove, ctx);
    const recorder = await dove.another();
    const recording = recorder.send({ cmd: 'record', dir: frames, fps: 30, seconds: scenario.maxSeconds ?? 40, others: !!scenario.others });
    // Give the first sample a moment before anything happens.
    await sleep(400);
    try {
      await scenario.play(dove, ctx);
    } finally {
      await dove.send({ cmd: 'record_stop' });
      summary = await recording;
      recorder.close();
    }
  } finally {
    await dove.quit(home);
    await model?.close();
    await scenario.cleanup?.(ctx);
  }
  const started = summary.started_unix_ms;
  const at = Object.fromEntries(Object.entries(marks).map(([name, when]) => [name, when - started]));
  const crops = typeof scenario.crops === 'function' ? scenario.crops(ctx) : scenario.crops ?? {};
  const index = JSON.parse(fs.readFileSync(path.join(frames, 'frames.json'), 'utf8'));
  log(
    `${scenario.name}: ${summary.samples} frames presented in ${(summary.ms / 1000).toFixed(1)} s, ${summary.written} distinct, ` +
      `while busy ${busyRate(index.frames).toFixed(1)} frames/s; marks ${JSON.stringify(at)}`,
  );
  // The frames the clips come from: the main window's, or what the scenario
  // makes of the recording (which may note marks of its own).
  const source = scenario.compose
    ? await scenario.compose({ dir: frames, index, summary, marks: at }, ctx)
    : { dir: frames, scale: ctx.window.scale };
  Object.assign(at, source.marks ?? {});
  // One clip, or several cut from the one recording (each with its own name).
  const spans = [].concat(scenario.clip(at)).map((span) => ({
    name: scenario.name,
    poster: scenario.poster,
    fade: scenario.fade,
    crops,
    ...span,
  }));
  const results = [];
  for (const span of spans) {
    const encoded = encode({
      dir: source.dir,
      out,
      name: span.name,
      clip: { from: Math.round(span.from), length: Math.round(span.length) },
      scale: source.scale,
      fade: span.fade,
      poster: span.poster,
      crops: span.crops,
      maxBytes: span.maxBytes,
    });
    for (const result of encoded) {
      log(
        `  ${result.name}: ${result.width}px ${result.seconds.toFixed(2)} s from ${(span.from / 1000).toFixed(2)} s, ${result.distinct} distinct of ${result.frames} frames; ` +
          `webm ${(result.webm.bytes / 1024).toFixed(0)} KB (crf ${result.webm.crf}), mp4 ${(result.mp4.bytes / 1024).toFixed(0)} KB (crf ${result.mp4.crf})` +
          (result.webm.over || result.mp4.over ? ' OVER BUDGET' : ''),
      );
    }
    results.push(...encoded);
  }
  fs.writeFileSync(path.join(work, 'summary.json'), JSON.stringify({ summary, marks: at, spans, results }, null, 1));
  if (!keepFrames) {
    fs.rmSync(frames, { recursive: true, force: true });
    fs.rmSync(source.dir, { recursive: true, force: true });
  }
  return { summary, marks: at, spans, results };
}

/** Frames a second while the window animates: over the gaps under 100 ms. */
function busyRate(frames) {
  const gaps = [];
  for (let n = 1; n < frames.length; n++) gaps.push(frames[n].t - frames[n - 1].t);
  const busy = gaps.filter((gap) => gap < 100);
  return busy.length ? 1000 / (busy.reduce((sum, gap) => sum + gap, 0) / busy.length) : 0;
}
