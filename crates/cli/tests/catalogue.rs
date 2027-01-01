//! The pipeline catalogue: versions from git or a local folder, kept as
//! snapshots in the store (ARCHITECTURE.md §17). Git repositories are made
//! by each test in a temporary folder; nothing is fetched from the network.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

use serde_json::{Value, json};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &dest);
        } else {
            std::fs::copy(entry.path(), dest).unwrap();
        }
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A copy of the toy fixture with its own database and store, and a git
/// repository holding the toy pipeline `count` in its folder `count/`.
struct Sandbox {
    dir: tempfile::TempDir,
    db: String,
    repo: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        copy_dir(&repo_root().join("tests/fixtures/toy"), dir.path());
        let repo = dir.path().join("repo");
        copy_dir(&dir.path().join("pipelines/count"), &repo.join("count"));
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "count"]);
        git(&repo, &["tag", "-a", "count-v1", "-m", "count 1"]);
        Self {
            dir,
            db: testkit::fresh_db(),
            repo,
        }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    /// The repository's `count/` at a revision, as a git source.
    fn source(&self, revision: &str) -> String {
        format!("{}//count@{revision}", self.repo.display())
    }

    /// Changes the pipeline's report in the repository and commits it.
    fn change_repo(&self, header: &str) -> String {
        let spec = self.repo.join("count/pipeline.json");
        let text = std::fs::read_to_string(&spec)
            .unwrap()
            .replace("{inputs.header} {inputs.counts}", header);
        std::fs::write(&spec, text).unwrap();
        git(&self.repo, &["commit", "-q", "-am", "change"]);
        git(&self.repo, &["rev-parse", "HEAD"])
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_elrio"));
        c.args([
            "--store",
            self.path("store").to_str().unwrap(),
            "--db",
            &self.db,
        ])
        .args(args)
        .current_dir(self.dir.path())
        .env(
            "PATH",
            format!("{}:/bin:/usr/bin", testkit::toytool_path_var()),
        );
        c
    }

    fn elrio(&self, args: &[&str]) -> Output {
        self.cmd(args).output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.elrio(args);
        assert!(
            out.status.success(),
            "elrio {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn json(&self, args: &[&str]) -> Value {
        let out = self.elrio(args);
        assert!(
            !out.stdout.is_empty(),
            "elrio {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn add(&self, source: &str, version: &str) -> Output {
        self.elrio(&["pipelines", "add", "count", source, "--version", version])
    }

    /// Runs `target` with the toy pipeline's inputs and returns its report.
    fn run(&self, target: &str) -> Value {
        self.json(&[
            "run",
            target,
            "--samplesheet",
            "data/samples.csv",
            "--header",
            "data/words.txt",
            "--json",
        ])
    }

    /// The newest run, as `elrio runs --json` lists it.
    fn last_run(&self) -> Value {
        self.json(&["runs", "--json"])[0].clone()
    }

    /// The report's text, which starts with whatever the version writes first.
    fn report_text(&self, report: &Value) -> String {
        let digest = report["steps"]["report"]["outputs"]["out"]
            .as_str()
            .unwrap();
        String::from_utf8_lossy(&self.elrio(&["cat", digest]).stdout).into_owned()
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn adding_a_version_from_git_keeps_a_snapshot_of_that_commit() {
    let sb = Sandbox::new();
    let commit = git(&sb.repo, &["rev-parse", "count-v1^{commit}"]);
    let out = sb.add(&sb.source("count-v1"), "1.0");
    assert!(out.status.success(), "{}", stderr(&out));
    let listed = sb.json(&["pipelines", "--json"]);
    let v = &listed[0]["versions"][0];
    assert_eq!(listed[0]["name"], "count");
    assert_eq!(v["version"], "1.0");
    assert_eq!(v["default"], true);
    assert_eq!(v["source"]["type"], "git");
    assert_eq!(v["source"]["commit"], commit);
    assert_eq!(v["source"]["folder"], "count");
    assert_eq!(v["source"]["asked_for"], "count-v1");

    // Moving the tag does not change version 1.0.
    let moved = sb.change_repo("{inputs.counts} {inputs.header}");
    git(&sb.repo, &["tag", "-f", "-a", "count-v1", "-m", "moved"]);
    let again = sb.add(&sb.source("count-v1"), "1.0");
    assert_eq!(again.status.code(), Some(2));
    assert!(
        stderr(&again).contains("never changes"),
        "{}",
        stderr(&again)
    );
    let listed = sb.json(&["pipelines", "--json"]);
    assert_eq!(listed[0]["versions"][0]["source"]["commit"], commit);
    assert_ne!(commit, moved);
}

/// Commits everything in the repository.
fn commit_all(repo: &Path) {
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", "change"]);
}

#[test]
fn a_git_source_holds_only_files_from_its_own_repository() {
    use std::os::unix::fs::symlink;

    let sb = Sandbox::new();
    std::fs::write(sb.path("outside.txt"), "OUTSIDE\n").unwrap();
    std::fs::create_dir(sb.path("outside")).unwrap();
    std::fs::copy(
        sb.path("pipelines/count/pipeline.json"),
        sb.path("outside/pipeline.json"),
    )
    .unwrap();
    let outside = sb.path("outside.txt");
    // What a branch links, and to what; the link is refused by its name.
    let cases: &[(&str, &str, &Path)] = &[
        ("absolute", "count/extra.txt", &outside),
        (
            "relative",
            "count/extra.txt",
            Path::new("../../outside.txt"),
        ),
        ("deeper", "count/lib/a/extra.txt", &outside),
        ("folder", "count/extra", Path::new("../../outside")),
        ("inner-folder", "count/extra", Path::new("../count")),
        ("own-git", "count/extra.txt", Path::new("../.git/config")),
        ("missing", "count/extra.txt", Path::new("nowhere.txt")),
        ("spec", "count/pipeline.json", &outside),
        ("whole", "count", Path::new("../outside")),
    ];
    for (branch, link, target) in cases {
        git(&sb.repo, &["checkout", "-q", "-b", branch, "count-v1"]);
        let at = sb.repo.join(link);
        if at.is_dir() {
            std::fs::remove_dir_all(&at).unwrap();
        } else {
            let _ = std::fs::remove_file(&at);
        }
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        symlink(target, &at).unwrap();
        commit_all(&sb.repo);
        let out = sb.add(&sb.source(branch), branch);
        assert_eq!(out.status.code(), Some(2), "{branch}: {}", stderr(&out));
        let said = stderr(&out);
        assert!(
            said.contains(&format!("{link} is a symbolic link")),
            "{branch}: {said}"
        );
        assert!(!said.contains("OUTSIDE"), "{branch}: {said}");
    }
    // A link to a link is followed to its end.
    git(&sb.repo, &["checkout", "-q", "-b", "chain", "count-v1"]);
    symlink(&outside, sb.repo.join("first")).unwrap();
    symlink("../first", sb.repo.join("count/extra.txt")).unwrap();
    commit_all(&sb.repo);
    let out = sb.add(&sb.source("chain"), "chain");
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));

    // A draft run fetches the same way.
    let out = sb.elrio(&["run", &sb.source("absolute")]);
    assert!(
        stderr(&out).contains("count/extra.txt is a symbolic link"),
        "{}",
        stderr(&out)
    );
    assert_eq!(sb.json(&["pipelines", "--json"]), json!([]));
}

#[test]
fn a_git_source_may_link_to_files_in_its_own_repository() {
    use std::os::unix::fs::symlink;

    let sb = Sandbox::new();
    std::fs::create_dir(sb.repo.join("shared")).unwrap();
    std::fs::write(sb.repo.join("shared/helper.txt"), "shared\n").unwrap();
    symlink("../shared/helper.txt", sb.repo.join("count/helper.txt")).unwrap();
    symlink("count", sb.repo.join("newest")).unwrap();
    commit_all(&sb.repo);
    for folder in ["count", "newest"] {
        let source = format!("{}//{folder}@main", sb.repo.display());
        let out = sb.add(&source, folder);
        assert!(out.status.success(), "{}", stderr(&out));
    }
    // Once fetched, nothing is a link: what was checked is what is read.
    let address =
        engine::catalogue::GitAddress::parse(&format!("{}//newest@main", sb.repo.display()))
            .unwrap();
    let work = sb.path("work");
    std::fs::create_dir(&work).unwrap();
    let (folder, _) = engine::catalogue::fetch_git(&address, &work).unwrap();
    assert_eq!(folder, folder.canonicalize().unwrap());
    let helper = folder.join("helper.txt");
    assert!(!helper.is_symlink());
    assert_eq!(std::fs::read_to_string(helper).unwrap(), "shared\n");
    // The snapshot holds the file itself.
    let report = sb.run("count@count");
    assert_eq!(report["status"], "succeeded", "{report}");
    let tree = sb.json(&["pipelines", "--json"])[0]["versions"][0]["tree"]
        .as_str()
        .unwrap()
        .to_owned();
    let helper = sb.path("store/pipelines").join(tree).join("helper.txt");
    assert!(!helper.is_symlink());
    assert_eq!(std::fs::read_to_string(helper).unwrap(), "shared\n");
}

#[test]
fn no_part_of_a_git_source_is_an_option_to_git() {
    let sb = Sandbox::new();
    let ran = sb.path("ran");
    let option = format!("--upload-pack=touch {};:", ran.display());
    let repo = sb.repo.display();
    for source in [
        format!("{repo}//count@{option}"),
        format!("file://{repo}//count@{option}"),
        format!("{option}//count@{repo}"),
    ] {
        let add = ["pipelines", "add", "--version", "1.0", "--", "count"];
        let out = sb.elrio(&[&add[..], &[&source]].concat());
        assert!(!ran.exists(), "{source}: {}", stderr(&out));
        assert_eq!(out.status.code(), Some(2), "{source}: {}", stderr(&out));
        assert!(
            stderr(&out).contains("starts with `-`"),
            "{source}: {}",
            stderr(&out)
        );
    }
    assert_eq!(sb.json(&["pipelines", "--json"]), json!([]));
}

#[test]
fn a_version_that_does_not_load_is_refused() {
    let sb = Sandbox::new();
    std::fs::create_dir_all(sb.path("broken")).unwrap();
    std::fs::write(sb.path("broken/pipeline.json"), "{ not json").unwrap();
    let out = sb.add("./broken", "1.0");
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("parse"), "{}", stderr(&out));

    // An input that would take one of `elrio run`'s own options.
    std::fs::create_dir_all(sb.path("clash")).unwrap();
    let mut spec: Value =
        serde_json::from_slice(&std::fs::read(sb.path("pipelines/count/pipeline.json")).unwrap())
            .unwrap();
    spec["inputs"] = json!({ "jobs": {} });
    spec["steps"]["report"]["inputs"]["header"]["from"] = json!("inputs.jobs");
    std::fs::write(
        sb.path("clash/pipeline.json"),
        serde_json::to_vec(&spec).unwrap(),
    )
    .unwrap();
    let out = sb.add("./clash", "1.0");
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("--jobs"), "{}", stderr(&out));

    assert_eq!(sb.json(&["pipelines", "--json"]), json!([]));
}

/// A samplesheet's table that no samplesheet could ever satisfy, or whose
/// form would start with the wrong thing, and what elrio says about it.
fn wrong_tables() -> Vec<(Value, &'static str)> {
    let table = |accepts: Value, prefill: Value| {
        json!({
            "key": "sample", "files": ["reads"], "from_folder": "fastq",
            "accepts": accepts, "prefill": prefill
        })
    };
    let strand = json!({ "strand": ["auto", "reverse"] });
    let mut no_folder = table(strand.clone(), json!({ "strand": "auto" }));
    no_folder.as_object_mut().unwrap().remove("from_folder");
    vec![
        (
            table(strand.clone(), json!({ "strand": "atuo" })),
            "table samples: prefill: strand starts with \"atuo\", which accepts doesn't list",
        ),
        (
            table(strand, json!({ "strnad": "auto" })),
            "table samples: prefill: accepts doesn't list strnad",
        ),
        (
            table(json!({}), json!({ "reads": "a.fq" })),
            "table samples: prefill: accepts doesn't list reads",
        ),
        (
            table(json!({ "sample": ["S1"] }), json!({ "sample": "S1" })),
            "table samples: prefill: sample is the key column",
        ),
        (
            no_folder,
            "table samples: prefill: only a table with from_folder uses it",
        ),
        (
            table(json!({ "strand": [] }), json!({})),
            "table samples: accepts: strand has no values",
        ),
    ]
}

#[test]
fn a_version_whose_table_contradicts_itself_is_refused() {
    let sb = Sandbox::new();
    std::fs::create_dir_all(sb.path("wrong")).unwrap();
    let count = std::fs::read(sb.path("pipelines/count/pipeline.json")).unwrap();
    for (table, why) in wrong_tables() {
        let mut spec: Value = serde_json::from_slice(&count).unwrap();
        spec["tables"] = json!({ "samples": table });
        std::fs::write(sb.path("wrong/pipeline.json"), spec.to_string()).unwrap();
        let out = sb.add("./wrong", "1.0");
        assert_eq!(out.status.code(), Some(2), "{why}");
        assert!(stderr(&out).contains(why), "{why}: {}", stderr(&out));
    }
    assert_eq!(sb.json(&["pipelines", "--json"]), json!([]));
}

#[test]
fn a_version_never_changes_once_added() {
    let sb = Sandbox::new();
    assert!(sb.add("./pipelines/count", "1.0").status.success());
    // The same files again: nothing changes.
    let same = sb.ok(&[
        "pipelines",
        "add",
        "count",
        "./pipelines/count",
        "--version",
        "1.0",
    ]);
    assert!(same.contains("already in the catalogue"), "{same}");
    // Other files under the same version: refused, and 1.0 runs as before.
    let spec = sb.path("pipelines/count/pipeline.json");
    let text = std::fs::read_to_string(&spec).unwrap().replace(
        "{inputs.header} {inputs.counts}",
        "{inputs.counts} {inputs.header}",
    );
    std::fs::write(&spec, text).unwrap();
    assert_eq!(sb.add("./pipelines/count", "1.0").status.code(), Some(2));
    let report = sb.run("count@1.0");
    assert!(sb.report_text(&report).starts_with("alpha beta\n"));
}

#[test]
fn the_first_version_is_the_default_and_later_ones_are_not() {
    let sb = Sandbox::new();
    assert!(sb.add(&sb.source("count-v1"), "1.0").status.success());
    sb.change_repo("{inputs.counts} {inputs.header}");
    git(&sb.repo, &["tag", "count-v2"]);
    let out = sb.add(&sb.source("count-v2"), "1.1");
    assert!(out.status.success(), "{}", stderr(&out));
    let versions = &sb.json(&["pipelines", "--json"])[0]["versions"];
    assert_eq!(versions[0]["default"], true);
    assert_eq!(versions[1]["default"], false);

    sb.run("count");
    assert_eq!(sb.last_run()["pipeline_version"]["version"], "1.0");
    sb.ok(&["pipelines", "default", "count", "1.1"]);
    sb.run("count");
    assert_eq!(sb.last_run()["pipeline_version"]["version"], "1.1");
}

#[test]
fn a_run_by_name_uses_the_default_version() {
    let sb = Sandbox::new();
    assert!(sb.add("./pipelines/count", "1.0").status.success());
    let report = sb.run("count");
    assert_eq!(report["status"], "succeeded", "{report:#}");
    let run = sb.last_run();
    assert_eq!(run["pipeline"], "count");
    assert_eq!(run["pipeline_version"]["version"], "1.0");
}

#[test]
fn a_run_names_a_version_with_at() {
    let sb = Sandbox::new();
    assert!(sb.add(&sb.source("count-v1"), "1.0").status.success());
    sb.change_repo("{inputs.counts} {inputs.header}");
    git(&sb.repo, &["tag", "count-v2"]);
    assert!(sb.add(&sb.source("count-v2"), "1.1").status.success());
    let report = sb.run("count@1.1");
    assert_eq!(sb.last_run()["pipeline_version"]["version"], "1.1");
    // 1.1 writes the counts before the header.
    assert!(!sb.report_text(&report).starts_with("alpha beta\n"));
    let out = sb.elrio(&["run", "count@9.9", "--help"]);
    assert!(out.status.success(), "help still works");
}

#[test]
fn a_retired_version_cannot_be_launched() {
    let sb = Sandbox::new();
    assert!(sb.add(&sb.source("count-v1"), "1.0").status.success());
    sb.change_repo("{inputs.counts} {inputs.header}");
    git(&sb.repo, &["tag", "count-v2"]);
    assert!(sb.add(&sb.source("count-v2"), "1.1").status.success());
    // The default cannot be retired.
    let out = sb.elrio(&["pipelines", "retire", "count", "1.0"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("default"), "{}", stderr(&out));
    sb.ok(&["pipelines", "default", "count", "1.1"]);
    sb.ok(&["pipelines", "retire", "count", "1.0"]);
    let out = sb.elrio(&[
        "run",
        "count@1.0",
        "--samplesheet",
        "data/samples.csv",
        "--header",
        "data/words.txt",
    ]);
    assert_eq!(out.status.code(), Some(2));
    let err = stderr(&out);
    assert!(err.contains("retired") && err.contains("1.1"), "{err}");
    // It is still listed, and still in the history.
    let versions = &sb.json(&["pipelines", "--json"])[0]["versions"];
    assert_eq!(versions[0]["retired"], true);
}

#[test]
fn the_catalogues_history_is_kept() {
    let sb = Sandbox::new();
    assert!(sb.add(&sb.source("count-v1"), "1.0").status.success());
    assert!(sb.add("./pipelines/count", "local").status.success());
    sb.ok(&["pipelines", "default", "count", "local"]);
    let history = sb.json(&["pipelines", "history", "count", "--json"]);
    let kinds: Vec<(&str, &str)> = history
        .as_array()
        .unwrap()
        .iter()
        .map(|h| {
            (
                h["event"]["type"].as_str().unwrap(),
                h["event"]["version"]
                    .as_str()
                    .or(h["event"]["code"].as_str())
                    .unwrap(),
            )
        })
        .collect();
    assert_eq!(
        kinds,
        [
            ("pipeline_added", "COUNT"),
            ("version_added", "1.0"),
            ("version_added", "local"),
            ("default_changed", "local")
        ]
    );
    assert!(history[0]["ts_ms"].as_i64().unwrap() > 0);
}

#[test]
fn a_new_machine_has_every_pipeline_without_git() {
    let sb = Sandbox::new();
    assert!(sb.add(&sb.source("count-v1"), "1.0").status.success());
    // No repository, no copy of the pipeline on this machine, and no git.
    std::fs::remove_dir_all(&sb.repo).unwrap();
    std::fs::remove_dir_all(sb.path("pipelines")).unwrap();
    let materialised = sb.path("store/pipelines");
    if materialised.exists() {
        std::fs::remove_dir_all(&materialised).unwrap();
    }
    let out = sb
        .cmd(&[
            "run",
            "count",
            "--samplesheet",
            "data/samples.csv",
            "--header",
            "data/words.txt",
            "--json",
        ])
        .env("PATH", format!("{}:/bin", testkit::toytool_path_var()))
        .output()
        .unwrap();
    let report: Value =
        serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{}", stderr(&out)));
    assert_eq!(report["status"], "succeeded", "{report:#}");
}

#[test]
fn a_local_folder_runs_as_a_draft_of_the_pipeline_it_names() {
    let sb = Sandbox::new();
    sb.ok(&["pipelines", "new", "count"]);
    let report = sb.run("./pipelines/count");
    assert_eq!(report["status"], "succeeded", "{report:#}");
    assert_eq!(report["number"], "COUNT-DRAFT-1");
    let pv = &sb.last_run()["pipeline_version"];
    assert_eq!(pv["name"], "count", "{pv:#}");
    assert!(pv["version"].is_null(), "{pv:#}");
    assert_eq!(pv["source"]["type"], "local");
}

#[test]
fn a_git_branch_runs_as_a_draft_of_the_pipeline_it_names() {
    let sb = Sandbox::new();
    sb.ok(&["pipelines", "new", "count"]);
    let head = git(&sb.repo, &["rev-parse", "main"]);
    let report = sb.run(&sb.source("main"));
    assert_eq!(report["status"], "succeeded", "{report:#}");
    assert_eq!(report["number"], "COUNT-DRAFT-1");
    let pv = &sb.last_run()["pipeline_version"];
    assert!(pv["version"].is_null(), "{pv:#}");
    assert_eq!(pv["source"]["commit"], head);
    assert_eq!(pv["source"]["asked_for"], "main");
}

#[test]
fn a_new_pipeline_runs_drafts_before_it_has_a_version() {
    let sb = Sandbox::new();
    assert_eq!(
        sb.ok(&["pipelines", "new", "count", "--code", "cnt"]),
        "added pipeline count, code CNT: its runs are CNT-1, CNT-2, …, and its draft runs CNT-DRAFT-1, …\n"
    );
    assert_eq!(sb.ok(&["pipelines"]), "count (CNT)  no versions yet\n");
    let listed = sb.json(&["pipelines", "--json"]);
    assert_eq!(listed[0]["code"], "CNT", "{listed:#}");
    assert_eq!(listed[0]["versions"], json!([]), "{listed:#}");
    assert_eq!(sb.run("./pipelines/count")["number"], "CNT-DRAFT-1");
    // By name, it has nothing to run yet.
    let out = sb.elrio(&["run", "count"]);
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("count has no versions yet"),
        "{}",
        stderr(&out)
    );
    // Joining twice is refused.
    let out = sb.elrio(&["pipelines", "new", "count"]);
    assert!(
        stderr(&out).contains("already in the catalogue"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn adding_the_first_version_adds_the_pipeline() {
    let sb = Sandbox::new();
    let out = sb.add(&sb.source("count-v1"), "1.0");
    assert!(out.status.success(), "{}", stderr(&out));
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        said.starts_with("added pipeline count, code COUNT:"),
        "{said}"
    );
    assert_eq!(sb.json(&["pipelines", "--json"])[0]["code"], "COUNT");
    assert_eq!(sb.run("count")["number"], "COUNT-1");
    // A version whose spec names another pipeline is refused.
    std::fs::write(
        sb.path("other.json"),
        std::fs::read_to_string(sb.path("pipelines/count/pipeline.json"))
            .unwrap()
            .replace("\"pipeline\": \"count\"", "\"pipeline\": \"rnaseq\""),
    )
    .unwrap();
    std::fs::create_dir_all(sb.path("other")).unwrap();
    std::fs::rename(sb.path("other.json"), sb.path("other/pipeline.json")).unwrap();
    let out = sb.elrio(&["pipelines", "add", "count", "./other", "--version", "2.0"]);
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("names the pipeline rnaseq"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn a_run_records_its_pipelines_version_and_source() {
    let sb = Sandbox::new();
    assert!(sb.add(&sb.source("count-v1"), "1.0").status.success());
    let tree = sb.json(&["pipelines", "--json"])[0]["versions"][0]["tree"].clone();
    sb.run("count");
    let pv = &sb.last_run()["pipeline_version"];
    assert_eq!(pv["name"], "count");
    assert_eq!(pv["version"], "1.0");
    assert_eq!(pv["tree"], tree);
    assert_eq!(
        pv["source"]["commit"],
        git(&sb.repo, &["rev-parse", "count-v1^{commit}"])
    );
}

#[test]
fn a_history_from_before_the_catalogue_still_reads() {
    let old = json!({
        "type": "run_started",
        "plan_hash": "0".repeat(64),
        "engine_version": "0.1.0",
        "executor": "local",
        "bindings": {},
        "pipeline": "rnaseq"
    });
    let e: core_types::event::Event = serde_json::from_value(old.clone()).unwrap();
    let core_types::event::Event::RunStarted {
        pipeline_version, ..
    } = &e
    else {
        panic!("{e:?}")
    };
    assert_eq!(*pipeline_version, None);
    assert_eq!(serde_json::to_value(&e).unwrap(), old);
}

// ---- Through elrio serve ----

struct Server {
    child: Child,
    addr: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Sandbox {
    fn serve(&self, extra: &[&str]) -> Server {
        let mut args = vec!["serve", "--listen", "127.0.0.1:0"];
        args.extend_from_slice(extra);
        let mut child = self
            .cmd(&args)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stderr.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let addr = line
            .trim()
            .strip_prefix("elrio serve: listening on http://")
            .unwrap_or_else(|| panic!("unexpected first line: {line:?}"))
            .to_owned();
        Server { child, addr }
    }
}

impl Server {
    fn get(&self, path: &str) -> (u16, Value) {
        let mut s = TcpStream::connect(&self.addr).unwrap();
        write!(
            s,
            "GET {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
            self.addr
        )
        .unwrap();
        let mut raw = String::new();
        s.read_to_string(&mut raw).unwrap();
        let status = raw.split(' ').nth(1).unwrap().parse().unwrap();
        let body = raw.split_once("\r\n\r\n").unwrap().1;
        // Small answers here are sent whole or in one chunk.
        let body = body
            .lines()
            .find(|l| l.starts_with('[') || l.starts_with('{'))
            .unwrap_or("null");
        (status, serde_json::from_str(body).unwrap())
    }
}

#[test]
fn the_api_lists_the_catalogue_with_versions() {
    let sb = Sandbox::new();
    assert!(sb.add(&sb.source("count-v1"), "1.0").status.success());
    assert!(sb.add("./pipelines/count", "local").status.success());
    let server = sb.serve(&[]);
    let (status, listed) = server.get("/api/v1/pipelines");
    assert_eq!(status, 200);
    assert_eq!(listed, sb.json(&["pipelines", "--json"]));
    assert_eq!(listed[0]["versions"].as_array().unwrap().len(), 2);
    // A preview names the version it would run.
    drop(server);
    let server = sb.serve(&["--allow-launch"]);
    let body = json!({
        "pipeline": "count@local",
        "options": {
            "samplesheet": sb.path("data/samples.csv").to_str().unwrap(),
            "header": sb.path("data/words.txt").to_str().unwrap()
        }
    })
    .to_string();
    let mut s = TcpStream::connect(&server.addr).unwrap();
    write!(
        s,
        "POST /api/v1/launches/preview HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        server.addr,
        body.len()
    )
    .unwrap();
    let mut raw = String::new();
    s.read_to_string(&mut raw).unwrap();
    assert!(raw.contains("\"version\":\"local\""), "{raw}");
}

/// The edge from `from` to `to` in a version's graph.
fn edge<'a>(view: &'a Value, from: &str, to: &str) -> &'a Value {
    view["graph"]["edges"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["from"] == from && e["to"] == to)
        .unwrap_or_else(|| panic!("no edge from {from} to {to}: {view:#}"))
}

#[test]
fn the_api_gives_a_pipelines_graph() {
    let sb = Sandbox::new();
    assert!(sb.add("./pipelines/count", "1.0").status.success());
    let server = sb.serve(&[]);
    let (status, view) = server.get("/api/v1/pipelines/count/1.0");
    assert_eq!(status, 200, "{view:#}");
    assert_eq!(view["name"], "count");
    assert_eq!(view["version"], "1.0");
    assert_eq!(view["default"], true);
    // The version as the catalogue lists it, with its graph.
    let listed = sb.json(&["pipelines", "--json"]);
    assert_eq!(view["options"], listed[0]["versions"][0]["options"]);
    assert_eq!(view["tree"], listed[0]["versions"][0]["tree"]);
    // When it was added, and by whom: here the person at the command line.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    let ago = now.as_millis() as i64 - view["added_ms"].as_i64().unwrap();
    assert!((0..3_600_000).contains(&ago), "{view:#}");
    assert_eq!(view["added_by"], json!({"type": "operator"}));
    // What a step runs; an input runs nothing.
    let node = |i: usize| &view["graph"]["nodes"][i];
    let command = node(2)["commands"][0]["command"].as_str().unwrap();
    assert!(command.contains("{outputs."), "{view:#}");
    assert!(node(0).get("commands").is_none(), "{view:#}");
    let nodes: Vec<&str> = view["graph"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        nodes,
        [
            "inputs.header",
            "tables.samples",
            "steps.count",
            "steps.report"
        ]
    );
    let rows = edge(&view, "tables.samples", "steps.count");
    assert_eq!(rows["kind"], "rows");
    assert_eq!(rows["inputs"], json!(["src"]));
    let gather = edge(&view, "steps.count", "steps.report");
    assert_eq!(gather["kind"], "all_rows");
    assert_eq!(gather["inputs"], json!(["counts"]));
    // `default` picks the default version.
    let (status, by_default) = server.get("/api/v1/pipelines/count/default");
    assert_eq!(status, 200);
    assert_eq!(by_default, view);
}

#[test]
fn an_unknown_pipeline_version_is_not_found() {
    let sb = Sandbox::new();
    assert!(sb.add("./pipelines/count", "1.0").status.success());
    let server = sb.serve(&[]);
    for path in ["/api/v1/pipelines/count/9.9", "/api/v1/pipelines/nope/1.0"] {
        let (status, answer) = server.get(path);
        assert_eq!(status, 404, "{path}: {answer:#}");
        assert!(
            answer["error"].as_str().is_some_and(|e| !e.is_empty()),
            "{answer:#}"
        );
    }
}

#[test]
fn a_version_is_added_through_serve_only_when_allowed() {
    let sb = Sandbox::new();
    let server = sb.serve(&[]);
    let api = format!("http://{}", server.addr);
    let out = sb.elrio(&[
        "pipelines",
        "add",
        "count",
        &sb.source("count-v1"),
        "--version",
        "1.0",
        "--api",
        &api,
    ]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        stderr(&out).contains("adding pipelines is off"),
        "{}",
        stderr(&out)
    );
    assert_eq!(sb.json(&["pipelines", "--json"]), json!([]));
}

#[test]
fn serve_fetches_and_checks_a_version_as_add_does() {
    let sb = Sandbox::new();
    let server = sb.serve(&["--allow-catalogue"]);
    let api = format!("http://{}", server.addr);
    let added = sb.ok(&[
        "pipelines",
        "add",
        "count",
        &sb.source("count-v1"),
        "--version",
        "1.0",
        "--api",
        &api,
    ]);
    assert!(added.contains("added count 1.0"), "{added}");
    let v = &sb.json(&["pipelines", "--json"])[0]["versions"][0];
    assert_eq!(
        v["source"]["commit"],
        git(&sb.repo, &["rev-parse", "count-v1^{commit}"])
    );
    // A version that does not load is refused there too.
    std::fs::write(sb.repo.join("count/pipeline.json"), "{ broken").unwrap();
    git(&sb.repo, &["commit", "-q", "-am", "break"]);
    git(&sb.repo, &["tag", "broken"]);
    let out = sb.elrio(&[
        "pipelines",
        "add",
        "count",
        &sb.source("broken"),
        "--version",
        "2.0",
        "--api",
        &api,
    ]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("parse"), "{}", stderr(&out));
    // So is one that could be added but never started.
    let mut spec: Value =
        serde_json::from_str(&git(&sb.repo, &["show", "count-v1:count/pipeline.json"])).unwrap();
    let (table, why) = wrong_tables().remove(0);
    spec["tables"] = json!({ "samples": table });
    std::fs::write(sb.repo.join("count/pipeline.json"), spec.to_string()).unwrap();
    git(&sb.repo, &["commit", "-q", "-am", "misspell"]);
    git(&sb.repo, &["tag", "misspelt"]);
    let source = sb.source("misspelt");
    let out = sb.elrio(&[
        "pipelines",
        "add",
        "count",
        &source,
        "--version",
        "2.0",
        "--api",
        &api,
    ]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains(why), "{}", stderr(&out));
}

#[test]
fn serve_refuses_a_local_folder_source() {
    let sb = Sandbox::new();
    let server = sb.serve(&["--allow-catalogue"]);
    let api = format!("http://{}", server.addr);
    let out = sb.elrio(&[
        "pipelines",
        "add",
        "count",
        sb.path("pipelines/count").to_str().unwrap(),
        "--version",
        "1.0",
        "--api",
        &api,
    ]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        stderr(&out).contains("only a git source"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn a_runs_graph_is_of_the_files_it_ran_with() {
    let sb = Sandbox::new();
    assert!(sb.add("./pipelines/count", "1.0").status.success());
    sb.run("count");
    // A run of the folder itself has one too, which later changes leave alone.
    sb.run("./pipelines/count");
    std::fs::remove_dir_all(sb.path("pipelines/count")).unwrap();
    let server = sb.serve(&[]);
    let (_, version) = server.get("/api/v1/pipelines/count/1.0");
    let (_, runs) = server.get("/api/v1/runs");
    let runs = runs.as_array().unwrap();
    assert_eq!(runs.len(), 2);
    for r in runs {
        let run = r["run_id"].as_str().unwrap();
        let (status, graph) = server.get(&format!("/api/v1/runs/{run}/graph"));
        assert_eq!(status, 200, "{graph}");
        assert_eq!(graph, version["graph"], "{}", r["number"]);
    }
}

#[test]
fn a_pipeline_that_names_a_step_twice_is_neither_run_nor_added() {
    let sb = Sandbox::new();
    let file = sb.path("pipelines/count/pipeline.json");
    let text = std::fs::read_to_string(&file).unwrap();
    // A copy of a step under a name that is already there, put first.
    let copy = r#""steps": { "report": { "env": { "process": {} },
        "command": { "argv": ["toytool"] }, "outputs": {} },"#;
    let twice = text.replacen(r#""steps": {"#, copy, 1);
    assert_ne!(twice, text);
    std::fs::write(&file, twice).unwrap();
    let says = r#""report" is there twice in "steps""#;
    for args in [
        &["run", "pipelines/count"][..],
        &[
            "pipelines",
            "add",
            "count",
            "pipelines/count",
            "--version",
            "9",
        ],
    ] {
        let out = sb.elrio(args);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success() && err.contains(says),
            "{args:?}: {err}"
        );
    }
    assert_eq!(sb.json(&["runs", "--json"]), json!([]));
}
