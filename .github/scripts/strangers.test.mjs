// What a stranger's pull request could reach once the repository is public,
// and the pages GitHub shows them. Run: node --test .github/scripts/strangers.test.mjs
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
const folder = path.join(root, '.github/workflows');
/** Each workflow without its comments. */
const workflows = fs
  .readdirSync(folder)
  .map((name) => [name, fs.readFileSync(path.join(folder, name), 'utf8').replace(/(^|\s)#.*$/gm, '$1')]);

test('every workflow can only read the code, unless one of its jobs says otherwise', () => {
  for (const [name, text] of workflows) {
    assert.match(text, /^permissions:\n  contents: read\n(?! )/m, `${name} has no "permissions: contents: read" of its own`);
  }
});

// Written one way only, so that the checks below cannot miss another way.
test('triggers and permissions are written one to a line', () => {
  for (const [name, text] of workflows) {
    assert.match(text, /^on: *\n  [a-z]/m, `${name}: triggers`);
    assert.doesNotMatch(text, /permissions["']?:[ \t]*\S/, `${name}: permissions`);
    assert.doesNotMatch(text, /["']on["']:|["']permissions["']/, `${name}: quoted`);
  }
});

test('only these jobs may write, and to nothing else', () => {
  const writes = workflows.flatMap(([name, text]) =>
    [...text.matchAll(/^ +([a-z-]+): *["']?write\b|(write-all)/gm)].map((m) => `${name}: ${m[1] ?? m[2]}`),
  );
  // The release runs ci.yml, so it has to pass on what that asks for.
  assert.deepEqual(writes.sort(), [
    'ci.yml: issues',
    'ci.yml: pull-requests',
    'release.yml: contents',
    'release.yml: issues',
    'release.yml: pull-requests',
  ]);
});

test("a stranger's code never runs with this repository's rights or secrets", () => {
  for (const [name, text] of workflows) {
    assert.doesNotMatch(text, /pull_request_target|workflow_run|issue_comment|self-hosted/, name);
    assert.doesNotMatch(text, /\bsecrets\b/, `${name} uses a secret`);
  }
});

test("a pull request starts nothing until someone here adds a label", () => {
  for (const [name, text] of workflows) {
    const triggers = text.match(/^on: *\n((?: .*\n|\n)*)/m)[1];
    if (/\bpull_request\b/.test(triggers)) assert.match(text, /^  pull_request:\n    types: \[labeled\]\n/m, name);
  }
});

test('GitHub finds how to contribute and how to report a security problem', () => {
  for (const page of ['SECURITY.md', 'CONTRIBUTING.md']) assert.ok(fs.existsSync(path.join(root, page)), page);
});

// An installer or an upgrade that looks anywhere else finds no release, or
// someone else's program.
test("every address of elrio's repository is the public one", () => {
  const found = spawnSync(
    'git',
    ['grep', '-nIoiE', '(github(usercontent)?\\.com/(repos/)?|\\brepos/|\\brepo=)[a-z0-9_.-]+/elrio\\b'],
    { cwd: root, encoding: 'utf8' },
  ).stdout.split('\n').filter(Boolean);
  for (const file of ['install.sh', 'README.md', 'crates/cli/src/cloud.rs', 'deploy/aws/README.md']) {
    assert.ok(found.some((line) => line.startsWith(`${file}:`)), `${file} gives no address`);
  }
  assert.match(fs.readFileSync(path.join(root, 'install.sh'), 'utf8'), /^repo=elrio-io\/elrio$/m);
  assert.match(fs.readFileSync(path.join(root, 'crates/cli/src/cloud.rs'), 'utf8'), /^const RELEASES_API: &str = "https:\/\/api\.github\.com\/repos\/elrio-io\/elrio";$/m);
  assert.deepEqual(found.filter((line) => !/[/=]elrio-io\/elrio$/.test(line)), []);
});

test('no file links to a Claude project or session', () => {
  const found = spawnSync('git', ['grep', '-nIiE', 'claude\\.[a]i/|claude-[p]rojects-attribution'], { cwd: root, encoding: 'utf8' }).stdout;
  assert.equal(found, '');
});

// CloudFormation names the rule of an allowed address after it, without its
// dots: AddressHttps2030113732 is for 203.0.113.7/32.
test('no file gives a real internet address that may reach an install', () => {
  const found = spawnSync('git', ['grep', '-nIoE', 'AddressHttps?[0-9]+'], { cwd: root, encoding: 'utf8' }).stdout;
  // Only the addresses set aside for examples may appear.
  const real = found.split('\n').filter((line) => line && !/AddressHttps?(19202|19851100|2030113)[0-9]+$/.test(line));
  assert.deepEqual(real, []);
});

test("no file names a real AWS account in a bucket or a role", () => {
  // AWS's own example account is the only one that may appear.
  const found = spawnSync('git', ['grep', '-nIE', '(arn:aws[a-z-]*:[a-z0-9-]*:[a-z0-9-]*:|s3://[a-z0-9.-]*-)[0-9]{12}([^0-9]|$)'], { cwd: root, encoding: 'utf8' })
    .stdout.split('\n')
    .filter((line) => line && !line.includes('123456789012'));
  assert.deepEqual(found, []);
});
