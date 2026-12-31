// Builds the docs website from the Markdown files in this repository
// (docs/site/README.md).
//
//   node .github/scripts/docs-site.mjs <folder>     every version, for elrio.io
//   node .github/scripts/docs-site.mjs <folder> --here   only the files as they are
//
// docs/SUMMARY.md lists the pages. The newest release is at the root of the
// site, older ones at /v0.4.0/, and main at /main/. Each version is built from
// its own files, with the look of today's site.
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
const REPOSITORY = 'https://github.com/elrio-io/elrio';

// mdBook turns the Markdown into pages, with the search and the menu. At least
// 7 days old when pinned, as for packages (CLAUDE.md).
const MDBOOK = '0.5.4';
const MDBOOK_SHA256 = '3f28de05dafca9d0f2eab99c662116b0e37b89b1d96a08f8f430b9eeae958cd7';

/** Calls `change` on each stretch of prose, leaving code as it is. */
export function outsideCode(markdown, change) {
  let fence = null;
  return markdown
    .split('\n')
    .map((line) => {
      const start = line.trimStart();
      if (fence) {
        if (start.startsWith(fence)) fence = null;
        return line;
      }
      fence = ['```', '~~~'].find((f) => start.startsWith(f)) ?? null;
      if (fence) return line;
      // Odd pieces are `code spans`.
      return line.split(/(`+[^`]*`+)/).map((piece, i) => (i % 2 ? piece : change(piece))).join('');
    })
    .join('\n');
}

/** The pages in docs/SUMMARY.md: file in the repository → file on the site. */
export function pagesOf(summary) {
  const pages = new Map();
  for (const [, target] of summary.matchAll(/\]\(([^)#]+\.md)\)/g)) {
    const file = path.posix.normalize(path.posix.join('docs', target));
    if (file.startsWith('../')) throw new Error(`docs/SUMMARY.md: ${target} is outside the repository`);
    // A page kept beside its files is named after their folder.
    const page = file.startsWith('docs/') ? file.slice(5) : `${path.posix.basename(path.posix.dirname(file))}.md`;
    if ([...pages.values()].includes(page)) throw new Error(`docs/SUMMARY.md: two pages would be ${page}`);
    pages.set(file, page);
  }
  return pages;
}

/** Where a link in `file` leads on the site. `images` collects its pictures. */
export function siteLink(file, target, pages, ref, images = new Set()) {
  if (/^([a-z]+:|#|\/\/)/i.test(target)) return target;
  const [to, anchor] = target.split('#');
  const found = path.posix.normalize(path.posix.join(path.posix.dirname(file), to));
  const hash = anchor ? `#${anchor}` : '';
  if (pages.has(found)) return pages.get(found) + hash; // Every page is in one folder.
  if (/\.(png|svg|jpg|gif)$/.test(found)) {
    images.add(found);
    return `images/${path.posix.basename(found)}`;
  }
  return `${REPOSITORY}/blob/${ref}/${found}${hash}`;
}

/** A page's Markdown, with its links leading where they should on the site. */
export function sitePage(file, markdown, pages, ref, images) {
  const link = (target) => siteLink(file, target, pages, ref, images);
  return outsideCode(markdown, (text) =>
    text
      .replace(/\]\(([^)\s]+)\)/g, (_, target) => `](${link(target)})`)
      .replace(/(\s(?:src|srcset)=")([^"\s]+)"/g, (_, start, target) => `${start}${link(target)}"`)
      // GitHub makes a link of a bare address.
      .replace(/(^|\s)(https?:\/\/[^\s<>)]*[^\s<>).,;:])/g, '$1<$2>'),
  );
}

/** What the menu of versions says, from the releases that have these docs. */
export function versionsOf(releases) {
  const order = [...releases].sort((a, b) => compare(b, a));
  const main = { name: 'main (unreleased)', ref: 'main' };
  if (order.length === 0) {
    return [{ ...main, path: '/', newest: true, note: 'These docs describe the next release. Some of it may not be in the elrio you have.' }];
  }
  return [
    ...order.map((tag, i) =>
      i === 0
        ? { name: `${tag.slice(1)} (newest)`, ref: tag, path: '/', newest: true }
        : { name: tag.slice(1), ref: tag, path: `/${tag}/`, note: `These docs are for elrio ${tag.slice(1)}, an older release.` },
    ),
    { ...main, path: '/main/', note: 'These docs describe the next release. Some of it may not be in the elrio you have.' },
  ];
}

const numbers = (tag) => tag.slice(1).split('.').map(Number);
function compare(a, b) {
  const [x, y] = [numbers(a), numbers(b)];
  return x[0] - y[0] || x[1] - y[1] || x[2] - y[2];
}

/** The mdBook program, downloaded once and checked. */
function mdbook(tmp) {
  if (process.env.MDBOOK) return process.env.MDBOOK;
  if (process.platform !== 'linux' || process.arch !== 'x64') {
    throw new Error(`install mdBook ${MDBOOK} (https://github.com/rust-lang/mdBook/releases) and set MDBOOK to the program`);
  }
  const archive = path.join(tmp, 'mdbook.tar.gz');
  const name = `mdbook-v${MDBOOK}-x86_64-unknown-linux-gnu.tar.gz`;
  execFileSync('curl', ['-fsSL', '--retry', '3', '-o', archive, `https://github.com/rust-lang/mdBook/releases/download/v${MDBOOK}/${name}`]);
  const sum = createHash('sha256').update(fs.readFileSync(archive)).digest('hex');
  if (sum !== MDBOOK_SHA256) throw new Error(`${name} has SHA-256 ${sum}, not ${MDBOOK_SHA256}`);
  execFileSync('tar', ['-xzf', archive, '-C', tmp, 'mdbook']);
  return path.join(tmp, 'mdbook');
}

/** Builds the files in `source` into `out`, as the version at `version.path`. */
function build(program, source, version, out, tmp) {
  const book = fs.mkdtempSync(path.join(tmp, 'book-'));
  const src = path.join(book, 'src');
  fs.mkdirSync(path.join(src, 'images'), { recursive: true });
  const summary = fs.readFileSync(path.join(source, 'docs/SUMMARY.md'), 'utf8');
  const pages = pagesOf(summary);
  const images = new Set();
  // The summary itself is a page only on GitHub; here it is the menu.
  const inMenu = new Map([...pages, ['docs/SUMMARY.md', 'SUMMARY.md']]);
  for (const [file, page] of inMenu) {
    fs.writeFileSync(path.join(src, page), sitePage(file, fs.readFileSync(path.join(source, file), 'utf8'), pages, version.ref, images));
  }
  for (const image of images) fs.copyFileSync(path.join(source, image), path.join(src, 'images', path.basename(image)));

  const look = path.join(root, 'docs/site');
  fs.mkdirSync(path.join(book, 'theme'));
  // Search engines should find only the newest release.
  const head = `<script>window.docsVersion = ${JSON.stringify({ path: version.path })};</script>\n`;
  fs.writeFileSync(path.join(book, 'theme/head.hbs'), head + (version.newest ? '' : '<meta name="robots" content="noindex">\n'));
  for (const f of ['site.css', 'site.js']) fs.copyFileSync(path.join(look, f), path.join(book, f));
  fs.writeFileSync(
    path.join(book, 'book.toml'),
    `[book]
title = "elrio"
language = "en"

[build]
build-dir = ${JSON.stringify(out)}
create-missing = false

[output.html]
default-theme = "light"
preferred-dark-theme = "navy"
additional-css = ["site.css"]
additional-js = ["site.js"]
no-section-label = true
git-repository-url = "${REPOSITORY}"
site-url = "${version.path}"

[output.html.print]
enable = false

[output.html.fold]
enable = false
`,
  );
  execFileSync(program, ['build', book], { stdio: ['ignore', 'ignore', 'inherit'] });
}

/** Links between the pages in `out` that lead nowhere, as `page: link`. */
export function brokenLinks(out, base = '/') {
  const files = fs.readdirSync(out, { recursive: true }).filter((f) => f.endsWith('.html') && !/(^|\/)(404|toc)\.html$/.test(f));
  const ids = new Map(files.map((f) => [f, new Set([...fs.readFileSync(path.join(out, f), 'utf8').matchAll(/\sid="([^"]+)"/g)].map((m) => m[1]))]));
  const broken = [];
  for (const f of files) {
    const html = fs.readFileSync(path.join(out, f), 'utf8');
    const main = html.slice(html.indexOf('<main>'), html.indexOf('</main>'));
    for (const [, raw] of main.matchAll(/\s(?:href|src|srcset)="([^"]+)"/g)) {
      if (/^([a-z]+:|\/\/)/i.test(raw)) continue;
      const [to, anchor] = raw.split('#');
      const target = to.startsWith(base) ? to.slice(base.length) : to ? path.posix.join(path.posix.dirname(f), to) : f;
      const known = ids.get(target);
      if (!fs.existsSync(path.join(out, target)) || (anchor && known && !known.has(decodeURIComponent(anchor)))) broken.push(`${f}: ${raw}`);
    }
  }
  return broken;
}

/** The releases whose files have the list of pages. */
function releasesWithDocs() {
  const git = (...args) => execFileSync('git', args, { cwd: root, encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] });
  return git('tag', '--list', 'v*')
    .split('\n')
    .filter((tag) => /^v\d+\.\d+\.\d+$/.test(tag))
    .filter((tag) => git('ls-tree', '--name-only', tag, 'docs/SUMMARY.md').trim() !== '');
}

function main([out, option]) {
  if (!out || (option && option !== '--here')) throw new Error('usage: docs-site.mjs <folder> [--here]');
  out = path.resolve(out);
  if (fs.existsSync(out) && fs.readdirSync(out).length > 0) throw new Error(`${out} is not empty`);
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'elrio-docs-'));
  try {
    const program = mdbook(tmp);
    const versions = versionsOf(option ? [] : releasesWithDocs());
    // The root first: mdBook empties the folder it builds into.
    for (const version of [...versions].sort((a, b) => a.path.length - b.path.length)) {
      let source = root;
      if (version.ref !== 'main') {
        source = path.join(tmp, version.ref);
        fs.mkdirSync(source);
        const files = execFileSync('git', ['archive', version.ref], { cwd: root, maxBuffer: 1 << 30 });
        execFileSync('tar', ['-x', '-C', source], { input: files });
      }
      const folder = path.join(out, version.path);
      build(program, source, version, folder, tmp);
      const broken = brokenLinks(folder, version.path);
      // An old release can't be corrected any more.
      if (broken.length && version.ref === 'main') throw new Error(`links that lead nowhere:\n  ${broken.join('\n  ')}`);
      console.log(`${version.name}: ${version.path}`);
    }
    fs.writeFileSync(path.join(out, 'versions.json'), JSON.stringify(versions.map(({ ref: _, ...v }) => v), null, 2));
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
}

if (process.argv[1] === fileURLToPath(import.meta.url)) main(process.argv.slice(2));
