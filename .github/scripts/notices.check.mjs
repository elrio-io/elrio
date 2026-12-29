// Makes the real THIRD-PARTY-NOTICES.txt and checks it against the real pages.
// Its name keeps it out of `*.test.mjs`, which CI runs before anything is
// installed: this needs Rust and `pnpm install`.
// Run: node --test .github/scripts/notices.check.mjs
import { before, test } from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import { createRequire } from 'node:module';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
let file;

before(() => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'notices-'));
  const at = path.join(dir, 'THIRD-PARTY-NOTICES.txt');
  execFileSync('node', [path.join(root, '.github/scripts/notices.mjs'), at]);
  file = fs.readFileSync(at, 'utf8');
  fs.rmSync(dir, { recursive: true });
});

/** All the notices given under the name of `name`. */
function noticesOf(name) {
  // The list, then the names and the text of each notice in turn.
  const parts = file.split(/\n={80}\n(.+)\n={80}\n\n/);
  const found = [];
  for (let i = 1; i < parts.length; i += 2) {
    if (parts[i].split(', ').some((n) => n.startsWith(`${name} `))) found.push(parts[i + 1]);
  }
  return found.join('\n');
}

test('each kind of thing in the program has its own notice in the file', () => {
  for (const [name, notice] of [
    ["Rust's standard library", /The Rust Project/],
    ['musl', /Copyright © 2005-2020 Rich Felker/],
    ['tokio', /Copyright \(c\) Tokio Contributors/],
    ['react', /Copyright \(c\) Meta Platforms/],
    ['@fontsource-variable/inter', /SIL OPEN FONT LICENSE/i],
    ['tailwindcss', /Copyright \(c\) Tailwind Labs/],
    ['vite', /VoidZero Inc\. and Vite contributors/],
    ['rolldown', /VoidZero Inc\. & Contributors/],
  ]) {
    assert.match(noticesOf(name), notice, name);
  }
});

test('the pages hold no code from a package without a notice', async () => {
  const ui = path.join(root, 'ui');
  const vite = createRequire(path.join(ui, 'package.json')).resolve('vite');
  const { build } = await import(pathToFileURL(vite));
  const built = await build({ root: ui, logLevel: 'error', build: { write: false } });
  const packages = new Set();
  for (const part of [built].flat().flatMap((b) => b.output)) {
    // Code lists its modules. A stylesheet names its maker in its first comment.
    const modules = Object.entries(part.modules ?? {}).filter(([, m]) => m.renderedLength > 0);
    for (const [id] of modules) {
      // A tool's own code has no file, and a name such as "\0vite/preload-helper.js".
      const name = id.match(/.*node_modules\/((?:@[^/]+\/)?[^/]+)/)?.[1] ?? id.match(/^\0([^/]+)\//)?.[1];
      if (name) packages.add(name);
      else assert.ok(id.startsWith(ui), `whose code is ${JSON.stringify(id)}?`);
    }
    for (const [, name] of String(part.source ?? '').matchAll(/\/\*! ([\w@/-]+) v[\d.]+ \|/g)) packages.add(name);
  }
  // The build itself is read, not an empty answer.
  for (const name of ['react-dom', 'vite', 'tailwindcss']) assert.ok(packages.has(name), name);
  for (const name of packages) assert.notEqual(noticesOf(name), '', `${name} has no notice`);
});
