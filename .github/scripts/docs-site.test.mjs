import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { brokenLinks, pagesOf, sitePage, versionsOf } from './docs-site.mjs';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
const pages = pagesOf('[Home](README.md)\n- [Run](run.md)\n- [AWS](../deploy/aws/README.md)\n');

test('a page beside its files gets a name of its own on the site', () => {
  assert.deepEqual([...pages], [['docs/README.md', 'README.md'], ['docs/run.md', 'run.md'], ['deploy/aws/README.md', 'aws.md']]);
  assert.throws(() => pagesOf('[A](../x/aws/README.md) [B](../y/aws/README.md)'), /two pages/);
});

test('links lead to the page on the site, or to the file on GitHub', () => {
  const images = new Set();
  const page = (file, text) => sitePage(file, text, pages, 'v0.4.0', images);
  assert.equal(page('docs/run.md', 'See [AWS](../deploy/aws/README.md#costs).'), 'See [AWS](aws.md#costs).');
  assert.equal(page('deploy/aws/README.md', '[Run](../../docs/run.md)'), '[Run](run.md)');
  assert.equal(page('docs/run.md', '[Security](../SECURITY.md)'), '[Security](https://github.com/elrio-io/elrio/blob/v0.4.0/SECURITY.md)');
  assert.equal(page('docs/run.md', '[here](#top) [there](https://example.com/a.md)'), '[here](#top) [there](https://example.com/a.md)');
  assert.equal(page('docs/run.md', '<img width="7" src="images/a.png">'), '<img width="7" src="images/a.png">');
  assert.deepEqual([...images], ['docs/images/a.png']);
  assert.equal(page('docs/run.md', 'Open http://127.0.0.1:8080.'), 'Open <http://127.0.0.1:8080>.');
});

test('code is left as it is', () => {
  const code = 'Write `[a](run.md)`.\n```sh\ncurl http://a.example [x](run.md)\n```';
  assert.equal(sitePage('docs/README.md', code, pages, 'main', new Set()), code);
});

test('the newest release is at the root, and the others say what they are', () => {
  const versions = versionsOf(['v0.4.0', 'v0.10.0', 'v0.9.1']);
  assert.deepEqual(versions.map((v) => v.path), ['/', '/v0.9.1/', '/v0.4.0/', '/main/']);
  assert.equal(versions[0].ref, 'v0.10.0');
  assert.deepEqual(versions.map((v) => Boolean(v.note)), [false, true, true, true]);
  assert.deepEqual(versions.filter((v) => v.newest).map((v) => v.ref), ['v0.10.0']);
});

test('until a release has these docs, main is at the root and says so', () => {
  const [only, ...others] = versionsOf([]);
  assert.deepEqual(others, []);
  assert.equal(only.path, '/');
  assert.match(only.note, /next release/);
});

test('a link to a page or a heading that is not there is found', () => {
  const out = fs.mkdtempSync(path.join(os.tmpdir(), 'docs-site-test-'));
  const write = (name, main) => fs.writeFileSync(path.join(out, name), `<a href="nope.html"></a><main>${main}</main>`);
  write('a.html', '<h2 id="one">1</h2><a href="b.html#two">b</a> <a href="#one">1</a>');
  write('b.html', '<h2 id="two">2</h2><a href="a.html#gone">a</a> <img src="images/x.png"> <a href="https://example.com">e</a>');
  assert.deepEqual(brokenLinks(out), ['b.html: a.html#gone', 'b.html: images/x.png']);
  fs.rmSync(out, { recursive: true });
});

test('every page in the real menu exists', () => {
  const real = pagesOf(fs.readFileSync(path.join(root, 'docs/SUMMARY.md'), 'utf8'));
  assert.ok(real.size >= 20);
  for (const file of real.keys()) assert.ok(fs.existsSync(path.join(root, file)), file);
});
