// Test projects: files written from a map, a git repository with one commit.
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';

/** Write `files` ({ 'relative/path': text }) under `folder`. */
export function write(folder, files) {
  for (const [file, text] of Object.entries(files)) {
    const full = path.join(folder, ...file.split('/'));
    fs.mkdirSync(path.dirname(full), { recursive: true });
    fs.writeFileSync(full, text);
  }
}

/** Run git in `folder` as the reel's author; its stdout. */
export function gitIn(folder, ...args) {
  const result = spawnSync('git', ['-c', 'user.name=dove', '-c', 'user.email=dove@local', '-c', 'core.autocrlf=false', ...args], {
    cwd: folder,
    encoding: 'utf8',
  });
  if (result.status !== 0) throw new Error(`git ${args.join(' ')}: ${result.stderr}`);
  return result.stdout;
}

/** A repository on `main` with everything in `folder` committed; its own
 * author (the test profile has no git identity), so dove can commit too. */
export function git(folder, message = 'Initial commit') {
  gitIn(folder, 'init', '-q', '-b', 'main');
  gitIn(folder, 'config', 'user.name', 'Corner Shop');
  gitIn(folder, 'config', 'user.email', 'shop@corner.example');
  gitIn(folder, 'add', '-A');
  gitIn(folder, 'commit', '-q', '-m', message);
}
