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
//! # Hierarchy-aware spread ordering (#165)
//!
//! OTP's bind types differ only in how they interleave the NUMA-node /
//! processor / core / thread levels of the CPU topology. #158 landed real
//! pinning over a FLAT `core_affinity::get_core_ids()` list, on which every
//! spread comparator collapses to ascending id order. This module now consults
//! the real topology probed from Linux sysfs
//! (`dreamvm_interp::cpu_topology::detect`, the lower-tier shared core -- see
//! its docs for the OTP faithfulness) so that scheduler `i` (1-based) takes the
//! `i`-th logical CPU in the *bind type's* spread order, matching OTP's
//! `write_schedulers_bind_change` walk rather than a flat ascending one.
//!
//! When no topology can be probed (containers / non-Linux) the spread order
//! degrades to the ascending cpuset list -- exactly the #158 flat-list
//! behaviour, which is the honest realization of OTP's walk on a single-level
//! topology (all comparators collapse). The binding is REAL either way; only
//! the *order* gains hierarchy awareness when the hierarchy is knowable.
//!
//! The spread order is always computed over the full detected topology and then
//! filtered to the cpuset-available cores, preserving order -- OTP's
//! `write_schedulers_bind_change` likewise walks the sorted full topology,
//! skipping CPUs the process may not use (`erts_is_cpu_available`).

use std::collections::HashSet;

use core_affinity::CoreId;
use dreamvm_interp::cpu_topology::{self, CpuTopology};

/// Logical CPU ids available to this VM (after the cpuset / CPU-affinity mask),
/// in ascending order. `None` when the platform exposes no affinity info (an
/// unsupported target), in which case DREAM leaves every scheduler unbound.
fn available_cores() -> Option<Vec<u32>> {
    let mut ids: Vec<u32> = core_affinity::get_core_ids()?
        .into_iter()
        .map(|c| c.id as u32)
        .collect();
    ids.sort_unstable();
    if ids.is_empty() { None } else { Some(ids) }
}

/// The candidate logical CPUs for `bind_type`, in the order OTP assigns them to
/// schedulers 1, 2, ...: the bind type's spread order over `topo`, filtered to
/// the cpuset-available `available` set (order preserved). Falls back to
/// ascending `available` when no topology was detected -- the flat-list
/// realization where every bind type collapses to ascending (#158).
fn spread_ordered_cores(
    bind_type: &str,
    topo: Option<&CpuTopology>,
    available: &[u32],
) -> Vec<u32> {
    match topo {
        Some(t) => {
            let avail: HashSet<u32> = available.iter().copied().collect();
            t.spread_order(bind_type)
                .into_iter()
                .filter(|logical| avail.contains(logical))
                .collect()
        }
        None => available.to_vec(),
    }
}

/// The per-scheduler CPU assignment for `num_schedulers` schedulers over
/// `ordered_cores` (the bind type's spread order, already filtered to the
/// available set), mirroring OTP's `s_ix -> cpudata` walk: scheduler `i`
/// (1-based, index `i - 1`) takes the `i`-th core; schedulers past the core
/// count are `None` (unbound).
///
/// Pure and total.
pub fn plan_bindings(num_schedulers: usize, ordered_cores: &[u32]) -> Vec<Option<u32>> {
    (0..num_schedulers)
        .map(|i| ordered_cores.get(i).copied())
        .collect()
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
    let available = available_cores()?;
    let bind_type = dreamvm_process::scheduler_bind_type_atom_name();
    let ordered = spread_ordered_cores(bind_type, detected_topology(), &available);
    let core = *ordered.get(idx)?;
    if core_affinity::set_for_current(CoreId { id: core as usize }) {
        dreamvm_process::record_scheduler_binding(scheduler_no, core);
        Some(core)
    } else {
        // The pin syscall failed (e.g. a restrictive cgroup cpuset). Leave the
        // scheduler unbound rather than record a fictional binding.
        None
    }
}

/// The CPU topology, probed once and cached: it cannot change while the VM
/// runs, and every scheduler thread pins through it at start-up, so a single
/// sysfs read backs all of them. `None` when sysfs is unavailable (the caller
/// falls back to the flat cpuset order).
fn detected_topology() -> Option<&'static CpuTopology> {
    static TOPOLOGY: std::sync::OnceLock<Option<CpuTopology>> = std::sync::OnceLock::new();
    TOPOLOGY.get_or_init(cpu_topology::detect).as_ref()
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

    use dreamvm_interp::cpu_topology::{CpuCoord, CpuTopology};

    /// The 2-node / 1-processor-per-node / 2-core / 2-thread topology used as a
    /// live-OTP differential oracle (ground truth captured from `erl +sct ...
    /// +sbt ...` on OTP 29.0.1). Logicals 0..7; node `n` owns processor `n`.
    fn synthetic_two_node() -> CpuTopology {
        let mut raw = Vec::new();
        for n in 0..2 {
            for c in 0..2 {
                for t in 0..2 {
                    let logical = n * 4 + c * 2 + t;
                    raw.push(CpuCoord {
                        node: n,
                        processor: n,
                        processor_node: -1,
                        core: c,
                        thread: t,
                        logical,
                    });
                }
            }
        }
        CpuTopology::from_coords(raw, 2)
    }

    #[test]
    fn plan_assigns_spread_ordered_cores_one_per_scheduler() {
        // OTP's walk: scheduler i (1-based) -> the i-th core in the spread order.
        let ordered = [0u32, 1, 2, 3];
        assert_eq!(
            plan_bindings(4, &ordered),
            vec![Some(0), Some(1), Some(2), Some(3)]
        );
    }

    #[test]
    fn plan_leaves_surplus_schedulers_unbound() {
        // More schedulers than cores: OTP binds the first `size` and leaves the
        // rest `unbound` (bind_id = -1).
        let ordered = [0u32, 1];
        assert_eq!(
            plan_bindings(4, &ordered),
            vec![Some(0), Some(1), None, None]
        );
    }

    #[test]
    fn plan_respects_noncontiguous_core_ids() {
        // A cpuset may expose a sparse id set; scheduler i takes the i-th id in
        // the (already spread-ordered) candidate list, not `i` itself.
        let ordered = [2u32, 5, 9];
        assert_eq!(plan_bindings(3, &ordered), vec![Some(2), Some(5), Some(9)]);
    }

    #[test]
    fn spread_ordered_plan_matches_otp_per_bind_type() {
        // The end-to-end sched-side plan (topology spread order -> cpuset filter
        // -> per-scheduler assignment) must reproduce OTP's
        // `system_info(scheduler_bindings)` on the synthetic 2-node topology.
        // Ground truth from `erl +S 8 +sct<topo> +sbt <T>`, OTP 29.0.1.
        let topo = synthetic_two_node();
        let all: Vec<u32> = (0..8).collect();
        let cases: &[(&str, [u32; 8])] = &[
            ("spread", [0, 4, 2, 6, 1, 5, 3, 7]),
            ("processor_spread", [0, 4, 2, 6, 1, 5, 3, 7]),
            ("thread_spread", [0, 2, 4, 6, 1, 3, 5, 7]),
            ("thread_no_node_processor_spread", [0, 2, 4, 6, 1, 3, 5, 7]),
            ("no_node_processor_spread", [0, 2, 1, 3, 4, 6, 5, 7]),
            ("no_node_thread_spread", [0, 2, 1, 3, 4, 6, 5, 7]),
            ("no_spread", [0, 1, 2, 3, 4, 5, 6, 7]),
        ];
        for (bind, expected) in cases {
            let ordered = spread_ordered_cores(bind, Some(&topo), &all);
            let plan = plan_bindings(8, &ordered);
            let got: Vec<u32> = plan.into_iter().map(|c| c.unwrap()).collect();
            assert_eq!(got, expected.to_vec(), "bind {bind} plan must match OTP");
        }
    }

    #[test]
    fn spread_order_respects_the_cpuset_filter() {
        // OTP walks the full topology but skips CPUs the process may not use
        // (`erts_is_cpu_available`). Restrict the available set to node 1's
        // logicals (4..7); the spread order must keep only those, in order.
        let topo = synthetic_two_node();
        let available = [4u32, 5, 6, 7];
        // thread_spread full order = [0,2,4,6,1,3,5,7]; filtered -> [4,6,5,7].
        let ordered = spread_ordered_cores("thread_spread", Some(&topo), &available);
        assert_eq!(ordered, vec![4, 6, 5, 7]);
        assert_eq!(
            plan_bindings(2, &ordered),
            vec![Some(4), Some(6)],
            "scheduler i takes the i-th available core in spread order"
        );
    }

    #[test]
    fn no_topology_falls_back_to_flat_ascending() {
        // Container / non-Linux: no probe. Every bind type collapses to the
        // ascending cpuset list -- the #158 flat-list behaviour.
        let available = [2u32, 5, 9];
        for bind in ["spread", "thread_spread", "no_spread"] {
            assert_eq!(
                spread_ordered_cores(bind, None, &available),
                available.to_vec()
            );
        }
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

        let Some(available) = available_cores() else {
            eprintln!("no affinity info on this platform; skipping real-pin assertion");
            return;
        };
        // Bind up to 4 schedulers, capped by the cores this box/cpuset exposes.
        let n = available.len().min(4);
        assert!(n >= 1, "expected at least one available core");

        dreamvm_process::clear_scheduler_bindings();
        dreamvm_process::set_scheduler_bind_type("spread");

        // The cores schedulers 1..n are expected to pin to: the `spread` order
        // over the detected topology, filtered to the cpuset. On a flat / no
        // topology box this is just the ascending prefix; on an SMT box it is
        // the real hierarchy-aware order. Either way it is exactly what the
        // binder computes, so this test proves REAL pinning (the syscall
        // succeeded and the observable reflects it) without hardcoding a
        // box-specific order.
        let expected: Vec<u32> =
            spread_ordered_cores("spread", detected_topology(), &available)[..n].to_vec();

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

        // Every thread pinned to its planned core, proving the OS pin syscall
        // succeeded.
        for (i, got) in bound.iter().enumerate() {
            assert_eq!(
                *got,
                Some(expected[i]),
                "scheduler {} must pin to its spread-ordered core {}",
                i + 1,
                expected[i]
            );
        }

        // The observable now reads REAL core ids, not `{unbound}`.
        let map = dreamvm_process::scheduler_bindings();
        assert_eq!(map.len(), n, "one binding slot per pinned scheduler");
        for i in 0..n {
            assert_eq!(map[i], Some(expected[i]));
        }
        assert!(
            map.iter().all(|b| b.is_some()),
            "no pinned scheduler may read back as unbound"
        );
    }
}
