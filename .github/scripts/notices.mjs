// The licence notices of everything a released elrio contains: Rust's own
// library, the crates it is built from, and the libraries and fonts of its web
// pages. Most of those licences ask that their notice goes with every copy, so
// each release carries this file (.github/workflows/release.yml).
//
//   node .github/scripts/notices.mjs <file>
//
// It needs `pnpm install` first. A dependency that says nothing about its
// licence stops the release.
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
const NOTICE = /^(licen[cs]e|copying|notice|copyright|unlicense)/i;

// The C library inside the Linux program, which comes with Rust's musl target
// but without its notice.
const MUSL = {
  name: 'musl',
  version: '1.2',
  licence: 'MIT',
  from: 'https://musl.libc.org',
  notices: [
    `Copyright © 2005-2020 Rich Felker, et al.

Permission is hereby granted, free of charge, to any person obtaining
a copy of this software and associated documentation files (the
"Software"), to deal in the Software without restriction, including
without limitation the rights to use, copy, modify, merge, publish,
distribute, sublicense, and/or sell copies of the Software, and to
permit persons to whom the Software is furnished to do so, subject to
the following conditions:

The above copyright notice and this permission notice shall be
included in all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.
IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY
CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT,
TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE
SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.`,
  ],
};

// The tools that leave some of their own code in the built pages: Tailwind its
// styles, Vite and its bundler Rolldown a little code that loads the pages.
// Each is found from the one before the slash. notices.check.mjs fails if the
// pages hold code from anything the file does not name.
const LEFT_BY_THE_BUILD = ['tailwindcss', 'vite', 'vite/rolldown'];

/** The licence files at the top of `folder`, as text. */
function notices(folder) {
  return fs
    .readdirSync(folder, { withFileTypes: true })
    .filter((f) => f.isFile() && NOTICE.test(f.name))
    .map((f) => f.name)
    .sort()
    .map((name) => fs.readFileSync(path.join(folder, name), 'utf8').trim());
}

/** The crates that `cli` is built from on any computer, without those only its tests or its build use. */
export function crates(metadata) {
  const packages = new Map(metadata.packages.map((p) => [p.id, p]));
  const nodes = new Map(metadata.resolve.nodes.map((n) => [n.id, n]));
  const start = metadata.packages.find((p) => p.name === 'cli' && !p.source).id;
  const seen = new Set([start]);
  for (const id of seen) {
    for (const dep of nodes.get(id).deps) if (dep.dep_kinds.some((k) => k.kind === null)) seen.add(dep.pkg);
  }
  return [...seen]
    .map((id) => packages.get(id))
    .filter((p) => p.source)
    .map((p) => ({ name: p.name, version: p.version, licence: p.license ?? p.license_file, from: p.repository, folder: path.dirname(p.manifest_path) }));
}

/** The folder of the package `name`, as the package in `from` finds it. */
function installed(name, from) {
  for (let at = from; ; at = path.dirname(at)) {
    const dir = path.join(at, 'node_modules', name);
    if (fs.existsSync(dir)) return fs.realpathSync(dir);
    if (path.dirname(at) === at) throw new Error(`${name} is not installed: run pnpm install`);
  }
}

const manifest = (folder) => JSON.parse(fs.readFileSync(path.join(folder, 'package.json'), 'utf8'));

/** What the web pages in `folder` contain: the packages they use, with those they use in turn, and `tools`. */
export function webPackages(folder, tools = []) {
  const found = new Map();
  const add = (dir) => {
    const p = manifest(dir);
    found.set(dir, { name: p.name, version: p.version, licence: p.license, from: p.repository?.url ?? p.repository, folder: dir });
  };
  const addUsed = (from) => {
    for (const name of Object.keys(manifest(from).dependencies ?? {})) {
      const dir = installed(name, from);
      if (found.has(dir)) continue;
      add(dir);
      addUsed(dir);
    }
  };
  const start = fs.realpathSync(folder);
  addUsed(start);
  for (const tool of tools) add(tool.split('/').reduce((from, name) => installed(name, from), start));
  return [...found.values()];
}

/** The text of the file: each notice once, under the names of all it covers. */
export function text(parts) {
  const unknown = parts.filter((p) => !p.licence).map((p) => p.name);
  if (unknown.length) throw new Error(`these say nothing about their licence: ${unknown.join(', ')}`);
  const line = (p) => `${p.name} ${p.version} (${p.licence})${p.from ? ` ${p.from}` : ''}`;
  const covers = new Map();
  for (const p of parts) for (const n of p.notices) covers.set(n, [...(covers.get(n) ?? []), `${p.name} ${p.version}`]);
  return [
    'elrio is under the Apache License 2.0. It contains the software and fonts listed',
    'here, each under its own licence. The notices that came with them follow the list.',
    '',
    ...parts.map(line).sort(),
    ...[...covers].flatMap(([notice, names]) => ['', '='.repeat(80), names.join(', '), '='.repeat(80), '', notice]),
    '',
  ].join('\n');
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const run = (...args) => execFileSync(args[0], args.slice(1), { cwd: root, encoding: 'utf8', maxBuffer: 1 << 28 }).trim();
  const rust = {
    name: "Rust's standard library",
    version: run('rustc', '--version').split(' ')[1],
    licence: 'MIT OR Apache-2.0, and others',
    from: 'https://github.com/rust-lang/rust',
    notices: [fs.readFileSync(path.join(run('rustc', '--print', 'sysroot'), 'share/doc/rust/COPYRIGHT-library.html'), 'utf8').trim()],
  };
  const parts = [...crates(JSON.parse(run('cargo', 'metadata', '--format-version', '1', '--locked'))), ...webPackages(path.join(root, 'ui'), LEFT_BY_THE_BUILD)];
  fs.writeFileSync(process.argv[2], text([rust, MUSL, ...parts.map((p) => ({ ...p, notices: notices(p.folder) }))]));
}
