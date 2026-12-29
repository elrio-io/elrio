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
  assert.deepEqual(triggers.match(/^  \S.*$/gm), ['  workflow_dispatch:']);
});

/**
 * A GitHub with these releases, a full run of the tests that ended so, and
 * the commit where it is compared with the highest release's.
 */
const github = (releases, proof, compared = 'ahead') => (path) => {
  if (path.includes('/compare/')) {
    assert.match(path, /\/compare\/v[\d.]+\.\.\.abc$/);
    return { status: compared };
  }
  if (path.includes('/releases?')) return releases;
  if (path.includes('/jobs?')) return { jobs: [{ name: 'proof', conclusion: proof }] };
  return { workflow_runs: [{ id: 1, event: 'workflow_dispatch' }] };
};
const main = { commit: 'abc', ref: 'refs/heads/main', step: 'patch' };
const releases = (...tags) => tags.map((tag) => ({ tag_name: tag }));

test('a release takes the next number, and says whether everything was tested', () => {
  const before = releases('v0.2.4', 'v0.2.1');
  assert.deepEqual(start('o/r', main, github(before, 'success')), { version: '0.2.5', tested: true });
  assert.deepEqual(start('o/r', main, github(before, 'skipped')), { version: '0.2.5', tested: false });
});

test('the next number follows the highest release, whatever order GitHub lists them in', () => {
  const next = (...tags) => start('o/r', main, github(releases(...tags), 'success')).version;
  assert.equal(next('v0.2.9', 'v0.2.10', 'v0.2.4'), '0.2.11');
  assert.equal(next('v0.2.30', 'v0.3.0', 'something-else'), '0.3.1');
});

test('a bigger step starts the smaller parts again', () => {
  const next = (step) => start('o/r', { ...main, step }, github(releases('v0.2.4'), 'success')).version;
  assert.equal(next('minor'), '0.3.0');
  assert.equal(next('major'), '1.0.0');
  assert.throws(() => next('huge'), /patch, minor or major/);
  const offered = release.match(/^        options: \[(.*)\]$/m)[1];
  assert.equal(offered, 'patch, minor, major');
  assert.match(release, /^        default: patch$/m);
  assert.match(job('start'), /^          STEP: \$\{\{ inputs\.step \}\}$/m);
});

// "Re-run all jobs" on an old run keeps its old commit. Released under a new
// number, it would become the version that people install.
test('only a commit that comes after the highest release is released', () => {
  const at = (compared, ref = main.ref) => () => start('o/r', { ...main, ref }, github(releases('v0.2.9', 'v0.2.10'), 'success', compared));
  assert.equal(at('ahead')().version, '0.2.11');
  assert.throws(at('identical'), /nothing has been merged since 0\.2\.10/);
  assert.throws(at('behind'), /older than 0\.2\.10/);
  assert.throws(at('diverged'), /does not come after 0\.2\.10/);
  // A branch is built to try the workflow, and never published.
  assert.equal(at('diverged', 'refs/heads/work/x')().version, '0.2.11');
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
