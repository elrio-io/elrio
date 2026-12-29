// When CI runs, and the one check that a merge waits for.
// Run: node --test .github/scripts/ci.test.mjs
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const file = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../workflows/ci.yml');
/** The workflow without its comments. */
const ci = fs.readFileSync(file, 'utf8').replace(/(^|\s)#.*$/gm, '$1');
/** Each job's name and text. */
const jobs = new Map(
  [...ci.split(/^jobs:\n/m)[1].matchAll(/^  ([a-z0-9-]+):\n((?:    .*\n|\s*\n)*)/gm)].map((m) => [m[1], m[2]]),
);
const gate = jobs.get('checks');

test('CI runs on every push to a pull request and after every merge', () => {
  const triggers = ci.match(/^on: *\n((?: .*\n|\n)*)/m)[1];
  // Nothing under pull_request: opening one and each push to it start a run.
  assert.match(triggers, /^  pull_request:\s*\n  push:\n    branches: \[main\]\n/m);
});

test('the check that a merge waits for looks at every other one, even after a failure', () => {
  assert.match(gate, /^    if: \$\{\{ always\(\) \}\}$/m);
  const needs = gate.match(/^    needs: \[(.*)\]$/m)[1].split(', ');
  assert.deepEqual(needs.sort(), [...jobs.keys()].filter((name) => !['checks', 'report'].includes(name)).sort());
});

test('it fails unless each check passed or was not needed', () => {
  const filter = gate.match(/jq -e '(.*)'/)[1];
  const passes = (results) => {
    const input = JSON.stringify(Object.fromEntries(Object.entries(results).map(([job, result]) => [job, { result }])));
    return spawnSync('jq', ['-e', filter], { input }).status === 0;
  };
  assert.equal(passes({ changes: 'success', build: 'success', ui: 'success' }), true);
  assert.equal(passes({ changes: 'success', build: 'success', ui: 'skipped' }), true);
  assert.equal(passes({ changes: 'success', build: 'failure', ui: 'skipped' }), false);
  assert.equal(passes({ changes: 'success', build: 'cancelled', ui: 'skipped' }), false);
  // Every check is skipped when the job that chooses them fails.
  for (const result of ['failure', 'cancelled', 'skipped']) assert.equal(passes({ changes: result, build: 'skipped' }), false, result);
  // Every change needs at least one check, so none at all is a fault.
  assert.equal(passes({ changes: 'success', build: 'skipped', ui: 'skipped' }), false);
});

test('only a pull request leaves tests out', () => {
  // Without a base to compare with, changes.mjs asks for every check.
  assert.match(jobs.get('changes'), /^          BASE: \$\{\{ github\.event_name == 'pull_request' && 'HEAD\^1' \|\| '' \}\}$/m);
  assert.match(jobs.get('tests'), /^          QUICK: \$\{\{ needs\.changes\.outputs\.slow != 'true' && '--quick' \|\| '' \}\}$/m);
  assert.equal(ci.match(/--quick/g).length, 1);
});

test('the machines that share the tests run every part of them', () => {
  for (const [job, option] of [['ui', '--shard='], ['tests', '--partition ']]) {
    const parts = jobs.get(job).match(/^        part: \[(.*)\]$/m)[1].split(', ');
    assert.deepEqual(parts, parts.map((_, i) => String(i + 1)), job);
    assert.ok(jobs.get(job).includes(`${option}\${{ matrix.part }}/${parts.length}`), job);
  }
});
