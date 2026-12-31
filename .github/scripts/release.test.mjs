// Run: node --test .github/scripts/release.test.mjs
import { test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { check, start } from './release.mjs';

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
 * A GitHub with these tags, a full run of the tests that ended so, and
 * the commit where it is compared with the highest release's.
 */
const github = (tags, proof, compared = 'ahead') => (path) => {
  if (path.includes('/compare/')) {
    assert.match(path, /\/compare\/v[\d.]+\.\.\.abc$/);
    return { status: compared };
  }
  if (path.endsWith('/git/matching-refs/tags/v')) return tags.map((tag) => ({ ref: `refs/tags/${tag}` }));
  if (path.includes('/jobs?')) return { jobs: [{ name: 'proof', conclusion: proof }] };
  return { workflow_runs: [{ id: 1, event: 'workflow_dispatch' }] };
};
const main = { commit: 'abc', ref: 'refs/heads/main', step: 'patch' };

test('a release takes the next number, and says whether everything was tested', () => {
  const before = ['v0.2.4', 'v0.2.1'];
  assert.deepEqual(start('o/r', main, github(before, 'success')), { version: '0.2.5', tested: true });
  assert.deepEqual(start('o/r', main, github(before, 'skipped')), { version: '0.2.5', tested: false });
});

test('the next number follows the highest release, whatever order GitHub lists them in', () => {
  const next = (...tags) => start('o/r', main, github(tags, 'success')).version;
  assert.equal(next('v0.2.9', 'v0.2.10', 'v0.2.4'), '0.2.11');
  assert.equal(next('v0.2.30', 'v0.3.0', 'v1-old'), '0.3.1');
});

// Deleting a bad release on GitHub keeps its tag, and a new release with that
// number would get the old commit. So numbers are counted from the tags.
test('the number of a deleted release is not used again', () => {
  const deleted = (path) => (path.includes('/releases') ? [{ tag_name: 'v0.2.4' }] : github(['v0.2.4', 'v0.2.5'], 'success')(path));
  assert.equal(start('o/r', main, deleted).version, '0.2.6');
});

test('a bigger step starts the smaller parts again', () => {
  const next = (step) => start('o/r', { ...main, step }, github(['v0.2.4'], 'success')).version;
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
  const at = (compared, ref = main.ref) => () => start('o/r', { ...main, ref }, github(['v0.2.9', 'v0.2.10'], 'success', compared));
  assert.equal(at('ahead')().version, '0.2.11');
  assert.throws(at('identical'), /nothing has been merged since 0\.2\.10/);
  assert.throws(at('behind'), /older than 0\.2\.10/);
  assert.throws(at('diverged'), /does not come after 0\.2\.10/);
  // A branch is built to try the workflow, and never published.
  assert.equal(at('diverged', 'refs/heads/work/x')().version, '0.2.11');
});

// "Re-run failed jobs" runs only the job that publishes, perhaps long after
// its number was picked.
test('just before publishing, the commit and the number must still be the newest', () => {
  const at = (version, tags, compared) => () => check('o/r', { commit: 'abc', version }, github(tags, 'success', compared));
  assert.doesNotThrow(at('0.3.0', ['v0.2.4'], 'ahead'));
  assert.throws(at('0.3.0', ['v0.2.4', 'v0.2.5'], 'behind'), /older than 0\.2\.5/);
  assert.throws(at('0.2.5', ['v0.2.4', 'v0.3.0'], 'ahead'), /0\.2\.5 does not come after 0\.3\.0/);
  assert.throws(at('0.2.5', ['v0.2.4', 'v0.2.5'], 'ahead'), /0\.2\.5 does not come after 0\.2\.5/);
  assert.match(job('publish'), /          node \.github\/scripts\/release\.mjs check "\$VERSION"\n(?: .*\n)*?          gh release create/);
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

test('the docs website gets the pages of a release that was published, and no other', () => {
  assert.match(job('docs'), /^    needs: publish$/m);
  const condition = job('docs').match(/^    if: \$\{\{ (.*) \}\}$/m)[1];
  const updated = (result) => new Function('needs', 'cancelled', `return ${condition}`)({ publish: { result } }, () => false);
  assert.equal(updated('success'), true);
  for (const result of ['failure', 'skipped', 'cancelled']) assert.equal(updated(result), false, result);
  assert.match(job('docs'), /^    uses: \.\/\.github\/workflows\/docs\.yml$/m);
  assert.match(read('docs.yml'), /^  workflow_call:/m);
});

// Without the releases' tags, the script would take main for the newest version
// and put it at the root of the site, without an error.
test('the docs website is built with every release, and with main as it is now', () => {
  assert.match(read('docs.yml'), /^          fetch-depth: 0 *$/m);
  assert.match(read('docs.yml'), /^          ref: \$\{\{ github\.event_name != 'pull_request' && 'main' \|\| '' \}\}$/m);
});

test('a pull request never publishes the docs website', () => {
  const publish = read('docs.yml').match(/^  publish:\n[^]*/m)[0];
  assert.match(publish, /^    if: github\.event_name != 'pull_request' && github\.ref == 'refs\/heads\/main'$/m);
});
