// Language servers in a test dove: for JSON, YAML, TOML, CSS, HTML and
// Markdown, open a file whose server isn't installed, check the install bar,
// click Install (the server, and Node.js for the npm ones, go into the test
// profile's own folder), then wait for the server's diagnostics and show its
// completion and hover. Ends on Settings › Toolchains and checks that dove
// draws nothing at rest.
//
//   node tools/shots/lang-servers.mjs [--exe path/to/dove.exe] [--only json,yaml]
//
// Shots go to target/lang-shots/; each step prints a line, and the run fails
// if a step does.
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..');
const OUT = path.join(REPO, 'target', 'lang-shots');
process.env.REEL_WORK ??= path.join(OUT, 'run');
const { launch, makeHome, sleep } = await import('../reel/lib/dove.mjs');
const { write, git } = await import('../reel/lib/project.mjs');

const args = process.argv.slice(2);
const option = (name) => (args.includes(name) ? args[args.indexOf(name) + 1] : undefined);
const exe = path.resolve(option('--exe') ?? newest(['debug', 'release'].map((p) => path.join(REPO, 'target', p, 'dove.exe'))));
const only = option('--only')?.split(',');

function newest(files) {
  const found = files.filter((file) => fs.existsSync(file));
  if (!found.length) throw new Error('no dove.exe: build it with `cargo build -p dove`');
  return found.sort((a, b) => fs.statSync(b).mtimeMs - fs.statSync(a).mtimeMs)[0];
}

// Each file has a mistake its server reports, a place to complete and a
// word to hover (0-based line and column).
const LANGUAGES = [
  {
    id: 'json',
    name: 'JSON',
    file: 'package.json',
    text: '{\n  "name": 1,\n  "version": "1.0.0"\n}\n',
    complete: ['ctrl-home', 'down', 'down', 'end', { type: ',' }, 'enter', { type: '"' }, 'ctrl-space'],
    hover: [1, 4],
  },
  {
    id: 'yaml',
    name: 'YAML',
    file: '.github/workflows/ci.yml',
    text: 'on: push\njobs:\n  build:\n    runs-on: ubuntu-latest\n    stepz: []\n',
    complete: ['ctrl-home', 'down', 'down', 'down', 'end', 'enter', { type: 'time' }, 'ctrl-space'],
    hover: [3, 6],
  },
  {
    id: 'toml',
    name: 'TOML',
    file: 'Cargo.toml',
    text: '[package]\nname = "corner-shop"\nversion = \nedition = "2024"\n',
    complete: ['ctrl-end', { type: 'auth' }, 'ctrl-space'],
    hover: [1, 1],
  },
  {
    id: 'css',
    name: 'CSS',
    file: 'site.css',
    text: 'a {\n  colr: red;\n  color: blue;\n}\n',
    complete: ['ctrl-home', 'down', 'down', 'end', 'enter', { type: 'backg' }, 'ctrl-space'],
    hover: [2, 3],
  },
  {
    id: 'html',
    name: 'HTML',
    file: 'index.html',
    text: '<!DOCTYPE html>\n<html>\n<body>\n<div>hi</div>\n<style>a { colr: red }</style>\n</body>\n</html>\n',
    complete: ['ctrl-home', 'down', 'down', 'down', 'end', 'enter', { type: '<sec' }, 'ctrl-space'],
    hover: [3, 2],
  },
  {
    id: 'markdown',
    name: 'Markdown',
    file: 'GUIDE.md',
    text: '# Guide\n\n## Usage\n\nSee [usage](#usage) and [the notes](notes.md).\n',
    complete: ['ctrl-end', { type: 'Also [usage](#' }, 'ctrl-space'],
    hover: [4, 6],
  },
].filter((language) => !only || only.includes(language.id));

const work = process.env.REEL_WORK;
fs.rmSync(work, { recursive: true, force: true, maxRetries: 5 });
fs.mkdirSync(OUT, { recursive: true });
const home = path.join(work, 'home');
makeHome(home);
const folder = path.join(work, 'project');
write(folder, {
  'README.md': '# Corner shop\n\nA tiny project for the language server screenshots.\n',
  ...Object.fromEntries(LANGUAGES.map((language) => [language.file, language.text])),
});
git(folder);
const servers = path.join(home, 'AppData', 'Local', 'dove', 'servers');

let failed = false;
const step = async (what, run) => {
  const started = Date.now();
  try {
    const found = await run();
    console.log(`  ok   ${what}${found ? `: ${found}` : ''} (${Date.now() - started} ms)`);
    return found;
  } catch (error) {
    console.log(`  FAIL ${what}: ${error.message}`);
    failed = true;
    throw error;
  }
};

const dove = await launch({ exe, home, folder, width: 1600, height: 1000, env: { DOVE_REDUCE_MOTION: '1' }, log: path.join(work, 'dove.stderr.log') });
const shot = async (name) => {
  const file = path.join(OUT, `${name}.png`);
  await dove.screenshot(file);
  return file;
};
const keys = async (sequence) => {
  for (const key of sequence) {
    if (typeof key === 'string') await dove.key(key);
    else await dove.type(key.type);
    await sleep(80);
  }
};
const servers_of = (state, id) => state.language_servers.servers.filter((entry) => entry.language === id);

try {
  await step('workspace shown', () => dove.until((state) => state.workspace != null, { timeout: 30000 }));
  for (const language of LANGUAGES) {
    await step(`${language.id}: open ${language.file}`, async () => {
      await dove.action('dove::FileFinder');
      await sleep(400);
      await dove.type(language.file);
      await sleep(600);
      await dove.key('enter');
      return dove.until((state) => state.workspace?.active_file?.replaceAll('\\', '/').endsWith(language.file) && 'opened', {
        what: language.file,
      });
    });
    // CSS and HTML come in JSON's package: installed with it, they need no bar.
    const bar = await step(`${language.id}: install bar`, async () => {
      const shown = (state) =>
        state.language_servers.bars.find(
          (bar) => bar.text.startsWith(`${language.name} support needs`) && bar.buttons.some((b) => b.label === 'Install'),
        ) ?? (servers_of(state, language.id).some((entry) => ['running', 'starting'].includes(entry.status)) && 'installed already');
      try {
        return await dove.until(shown, { timeout: 8000, what: 'the install bar' });
      } catch {
        // A Markdown file may open rendered: the bar shows with its source.
        await dove.action('dove::ToggleMarkdownMode');
        return dove.until(shown, { timeout: 20000, what: 'the install bar' });
      }
    });
    if (typeof bar === 'object') {
      await shot(`bar-${language.id}`);
      await step(`${language.id}: click Install`, async () => {
        const install = bar.buttons.find((button) => button.label === 'Install');
        await dove.click(install.x + install.width / 2, install.y + install.height / 2);
        await sleep(700);
        await shot(`installing-${language.id}`);
        return bar.text;
      });
    }
    await step(`${language.id}: server running`, () =>
      dove.until((state) => servers_of(state, language.id).find((entry) => entry.status === 'running') && `${servers_of(state, language.id)[0].label} from ${servers_of(state, language.id)[0].program}`, {
        timeout: 300000,
        every: 500,
        what: `${language.id}'s server`,
      }),
    );
    await step(`${language.id}: diagnostics`, () =>
      dove.until((state) => {
        const count = servers_of(state, language.id).reduce((sum, entry) => sum + entry.diagnostics, 0);
        return count > 0 && `${count}`;
      }, { timeout: 90000, every: 500, what: 'a diagnostic' }),
    );
    await sleep(800);
    await shot(`diagnostics-${language.id}`);
    await step(`${language.id}: completion`, async () => {
      await keys(language.complete);
      await sleep(2500);
      return shot(`completion-${language.id}`);
    });
    await dove.key('escape');
    await step(`${language.id}: hover`, async () => {
      const state = await dove.state();
      const pane = state.panes.find((pane) => pane.title.startsWith(path.basename(language.file)));
      if (!pane) throw new Error('no pane for the file');
      const [line, col] = language.hover;
      // The editor's text: under the breadcrumb (28px) and the 4px body
      // padding, 21px lines, a gutter then 7.5px characters.
      const x = pane.x + 102 + col * 7.5 + 4;
      const y = pane.y + 32 + 4 + line * 21 + 52;
      await dove.move(x - 20, y);
      await sleep(200);
      await dove.move(x, y);
      await sleep(2500);
      return shot(`hover-${language.id}`);
    });
    await dove.move(10, 500);
    await sleep(300);
  }
  await step('settings: toolchains', async () => {
    await dove.action('dove::OpenToolchainsSettings');
    await dove.until((state) => state.workspace?.overlays?.settings, { what: 'the settings sheet' });
    await sleep(4000);
    return shot('settings-toolchains');
  });
  await step('settings: scrolled to the languages', async () => {
    const { window } = await dove.state();
    await dove.scroll(window.width / 2, window.height / 2, 20);
    await sleep(1500);
    await shot('settings-languages');
    await dove.scroll(window.width / 2, window.height / 2, 20);
    await sleep(1500);
    return shot('settings-languages-more');
  });
  await step('nothing draws at rest', async () => {
    await sleep(1500);
    const before = (await dove.stats()).windows.find((window) => window.main);
    await sleep(1000);
    const after = (await dove.stats()).windows.find((window) => window.main);
    if (after.frames_drawn !== before.frames_drawn || after.frame_sources.length) {
      throw new Error(`drew ${after.frames_drawn - before.frames_drawn} frames: ${JSON.stringify(after.frame_sources)}`);
    }
    return `${after.frames_drawn} frames, none in 1 s`;
  });
  console.log(`servers installed into ${servers}: ${fs.readdirSync(servers).join(', ')}`);
} catch {
  failed = true;
} finally {
  await dove.quit(home);
}
console.log(failed ? 'FAIL' : 'PASS');
process.exit(failed ? 1 : 0);
