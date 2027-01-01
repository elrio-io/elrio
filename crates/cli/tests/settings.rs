//! Choosing a pipeline's settings when a run starts (ARCHITECTURE.md §4.6),
//! in a terminal and through the API.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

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

/// A copy of the toy fixture, with its `pipelines/` folder, and its own
/// database and store.
struct Sandbox {
    dir: tempfile::TempDir,
    db: String,
}

impl Sandbox {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        copy_dir(&repo_root().join("tests/fixtures/toy"), dir.path());
        let sb = Self {
            dir,
            db: testkit::fresh_db(),
        };
        let out = sb.elrio(&[
            "pipelines",
            "add",
            "count",
            "./pipelines/count",
            "--version",
            "1.0",
        ]);
        assert!(out.status.success(), "{}", stderr(&out));
        sb
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    /// Writes `pipelines/<name>`, naming the pipeline `name`, and adds that
    /// pipeline (with no versions) to the catalogue, so the folder can be
    /// run directly as a draft.
    fn write_pipeline(&self, name: &str, spec: &Value) {
        let mut spec = spec.clone();
        spec["pipeline"] = json!(name);
        let dir = self.path(&format!("pipelines/{name}"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("pipeline.json"),
            serde_json::to_vec_pretty(&spec).unwrap(),
        )
        .unwrap();
        let out = self.elrio(&["pipelines", "new", name]);
        assert!(out.status.success(), "{}", stderr(&out));
    }

    fn elrio(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_elrio"))
            .args([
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
            )
            .output()
            .unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        let out = self.elrio(args);
        assert!(
            !out.stdout.is_empty(),
            "stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Repeats a file, in capitals unless `loud` is no, and adds a note if there
/// is one.
fn shout() -> Value {
    let step = |argv: Value, inputs: Value| {
        json!({
            "env": { "process": {} },
            "command": { "argv": argv },
            "inputs": inputs,
            "outputs": { "out": { "path": "out.txt" } }
        })
    };
    let mut upper = step(
        json!(["toytool", "case", "upper", "{inputs.w}", "{outputs.out}"]),
        json!({ "w": { "from": "inputs.words" } }),
    );
    upper["when"] = json!({ "setting": "loud", "equals": true });
    let mut repeat = step(
        json!([
            "toytool",
            "repeat",
            "{inputs.w}",
            "{params.times}",
            "{outputs.out}"
        ]),
        json!({ "w": { "from": "steps.upper.outputs.out", "otherwise": "inputs.words" } }),
    );
    repeat["params"] = json!({ "times": "{settings.times}" });
    json!({
        "scheme": 1,
        "pipeline": "shout",
        "inputs": { "words": {}, "note": { "optional": true, "description": "What to add." } },
        "settings": {
            "loud": { "type": "yes_no", "default": true, "description": "Use capitals." },
            "times": { "type": "number", "default": 1, "min": 1, "max": 9 },
            "file_format": { "type": "choice", "choices": ["long", "short"], "default": "long" }
        },
        "steps": {
            "upper": upper,
            "repeat": repeat,
            "signed": step(
                json!(["toytool", "concat", "{outputs.out}", "{inputs.r}", "{inputs.note}"]),
                json!({
                    "r": { "from": "steps.repeat.outputs.out" },
                    "note": { "from": "inputs.note", "optional": true }
                }),
            )
        }
    })
}

/// A catalogue with `shout`, and the file it repeats.
fn with_shout() -> Sandbox {
    let sb = Sandbox::new();
    std::fs::write(sb.path("hi.txt"), "hi\n").unwrap();
    std::fs::write(sb.path("note.txt"), "me\n").unwrap();
    sb.write_pipeline("shout", &shout());
    let out = sb.add("1.0");
    assert!(out.status.success(), "{}", stderr(&out));
    sb
}

impl Sandbox {
    fn add(&self, version: &str) -> Output {
        self.elrio(&[
            "pipelines",
            "add",
            "shout",
            "./pipelines/shout",
            "--version",
            version,
        ])
    }

    fn shout(&self, extra: &[&str]) -> Output {
        let mut args = vec!["run", "shout", "--words", "hi.txt"];
        args.extend(extra);
        let out = self.elrio(&args);
        assert!(out.status.success(), "{}", stderr(&out));
        out
    }

    fn result(&self, run: &str, step: &str) -> String {
        let dir = self.path(&format!("export-{run}"));
        let out = self.elrio(&["export", run, dir.to_str().unwrap(), "--all"]);
        assert!(out.status.success(), "{}", stderr(&out));
        let mut found = Vec::new();
        let mut folders = vec![dir];
        while let Some(d) = folders.pop() {
            for e in std::fs::read_dir(d).unwrap() {
                let e = e.unwrap().path();
                match e.is_dir() {
                    true => folders.push(e),
                    false if e.to_str().unwrap().contains(step) => found.push(e),
                    false => {}
                }
            }
        }
        assert_eq!(found.len(), 1, "{found:?}");
        std::fs::read_to_string(&found[0]).unwrap()
    }
}

#[test]
fn a_run_does_what_was_chosen_and_its_history_says_so() {
    let sb = with_shout();
    sb.shout(&[]);
    sb.shout(&["--loud", "no", "--times", "3", "--note", "note.txt"]);
    assert_eq!(sb.result("SHOUT-1", "signed"), "HI\n");
    assert_eq!(sb.result("SHOUT-2", "signed"), "hi\nhi\nhi\nme\n");

    let status = sb.json(&["--json", "status", "--run", "SHOUT-2"]);
    assert_eq!(
        status["settings"],
        json!({
            "file_format": { "value": "long", "default": "long" },
            "loud": { "value": false, "default": true },
            "times": { "value": 3, "default": 1 }
        })
    );
    assert_eq!(status["left_out"], json!({ "upper": "loud is no" }));
    let words = stdout(&sb.elrio(&["status", "--run", "SHOUT-2"]));
    assert!(words.contains("\n  loud: no (default yes)\n"), "{words}");
    assert!(words.contains("\n  file_format: long\n"), "{words}");
    assert!(
        words.contains("upper                left out: loud is no"),
        "{words}"
    );

    let compared = stdout(&sb.elrio(&["compare", "SHOUT-1", "SHOUT-2"]));
    assert!(
        compared.contains("  setting loud: yes → no\n"),
        "{compared}"
    );
    assert!(compared.contains("  setting times: 1 → 3\n"), "{compared}");
    assert!(!compared.contains("file_format"), "{compared}");
    let report = sb.json(&["--json", "compare", "SHOUT-1", "SHOUT-2"]);
    assert_eq!(report["steps"]["upper"]["status"], "only_in_a");
}

#[test]
fn help_and_the_list_of_pipelines_say_what_can_be_chosen() {
    let sb = with_shout();
    let help = stdout(&sb.elrio(&["run", "shout", "--help"]));
    for said in [
        "--loud <yes|no>",
        "Use capitals. (default yes)",
        "--times <NUMBER>",
        "--file-format <long|short>",
        "may be left out",
    ] {
        assert!(help.contains(said), "{said}: {help}");
    }
    let listed = stdout(&sb.elrio(&["pipelines"]));
    assert!(listed.contains("--loud <yes|no>"), "{listed}");
    assert!(listed.contains("setting, default yes"), "{listed}");
}

#[test]
fn wrong_choices_are_all_listed_before_anything_runs() {
    let sb = with_shout();
    let out = sb.elrio(&[
        "run", "shout", "--words", "gone.txt", "--loud", "loudly", "--times", "-3",
    ]);
    assert_eq!(out.status.code(), Some(2));
    let said = stderr(&out);
    for wrong in [
        "3 problems",
        "loud must be yes or no, not \"loudly\"",
        "times must be a whole number from 1 to 9, not \"-3\"",
        "gone.txt cannot be found",
    ] {
        assert!(said.contains(wrong), "{wrong}: {said}");
    }
    let out = sb.elrio(&["run", "shout", "--words", "hi.txt", "--lowd", "no"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("--loud <yes|no>"), "{}", stderr(&out));
    assert_eq!(sb.json(&["--json", "runs"]).as_array().unwrap().len(), 0);
}

#[test]
fn a_plan_says_which_steps_the_settings_leave_out() {
    let sb = with_shout();
    let args = ["plan", "shout", "--words", "hi.txt", "--loud", "no"];
    let said = stdout(&sb.elrio(&args));
    assert!(said.contains("\n  loud: no (default yes)\n"), "{said}");
    assert!(
        said.contains("upper                left out: loud is no"),
        "{said}"
    );
    let mut json = vec!["--json"];
    json.extend(args);
    let plan = sb.json(&json);
    assert_eq!(plan["steps"], json!(["repeat", "signed"]));
    assert_eq!(plan["left_out"], json!({ "upper": "loud is no" }));
}

#[test]
fn another_setting_keeps_the_steps_that_do_not_use_it() {
    let sb = with_shout();
    sb.shout(&[]);
    let out = sb.shout(&["--times", "2", "--reuse-from", "SHOUT-1"]);
    let said = stderr(&out);
    assert!(
        said.contains("warning: times is 2, and was 1 in SHOUT-1"),
        "{said}"
    );
    let status = sb.json(&["--json", "status", "--run", "SHOUT-2"]);
    let reused = status["reused_from"].as_object().unwrap();
    assert_eq!(reused.keys().collect::<Vec<_>>(), ["upper"]);
    // The same settings are no news.
    let out = sb.shout(&["--times", "2", "--reuse-from", "SHOUT-2"]);
    assert!(!stderr(&out).contains("times"), "{}", stderr(&out));
}

#[test]
fn a_version_whose_settings_are_wrong_is_not_added() {
    let sb = with_shout();
    for (at, value, why) in [
        (
            "/settings/times/default",
            json!(10),
            "setting times: its default must be a whole number from 1 to 9, not 10",
        ),
        ("/settings/loud/type", json!("yes"), "unknown variant `yes`"),
        (
            "/steps/upper/when/setting",
            json!("lowd"),
            "step upper: when: there is no setting lowd",
        ),
        (
            "/steps/upper/when",
            json!({ "settng": "loud", "equals": true }),
            "unknown field `settng`",
        ),
        (
            "/settings",
            json!({ "words": { "type": "text" } }),
            "--words clashes with the option for words; rename the setting",
        ),
        (
            "/settings",
            json!({ "resume": { "type": "text" } }),
            "--resume clashes with elrio's own option --resume; rename the setting",
        ),
    ] {
        let mut spec = shout();
        *spec.pointer_mut(at).unwrap() = value;
        if at == "/settings" {
            spec["steps"]["upper"]
                .as_object_mut()
                .unwrap()
                .remove("when");
            spec["steps"]["repeat"]
                .as_object_mut()
                .unwrap()
                .remove("params");
        }
        let file = sb.path("pipelines/shout/pipeline.json");
        std::fs::write(file, spec.to_string()).unwrap();
        let out = sb.add("2.0");
        assert!(!out.status.success(), "{why}");
        assert!(stderr(&out).contains(why), "{why}: {}", stderr(&out));
    }
}
