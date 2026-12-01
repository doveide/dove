// Debugger: the agent debugs a crashing C++ program with dove's own
// debugger: the Debug panel stops on the crash with `node = 0x0` among the
// locals, and the agent's debug card says why.
import { spawnSync } from 'node:child_process';
import path from 'node:path';
import { call } from '../lib/model.mjs';
import { git, write } from '../lib/project.mjs';

export const name = 'debugger';
export const about = 'The agent runs the program under the Debug panel, stops on the null dereference, explains it';

const has = (tool) => spawnSync('where', [tool], { encoding: 'utf8' }).status === 0;

export function needs() {
  return has('clang++') && has('lldb-dap') ? null : 'needs clang++ and lldb-dap on PATH (LLVM, e.g. winget install MartinStorsjo.LLVM-MinGW.UCRT)';
}

const MAIN = `#include <cstdio>

struct Node {
    int value;
    Node* next;
};

int sum(const Node* node) {
    int total = 0;
    while (true) {
        total += node->value;
        node = node->next;
        if (node->value == 0) break;
    }
    return total;
}

int main() {
    Node c{30, nullptr}, b{20, &c}, a{10, &b};
    std::printf("summing\\n");
    std::fflush(stdout);
    return sum(&a);
}
`;

export function project(dir) {
  const folder = path.join(dir, 'kestrel');
  write(folder, {
    'main.cpp': MAIN,
    'README.md': '# kestrel\n\nSums a linked list. `clang++ -g -O0 -o kestrel.exe main.cpp`\n',
    '.gitignore': '*.exe\n*.pdb\n',
  });
  const built = spawnSync('clang++', ['-g', '-O0', '-o', 'kestrel.exe', 'main.cpp'], { cwd: folder, encoding: 'utf8' });
  if (built.status !== 0) throw new Error(`clang++: ${built.stderr}`);
  git(folder);
  return folder;
}

const PROMPT = 'kestrel.exe crashes, find out why';

let finish;
const finished = new Promise((resolve) => (finish = resolve));
let explain;
/** Resolves when the agent starts on its explanation. */
const explaining = new Promise((resolve) => (explain = resolve));

export function reply({ steps }) {
  switch (steps) {
    case 0:
      return { delay: 500, tool: call('debug', { op: 'start', program: 'kestrel.exe' }) };
    case 1:
      return { delay: 700, tool: call('debug', { op: 'eval', expr: 'node' }) };
    default: {
      const text =
        '`sum` walks off the end of the list: after the last node, `node = node->next` makes `node` null and line 13 reads `node->value` through it. Check `node` before reading it.';
      explain();
      // The play is back on the agent's tab by the time it streams.
      setTimeout(finish, 1300 + 30 * text.split(' ').length);
      return { delay: 1300, chunk: 30, text };
    }
  }
}

// The agent block's Flock tab (logical px): the stop opens main.cpp over
// the chat in the same block.
const FLOCK_TAB = [311, 64];

export async function prepare(dove, ctx) {
  ctx.agent = await dove.newAgent();
  await ctx.sleep(1500);
}

export async function play(dove, ctx) {
  await ctx.sleep(300);
  ctx.mark('typing');
  for (let at = 0; at < PROMPT.length; at += 2) {
    await dove.type(PROMPT.slice(at, at + 2));
    await ctx.sleep(20);
  }
  await ctx.sleep(250);
  await dove.key('enter');
  ctx.mark('sent');
  // The stop shows in main.cpp and the Debug panel; then back to the chat
  // for the debug card and the explanation.
  await Promise.race([explaining, ctx.sleep(30000)]);
  await ctx.sleep(700);
  await dove.click(...FLOCK_TAB);
  await Promise.race([finished, ctx.sleep(30000)]);
  ctx.mark('done');
  await ctx.sleep(2500);
}

export const clip = (marks) => ({
  from: marks.typing - 200,
  length: Math.max(8000, marks.done - marks.typing + 1600),
  // The debug card and the explanation under it.
  poster: marks.done - marks.typing + 900,
});
export const fade = 500;
export const crops = (ctx) => ({ card: { x: ctx.agent.x, y: ctx.agent.y, width: ctx.agent.width, height: ctx.agent.height } });
