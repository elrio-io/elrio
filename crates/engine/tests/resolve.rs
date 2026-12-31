#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

use core_types::exec::NoImages;
use core_types::spec::Spec;
use engine::resolve::{ResolveError, ResolveOptions, resolve};
use serde_json::{Value, json};

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/toy")
}

fn copy_fixture(dest: &Path) {
    std::fs::create_dir_all(dest.join("data")).unwrap();
    for f in ["spec.json", "data/words.txt"] {
        std::fs::copy(fixture_dir().join(f), dest.join(f)).unwrap();
    }
}

fn resolve_at(dir: &Path) -> core_types::plan::Lockfile {
    let spec: Spec =
        serde_json::from_slice(&std::fs::read(dir.join("spec.json")).unwrap()).unwrap();
    resolve(
        &spec,
        ResolveOptions {
            spec_dir: dir,
            images: &NoImages,
            normalisers: &[],
            remote: &core_types::exec::NoRemote,
        },
    )
    .unwrap()
}

fn resolve_value(v: Value) -> Result<core_types::plan::Lockfile, ResolveError> {
    let spec: Spec = serde_json::from_value(v).unwrap();
    resolve(
        &spec,
        ResolveOptions {
            spec_dir: &fixture_dir(),
            images: &NoImages,
            normalisers: &[],
            remote: &core_types::exec::NoRemote,
        },
    )
}

/// Acceptance criterion 4: same spec and inputs give the same plan hash on any
/// machine. Two copies at different paths stand in for two machines, and the
/// golden file pins the value across platforms (CI runs Linux and macOS).
#[test]
fn criterion_4_plan_hash_is_location_independent_and_golden() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a");
    let b = tmp.path().join("deeply/nested/other");
    copy_fixture(&a);
    copy_fixture(&b);

    let la = resolve_at(&a);
    let lb = resolve_at(&b);
    assert_ne!(la.bindings, lb.bindings, "bindings record host paths");
    assert_eq!(la.plan_hash, lb.plan_hash);
    assert_eq!(la.plan, lb.plan);

    let plan_json = serde_json::to_string(&la.plan).unwrap();
    let tmp_str = tmp.path().display().to_string();
    assert!(
        !plan_json.contains(&tmp_str),
        "plan must not contain host paths"
    );

    let golden_path = fixture_dir().join("plan_hash.txt");
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::write(&golden_path, format!("{}\n", la.plan_hash)).unwrap();
    } else {
        let golden = std::fs::read_to_string(&golden_path).unwrap_or_default();
        assert_eq!(
            la.plan_hash.to_hex(),
            golden.trim(),
            "golden plan hash changed"
        );
    }
}

#[test]
fn describing_a_pipeline_and_its_inputs_changes_no_hash() {
    let spec: Value =
        serde_json::from_slice(&std::fs::read(fixture_dir().join("spec.json")).unwrap()).unwrap();
    let mut described = spec.clone();
    described["description"] = "Counts words.".into();
    for input in described["inputs"].as_object_mut().unwrap().values_mut() {
        input["description"] = "A text file.".into();
    }
    let (with, without) = (
        resolve_value(described).unwrap(),
        resolve_value(spec).unwrap(),
    );
    assert_eq!(with.plan_hash, without.plan_hash);
    assert_eq!(with.plan, without.plan);
}

#[test]
fn plan_hash_tracks_content_params_and_ignores_resources() {
    let tmp = tempfile::tempdir().unwrap();
    copy_fixture(tmp.path());
    let base = resolve_at(tmp.path()).plan_hash;

    let mut spec: Value =
        serde_json::from_slice(&std::fs::read(tmp.path().join("spec.json")).unwrap()).unwrap();
    spec["steps"]["transform"]["resources"] = json!({"cpus": 8, "memory_mb": 4096});
    std::fs::write(tmp.path().join("spec.json"), spec.to_string()).unwrap();
    assert_eq!(
        resolve_at(tmp.path()).plan_hash,
        base,
        "resources are not hashed"
    );

    spec["steps"]["transform"]["params"]["mode"] = json!("lower");
    std::fs::write(tmp.path().join("spec.json"), spec.to_string()).unwrap();
    let changed_param = resolve_at(tmp.path()).plan_hash;
    assert_ne!(changed_param, base);

    std::fs::write(tmp.path().join("data/words.txt"), "different\n").unwrap();
    assert_ne!(
        resolve_at(tmp.path()).plan_hash,
        changed_param,
        "source content is hashed"
    );
}

fn step(argv: Value) -> Value {
    json!({"env": {"process": {}}, "command": {"argv": argv}, "outputs": {"out": {"path": "o"}}})
}

#[test]
fn rejects_resources_in_templates() {
    let err =
        resolve_value(json!({"scheme": 1, "steps": {"a": step(json!(["t", "{resources.cpus}"]))}}))
            .unwrap_err();
    assert!(err.to_string().contains("declare a param"), "{err}");
}

#[test]
fn rejects_undeclared_placeholders_and_unknown_refs() {
    let err = resolve_value(json!({"scheme": 1, "steps": {"a": step(json!(["t", "{params.x}"]))}}))
        .unwrap_err();
    assert!(matches!(err, ResolveError::Template { .. }));

    let mut s = step(json!(["t"]));
    s["inputs"] = json!({"x": {"from": "steps.nope.outputs.out"}});
    let err = resolve_value(json!({"scheme": 1, "steps": {"a": s}})).unwrap_err();
    assert!(matches!(err, ResolveError::UnknownReference { .. }));
}

#[test]
fn rejects_cycles() {
    let mut a = step(json!(["t"]));
    a["inputs"] = json!({"x": {"from": "steps.b.outputs.out"}});
    let mut b = step(json!(["t"]));
    b["inputs"] = json!({"x": {"from": "steps.a.outputs.out"}});
    let err = resolve_value(json!({"scheme": 1, "steps": {"a": a, "b": b}})).unwrap_err();
    assert!(matches!(err, ResolveError::Cycle(_)));
}

#[test]
fn rejects_overlapping_outputs_and_floats() {
    let mut a = step(json!(["t"]));
    a["outputs"] = json!({"x": {"path": "d"}, "y": {"path": "d/f"}});
    let err = resolve_value(json!({"scheme": 1, "steps": {"a": a}})).unwrap_err();
    assert!(matches!(err, ResolveError::Overlap { .. }));

    let mut a = step(json!(["t"]));
    a["params"] = json!({"p": 0.5});
    assert!(serde_json::from_value::<Spec>(json!({"scheme": 1, "steps": {"a": a}})).is_err());
}

#[test]
fn rejects_unknown_normalisers_and_bad_decision_gates() {
    let mut a = step(json!(["t"]));
    a["outputs"] =
        json!({"out": {"path": "o", "determinism": {"normalised": {"normaliser": "vcf@1"}}}});
    let err = resolve_value(json!({"scheme": 1, "steps": {"a": a}})).unwrap_err();
    assert!(matches!(err, ResolveError::UnknownNormaliser { .. }));

    let mut gated = step(json!(["t"]));
    gated["when"] = json!({"decision": "plain", "equals": "yes"});
    let err =
        resolve_value(json!({"scheme": 1, "steps": {"plain": step(json!(["t"])), "gated": gated}}))
            .unwrap_err();
    assert!(matches!(err, ResolveError::Decision { .. }));
}

#[test]
fn container_steps_need_an_image_resolver() {
    let s = json!({"env": {"container": {"image": "alpine:3"}}, "command": {"argv": ["t"]}, "outputs": {"out": {"path": "o"}}});
    let err = resolve_value(json!({"scheme": 1, "steps": {"a": s}})).unwrap_err();
    assert!(matches!(err, ResolveError::Image { .. }));
}
