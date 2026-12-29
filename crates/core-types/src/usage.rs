//! What an attempt used (ARCHITECTURE.md §6.4). Never hashed: usage is
//! invisible to the task and outside its identity.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::spec::Resources;

/// How a figure was obtained.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Accuracy {
    /// Counted by the operating system.
    Exact,
    /// The highest of the readings, or a total estimated from them.
    Sampled,
    /// The peak of the biggest single program in the step, not their sum.
    LargestProcess,
}

/// One figure and how it was obtained.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Figure {
    pub value: u64,
    pub accuracy: Accuracy,
}

impl Figure {
    pub fn exact(value: u64) -> Self {
        Self {
            value,
            accuracy: Accuracy::Exact,
        }
    }

    pub fn sampled(value: u64) -> Self {
        Self {
            value,
            accuracy: Accuracy::Sampled,
        }
    }
}

/// What a running attempt has used so far. Executors send one every
/// reading interval and a last one before `execute` returns.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Reading {
    pub elapsed_ms: u64,
    pub cpu_usec: Option<Figure>,
    /// Memory with file cache: what the kernel counts against the step.
    pub memory_bytes: Option<Figure>,
    pub memory_peak_bytes: Option<Figure>,
    /// Memory the step needs and cannot give back: without file cache.
    /// Absent in readings recorded before 2026-12-06.
    #[serde(default)]
    pub memory_in_use_bytes: Option<Figure>,
    #[serde(default)]
    pub memory_in_use_peak_bytes: Option<Figure>,
    /// Output and temporary folders only, never the staged inputs.
    pub scratch_bytes: Option<Figure>,
    pub scratch_peak_bytes: Option<Figure>,
}

/// What one attempt used, as recorded in the history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Usage {
    /// What the step asked for.
    pub requested: Resources,
    pub wall_ms: u64,
    pub cpu_usec: Option<Figure>,
    /// With file cache.
    pub memory_peak_bytes: Option<Figure>,
    /// Without file cache; absent in usage recorded before 2026-12-06.
    #[serde(default)]
    pub memory_in_use_peak_bytes: Option<Figure>,
    pub scratch_peak_bytes: Option<Figure>,
    /// False when this is a lost worker's last heartbeat reading rather than
    /// the attempt's final one.
    pub complete: bool,
    /// The machine it ran on; absent in usage recorded before 2026-12-15.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<Machine>,
}

/// The machine an attempt ran on, and whether its image was emulated: built
/// for another processor, as most bioinformatics images are on an Apple
/// Silicon Mac (ARCHITECTURE.md §6.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Machine {
    /// The operating system elrio ran on, as Rust names it: `linux` or
    /// `macos`.
    pub os: String,
    /// Where the step ran, in images' terms, such as `linux/arm64`: the
    /// container runtime's machine for a container, this one for a process.
    pub platform: String,
    /// The image's platform, for a container, such as `linux/amd64`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_platform: Option<String>,
    /// True when the image was built for another processor, so it ran under
    /// emulation: often 2 to 5 times slower.
    pub emulated: bool,
}

/// A processor's name in images' terms: `aarch64` is `arm64`, `x86_64` is
/// `amd64`.
pub fn image_arch(arch: &str) -> &str {
    match arch {
        "aarch64" => "arm64",
        "x86_64" | "x86-64" => "amd64",
        other => other,
    }
}

/// `os/arch` in images' terms, dropping a variant such as `/v8`.
fn image_platform(platform: &str) -> String {
    let mut parts = platform.split('/');
    let os = parts.next().unwrap_or_default();
    let arch = image_arch(parts.next().unwrap_or_default());
    format!("{os}/{arch}")
}

impl Machine {
    /// A process run on this machine, which is never emulated.
    pub fn here() -> Self {
        let os = match std::env::consts::OS {
            "macos" => "darwin",
            other => other,
        };
        Self {
            os: std::env::consts::OS.to_owned(),
            platform: format!("{os}/{}", image_arch(std::env::consts::ARCH)),
            image_platform: None,
            emulated: false,
        }
    }

    /// A container: `runtime` is the container runtime's own `os/arch`
    /// (`docker info`), `image` the image's platform.
    pub fn for_container(os: &str, runtime: &str, image: &str) -> Self {
        let platform = image_platform(runtime);
        let emulated = platform != image_platform(image);
        Self {
            os: os.to_owned(),
            platform,
            image_platform: Some(image.to_owned()),
            emulated,
        }
    }
}

impl Usage {
    pub fn from_reading(reading: &Reading, requested: Resources, complete: bool) -> Self {
        Self {
            requested,
            wall_ms: reading.elapsed_ms,
            cpu_usec: reading.cpu_usec,
            memory_peak_bytes: reading.memory_peak_bytes,
            memory_in_use_peak_bytes: reading.memory_in_use_peak_bytes,
            scratch_peak_bytes: reading.scratch_peak_bytes,
            complete,
            machine: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_recorded_before_memory_in_use_still_reads() {
        // As written into the history before 2026-12-06.
        let usage: Usage = serde_json::from_str(
            r#"{"requested":{"cpus":1,"memory_mb":2000},"wall_ms":252979,
                "cpu_usec":{"value":14153687,"accuracy":"exact"},
                "memory_peak_bytes":{"value":2097172480,"accuracy":"exact"},
                "scratch_peak_bytes":null,"complete":true}"#,
        )
        .unwrap();
        assert_eq!(usage.memory_in_use_peak_bytes, None);
        assert_eq!(usage.memory_peak_bytes.map(|f| f.value), Some(2097172480));
        let reading: Reading = serde_json::from_str(
            r#"{"elapsed_ms":5000,"cpu_usec":null,"memory_bytes":null,
                "memory_peak_bytes":null,"scratch_bytes":null,"scratch_peak_bytes":null}"#,
        )
        .unwrap();
        assert_eq!(reading.memory_in_use_bytes, None);
        assert_eq!(reading.memory_in_use_peak_bytes, None);
    }

    #[test]
    fn an_amd64_image_on_an_arm64_machine_is_emulated() {
        // Docker Desktop on an Apple Silicon Mac says aarch64; images say arm64.
        let m = Machine::for_container("macos", "linux/aarch64", "linux/amd64");
        assert_eq!(m.platform, "linux/arm64");
        assert_eq!(m.image_platform.as_deref(), Some("linux/amd64"));
        assert!(m.emulated);
        assert!(!Machine::for_container("linux", "linux/x86_64", "linux/amd64").emulated);
        assert!(!Machine::for_container("macos", "linux/aarch64", "linux/arm64/v8").emulated);
        assert!(Machine::for_container("linux", "linux/x86_64", "linux/arm64").emulated);
    }

    #[test]
    fn usage_recorded_before_machines_still_reads() {
        let usage: Usage = serde_json::from_str(
            r#"{"requested":{"cpus":1,"memory_mb":2000},"wall_ms":1,"cpu_usec":null,
                "memory_peak_bytes":null,"memory_in_use_peak_bytes":null,
                "scratch_peak_bytes":null,"complete":true}"#,
        )
        .unwrap();
        assert_eq!(usage.machine, None);
    }

    #[test]
    fn usage_keeps_both_memory_peaks() {
        let reading = Reading {
            elapsed_ms: 1,
            memory_peak_bytes: Some(Figure::exact(2000)),
            memory_in_use_peak_bytes: Some(Figure::sampled(200)),
            ..Reading::default()
        };
        let usage = Usage::from_reading(
            &reading,
            Resources {
                cpus: 1,
                memory_mb: 1,
            },
            true,
        );
        assert_eq!(usage.memory_peak_bytes, Some(Figure::exact(2000)));
        assert_eq!(usage.memory_in_use_peak_bytes, Some(Figure::sampled(200)));
    }
}
