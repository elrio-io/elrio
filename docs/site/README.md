# The docs website

The website at https://elrio.io is made from the Markdown files in this repository. To
change a page, change its file in `docs/`.

- [docs/SUMMARY.md](../SUMMARY.md) is the menu. A file that isn't in it isn't on the site.
- `site.css` and `site.js` are the site's look, its menu of versions and the notes on pages
  that aren't about the newest release.
- `.github/scripts/docs-site.mjs` builds it, and stops if a link between two pages leads
  nowhere. Links to other files in the repository go to GitHub.
- `.github/workflows/docs.yml` publishes it to GitHub Pages after each merge that changes
  a page, and after each release.

## Versions

The root of the site describes the newest release, because that is what a reader installs.
Older releases are at addresses such as `/v0.4.0/`, and `main` is at `/main/`. Search engines
are asked to list only the newest. Releases up to 0.3.0 don't have these pages, so they
aren't in the menu. Until the next release, `main` is at the root, with a note that says so.

## Look at it on your computer

```sh
node .github/scripts/docs-site.mjs /tmp/elrio-docs --here
python3 -m http.server 8000 --directory /tmp/elrio-docs
```

Then open http://127.0.0.1:8000. On a Mac, first download
[mdBook](https://github.com/rust-lang/mdBook/releases), in the version that the script names,
and set `MDBOOK` to the program.

## Why mdBook

It is one program, with the search, the menu and the dark colors built in. The usual choices
in JavaScript, Starlight and VitePress, look good without any changes, but bring packages that
need security updates every month. mdBook's look needed a style sheet of our own.
