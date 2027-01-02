//! The sizes of worker machine, and how many of each to have
//! (ARCHITECTURE.md §14.3). The same on every cloud.

use core_types::plan::Lockfile;
use engine::queue::Asked;
use serde::Deserialize;

/// A size of worker machine.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Size {
    /// What the cloud says it has, which is how people name it.
    pub memory_gb: u64,
    pub cpus: u32,
    /// What steps get of it. A worker of this size takes only what fits that,
    /// whatever its own machine measures, so that it and the pool agree.
    pub steps_memory_mb: u64,
    /// The cloud's names of machines like this.
    pub machine_types: Vec<String>,
}

impl Size {
    fn fits(&self, cpus: u32, memory_mb: u64) -> bool {
        cpus <= self.cpus && memory_mb <= self.steps_memory_mb
    }
}

/// What to do about the machines.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// How many to launch of each size.
    pub launch: Vec<u64>,
    /// How many of each size must make room for larger ones.
    pub make_room: Vec<u64>,
    /// Waiting steps that fit no size, if any.
    pub too_large: Option<Asked>,
}

/// The machines of a size that take steps, and what the steps on them ask for.
#[derive(Debug, Clone, Default)]
pub struct Have {
    pub machines: u64,
    pub jobs: Vec<Asked>,
}

/// The places for machines, of which there are only so many.
#[derive(Debug, Clone, Copy)]
pub struct Places {
    pub free: u64,
    /// Those of machines that take no more steps.
    pub coming: u64,
}

/// What the steps need of each of `sizes`, smallest first, beside the machines
/// that they `have`. A running step counts for the machine that it is on, and
/// any other for the smallest size that fits it. A size gets as many machines
/// as its steps' CPUs fill, or, if it isn't the smallest, their memory. When
/// there are too few places, the sizes take turns, the largest first, so that
/// none goes without.
pub fn plan(sizes: &[Size], asked: &[Asked], have: &[Have], places: Places) -> Plan {
    let n = sizes.len();
    let mut plan = Plan {
        launch: vec![0; n],
        make_room: vec![0; n],
        too_large: None,
    };
    let (mut cpus, mut memory, mut waits) = (vec![0; n], vec![0; n], vec![false; n]);
    // The CPUs and memory of the steps that no machine has yet.
    let mut open = vec![(0, 0); n];
    let mut placed = Vec::new();
    for (i, h) in have.iter().enumerate() {
        // A step that is larger than its machine takes all of it, not more.
        let all = |of: fn(&Asked) -> u64| h.jobs.iter().map(of).sum::<u64>();
        cpus[i] = all(Asked::all_cpus).min(h.machines * u64::from(sizes[i].cpus));
        memory[i] = all(Asked::all_memory_mb).min(h.machines * sizes[i].steps_memory_mb);
        placed.extend(h.jobs.iter().copied());
    }
    for a in &without(asked.to_vec(), &placed) {
        match sizes.iter().position(|s| s.fits(a.cpus, a.memory_mb)) {
            Some(i) => {
                open[i].0 += a.all_cpus();
                open[i].1 += a.all_memory_mb();
                waits[i] |= a.queued > 0;
            }
            None if a.queued > 0 => plan.too_large = Some(*a),
            None => {}
        }
    }

    // What larger machines have to spare serves smaller steps too, but a
    // worker keeps it for the steps of its own size while any wait.
    let (mut need, mut waiting) = (vec![0; n], false);
    let mut spare = (0, 0);
    for i in (0..n).rev() {
        let served = served(open[i], spare);
        spare = (spare.0 - served.0, spare.1 - served.1);
        cpus[i] += open[i].0 - served.0;
        memory[i] += open[i].1 - served.1;
        let (each_cpus, each_memory) = (u64::from(sizes[i].cpus), sizes[i].steps_memory_mb);
        need[i] = cpus[i].div_ceil(each_cpus.max(1));
        if i > 0 {
            need[i] = need[i].max(memory[i].div_ceil(each_memory.max(1)));
        }
        waiting |= waits[i];
        if waiting {
            spare = (0, 0);
        } else {
            let has = have[i].machines;
            spare.0 += (has * each_cpus).saturating_sub(cpus[i]);
            spare.1 += (has * each_memory).saturating_sub(memory[i]);
        }
    }

    let all = have.iter().map(|h| h.machines).sum::<u64>() + places.free + places.coming;
    let mut target = vec![0; n];
    let mut given = 0;
    while given < all {
        let before = given;
        for i in (0..n).rev() {
            if target[i] < need[i] && given < all {
                target[i] += 1;
                given += 1;
            }
        }
        if given == before {
            break;
        }
    }

    let Places {
        mut free,
        mut coming,
    } = places;
    for i in (0..n).rev() {
        let missing = target[i].saturating_sub(have[i].machines);
        plan.launch[i] = missing.min(free);
        free -= plan.launch[i];
        let mut short = missing - plan.launch[i];
        let soon = short.min(coming);
        coming -= soon;
        short -= soon;
        for j in 0..i {
            let extra = have[j]
                .machines
                .saturating_sub(target[j] + plan.make_room[j]);
            let go = extra.min(short);
            plan.make_room[j] += go;
            short -= go;
        }
    }
    plan
}

/// How much of `open`, the CPUs and memory that steps ask for, finds room in
/// `spare`: the same portion of both, since a step needs both at once.
fn served(open: (u64, u64), spare: (u64, u64)) -> (u64, u64) {
    let mut served = (open.0.min(spare.0), open.1.min(spare.1));
    if open.1 > spare.1 {
        served.0 = served.0.min(open.0.saturating_mul(spare.1) / open.1);
    }
    if open.0 > spare.0 {
        served.1 = served.1.min(open.1.saturating_mul(spare.0) / open.0);
    }
    served
}

/// Takes the running jobs in `placed` off `asked`: a machine has them, so they
/// need no other. Those that `asked` still has as queued were taken since it
/// was counted.
pub fn without(mut asked: Vec<Asked>, placed: &[Asked]) -> Vec<Asked> {
    for l in placed {
        let same = |a: &&mut Asked| (a.cpus, a.memory_mb) == (l.cpus, l.memory_mb);
        if let Some(a) = asked.iter_mut().find(same) {
            let since = l.running.saturating_sub(a.running);
            a.running = a.running.saturating_sub(l.running);
            a.queued = a.queued.saturating_sub(since);
        }
    }
    asked
}

fn gb(mb: u64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let gb = mb as f64 / 1000.0;
    format!("{:.1}", gb).trim_end_matches(".0").to_owned()
}

fn processors(n: u32) -> String {
    format!("{n} processor{}", if n == 1 { "" } else { "s" })
}

/// That what asks for this fits no machine allowed, and what to do. `sizes`
/// are all that there are, of which the first `allowed` may start.
pub fn no_machine(cpus: u32, memory_mb: u64, sizes: &[Size], allowed: usize) -> String {
    let asks = format!(
        "asks for {} GB of memory and {}",
        gb(memory_mb),
        processors(cpus)
    );
    let largest = allowed.checked_sub(1).and_then(|i| sizes.get(i));
    let Some(largest) = largest else {
        return asks;
    };
    let larger = sizes[allowed..].iter().find(|s| s.fits(cpus, memory_mb));
    let way_out = match larger {
        Some(s) => format!(
            "An admin can allow larger ones, which cost more: `elrio cloud upgrade --largest-worker-gb {}`",
            s.memory_gb
        ),
        None => "elrio has none that is large enough, so the step has to ask for less".to_owned(),
    };
    format!(
        "{asks}, but the largest worker machine allowed here has {} GB, of which steps get {}, and {}. {way_out}",
        largest.memory_gb,
        gb(largest.steps_memory_mb),
        processors(largest.cpus)
    )
}

/// What is said of each step of `lock` that fits no machine allowed.
pub fn too_large(lock: &Lockfile, sizes: &[Size], allowed: usize) -> Vec<String> {
    let mut steps = std::collections::BTreeMap::new();
    for (id, _) in lock.envs() {
        let Some(r) = lock.resources.get(&id) else {
            continue;
        };
        if !sizes[..allowed].iter().any(|s| s.fits(r.cpus, r.memory_mb)) {
            steps
                .entry(id.base().to_owned())
                .or_insert((r.cpus, r.memory_mb));
        }
    }
    steps
        .into_iter()
        .map(|(step, (cpus, mb))| format!("{step} {}", no_machine(cpus, mb, sizes, allowed)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn size(memory_gb: u64, cpus: u32) -> Size {
        Size {
            memory_gb,
            cpus,
            steps_memory_mb: memory_gb / 32 * 29_000,
            machine_types: vec![format!("m{memory_gb}")],
        }
    }

    fn sizes() -> [Size; 3] {
        [size(32, 8), size(64, 8), size(128, 16)]
    }

    fn asked(cpus: u32, gb: u64, queued: u64, running: u64) -> Asked {
        Asked {
            cpus,
            memory_mb: gb * 1000,
            queued,
            running,
        }
    }

    /// Nothing is known of what runs on them.
    fn machines(have: [u64; 3]) -> Vec<Have> {
        let jobs = Vec::new;
        have.map(|machines| Have {
            machines,
            jobs: jobs(),
        })
        .into()
    }

    /// What is launched and what makes room, of a limit of `most` machines.
    fn what(asked: &[Asked], have: [u64; 3], most: u64) -> ([u64; 3], [u64; 3]) {
        let free = most - have.iter().sum::<u64>();
        let p = plan(&sizes(), asked, &machines(have), Places { free, coming: 0 });
        (
            p.launch.try_into().unwrap(),
            p.make_room.try_into().unwrap(),
        )
    }

    const NONE: [u64; 3] = [0; 3];

    #[test]
    fn each_step_counts_for_the_smallest_machine_that_fits_it() {
        let steps = [asked(2, 4, 8, 0), asked(6, 40, 2, 0), asked(12, 8, 1, 0)];
        // 16 CPUs, 12 CPUs that need 64 GB, and 12 that need 16 processors.
        assert_eq!(what(&steps, NONE, 9), ([2, 2, 1], NONE));
        // To the megabyte, as a worker of that size counts.
        let edge = |mb| Asked {
            memory_mb: mb,
            ..asked(1, 0, 1, 0)
        };
        assert_eq!(what(&[edge(29_000)], NONE, 9).0, [1, 0, 0]);
        assert_eq!(what(&[edge(29_001)], NONE, 9).0, [0, 1, 0]);
        assert_eq!(what(&[], NONE, 9), (NONE, NONE));
    }

    #[test]
    fn a_larger_machine_with_room_serves_small_steps_unless_large_ones_wait() {
        let small = asked(2, 4, 4, 0);
        assert_eq!(what(&[small], [0, 1, 0], 9).0, NONE);
        assert_eq!(
            what(&[small, asked(4, 40, 0, 1)], [0, 1, 0], 9).0,
            [1, 0, 0]
        );
        assert_eq!(
            what(&[asked(2, 4, 2, 0), asked(4, 40, 0, 1)], [0, 1, 0], 9).0,
            NONE
        );
        assert_eq!(
            what(&[asked(2, 4, 2, 0), asked(4, 40, 1, 0)], [0, 1, 0], 9).0,
            [1, 0, 0]
        );
    }

    #[test]
    fn small_machines_make_room_for_a_step_that_needs_a_larger_one() {
        let many = asked(2, 4, 100, 16);
        assert_eq!(
            what(&[many, asked(4, 40, 1, 0)], [4, 0, 0], 4),
            (NONE, [1, 0, 0])
        );
        // The sizes share the places evenly, for as long as both have steps.
        assert_eq!(
            what(&[many, asked(8, 40, 9, 0)], [4, 0, 0], 4),
            (NONE, [2, 0, 0])
        );
        assert_eq!(
            what(&[many, asked(8, 40, 9, 1)], [2, 2, 0], 4),
            (NONE, NONE)
        );
        // With one place, the larger machine gets it: it can run all steps.
        assert_eq!(
            what(&[many, asked(8, 40, 1, 0)], [1, 0, 0], 1),
            (NONE, [1, 0, 0])
        );
        // And never the other way round.
        assert_eq!(what(&[many], [0, 4, 0], 4), (NONE, NONE));
    }

    #[test]
    fn a_running_step_counts_for_the_machine_that_it_is_on() {
        let places = Places { free: 3, coming: 0 };
        let launch = |on: Asked, all: &[Asked]| {
            let mut have = machines([0, 1, 0]);
            have[1].jobs = vec![on];
            plan(&sizes(), all, &have, places).launch
        };
        // Small steps fill the large machine's processors, or its memory.
        let large = asked(2, 40, 1, 0);
        let small = asked(2, 4, 0, 4);
        assert_eq!(launch(small, &[small]), NONE);
        assert_eq!(launch(small, &[small, large]), [0, 1, 0]);
        let small = asked(1, 10, 0, 5);
        assert_eq!(launch(small, &[small, large]), [0, 1, 0]);
        // Here both fit.
        let small = asked(1, 10, 0, 1);
        assert_eq!(launch(small, &[small, large]), NONE);
        // A worker that an older elrio started takes steps that are too large.
        let huge = asked(8, 200, 0, 1);
        assert_eq!(launch(huge, &[huge]), NONE);
    }

    #[test]
    fn large_steps_that_memory_keeps_apart_get_machines_of_their_own() {
        assert_eq!(what(&[asked(2, 50, 4, 0)], NONE, 9).0, [0, 4, 0]);
        assert_eq!(what(&[asked(2, 50, 4, 0)], NONE, 3).0, [0, 3, 0]);
        // Small ones are counted by their processors alone.
        assert_eq!(what(&[asked(2, 20, 4, 0)], NONE, 9).0, [1, 0, 0]);
    }

    #[test]
    fn a_place_that_is_coming_free_is_waited_for() {
        let steps = [asked(2, 4, 100, 0), asked(8, 40, 1, 0)];
        let coming = Places { free: 0, coming: 1 };
        let p = plan(&sizes(), &steps, &machines([3, 0, 0]), coming);
        assert_eq!((p.launch, p.make_room), (vec![0; 3], vec![0; 3]));
        // Nor does a small machine take it, should AWS have no large one.
        let free = Places { free: 1, coming: 0 };
        let p = plan(&sizes(), &steps, &machines([3, 0, 0]), free);
        assert_eq!(p.launch, [0, 1, 0]);
    }

    #[test]
    fn a_step_larger_than_any_machine_is_named_and_starts_none() {
        let huge = asked(4, 200, 1, 0);
        let places = Places { free: 4, coming: 0 };
        let steps = [huge, asked(1, 1, 1, 0)];
        let p = plan(&sizes(), &steps, &machines(NONE), places);
        assert_eq!((p.launch, p.too_large), (vec![1, 0, 0], Some(huge)));
    }

    #[test]
    fn a_step_that_fits_no_machine_is_told_what_to_change() {
        let all = [size(32, 8), size(64, 8), size(128, 16), size(256, 32)];
        let said = no_machine(4, 200_000, &all, 3);
        for part in [
            "200 GB",
            "128 GB, of which steps get 116",
            "--largest-worker-gb 256",
        ] {
            assert!(said.contains(part), "{part}: {said}");
        }
        assert!(no_machine(64, 1_500, &all, 3).contains("1.5 GB of memory and 64 processors"));
        assert!(no_machine(64, 1_500, &all, 3).contains("ask for less"));
    }

    #[test]
    fn what_a_leaving_machine_runs_needs_no_other() {
        let all = vec![asked(2, 4, 3, 2), asked(4, 40, 0, 1)];
        let left = without(
            all,
            &[asked(2, 4, 0, 1), asked(4, 40, 0, 1), asked(1, 1, 0, 1)],
        );
        assert_eq!(left, [asked(2, 4, 3, 1), asked(4, 40, 0, 0)]);
        // Two of three were taken since.
        let left = without(vec![asked(2, 4, 3, 1)], &[asked(2, 4, 0, 3)]);
        assert_eq!(left, [asked(2, 4, 1, 0)]);
    }
}
