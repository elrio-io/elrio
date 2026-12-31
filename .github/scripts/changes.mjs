// Which of CI's checks a pull request needs, from the files it changes.
//
//   node .github/scripts/changes.mjs [<base>]
//
// prints `name=true|false` lines for $GITHUB_OUTPUT. Without a base (a run
// on main, or one started by hand) every check is needed. A file that no rule
// here knows needs every check, so that a new folder is tested too much rather
// than too little.
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const ALL = ['rust', 'slow', 'ui', 'docs', 'aws'];

/** The first rule that matches a file says what it needs. */
const RULES = [
  // Changes to CI itself try everything.
  [/^\.github\/|^\.config\//, ALL],
  // The packaged-up example pipelines, and what builds and runs their
  // containers; the files of the other slow tests (.config/nextest.toml);
  // and the code that those are about.
  [/^(examples|pipelines|test-data)\/.*\.md$/, ['docs']],
  [/^examples\/(expression|variants)\/|^pipelines\/|^test-data\//, ['rust', 'slow']],
  [/^tests\/fixtures\/rnaseq\//, ['rust', 'slow', 'ui', 'docs']],
  [/^crates\/cli\/tests\/(expression|variants|rnaseq|pixi|launch|agent|serve|first_use)\.rs$|^crates\/engine\/tests\/database_restart\.rs$/, ['rust', 'slow', 'ui', 'docs']],
  [/^crates\/cli\/src\/(serve|db|local|mcp)\.rs$|^crates\/engine\/(src\/(session|migrations)\.rs$|migrations\/)/, ['rust', 'slow', 'ui', 'docs']],
  [/^crates\/engine\/src\/(pixi|builds|images)\.rs$|^crates\/executor-local\/src\/container/, ['rust', 'slow', 'ui', 'docs', 'aws']],
  [/^examples\//, ['rust']],
  // The AWS setup's tests read crates/cli/src/cloud.rs, and the program
  // carries some of the setup's files.
  [/^deploy\/.*\.md$/, ['docs']],
  [/^deploy\//, ['aws', 'rust']],
  [/^crates\/cli\/src\/cloud/, ['rust', 'ui', 'aws', 'docs']],
  // The docs cite tests, so they are checked with the code.
  [/^crates\//, ['rust', 'ui', 'docs']],
  [/^schema\/|^tests\//, ['rust', 'ui', 'docs']],
  [/^ui\/.*\.md$/, ['docs']],
  // The docs cite the interface's tests.
  [/^ui\/tests\//, ['ui', 'docs']],
  [/^ui\//, ['ui']],
  [/^docs\/|^[^/]+\.md$/, ['docs']],
];

/** `{ rust, slow, ui, docs, aws }`: which checks `files` need. */
export function checksFor(files) {
  const needed = new Set(files.flatMap((f) => RULES.find(([pattern]) => pattern.test(f))?.[1] ?? ALL));
  // Nothing changed is not something this can judge.
  return Object.fromEntries(ALL.map((c) => [c, files.length === 0 || needed.has(c)]));
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const base = process.argv[2];
  const files = base
    ? // Both names of a moved file, and names as they are, not quoted.
      execFileSync('git', ['diff', '--name-only', '--no-renames', '-z', base, 'HEAD'], { encoding: 'utf8' }).split('\0').filter(Boolean)
    : [];
  for (const [check, needed] of Object.entries(checksFor(files))) console.log(`${check}=${needed}`);
}
