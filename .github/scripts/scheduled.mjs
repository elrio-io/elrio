// The runs of everything on main, after each merge and every Monday (.github/workflows/ci.yml).
//
//   node .github/scripts/scheduled.mjs tested    prints true if a full run has
//                                              already passed on this commit
//   node .github/scripts/scheduled.mjs report <job results, as JSON>
//                                              opens an issue if a check
//                                              failed, and closes it once
//                                              everything has passed
//
// Uses `gh`, and the variables GitHub sets for a job.
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

export const TITLE = 'A check failed on main';

/** The GitHub API, through `gh`. */
export const github = (path, { method = 'GET', body } = {}) => {
  const args = ['api', '-X', method, path, ...(body ? ['--input', '-'] : [])];
  // Node.js stops at 1 MiB unless told otherwise, and a comparison with the last release can be longer.
  const options = { encoding: 'utf8', maxBuffer: 1 << 28, input: body && JSON.stringify(body) };
  return JSON.parse(execFileSync('gh', args, options) || 'null');
};

/**
 * Whether a run of everything has passed on `commit`: its `proof` job must
 * have passed, because GitHub also calls a run a success when jobs were
 * skipped. A pull request's run does not count: it leaves tests out.
 */
export function tested(repo, commit, api = github) {
  const { workflow_runs: runs } = api(`repos/${repo}/actions/workflows/ci.yml/runs?head_sha=${commit}&status=success&per_page=100`);
  return runs
    .filter((run) => ['push', 'schedule', 'workflow_dispatch'].includes(run.event))
    .some((run) =>
      api(`repos/${repo}/actions/runs/${run.id}/jobs?per_page=100`).jobs.some((job) => job.name === 'proof' && job.conclusion === 'success'),
    );
}

/** Says in one issue how a run on main went; `results` are its jobs'. */
export function report(repo, { results, commit, url }, api = github) {
  const failed = Object.entries(results).filter(([, result]) => result === 'failure' || result === 'cancelled').map(([job]) => job);
  const open = api(`repos/${repo}/issues?state=open&creator=github-actions%5Bbot%5D&per_page=100`).find((issue) => issue.title === TITLE);
  if (failed.length) {
    const body = `These checks failed on commit ${commit}: ${failed.join(', ')}. [See the run](${url}).\n\nThis issue closes by itself once every check passes on main.`;
    if (open) api(`repos/${repo}/issues/${open.number}/comments`, { method: 'POST', body: { body } });
    else api(`repos/${repo}/issues`, { method: 'POST', body: { title: TITLE, body, assignees: ['speizerj'] } });
  } else if (open && results.proof === 'success') {
    api(`repos/${repo}/issues/${open.number}/comments`, { method: 'POST', body: { body: `Every check passed on commit ${commit}. [See the run](${url}).` } });
    api(`repos/${repo}/issues/${open.number}`, { method: 'PATCH', body: { state: 'closed' } });
  }
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const { GITHUB_REPOSITORY: repo, GITHUB_SHA: commit, GITHUB_SERVER_URL: server, GITHUB_RUN_ID: run } = process.env;
  if (process.argv[2] === 'tested') console.log(tested(repo, commit));
  else if (process.argv[2] === 'report') {
    const results = Object.fromEntries(Object.entries(JSON.parse(process.argv[3])).map(([job, { result }]) => [job, result]));
    report(repo, { results, commit, url: `${server}/${repo}/actions/runs/${run}` });
  } else {
    console.error('usage: scheduled.mjs tested | report <job results>');
    process.exit(2);
  }
}
