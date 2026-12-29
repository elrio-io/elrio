//! A step's software from a pixi folder (ARCHITECTURE.md §6.5): the folder's `pixi.toml` and `pixi.lock` are built
//! into a container on a pinned pixi image, installing the lock as it is.
//! The step's script stays one of its inputs, so editing it never rebuilds
//! the container.

use std::collections::BTreeMap;
use std::path::Path;

use core_types::exec::ImageRecipe;

/// The pixi image containers are built on, pinned by digest (pixi 0.86.0,
/// published 2026-12-04). Changing it builds every pixi container again.
pub const PIXI_IMAGE: &str = "ghcr.io/prefix-dev/pixi:0.86.0@sha256:6cfb5a02a0574a627495fd4b31e639342f8888d4fd54430072e09307c10f8a50";

/// The recipe for a pixi folder, `folder` being relative to `spec_dir`. A
/// missing file is named with what to do about it.
pub fn recipe(spec_dir: &Path, folder: &str) -> Result<ImageRecipe, String> {
    let dir = spec_dir.join(folder);
    let read = |name: &str, fix: &str| {
        std::fs::read(dir.join(name)).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => format!("{folder} has no {name}: {fix}"),
            _ => format!("cannot read {folder}/{name}: {e}"),
        })
    };
    let toml = read(
        "pixi.toml",
        "it lists the step's packages, such as `pixi init` then `pixi add r-base` makes",
    )?;
    let lock = read(
        "pixi.lock",
        &format!("run `pixi lock` in {folder}, and keep pixi.lock beside pixi.toml"),
    )?;
    let dockerfile = dockerfile(&toml, &lock);
    let tag = format!(
        "elrio-pixi:{}",
        blake3::hash(dockerfile.as_bytes()).to_hex()
    );
    let files = BTreeMap::from([
        ("Dockerfile".to_owned(), dockerfile.into_bytes()),
        ("pixi.lock".to_owned(), lock),
        ("pixi.toml".to_owned(), toml),
    ]);
    Ok(ImageRecipe { tag, files })
}

/// The Dockerfile. It names the digests of `pixi.toml` and `pixi.lock`, so its
/// own digest, the image's tag, changes whenever either does. The entrypoint
/// activates the environment, as conda's activation scripts expect, and then
/// runs the step's command. Packages' install scripts run, as conda runs
/// them: Bioconductor's data packages, such as GenomeInfoDbData, which
/// DESeq2 needs, download their data that way. They run only while the
/// image is built (decided 2026-12-18).
fn dockerfile(toml: &[u8], lock: &[u8]) -> String {
    format!(
        "FROM {PIXI_IMAGE}\n\
         LABEL elrio.pixi.toml=\"{toml}\" elrio.pixi.lock=\"{lock}\"\n\
         WORKDIR /env\n\
         COPY pixi.toml pixi.lock ./\n\
         RUN pixi install --locked --run-post-link-scripts \\\n \
         && pixi shell-hook --frozen -s bash > /env/activate.sh \\\n \
         && printf '#!/bin/bash\\nsource /env/activate.sh\\nexec \"$@\"\\n' > /env/entrypoint.sh \\\n \
         && chmod 0755 /env/entrypoint.sh \\\n \
         && rm -rf /root/.cache\n\
         ENTRYPOINT [\"/env/entrypoint.sh\"]\n",
        toml = blake3::hash(toml).to_hex(),
        lock = blake3::hash(lock).to_hex(),
    )
}

/// The images a spec's pixi steps need, one per folder, with the steps that
/// use each (ARCHITECTURE.md §6.7).
pub fn wanted(
    spec: &core_types::spec::Spec,
    spec_dir: &Path,
) -> Result<Vec<crate::builds::Wanted>, String> {
    let mut by_folder: BTreeMap<&str, Vec<core_types::StepId>> = BTreeMap::new();
    for (name, step) in &spec.steps {
        if let core_types::spec::SpecEnv::Pixi(folder) = &step.env {
            let id = name
                .as_str()
                .parse()
                .map_err(|e| format!("step {name}: {e}"))?;
            by_folder.entry(folder.as_str()).or_default().push(id);
        }
    }
    by_folder
        .into_iter()
        .map(|(folder, steps)| {
            Ok(crate::builds::Wanted {
                recipe: recipe(spec_dir, folder).map_err(|e| format!("step {}: {e}", steps[0]))?,
                folder: folder.to_owned(),
                steps,
                pipeline: spec.pipeline.clone(),
            })
        })
        .collect()
}
