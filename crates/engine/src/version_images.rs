//! The exact images a published version of a pipeline runs (ARCHITECTURE.md
//! §17). Whoever publishes an image can move its tag to other software, so
//! a version records what each tag meant when it was published, or, for one
//! published before 2026-12-25 or without a container runtime, when it is
//! next launched.

use std::collections::{BTreeMap, BTreeSet};

use core_types::exec::{ImageRecipe, ImageResolveError, ImageResolver, PinnedImage};
use core_types::identity::ExecutorLock;
use core_types::plan::{Lockfile, ResolvedEnv};
use core_types::reuse::Actor;
use core_types::spec::{Spec, SpecEnv};

use crate::catalogue::{CatalogueEntry, CatalogueError};
use crate::run::{Engine, Result};

/// The images a spec names, apart from those built from pixi folders, which
/// their lock files pin.
pub fn named_images(spec: &Spec) -> BTreeSet<&str> {
    spec.steps
        .values()
        .filter_map(|s| match &s.env {
            SpecEnv::Container { image } => Some(image.as_str()),
            SpecEnv::Pixi(_) | SpecEnv::Process {} => None,
        })
        .collect()
}

/// A catalogue version's recorded images.
#[derive(Debug, Clone, Default)]
pub struct VersionImages {
    /// Such as `rnaseq 1.0`.
    pub version: String,
    /// By the name the pipeline gives them.
    pub pins: BTreeMap<String, PinnedImage>,
    /// The IDs of those the store keeps, for when no registry has them.
    pub kept: BTreeSet<String>,
}

/// Resolves a version's images to the ones recorded for it, and any it has
/// no record of as `inner` does.
#[derive(Debug)]
pub struct Recorded<'a> {
    pub images: &'a VersionImages,
    pub inner: &'a dyn ImageResolver,
}

impl ImageResolver for Recorded<'_> {
    fn resolve(&self, image: &str) -> std::result::Result<PinnedImage, ImageResolveError> {
        let Some(pin) = self.images.pins.get(image) else {
            return self.inner.resolve(image);
        };
        // Here already, or else by the registry's own fingerprint, which
        // names the same image on a machine whose runtime gives it another
        // ID, or else as the store keeps it.
        let named = pin.pull_ref.as_deref().unwrap_or(&pin.digest);
        let found = match self.inner.resolve(&pin.digest) {
            // A registry could take an ID for a name, so it is checked.
            Ok(p) if p.digest != pin.digest => Err(ImageResolveError {
                image: image.to_owned(),
                message: format!("{} is another image", p.digest),
            }),
            other => other,
        };
        let found = match found {
            Err(_) if pin.pull_ref.is_some() => self.inner.resolve(named),
            other => other,
        };
        match found {
            Ok(found) => Ok(PinnedImage {
                pull_ref: pin.pull_ref.clone().or(found.pull_ref),
                ..found
            }),
            Err(_) if self.images.kept.contains(&pin.digest) => Ok(pin.clone()),
            Err(e) => Err(ImageResolveError {
                image: image.to_owned(),
                message: format!(
                    "{} always runs {named}, whatever {image} names now, and it is neither on \
                     this machine, nor in the store, nor in a registry ({}). To use another \
                     image, publish a new version",
                    self.images.version, e.message
                ),
            }),
        }
    }

    fn build(&self, recipe: &ImageRecipe) -> std::result::Result<PinnedImage, ImageResolveError> {
        self.inner.build(recipe)
    }
}

/// The images a plan pinned, by the names the pipeline gives them.
fn images_in(spec: &Spec, lock: &Lockfile) -> BTreeMap<String, PinnedImage> {
    let mut out = BTreeMap::new();
    for (id, step) in &lock.plan.steps {
        let ResolvedEnv::Container {
            image_digest,
            platform,
        } = &step.env
        else {
            continue;
        };
        let named = spec.steps.iter().find(|(n, _)| n.as_str() == id.base());
        if let Some((_, declared)) = named
            && let SpecEnv::Container { image } = &declared.env
        {
            // Without a registry's fingerprint, a plan has the bare name.
            let pull_ref = lock.image_refs.get(id).filter(|r| r.contains('@'));
            out.insert(
                image.clone(),
                PinnedImage {
                    digest: image_digest.clone(),
                    platform: platform.clone(),
                    pull_ref: pull_ref.cloned(),
                },
            );
        }
    }
    out
}

impl Engine {
    /// The images recorded for a version.
    pub async fn version_images(&self, name: &str, version: &str) -> Result<VersionImages> {
        let pins = self.log().catalogue().images(name, version).await?;
        let mut kept = BTreeSet::new();
        for pin in pins.values() {
            let index = &self.inner().images;
            if index.get_image(&pin.digest, &pin.platform).await?.is_some() {
                kept.insert(pin.digest.clone());
            }
        }
        Ok(VersionImages {
            version: format!("{name} {version}"),
            pins,
            kept,
        })
    }

    /// Names for the images in `locks`, by ID, where a version in the
    /// catalogue names that exact image.
    pub async fn image_names(
        &self,
        locks: impl IntoIterator<Item = &ExecutorLock>,
    ) -> Result<BTreeMap<String, String>> {
        let ids: BTreeSet<&String> = locks
            .into_iter()
            .filter_map(|l| match l {
                ExecutorLock::Container { image_digest, .. } => Some(image_digest),
                ExecutorLock::Process {} => None,
            })
            .collect();
        if ids.is_empty() {
            return Ok(BTreeMap::new());
        }
        let ids: Vec<String> = ids.into_iter().cloned().collect();
        Ok(self.log().catalogue().image_names(&ids).await?)
    }

    /// Records which exact images a version that was just published runs, and
    /// returns every record. The store keeps each image first, so that the
    /// version still runs if its image is removed everywhere else.
    pub async fn record_published_images(
        &self,
        entry: &CatalogueEntry,
        images: &BTreeMap<String, PinnedImage>,
        by: &Actor,
    ) -> Result<BTreeMap<String, PinnedImage>> {
        let catalogue = self.log().catalogue();
        let there = catalogue
            .images(entry.name.as_str(), &entry.version)
            .await?;
        for (_, pin) in images.iter().filter(|(i, _)| !there.contains_key(*i)) {
            self.keep_image(&pin.digest, &pin.platform).await?;
        }
        Ok(catalogue
            .pin_images(&entry.name, &entry.version, images, by)
            .await?)
    }

    /// Records, for a plan of a published version, any image the version has
    /// no record of yet. The store keeps each image first, and one it cannot
    /// keep, because it is not on this machine, is not recorded: the version
    /// could then never run. Nor is anything recorded for a plan of other
    /// files, such as another install's version with this name. Returns the names of images for which the version
    /// has another image recorded than the plan runs.
    pub async fn record_launched_images(&self, lock: &Lockfile, by: &Actor) -> Result<Vec<String>> {
        let version = lock.pipeline_version.as_ref();
        let Some((name, version)) =
            version.and_then(|v| Some((v.name.as_ref()?, v.version.as_ref()?)))
        else {
            return Ok(Vec::new());
        };
        let catalogue = self.log().catalogue();
        let entry = match catalogue.find(name.as_str(), Some(version)).await {
            Ok(e) => e,
            // A lockfile's version may have been retired since, or be from
            // another install.
            Err(CatalogueError::Database(e)) => return Err(CatalogueError::Database(e).into()),
            Err(_) => return Ok(Vec::new()),
        };
        if lock.pipeline_version.as_ref().map(|v| &v.tree) != Some(&entry.tree) {
            return Ok(Vec::new());
        }
        let ran = images_in(&entry.spec, lock);
        let there = catalogue.images(name.as_str(), version).await?;
        let mut kept = BTreeMap::new();
        for (image, pin) in ran.iter().filter(|(i, _)| !there.contains_key(*i)) {
            if self.keep_if_here(&pin.digest, &pin.platform).await? {
                kept.insert(image.clone(), pin.clone());
            }
        }
        let recorded = catalogue.pin_images(name, version, &kept, by).await?;
        Ok(ran
            .into_iter()
            .filter(|(image, ran)| {
                recorded.get(image).is_some_and(|r| {
                    r.digest != ran.digest && (r.pull_ref != ran.pull_ref || r.pull_ref.is_none())
                })
            })
            .map(|(image, _)| image)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Knows some images by name, as a runtime and its registries do.
    #[derive(Debug)]
    struct Fake(BTreeMap<String, PinnedImage>);

    impl ImageResolver for Fake {
        fn resolve(&self, image: &str) -> std::result::Result<PinnedImage, ImageResolveError> {
            self.0.get(image).cloned().ok_or_else(|| ImageResolveError {
                image: image.into(),
                message: "not found".into(),
            })
        }
    }

    fn image(id: &str, pull_ref: Option<&str>) -> PinnedImage {
        PinnedImage {
            digest: id.into(),
            platform: "linux/amd64".into(),
            pull_ref: pull_ref.map(str::to_owned),
        }
    }

    fn recorded(kept: &[&str]) -> VersionImages {
        VersionImages {
            version: "rnaseq 1.0".into(),
            pins: [(
                "star:2.7".into(),
                image("sha256:old", Some("star@sha256:r")),
            )]
            .into(),
            kept: kept.iter().map(|k| (*k).to_owned()).collect(),
        }
    }

    fn resolve(
        images: &VersionImages,
        known: &[(&str, PinnedImage)],
    ) -> std::result::Result<PinnedImage, ImageResolveError> {
        let known = known.iter().map(|(n, p)| ((*n).to_owned(), p.clone()));
        let inner = Fake(known.collect());
        Recorded {
            images,
            inner: &inner,
        }
        .resolve("star:2.7")
    }

    /// The tag now names other software, wherever the recorded image is.
    #[test]
    fn a_moved_tag_never_changes_a_recorded_image() {
        let moved = ("star:2.7", image("sha256:new", None));
        let old = image("sha256:old", Some("star@sha256:r"));
        let here = [moved.clone(), ("sha256:old", image("sha256:old", None))];
        assert_eq!(resolve(&recorded(&[]), &here).unwrap(), old);
        // Pulled by a runtime that gives it another ID.
        let other = image("sha256:same-image", Some("star@sha256:r"));
        let pulled = [moved.clone(), ("star@sha256:r", other.clone())];
        assert_eq!(resolve(&recorded(&[]), &pulled).unwrap(), other);
        // Only the store has it.
        let only_moved = [moved];
        assert_eq!(
            resolve(&recorded(&["sha256:old"]), &only_moved).unwrap(),
            old
        );
        // Nobody has it: refused, never replaced.
        let err = resolve(&recorded(&[]), &only_moved).unwrap_err();
        assert!(err.message.contains("rnaseq 1.0 always runs"), "{err}");
    }
}
