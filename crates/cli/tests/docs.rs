//! The docs stay true (CLAUDE.md, "Checks of the docs"): links and anchors in
//! Markdown files resolve, every test they link to exists, every page in
//! `docs/` is in the website's menu, the README links to the website, the commands table in
//! `docs/commands.md` matches the `elrio` binary, every field of
//! `pipeline.json` is described, and the tutorial builds the example it says.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

/// Directories that hold build output, test output or third-party files, not
/// our docs.
const SKIP_DIRS: &[&str] = &[
    "target",
    "node_modules",
    "cdk.out",
    "dist",
    "test-results",
    "playwright-report",
];

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

/// A Markdown file, as far as these checks need it.
struct Doc {
    /// GitHub's anchors for its headings.
    anchors: BTreeSet<String>,
    /// `(line, target)` of each inline link or image, and of each picture
    /// given in HTML.
    links: Vec<(usize, String)>,
}

/// Every Markdown file in the repository, keyed by its path from the root.
fn docs() -> BTreeMap<PathBuf, Doc> {
    let root = repo_root();
    let mut out = BTreeMap::new();
    let mut dirs = vec![root.clone()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type().unwrap().is_dir() {
                if !name.starts_with('.') && !SKIP_DIRS.contains(&name.as_str()) {
                    dirs.push(entry.path());
                }
            } else if name.ends_with(".md") {
                let text = std::fs::read_to_string(entry.path()).unwrap();
                let rel = entry.path().strip_prefix(&root).unwrap().to_path_buf();
                out.insert(rel, parse(&text));
            }
        }
    }
    out
}

fn parse(text: &str) -> Doc {
    let mut titles = Vec::new();
    let mut links = Vec::new();
    // Prose outside fenced code blocks, with inline code removed, so that
    // code is never read as a heading or a link. Link text may wrap lines.
    let mut prose = String::new();
    let mut fence: Option<&str> = None;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if let Some(marker) = fence {
            if trimmed.starts_with(marker) {
                fence = None;
            }
        } else if let Some(marker) = ["```", "~~~"].into_iter().find(|m| trimmed.starts_with(*m)) {
            fence = Some(marker);
        } else {
            if let Some(title) = heading(line) {
                titles.push(title);
            }
            prose.push_str(&strip_code_spans(line));
        }
        prose.push('\n');
    }
    for (at, target) in inline_links(&prose).into_iter().chain(pictures(&prose)) {
        let line = prose[..at].matches('\n').count() + 1;
        links.push((line, target));
    }
    let mut anchors = BTreeSet::new();
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for title in &titles {
        let base = slug(title);
        let n = seen.entry(base.clone()).or_default();
        anchors.insert(if *n == 0 { base } else { format!("{base}-{n}") });
        *n += 1;
    }
    Doc { anchors, links }
}

/// "Title" of `# Title` (up to three spaces of indent).
fn heading(line: &str) -> Option<String> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    let rest = &line[indent..];
    let level = rest.len() - rest.trim_start_matches('#').len();
    let title = rest[level..].strip_prefix(' ')?;
    (indent <= 3 && (1..=6).contains(&level))
        .then(|| title.trim().trim_end_matches('#').trim().to_owned())
}

/// `line` without its inline code spans.
fn strip_code_spans(line: &str) -> String {
    let mut out = String::new();
    let mut rest = line;
    while let Some(start) = rest.find('`') {
        out.push_str(&rest[..start]);
        let ticks = rest[start..].len() - rest[start..].trim_start_matches('`').len();
        let after = &rest[start + ticks..];
        rest = match after.find(&"`".repeat(ticks)) {
            Some(end) => &after[end + ticks..],
            None => after,
        };
    }
    out.push_str(rest);
    out
}

/// `(byte offset of "](", target)` of each `[text](target)`, without any
/// title. A target must close on its own line.
fn inline_links(prose: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for (at, _) in prose.match_indices("](") {
        let rest = &prose[at + 2..];
        let mut depth = 0usize;
        let end = rest
            .char_indices()
            .find_map(|(i, c)| match c {
                '(' => {
                    depth += 1;
                    None
                }
                ')' if depth == 0 => Some(Some(i)),
                ')' => {
                    depth -= 1;
                    None
                }
                '\n' => Some(None),
                _ => None,
            })
            .flatten();
        let Some(end) = end else {
            continue;
        };
        let target = rest[..end].split_whitespace().next().unwrap_or("");
        let target = target.trim_start_matches('<').trim_end_matches('>');
        if !target.is_empty() {
            out.push((at, target.to_owned()));
        }
    }
    out
}

/// `(byte offset, target)` of each file that an HTML `src` or `srcset`
/// names, as `<picture>` does for a light and a dark version of an image.
fn pictures(prose: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for attribute in ["src=", "srcset="] {
        for (at, _) in prose.match_indices(attribute) {
            // Not the end of a longer name, such as data-src.
            if !prose[..at].ends_with(char::is_whitespace) {
                continue;
            }
            let value = &prose[at + attribute.len()..];
            let Some(quote) = value.chars().next().filter(|c| matches!(c, '"' | '\'')) else {
                continue;
            };
            let value = &value[1..];
            let Some(end) = value.find(quote) else {
                continue;
            };
            // A srcset may list several files, each with a size after it.
            for one in value[..end].split(',') {
                if let Some(target) = one.split_whitespace().next() {
                    out.push((at, target.to_owned()));
                }
            }
        }
    }
    out
}

/// GitHub's anchor for a heading: links reduced to their text, lower case,
/// punctuation dropped and spaces turned into hyphens.
fn slug(title: &str) -> String {
    let mut text = title.to_owned();
    while let Some((open, close, end)) = first_link(&text) {
        text = format!(
            "{}{}{}",
            &text[..open],
            &text[open + 1..close],
            &text[end..]
        );
    }
    text.to_lowercase()
        .chars()
        .filter_map(|c| match c {
            ' ' => Some('-'),
            c if c.is_alphanumeric() || c == '-' || c == '_' => Some(c),
            _ => None,
        })
        .collect()
}

/// Byte offsets of `[`, `]` and just past `)` of the first link in `text`.
fn first_link(text: &str) -> Option<(usize, usize, usize)> {
    let close = text.find("](")?;
    let open = text[..close].rfind('[')?;
    let end = close + 2 + text[close + 2..].find(')')? + 1;
    Some((open, close, end))
}

/// `%XX` escapes decoded.
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = (bytes[i] == b'%')
            .then(|| s.get(i + 1..i + 3))
            .flatten()
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(b) => {
                out.push(b);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `base/rel` with `.` and `..` resolved, or `None` if it leaves the root.
fn resolve(base: &Path, rel: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for part in base.join(rel).components() {
        match part {
            Component::Normal(p) => out.push(p),
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            Component::CurDir => {}
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(out)
}

/// A link to something in this repository.
struct Local {
    from: PathBuf,
    line: usize,
    /// Path from the repository root, `None` if it points outside it.
    path: Option<PathBuf>,
    fragment: Option<String>,
}

impl Local {
    fn at(&self) -> String {
        format!("{}:{}", self.from.display(), self.line)
    }
}

fn local_links(docs: &BTreeMap<PathBuf, Doc>) -> Vec<Local> {
    let mut out = Vec::new();
    for (from, doc) in docs {
        for (line, target) in &doc.links {
            if target.contains("://") || target.starts_with("mailto:") {
                continue;
            }
            let (path, fragment) = match target.split_once('#') {
                Some((p, f)) => (p, Some(f.to_owned())),
                None => (target.as_str(), None),
            };
            let path = if path.is_empty() {
                Some(from.clone())
            } else {
                resolve(from.parent().unwrap(), &percent_decode(path))
            };
            out.push(Local {
                from: from.clone(),
                line: *line,
                path,
                fragment,
            });
        }
    }
    out
}

/// Whether `source` defines a test named `name`.
fn defines_test(source: &str, name: &str) -> bool {
    let lines: Vec<&str> = source.lines().collect();
    lines.iter().enumerate().any(|(i, line)| {
        let line = line.trim_start();
        let line = line.strip_prefix("async ").unwrap_or(line);
        let defines = line
            .strip_prefix("fn ")
            .and_then(|rest| rest.strip_prefix(name))
            .is_some_and(|rest| rest.starts_with('('));
        defines
            && lines[..i]
                .iter()
                .rev()
                .map(|l| l.trim())
                .take_while(|l| l.starts_with("#[") || l.starts_with("//"))
                .any(|l| l == "#[test]" || l.starts_with("#[tokio::test"))
    })
}

#[track_caller]
fn report(what: &str, problems: &[String]) {
    assert!(
        problems.is_empty(),
        "{what}:\n  {}\n(see CLAUDE.md, \"Checks of the docs\")",
        problems.join("\n  ")
    );
}

#[test]
fn links_and_anchors_in_markdown_resolve() {
    let root = repo_root();
    let docs = docs();
    let mut problems = Vec::new();
    for link in local_links(&docs) {
        let Some(path) = &link.path else {
            problems.push(format!("{}: link leaves the repository", link.at()));
            continue;
        };
        if !root.join(path).exists() {
            problems.push(format!("{}: {} does not exist", link.at(), path.display()));
            continue;
        }
        let Some(fragment) = &link.fragment else {
            continue;
        };
        match path.extension().and_then(|e| e.to_str()) {
            Some("md") => {
                if !docs.get(path).is_some_and(|d| d.anchors.contains(fragment)) {
                    problems.push(format!(
                        "{}: {} has no heading with anchor #{fragment}",
                        link.at(),
                        path.display()
                    ));
                }
            }
            Some("rs") => {} // every_test_linked_from_the_docs_exists
            _ => problems.push(format!(
                "{}: #{fragment} cannot be checked in {}; link to the file alone",
                link.at(),
                path.display()
            )),
        }
    }
    report("broken links", &problems);
}

#[test]
fn every_test_linked_from_the_docs_exists() {
    let root = repo_root();
    let mut problems = Vec::new();
    for link in local_links(&docs()) {
        let (Some(path), Some(name)) = (&link.path, &link.fragment) else {
            continue;
        };
        if path.extension().is_none_or(|e| e != "rs") {
            continue;
        }
        let Ok(source) = std::fs::read_to_string(root.join(path)) else {
            continue; // links_and_anchors_in_markdown_resolve reports it
        };
        if !defines_test(&source, name) {
            problems.push(format!(
                "{}: {} has no test named {name}",
                link.at(),
                path.display()
            ));
        }
    }
    report("linked tests that do not exist", &problems);
}

/// Where the website has the pages of its menu, by address: `docs/why.md` is
/// at `/why.html`, and `deploy/aws/README.md` at `/aws.html`.
fn website(docs: &BTreeMap<PathBuf, Doc>) -> BTreeMap<String, PathBuf> {
    let menu = &docs[Path::new("docs/SUMMARY.md")];
    let mut pages = BTreeMap::new();
    for (_, target) in &menu.links {
        let file = resolve(Path::new("docs"), target).unwrap();
        let page = match file.strip_prefix("docs") {
            Ok(page) if page == Path::new("README.md") => String::new(),
            Ok(page) => page.with_extension("html").display().to_string(),
            Err(_) => {
                let folder = file.parent().unwrap().file_name().unwrap();
                format!("{}.html", folder.display())
            }
        };
        pages.insert(format!("https://elrio.io/{page}"), file);
    }
    pages
}

/// Whoever reads the README goes on to the website, where the pages have a
/// menu and match the newest release.
#[test]
fn the_readme_links_to_pages_of_the_website() {
    let docs = docs();
    let website = website(&docs);
    let mut problems = Vec::new();
    for (line, target) in &docs[Path::new("README.md")].links {
        let (address, anchor) = target.split_once('#').unwrap_or((target, ""));
        if let Some((address, _)) = website
            .iter()
            .find(|(_, file)| resolve(Path::new(""), address).as_ref() == Some(file))
        {
            problems.push(format!("README.md:{line}: {target} is at {address}"));
        } else if address.starts_with("https://elrio.io") {
            match website.get(address) {
                None => problems.push(format!("README.md:{line}: no page is at {address}")),
                Some(file) if !anchor.is_empty() && !docs[file].anchors.contains(anchor) => {
                    problems.push(format!("README.md:{line}: {address} has no #{anchor}"));
                }
                Some(_) => {}
            }
        }
    }
    report("links from the README", &problems);
}

/// `docs/SUMMARY.md` is the menu of the docs website (docs/site/README.md). A
/// page that it leaves out would be on GitHub only.
#[test]
fn every_page_in_docs_is_in_the_websites_menu() {
    let docs = docs();
    let summary = Path::new("docs/SUMMARY.md");
    let listed: BTreeSet<PathBuf> = local_links(&docs)
        .into_iter()
        .filter(|l| l.from == summary)
        .filter_map(|l| l.path)
        .collect();
    let problems: Vec<String> = docs
        .keys()
        .filter(|p| p.starts_with("docs") && !p.starts_with("docs/site") && *p != summary)
        .filter(|p| !listed.contains(*p))
        .map(|p| format!("{} is not in docs/SUMMARY.md", p.display()))
        .collect();
    report("pages that the website would not show", &problems);
}

/// Every property that `schema` declares, at any depth.
fn fields(schema: &serde_json::Value, out: &mut BTreeSet<String>) {
    match schema {
        serde_json::Value::Object(map) => {
            if let Some(serde_json::Value::Object(properties)) = map.get("properties") {
                out.extend(properties.keys().cloned());
            }
            map.values().for_each(|v| fields(v, out));
        }
        serde_json::Value::Array(all) => all.iter().for_each(|v| fields(v, out)),
        _ => {}
    }
}

#[test]
fn every_field_of_a_pipeline_is_described() {
    let root = repo_root();
    let schema = std::fs::read_to_string(root.join("schema/spec.schema.json")).unwrap();
    let mut all = BTreeSet::new();
    fields(&serde_json::from_str(&schema).unwrap(), &mut all);
    assert!(all.contains("for_each") && all.contains("stage_as"));
    // How an output is compared: the page says to leave it out.
    all.remove("normalised");
    all.remove("normaliser");
    let page = std::fs::read_to_string(root.join("docs/pipeline-json.md")).unwrap();
    let problems: Vec<String> = all
        .iter()
        .filter(|f| !page.contains(&format!("`{f}`")) && !page.contains(&format!("\"{f}\"")))
        .map(|f| format!("`{f}` is not in docs/pipeline-json.md"))
        .collect();
    report("fields of pipeline.json that the docs leave out", &problems);
}

/// The ```json blocks of a page, in order.
fn json_blocks(markdown: &str) -> Vec<String> {
    markdown
        .split("\n```json\n")
        .skip(1)
        .map(|rest| rest.split("\n```").next().unwrap().to_owned())
        .collect()
}

/// Someone who follows the tutorial ends with the pipeline in
/// `examples/reads`, which the test in `reads.rs` runs.
#[test]
fn the_tutorial_builds_the_example_pipeline() {
    let root = repo_root();
    let page = std::fs::read_to_string(root.join("docs/write-a-pipeline.md")).unwrap();
    let blocks = json_blocks(&page);
    let mut built: serde_json::Value = serde_json::from_str(&blocks[0]).unwrap();
    for step in &blocks[1..3] {
        let step: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(&format!("{{{step}}}")).unwrap();
        built["steps"].as_object_mut().unwrap().extend(step);
    }
    let example = std::fs::read_to_string(root.join("examples/reads/pipeline.json")).unwrap();
    let example: serde_json::Value = serde_json::from_str(&example).unwrap();
    assert_eq!(
        built, example,
        "docs/write-a-pipeline.md builds another pipeline"
    );
}

/// elrio's name for what opens in a browser is "web UI" (CLAUDE.md, "Write
/// plainly"). Other names for it keep coming back.
#[test]
fn what_opens_in_a_browser_is_called_the_web_ui() {
    let root = repo_root();
    let mut problems = Vec::new();
    for file in docs().keys() {
        let text = std::fs::read_to_string(root.join(file)).unwrap();
        for name in other_names_for_the_web_ui(&text) {
            problems.push(format!("{}: {name:?}", file.display()));
        }
    }
    report(
        "say \"web UI\" for elrio's own, and \"page\" or \"website\" for anything else",
        &problems,
    );
}

/// Each other name for the web UI in `text`, also where a line ends inside
/// it. A name in a code span is talked about, not used.
fn other_names_for_the_web_ui(text: &str) -> Vec<&'static str> {
    let prose: Vec<String> = text.lines().map(strip_code_spans).collect();
    let words = prose.join(" ").to_lowercase().replace('-', " ");
    let words = words.split_whitespace().collect::<Vec<_>>().join(" ");
    ["web page", "webpage", "web interface", "web form"]
        .into_iter()
        .flat_map(|name| words.matches(name).map(move |_| name))
        .collect()
}

#[test]
fn other_names_for_the_web_ui_are_found_across_lines() {
    let found = other_names_for_the_web_ui("Open the Web\n  pages, not a `web page`.\nA web UI.");
    assert_eq!(found, ["web page"]);
}

/// The roadmap is GitHub issues (CLAUDE.md, "The roadmap"). A second list in
/// the docs would drift from it.
#[test]
fn plans_are_linked_from_the_docs_and_never_listed_there() {
    const NEXT: &str = "https://github.com/elrio-io/elrio/issues/70";
    let status = std::fs::read_to_string(repo_root().join("docs/status.md")).unwrap();
    let (_, not_built) = status
        .split_once("\n## Not built yet\n")
        .expect("docs/status.md has a \"Not built yet\" section");
    let not_built = not_built.split("\n## ").next().unwrap();
    assert!(
        not_built.contains(NEXT),
        "\"Not built yet\" links to the issue that lists what comes next"
    );
    assert!(
        !not_built.lines().any(is_list_or_table),
        "\"Not built yet\" lists plans; link to the issues instead"
    );
}

/// Whether `line` is a bullet, a numbered item or a table row.
fn is_list_or_table(line: &str) -> bool {
    let line = line.trim_start();
    let after_number = line.trim_start_matches(|c: char| c.is_ascii_digit());
    ["- ", "* ", "+ ", "|"].iter().any(|m| line.starts_with(m))
        || (after_number.len() < line.len()
            && (after_number.starts_with(". ") || after_number.starts_with(") ")))
}

#[test]
fn commands_table_matches_the_cli() {
    let out = Command::new(env!("CARGO_BIN_EXE_elrio"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(out.status.success());
    let help = String::from_utf8(out.stdout).unwrap();
    let commands: BTreeSet<&str> = help
        .lines()
        .skip_while(|l| !l.starts_with("Commands:"))
        .skip(1)
        .take_while(|l| !l.trim().is_empty())
        .filter(|l| l.starts_with("  ") && !l.starts_with("   "))
        .filter_map(|l| l.split_whitespace().next())
        .filter(|c| *c != "help")
        .collect();
    assert!(
        !commands.is_empty(),
        "no commands in `elrio --help`:\n{help}"
    );

    let page = std::fs::read_to_string(repo_root().join("docs/commands.md")).unwrap();
    let documented: BTreeSet<&str> = page
        .lines()
        .filter_map(|l| l.strip_prefix("| `elrio "))
        .filter_map(|rest| rest.split(['`', ' ']).next())
        .collect();
    let mut problems: Vec<String> = commands
        .difference(&documented)
        .map(|c| format!("`elrio {c}` is missing from the table"))
        .collect();
    problems.extend(
        documented
            .difference(&commands)
            .map(|c| format!("`elrio {c}` is in the table but is not a command")),
    );
    report(
        "the commands table in docs/commands.md is out of date",
        &problems,
    );
}

#[test]
fn the_checker_reads_markdown_like_github() {
    assert_eq!(slug("1. Goals and invariants"), "1-goals-and-invariants");
    assert_eq!(
        slug("2026-10-21: Remote inputs are always mirrored"),
        "2026-10-21-remote-inputs-are-always-mirrored"
    );
    assert_eq!(
        slug("Change one thing, and only it"),
        "change-one-thing-and-only-it"
    );
    assert_eq!(slug("`elrio run` and [links](x.md)"), "elrio-run-and-links");
    assert_eq!(strip_code_spans("a `[x](y)` b ``c`d`` e"), "a  b  e");
    assert_eq!(
        inline_links("see [a](b.md#c) and ![i](img.png \"t\") and [x]\n(y) [w](\nz)"),
        vec![(6, "b.md#c".to_owned()), (23, "img.png".to_owned())]
    );
    let picture = "<picture>\n  <source srcset=\"d.png 1x, e.png 2x\">\n  <img alt=\"A\" src='l.png' data-src=\"no.png\">\n</picture>\n";
    let mut targets: Vec<String> = parse(picture).links.into_iter().map(|(_, t)| t).collect();
    targets.sort();
    assert_eq!(targets, ["d.png", "e.png", "l.png"]);
    assert_eq!(percent_decode("a%20b%2"), "a b%2");
    assert_eq!(
        resolve(Path::new("docs"), "../crates/x.rs"),
        Some(PathBuf::from("crates/x.rs"))
    );
    assert_eq!(resolve(Path::new("docs"), "../../x"), None);
    let doc = parse("# T\n```\n# not a heading\n[n](nope.md)\n```\n## T\n");
    assert_eq!(
        doc.anchors,
        BTreeSet::from(["t".to_owned(), "t-1".to_owned()])
    );
    assert!(doc.links.is_empty());
    let source = "#[test]\nfn yes() {}\n#[tokio::test]\nasync fn also() {}\nfn helper() {}\n";
    assert!(defines_test(source, "yes") && defines_test(source, "also"));
    assert!(!defines_test(source, "helper") && !defines_test(source, "ye"));
}
