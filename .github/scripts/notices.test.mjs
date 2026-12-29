// Run: node --test .github/scripts/notices.test.mjs
import { test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { crates, text, webPackages } from './notices.mjs';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
const part = (name, notices, licence = 'MIT') => ({ name, version: '1.0', licence, notices });

test('a notice is given once, under everything it covers', () => {
  const file = text([part('b', ['Copyright B']), part('a', ['Shared']), part('c', ['Shared'])]);
  assert.match(file, /a 1\.0 \(MIT\)\nb 1\.0 \(MIT\)\nc 1\.0 \(MIT\)/);
  assert.match(file, /a 1\.0, c 1\.0\n=+\n\nShared\n/);
  assert.match(file, /\nb 1\.0\n=+\n\nCopyright B\n/);
  assert.equal(file.split('Shared').length, 2);
});

test('a dependency that says nothing about its licence stops the release', () => {
  assert.throws(() => text([part('fine', []), part('silent', [], null)]), /silent/);
});

test('crates that only tests or a build use are left out', () => {
  const p = (name, source = 'registry') => ({ id: name, name, version: '1.0', source, license: 'MIT', manifest_path: `/r/${name}/Cargo.toml` });
  const dep = (pkg, kind) => ({ pkg, dep_kinds: [{ kind }] });
  const metadata = {
    packages: [p('cli', null), p('engine', null), p('used'), p('deep'), p('tested'), p('built')],
    resolve: {
      nodes: [
        { id: 'cli', deps: [dep('engine', null), dep('tested', 'dev'), dep('built', 'build')] },
        { id: 'engine', deps: [dep('used', null)] },
        { id: 'used', deps: [dep('deep', null)] },
        ...['deep', 'tested', 'built'].map((id) => ({ id, deps: [] })),
      ],
    },
  };
  assert.deepEqual(crates(metadata).map((c) => c.name), ['used', 'deep']);
});

test('the web packages include those that a package uses in turn', () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'notices-'));
  const write = (at, json) => {
    fs.mkdirSync(path.join(dir, at), { recursive: true });
    fs.writeFileSync(path.join(dir, at, 'package.json'), JSON.stringify(json));
  };
  write('.', { dependencies: { page: '1' }, devDependencies: { tool: '1' } });
  write('node_modules/page', { name: 'page', version: '1.0', license: 'MIT', dependencies: { inner: '1' } });
  write('node_modules/inner', { name: 'inner', version: '2.0', license: 'ISC' });
  write('node_modules/tool', { name: 'tool', version: '3.0', license: 'MIT', dependencies: { hidden: '1' } });
  write('node_modules/tool/node_modules/helper', { name: 'helper', version: '4.0', license: 'MIT' });
  assert.deepEqual(webPackages(dir).map((p) => `${p.name} ${p.version} ${p.licence}`), ['page 1.0 MIT', 'inner 2.0 ISC']);
  // A tool that leaves code in the pages is named, without what it uses itself.
  assert.deepEqual(webPackages(dir, ['tool', 'tool/helper']).slice(2).map((p) => p.name), ['tool', 'helper']);
  fs.rmSync(dir, { recursive: true });
});

test('CI makes the real file and checks it', () => {
  const ci = fs.readFileSync(path.join(root, '.github/workflows/ci.yml'), 'utf8');
  assert.match(ci, /node --test \.github\/scripts\/notices\.check\.mjs/);
});

test('a release carries the notices, with a checksum', () => {
  const release = fs.readFileSync(path.join(root, '.github/workflows/release.yml'), 'utf8');
  assert.match(release, /node \.github\/scripts\/notices\.mjs release\/THIRD-PARTY-NOTICES\.txt/);
  assert.match(release, /sha256sum elrio\* install\.sh THIRD-PARTY-NOTICES\.txt > SHA256SUMS/);
});
