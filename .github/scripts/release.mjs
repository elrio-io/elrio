// The number of a release, and whether it may go out (.github/workflows/release.yml).
//
//   STEP=patch node .github/scripts/release.mjs start
//       before anything is built: prints `version=…`, the number after the
//       highest so far, and `tested=true` if every check has passed on this
//       commit. STEP is the part of the number to raise: patch (0.2.4 to
//       0.2.5), minor (0.3.0) or major (1.0.0)
//   node .github/scripts/release.mjs check <version>
//       just before it is published
//
// Both fail unless this commit comes after the last release's.
import { fileURLToPath } from 'node:url';

import { github, tested } from './scheduled.mjs';

const STEPS = ['major', 'minor', 'patch'];
const compare = (a, b) => a[0] - b[0] || a[1] - b[1] || a[2] - b[2];

/**
 * The highest number so far, as `[major, minor, patch]`. Counted from the
 * tags, because deleting a release keeps its tag, and GitHub would give a new
 * release with that number the old commit.
 */
function highest(repo, api) {
  const last = api(`repos/${repo}/git/matching-refs/tags/v`)
    .map(({ ref }) => ref.match(/^refs\/tags\/v(\d+)\.(\d+)\.(\d+)$/)?.slice(1).map(Number))
    .filter(Boolean)
    .sort(compare)
    .at(-1);
  if (!last) throw new Error('GitHub lists no release to count from');
  return last;
}

/** Throws unless `commit` comes after the release `last`. An old run started
 * again keeps its old commit, which would become the version people install. */
function mustFollow(repo, commit, last, api) {
  const { status } = api(`repos/${repo}/compare/v${last}...${commit}`);
  if (status === 'identical') throw new Error(`nothing has been merged since ${last}, which is this commit`);
  if (status === 'behind') throw new Error(`this commit is older than ${last}: start a new run, not an old one again`);
  if (status !== 'ahead') throw new Error(`this commit does not come after ${last}`);
}

/** The number of the release of `commit`, and whether every check has passed on it. */
export function start(repo, { commit, ref, step }, api = github) {
  const part = STEPS.indexOf(step);
  if (part < 0) throw new Error(`the step is patch, minor or major, not "${step}"`);
  const last = highest(repo, api);
  // A branch is built to try this workflow, and never published.
  if (ref === 'refs/heads/main') mustFollow(repo, commit, last.join('.'), api);
  const version = last.map((n, i) => (i < part ? n : i === part ? n + 1 : 0)).join('.');
  return { version, tested: tested(repo, commit, api) };
}

/** Throws if another release went out since `start` that this one would undo. */
export function check(repo, { commit, version }, api = github) {
  const last = highest(repo, api);
  if (compare(version.split('.').map(Number), last) <= 0) {
    throw new Error(`${version} does not come after ${last.join('.')}: start a new run, not an old one again`);
  }
  mustFollow(repo, commit, last.join('.'), api);
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const { GITHUB_REPOSITORY: repo, GITHUB_SHA: commit, GITHUB_REF: ref, STEP: step } = process.env;
  const [, , command, version] = process.argv;
  try {
    if (command === 'start') {
      for (const [name, value] of Object.entries(start(repo, { commit, ref, step }))) console.log(`${name}=${value}`);
    } else if (command === 'check' && version) check(repo, { commit, version });
    else throw new Error('usage: release.mjs start | check <version>');
  } catch (error) {
    console.error(`::error::${error.message}`);
    process.exit(1);
  }
}
