// Run: node --test .github/scripts/dependabot.test.mjs
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
const config = fs.readFileSync(path.join(root, '.github/dependabot.yml'), 'utf8').replace(/^\s*(#.*)?\n/gm, '');

const IGNORE_MAJOR = `    ignore:
      - dependency-name: "*"
        update-types: ["version-update:semver-major"]
`;

/** An entry as it should be, whole: one more or one missing setting can turn updates or our rules off without a word. */
const entry = (ecosystem, folders, group, { routine = true, ignore = '' } = {}) => `  - package-ecosystem: ${ecosystem}
    directories: [${folders.join(', ')}]
    schedule:
      interval: monthly
${routine ? '    cooldown:\n      default-days: 7\n' : '    open-pull-requests-limit: 0\n'}    labels: [no label]
    assignees: [speizerj]
${ignore}    groups:
      ${group}-security:
        applies-to: security-updates
        patterns: ["*"]
${routine ? `      ${group}:\n        applies-to: version-updates\n        patterns: ["*"]\n` : ''}`;

const tracked = execFileSync('git', ['ls-files'], { cwd: root, encoding: 'utf8' }).split('\n');
const foldersWith = (name) => tracked.filter((f) => path.basename(f) === name).map((f) => path.posix.join('/', path.dirname(f)));

test('Dependabot has exactly the settings we chose, for every lockfile, web package and workflow', () => {
  const projects = foldersWith('pnpm-lock.yaml');
  const members = foldersWith('package.json').filter((f) => !projects.includes(f));
  assert.equal(
    config,
    'version: 2\nupdates:\n' +
      entry('cargo', foldersWith('Cargo.lock'), 'rust', { ignore: IGNORE_MAJOR }) +
      entry('npm', projects.toSorted(), 'javascript', { ignore: IGNORE_MAJOR }) +
      entry('npm', members.toSorted(), 'web', { routine: false }) +
      entry('github-actions', ['/'], 'actions'),
  );
});
