//! Two orchestrators sharing a store and a database see one history: the
//! second can reuse the first's results by naming its run, and provenance
//! from either finds the run that actually produced a blob.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use cas::RemoteStore;
use core_types::exec::{CancellationToken, NoImages, NoRemote};
use core_types::spec::Spec;
use engine::resolve::{ResolveOptions, resolve};
use engine::run::Engine;
use executor_local::ProcessExecutor;

async fn orchestrator(
    root: &Path,
    remote: &Arc<object_store::memory::InMemory>,
    db: &str,
) -> Engine {
    std::fs::create_dir_all(root).unwrap();
    let store = RemoteStore::new(remote.clone(), "shared", root.join("dl")).unwrap();
    let ex = Arc::new(ProcessExecutor::new(format!(
        "{}:/bin:/usr/bin",
        testkit::toytool_path_var()
    )));
    common::open_remote(root, store, None, db, ex, 4)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_run_on_another_orchestrator_can_be_named_and_traced() {
    let db = testkit::fresh_db();
    let remote = Arc::new(object_store::memory::InMemory::new());
    let tmp = tempfile::tempdir().unwrap();
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/toy");
    std::fs::create_dir_all(tmp.path().join("data")).unwrap();
    std::fs::copy(
        fixture.join("data/words.txt"),
        tmp.path().join("data/words.txt"),
    )
    .unwrap();
    let spec: Spec =
        serde_json::from_slice(&std::fs::read(fixture.join("spec.json")).unwrap()).unwrap();
    let lock = resolve(
        &spec,
        ResolveOptions {
            spec_dir: tmp.path(),
            images: &NoImages,
            normalisers: &[],
            remote: &NoRemote,
        },
    )
    .unwrap();

    // Alice runs the pipeline from her machine.
    let alice = orchestrator(&tmp.path().join("alice"), &remote, &db).await;
    let first = alice.run(&lock, CancellationToken::new()).await.unwrap();
    assert_eq!(first.executed(), ["count", "repeat", "transform"]);

    // Bob, with his own folder and local cache, runs it: every step runs.
    let bob = orchestrator(&tmp.path().join("bob"), &remote, &db).await;
    let own = bob.run(&lock, CancellationToken::new()).await.unwrap();
    assert_eq!(own.executed(), ["count", "repeat", "transform"]);

    // Naming Alice's run, he reuses it all.
    let second = bob
        .run_reusing(
            &lock,
            Some(testkit::reuse_from(first.run_id)),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(second.executed().is_empty(), "bob reuses alice's run");

    // Bob can trace the output back to Alice's run, inputs and params.
    let out = second.steps[&"count".parse().unwrap()].outputs[&"out".parse().unwrap()];
    let prov = bob.provenance(out, true).await.unwrap();
    // Alice's run and Bob's own each made it; Bob's last run reused Alice's.
    assert_eq!(prov.producers.len(), 2);
    let p = prov
        .producers
        .iter()
        .find(|p| p.run_id == first.run_id)
        .expect("produced by alice's run");
    assert_eq!(p.reused_by, [second.run_id]);
    assert_eq!(p.step.as_str(), "count");
    let transform = &p.inputs[&"src".parse().unwrap()].items[0]
        .provenance
        .as_ref()
        .unwrap()
        .producers[0];
    assert_eq!(transform.step.as_str(), "transform");
    assert_eq!(
        transform.params[&"mode".parse().unwrap()],
        core_types::spec::ParamValue::Str("upper".into())
    );

    // And `latest_run` from either side sees Bob's run, the most recent.
    assert_eq!(alice.log().latest_run().await.unwrap(), Some(second.run_id));
}
