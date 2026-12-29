//! Local executors (ARCHITECTURE.md §6): host processes (tests) and
//! containers via docker/podman.

mod cgroup;
mod container;
mod meter;
mod process;
mod signal;

pub use container::{ContainerExecutor, ContainerRuntime, LocalExecutor, NoAnswer, answers};
pub use process::ProcessExecutor;
