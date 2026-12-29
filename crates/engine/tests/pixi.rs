//! A step whose software comes from a pixi folder (ARCHITECTURE.md §6.5):
//! the container is built from its lock, and the script stays outside it.
//! No container runtime is needed: a stand-in records what would be built.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use core_types::exec::{ImageRecipe, ImageResolveError, ImageResolver, PinnedImage};
use core_types::plan::ResolvedEnv;
use core_types::spec::Spec;
use engine::resolve::{ResolveOptions, resolve};

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/pixi")
}

fn copy_fixture(dest: &Path) {
    for f in [
        "spec.json",
        "count.jq",
        "data/words.txt",
        "env/pixi.toml",
        "env/pixi.lock",
    ] {
        std::fs::create_dir_all(dest.join(f).parent().unwrap()).unwrap();
        std::fs::copy(fixture().join(f), dest.join(f)).unwrap();
    }
}

/// Records each image it is asked to build, and pins it to a digest made
/// from its tag.
#[derive(Debug, Default)]
struct Builds(Mutex<Vec<ImageRecipe>>);

impl ImageResolver for Builds {
    fn resolve(&self, image: &str) -> Result<PinnedImage, ImageResolveError> {
        Err(ImageResolveError {
            image: image.into(),
            message: "only builds here".into(),
        })
    }

    fn build(&self, recipe: &ImageRecipe) -> Result<PinnedImage, ImageResolveError> {
        self.0.lock().unwrap().push(recipe.clone());
        Ok(PinnedImage {
            digest: format!("sha256:{}", blake3::hash(recipe.tag.as_bytes()).to_hex()),
            platform: "linux/amd64".into(),
            pull_ref: None,
        })
    }
}

impl Builds {
    fn last(&self) -> ImageRecipe {
        self.0.lock().unwrap().last().unwrap().clone()
    }
}

fn plan(dir: &Path, images: &Builds) -> Result<core_types::plan::Lockfile, String> {
    let spec: Spec =
        serde_json::from_slice(&std::fs::read(dir.join("spec.json")).unwrap()).unwrap();
    resolve(
        &spec,
        ResolveOptions {
            spec_dir: dir,
            images,
            normalisers: &[],
            remote: &core_types::exec::NoRemote,
        },
    )
    .map_err(|e| e.to_string())
}

#[test]
fn a_steps_container_is_built_from_its_pixi_lock_on_a_pinned_pixi_image() {
    let tmp = tempfile::tempdir().unwrap();
    copy_fixture(tmp.path());
    let images = Builds::default();
    let lock = plan(tmp.path(), &images).unwrap();

    let recipe = images.last();
    let names: Vec<&str> = recipe.files.keys().map(String::as_str).collect();
    assert_eq!(names, ["Dockerfile", "pixi.lock", "pixi.toml"]);
    assert_eq!(
        recipe.files["pixi.lock"],
        std::fs::read(tmp.path().join("env/pixi.lock")).unwrap()
    );
    let dockerfile = String::from_utf8(recipe.files["Dockerfile"].clone()).unwrap();
    // The pixi image is pinned by digest, and the lock is installed as it is.
    assert!(
        dockerfile.contains("FROM ghcr.io/prefix-dev/pixi:0.86.0@sha256:"),
        "{dockerfile}"
    );
    assert!(dockerfile.contains("pixi install --locked"), "{dockerfile}");
    // Packages' install scripts run while building, as conda runs them:
    // Bioconductor's data packages download their data that way (decided
    // 2026-12-18).
    assert!(
        dockerfile.contains("--run-post-link-scripts"),
        "{dockerfile}"
    );
    assert!(recipe.tag.starts_with("elrio-pixi:"), "{}", recipe.tag);

    // The step runs in the built image, pinned like any other.
    let step = &lock.plan.steps[&"count".parse().unwrap()];
    assert_eq!(
        step.env,
        ResolvedEnv::Container {
            image_digest: format!("sha256:{}", blake3::hash(recipe.tag.as_bytes()).to_hex()),
            platform: "linux/amd64".into(),
        }
    );
}

#[test]
fn editing_the_script_keeps_the_container_and_editing_the_lock_builds_a_new_one() {
    let tmp = tempfile::tempdir().unwrap();
    copy_fixture(tmp.path());
    let images = Builds::default();
    let first = plan(tmp.path(), &images).unwrap();
    let tag = images.last().tag;

    // A new script: the same container, but the step's identity changes.
    std::fs::write(tmp.path().join("count.jq"), "length\n").unwrap();
    let second = plan(tmp.path(), &images).unwrap();
    assert_eq!(images.last().tag, tag);
    assert_ne!(first.plan_hash, second.plan_hash);

    // A new lock: another container.
    let lock = tmp.path().join("env/pixi.lock");
    let mut bytes = std::fs::read(&lock).unwrap();
    bytes.extend_from_slice(b"# changed\n");
    std::fs::write(&lock, bytes).unwrap();
    plan(tmp.path(), &images).unwrap();
    assert_ne!(images.last().tag, tag);
}

#[test]
fn a_pixi_folder_without_a_lock_says_to_run_pixi_lock() {
    let tmp = tempfile::tempdir().unwrap();
    copy_fixture(tmp.path());
    std::fs::remove_file(tmp.path().join("env/pixi.lock")).unwrap();
    let err = plan(tmp.path(), &Builds::default()).unwrap_err();
    assert!(
        err.contains("env has no pixi.lock") && err.contains("run `pixi lock` in env"),
        "{err}"
    );
}

#[test]
fn a_pixi_folder_without_pixi_toml_is_named() {
    let tmp = tempfile::tempdir().unwrap();
    copy_fixture(tmp.path());
    std::fs::remove_file(tmp.path().join("env/pixi.toml")).unwrap();
    let err = plan(tmp.path(), &Builds::default()).unwrap_err();
    assert!(err.contains("env has no pixi.toml"), "{err}");
}
