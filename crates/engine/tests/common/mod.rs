//! Helpers shared by the engine's integration tests.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use core_types::plan::Lockfile;
use core_types::reuse::Actor;
use engine::catalogue::CatalogueError;
use engine::run::Engine;

/// The pipelines the test fixtures name.
const FIXTURE_PIPELINES: [&str; 4] = ["toy", "fanout", "rnaseq", "levels"];

/// Every run is of a pipeline in the catalogue (ARCHITECTURE.md §18), so
/// the fixtures' pipelines join this engine's catalogue. A pipeline that
/// has already joined this database is left as it is.
pub async fn join_catalogue(engine: &Engine) {
    for name in FIXTURE_PIPELINES {
        match engine
            .log()
            .catalogue()
            .add_pipeline(&name.parse().unwrap(), None, Actor::Operator)
            .await
        {
            Ok(_) | Err(CatalogueError::PipelineExists { .. }) => {}
            Err(e) => panic!("{name} could not join the catalogue: {e}"),
        }
    }
}

/// A plan from an inline spec names no pipeline: it is a plan of `toy`.
pub fn named(mut lock: Lockfile) -> Lockfile {
    lock.pipeline.get_or_insert_with(|| "toy".parse().unwrap());
    lock
}

/// `Engine::open`, with the fixtures' pipelines in its catalogue.
pub async fn open(
    root: &std::path::Path,
    cas: Option<&str>,
    db: &str,
    executor: std::sync::Arc<dyn core_types::exec::Executor>,
    parallelism: usize,
) -> engine::run::Result<Engine> {
    let engine = Engine::open(root, cas, db, executor, parallelism).await?;
    join_catalogue(&engine).await;
    Ok(engine)
}

/// `Engine::open_local`, with the fixtures' pipelines in its catalogue.
pub async fn open_local(
    root: &std::path::Path,
    db: &str,
    executor: std::sync::Arc<dyn core_types::exec::Executor>,
    parallelism: usize,
) -> engine::run::Result<Engine> {
    open(root, None, db, executor, parallelism).await
}

/// `Engine::open_remote`, with the fixtures' pipelines in its catalogue.
pub async fn open_remote(
    root: &std::path::Path,
    remote: cas::RemoteStore,
    cache_limit: Option<u64>,
    db: &str,
    executor: std::sync::Arc<dyn core_types::exec::Executor>,
    parallelism: usize,
) -> engine::run::Result<Engine> {
    let engine = Engine::open_remote(root, remote, cache_limit, db, executor, parallelism).await?;
    join_catalogue(&engine).await;
    Ok(engine)
}
