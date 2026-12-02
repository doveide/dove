// A test dove for the recorder: a fresh profile under the work folder (never
// the user's), DOVE_AUTOMATION=1, the window parked off every monitor at a
// fixed size, driven over the automation pipe
// (crates/dove/src/automation/protocol.rs).
import { spawn, spawnSync } from 'node:child_process';
import net from 'node:net';
import fs from 'node:fs';
import path from 'node:path';
import readline from 'node:readline';
import { fileURLToPath } from 'node:url';

export const REEL = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
export const REPO = path.resolve(REEL, '..', '..');
/** Profiles, projects, frames: everything a run makes but the clips. */
export const WORK = path.resolve(process.env.REEL_WORK ?? path.join(REPO, 'target', 'reel'));

export const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

function win(op, ...args) {
  const script = path.join(REEL, 'win.ps1');
  const result = spawnSync('powershell', ['-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', script, op, ...args.map(String)], { encoding: 'utf8' });
  return (result.stdout ?? '').trim();
}

const SETTINGS = {
  theme: 'Dusk',
  pace: 'Balanced',
  material: 'Glass',
  lean_look: true,
  nest_enabled: true,
  nest_opens_as: 'Hold',
  files_drawer_pinned: true,
  folder_popovers: true,
  dock_labels: 'Active',
  smooth_caret: true,
  smooth_scroll: true,
  typing_animation: true,
  default_agent: null,
  open_problems_on_failure: true,
  first_run_done: true,
  keymap: 'Dove',
  // A test instance never shows a window on screen.
  desktop_dock: { show: 'Off' },
};

/**
 * A fresh profile at `home`: settings (merged with `settings`), the
 * scripted model `fake/<model>` at `port` as every agent role, and Flock
 * agent definitions (`agents`: { name: markdown }) in its agent directory.
 * `model.catalog` ({ provider: [model id…] }) has the scripted model answer
 * as those bundled models too (their names and prices, a key for their
 * provider), for flows that pick them.
 */
export function makeHome(home, { settings = {}, model, agents = {} } = {}) {
  fs.rmSync(home, { recursive: true, force: true });
  const roaming = path.join(home, 'AppData', 'Roaming', 'dove');
  fs.mkdirSync(path.join(roaming, 'agent', 'agents'), { recursive: true });
  fs.mkdirSync(path.join(home, 'AppData', 'Local'), { recursive: true });
  fs.writeFileSync(path.join(roaming, 'settings.json'), JSON.stringify({ ...SETTINGS, ...settings }, null, 2));
  for (const [name, text] of Object.entries(agents)) fs.writeFileSync(path.join(roaming, 'agent', 'agents', `${name}.md`), text);
  if (model) {
    const id = model.id ?? 'scripted';
    fs.writeFileSync(
      path.join(roaming, 'agent', 'models.yml'),
      [
        'providers:',
        '  fake:',
        `    baseUrl: http://127.0.0.1:${model.port}/v1`,
        '    api: openai-completions',
        '    apiKey: fake-local-key',
        '    models:',
        `      - id: ${id}`,
        `        name: ${model.name ?? 'Scripted'}`,
        '        contextWindow: 200000',
        '        maxTokens: 8192',
        ...Object.entries(model.catalog ?? {}).flatMap(([provider, ids]) => [
          `  ${provider}:`,
          '    apiKey: fake-local-key',
          '    models:',
          ...ids.flatMap((bundled) => [`      - id: ${bundled}`, '        api: openai-completions', `        baseUrl: http://127.0.0.1:${model.port}/v1`]),
        ]),
        '',
      ].join('\n'),
    );
    const role = `fake/${id}`;
    const config = { roles: { lead: role, worker: role, runner: role, reviewer: role }, approvals: { mode: 'yolo' }, ...(model.config ?? {}) };
    fs.writeFileSync(path.join(roaming, 'agent', 'config.json'), JSON.stringify(config, null, 2));
  }
}

class Pipe {
  constructor(socket) {
    this.socket = socket;
    this.waiting = [];
    readline.createInterface({ input: socket }).on('line', (line) => this.waiting.shift()?.(line));
  }
  ask(line) {
    return new Promise((resolve, reject) => {
      if (this.socket.destroyed) return reject(new Error('the automation pipe is closed'));
      this.waiting.push(resolve);
      this.socket.write(line + '\n');
    });
  }
}

function connectPipe(pid) {
  return new Promise((resolve, reject) => {
    const socket = net.connect(`\\\\.\\pipe\\dove-automation-${pid}`);
    socket.once('connect', () => resolve(socket));
    socket.once('error', reject);
  });
}

export class Dove {
  constructor(pid, socket, child) {
    this.pid = pid;
    this.child = child;
    this.pipe = new Pipe(socket);
  }
  async send(command) {
    const answer = JSON.parse(await this.pipe.ask(JSON.stringify(command)));
    if (!answer.ok) throw new Error(`${JSON.stringify(command)} -> ${answer.error}`);
    return answer;
  }
  key(keys) { return this.send({ cmd: 'key', keys }); }
  type(text) { return this.send({ cmd: 'type', text }); }
  click(x, y, extra = {}) { return this.send({ cmd: 'click', x, y, ...extra }); }
  move(x, y) { return this.send({ cmd: 'move', x, y }); }
  scroll(x, y, dy, dx = 0) { return this.send({ cmd: 'scroll', x, y, dy, dx }); }
  drag(from, to, steps = 10) { return this.send({ cmd: 'drag', from, to, steps }); }
  action(name, data) { return this.send(data === undefined ? { cmd: 'action', name } : { cmd: 'action', name, data }); }
  state() { return this.send({ cmd: 'state' }); }
  stats() { return this.send({ cmd: 'stats' }); }
  active(active = true) { return this.send({ cmd: 'active', active }); }
  screenshot(file) { return this.send({ cmd: 'screenshot', path: file }); }
  /** A second connection: `record` blocks the one it is sent on. */
  async another() {
    return new Dove(this.pid, await connectPipe(this.pid), this.child);
  }
  /** The bounds of the first pane whose title matches `title` (string prefix or RegExp). */
  async pane(title) {
    const { panes } = await this.state();
    return panes.find((pane) => (title instanceof RegExp ? title.test(pane.title) : pane.title.startsWith(title)));
  }
  /** Poll `state` until `test(state)` returns something truthy; that value. */
  async until(test, { timeout = 20000, every = 100, what = 'a condition' } = {}) {
    const started = Date.now();
    for (;;) {
      const state = await this.state();
      const value = await test(state);
      if (value) return value;
      if (Date.now() - started > timeout) throw new Error(`timed out waiting for ${what}; panes: ${state.panes.map((p) => p.title).join(', ')}`);
      await sleep(every);
    }
  }
  /** A new agent block (`dove::NewAgent`, again if the first didn't take); its pane. */
  async newAgent() {
    for (let tries = 0; ; tries++) {
      await this.action('dove::NewAgent');
      try {
        return await this.until((state) => state.panes.find((pane) => /^Flock/.test(pane.title)), { timeout: 6000, what: 'the agent block' });
      } catch (error) {
        if (tries === 2) throw error;
      }
    }
  }
  close() { this.pipe.socket.destroy(); }
  /** Quit dove and make sure the process and its daemons are gone. */
  async quit(home) {
    try {
      this.pipe.socket.write(JSON.stringify({ cmd: 'quit' }) + '\n');
      await sleep(1500);
    } catch {}
    this.close();
    kill(this.pid);
    if (home) killDaemons(home);
  }
}

function kill(pid) {
  const listed = spawnSync('tasklist', ['/FI', `PID eq ${pid}`, '/FO', 'CSV', '/NH'], { encoding: 'utf8' }).stdout ?? '';
  if (/^"dove\.exe"/i.test(listed.trim())) spawnSync('taskkill', ['/PID', String(pid), '/T', '/F']);
}

/** The test profile's background daemons (terminals, agents). */
function killDaemons(home) {
  const root = path.join(home, 'AppData', 'Local', 'dove', 'daemon');
  if (!fs.existsSync(root)) return;
  const walk = (dir) =>
    fs.readdirSync(dir, { withFileTypes: true }).flatMap((entry) => (entry.isDirectory() ? walk(path.join(dir, entry.name)) : [path.join(dir, entry.name)]));
  for (const file of walk(root).filter((file) => /daemon-v\d+\.json$/.test(file))) {
    try {
      kill(JSON.parse(fs.readFileSync(file, 'utf8')).pid);
    } catch {}
  }
}

/**
 * Start the dove at `exe` (copied into the work folder first, so a build
 * can't swap it mid-run; a folder per recorder process, so two recorders
 * sharing a work folder don't fight over it) on `folder` with the profile
 * `home`; park its window off-screen with a client area of `width` x
 * `height` logical pixels.
 */
export async function launch({ exe, home, folder, width, height, env = {}, log }) {
  const bin = path.join(WORK, 'bin', String(process.pid), 'dove.exe');
  if (!fs.existsSync(bin)) {
    // Copies left by recorders that are gone (one that exited while its
    // dove still held the file), then this one's at exit.
    const alive = (pid) => {
      try {
        process.kill(pid, 0);
        return true;
      } catch (error) {
        return error.code === 'EPERM';
      }
    };
    const root = path.join(WORK, 'bin');
    for (const entry of fs.existsSync(root) ? fs.readdirSync(root) : []) {
      if (!/^\d+$/.test(entry) || alive(Number(entry))) continue;
      try {
        fs.rmSync(path.join(root, entry), { recursive: true, force: true });
      } catch {}
    }
    process.once('exit', () => {
      try {
        fs.rmSync(path.dirname(bin), { recursive: true, force: true });
      } catch {}
    });
  }
  fs.mkdirSync(path.dirname(bin), { recursive: true });
  fs.copyFileSync(exe, bin);
  const err = fs.openSync(log, 'w');
  const foreground = Number(win('fg')) || 0;
  const child = spawn(bin, [folder], {
    env: {
      ...process.env,
      USERPROFILE: home,
      DOVE_HOME: home,
      APPDATA: path.join(home, 'AppData', 'Roaming'),
      LOCALAPPDATA: path.join(home, 'AppData', 'Local'),
      DOVE_AUTOMATION: '1',
      RUST_LOG: 'info',
      ...env,
    },
    stdio: ['ignore', 'ignore', err],
    cwd: folder,
    windowsHide: true,
    detached: true,
  });
  fs.closeSync(err);
  child.unref();
  const started = Date.now();
  let socket;
  for (;;) {
    try {
      socket = await connectPipe(child.pid);
      break;
    } catch (error) {
      if (child.exitCode !== null) throw new Error(`dove exited with ${child.exitCode}, see ${log}`);
      if (Date.now() - started > 60000) {
        kill(child.pid);
        throw new Error(`no automation pipe after 60 s: ${error.message}`);
      }
      await sleep(50);
    }
  }
  const dove = new Dove(child.pid, socket, child);
  // Park first at the asked size (at the window's scale), then correct by
  // whatever the frame adds around the client area.
  const { window } = await dove.state();
  let outer = [Math.round(width * window.scale), Math.round(height * window.scale)];
  for (let tries = 0; tries < 4; tries++) {
    const parked = win('park', child.pid, foreground, outer[0], outer[1]);
    // Never leave a test window on the user's screen.
    const top = Number(win('rect', child.pid).split(' ')[1]);
    if (!parked.startsWith('parked') || !(top >= 10000)) {
      await dove.quit(home);
      throw new Error(`couldn't park the test window (${parked}; top ${top})`);
    }
    await sleep(300);
    const now = (await dove.state()).window;
    const dw = Math.round((width - now.width) * now.scale);
    const dh = Math.round((height - now.height) * now.scale);
    if (dw === 0 && dh === 0) break;
    outer = [outer[0] + dw, outer[1] + dh];
  }
  // A parked window is never the active one: say it is, so the caret and
  // focus rings show as they would for a user.
  await dove.active(true);
  return dove;
}
