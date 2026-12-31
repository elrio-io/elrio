// What the docs website adds to mdBook's pages: the menu of versions, a note on
// pages that don't describe the newest release, and the names of the previous
// and next pages.
(() => {
  // Set by docs-site.mjs: this copy of the site, such as { path: "/main/" }.
  const { path } = window.docsVersion;

  const dark = document.getElementById("mdbook-theme-navy");
  if (dark) dark.textContent = "Dark";

  const search = document.getElementById("mdbook-searchbar");
  if (search) search.placeholder = "Search the docs";

  const title = document.querySelector(".menu-title");
  if (title) {
    const home = document.createElement("a");
    home.href = path;
    home.textContent = title.textContent;
    title.replaceChildren(home);
  }

  const here = location.pathname.slice(path.length);

  /** The same page in another version, or that version's first page. */
  async function open(version) {
    const same = version.path + here;
    const there = await fetch(same, { method: "HEAD" }).then((r) => r.ok, () => false);
    location.href = there ? same + location.hash : version.path;
  }

  fetch("/versions.json", { cache: "no-cache" })
    .then((r) => (r.ok ? r.json() : []))
    .then((versions) => {
      const current = versions.find((v) => v.path === path);
      if (!current) return;
      const menu = document.createElement("select");
      menu.className = "docs-version";
      menu.setAttribute("aria-label", "Version of elrio");
      for (const v of versions) menu.add(new Option(v.name, v.path, false, v === current));
      menu.addEventListener("change", () => open(versions.find((v) => v.path === menu.value)));
      document.querySelector(".right-buttons")?.prepend(menu);

      if (!current.note) return;
      const note = document.createElement("p");
      note.className = "docs-note";
      note.setAttribute("role", "note");
      note.append(current.note);
      const newest = versions.find((v) => v.newest && v !== current);
      if (newest) {
        const link = document.createElement("a");
        link.href = newest.path;
        link.textContent = "Read about the newest release";
        link.addEventListener("click", (e) => {
          e.preventDefault();
          open(newest);
        });
        note.append(" ", link, ".");
      }
      document.querySelector("main")?.prepend(note);
    })
    .catch(() => {});

  // The menu of pages has their names; the links have only arrows.
  addEventListener("DOMContentLoaded", () => {
    for (const [selector, before, after] of [[".nav-wrapper .previous", "← ", ""], [".nav-wrapper .next", "", " →"]]) {
      const link = document.querySelector(selector);
      if (!link) continue;
      const page = [...document.querySelectorAll("#mdbook-sidebar .chapter a")].find((a) => a.href.split("#")[0] === link.href);
      if (page) link.textContent = before + page.textContent.trim() + after;
    }
  });
})();
