//! Scheduler-thread CPU affinity (`+stbt` / `+sbt`).
//!
//! When a bind type is set, each scheduler thread pins itself to a logical CPU
//! as it starts and records the realized placement so
//! `erlang:system_info(scheduler_bind_type)` reports the configured policy;
//! `erlang:system_info(scheduler_bindings)` reports actual OS results.
//! Dynamic policy changes notify the exact normal scheduler homes without
//! awaiting their syscalls. Each home restores its retained initial mask for
//! `unbound`, and stale generations cannot change current affinity.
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
//! # Hierarchy-aware spread ordering
//!
//! OTP's bind types differ only in how they interleave the NUMA-node /
//! processor / core / thread levels of the CPU topology. This module consults
//! the topology probed from Linux sysfs (`dreamvm_interp::cpu_topology::detect`)
//! so that scheduler `i` (1-based) takes the `i`-th logical CPU in the bind
//! type's spread order, matching OTP's `write_schedulers_bind_change` walk
//! rather than a flat ascending one.
//!
//! A binding request requires an observable CPU topology and safe platform
//! affinity support. Unsupported tolerant boot requests retain the unbound
//! default; strict boot requests and runtime setters report failure.
//!
//! The spread order is always computed over the full detected topology and then
//! filtered to the cpuset-available cores, preserving order. OTP's
//! `write_schedulers_bind_change` likewise walks the sorted full topology,
//! skipping CPUs the process may not use (`erts_is_cpu_available`).

#[cfg(test)]
use std::collections::HashSet;

use dreamvm_interp::cpu_topology::{self, CpuTopology};

/// Logical CPU ids available to this VM (after the cpuset / CPU-affinity mask),
/// in ascending order. `None` when the platform exposes no affinity info (an
/// unsupported target), in which case DREAM leaves every scheduler unbound.
#[cfg(test)]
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
/// ascending `available` when no topology was detected, which is where every
/// bind type collapses to ascending order.
#[cfg(test)]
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

/// Apply or restore affinity only on the owning scheduler thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindingApplyFailure {
    /// Affinity probing or restoration is unavailable for this thread or platform.
    Unsupported,
    /// The operating system rejected applying the requested affinity mask.
    Os,
    /// Owner storage or the scheduler binding transaction could not be admitted.
    Owner,
    /// The binding generation changed before the applied mask could commit.
    Stale,
}

/// Probe and retain the original mask before this VM changes its thread affinity.
/// # Errors
///
/// Returns `Unsupported` when mask probing is unavailable and `Owner`
/// when retaining the mask cannot be admitted.
pub fn capture_current_mask(
    owner: &dreamvm_process::SchedulerBindings,
    home: usize,
) -> Result<(), BindingApplyFailure> {
    if owner.with_initial_mask(home, |mask| mask.is_some()) {
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    {
        let mask = rustix::thread::sched_getaffinity(None)
            .map_err(|_| BindingApplyFailure::Unsupported)?;
        let mut ids = Vec::new();
        ids.try_reserve_exact(mask.count() as usize)
            .map_err(|_| BindingApplyFailure::Owner)?;
        for cpu in 0..rustix::thread::CpuSet::MAX_CPU {
            if mask.is_set(cpu) {
                ids.push(cpu as u32);
            }
        }
        owner
            .retain_initial_mask(home, ids)
            .map_err(|_| BindingApplyFailure::Owner)
    }
    #[cfg(not(target_os = "linux"))]
    Err(BindingApplyFailure::Unsupported)
}

/// Verify safe affinity support without changing the current mask.
fn probe_support() -> Result<(), BindingApplyFailure> {
    #[cfg(target_os = "linux")]
    {
        let mask = rustix::thread::sched_getaffinity(None)
            .map_err(|_| BindingApplyFailure::Unsupported)?;
        rustix::thread::sched_setaffinity(None, &mask).map_err(|_| BindingApplyFailure::Unsupported)
    }
    #[cfg(not(target_os = "linux"))]
    Err(BindingApplyFailure::Unsupported)
}

pub(crate) fn probe_binding_support(
    owner: &dreamvm_process::SchedulerBindings,
    home: usize,
) -> Result<(), BindingApplyFailure> {
    probe_support()?;
    capture_current_mask(owner, home)
}

/// Commit an actual current-generation OS result. Stale notifications do no work.
/// # Errors
///
/// Returns `Unsupported` when affinity support is unavailable, `Os` when
/// the OS rejects the mask, `Owner` on storage refusal, and `Stale` when
/// the requested generation no longer matches.
pub fn apply_current_binding(
    owner: &dreamvm_process::SchedulerBindings,
    home: usize,
    generation: u64,
    core: Option<u32>,
) -> Result<Option<u32>, BindingApplyFailure> {
    #[cfg(target_os = "linux")]
    {
        capture_current_mask(owner, home)?;
        let mask = owner
            .with_initial_mask(home, |initial| {
                let mut mask = rustix::thread::CpuSet::new();
                match core {
                    Some(cpu) if (cpu as usize) < rustix::thread::CpuSet::MAX_CPU => {
                        mask.set(cpu as usize)
                    }
                    Some(_) => return None,
                    None => {
                        for &cpu in initial? {
                            mask.set(cpu as usize);
                        }
                    }
                }
                Some(mask)
            })
            .ok_or(BindingApplyFailure::Owner)?;
        match owner.apply(generation, home, || {
            rustix::thread::sched_setaffinity(None, &mask).map_err(|_| BindingApplyFailure::Os)?;
            Ok(core)
        }) {
            Ok(result) => result,
            Err(dreamvm_process::SchedulerBindingFailure::Stale) => Err(BindingApplyFailure::Stale),
            Err(_) => Err(BindingApplyFailure::Owner),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (owner, home, generation, core);
        Err(BindingApplyFailure::Unsupported)
    }
}

/// Affinity lifetime of one scheduler on its current OS thread.
///
/// Retain this guard until the thread leaves the scheduler loop. Dropping it
/// restores the original host mask, including on unwind, so a reused host
/// thread does not carry this VM's placement into its next task.
#[must_use]
pub struct SchedulerThreadBinding {
    owner: dreamvm_process::SchedulerBindings,
    home: usize,
    _thread: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl Drop for SchedulerThreadBinding {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        {
            let result = self.owner.release_home(self.home, |initial| {
                let mut mask = rustix::thread::CpuSet::new();
                for &cpu in initial {
                    mask.set(cpu as usize);
                }
                rustix::thread::sched_setaffinity(None, &mask)
            });
            if !matches!(result, Ok(Ok(()))) {
                tracing::error!(
                    home = self.home,
                    "scheduler thread affinity restoration failed"
                );
            }
        }
    }
}

/// Enter the exact VM's scheduler affinity scope on the current thread.
pub fn enter_scheduler_thread(
    vm: &dreamvm_bif_erlang::VmRegistries,
    scheduler_no: usize,
) -> Option<SchedulerThreadBinding> {
    let home = scheduler_no.checked_sub(1)?;
    capture_current_mask(&vm.scheduler_bindings, home).ok()?;
    let guard = SchedulerThreadBinding {
        owner: vm.scheduler_bindings.clone(),
        home,
        _thread: std::marker::PhantomData,
    };
    bind_current_scheduler_thread(vm, scheduler_no);
    Some(guard)
}

/// Join the actual VM at scheduler-thread entry, preserving its initial mask.
fn bind_current_scheduler_thread(
    vm: &dreamvm_bif_erlang::VmRegistries,
    scheduler_no: usize,
) -> Option<u32> {
    let home = scheduler_no.checked_sub(1)?;
    capture_current_mask(&vm.scheduler_bindings, home).ok()?;
    let (generation, requested) = vm.scheduler_bindings.current_request(home);
    let core = match requested {
        Some(core) => core,
        None => {
            let (policy, policy_generation) = vm.scheduler_bindings.configuration();
            if generation != policy_generation {
                return None;
            }
            if policy == "unbound" {
                None
            } else {
                let topology =
                    cpu_topology::validate_cpu_topology(vm.system_flags.cpu_topology_snapshot())
                        .ok()?
                        .or_else(cpu_topology::detect)?;
                prepare_bindings(
                    &vm.scheduler_bindings,
                    home,
                    policy,
                    &topology,
                    scheduler_no,
                )
                .ok()?
                .get(home)
                .copied()
                .flatten()
            }
        }
    };
    apply_current_binding(&vm.scheduler_bindings, home, generation, core)
        .ok()
        .flatten()
}

/// Seed the same owner before normal scheduler threads enter.
/// Unsupported tolerant boot requests leave the default unbound policy intact.
/// # Errors
///
/// Returns the affinity or owner admission failure for a strict request.
/// Unsupported tolerant requests leave the unbound policy intact.
pub fn configure_boot_binding(
    vm: &dreamvm_bif_erlang::VmRegistries,
    policy: &str,
    strict: bool,
) -> Result<(), BindingApplyFailure> {
    if policy != "unbound" {
        if let Err(error) = probe_support() {
            return if !strict && error == BindingApplyFailure::Unsupported {
                Ok(())
            } else {
                Err(error)
            };
        }
        let topology = cpu_topology::validate_cpu_topology(vm.system_flags.cpu_topology_snapshot())
            .map_err(|_| BindingApplyFailure::Owner)?
            .or_else(cpu_topology::detect);
        if topology.is_none() {
            return if strict {
                Err(BindingApplyFailure::Unsupported)
            } else {
                Ok(())
            };
        }
    }
    let count = vm
        .total_schedulers
        .load(std::sync::atomic::Ordering::Relaxed);
    let prepared = vm
        .scheduler_bindings
        .prepare(policy, count)
        .map_err(|_| BindingApplyFailure::Owner)?;
    vm.scheduler_bindings
        .activate(prepared)
        .map_err(|_| BindingApplyFailure::Owner)
}

/// Prepare assignments from the canonical used topology and the original mask.
pub(crate) fn prepare_bindings(
    owner: &dreamvm_process::SchedulerBindings,
    home: usize,
    policy: &str,
    topology: &CpuTopology,
    count: usize,
) -> Result<Vec<Option<u32>>, BindingApplyFailure> {
    capture_current_mask(owner, home)?;
    let mut result = Vec::new();
    result
        .try_reserve_exact(count)
        .map_err(|_| BindingApplyFailure::Owner)?;
    if policy == "unbound" {
        result.resize(count, None);
        return Ok(result);
    }
    let ordered = topology
        .try_spread_order(policy)
        .map_err(|_| BindingApplyFailure::Owner)?;
    owner.with_initial_mask(home, |mask| {
        let mut next = ordered
            .into_iter()
            .filter(|cpu| mask.is_some_and(|mask| mask.contains(cpu)));
        for _ in 0..count {
            result.push(next.next());
        }
    });
    Ok(result)
}

/// The CPU topology, probed once and cached: it cannot change while the VM
/// runs, and every scheduler thread pins through it at start-up, so a single
/// sysfs read backs all of them. `None` when sysfs is unavailable (the caller
/// falls back to the flat cpuset order).
#[cfg(test)]
fn detected_topology() -> Option<&'static CpuTopology> {
    static TOPOLOGY: std::sync::OnceLock<Option<CpuTopology>> = std::sync::OnceLock::new();
    TOPOLOGY.get_or_init(cpu_topology::detect).as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};

    use dreamvm_interp::cpu_topology::{CpuCoord, CpuTopology};

    /// The 2-node / 1-processor-per-node / 2-core / 2-thread topology used as a
    /// live-OTP differential oracle (ground truth captured from `erl +sct ...
    /// +sbt ...` on OTP 29.0.5). Logicals 0..7; node `n` owns processor `n`.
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
        // Ground truth from `erl +S 8 +sct<topo> +sbt <T>`, OTP 29.0.5.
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
        let vm = dreamvm_bif_erlang::VmRegistries::new().expect("qualified test VM clock");
        let foreign = dreamvm_process::SchedulerBindings::default();
        let prepared = foreign.prepare("spread", 1).unwrap();
        assert!(matches!(
            vm.scheduler_bindings.activate(prepared),
            Err(dreamvm_process::SchedulerBindingFailure::Stale)
        ));
        let prepared = vm.scheduler_bindings.prepare("unbound", 1).unwrap();
        let stale = prepared.generation();
        vm.scheduler_bindings.activate(prepared).unwrap();
        let prepared = vm.scheduler_bindings.prepare("unbound", 1).unwrap();
        vm.scheduler_bindings.activate(prepared).unwrap();
        assert!(matches!(
            vm.scheduler_bindings
                .apply(stale, 0, || -> Result<Option<u32>, ()> {
                    panic!("stale notifications must not reach the syscall");
                }),
            Err(dreamvm_process::SchedulerBindingFailure::Stale)
        ));

        assert_eq!(bind_current_scheduler_thread(&vm, 1), None);
        assert!(
            vm.scheduler_bindings
                .with_realized(|slots| slots.iter().all(Option::is_none)),
            "an unbound VM must record no scheduler bindings"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn threads_really_pin_and_the_observable_reflects_it() {
        let Some(available) = available_cores() else {
            eprintln!("no affinity info on this platform; skipping real-pin assertion");
            return;
        };
        // Bind up to 4 schedulers, capped by the cores this box/cpuset exposes.
        let n = available.len().min(4);
        assert!(n >= 1, "expected at least one available core");

        let vm =
            Arc::new(dreamvm_bif_erlang::VmRegistries::new().expect("qualified test VM clock"));

        // The cores schedulers 1..n are expected to pin to: the `spread` order
        // over the detected topology, filtered to the cpuset. On a flat / no
        // topology box this is just the ascending prefix; on an SMT box it is
        // the real hierarchy-aware order. Either way it is exactly what the
        // binder computes, so this test proves REAL pinning (the syscall
        // succeeded and the observable reflects it) without hardcoding a
        // box-specific order.
        let expected: Vec<u32> =
            spread_ordered_cores("spread", detected_topology(), &available)[..n].to_vec();
        let prepared = vm
            .scheduler_bindings
            .prepare("spread", n)
            .unwrap()
            .with_requests(expected.iter().copied().map(Some).collect());
        vm.scheduler_bindings.activate(prepared).unwrap();

        // Each scheduler pins ITS OWN thread -- exactly the daemon's model, where
        // `set_for_current` acts on the calling thread. The barrier makes the N
        // pins genuinely concurrent so we exercise the shared map under contention.
        let barrier = Arc::new(Barrier::new(n));
        let mut handles = Vec::with_capacity(n);
        for i in 0..n {
            let barrier = Arc::clone(&barrier);
            let vm = Arc::clone(&vm);
            handles.push(std::thread::spawn(move || {
                let original = rustix::thread::sched_getaffinity(None).unwrap();
                barrier.wait();
                let guard = enter_scheduler_thread(&vm, i + 1).unwrap();
                let bound = vm.scheduler_bindings.with_realized(|slots| slots[i]);
                let actual = rustix::thread::sched_getaffinity(None).unwrap();
                assert_eq!(actual.count(), 1);
                assert!(actual.is_set(bound.unwrap() as usize));
                drop(guard);
                let restored = rustix::thread::sched_getaffinity(None).unwrap();
                for cpu in 0..rustix::thread::CpuSet::MAX_CPU {
                    assert_eq!(restored.is_set(cpu), original.is_set(cpu));
                }
                assert_eq!(vm.scheduler_bindings.with_realized(|slots| slots[i]), None);
                bound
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

        // A stopped home is unbound after its host mask is restored.
        vm.scheduler_bindings.with_realized(|slots| {
            assert_eq!(slots.len(), n);
            assert!(slots.iter().all(Option::is_none));
        });
    }
}
