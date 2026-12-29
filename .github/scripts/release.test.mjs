// Run: node --test .github/scripts/release.test.mjs
import { test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { start } from './release.mjs';

const folder = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../workflows');
/** A workflow without its comments. */
const read = (name) => fs.readFileSync(path.join(folder, name), 'utf8').replace(/(^|\s)#.*$/gm, '$1');
const release = read('release.yml');
/** The text of one of the release's jobs. */
const job = (name) => release.match(new RegExp(`^  ${name}:\\n((?:    .*\\n|\\n)*)`, 'm'))[1];

test('only a person starts a release, never a merge', () => {
  const triggers = release.match(/^on: *\n((?: .*\n|\n)*)/m)[1];
  assert.equal(triggers.trim(), 'workflow_dispatch:');
});

/** A GitHub with these releases, and a full run of the tests that ended so. */
const github = (releases, proof) => (path) => {
  if (path.includes('/releases?')) return releases;
  if (path.includes('/jobs?')) return { jobs: [{ name: 'proof', conclusion: proof }] };
  return { workflow_runs: [{ id: 1, event: 'workflow_dispatch' }] };
};
const main = { commit: 'abc', count: 37, ref: 'refs/heads/main' };

test('a release is numbered after its commit, and says whether everything was tested', () => {
  const before = [{ tag_name: 'v0.2.4' }];
  assert.deepEqual(start('o/r', main, github(before, 'success')), { version: '0.2.37', tested: true });
  assert.deepEqual(start('o/r', main, github(before, 'skipped')), { version: '0.2.37', tested: false });
});

test('a commit that is already released is refused', () => {
  assert.throws(() => start('o/r', main, github([{ tag_name: 'v0.2.37' }], 'success')), /0\.2\.37 is already released/);
  // A branch is built to try the workflow, and never published.
  const branch = { ...main, ref: 'refs/heads/work/x' };
  assert.equal(start('o/r', branch, github([{ tag_name: 'v0.2.37' }], 'success')).version, '0.2.37');
});

test('a release that has not been tested runs every check', () => {
  assert.match(job('tests'), /^    if: needs\.start\.outputs\.tested != 'true'$/m);
  assert.match(job('tests'), /^    uses: \.\/\.github\/workflows\/ci\.yml$/m);
  assert.match(read('ci.yml'), /^  workflow_call: *$/m);
});

test('nothing is published unless the tests and both builds passed, on main', () => {
  assert.match(job('publish'), /^    needs: \[start, tests, build, mac\]$/m);
  // GitHub's expression is also JavaScript.
  const condition = job('publish').match(/^    if: \$\{\{ (.*) \}\}$/m)[1];
  const published = ({ ref = 'refs/heads/main', tested = 'false', cancelled = false, ...results } = {}) => {
    const needs = { start: { result: 'success', outputs: { tested } } };
    for (const name of ['tests', 'build', 'mac']) needs[name] = { result: results[name] ?? 'success' };
    return new Function('github', 'needs', 'cancelled', `return ${condition}`)({ ref }, needs, () => cancelled);
  };
  assert.equal(published(), true);
  assert.equal(published({ tests: 'skipped', tested: 'true' }), true);
  assert.equal(published({ tests: 'skipped' }), false);
  for (const name of ['tests', 'build', 'mac']) {
    for (const result of ['failure', 'cancelled']) assert.equal(published({ [name]: result }), false, `${name}: ${result}`);
  }
  for (const name of ['build', 'mac']) assert.equal(published({ [name]: 'skipped' }), false, name);
  assert.equal(published({ ref: 'refs/heads/work/x' }), false);
  assert.equal(published({ cancelled: true }), false);
});
