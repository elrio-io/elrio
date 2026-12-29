//! Whether a plan's steps fit where they will run (ARCHITECTURE.md §6.4):
//! Docker Desktop gives its Linux machine a fixed share of memory, often 8 GB,
//! and a step that asks for more is stopped when it uses more. elrio warns
//! before the run instead of failing an hour in.

use std::collections::BTreeMap;

use core_types::StepId;
use core_types::plan::{Lockfile, ResolvedEnv};

/// This machine's memory in MB, or `None` if it cannot say. Blocking.
pub fn machine_memory_mb() -> Option<u64> {
    if cfg!(target_os = "macos") {
        let out = std::process::Command::new("/usr/sbin/sysctl")
            .args(["-n", "hw.memsize"])
            .output()
            .ok()?;
        let bytes: u64 = String::from_utf8(out.stdout).ok()?.trim().parse().ok()?;
        return Some(bytes / (1024 * 1024));
    }
    let info = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = info.lines().find_map(|l| l.strip_prefix("MemTotal:"))?;
    let kb: u64 = line.trim().trim_end_matches("kB").trim().parse().ok()?;
    Some(kb / 1024)
}

/// The memory that the steps running on this machine asked for, so that
/// together they never ask for more than it has. Like a worker's, a step that
/// asks for more than all of it takes all of it, and so runs by itself.
#[derive(Debug)]
pub(crate) struct MemoryBudget {
    /// The machine's; `None` when unknown, which limits nothing.
    machine: Option<u64>,
    /// What each running step takes of the machine, and of what its
    /// containers can have, where that is less.
    taken: BTreeMap<StepId, (u64, u64)>,
}

impl MemoryBudget {
    pub(crate) fn new(machine: Option<u64>) -> Self {
        Self {
            machine,
            taken: BTreeMap::new(),
        }
    }

    /// Takes `asks` MB for `step` and answers true, or takes nothing if that
    /// is not free now. `containers` is what all containers together can
    /// have, for a step that runs in one.
    pub(crate) fn take(&mut self, step: &StepId, asks: u64, containers: Option<u64>) -> bool {
        let of = |limit: Option<u64>| limit.map_or(0, |l| asks.min(l));
        let (machine, container) = (of(self.machine), of(containers));
        let used = self
            .taken
            .values()
            .fold((0u64, 0u64), |u, t| (u.0 + t.0, u.1 + t.1));
        let fits =
            |used: u64, take: u64, limit: Option<u64>| limit.is_none_or(|l| used + take <= l);
        let free = fits(used.0, machine, self.machine) && fits(used.1, container, containers);
        if free {
            self.taken.insert(step.clone(), (machine, container));
        }
        free
    }

    /// `step` has ended.
    pub(crate) fn give_back(&mut self, step: &StepId) {
        self.taken.remove(step);
    }
}

/// A step's whole number of megabytes with thousands separated: `16,000`.
fn mb(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// One warning per step (all its tasks together) whose memory request is
/// more than `limit` says its environment has, in plan order. `limit`
/// answers `None` where nothing limits memory.
pub fn memory_warnings(
    lock: &Lockfile,
    limit: impl Fn(&ResolvedEnv) -> Option<u64>,
) -> Vec<String> {
    let mut over: BTreeMap<&str, (u64, u64)> = BTreeMap::new();
    for (id, step) in &lock.plan.steps {
        let asks = lock.resources.get(id).map_or(0, |r| r.memory_mb);
        let Some(has) = limit(&step.env) else {
            continue;
        };
        if asks > has {
            let name = id.as_str().split('[').next().unwrap_or_default();
            let e = over.entry(name).or_insert((asks, has));
            e.0 = e.0.max(asks);
        }
    }
    over.into_iter()
        .map(|(name, (asks, has))| {
            format!(
                "{name} asks for {} MB of memory, but Docker has {} MB, so it would be stopped if it used more. Give Docker more memory in Docker Desktop's Settings, under Resources, or run it on the team's install.",
                mb(asks),
                mb(has)
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::MemoryBudget;

    /// The steps that start, of these asks in this order, with 100 MB on the
    /// machine and `containers` for containers.
    fn start(containers: Option<u64>, asks: &[u64]) -> Vec<bool> {
        let mut budget = MemoryBudget::new(Some(100));
        asks.iter()
            .enumerate()
            .map(|(i, a)| budget.take(&format!("s{i}").parse().unwrap(), *a, containers))
            .collect()
    }

    #[test]
    fn steps_start_while_their_memory_is_free() {
        assert_eq!(start(None, &[60, 60, 40, 1]), [true, false, true, false]);
        // More than all of it: by itself, before or after others.
        assert_eq!(start(None, &[500, 1]), [true, false]);
        assert_eq!(start(None, &[1, 500]), [true, false]);
    }

    #[test]
    fn containers_share_what_docker_has() {
        assert_eq!(start(Some(50), &[30, 30, 20]), [true, false, true]);
        assert_eq!(start(Some(50), &[80, 1]), [true, false]);
        // Docker on Linux has all of the machine's.
        assert_eq!(start(Some(100), &[60, 60, 40]), [true, false, true]);
    }

    #[test]
    fn memory_is_free_again_once_a_step_ends() {
        let mut budget = MemoryBudget::new(Some(100));
        let (a, b) = ("a".parse().unwrap(), "b".parse().unwrap());
        assert!(budget.take(&a, 80, None) && !budget.take(&b, 80, None));
        budget.give_back(&a);
        assert!(budget.take(&b, 80, None));
    }

    #[test]
    fn this_machine_says_how_much_memory_it_has() {
        assert!(super::machine_memory_mb().unwrap() > 256);
    }

    #[test]
    fn megabytes_are_written_with_thousands_separated() {
        assert_eq!(super::mb(7), "7");
        assert_eq!(super::mb(7_839), "7,839");
        assert_eq!(super::mb(16_000), "16,000");
        assert_eq!(super::mb(1_048_576), "1,048,576");
    }
}
