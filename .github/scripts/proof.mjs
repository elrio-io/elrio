// Runs the Rust tests for CI with cargo-nextest, and records each one's result.
//
//   node .github/scripts/proof.mjs collect [docker|s3] [--partition <k>/<n>] [--out <file>] [--quick] [--prebuilt]
//                                    run the Rust tests and write their results to target/proof.json;
//                                    CI runs the S3 tests in one job and the Docker ones split over
//                                    several (--partition); --quick leaves out the tests that
//                                    .config/nextest.toml calls slow
//   node .github/scripts/proof.mjs build <folder>
//                                    build every Rust test once and pack the programs into <folder>
//   node .github/scripts/proof.mjs unpack <folder>
//                                    put them in target/, for collect --prebuilt, on another
//                                    machine with the repository at the same path
//   node .github/scripts/proof.mjs merge <file>...
//                                    combine those halves into target/proof.json
import { execFileSync, spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(here, '../..');
/** Every test's result. Not committed. */
const proofFile = path.join(repoRoot, 'target/proof.json');

/** `executable → source file` (repository-relative) from `cargo test --no-run --message-format=json`. */
export function artifactsFrom(jsonLines, root) {
  const out = new Map();
  for (const line of jsonLines.split('\n')) {
    let msg;
    try {
      msg = JSON.parse(line);
    } catch {
      continue;
    }
    if (msg.reason !== 'compiler-artifact' || !msg.profile?.test || !msg.executable) continue;
    out.set(path.relative(root, msg.executable), path.relative(root, msg.target.src_path));
  }
  return out;
}

/**
 * The key for a test: `file.rs#test_fn`. Unit tests
 * (`module::tests::name`) are keyed to `src/module.rs`, and those of a module
 * within one (`module::part::tests::name`) to `src/module/part.rs`.
 */
function keyFor(source, fullName) {
  const parts = fullName.split('::');
  const name = parts.pop();
  const modules = parts.filter((p) => !p.endsWith('tests'));
  const file =
    modules.length && /\/src\/(lib|main)\.rs$/.test(source)
      ? `${path.posix.dirname(source)}/${modules.join('/')}.rs`
      : source;
  return `${file}#${name}`;
}

/**
 * From `cargo nextest list --message-format json`: each test binary's
 * source file (`sources`, by nextest's binary id), and the tests it
 * ignores, which the JUnit report leaves out (`notRun`).
 */
export function suitesFrom(listJson, artifacts, root) {
  const sources = new Map();
  const notRun = {};
  for (const [id, suite] of Object.entries(JSON.parse(listJson)['rust-suites'] ?? {})) {
    const source = artifacts.get(path.relative(root, suite['binary-path']));
    if (!source) continue;
    sources.set(id, source);
    for (const [name, test] of Object.entries(suite.testcases ?? {})) {
      if (test.ignored) notRun[keyFor(source, name)] = 'not run';
    }
  }
  return { sources, notRun };
}

const unescapeXml = (s) =>
  s.replace(/&(lt|gt|quot|apos|amp);/g, (_, e) => ({ lt: '<', gt: '>', quot: '"', apos: "'", amp: '&' })[e]);

/** `{ "file.rs#test_fn": "passed" | "failed" | "not run" }` from nextest's JUnit report. */
export function parseJunit(xml, sources) {
  const results = {};
  for (const m of xml.matchAll(/<testcase\s([^>]*?)(?:\/>|>([\s\S]*?)<\/testcase>)/g)) {
    const attrs = Object.fromEntries([...m[1].matchAll(/([\w-]+)="([^"]*)"/g)].map((a) => [a[1], unescapeXml(a[2])]));
    const source = sources.get(attrs.classname);
    if (!source || !attrs.name) continue;
    const body = m[2] ?? '';
    const result = /<(failure|error)[\s>/]/.test(body) ? 'failed' : /<skipped[\s>/]/.test(body) ? 'not run' : 'passed';
    results[keyFor(source, attrs.name)] = result;
  }
  return results;
}

/** Results of two runs combined: a failure in either wins, then a pass. */
export function merge(a, b) {
  const out = { ...a };
  for (const [key, result] of Object.entries(b)) {
    const prev = out[key];
    if (prev === 'failed' || result === 'failed') out[key] = 'failed';
    else if (prev === 'passed' || result === 'passed') out[key] = 'passed';
    else out[key] = result;
  }
  return out;
}

/** The proof files of CI's two jobs, combined into one. */
export function mergeProofs(proofs) {
  const commits = new Set(proofs.map((p) => p.commit));
  if (commits.size !== 1) throw new Error(`results from different commits: ${[...commits].join(', ')}`);
  return {
    commit: proofs[0].commit,
    time: proofs.map((p) => p.time).sort().at(-1),
    environment: {
      docker: proofs.some((p) => p.environment?.docker),
      s3: proofs.some((p) => p.environment?.s3),
    },
    results: proofs.reduce((acc, p) => merge(acc, p.results), {}),
  };
}

/** Runs cargo with stdout and stderr interleaved: cargo prints which test
 * binary is running on stderr, and the binary's results on stdout. */
function cargo(args, env) {
  const run = spawnSync('sh', ['-c', 'exec cargo "$@" 2>&1', 'sh', ...args], {
    cwd: repoRoot,
    env: { ...process.env, ...env },
    encoding: 'utf8',
    maxBuffer: 1 << 28,
  });
  return { output: run.stdout ?? '', status: run.status };
}

/** Prints how long `fn` took, so CI's log shows where the time goes. */
function timed(label, fn) {
  const started = Date.now();
  const result = fn();
  console.log(`${label}: ${((Date.now() - started) / 1000).toFixed(0)} s`);
  return result;
}

/** Runs cargo-nextest and returns what it prints. Not through cargo, so
 * that a machine given built tests needs no Rust toolchain. */
function nextest(args, env = {}) {
  const run = spawnSync('cargo-nextest', ['nextest', ...args], {
    cwd: repoRoot,
    env: { ...process.env, ...env },
    encoding: 'utf8',
    maxBuffer: 1 << 28,
  });
  if (run.error?.code === 'ENOENT') {
    throw new Error('cargo-nextest is not installed: see https://nexte.st/docs/installation/pre-built-binaries/');
  }
  if (run.status !== 0) throw new Error(`cargo nextest ${args[0]} failed:\n${run.stderr}`);
  return run.stdout;
}

/** Builds the tests `args` choose: `executable → source file`. */
function build(args, env = {}) {
  const { output, status } = cargo(['test', ...args, '--no-run', '--message-format=json'], env);
  if (status !== 0) {
    const errors = output.split('\n').map((line) => {
      try {
        return JSON.parse(line).message?.rendered ?? '';
      } catch {
        return `${line}\n`;
      }
    });
    throw new Error(`the tests do not build:\n${errors.join('')}`);
  }
  return artifactsFrom(output, repoRoot);
}

const everything = ['--workspace', '--locked'];
const packed = { tests: 'tests.tar.zst', sources: 'sources.json' };
const unpacked = path.join(repoRoot, 'target/nextest');

/** Builds every test once and packs the programs into `folder`. */
function pack(folder) {
  fs.mkdirSync(folder, { recursive: true });
  const sources = timed('build every test', () => build(everything));
  fs.writeFileSync(path.join(folder, packed.sources), JSON.stringify([...sources]));
  timed('pack the tests', () => nextest(['archive', ...everything, '--archive-file', path.join(folder, packed.tests)]));
}

/** Puts packed tests in target/, where the machine that built them had them. */
function unpack(folder) {
  timed('unpack the tests', () =>
    nextest(['list', '--archive-file', path.join(folder, packed.tests), '--extract-to', repoRoot, '--extract-overwrite']),
  );
  fs.copyFileSync(path.join(folder, packed.sources), path.join(unpacked, packed.sources));
}

/** One test run with cargo-nextest: the binaries' source files, then the tests' results. */
function testRun({ packages, tests = [] }, env, { partition, quick, prebuilt }) {
  const only = tests.flatMap((t) => ['--test', t]);
  const what = `${[...packages, ...only].join(' ')} (${Object.keys(env).join(' ')})`;
  // Built tests are chosen by name: cargo's own options would build again.
  const args = prebuilt
    ? [
        '--cargo-metadata', path.join(unpacked, 'cargo-metadata.json'),
        '--binaries-metadata', path.join(unpacked, 'binaries-metadata.json'),
        ...(tests.length ? ['-E', tests.map((t) => `binary(=${t})`).join(' + ')] : []),
      ]
    : [...packages, ...only];
  if (!quick) args.push('--ignore-default-filter');
  const artifacts = prebuilt
    ? new Map(JSON.parse(fs.readFileSync(path.join(unpacked, packed.sources), 'utf8')))
    : timed(`build ${what}`, () => build([...packages, ...only], env));
  const suites = suitesFrom(nextest(['list', ...args, '--profile', 'proof', '--message-format', 'json'], env), artifacts, repoRoot);
  const junit = path.join(repoRoot, 'target/nextest/proof/junit.xml');
  fs.rmSync(junit, { force: true });
  // nextest's output goes straight to the log: each test as it ends, slow ones flagged.
  const { status } = timed(`run ${what}`, () =>
    spawnSync('cargo-nextest', ['nextest', 'run', ...args, '--profile', 'proof', ...(partition ? ['--partition', `hash:${partition}`] : [])], {
      cwd: repoRoot,
      env: { ...process.env, ...env },
      stdio: 'inherit',
    }),
  );
  if (!fs.existsSync(junit)) throw new Error(`cargo nextest run ${what} wrote no report`);
  const results = { ...suites.notRun, ...parseJunit(fs.readFileSync(junit, 'utf8'), suites.sources) };
  if (status !== 0 && !Object.values(results).includes('failed')) {
    throw new Error(`cargo nextest run ${what} failed without reporting a failed test`);
  }
  return results;
}

/**
 * The test files that need S3, by name: those that read ELRIO_TEST_S3. Found
 * rather than listed, because without it their tests return early and count
 * as passed, so a file left off a list would never be noticed.
 */
export function s3Tests(root = repoRoot) {
  const crates = path.join(root, 'crates');
  const files = fs
    .globSync('*/tests/*.rs', { cwd: crates })
    .filter((f) => fs.readFileSync(path.join(crates, f), 'utf8').includes('ELRIO_TEST_S3'));
  return [...new Set(files.map((f) => path.basename(f, '.rs')))].sort();
}

/** The two runs: the whole workspace with Docker, and the S3 tests against LocalStack. */
const halves = {
  docker: (options) => testRun({ packages: everything }, { ELRIO_TEST_DOCKER: '1' }, options),
  s3: ({ quick, prebuilt }) =>
    testRun(
      { packages: ['--locked', '-p', 'cas', '-p', 'cli', '-p', 'engine'], tests: s3Tests() },
      { ELRIO_TEST_S3: '1' },
      { quick, prebuilt },
    ),
};

/** Writes the results, and fails if any test failed. */
function write(proof, file) {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, `${JSON.stringify(proof, null, 2)}\n`);
  const failed = Object.entries(proof.results).filter(([, r]) => r === 'failed');
  console.log(`recorded ${Object.keys(proof.results).length} test results in ${path.relative(process.cwd(), file)}`);
  if (failed.length) {
    console.error(`failed:\n  ${failed.map(([k]) => k).join('\n  ')}`);
    process.exit(1);
  }
}

/**
 * `collect [docker|s3] [--partition <k>/<n>] [--out <file>] [--quick] [--prebuilt]`: one half, or
 * both (S3 only when LocalStack is set up). `--partition 2/3` runs the second
 * of three parts of the Docker half, so CI can run the parts at once.
 */
function collect(args) {
  const outAt = args.indexOf('--out');
  const out = outAt >= 0 ? path.resolve(args[outAt + 1]) : proofFile;
  const partAt = args.indexOf('--partition');
  const partition = partAt >= 0 ? args[partAt + 1] : undefined;
  if (partition !== undefined && !/^[1-9]\d*\/[1-9]\d*$/.test(partition)) {
    throw new Error(`--partition takes <k>/<n>, such as 2/3, not ${partition}`);
  }
  const which = args.find((a) => Object.hasOwn(halves, a));
  const docker = !which || which === 'docker';
  const s3 = which ? which === 's3' : Boolean(process.env.AWS_ENDPOINT_URL);
  const options = { partition, quick: args.includes('--quick'), prebuilt: args.includes('--prebuilt') };
  let results = {};
  if (docker) results = merge(results, halves.docker(options));
  if (s3) results = merge(results, halves.s3(options));
  const commit =
    process.env.GITHUB_SHA ?? execFileSync('git', ['rev-parse', 'HEAD'], { cwd: repoRoot, encoding: 'utf8' }).trim();
  write({ commit, time: new Date().toISOString(), environment: { docker, s3 }, results }, out);
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const command = process.argv[2];
  if (command === 'collect') collect(process.argv.slice(3));
  else if (command === 'build' && process.argv[3]) pack(path.resolve(process.argv[3]));
  else if (command === 'unpack' && process.argv[3]) unpack(path.resolve(process.argv[3]));
  else if (command === 'merge') {
    write(mergeProofs(process.argv.slice(3).map((f) => JSON.parse(fs.readFileSync(f, 'utf8')))), proofFile);
  }
  else {
    console.error('usage: node .github/scripts/proof.mjs collect [docker|s3] [--partition <k>/<n>] [--out <file>] [--quick] [--prebuilt] | build <folder> | unpack <folder> | merge <file>...');
    process.exit(2);
  }
}
