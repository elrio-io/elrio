//! Settings chosen when a run starts, optional files, and the steps that
//! they leave out (ARCHITECTURE.md §4.6).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;

use core_types::exec::{NoImages, NoRemote};
use core_types::plan::{Lockfile, ResolvedStep};
use core_types::spec::{CommandTemplate, ParamValue, Spec};
use engine::resolve::{Launch, ResolveOptions, resolve_launch};
use engine::settings::wrong_settings;
use serde_json::{Value, json};

/// A pipeline in the shape of nf-core's: reads that may be trimmed, peaks of
/// one kind or the other, regions that may be left out, and a report of it
/// all.
fn peaks() -> Value {
    json!({
        "scheme": 1,
        "inputs": {
            "blacklist": { "optional": true },
            "genome": { "path": "genome.txt" }
        },
        "tables": { "samples": { "path": "samples.csv", "key": "sample", "files": ["reads"] } },
        "settings": {
            "peaks": { "type": "choice", "choices": ["narrow", "broad"], "default": "narrow" },
            "trim": { "type": "yes_no", "default": true },
            "min_length": { "type": "number", "default": 20, "min": 1 }
        },
        "steps": {
            "trim": step("samples", json!({ "r": { "from": "row.reads" } }), "toytool trim --min {params.min} {inputs.r} {outputs.out}", json!({
                "when": { "setting": "trim", "equals": true },
                "params": { "min": "{settings.min_length}" }
            })),
            "align": step("samples", json!({
                "r": { "from": "steps.trim.outputs.out", "otherwise": "row.reads", "stage_as": "reads/{i}.txt" },
                "genome": { "from": "inputs.genome" }
            }), "toytool align {inputs.r} {inputs.genome} {outputs.out}", json!({})),
            "filter": step("samples", json!({
                "a": { "from": "steps.align.outputs.out" },
                "regions": { "from": "inputs.blacklist" }
            }), "toytool filter {inputs.a} {inputs.regions} {outputs.out}", json!({})),
            "call": step("samples", json!({
                "a": { "from": "steps.filter.outputs.out", "otherwise": "steps.align.outputs.out" }
            }), "toytool call --{settings.peaks} {inputs.a} {outputs.out}", json!({})),
            "report": {
                "env": { "process": {} },
                "command": { "argv": ["toytool", "concat", "{outputs.out}", "{inputs.trim}", "{inputs.calls}"] },
                "inputs": {
                    "trim": { "from": "steps.trim[*].outputs.out", "optional": true },
                    "calls": { "from": "steps.call[*].outputs.out" }
                },
                "outputs": { "out": { "path": "report.txt" } }
            }
        }
    })
}

fn step(table: &str, inputs: Value, script: &str, more: Value) -> Value {
    let mut s = json!({
        "for_each": table,
        "env": { "process": {} },
        "command": { "script": script },
        "inputs": inputs,
        "outputs": { "out": { "path": "out.txt" } }
    });
    for (k, v) in more.as_object().unwrap() {
        s[k] = v.clone();
    }
    s
}

fn files() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (name, text) in [
        ("genome.txt", "ACGT\n"),
        ("a.txt", "a\n"),
        ("b.txt", "b\n"),
        ("blacklist.bed", "chr1\n"),
        ("samples.csv", "sample,reads\nA,a.txt\nB,b.txt\n"),
    ] {
        std::fs::write(dir.path().join(name), text).unwrap();
    }
    dir
}

fn value(v: &Value) -> ParamValue {
    serde_json::from_value(v.clone()).unwrap()
}

fn plan_in(
    dir: &Path,
    spec: &Value,
    settings: Value,
    inputs: &[(&str, &str)],
) -> Result<Lockfile, String> {
    let spec: Spec = serde_json::from_value(spec.clone()).unwrap();
    let launch = Launch {
        settings: settings
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.parse().unwrap(), value(v)))
            .collect(),
        inputs: inputs
            .iter()
            .map(|(k, v)| (k.parse().unwrap(), (*v).to_owned()))
            .collect(),
        base: dir.to_owned(),
        ..Launch::default()
    };
    let opts = ResolveOptions {
        spec_dir: dir,
        images: &NoImages,
        normalisers: &[],
        remote: &NoRemote,
    };
    resolve_launch(&spec, opts, &launch).map_err(|e| e.to_string())
}

fn plan(spec: &Value, settings: Value, inputs: &[(&str, &str)]) -> Result<Lockfile, String> {
    plan_in(files().path(), spec, settings, inputs)
}

fn names(lock: &Lockfile) -> Vec<&str> {
    lock.plan.steps.keys().map(|s| s.as_str()).collect()
}

fn task<'a>(lock: &'a Lockfile, name: &str) -> &'a ResolvedStep {
    &lock.plan.steps[&name.parse().unwrap()]
}

fn script(step: &ResolvedStep) -> &str {
    match &step.command {
        CommandTemplate::Script(s) => s,
        CommandTemplate::Argv(_) => panic!("not a script"),
    }
}

fn from(step: &ResolvedStep, input: &str) -> Vec<String> {
    let input = &step.inputs[&input.parse().unwrap()];
    input.items.iter().map(|i| i.from.to_string()).collect()
}

fn left_out(lock: &Lockfile) -> Vec<(&str, &str)> {
    let all = lock.left_out.iter();
    all.map(|(n, why)| (n.as_str(), why.as_str())).collect()
}

#[test]
fn a_plan_has_every_setting_with_its_default() {
    let lock = plan(&peaks(), json!({}), &[]).unwrap();
    let all = serde_json::to_value(&lock.plan.settings).unwrap();
    assert_eq!(
        all,
        json!({ "peaks": "narrow", "trim": true, "min_length": 20 })
    );
    assert_eq!(
        script(task(&lock, "call[A]")),
        "toytool call --{params.settings_peaks} {inputs.a} {outputs.out}"
    );
    // A whole placeholder keeps its type, so that a fixed param that becomes
    // a setting leaves the step's fingerprint as it was.
    let min = &task(&lock, "trim[A]").params[&"min".parse().unwrap()];
    assert_eq!(*min, ParamValue::Int(20));
}

#[test]
fn a_chosen_setting_changes_only_the_steps_that_use_it() {
    let dir = files();
    let narrow = plan_in(dir.path(), &peaks(), json!({}), &[]).unwrap();
    let broad = plan_in(dir.path(), &peaks(), json!({ "peaks": "broad" }), &[]).unwrap();
    assert_eq!(
        script(task(&broad, "call[A]")),
        "toytool call --{params.settings_peaks} {inputs.a} {outputs.out}"
    );
    let changed: Vec<&str> = names(&narrow)
        .into_iter()
        .filter(|n| task(&narrow, n) != task(&broad, n))
        .collect();
    assert_eq!(changed, ["call[A]", "call[B]"]);
    assert_ne!(narrow.plan_hash, broad.plan_hash);
}

#[test]
fn a_setting_leaves_a_step_out_and_the_next_one_takes_the_other_file() {
    let lock = plan(&peaks(), json!({ "trim": false }), &[]).unwrap();
    assert!(!names(&lock).iter().any(|n| n.starts_with("trim")));
    assert_eq!(
        from(task(&lock, "align[A]"), "r"),
        ["inputs.samples/A/reads/0"]
    );
    assert_eq!(
        left_out(&lock),
        [
            ("filter", "it needs blacklist, which was not given"),
            ("trim", "trim is no")
        ]
    );
    // The report goes without what it says is optional, and its command has
    // no empty word in that place.
    let report = task(&lock, "report");
    assert_eq!(report.inputs.len(), 1);
    assert_eq!(
        report.command,
        CommandTemplate::Argv(
            ["toytool", "concat", "{outputs.out}", "{inputs.calls}"]
                .map(str::to_owned)
                .to_vec()
        )
    );
}

#[test]
fn an_optional_file_brings_in_the_steps_that_need_it() {
    let without = plan(&peaks(), json!({}), &[]).unwrap();
    assert_eq!(
        from(task(&without, "call[A]"), "a"),
        ["steps.align[A].outputs.out"]
    );
    let with = plan(&peaks(), json!({}), &[("blacklist", "blacklist.bed")]).unwrap();
    assert_eq!(
        from(task(&with, "call[A]"), "a"),
        ["steps.filter[A].outputs.out"]
    );
    assert!(with.left_out.is_empty());
}

#[test]
fn a_script_can_test_for_an_optional_file() {
    let mut spec = peaks();
    spec["steps"]["filter"]["inputs"]["regions"]["optional"] = json!(true);
    spec["steps"]["filter"]["command"]["script"] =
        json!("if [ -n \"{inputs.regions}\" ]; then echo; fi; cp {inputs.a} {outputs.out}");
    let lock = plan(&spec, json!({}), &[]).unwrap();
    assert_eq!(
        script(task(&lock, "filter[A]")),
        "if [ -n \"\" ]; then echo; fi; cp {inputs.a} {outputs.out}"
    );
}

#[test]
fn a_step_that_needs_a_left_out_steps_files_is_left_out_too() {
    let mut spec = peaks();
    let align = &mut spec["steps"]["align"]["inputs"]["r"];
    align.as_object_mut().unwrap().remove("otherwise");
    spec["steps"]["extra"] = step(
        "samples",
        json!({ "r": { "from": "row.reads" } }),
        "toytool copy {inputs.r} {outputs.out}",
        json!({}),
    );
    let lock = plan(&spec, json!({ "trim": false }), &[]).unwrap();
    assert_eq!(names(&lock), ["extra[A]", "extra[B]"]);
    assert_eq!(
        left_out(&lock),
        [
            ("align", "it needs trim's files"),
            ("call", "it needs align's files"),
            ("filter", "it needs blacklist, which was not given"),
            ("report", "it needs call's files"),
            ("trim", "trim is no"),
        ]
    );
}

#[test]
fn a_run_with_no_steps_left_is_refused() {
    let mut spec = peaks();
    let align = &mut spec["steps"]["align"]["inputs"]["r"];
    align.as_object_mut().unwrap().remove("otherwise");
    let err = plan(&spec, json!({ "trim": false }), &[]).unwrap_err();
    assert!(err.contains("these choices leave no step to run"), "{err}");
}

#[test]
fn every_condition_of_a_list_must_hold() {
    let mut spec = peaks();
    spec["steps"]["trim"]["when"] = json!([
        { "setting": "trim", "equals": true },
        { "setting": "peaks", "equals": "broad" }
    ]);
    let lock = plan(&spec, json!({}), &[]).unwrap();
    assert_eq!(lock.left_out[&"trim".parse().unwrap()], "peaks is narrow");
    let lock = plan(&spec, json!({ "peaks": "broad" }), &[]).unwrap();
    assert!(names(&lock).contains(&"trim[A]"));
}

#[test]
fn a_setting_can_choose_a_steps_variant() {
    let mut spec = peaks();
    let call = spec["steps"]["call"].as_object_mut().unwrap();
    call.remove("command");
    call.insert(
        "variants".into(),
        json!({ "by": "settings.peaks", "cases": {
            "narrow": { "command": { "script": "toytool n {inputs.a} {outputs.out}" } },
            "broad": { "command": { "script": "toytool b {inputs.a} {inputs.g} {outputs.out}" },
                       "inputs": { "g": { "from": "inputs.genome" } } }
        } }),
    );
    let lock = plan(&spec, json!({ "peaks": "broad" }), &[]).unwrap();
    let call = task(&lock, "call[B]");
    assert_eq!(
        script(call),
        "toytool b {inputs.a} {inputs.g} {outputs.out}"
    );
    assert_eq!(from(call, "g"), ["inputs.genome"]);
}

#[test]
fn a_file_dropped_from_one_variant_does_not_come_back_from_the_step() {
    let mut spec = peaks();
    std::mem::take(&mut spec["steps"]["filter"]);
    spec["steps"].as_object_mut().unwrap().remove("filter");
    spec["steps"]["call"] = step(
        "samples",
        json!({ "a": { "from": "steps.align.outputs.out" }, "x": { "from": "inputs.genome" } }),
        "toytool c {inputs.a} {inputs.x} {outputs.out}",
        json!({ "variants": { "by": "row.sample", "cases": {
            "A": { "inputs": { "x": { "from": "inputs.blacklist", "optional": true } } },
            "B": {}
        } } }),
    );
    let lock = plan(&spec, json!({}), &[]).unwrap();
    let (a, b) = (task(&lock, "call[A]"), task(&lock, "call[B]"));
    assert_eq!(script(a), "toytool c {inputs.a}  {outputs.out}");
    assert_eq!(a.inputs.len(), 1);
    assert_eq!(script(b), "toytool c {inputs.a} {inputs.x} {outputs.out}");
    assert_eq!(from(b, "x"), ["inputs.genome"]);
}

#[test]
fn what_a_person_chooses_is_checked_before_any_file_is_read() {
    let mut spec = peaks();
    spec["settings"]["control"] = json!({ "type": "text" });
    for (given, wrong) in [
        (json!({}), "control must be chosen"),
        (json!({ "control": "" }), "control must be chosen"),
        (
            json!({ "control": "c", "peeks": "broad" }),
            "there is no setting peeks",
        ),
        (
            json!({ "control": "c", "peaks": "wide" }),
            "peaks must be narrow or broad, not \"wide\"",
        ),
        (
            json!({ "control": "c", "min_length": 0 }),
            "min_length must be a whole number, 1 or more, not 0",
        ),
        (
            json!({ "control": "c", "min_length": "ten" }),
            "min_length must be a whole number, 1 or more, not \"ten\"",
        ),
        (
            json!({ "control": "c", "trim": "maybe" }),
            "trim must be yes or no, not \"maybe\"",
        ),
    ] {
        let err = plan_in(Path::new("/nowhere"), &spec, given, &[]).unwrap_err();
        assert!(err.contains(wrong), "{wrong}: {err}");
    }
}

#[test]
fn a_text_can_be_any_line_that_is_no_option() {
    let mut spec = peaks();
    spec["settings"]["label"] = json!({ "type": "text", "default": "" });
    for bad in ["a\nb", "a\tb", "a\0b"] {
        let err = plan(&spec, json!({ "label": bad }), &[]).unwrap_err();
        assert!(err.contains("label has to be one line"), "{bad}: {err}");
    }
    for bad in ["--checkpoint=1 f.txt", "-x"] {
        let err = plan(&spec, json!({ "label": bad }), &[]).unwrap_err();
        assert!(err.contains("as an option"), "{bad}: {err}");
    }
    let long = "a".repeat(1001);
    let err = plan(&spec, json!({ "label": long }), &[]).unwrap_err();
    assert!(err.contains("label can have at most 1000"), "{err}");
    for good in [
        "HLA-A*02:01",
        "c.76A>T",
        "5'UTR",
        "Control (24 h)",
        "#3",
        "$(id); `id` | \"a\" {key}",
        "-0.5",
        "-3 to -.5",
        "Batch 3 - second",
        "a -x",
        "",
        &long[1..],
    ] {
        plan(&spec, json!({ "label": good }), &[]).unwrap();
    }
}

#[test]
fn options_are_words_of_their_own() {
    let mut spec = peaks();
    spec["settings"]["extra"] = json!({ "type": "options", "default": "" });
    spec["steps"]["trim"]["command"]["script"] = json!("t {settings.extra} {outputs.out}");
    let params = |extra: &str| {
        let lock = plan(&spec, json!({ "extra": extra }), &[]).unwrap();
        let params = &task(&lock, "trim[A]").params;
        params[&"settings_extra".parse().unwrap()].clone()
    };
    let list = |l: &[&str]| ParamValue::List(l.iter().map(|s| (*s).to_owned()).collect());
    assert_eq!(params(""), list(&[]));
    assert_eq!(
        params("--gzip  --name 'a b' -n\"5'\" $(id)"),
        list(&["--gzip", "--name", "a b", "-n5'", "$(id)"])
    );
    let err = plan(&spec, json!({ "extra": "--a 'b" }), &[]).unwrap_err();
    assert!(err.contains("extra has a ' that nothing closes"), "{err}");
}

#[test]
fn two_texts_cannot_form_an_option_together() {
    let mut spec = peaks();
    for name in ["a", "b"] {
        spec["settings"][name] = json!({ "type": "text", "default": "" });
    }
    let run = |change: &dyn Fn(&mut Value), a: &str, b: &str| {
        let mut spec = spec.clone();
        change(&mut spec["steps"]["trim"]);
        plan(&spec, json!({ "a": a, "b": b }), &[])
    };
    let script = |s: &'static str| move |step: &mut Value| step["command"]["script"] = json!(s);
    let joined = script("tar -cf {outputs.out} {settings.a}-{settings.b}");
    let quoted = script("tar -cf {outputs.out} \"{settings.a}\"-{settings.b}");
    let escaped = script("tar -cf {outputs.out} {settings.a}\\-{settings.b}");
    let two_lines = script("tar -cf {outputs.out} {settings.a}\\\n-{settings.b}");
    let side_by_side = script("tar -cf {outputs.out};{settings.a}{settings.b}");
    let fixed = script("tar -cf {outputs.out} {settings.a}-Ix");
    let params = |step: &mut Value| {
        step["params"] = json!({ "p": "{settings.a}", "q": "{settings.b}" });
        step["command"]["script"] = json!("tar -cf {outputs.out} {params.p}-{params.q}");
    };
    let argv = |step: &mut Value| {
        step["command"] = json!({ "argv": ["tar", "{outputs.out}", "{settings.a}-{settings.b}"] });
    };
    let path = |step: &mut Value| {
        step["outputs"]["out"]["path"] = json!("{settings.a}-{settings.b}.txt");
    };
    let variant = |step: &mut Value| {
        step["variants"] = json!({ "by": "row.sample", "cases": {
            "A": { "params": { "p": "{settings.a}" } }, "B": { "params": { "p": "x" } }
        } });
        step["command"]["script"] = json!("tar -cf {outputs.out} {params.p}-{settings.b}");
    };
    for (change, a, b) in [
        (&joined as &dyn Fn(&mut Value), "", "I/tmp/x"),
        (&quoted, "", "I/tmp/x"),
        (&escaped, "", "I/tmp/x"),
        (&two_lines, "", "I/tmp/x"),
        (&side_by_side, "-", "I/tmp/x"),
        (&fixed, "", ""),
        (&params, "", "I/tmp/x"),
        (&argv, "", "I/tmp/x"),
        (&variant, "", "I/tmp/x"),
    ] {
        let err = run(change, a, b).unwrap_err();
        assert!(
            err.contains("could take it as an option"),
            "{a:?} {b:?}: {err}"
        );
    }
    let own = script("tar --label={settings.a} -n {settings.b} {key}-{settings.b} {outputs.out}");
    let text = script("echo \"{settings.a}-{settings.b}\" {settings.a} > {outputs.out}");
    for (change, a, b) in [
        (&joined as &dyn Fn(&mut Value), "liver", "batch3"),
        (&joined, "Batch 3 - second", "x"),
        // One argument now, whatever is in it.
        (&joined, "f.txt ", "I/tmp/x"),
        (&path, "f ", "I/tmp/x"),
        (&joined, "", "3"),
        (&joined, "", ""),
        (&own, "", "x"),
        (&text, "~group+batch", "b"),
        (&path, "", "x"),
    ] {
        run(change, a, b).unwrap();
    }
}

/// `use` takes the trimmed file where `sample` is A, and the original where
/// it is B.
fn by_sample() -> Value {
    json!({
        "scheme": 1,
        "tables": { "samples": { "path": "samples.csv", "key": "sample", "files": ["reads"] } },
        "settings": { "trim": { "type": "yes_no", "default": true } },
        "steps": {
            "trim": step("samples", json!({ "r": { "from": "row.reads" } }), "toytool t {inputs.r} {outputs.out}",
                json!({ "when": { "setting": "trim", "equals": true } })),
            "use": step("samples", json!({}), "toytool u {inputs.r} {outputs.out}", json!({
                "variants": { "by": "row.sample", "cases": {
                    "A": { "inputs": { "r": { "from": "steps.trim.outputs.out" } } },
                    "B": { "inputs": { "r": { "from": "row.reads" } } }
                } }
            }))
        }
    })
}

#[test]
fn a_step_stays_when_no_sample_uses_the_variant_that_lacks_a_file() {
    let dir = files();
    let sheet = dir.path().join("samples.csv");
    let no = json!({ "trim": false });
    // Both are used.
    let err = plan_in(dir.path(), &by_sample(), no.clone(), &[]).unwrap_err();
    assert!(
        err.contains("use: it needs trim's files where sample is A"),
        "{err}"
    );
    // Only B is there, or only B is run over.
    let mut only = by_sample();
    only["steps"]["use"]["for_each"] = json!({ "table": "samples", "where": { "sample": "B" } });
    let lock = plan_in(dir.path(), &only, no.clone(), &[]).unwrap();
    assert_eq!(names(&lock), ["use[B]"]);
    std::fs::write(&sheet, "sample,reads\nB,b.txt\n").unwrap();
    let lock = plan_in(dir.path(), &by_sample(), no.clone(), &[]).unwrap();
    assert_eq!(names(&lock), ["use[B]"]);
    assert_eq!(left_out(&lock), [("trim", "trim is no")]);
    // The check before a run says the same.
    let spec: Spec = serde_json::from_value(by_sample()).unwrap();
    let launch = Launch {
        settings: [("trim".parse().unwrap(), ParamValue::Bool(false))].into(),
        ..Launch::default()
    };
    let problems = engine::checks::check_launch(&spec, dir.path(), &NoRemote, &launch);
    assert!(problems.is_empty(), "{problems:?}");
    std::fs::write(&sheet, "sample,reads\nA,a.txt\n").unwrap();
    let problems = engine::checks::check_launch(&spec, dir.path(), &NoRemote, &launch);
    assert!(
        problems[0].message.contains("leave no step to run"),
        "{problems:?}"
    );
}

#[test]
fn every_variant_counts_over_a_table_that_the_run_makes() {
    let mut spec = by_sample();
    spec["steps"]["list"] = json!({
        "env": { "process": {} }, "command": { "script": "toytool l {outputs.t}" },
        "outputs": { "t": { "path": "t.csv", "table": { "key": "part", "values": ["kind"] } } }
    });
    spec["steps"]["trim"]
        .as_object_mut()
        .unwrap()
        .remove("for_each");
    spec["steps"]["trim"]["inputs"] = json!({ "r": { "from": "inputs.genome" } });
    spec["inputs"] = json!({ "genome": { "path": "genome.txt" } });
    spec["steps"]["use"]["for_each"] = json!("steps.list.outputs.t");
    spec["steps"]["use"]["variants"] = json!({ "by": "row.kind", "cases": {
        "a": { "inputs": { "r": { "from": "steps.trim.outputs.out" } } },
        "b": { "inputs": { "r": { "from": "inputs.genome" } } }
    } });
    let lock = plan(&spec, json!({ "trim": false }), &[]).unwrap();
    assert_eq!(
        left_out(&lock),
        [
            ("trim", "trim is no"),
            ("use", "it needs trim's files where kind is a")
        ]
    );
}

#[test]
fn a_step_stays_when_every_variant_replaces_the_file_that_is_gone() {
    let mut spec = by_sample();
    let step = &mut spec["steps"]["use"];
    step["inputs"] = json!({ "r": { "from": "steps.trim.outputs.out" } });
    step["variants"]["cases"]["A"]["inputs"]["r"]["from"] = json!("row.reads");
    let lock = plan(&spec, json!({ "trim": false }), &[]).unwrap();
    assert_eq!(names(&lock), ["use[A]", "use[B]"]);
    assert_eq!(
        from(task(&lock, "use[A]"), "r"),
        ["inputs.samples/A/reads/0"]
    );
}

#[test]
fn a_step_goes_with_the_decision_that_it_waits_for() {
    let mut spec = peaks();
    let mut decide = step(
        "samples",
        json!({ "r": { "from": "row.reads" } }),
        "toytool decide {inputs.r} {outputs.out}",
        json!({ "kind": "decision", "when": { "setting": "trim", "equals": true } }),
    );
    decide.as_object_mut().unwrap().remove("for_each");
    decide["inputs"] = json!({ "r": { "from": "inputs.genome" } });
    spec["steps"]["decide"] = decide;
    spec["steps"]["trim"]["when"] = json!({ "decision": "decide", "equals": "yes" });
    let lock = plan(&spec, json!({ "trim": false }), &[]).unwrap();
    assert_eq!(
        lock.left_out[&"trim".parse().unwrap()],
        "it waits for decide's decision"
    );
}

#[test]
fn the_other_file_is_not_narrowed_like_the_first() {
    let mut spec = peaks();
    spec["steps"]["report"]["command"]["argv"] =
        json!(["toytool", "concat", "{outputs.out}", "{inputs.calls}"]);
    spec["steps"]["report"]["inputs"] = json!({ "calls": {
        "from": "steps.trim[*].outputs.out", "where": { "sample": "A" }, "otherwise": "inputs.genome"
    } });
    let with = plan(&spec, json!({}), &[]).unwrap();
    assert_eq!(
        from(task(&with, "report"), "calls"),
        ["steps.trim[A].outputs.out"]
    );
    let without = plan(&spec, json!({ "trim": false }), &[]).unwrap();
    assert_eq!(from(task(&without, "report"), "calls"), ["inputs.genome"]);
    spec["steps"]["report"]["inputs"]["calls"] = json!({
        "from": "steps.trim[*].outputs.out", "match": ["sample"], "otherwise": "row.reads"
    });
    spec["steps"]["report"]["for_each"] = json!("samples");
    let matched = plan(&spec, json!({ "trim": false }), &[]).unwrap();
    assert_eq!(
        from(task(&matched, "report[B]"), "calls"),
        ["inputs.samples/B/reads/0"]
    );
    let report = spec["steps"]["report"].as_object_mut().unwrap();
    report.remove("for_each");
    spec["steps"]["report"]["inputs"]["calls"] =
        json!({ "from": "steps.trim[*].outputs.out", "where": { "sample": "A" } });
    // Among another step's tasks, they still choose.
    spec["steps"]["report"]["inputs"]["calls"]["otherwise"] = json!("steps.align[*].outputs.out");
    let other = plan(&spec, json!({ "trim": false }), &[]).unwrap();
    assert_eq!(
        from(task(&other, "report"), "calls"),
        ["steps.align[A].outputs.out"]
    );
}

#[test]
fn a_pipeline_whose_settings_make_no_sense_is_refused() {
    let with = |at: &str, v: Value| {
        let mut spec = peaks();
        *spec.pointer_mut(at).unwrap() = v;
        wrong_settings(&serde_json::from_value(spec).unwrap()).unwrap_or_default()
    };
    assert_eq!(with("/scheme", json!(1)), "");
    for (at, v, wrong) in [
        (
            "/settings/peaks",
            json!({ "type": "choice" }),
            "setting peaks: a choice needs choices",
        ),
        (
            "/settings/peaks/default",
            json!("wide"),
            "setting peaks: its default must be narrow or broad, not \"wide\"",
        ),
        (
            "/settings/trim/default",
            json!("perhaps"),
            "setting trim: its default must be yes or no",
        ),
        (
            "/settings/min_length/default",
            json!(0),
            "setting min_length: its default must be a whole number, 1 or more, not 0",
        ),
        (
            "/settings/min_length",
            json!({ "type": "number", "min": 3, "max": 2 }),
            "setting min_length: min is more than max",
        ),
        (
            "/settings/trim",
            json!({ "type": "yes_no", "min": 2 }),
            "setting trim: only a number has min and max",
        ),
        (
            "/settings/trim",
            json!({ "type": "yes_no", "choices": ["a"] }),
            "setting trim: only a choice has choices",
        ),
        (
            "/settings/peaks/choices",
            json!(["narrow", "narrow"]),
            "setting peaks: narrow is there twice",
        ),
        (
            "/inputs/genome",
            json!({ "path": "g", "optional": true }),
            "input genome: it has a path, so it is always there",
        ),
        (
            "/steps/call/command/script",
            json!("x {settings.peeks}"),
            "step call: there is no setting peeks",
        ),
        (
            "/steps/trim/params/min",
            json!("{settings.min}"),
            "step trim: there is no setting min",
        ),
        (
            "/steps/trim/when",
            json!({ "setting": "trm", "equals": true }),
            "step trim: when: there is no setting trm",
        ),
        (
            "/steps/trim/when",
            json!({ "setting": "peaks", "equals": "wide" }),
            "step trim: when: peaks must be narrow or broad, not \"wide\"",
        ),
        (
            "/steps/trim/when",
            json!({ "equals": true }),
            "step trim: when: name a setting or a decision",
        ),
        (
            "/steps/align/inputs/r/otherwise",
            json!("steps.trmi.outputs.out"),
            "step align: input r refers to unknown steps.trmi.outputs.out",
        ),
        (
            "/steps/align/inputs/genome",
            json!({ "from": "inputs.genome", "otherwise": "row.reads" }),
            "step align: input genome: inputs.genome is always there, so otherwise does nothing",
        ),
        (
            "/steps/trim/inputs/r",
            json!({ "from": "row.reads", "otherwise": "inputs.genome" }),
            "step trim: input r: otherwise works only for an input or another step's file",
        ),
    ] {
        let got = with(at, v);
        assert!(got.contains(wrong), "{wrong}: {got:?}");
    }
    let mut spec = peaks();
    spec["steps"]["call"]["variants"] =
        json!({ "by": "settings.peaks", "cases": { "narrow": {} } });
    let got = wrong_settings(&serde_json::from_value(spec).unwrap()).unwrap();
    assert!(
        got.contains("step call: variants: there is no case for broad"),
        "{got}"
    );
}

#[test]
fn a_step_left_out_takes_the_steps_over_its_table_with_it() {
    let spec = json!({
        "scheme": 1,
        "inputs": { "genome": { "path": "genome.txt" } },
        "settings": {
            "cluster": { "type": "yes_no", "default": true },
            "size": { "type": "number", "default": 3 }
        },
        "steps": {
            "copy": { "env": { "process": {} }, "command": { "script": "cp {inputs.g} {outputs.out}" },
                "inputs": { "g": { "from": "inputs.genome" } }, "outputs": { "out": { "path": "g.txt" } } },
            "cluster": { "when": { "setting": "cluster", "equals": true },
                "env": { "process": {} }, "command": { "script": "toytool clusters {outputs.t}" },
                "outputs": { "t": { "path": "t.csv", "table": { "key": "cluster" } } } },
            "each": { "for_each": "steps.cluster.outputs.t", "env": { "process": {} },
                "command": { "script": "toytool x --size {settings.size} {key} {outputs.out}" },
                "outputs": { "out": { "path": "o.txt" } } }
        }
    });
    let lock = plan(&spec, json!({ "cluster": false }), &[]).unwrap();
    assert_eq!(names(&lock), ["copy"]);
    assert!(lock.plan.later.is_none());
    assert_eq!(
        lock.left_out[&"each".parse().unwrap()],
        "it runs over cluster's table"
    );
    // What is planned during the run has the chosen values already.
    let lock = plan(&spec, json!({ "size": 5 }), &[]).unwrap();
    let later = serde_json::to_value(lock.plan.later.unwrap()).unwrap();
    assert_eq!(
        later["spec"]["steps"]["each"]["command"]["script"],
        "toytool x --size {params.settings_size} {key} {outputs.out}"
    );
    let params = &later["spec"]["steps"]["each"]["params"];
    assert_eq!(params["settings_size"], 5);
    assert!(later["spec"].get("settings").is_none());
}
