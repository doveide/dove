// Record the website's clips from the real app:
//   node tools/reel/record.mjs [scenario...] [--exe <dove.exe>] [--out <dir>] [--keep-frames]
// With no scenario, all of them. See tools/reel/README.md.
import path from 'node:path';
import fs from 'node:fs';
import { pathToFileURL } from 'node:url';
import { REEL, REPO } from './lib/dove.mjs';
import { run } from './lib/run.mjs';

const ALL = ['flow', 'browser', 'computer', 'dock', 'flock', 'flows', 'debugger', 'changes'];
const args = process.argv.slice(2);
const option = (name) => {
  const at = args.indexOf(name);
  if (at < 0) return undefined;
  const [, value] = args.splice(at, 2);
  return value;
};
const exe = path.resolve(option('--exe') ?? path.join(REPO, 'target', 'release', 'dove.exe'));
const out = path.resolve(option('--out') ?? path.join(REEL, 'out'));
const keepFrames = args.includes('--keep-frames');
const names = args.filter((arg) => !arg.startsWith('--'));
const unknown = names.filter((name) => !ALL.includes(name));
if (unknown.length) {
  console.error(`unknown scenario ${unknown.join(', ')}; scenarios: ${ALL.join(', ')}`);
  process.exit(2);
}
if (!fs.existsSync(exe)) {
  console.error(`no dove at ${exe}: build it (cargo build --release -p dove) or pass --exe`);
  process.exit(2);
}

const failed = [];
for (const name of names.length ? names : ALL) {
  const scenario = await import(pathToFileURL(path.join(REEL, 'scenarios', `${name}.mjs`)).href);
  const missing = scenario.needs?.(exe);
  if (missing) {
    console.log(`${name}: skipped, ${missing}`);
    continue;
  }
  try {
    await run(scenario, { exe, out, keepFrames });
  } catch (error) {
    console.error(`${name}: failed: ${error.stack ?? error}`);
    failed.push(name);
  }
}
process.exit(failed.length ? 1 : 0);
