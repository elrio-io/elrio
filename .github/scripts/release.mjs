// Before a release is built (.github/workflows/release.yml).
//
//   node .github/scripts/release.mjs    prints `version=0.2.N`, where N is the
//                                       number of commits, and `tested=true` if
//                                       every check has passed on this commit;
//                                       fails if it is already released
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

import { github, tested } from './scheduled.mjs';

/** The number of the release of `commit`, and whether it still needs testing. */
export function start(repo, { commit, count, ref }, api = github) {
  const version = `0.2.${count}`;
  const releases = api(`repos/${repo}/releases?per_page=100`);
  // A branch is never published, so its number may be taken.
  if (ref === 'refs/heads/main' && releases.some((release) => release.tag_name === `v${version}`)) {
    throw new Error(`elrio ${version} is already released, and nothing has been merged since`);
  }
  return { version, tested: tested(repo, commit, api) };
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const { GITHUB_REPOSITORY: repo, GITHUB_SHA: commit, GITHUB_REF: ref } = process.env;
  const count = Number(execFileSync('git', ['rev-list', '--count', 'HEAD'], { encoding: 'utf8' }));
  try {
    for (const [name, value] of Object.entries(start(repo, { commit, count, ref }))) console.log(`${name}=${value}`);
  } catch (error) {
    console.error(`::error::${error.message}`);
    process.exit(1);
  }
}
