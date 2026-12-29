// Run: node --test .github/scripts/proof.test.mjs
import { test } from 'node:test';
import assert from 'node:assert/strict';

import { artifactsFrom, merge, mergeProofs, parseJunit, runsFor, suitesFrom, testArgs } from './proof.mjs';

const root = '/repo';
const artifacts = artifactsFrom(
  [
    JSON.stringify({
      reason: 'compiler-artifact',
      profile: { test: true },
      target: { src_path: '/repo/crates/cli/tests/acceptance.rs' },
      executable: '/repo/target/debug/deps/acceptance-1a2b',
    }),
    JSON.stringify({
      reason: 'compiler-artifact',
      profile: { test: true },
      target: { src_path: '/repo/crates/core-types/src/lib.rs' },
      executable: '/repo/target/debug/deps/core_types-3c4d',
    }),
    JSON.stringify({ reason: 'compiler-artifact', profile: { test: false }, target: { src_path: '/x' }, executable: null }),
    'not json',
  ].join('\n'),
  root,
);

test('test binaries map to the source files that define them', () => {
  assert.deepEqual([...artifacts], [
    ['target/debug/deps/acceptance-1a2b', 'crates/cli/tests/acceptance.rs'],
    ['target/debug/deps/core_types-3c4d', 'crates/core-types/src/lib.rs'],
  ]);
});

const list = JSON.stringify({
  'rust-suites': {
    'cli::acceptance': {
      'binary-path': '/repo/target/debug/deps/acceptance-1a2b',
      testcases: {
        criterion_1_rerun_executes_nothing: { ignored: false },
        slow_one: { ignored: true },
      },
    },
    'core-types': {
      'binary-path': '/repo/target/debug/deps/core_types-3c4d',
      testcases: { 'identity::tests::golden_task_hash': { ignored: false } },
    },
    'other::unknown': { 'binary-path': '/repo/target/debug/deps/unknown-9z', testcases: { x: { ignored: false } } },
  },
});
const suites = suitesFrom(list, artifacts, root);

test("nextest's test binaries map to the source files that define them, and ignored tests are listed", () => {
  assert.deepEqual([...suites.sources], [
    ['cli::acceptance', 'crates/cli/tests/acceptance.rs'],
    ['core-types', 'crates/core-types/src/lib.rs'],
  ]);
  assert.deepEqual(suites.notRun, { 'crates/cli/tests/acceptance.rs#slow_one': 'not run' });
});

test("results are read from nextest's JUnit report and keyed by source file and test", () => {
  const xml = `<?xml version="1.0" encoding="UTF-8"?>
<testsuites name="nextest-run" tests="6" failures="1">
    <testsuite name="cli::acceptance" tests="3">
        <testcase name="criterion_1_rerun_executes_nothing" classname="cli::acceptance" time="0.1"/>
        <testcase name="criterion_2_param_change_reruns_only_downstream" classname="cli::acceptance" time="0.2">
            <failure message="thread &apos;criterion_2&apos; panicked" type="test failure">boom</failure>
            <system-out>running 1 test</system-out>
        </testcase>
        <testcase name="skipped_one" classname="cli::acceptance"><skipped/></testcase>
    </testsuite>
    <testsuite name="core-types" tests="3">
        <testcase name="identity::tests::golden_task_hash" classname="core-types" time="0.01"/>
        <testcase name="pool::aws::tests::in_a_part" classname="core-types" time="0.01"/>
        <testcase name="tests::at_the_root" classname="core-types" time="0.01">
            <system-out>a &lt;failure&gt; in the output is not one</system-out>
        </testcase>
    </testsuite>
</testsuites>`;
  assert.deepEqual(parseJunit(xml, suites.sources), {
    'crates/cli/tests/acceptance.rs#criterion_1_rerun_executes_nothing': 'passed',
    'crates/cli/tests/acceptance.rs#criterion_2_param_change_reruns_only_downstream': 'failed',
    'crates/cli/tests/acceptance.rs#skipped_one': 'not run',
    'crates/core-types/src/identity.rs#golden_task_hash': 'passed',
    'crates/core-types/src/pool/aws.rs#in_a_part': 'passed',
    'crates/core-types/src/lib.rs#at_the_root': 'passed',
  });
});

test('a failure in either run counts as failed, and a pass beats not run', () => {
  assert.deepEqual(merge({ a: 'passed', b: 'passed', c: 'not run' }, { a: 'failed', c: 'passed', d: 'passed' }), {
    a: 'failed',
    b: 'passed',
    c: 'passed',
    d: 'passed',
  });
});

test("the machines' results combine into one file, with what each ran", () => {
  const docker = { commit: 'c1', time: '2026-12-04T10:00:00.000Z', environment: { docker: true, s3: false }, results: { a: 'passed', b: 'not run' } };
  const s3 = { commit: 'c1', time: '2026-12-04T10:02:00.000Z', environment: { docker: false, s3: true }, results: { b: 'passed', c: 'failed' } };
  assert.deepEqual(mergeProofs([docker, s3]), {
    commit: 'c1',
    time: '2026-12-04T10:02:00.000Z',
    environment: { docker: true, s3: true },
    results: { a: 'passed', b: 'passed', c: 'failed' },
  });
  assert.throws(() => mergeProofs([docker, { ...s3, commit: 'c2' }]), /different commits/);
});

test('every test runs once with S3, and those that can use either store run again with a folder', () => {
  // Without ELRIO_TEST_S3 a test that needs S3 returns early and counts as
  // passed, so no list says which ones do.
  const [all, folder, ...more] = runsFor({ s3: true });
  assert.deepEqual(all.env, { ELRIO_TEST_DOCKER: '1', ELRIO_TEST_S3: '1' });
  assert.deepEqual(all.tests, undefined);
  assert.deepEqual(folder.env, { ELRIO_TEST_DOCKER: '1' });
  assert.deepEqual(folder.tests, ['acceptance', 'distributed']);
  assert.deepEqual(more, []);
  const [one, ...none] = runsFor({ s3: false });
  assert.deepEqual([one.env, one.tests, none], [{ ELRIO_TEST_DOCKER: '1' }, undefined, []]);
});

test('only a quick run leaves the slow tests out', () => {
  // The profile's default-filter leaves them out unless nextest is told not to.
  for (const run of runsFor({ s3: true })) {
    for (const prebuilt of [true, false]) {
      assert.ok(testArgs(run, { quick: false, prebuilt }).includes('--ignore-default-filter'));
      assert.ok(!testArgs(run, { quick: true, prebuilt }).includes('--ignore-default-filter'));
    }
  }
});
