//! Values in a step's command (ARCHITECTURE.md §4.1): each is one argument,
//! whatever it contains.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use core_types::event::RunStatus;
use core_types::exec::{CancellationToken, NoImages, NoRemote};
use core_types::plan::Lockfile;
use core_types::spec::Spec;
use engine::resolve::{Launch, ResolveOptions, resolve_launch};
use engine::run::{Engine, RunReport};
use engine::settings::wrong_settings;
use executor_local::ProcessExecutor;
use serde_json::{Value, json};

/// What people call samples and variants, and what a shell would do with it
/// as part of a script.
const TEXTS: [&str; 13] = [
    "day 3",
    "#3",
    "c.76A>T",
    "HLA-A*02:01",
    "5'UTR",
    "Control (24 h)",
    "R&D; \"b\" | c",
    "a  *  b; echo no",
    "$HOME {key} \\",
    "C:\\new",
    "END",
    "",
    "-0.5",
];

struct Env {
    dir: tempfile::TempDir,
    engine: Engine,
}

impl Env {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = testkit::fresh_db();
        let path = format!("{}:/bin:/usr/bin", testkit::toytool_path_var());
        let ex = Arc::new(ProcessExecutor::new(path));
        let engine = common::open_local(&dir.path().join("store"), &db, ex, 4)
            .await
            .unwrap();
        let env = Self { dir, engine };
        env.write("a b.txt", "reads\n");
        env
    }

    fn write(&self, name: &str, content: &str) {
        std::fs::write(self.dir.path().join(name), content).unwrap();
    }

    fn lock(&self, spec: &Value, settings: &Value) -> Result<Lockfile, String> {
        let spec: Spec = serde_json::from_value(spec.clone()).unwrap();
        let launch = Launch {
            settings: serde_json::from_value(settings.clone()).unwrap(),
            base: self.dir.path().to_owned(),
            ..Launch::default()
        };
        let opts = ResolveOptions {
            spec_dir: self.dir.path(),
            images: &NoImages,
            normalisers: &[],
            remote: &NoRemote,
        };
        let lock = resolve_launch(&spec, opts, &launch).map_err(|e| e.to_string());
        lock.map(common::named)
    }

    async fn run(&self, spec: &Value, settings: &Value) -> RunReport {
        let lock = self.lock(spec, settings).unwrap();
        let cancel = CancellationToken::new();
        let r = self.engine.run(&lock, cancel).await.unwrap();
        assert_eq!(r.status, RunStatus::Succeeded, "{r:#?}");
        r
    }

    fn output(&self, r: &RunReport, step: &str) -> String {
        let d = r.steps[&step.parse().unwrap()].outputs[&"out".parse().unwrap()];
        let store = cas::LocalStore::open(self.dir.path().join("store"))
            .unwrap()
            .with_scope(cas::Scope::Run(r.run_id));
        std::fs::read_to_string(store.blob_path(&d)).unwrap()
    }
}

/// A samplesheet with one row for each of `texts`: S0, S1, …
fn sheet(texts: &[&str]) -> String {
    let rows = texts.iter().enumerate();
    let rows = rows.map(|(i, t)| format!("S{i},\"{}\",a b.txt\n", t.replace('"', "\"\"")));
    format!("sample,label,reads\n{}", rows.collect::<String>())
}

/// A step over the samples that writes each argument it gets in `<…>`.
fn step(args: &str) -> Value {
    json!({
        "for_each": "samples",
        "env": { "process": {} },
        "command": { "script": format!("printf '<%s>' {args} > {{outputs.out}}") },
        "outputs": { "out": { "path": "out.txt" } }
    })
}

fn pipeline(steps: Value) -> Value {
    json!({
        "scheme": 1,
        "tables": { "samples": { "path": "samples.csv", "key": "sample", "files": ["reads"] } },
        "steps": steps
    })
}

#[tokio::test]
async fn a_samplesheets_text_is_one_argument_whatever_it_contains() {
    let env = Env::new().await;
    env.write("samples.csv", &sheet(&TEXTS));
    let mut param = step("--l={params.l} --min 20");
    param["params"] = json!({ "l": "{row.label}" });
    let mut made = step("x");
    made.as_object_mut().unwrap().remove("for_each");
    made["inputs"] = json!({ "s": { "from": "tables.samples" } });
    made["command"]["script"] = json!("cat {inputs.s} > {outputs.out}");
    made["outputs"]["out"] = json!({
        "path": "made.csv", "table": { "key": "sample", "values": ["label", "reads"] }
    });
    let mut later = step("{row.label} {key}");
    later["for_each"] = json!("steps.made.outputs.out");
    let mut named = step("{inputs.r} \"$(cat {inputs.r})\"");
    named["inputs"] =
        json!({ "r": { "from": "row.reads", "stage_as": "reads {row.sample}/{i}'b.txt" } });
    let argv = json!({
        "for_each": "samples",
        "env": { "process": {} },
        "command": { "argv": ["sh", "-c", "printf '<%s>' \"$2\" > \"$1\"", "sh", "{outputs.out}", "{row.label}"] },
        "outputs": { "out": { "path": "out.txt" } }
    });
    let mut lines = step("x");
    lines["command"]["script"] =
        json!("cat <<END > {outputs.out}\n{row.label}\n{key} \"{row.label}\"\nEND\n");
    let mut awk = step("x");
    awk["command"]["script"] = json!(
        "echo x | LABEL={row.label} awk '{{ print $1, ENVIRON[\"LABEL\"] }}' > {outputs.out}"
    );
    let spec = pipeline(json!({
        "row": step("--l {row.label} \"a {row.label}\" --min 20"),
        "lines": lines, "awk": awk,
        "param": param, "made": made, "later": later, "named": named, "argv": argv
    }));
    let r = env.run(&spec, &json!({})).await;
    for (i, t) in TEXTS.iter().enumerate() {
        let got = |step: &str| env.output(&r, &format!("{step}[S{i}]"));
        assert_eq!(got("row"), format!("<--l><{t}><a {t}><--min><20>"));
        assert_eq!(got("param"), format!("<--l={t}><--min><20>"));
        assert_eq!(got("lines"), format!("{t}\nS{i} \"{t}\"\n"));
        assert_eq!(got("awk"), format!("x {t}\n"));
        assert_eq!(got("later"), format!("<{t}><S{i}>"));
        assert_eq!(got("argv"), format!("<{t}>"));
        assert_eq!(got("named"), format!("<in/reads S{i}/0'b.txt><reads>"));
    }
}

#[tokio::test]
async fn a_list_and_options_are_an_argument_for_each_word() {
    let env = Env::new().await;
    env.write("samples.csv", &sheet(&["c.76A>T"]));
    let mut s = step("{params.chroms} {settings.extra} {settings.label} x{settings.size}");
    s["params"] = json!({ "chroms": ["chr 1", "{row.label}"] });
    let mut spec = pipeline(json!({ "s": s }));
    spec["settings"] = json!({
        "extra": { "type": "options", "default": "" },
        "label": { "type": "text", "default": "5'UTR" },
        "size": { "type": "number", "default": 4 }
    });
    let r = env.run(&spec, &json!({})).await;
    assert_eq!(env.output(&r, "s[S0]"), "<chr 1><c.76A>T><5'UTR><x4>");
    let chosen = json!({ "extra": "--gzip --name 'a b' *", "label": "" });
    let r = env.run(&spec, &chosen).await;
    assert_eq!(
        env.output(&r, "s[S0]"),
        "<chr 1><c.76A>T><--gzip><--name><a b><*><><x4>"
    );
}

#[tokio::test]
async fn a_samplesheets_text_cannot_be_an_option() {
    let env = Env::new().await;
    let refused = |label: &str, args: &str, params: Value| {
        env.write("samples.csv", &sheet(&[label]));
        let mut s = step(args);
        s["params"] = params;
        env.lock(&pipeline(json!({ "s": s })), &json!({})).err()
    };
    for (label, args, params) in [
        ("-Ix", "{row.label}", json!({})),
        ("--exec=x", "\"{row.label}\"", json!({})),
        ("-Ix", "{params.p}", json!({ "p": "{row.label}" })),
        ("-Ix", "{params.p}", json!({ "p": ["{row.label}"] })),
        ("", "{row.label}-Ix", json!({})),
        ("-", "{row.label}{key}", json!({})),
        ("x", "{params.p}-{row.label}", json!({ "p": "" })),
        ("--exec=x", "{params.p}{row.label}", json!({ "p": [] })),
        ("Ix", "{params.p}{row.label}", json!({ "p": ["a", "-"] })),
        ("-", "{row.label}{params.p}", json!({ "p": ["Ix", "b"] })),
    ] {
        let why = refused(label, args, params).unwrap_or_default();
        assert!(
            why.contains("could take it as an option"),
            "{label} {args}: {why:?}"
        );
    }
    // The pipeline's own options, and what is no option.
    for (label, args, params) in [
        ("x", "-{row.label} --n={row.label}", json!({})),
        ("x", "{params.p} {row.label}", json!({ "p": "--gzip" })),
        (
            "x",
            "{params.p}",
            json!({ "p": ["-a", "-b", "{row.label}"] }),
        ),
        ("-Ix", "--n={row.label}", json!({})),
        ("-0.5", "{row.label}", json!({})),
        ("-", "{row.label}", json!({})),
    ] {
        assert_eq!(refused(label, args, params), None, "{label} {args}");
    }
}

#[test]
fn text_is_refused_where_it_cannot_be_an_argument() {
    let wrong = |args: &str, params: Value| {
        let mut s = step(args);
        s["params"] = params;
        let mut spec = pipeline(json!({ "s": s }));
        spec["tables"]["samples"]["accepts"] = json!({ "sex": ["f", "m"] });
        spec["settings"] = json!({
            "size": { "type": "number", "default": 4 },
            "label": { "type": "text", "default": "" },
            "extra": { "type": "options", "default": "" },
            "width": { "type": "choice", "choices": ["broad", "very broad"] },
            "way": { "type": "choice", "choices": ["up", "down"] }
        });
        wrong_settings(&serde_json::from_value(spec).unwrap()).unwrap_or_default()
    };
    for (args, params, why) in [
        (
            "'{row.label}'",
            json!({}),
            "step s: {row.label} can hold any text, so it can't be in single quotes",
        ),
        (
            "'{settings.label}'",
            json!({}),
            "{settings.label} can hold any text",
        ),
        (
            "'{params.p}'",
            json!({ "p": "a {row.label}" }),
            "{params.p} can hold any text",
        ),
        (
            "$(( {row.label} ))",
            json!({}),
            "{row.label} can hold any text, so it can't be in ((…))",
        ),
        (
            "<<'E'\n{row.label}\nE\n",
            json!({}),
            "{row.label} can hold any text",
        ),
        ("${row.label}", json!({}), "{row.label} can't follow a $"),
        (
            "$(( {params.p} ))",
            json!({ "p": "a b" }),
            "{params.p} is \"a b\"",
        ),
        (
            "'{settings.extra}'",
            json!({}),
            "{settings.extra} can hold options",
        ),
        (
            "{params.p}",
            json!({ "p": "-a {settings.extra}" }),
            "{settings.extra} holds options",
        ),
        (
            "<<'E'\n{settings.width}\nE\n",
            json!({}),
            "{settings.width} can hold a value with more than letters and digits",
        ),
        (
            "${{v:-{params.p}}}",
            json!({ "p": "{settings.width}" }),
            "or ${…}",
        ),
        ("[[ {row.label} -gt 5 ]]", json!({}), "can't be in [[ … ]]"),
        (
            "$([[ \"{row.label}\" == a ]])",
            json!({}),
            "can't be in [[ … ]]",
        ),
        ("; (( {row.label} > 5 ))", json!({}), "can't be in ((…))"),
        ("$[ {row.label} ]", json!({}), "can't be in ((…))"),
        (
            "${{v:-{row.label}}}",
            json!({}),
            "can't be in ((…)) or ${…}",
        ),
        ("\"${{v:-\"{row.label}\"}}\"", json!({}), "or ${…}"),
        (
            "<<END\n$(echo {row.label})\nEND\n",
            json!({}),
            "after a $(…) in the lines after <<",
        ),
        (
            "\"$(case x in x) echo {row.label};; esac)\"",
            json!({}),
            "put the `case` outside of it",
        ),
        ("`echo \\\\ {row.label}`", json!({}), "write $(…) instead"),
        ("\"${{v%'a'}}\" {row.label}", json!({}), "a ' in a ${…}"),
        (
            "<<END \"\n\" {row.label}\nEND\n",
            json!({}),
            "lines after << end",
        ),
        ("{row.label} \"", json!({}), "nothing closes"),
    ] {
        let got = wrong(args, params);
        assert!(got.contains(why), "{args}: {got:?}");
    }
    for (args, params) in [
        (
            "'$3 > {settings.size} {key} {row.sex}' {row.label}",
            json!({}),
        ),
        ("'{params.p}'", json!({ "p": "it's {key}" })),
        ("$(( {settings.size} + {params.n} ))", json!({ "n": 3 })),
        ("{params.p}", json!({ "p": "{settings.extra}" })),
        ("\"$(echo {row.label})\"", json!({})),
        ("; [ {row.label} = a ]", json!({})),
        ("<<'E'\n{settings.way} {row.sex}\nE\n", json!({})),
        (
            "'{settings.width}' && [[ {settings.width} == broad ]]",
            json!({}),
        ),
        ("[[ {key} == a && {settings.size} -gt 5 ]]", json!({})),
        ("\"${{v:-a}}\" {row.label} `echo {row.label}`", json!({})),
        ("<<END\n${{v}} $v {row.label}\nEND\n", json!({})),
        (
            "; case {row.label} in a) echo {row.label};; esac",
            json!({}),
        ),
    ] {
        assert_eq!(wrong(args, params), "", "{args}");
    }
}

#[tokio::test]
async fn some_marks_are_refused_in_a_script_but_not_in_a_list_of_arguments() {
    let env = Env::new().await;
    let lock = |label: &str, s: Value| {
        env.write("samples.csv", &sheet(&[label]));
        env.lock(&pipeline(json!({ "s": s })), &json!({})).err()
    };
    for label in ["$(x)", "${x}", "`x`"] {
        let mut param = step("{params.p}");
        param["params"] = json!({ "p": "a {row.label}" });
        let mut list = step("{params.p}");
        list["params"] = json!({ "p": ["{row.label}"] });
        for s in [step("{row.label}"), param, list] {
            let why = lock(label, s).unwrap_or_default();
            assert!(why.contains("has $(, ${ or a backtick"), "{why:?}");
        }
        let mut argv = step("");
        argv["command"] = json!({ "argv": ["t", "{row.label}"] });
        assert_eq!(lock(label, argv), None);
    }
    // The pipeline's own text, and regular expressions.
    let mut own = step("{params.p} {row.label}");
    own["params"] = json!({ "p": "$(x)" });
    assert_eq!(lock("[ACGT]+$|^(a)$", own), None);
    // A value made of two.
    let mut two = step("{params.p}{row.label}");
    two["params"] = json!({ "p": "$" });
    assert!(lock("(x)", two).is_some());
    let spec = json!({
        "scheme": 1,
        "settings": { "t": { "type": "text" }, "o": { "type": "options", "default": "" } },
        "steps": { "s": {
            "env": { "process": {} },
            "params": { "p": "a {settings.t}" },
            "command": { "script": "echo {params.p} {settings.o} > {outputs.out}" },
            "outputs": { "out": { "path": "out.txt" } }
        } }
    });
    assert!(env.lock(&spec, &json!({ "t": "$(x)" })).is_err());
    assert!(
        env.lock(&spec, &json!({ "t": "x", "o": "--a '`x`'" }))
            .is_err()
    );
    assert!(env.lock(&spec, &json!({ "t": "x", "o": "--a" })).is_ok());
}

#[tokio::test]
async fn a_files_name_has_the_same_rule_as_a_value() {
    let env = Env::new().await;
    env.write("samples.csv", &sheet(&["a`b"]));
    let mut s = step("{inputs.r}");
    s["inputs"] = json!({ "r": { "from": "row.reads", "stage_as": "{row.label}/{i}.txt" } });
    let lock = env.lock(&pipeline(json!({ "s": s })), &json!({})).unwrap();
    let r = env.engine.run(&lock, CancellationToken::new()).await;
    let said = format!("{r:?}");
    assert!(said.contains("has $(, ${ or a backtick"), "{said}");
}

#[tokio::test]
async fn a_value_that_no_command_can_take_is_refused() {
    let env = Env::new().await;
    env.write("samples.csv", &sheet(&["a\0b"]));
    let why = env.lock(&pipeline(json!({ "s": step("{row.label}") })), &json!({}));
    assert!(why.unwrap_err().contains("no command can take"));
}

#[tokio::test]
async fn a_sample_named_like_the_word_that_ends_the_lines_is_noticed() {
    let env = Env::new().await;
    env.write("samples.csv", "sample,reads\nEND,a b.txt\n");
    let mut s = step("x");
    s["command"]["script"] = json!("cat <<'END' > {outputs.out}\n{key}\nEND\n");
    let lock = env.lock(&pipeline(json!({ "s": s })), &json!({})).unwrap();
    let r = env.engine.run(&lock, CancellationToken::new()).await;
    let failed = r.is_err() || r.is_ok_and(|r| r.status == RunStatus::Failed);
    assert!(failed);
}
