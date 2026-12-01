// Changes: the agent's change as one complete diff; a hunk is kept, a line
// gets a review comment that goes to the agent, and the agent answers it
// with an edit.
import path from 'node:path';
import { call } from '../lib/model.mjs';
import { git, write } from '../lib/project.mjs';

export const name = 'changes';
export const about = "The agent's change in Changes: a hunk kept, a review comment sent, the agent's fix";

const CLIENT = `use std::time::Duration;

use crate::net::{fetch, Error};

pub struct Client {
    base: String,
}

impl Client {
    pub fn new(base: &str) -> Self {
        Self { base: base.to_owned() }
    }

    pub fn get(&self, path: &str) -> Result<String, Error> {
        let mut attempt = 0;
        loop {
            match fetch(&self.base, path) {
                Ok(body) => return Ok(body),
                Err(_) if attempt < 3 => {
                    attempt += 1;
                    std::thread::sleep(Duration::from_millis(200));
                }
                Err(error) => return Err(error),
            }
        }
    }
}
`;

const CLIENT_NEW = `use std::time::Duration;

use crate::config::Config;
use crate::net::{fetch, Error};

pub struct Client {
    base: String,
    config: Config,
}

impl Client {
    pub fn new(base: &str, config: Config) -> Self {
        Self { base: base.to_owned(), config }
    }

    pub fn get(&self, path: &str) -> Result<String, Error> {
        let mut attempt = 0;
        loop {
            match fetch(&self.base, path) {
                Ok(body) => return Ok(body),
                Err(_) if attempt < self.config.retries => {
                    attempt += 1;
                    let backoff = self.config.backoff_ms << attempt;
                    std::thread::sleep(Duration::from_millis(backoff));
                }
                Err(error) => return Err(error),
            }
        }
    }
}
`;

const CONFIG = `/// How the client retries a failed request.
#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// Attempts after the first.
    pub retries: u32,
    /// The first wait; it doubles each attempt.
    pub backoff_ms: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self { retries: 3, backoff_ms: 100 }
    }
}
`;

export function project(dir) {
  const folder = path.join(dir, 'atlas');
  write(folder, {
    'README.md': '# atlas\n\nAn HTTP client with retries.\n',
    'src/client.rs': CLIENT,
    'src/lib.rs': 'pub mod client;\npub mod net;\n',
    'src/net.rs': 'pub struct Error;\n\npub fn fetch(_base: &str, _path: &str) -> Result<String, Error> {\n    Err(Error)\n}\n',
  });
  git(folder);
  return folder;
}

let ready;
const edited = new Promise((resolve) => (ready = resolve));
let answered;
const replied = new Promise((resolve) => (answered = resolve));

export function reply({ steps, lastText, messages }) {
  const review = messages.some((message) => message.role === 'user' && /\[t1\]/.test(typeof message.content === 'string' ? message.content : JSON.stringify(message.content)));
  // The working tree's review starts a Flock session of its own: it reads
  // the file, fixes the line, answers the thread by its id.
  if (review) {
    const after = messages.findLastIndex((message) => message.role === 'user');
    const turn = messages.length - 1 - after;
    if (turn === 0) return { delay: 400, tool: call('read', { path: 'src/client.rs' }) };
    if (turn === 2) {
      return {
        delay: 500,
        tool: call('write', { path: 'src/client.rs', content: CLIENT_NEW.replace('self.config.backoff_ms << attempt;', '(self.config.backoff_ms << attempt).min(2_000);') }),
      };
    }
    setTimeout(answered, 600);
    return { delay: 200, chunk: 30, text: '[t1] Done: the backoff is capped at 2 s.' };
  }
  switch (steps) {
    // The files it replaces, read first (write refuses a file it hasn't seen).
    case 0:
      return { delay: 200, tool: call('read', { paths: [{ path: 'src/client.rs' }, { path: 'src/lib.rs' }] }) };
    case 1:
      return { delay: 200, tool: call('write', { path: 'src/config.rs', content: CONFIG }) };
    case 2:
      return { delay: 200, tool: call('write', { path: 'src/client.rs', content: CLIENT_NEW }) };
    case 3:
      return { delay: 200, tool: call('write', { path: 'src/lib.rs', content: 'pub mod client;\npub mod config;\npub mod net;\n' }) };
    default:
      setTimeout(ready, 300);
      return { delay: 100, text: 'Done: `Config` sets the retries and the backoff.' };
  }
}

export async function prepare(dove, ctx) {
  ctx.agent = await dove.newAgent();
  await ctx.sleep(1000);
  await dove.type('Make the retries configurable');
  await dove.key('enter');
  await Promise.race([edited, ctx.sleep(20000)]);
  await ctx.sleep(1000);
  await probe(dove, ctx, 'agent-done');
  await openChanges(dove, ctx);
  await probe(dove, ctx, 'changes');
}

async function probe(dove, ctx, label) {
  if (process.env.REEL_PROBE) await dove.screenshot(path.join(ctx.work, `probe-${label}.png`));
}

/** The agent's change in Changes, zoomed to the window. */
async function openChanges(dove, ctx) {
  await dove.action('dove::OpenChanges', { compare: 'working_tree' });
  ctx.changes = await dove.until((state) => state.panes.find((pane) => /^Changes/.test(pane.title)), { what: 'the Changes pane' });
  await ctx.sleep(800);
}

export async function play(dove, ctx) {
  await ctx.sleep(1200);
  await probe(dove, ctx, 'play-0');
  ctx.mark('start');
  await dove.key('j');
  await ctx.sleep(500);
  await dove.key('y');
  await ctx.sleep(900);
  await probe(dove, ctx, 'kept');
  await dove.key('j');
  await ctx.sleep(700);
  await dove.key('c');
  await ctx.sleep(300);
  for (const word of 'Cap the backoff: at 8 retries this waits 25 s.'.split(/(?<= )/)) {
    await dove.type(word);
    await ctx.sleep(30);
  }
  await ctx.sleep(400);
  await probe(dove, ctx, 'comment');
  await dove.key('ctrl-enter');
  ctx.mark('sent');
  await Promise.race([replied, ctx.sleep(15000)]);
  ctx.mark('replied');
  await ctx.sleep(1500);
  await probe(dove, ctx, 'replied');
}

export const clip = (marks) => ({
  from: marks.start - 600,
  length: Math.max(8000, marks.replied - marks.start + 1800),
  // The kept hunk, the comment and its answer.
  poster: marks.replied - marks.start + 1100,
});
export const fade = 500;
export const crops = (ctx) => ({ diff: { x: ctx.changes.x, y: ctx.changes.y, width: ctx.changes.width, height: ctx.changes.height } });
