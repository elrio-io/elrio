// Run: node --test .github/scripts/scheduled.test.mjs
import { test } from 'node:test';
import assert from 'node:assert/strict';

import { report, tested, TITLE } from './scheduled.mjs';

/** A GitHub with these runs of one commit, each `[event, result of its proof job]`. */
const runs = (...list) => (path) => {
  const id = path.match(/runs\/(\d+)\/jobs/)?.[1];
  if (id) return { jobs: [{ name: 'changes', conclusion: 'success' }, { name: 'proof', conclusion: list[id][1] }] };
  assert.match(path, /head_sha=abc&status=success/);
  return { workflow_runs: list.map(([event], id) => ({ id, event })) };
};

test('a commit counts as tested once a full run has passed on it', () => {
  assert.equal(tested('o/r', 'abc', runs(['schedule', 'success'])), true);
  assert.equal(tested('o/r', 'abc', runs(['push', 'success'])), true);
  assert.equal(tested('o/r', 'abc', runs(['schedule', 'skipped'], ['workflow_dispatch', 'success'])), true);
});

test('no run, one that skipped everything, or a pull request run does not count', () => {
  assert.equal(tested('o/r', 'abc', runs()), false);
  assert.equal(tested('o/r', 'abc', runs(['schedule', 'skipped'])), false);
  assert.equal(tested('o/r', 'abc', runs(['pull_request', 'success'])), false);
});

/** What `report` sends, given the open issues. */
function sent(results, issues = []) {
  const calls = [];
  report('o/r', { results, commit: 'abc', url: 'https://run' }, (path, { method = 'GET', body } = {}) => {
    if (method === 'GET') return issues;
    calls.push([method, path, body]);
  });
  return calls;
}
const open = [{ number: 1, title: 'Another' }, { number: 7, title: TITLE }];

test('a failed run opens an issue that names the checks, and later ones add to it', () => {
  const [[method, path, body], ...more] = sent({ build: 'success', ui: 'failure', lint: 'cancelled', proof: 'success' });
  assert.deepEqual([method, path, body.title, more], ['POST', 'repos/o/r/issues', TITLE, []]);
  assert.match(body.body, /ui, lint.*https:\/\/run/);
  assert.deepEqual(sent({ ui: 'failure' }, open).map(([m, p]) => [m, p]), [['POST', 'repos/o/r/issues/7/comments']]);
});

test('a run that passed closes the issue, and one that skipped everything leaves it open', () => {
  assert.deepEqual(sent({ ui: 'success', proof: 'success' }, open).at(-1), ['PATCH', 'repos/o/r/issues/7', { state: 'closed' }]);
  assert.deepEqual(sent({ ui: 'skipped', proof: 'skipped' }, open), []);
  assert.deepEqual(sent({ ui: 'success', proof: 'success' }), []);
});
