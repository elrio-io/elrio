// Run: node --test .github/scripts/changes.test.mjs
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { checksFor } from './changes.mjs';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
const needed = (...files) => Object.entries(checksFor(files)).filter(([, on]) => on).map(([check]) => check);
/** The tests that .config/nextest.toml leaves out: the files each entry matches, and its name. */
const sources = ['cli', 'engine'].flatMap((c) => fs.readdirSync(path.join(root, 'crates', c, 'tests')).filter((f) => f.endsWith('.rs')).map((f) => `crates/${c}/tests/${f}`));
const filter = fs.readFileSync(path.join(root, '.config/nextest.toml'), 'utf8').match(/^default-filter = '''([\s\S]*?)'''/m)?.[1] ?? '';
const slowTests = [...filter.matchAll(/\b(binary|test)\(=(\w+)\)(?: & package\(=(\w+)\))?/g)].map(([, kind, name, crate = '\\w+']) => [
  sources.filter((f) => new RegExp(`^crates/${crate}/`).test(f) && (kind === 'binary' ? f.endsWith(`/${name}.rs`) : fs.readFileSync(path.join(root, f), 'utf8').includes(`fn ${name}()`))),
  name,
]);
const everything = ['rust', 'slow', 'ui', 'docs', 'aws'];

test('a change to the docs alone runs only the docs checks', () => {
  assert.deepEqual(needed('docs/status.md', 'README.md', 'CLAUDE.md', 'deploy/aws/README.md'), ['docs']);
});

test('a change to the engine runs the Rust, interface and docs checks', () => {
  assert.deepEqual(needed('crates/engine/src/run.rs', 'docs/status.md'), ['rust', 'ui', 'docs']);
});

test('a change to the interface alone does not run the Rust tests', () => {
  assert.deepEqual(needed('ui/src/pages/Run.tsx'), ['ui']);
});

test('the docs are checked when the interface tests they cite change', () => {
  assert.deepEqual(needed('ui/tests/file.spec.ts'), ['ui', 'docs']);
});

test('what the Rust tests read outside crates/ runs them', () => {
  for (const f of ['deploy/aws/scripts/elrio-pool', 'schema/event.schema.json', 'tests/fixtures/toy/spec.json', 'examples/variants/spec.json']) {
    assert.ok(needed(f).includes('rust'), f);
  }
  for (const f of ['schema/api.schema.json', 'tests/fixtures/toy/spec.json']) {
    assert.ok(needed(f).includes('ui'), f);
  }
});

test('the AWS setup is checked when it, or the code its tests read, changes', () => {
  assert.ok(needed('deploy/aws/lib/elrio-stack.ts').includes('aws'));
  assert.ok(needed('crates/cli/src/cloud.rs').includes('aws'));
});

test('the slow tests run when they, or what they cover, change', () => {
  for (const f of [
    'examples/expression/pixi.lock',
    'examples/variants/spec.json',
    'tests/fixtures/rnaseq/spec.json',
    'pipelines/rnaseq/pipeline.json',
    'test-data/rnaseq/truth.tsv',
    'crates/engine/src/pixi.rs',
    'crates/engine/src/session.rs',
    'crates/executor-local/src/container.rs',
    'crates/cli/src/serve.rs',
    // What an agent is told of a launch, and what a new database holds.
    'crates/cli/src/mcp.rs',
    'crates/engine/src/migrations.rs',
    'crates/engine/migrations/0003_new.sql',
    ...slowTests.flatMap(([files]) => files),
  ]) {
    assert.ok(needed(f).includes('slow'), f);
  }
});

test('the tests left out of a pull request exist, and are none of those that protect results', () => {
  // A name that matches nothing would leave its test in, without a word.
  assert.ok(slowTests.length > 5);
  for (const [files, name] of slowTests) {
    // One that matches two files would leave out more than it means to.
    assert.equal(files.length, 1, `${name} matches ${files.join(' and ') || 'nothing'}`);
    assert.doesNotMatch(`${files[0]} ${name}`, /acceptance|distributed|machine_faults|failures|reuse|criterion|sigkill/);
  }
});

test('CI itself, the dependencies, an unknown file and no files at all run everything', () => {
  for (const files of [['.github/workflows/ci.yml'], ['Cargo.lock'], ['rust-toolchain.toml'], ['pnpm-lock.yaml'], ['new-folder/x.rs'], []]) {
    assert.deepEqual(needed(...files), everything, files.join());
  }
  // One such file among others is enough.
  assert.deepEqual(needed('docs/status.md', 'Cargo.lock'), everything);
});

test('the files that the rules name still exist', () => {
  for (const f of ['crates/engine/src/pixi.rs', 'crates/engine/src/builds.rs', 'crates/engine/src/images.rs', 'crates/engine/src/session.rs', 'crates/cli/src/serve.rs', 'crates/cli/src/db.rs', 'crates/cli/src/local.rs', 'crates/cli/src/mcp.rs', 'crates/engine/src/migrations.rs', 'crates/engine/migrations', 'tests/fixtures/rnaseq', 'examples/variants', 'crates/executor-local/src/container.rs', 'crates/cli/src/cloud.rs', 'crates/cli/tests/expression.rs', 'examples/expression', 'crates/cli/tests/rnaseq.rs', 'pipelines/rnaseq', 'test-data/rnaseq']) {
    assert.ok(fs.existsSync(path.join(root, f)), f);
  }
});

test('a moved file counts at its old place too', () => {
  const repo = fs.mkdtempSync(path.join(os.tmpdir(), 'changes-'));
  try {
    const git = (...args) => execFileSync('git', ['-c', 'user.name=t', '-c', 'user.email=t@example.com', '-c', 'commit.gpgsign=false', ...args], { cwd: repo });
    git('init', '-q');
    fs.mkdirSync(path.join(repo, 'crates'));
    fs.mkdirSync(path.join(repo, 'docs'));
    fs.writeFileSync(path.join(repo, 'crates/a.txt'), 'the same text\n');
    git('add', '.');
    git('commit', '-qm', 'one');
    git('mv', 'crates/a.txt', 'docs/a.txt');
    git('commit', '-qm', 'two');
    const out = execFileSync('node', [path.join(root, '.github/scripts/changes.mjs'), 'HEAD^1'], { cwd: repo, encoding: 'utf8' });
    assert.match(out, /^rust=true$/m);
  } finally {
    fs.rmSync(repo, { recursive: true, force: true });
  }
});

test('the script compares two commits', () => {
  const out = execFileSync('node', [path.join(root, '.github/scripts/changes.mjs'), 'HEAD'], { cwd: root, encoding: 'utf8' });
  assert.equal(out, 'rust=true\nslow=true\nui=true\ndocs=true\naws=true\n');
});
