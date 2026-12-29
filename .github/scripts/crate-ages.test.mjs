// Run: node --test .github/scripts/crate-ages.test.mjs
import { test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';

import { packages, tooNew } from './crate-ages.mjs';

const CRATES_IO = 'registry+https://github.com/rust-lang/crates.io-index';
const lock = (...list) =>
  `version = 4\n${list.map(([name, version, source = CRATES_IO]) => `\n[[package]]\nname = "${name}"\nversion = "${version}"\n${source && `source = "${source}"\n`}dependencies = [\n "bytes",\n]\n`).join('')}`;
const now = Date.parse('2026-12-29T12:00:00Z');
const dates = { 'tokio 1.55.1': '2026-12-27T19:19:34Z', 'tokio 1.55.0': '2026-12-20T00:00:00Z', 'syn 3.0.10': '2026-12-22T12:00:00Z' };
const published = async (name, version) => dates[`${name} ${version}`];
const check = (before, after, options) => tooNew(before, after, published, { now, exceptions: [], ...options });

test('a new version under 7 days old is refused, with its date', async () => {
  assert.deepEqual(await check(lock(['tokio', '1.54.1']), lock(['tokio', '1.55.1'])), [
    'tokio 1.55.1 was published on 2026-12-27, less than 7 days ago',
  ]);
});

test('a version is accepted once it is 7 days old', async () => {
  assert.deepEqual(await check(lock(), lock(['tokio', '1.55.0'], ['syn', '3.0.10'])), []);
});

test('a version that was there already, and our own crates, are left alone', async () => {
  const old = lock(['tokio', '1.55.1']);
  assert.deepEqual(await check(old, lock(['tokio', '1.55.1'], ['cli', '0.1.0', ''])), []);
});

test('a version that crates.io gives no date for is refused, unless it is an exception', async () => {
  const after = lock(['mystery', '1.0.0']);
  assert.equal((await check(lock(), after)).length, 1);
  assert.deepEqual(await check(lock(), after, { exceptions: ['mystery 1.0.0'] }), []);
});

test('it reads the real Cargo.lock', () => {
  const real = packages(fs.readFileSync(new URL('../../Cargo.lock', import.meta.url), 'utf8'));
  assert.ok(real.length > 100 && real.some((p) => /^tokio \d/.test(p)), `${real.length} packages`);
  assert.ok(!real.some((p) => p.startsWith('core-types ')));
});

test('CI runs it on a pull request before anything else', () => {
  const ci = fs.readFileSync(new URL('../workflows/ci.yml', import.meta.url), 'utf8');
  const first = ci.slice(ci.indexOf('\n  changes:\n'), ci.indexOf('\n  docs-tests:\n'));
  assert.match(first, /if: github\.event_name == 'pull_request'\n        run: node \.github\/scripts\/crate-ages\.mjs HEAD\^1\n/);
});
