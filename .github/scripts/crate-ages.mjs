// Refuses a Rust package version published less than 7 days ago, as pnpm does
// for JavaScript (CLAUDE.md, "Commands"). A hijacked release is mostly found
// within days. Dependabot waits 7 days before it proposes a version, but
// Cargo.lock can still come out with newer ones, and names them nowhere else.
//
//   node .github/scripts/crate-ages.mjs <base>
//
// checks what Cargo.lock has now and did not have in <base>. Cargo can do this
// itself from version 1.100 (`registry.global-min-publish-age`): replace this
// file with that setting when rust-toolchain.toml gets there.
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
const DAY = 24 * 60 * 60 * 1000;
const CRATES_IO = 'registry+https://github.com/rust-lang/crates.io-index';

/** An exception names one exact version, such as 'tokio 1.54.1', with why and the date it can be removed. */
const EXCEPTIONS = [];

/** Each `name version` that a Cargo.lock takes from crates.io. */
export function packages(lock) {
  return lock
    .split('[[package]]')
    .slice(1)
    .map((p) => Object.fromEntries([...p.matchAll(/^(name|version|source) = "(.*)"$/gm)].map((m) => [m[1], m[2]])))
    .filter((p) => p.source === CRATES_IO)
    .map((p) => `${p.name} ${p.version}`);
}

/** A sentence for each package that is new in `after` and under 7 days old. `published` gives a version's date. */
export async function tooNew(before, after, published, { now = Date.now(), exceptions = EXCEPTIONS } = {}) {
  const had = new Set([...packages(before), ...exceptions]);
  const found = await Promise.all(
    packages(after)
      .filter((p) => !had.has(p))
      .map(async (p) => {
        const date = new Date(await published(...p.split(' ')));
        if (Number.isNaN(date.getTime())) return `${p} has no publication date on crates.io`;
        return now - date.getTime() < 7 * DAY ? `${p} was published on ${date.toISOString().slice(0, 10)}, less than 7 days ago` : [];
      }),
  );
  return found.flat();
}

/** When crates.io published a version, from its index. */
async function published(name, version) {
  const n = name.toLowerCase();
  const folder = n.length < 3 ? n.length : n.length === 3 ? `3/${n[0]}` : `${n.slice(0, 2)}/${n.slice(2, 4)}`;
  const answer = await fetch(`https://index.crates.io/${folder}/${n}`);
  if (!answer.ok) throw new Error(`crates.io answered ${answer.status} for ${name}`);
  const versions = (await answer.text()).trim().split('\n').map((line) => JSON.parse(line));
  return versions.find((v) => v.vers === version)?.pubtime;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const before = execFileSync('git', ['show', `${process.argv[2]}:Cargo.lock`], { cwd: root, encoding: 'utf8', maxBuffer: 1 << 26 });
  const after = fs.readFileSync(path.join(root, 'Cargo.lock'), 'utf8');
  const problems = await tooNew(before, after, published);
  for (const p of problems) console.error(p);
  if (problems.length) {
    console.error('Set each back with: cargo update -p <name> --precise <older version>');
    process.exit(1);
  }
  console.log('Every new Rust package version is at least 7 days old.');
}
