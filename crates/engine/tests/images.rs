//! Container images kept in the store (ARCHITECTURE.md §6.6). Run with
//! `ELRIO_TEST_DOCKER=1`.
//!
//! Each test builds images of its own on `alpine:3.20` (or
//! `ELRIO_TEST_IMAGE`), with a label that makes their IDs unique, so that
//! removing them never touches another test's images.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::process::Command;
use std::sync::Arc;

use core_types::image::ImageArchive;
use engine::run::Engine;
use executor_local::{ContainerExecutor, ContainerRuntime};

fn enabled() -> bool {
    std::env::var_os("ELRIO_TEST_DOCKER").is_some()
}

fn base() -> String {
    std::env::var("ELRIO_TEST_IMAGE").unwrap_or_else(|_| "alpine:3.20".into())
}

fn docker(args: &[&str]) -> String {
    let out = Command::new("docker").args(args).output().unwrap();
    assert!(
        out.status.success(),
        "docker {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// An image of this test's own: `base` plus a file, labelled uniquely.
/// Returns its ID, platform and tag; removing the tag removes the image.
fn own_image(dir: &std::path::Path, file: &str) -> (String, String, String) {
    let unique = ulid::Ulid::generate().to_string().to_lowercase();
    let ctx = dir.join(&unique);
    std::fs::create_dir_all(&ctx).unwrap();
    std::fs::write(ctx.join(file), format!("{unique}\n")).unwrap();
    std::fs::write(
        ctx.join("Dockerfile"),
        format!(
            "FROM {}\nLABEL elrio.test=\"{unique}\"\nCOPY {file} /{file}\n",
            base()
        ),
    )
    .unwrap();
    let tag = format!("elrio-test-image:{unique}");
    docker(&["build", "-q", "-t", &tag, ctx.to_str().unwrap()]);
    let id = docker(&["image", "inspect", "--format", "{{.Id}}", &tag]);
    let platform = docker(&[
        "image",
        "inspect",
        "--format",
        "{{.Os}}/{{.Architecture}}",
        &tag,
    ]);
    (id, platform, tag)
}

fn present(id: &str) -> bool {
    Command::new("docker")
        .args(["image", "inspect", id])
        .output()
        .unwrap()
        .status
        .success()
}

async fn engine(root: &std::path::Path) -> Engine {
    let rt = ContainerRuntime::detect().expect("docker or podman");
    Engine::open_local(
        root,
        &testkit::fresh_db(),
        Arc::new(ContainerExecutor::new(rt)),
        2,
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn an_image_keeps_its_id_through_the_store() {
    if !enabled() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(&dir.path().join("store")).await;
    let (id, platform, tag) = own_image(dir.path(), "one.txt");

    let kept = engine.keep_image(&id, &platform).await.unwrap();
    assert!(kept.saved, "a new image is saved");
    // Kept once: asking again finds it.
    assert!(!engine.keep_image(&id, &platform).await.unwrap().saved);

    docker(&["image", "rm", &tag]);
    assert!(!present(&id));
    assert!(engine.load_image(&id, &platform).await.unwrap());
    assert!(present(&id), "loaded from the store under the same ID");
    docker(&["image", "rm", &id]);
}

#[tokio::test]
async fn an_image_not_in_the_store_is_not_loaded() {
    if !enabled() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(&dir.path().join("store")).await;
    let missing = format!("sha256:{}", "0".repeat(64));
    assert!(!engine.load_image(&missing, "linux/amd64").await.unwrap());
}

#[tokio::test]
async fn a_layer_shared_by_two_images_is_stored_once() {
    if !enabled() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(&dir.path().join("store")).await;
    let (a, platform, ta) = own_image(dir.path(), "a.txt");
    let (b, _, tb) = own_image(dir.path(), "b.txt");

    let ka = engine.keep_image(&a, &platform).await.unwrap();
    let kb = engine.keep_image(&b, &platform).await.unwrap();
    let files = |archive: &ImageArchive| -> std::collections::BTreeSet<_> {
        archive.files().map(|(_, d, _)| d).collect()
    };
    let (fa, fb) = (files(&ka.archive), files(&kb.archive));
    // The base image's layer is in both, and is the same file in the store.
    let shared: Vec<_> = fa.intersection(&fb).collect();
    assert!(!shared.is_empty(), "{fa:?} {fb:?}");
    // The second image added only what the first did not have.
    assert!(kb.bytes_added < kb.archive.size(), "{kb:?}");
    for tag in [ta, tb] {
        docker(&["image", "rm", &tag]);
    }
}
