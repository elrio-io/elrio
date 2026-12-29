// Before a release is built (.github/workflows/release.yml).
//
//   STEP=patch node .github/scripts/release.mjs
//
// prints `version=…`, the number after the highest release so far, and
// `tested=true` if every check has passed on this commit. It fails if this
// commit is already released. STEP is the part of the number to raise: patch
// (0.2.4 to 0.2.5), minor (0.3.0) or major (1.0.0).
import { fileURLToPath } from 'node:url';

import { github, tested } from './scheduled.mjs';

const STEPS = ['major', 'minor', 'patch'];

/** The number of the release of `commit`, and whether every check has passed on it. */
export function start(repo, { commit, ref, step }, api = github) {
  const part = STEPS.indexOf(step);
  if (part < 0) throw new Error(`the step is patch, minor or major, not "${step}"`);
  const releases = api(`repos/${repo}/releases?per_page=100`);
  // A branch is built to try this workflow, and never published.
  const same = ref === 'refs/heads/main' && releases.find((release) => release.target_commitish === commit);
  if (same) throw new Error(`this commit is already released as ${same.tag_name.slice(1)}, and nothing has been merged since`);
  const [highest] = releases
    .filter((release) => /^v\d+\.\d+\.\d+$/.test(release.tag_name))
    .map((release) => release.tag_name.slice(1).split('.').map(Number))
    .sort((a, b) => b[0] - a[0] || b[1] - a[1] || b[2] - a[2]);
  if (!highest) throw new Error('GitHub lists no release to count from');
  const version = highest.map((n, i) => (i < part ? n : i === part ? n + 1 : 0)).join('.');
  return { version, tested: tested(repo, commit, api) };
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const { GITHUB_REPOSITORY: repo, GITHUB_SHA: commit, GITHUB_REF: ref, STEP: step } = process.env;
  try {
    for (const [name, value] of Object.entries(start(repo, { commit, ref, step }))) console.log(`${name}=${value}`);
  } catch (error) {
    console.error(`::error::${error.message}`);
    process.exit(1);
  }
}
