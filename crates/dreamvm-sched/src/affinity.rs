//! Scheduler-thread CPU affinity (`+stbt` / `+sbt`).
//!
//! The observable side of the scheduler bind type landed earlier (#113): the
//! bind-type atom is stored and read back by
//! `erlang:system_info(scheduler_bind_type)`. This module is the REAL half
//! (#158): when a bind type is set, each scheduler thread pins itself to a
//! logical CPU as it starts, and records the pin so
//! `erlang:system_info(scheduler_bindings)` reflects the actual placement
//! rather than a stored intention.
//!
//! # OTP model
//!
//! OTP computes a `scheduler2cpu_map[]` in
//! `erl_cpu_topology.c::write_schedulers_bind_change`: it sorts the detected
//! CPU topology by the active bind order and then walks the sorted list,
//! assigning scheduler `s_ix` (1-based) the `s_ix`-th available logical CPU
//! (`scheduler2cpu_map[s_ix].bind_id = cpudata[cpu_ix].logical`). Schedulers
//! beyond the CPU count are left `unbound` (`bind_id = -1`). Each scheduler
//! thread later pins itself to its `bind_id` and publishes the realized
//! `bound_id`, which is what `scheduler_bindings` reports.
//!
//! # Reachable topology
//!
//! `core_affinity::get_core_ids()` returns a FLAT list of logical CPU ids with
//! no NUMA-node / processor / core / thread hierarchy. DREAM therefore cannot
//! reconstruct OTP's hierarchical spread orderings (`spread` vs
//! `processor_spread` vs `thread_no_node_processor_spread` and friends differ
//! only in how they interleave those levels). On a flat list all of OTP's
//! spread comparators collapse to the same result -- the logical ids in
//! ascending order -- so DREAM assigns scheduler `i` (1-based) to the `i`-th
//! logical CPU in ascending id order, for EVERY non-`unbound` bind type. That
//! is the honest flat-list realization of OTP's `s_ix -> cpudata[s_ix].logical`
//! walk.
//!
//! Recovering the richer per-bind-type spreads needs a real topology probe
//! (hwloc / Linux `sysfs`) to recover the node/core/thread levels; that is a
//! follow-on (see the topology-gap note in `docs/perf/`). The binding landed
//! here is REAL -- the threads are genuinely pinned -- just to the flat-list
//! ordering rather than a hierarchy-aware one.

use core_affinity::CoreId;

/// Logical CPU ids available to this VM, in ascending order. `None` when the
/// platform exposes no affinity information (e.g. an unsupported target), in
/// which case DREAM leaves every scheduler unbound.
///
/// Sorting makes the assignment deterministic and matches OTP, whose logical
/// ids come out of the topology walk in ascending order on a flat SMP box.
fn available_cores() -> Option<Vec<u32>> {
    let mut ids: Vec<u32> = core_affinity::get_core_ids()?
        .into_iter()
        .map(|c| c.id as u32)
        .collect();
    ids.sort_unstable();
    if ids.is_empty() { None } else { Some(ids) }
}

/// The per-scheduler CPU assignment for `num_schedulers` schedulers over
/// `cores` (ascending logical ids), mirroring OTP's `s_ix -> cpudata` walk:
/// scheduler `i` (1-based, index `i - 1`) takes the `i`-th core; schedulers
/// past the core count are `None` (unbound).
///
/// Pure and total -- the unit tests pin this against OTP's assignment shape
/// without touching the OS.
pub fn plan_bindings(num_schedulers: usize, cores: &[u32]) -> Vec<Option<u32>> {
    (0..num_schedulers).map(|i| cores.get(i).copied()).collect()
}

/// Pin the CURRENT thread to the logical CPU assigned to the scheduler numbered
/// `scheduler_no` (1-based, matching OTP's scheduler ids) and record the pin.
///
/// Returns the bound logical CPU id on a successful pin, or `None` when:
/// - no bind type is set (the default -- the thread is left unpinned, and the
///   scheduler stays `unbound` in `system_info(scheduler_bindings)`);
/// - the platform exposes no affinity info;
/// - `scheduler_no` exceeds the available core count (OTP leaves the surplus
///   schedulers unbound);
/// - the OS pin syscall failed (nothing is recorded -- the observable never
///   claims a binding that is not live).
///
/// Called once at the top of each scheduler thread's body, after the bind type
/// has been applied from `+stbt` / `+sbt` at boot. Idempotent: re-pinning the
/// same scheduler to the same core is a no-op.
pub fn bind_current_scheduler_thread(scheduler_no: usize) -> Option<u32> {
    if !dreamvm_process::scheduler_bind_type_is_set() {
        return None;
    }
    let idx = scheduler_no.checked_sub(1)?;
    let cores = available_cores()?;
    let core = *cores.get(idx)?;
    if core_affinity::set_for_current(CoreId { id: core as usize }) {
        dreamvm_process::record_scheduler_binding(scheduler_no, core);
        Some(core)
    } else {
        // The pin syscall failed (e.g. a restrictive cgroup cpuset). Leave the
        // scheduler unbound rather than record a fictional binding.
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};

    // The bind type is a VM-global cell shared with every other test in this
    // binary. Serialize the tests that mutate it so they do not race, and always
    // reset it + the bindings map on the way out.
    static BIND_GUARD: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct BindTypeReset;
    impl Drop for BindTypeReset {
        fn drop(&mut self) {
            dreamvm_process::set_scheduler_bind_type("unbound");
            dreamvm_process::clear_scheduler_bindings();
        }
    }

    #[test]
    fn plan_assigns_sequential_cores_one_per_scheduler() {
        // OTP's walk: scheduler i (1-based) -> the i-th available logical CPU.
        let cores = [0u32, 1, 2, 3];
        assert_eq!(
            plan_bindings(4, &cores),
            vec![Some(0), Some(1), Some(2), Some(3)]
        );
    }

    #[test]
    fn plan_leaves_surplus_schedulers_unbound() {
        // More schedulers than cores: OTP binds the first `size` and leaves the
        // rest `unbound` (bind_id = -1).
        let cores = [0u32, 1];
        assert_eq!(plan_bindings(4, &cores), vec![Some(0), Some(1), None, None]);
    }

    #[test]
    fn plan_respects_noncontiguous_core_ids() {
        // A cpuset may expose a sparse id set; scheduler i still takes the i-th
        // id in ascending order, not `i` itself.
        let cores = [2u32, 5, 9];
        assert_eq!(plan_bindings(3, &cores), vec![Some(2), Some(5), Some(9)]);
    }

    #[test]
    fn bind_is_a_noop_when_unbound() {
        let _guard = BIND_GUARD.lock().unwrap();
        let _reset = BindTypeReset;
        dreamvm_process::set_scheduler_bind_type("unbound");
        dreamvm_process::clear_scheduler_bindings();

        assert_eq!(bind_current_scheduler_thread(1), None);
        assert!(
            dreamvm_process::scheduler_bindings().is_empty(),
            "an unbound VM must record no scheduler bindings"
        );
    }

    #[test]
    fn threads_really_pin_and_the_observable_reflects_it() {
        let _guard = BIND_GUARD.lock().unwrap();
        let _reset = BindTypeReset;

        let Some(cores) = available_cores() else {
            eprintln!("no affinity info on this platform; skipping real-pin assertion");
            return;
        };
        // Bind up to 4 schedulers, capped by the cores this box/cpuset exposes.
        let n = cores.len().min(4);
        assert!(n >= 1, "expected at least one available core");

        dreamvm_process::clear_scheduler_bindings();
        dreamvm_process::set_scheduler_bind_type("spread");

        // Each scheduler pins ITS OWN thread -- exactly the daemon's model, where
        // `set_for_current` acts on the calling thread. The barrier makes the N
        // pins genuinely concurrent so we exercise the shared map under contention.
        let barrier = Arc::new(Barrier::new(n));
        let mut handles = Vec::with_capacity(n);
        for i in 0..n {
            let barrier = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                bind_current_scheduler_thread(i + 1)
            }));
        }
        let bound: Vec<Option<u32>> = handles.into_iter().map(|h| h.join().unwrap()).collect();

        // Every thread pinned to its planned core (the flat-list sequential
        // assignment), proving the OS pin syscall succeeded.
        for (i, got) in bound.iter().enumerate() {
            assert_eq!(
                *got,
                Some(cores[i]),
                "scheduler {} must pin to core {}",
                i + 1,
                cores[i]
            );
        }

        // The observable now reads REAL core ids, not `{unbound}`.
        let map = dreamvm_process::scheduler_bindings();
        assert_eq!(map.len(), n, "one binding slot per pinned scheduler");
        for i in 0..n {
            assert_eq!(map[i], Some(cores[i]));
        }
        assert!(
            map.iter().all(|b| b.is_some()),
            "no pinned scheduler may read back as unbound"
        );
    }
}
