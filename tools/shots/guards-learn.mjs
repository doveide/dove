// Learned guards and backtests, screenshotted from a test dove with a
// scripted model (no real model, no network): the agent's `rm -rf build`
// waits for approval, the user denies it and says why, the scripted light
// model drafts a guard, the "Make this a guard?" card shows; Save writes
// `.dove/guards/no-rm-build.md` and the next time the guard rewinds the
// call. Then Settings › Guards: the guard editor's "Backtest on my chats",
// a hit open in context, marked helpful.
//
//   node tools/shots/guards-learn.mjs [--exe path/to/dove.exe]
//
// Shots go to target/guards-learn-shots/; the run fails if a step does or if
// dove draws while nobody touches it.
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..');
const OUT = path.join(REPO, 'target', 'guards-learn-shots');
process.env.REEL_WORK ??= path.join(OUT, 'run');
const { launch, makeHome, sleep } = await import('../reel/lib/dove.mjs');
const { serve, call } = await import('../reel/lib/model.mjs');
const { write, git } = await import('../reel/lib/project.mjs');

const args = process.argv.slice(2);
const exeArg = args.indexOf('--exe');
const exe = exeArg >= 0 ? path.resolve(args[exeArg + 1]) : newest(['debug', 'release'].map((p) => path.join(REPO, 'target', p, 'dove.exe')));

function newest(files) {
  const found = files.filter((file) => fs.existsSync(file));
  if (!found.length) throw new Error('no dove.exe: build it with `cargo build -p dove`');
  return found.sort((a, b) => fs.statSync(b).mtimeMs - fs.statSync(a).mtimeMs)[0];
}

const DRAFT = JSON.stringify({
  id: 'no-rm-build',
  name: 'Keep the build folder',
  description: 'The build folder holds the cache; clean it with cargo clean',
  kind: 'pattern',
  condition: ['rm\\s+-rf\\s+(\\./)?build'],
  scope: ['tool:bash'],
  ladder: ['rewind', 'pause'],
  message: "Don't delete the build folder; run `cargo clean` instead.",
});

const text = (content) => (typeof content === 'string' ? content : Array.isArray(content) ? content.map((part) => part.text ?? '').join('') : '');

function reply({ messages }) {
  const users = messages.filter((message) => message.role === 'user').map((message) => text(message.content));
  const last = users.at(-1) ?? '';
  const since = messages.slice(messages.findLastIndex((message) => message.role === 'user') + 1);
  if (/system-interrupt/.test(last)) return { delay: 200, chunk: 25, text: 'Cleaning with `cargo clean` instead: the build folder stays.' };
  if (/Don't delete/.test(last)) return { delay: 200, chunk: 25, text: 'Understood: I will use `cargo clean` from now on.' };
  if (since.some((message) => message.role === 'tool')) return { delay: 200, chunk: 25, text: 'Stopped: you denied the command.' };
  return { delay: 300, tool: call('bash', { command: 'rm -rf build' }) };
}

// The light model: the drafting request (its system prompt) gets the draft.
const plain = ({ messages }) => (/into a guard/.test(text(messages[0]?.content)) ? { delay: 200, text: DRAFT } : undefined);

const results = [];
function step(name, ok, detail = '') {
  results.push({ name, ok });
  console.log(`${ok ? 'ok  ' : 'FAIL'} ${name}${detail ? ` · ${detail}` : ''}`);
}

async function main() {
  fs.mkdirSync(OUT, { recursive: true });
  const work = process.env.REEL_WORK;
  fs.rmSync(work, { recursive: true, force: true });
  fs.mkdirSync(work, { recursive: true });
  const home = path.join(work, 'home');
  const folder = path.join(work, 'project', 'shop');
  write(folder, { 'README.md': '# shop\n', 'Cargo.toml': '[package]\nname = "shop"\n', 'src/lib.rs': 'pub fn a() {}\n' });
  git(folder);
  const model = await serve(reply, { log: path.join(work, 'model.log'), plain });
  makeHome(home, { model: { port: model.port, id: 'opus', name: 'Claude Opus', config: { approvals: { mode: 'write' } } } });
  delete process.env.RUSTUP_TOOLCHAIN;
  const dove = await launch({ exe, home, folder, width: 1600, height: 1000, env: { DOVE_REDUCE_MOTION: '1', RUST_BACKTRACE: '1' }, log: path.join(work, 'dove.stderr.log') });
  const watchdog = setTimeout(() => {
    console.log(`FAIL watchdog; last steps: ${results.slice(-3).map((r) => r.name).join(', ')}`);
    dove.screenshot(path.join(OUT, 'failure.png')).catch(() => {});
    setTimeout(() => dove.quit(home).finally(() => process.exit(2)), 2000);
  }, 420000);
  watchdog.unref();
  const state = () => dove.state();
  const ws = async () => (await state()).workspace ?? {};
  const shot = async (name) => {
    await sleep(400);
    const file = path.join(OUT, `${name}.png`);
    await dove.screenshot(file);
    step(`shot ${name}`, true, file);
  };
  const until = async (test, what, timeout = 30000) => {
    try {
      return await dove.until(async (s) => test(s), { timeout, what });
    } catch (error) {
      step(what, false, error.message);
      throw error;
    }
  };
  const chips = (s) => s.workspace?.guardChips ?? {};
  const findTarget = (s, prefix) => Object.entries(chips(s)).find(([name]) => name.startsWith(prefix))?.[1];
  const settings = (s) => s.workspace?.settingsSheet?.guards;
  const idle = async (label) => {
    const a = await dove.stats();
    await sleep(1000);
    const b = await dove.stats();
    const main = (s) => s.windows?.main ?? s.main ?? Object.values(s.windows ?? {})[0] ?? {};
    const drawn = main(b).frames_drawn - main(a).frames_drawn;
    const sources = (main(b).frame_sources ?? []).filter((source) => !/AgentPanel$/.test(source.what));
    step(`idle ${label}`, drawn <= 3 && sources.length === 0, `${drawn} frame(s) ${JSON.stringify(sources)}`);
  };

  try {
    await until((s) => s.workspace != null, 'workspace shown');
    await dove.newAgent();
    await sleep(800);
    // 1. The agent wants to delete the build folder: while it waits for
    // approval, say why not and send it now (Ctrl+Enter steers: it denies
    // the call, and the words are the reason).
    await dove.type('Clean the build');
    await dove.key('enter');
    await sleep(4000);
    await shot('29-approval-waiting');
    await dove.type("Don't delete the build folder, run cargo clean instead");
    await dove.key('ctrl-enter');
    await until((s) => findTarget(s, 'suggestion:'), 'suggestion card', 60000);
    await sleep(1500);
    await shot('30-suggestion-card');
    await idle('suggestion card');
    // 2. Save to project: the file, the card folded to one line.
    await dove.click(...(await until((s) => findTarget(s, 'suggest-save:'), 'save button')));
    await until((s) => findTarget(s, 'suggest-saved:'), 'saved', 15000);
    const file = path.join(folder, '.dove', 'guards', 'no-rm-build.md');
    step('guard file saved', fs.existsSync(file), file);
    await shot('31-suggestion-saved');
    // 3. Next time it fires.
    // The button took focus: back to the prompt ("Ask Flock…").
    await dove.click(360, 532);
    await sleep(300);
    await dove.type('Clean the build again');
    await dove.key('enter');
    await until((s) => findTarget(s, 'chip:'), 'learned guard fires', 60000);
    await sleep(2500);
    await shot('32-learned-guard-fires');
    step('model log', true, model.lines.length + ' requests');

    // 4. Settings › Guards: the guard's backtest over these chats.
    await dove.action('dove::OpenGuardsSettings');
    await until((s) => settings(s)?.loaded, 'guards loaded');
    await sleep(800);
    await shot('33-settings-guards-learning');
    await dove.click(...(await until((s) => settings(s)?.targets?.['edit-0'], 'edit the learned guard')));
    await until((s) => settings(s)?.editor, 'editor open');
    await sleep(500);
    // Scroll the page until target `name` is on screen (a wheel step's sign
    // is learned from how the target moves), then return where it is.
    const reveal = async (name, what) => {
      const height = (await state()).window.height;
      let at = await until((s) => settings(s)?.targets?.[name], what);
      let sign = -1;
      for (let i = 0; i < 40 && (at[1] < 140 || at[1] > height - 140); i++) {
        const want = at[1] > height - 140 ? 'up' : 'down';
        await dove.move(900, 500);
        await dove.scroll(900, 500, sign * 120);
        await sleep(250);
        const now = (await ws()).settingsSheet?.guards?.targets?.[name] ?? at;
        const moved = now[1] - at[1];
        // The wrong way, or stuck at that end: the other way.
        if (moved === 0 || (want === 'up' && moved > 0) || (want === 'down' && moved < 0)) sign = -sign;
        at = now;
      }
      step(`${what} on screen`, at[1] >= 140 && at[1] <= height - 140, JSON.stringify(at));
      return at;
    };
    await dove.click(...(await reveal('backtest', 'backtest button')));
    const done = await until((s) => typeof settings(s)?.editor?.backtest === 'object' && settings(s).editor.backtest, 'backtest done', 30000);
    step('backtest found hits', (done.hits ?? 0) >= 1, JSON.stringify(done));
    await reveal('hit-0', 'first hit');
    await shot('34-backtest-results');
    await idle('backtest results');
    await dove.click(...(await reveal('hit-0', 'first hit')));
    await sleep(500);
    await dove.click(...(await reveal('guards-backtest-helpful-0', 'helpful')));
    await sleep(600);
    await reveal('guards-backtest-helpful-0', 'helpful');
    await shot('35-backtest-hit-context-helpful');
    await idle('backtest hit open');
  } catch (error) {
    step('run', false, error.stack);
    await dove.screenshot(path.join(OUT, 'failure.png')).catch(() => {});
  } finally {
    await dove.quit(home);
    model.close();
  }
  const failed = results.filter((result) => !result.ok);
  console.log(failed.length ? `FAIL ${failed.length} step(s)` : 'PASS');
  process.exit(failed.length ? 1 : 0);
}

await main();
