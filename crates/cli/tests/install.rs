//! One store per install (ARCHITECTURE.md §5.3), driven through the `elrio`
//! binary: each database has an install ID, writes it into the store it
//! first uses, and refuses a store that belongs to another install.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

/// A folder holding the toy pipeline, shared by the installs in a test.
struct Bench {
    dir: tempfile::TempDir,
}

/// One install's view: its database, its local root and, for S3, its bucket.
struct Install<'a> {
    bench: &'a Bench,
    db: String,
    store: PathBuf,
    cas: Option<String>,
}

impl Bench {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/toy");
        std::fs::create_dir_all(dir.path().join("data")).unwrap();
        for f in ["spec.json", "data/words.txt"] {
            std::fs::copy(fixture.join(f), dir.path().join(f)).unwrap();
        }
        Self { dir }
    }

    /// A new install (a fresh database) using the folder `store` here,
    /// with the pipeline `spec.json` names, `toy`, in its catalogue.
    fn install(&self, store: &str) -> Install<'_> {
        let install = self.database(store);
        install.ok(&["pipelines", "new", "toy"]);
        install
    }

    /// A fresh database, with nothing in it yet.
    fn database(&self, store: &str) -> Install<'_> {
        Install {
            bench: self,
            db: testkit::fresh_db(),
            store: self.dir.path().join(store),
            cas: None,
        }
    }
}

impl Install<'_> {
    /// The same database with another store.
    fn with_store(&self, store: &Path, cas: Option<&str>) -> Install<'_> {
        Install {
            bench: self.bench,
            db: self.db.clone(),
            store: store.to_owned(),
            cas: cas.map(str::to_owned),
        }
    }

    fn elrio(&self, args: &[&str]) -> Output {
        let mut c = Command::new(env!("CARGO_BIN_EXE_elrio"));
        c.args(["--store", self.store.to_str().unwrap(), "--db", &self.db]);
        if let Some(cas) = &self.cas {
            c.args(["--cas", cas]);
        }
        c.args(args)
            .current_dir(self.bench.dir.path())
            .env(
                "PATH",
                format!("{}:/bin:/usr/bin", testkit::toytool_path_var()),
            )
            .env("ELRIO_RUNTIME", "none")
            .env_remove("ELRIO_CAS")
            .env_remove("ELRIO_STORE")
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.elrio(args);
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// Runs `args`, expects exit code 2, and returns the error.
    fn refused(&self, args: &[&str]) -> String {
        let out = self.elrio(args);
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        assert_eq!(
            out.status.code(),
            Some(2),
            "{args:?} should be refused; stdout: {}; stderr: {stderr}",
            String::from_utf8_lossy(&out.stdout)
        );
        stderr
    }

    fn run(&self) -> Value {
        serde_json::from_str(&self.ok(&["--json", "run", "spec.json"])).unwrap()
    }

    /// The install ID, as `elrio store` shows it.
    fn id(&self) -> String {
        let shown = self.ok(&["store"]);
        let line = shown
            .lines()
            .find_map(|l| l.strip_prefix("install"))
            .unwrap_or_else(|| panic!("no install line in {shown}"));
        line.trim().to_owned()
    }

    /// The runs this install's history has started.
    fn runs_started(&self) -> usize {
        testkit::sql(
            &self.db,
            "SELECT count(*) FROM elrio_events WHERE kind = 'run_started'",
        )[0]
        .parse()
        .unwrap()
    }

    /// This install's history of claims and takeovers.
    fn install_events(&self) -> Vec<Value> {
        testkit::sql(
            &self.db,
            "SELECT payload::text FROM elrio_install_events ORDER BY seq",
        )
        .iter()
        .map(|p| serde_json::from_str(p).unwrap())
        .collect()
    }
}

/// The install ID written into a folder store.
fn marker(store: &Path) -> Option<String> {
    let bytes = std::fs::read(store.join("install.json")).ok()?;
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    Some(v["install"].as_str().unwrap().to_owned())
}

/// Every file under `dir`, with its size.
fn files(dir: &Path) -> BTreeSet<(PathBuf, u64)> {
    let mut out = BTreeSet::new();
    let mut todo = vec![dir.to_owned()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let meta = e.metadata().unwrap();
            if meta.is_dir() {
                todo.push(e.path());
            } else {
                out.insert((e.path(), meta.len()));
            }
        }
    }
    out
}

#[test]
fn a_database_from_before_install_ids_is_refused() {
    let bench = Bench::new();
    let old = bench.database("store");
    // As an older elrio left it: an event log, with no install ID.
    testkit::sql(
        &old.db,
        "CREATE TABLE elrio_events (seq BIGSERIAL PRIMARY KEY, run_id TEXT NOT NULL,
           ts_ms BIGINT NOT NULL, kind TEXT NOT NULL, payload JSONB NOT NULL)",
    );
    for args in [&["run", "spec.json"][..], &["runs"], &["db", "ping"]] {
        let err = old.refused(args);
        assert!(err.contains("before install IDs"), "{args:?}: {err}");
        assert!(err.contains("start a fresh one"), "{args:?}: {err}");
    }
    // Nothing was added to it, and nothing written to the store.
    assert_eq!(
        testkit::sql(
            &old.db,
            "SELECT count(*) FROM information_schema.tables
             WHERE table_schema = current_schema() AND table_name <> 'elrio_events'"
        ),
        ["0"]
    );
    assert!(!old.store.join("install.json").exists());
}

#[test]
fn a_database_numbered_by_project_is_refused() {
    let bench = Bench::new();
    let old = bench.database("store");
    // As elrio left it before numbers came from the pipeline: an install
    // ID, and runs numbered in projects.
    testkit::sql(
        &old.db,
        "CREATE TABLE elrio_events (seq BIGSERIAL PRIMARY KEY, run_id TEXT NOT NULL,
           ts_ms BIGINT NOT NULL, kind TEXT NOT NULL, payload JSONB NOT NULL);
         CREATE TABLE elrio_install (id TEXT PRIMARY KEY, created_ms BIGINT NOT NULL,
           one BOOLEAN NOT NULL DEFAULT TRUE UNIQUE CHECK (one));
         INSERT INTO elrio_install (id, created_ms) VALUES ('01JE0000000000000000000000', 0);
         CREATE TABLE elrio_run_numbers (project TEXT NOT NULL, number BIGINT NOT NULL,
           run_id TEXT NOT NULL, seq BIGINT NOT NULL)",
    );
    for args in [&["run", "spec.json"][..], &["runs"], &["db", "ping"]] {
        let err = old.refused(args);
        assert!(err.contains("made by an older elrio"), "{args:?}: {err}");
        assert!(err.contains("start a fresh one"), "{args:?}: {err}");
    }
    assert!(!old.store.join("install.json").exists());
}

/// A database with a run in it, as a release from before numbered
/// migrations left it.
fn before_migrations(bench: &Bench) -> Install<'_> {
    let old = bench.install("store");
    assert_eq!(old.run()["status"], "succeeded");
    testkit::sql(
        &old.db,
        "DROP TABLE elrio_schema_changes, elrio_version_images",
    );
    old
}

fn events(i: &Install<'_>) -> Vec<String> {
    testkit::sql(
        &i.db,
        "SELECT md5(string_agg(e::text, ',' ORDER BY seq)) FROM elrio_events e",
    )
}

#[test]
fn a_database_of_your_own_is_updated_only_when_told() {
    let bench = Bench::new();
    let old = before_migrations(&bench);
    let (id, history) = (
        testkit::sql(&old.db, "SELECT id FROM elrio_install"),
        events(&old),
    );
    for args in [&["runs"][..], &["run", "spec.json"], &["worker"]] {
        let err = old.refused(args);
        assert!(err.contains("elrio db migrate"), "{args:?}: {err}");
    }
    assert_eq!(
        old.ok(&["db", "migrate"]).trim(),
        "applied 1: all tables\napplied 2: the images of published versions"
    );
    assert_eq!(old.ok(&["db", "migrate"]).trim(), "already up to date");
    // The same install, with the same history.
    assert_eq!(testkit::sql(&old.db, "SELECT id FROM elrio_install"), id);
    assert_eq!(events(&old), history);
    assert_eq!(old.run()["status"], "succeeded");
}

#[test]
fn setting_up_a_server_updates_its_database() {
    let bench = Bench::new();
    let old = before_migrations(&bench);
    // The first thing a new server machine runs.
    old.ok(&[
        "accounts",
        "add",
        "sam@example.com",
        "--name",
        "Sam Okafor",
        "--role",
        "admin",
    ]);
    old.ok(&["runs"]);
}

#[test]
fn a_store_is_claimed_by_the_first_install_that_uses_it() {
    let bench = Bench::new();
    let first = bench.install("store");
    let id = first.id();
    assert_eq!(id.len(), 26, "{id}");
    // Looking does not claim.
    assert!(first.ok(&["store"]).contains("not claimed yet"));
    assert_eq!(marker(&first.store), None);

    let report = first.run();
    assert_eq!(report["status"], "succeeded", "{report}");
    assert_eq!(marker(&first.store).as_deref(), Some(id.as_str()));
    assert!(
        first.ok(&["store"]).contains("belongs to this install"),
        "{}",
        first.ok(&["store"])
    );
    let claimed = first.install_events();
    assert_eq!(claimed.len(), 1, "{claimed:?}");
    assert_eq!(claimed[0]["type"], "store_claimed");
    assert_eq!(claimed[0]["place"], "store");
    let location = std::fs::canonicalize(&first.store).unwrap();
    assert_eq!(claimed[0]["location"], location.to_str().unwrap());
    let history = first.ok(&["store", "history"]);
    assert!(history.contains("claimed store"), "{history}");

    // Using it again claims nothing more.
    assert_eq!(first.run()["status"], "succeeded");
    assert_eq!(first.install_events().len(), 1);
}

#[test]
fn a_store_that_belongs_to_another_install_is_refused() {
    let bench = Bench::new();
    let owner = bench.install("store");
    assert_eq!(owner.run()["status"], "succeeded");
    let owner_id = owner.id();
    let before = files(&owner.store);

    let other = bench.install("store");
    let err = other.refused(&["run", "spec.json"]);
    assert!(
        err.contains(&format!("belongs to another install ({owner_id})")),
        "{err}"
    );
    assert!(
        err.contains("point `--store` at a folder of your own"),
        "{err}"
    );
    assert_eq!(files(&owner.store), before, "nothing written to the store");
    assert_eq!(other.runs_started(), 0, "nothing started");
    assert!(other.install_events().is_empty());
    assert!(
        other
            .ok(&["store"])
            .contains(&format!("belongs to another install ({owner_id})"))
    );

    // The owner carries on.
    assert_eq!(owner.run()["status"], "succeeded");
}

#[test]
fn a_store_in_s3_that_belongs_to_another_install_is_refused() {
    if std::env::var_os("ELRIO_TEST_S3").is_none() {
        return; // run by CI's proof job, which sets ELRIO_TEST_S3
    }
    let base = std::env::var("ELRIO_TEST_S3_URL").unwrap_or_else(|_| "s3://elrio-test".into());
    let cas = format!("{}/{}", base.trim_end_matches('/'), ulid::Ulid::generate());
    let bench = Bench::new();
    let owner = bench.install("unused");
    let owner = owner.with_store(&bench.dir.path().join("cache-a"), Some(&cas));
    assert_eq!(owner.run()["status"], "succeeded");
    let owner_id = owner.id();
    assert_eq!(marker(&owner.store).as_deref(), Some(owner_id.as_str()));

    // Another install, on another machine (its own cache), same bucket.
    let other = bench.install("unused");
    let other = other.with_store(&bench.dir.path().join("cache-b"), Some(&cas));
    for args in [&["run", "spec.json"][..], &["worker", "--idle-exit", "1"]] {
        let err = other.refused(args);
        assert!(
            err.contains(&format!(
                "the store {cas} belongs to another install ({owner_id})"
            )),
            "{args:?}: {err}"
        );
        assert!(
            err.contains("point `--cas` at a store of your own"),
            "{err}"
        );
    }
    assert_eq!(marker(&other.store), None, "its cache was not claimed");
    assert_eq!(other.runs_started(), 0);
    assert!(other.install_events().is_empty());
    assert_eq!(owner.run()["status"], "succeeded");
}

#[test]
fn results_made_before_s3_was_turned_on_are_copied_before_it_is_used() {
    if std::env::var_os("ELRIO_TEST_S3").is_none() {
        return; // run by CI's proof job, which sets ELRIO_TEST_S3
    }
    let base = std::env::var("ELRIO_TEST_S3_URL").unwrap_or_else(|_| "s3://elrio-test".into());
    let cas = format!("{}/{}", base.trim_end_matches('/'), ulid::Ulid::generate());
    let bench = Bench::new();
    let laptop = bench.install("my store");
    let report = laptop.run();
    let run = report["run_id"].as_str().unwrap();
    let result = report["steps"]["count"]["outputs"]["out"].as_str().unwrap();
    let counted = laptop.ok(&["cat", result]);
    let before = files(&laptop.store);

    let with_s3 = laptop.with_store(&laptop.store, Some(&cas));
    // 0 GB of cache: opening it would delete every file.
    let err = with_s3.refused(&["--cache-max-gb", "0", "run", "spec.json"]);
    let folder = std::fs::canonicalize(&laptop.store).unwrap();
    let command = format!(
        "elrio --store '{}' --cas {cas} store copy-to-s3",
        folder.display()
    );
    assert!(err.contains(&command), "{err}");
    assert_eq!(files(&laptop.store), before, "files were deleted or added");
    assert_eq!(laptop.ok(&["cat", result]), counted);

    let said = with_s3.ok(&["store", "copy-to-s3"]);
    assert!(said.contains(&format!("to {cas}")), "{said}");
    assert_eq!(with_s3.run()["status"], "succeeded");
    assert!(
        with_s3
            .ok(&["store", "copy-to-s3"])
            .contains("Nothing to copy")
    );

    // S3 alone has the earlier run's result and log.
    let elsewhere = laptop.with_store(&bench.dir.path().join("another-machine"), Some(&cas));
    assert_eq!(elsewhere.ok(&["cat", result]), counted);
    elsewhere.ok(&["logs", "count", "--run", run]);
}

#[test]
fn every_command_that_opens_the_store_checks_whose_it_is() {
    let bench = Bench::new();
    let owner = bench.install("store");
    let report = owner.run();
    let run = report["run_id"].as_str().unwrap().to_owned();
    let blob = report["steps"]["count"]["outputs"]["out"]
        .as_str()
        .unwrap()
        .to_owned();
    let owner_id = owner.id();
    let before = files(&owner.store);

    let other = bench.install("store");
    let commands: [&[&str]; 13] = [
        &["plan", "spec.json"],
        &["run", "spec.json"],
        &["worker", "--idle-exit", "1"],
        &["status", "--run", &run],
        &["watch", &run],
        &["logs", "count", "--run", &run],
        &["provenance", &blob],
        &["compare", &run, &run],
        &["cat", &blob],
        &["runs"],
        &["projects"],
        &["pipelines", "add", "toy", ".", "--version", "1.0"],
        &["serve", "--listen", "127.0.0.1:0"],
    ];
    for args in commands {
        let err = other.refused(args);
        assert!(
            err.contains(&format!("belongs to another install ({owner_id})")),
            "{args:?}: {err}"
        );
    }
    assert_eq!(files(&owner.store), before, "nothing written to the store");
    assert_eq!(other.runs_started(), 0);
}

#[test]
fn a_store_from_before_install_ids_is_refused() {
    let bench = Bench::new();
    let install = bench.install("store");
    // As an older elrio left it: a run's file, and no install ID.
    let old = install.store.join("runs/01JD0000000000000000000000/ab/cd");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("abcd"), b"an old result").unwrap();

    let err = install.refused(&["run", "spec.json"]);
    assert!(err.contains("holds files from before install IDs"), "{err}");
    assert!(err.contains("elrio store take-over --from none"), "{err}");
    assert_eq!(marker(&install.store), None);
    assert_eq!(install.runs_started(), 0);
    assert!(
        install
            .ok(&["store"])
            .contains("holds files from before install IDs")
    );

    // Taken over on purpose, it is this install's.
    install.ok(&["store", "take-over", "--from", "none"]);
    assert_eq!(marker(&install.store), Some(install.id()));
    let events = install.install_events();
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["type"], "store_taken_over");
    assert!(
        events[0].get("from").is_none_or(Value::is_null),
        "{events:?}"
    );
    assert_eq!(install.run()["status"], "succeeded");
}

#[test]
fn taking_over_a_store_is_recorded_in_the_history() {
    let bench = Bench::new();
    let lost = bench.install("store");
    assert_eq!(lost.run()["status"], "succeeded");
    let lost_id = lost.id();

    // The database was lost and made again: a new install, the old store.
    let new = bench.install("store");
    let new_id = new.id();
    assert_ne!(new_id, lost_id);
    new.refused(&["run", "spec.json"]);

    // Naming the wrong install, or none, changes nothing.
    let wrong = ulid::Ulid::generate().to_string();
    for from in [wrong.as_str(), "none"] {
        let err = new.refused(&["store", "take-over", "--from", from]);
        assert!(
            err.contains(&format!("belongs to install {lost_id}")),
            "{from}: {err}"
        );
        assert_eq!(marker(&new.store).as_deref(), Some(lost_id.as_str()));
        assert!(new.install_events().is_empty());
    }

    let said = new.ok(&["store", "take-over", "--from", &lost_id]);
    assert!(said.contains(&format!("from install {lost_id}")), "{said}");
    assert_eq!(marker(&new.store).as_deref(), Some(new_id.as_str()));
    let events = new.install_events();
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["type"], "store_taken_over");
    assert_eq!(events[0]["place"], "store");
    assert_eq!(events[0]["from"], lost_id.as_str());
    assert_eq!(events[0]["by"]["type"], "operator", "{events:?}");
    let history = new.ok(&["store", "history"]);
    assert!(
        history.contains(&format!("from install {lost_id}")),
        "{history}"
    );

    // The new install runs; the old one is now refused.
    assert_eq!(new.run()["status"], "succeeded");
    let err = lost.refused(&["run", "spec.json"]);
    assert!(
        err.contains(&format!("belongs to another install ({new_id})")),
        "{err}"
    );
    // Taking it over again has nothing to do.
    let again = new.ok(&["store", "take-over", "--from", &lost_id]);
    assert!(again.contains("already belongs to this install"), "{again}");
    assert_eq!(new.install_events().len(), 1);
}

#[test]
fn the_install_id_changes_no_fingerprint() {
    let golden = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/toy/plan_hash.txt"),
    )
    .unwrap();
    let bench = Bench::new();
    let a = bench.install("store-a");
    let b = bench.install("store-b");
    assert_ne!(a.id(), b.id());
    for install in [&a, &b] {
        assert_eq!(install.ok(&["plan", "spec.json"]).trim(), golden.trim());
    }
    let (ra, rb) = (a.run(), b.run());
    assert_eq!(ra["plan_hash"], rb["plan_hash"]);
    assert_eq!(
        ra["steps"]["count"]["task_hash"], rb["steps"]["count"]["task_hash"],
        "{ra}"
    );
}
