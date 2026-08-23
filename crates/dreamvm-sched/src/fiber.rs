//! Fiber-tier scheduler support: the synthetic entry module and the
//! bootstrap-BIF registration that let a `FiberFuture` become a real BEAM
//! process.
//!
//! A fiber process is an ordinary BEAM process whose synthetic entry
//! (`dreamvm_fiber:boot/1`) calls the bootstrap BIF (`dreamvm_fiber:boot_trap/1`,
//! [`dreamvm_fiber::fiber_bootstrap`]), which pops the deposited `FiberFuture`
//! and returns it as `NativeOutcome::Trap`. The process therefore parks in
//! `TrapWaiting` on its own body and exits through the normal bytecode-return
//! path when the trap resolves. The scheduler drives the trap through the
//! fiber-aware branch of `resume_completed_traps` (see `run_loop::drain`).
//!
//! Wiring order (the production spawn factory and the crate tests both follow
//! it):
//!
//! 1. [`register_fiber_bif`] on the `BifTable` before [`Scheduler::new`].
//! 2. [`install_fiber_module`] after construction (needs the scheduler's atom
//!    table); registers the synthetic module and returns it.
//! 3. [`spawn_fiber`] per fiber: deposit and spawn on the synthetic module,
//!    marking the process a fiber.

use std::sync::Arc;

use dreamvm_bif_erlang::{BifFn, BifTable};
use dreamvm_error::{BifCostMetadata, BifRegistration};
use dreamvm_interp::{LatencyPolicy, ProcessImpl};
use dreamvm_ir::{DreamModule, ExtFunc, FunctionIr, Instruction, Label, LabelOffsets};
use dreamvm_process::{DirectoryGeneration, ProcessStatus, SpawnOpts};
use dreamvm_term::Term;

use crate::{EntryPoint, Scheduler, Task};

/// The synthetic module + BIF module name (Erlang-visible: `dreamvm_fiber`).
pub const FIBER_MODULE: &str = "dreamvm_fiber";
/// The synthetic bytecode entry function (`dreamvm_fiber:boot/1`).
pub const FIBER_BOOT_FN: &str = "boot";
/// The bootstrap BIF (`dreamvm_fiber:boot_trap/1`).
pub const FIBER_BOOT_TRAP_FN: &str = "boot_trap";

/// Register the fiber bootstrap BIF into `bif_table`. Call once, on the
/// `BifTable` handed to [`Scheduler::new`] (the table is consumed by
/// construction, so this cannot be deferred).
pub fn register_fiber_bif(bif_table: &mut BifTable) {
    bif_table.extend_entries(std::iter::once(BifRegistration::manual(
        FIBER_MODULE,
        FIBER_BOOT_TRAP_FN,
        1u32,
        0u32,
        dreamvm_fiber::fiber_bootstrap as BifFn,
        BifCostMetadata::legacy(),
        env!("CARGO_PKG_NAME"),
        module_path!(),
    )));
}

/// Build the synthetic `dreamvm_fiber:boot/1` module: its one function's body
/// is `CallExt(dreamvm_fiber:boot_trap/1)` then `Return`. The entry argument
/// (`X[0]`) is the deposit token; `boot_trap/1` reads it, pops the fiber, and
/// traps. When the trap resolves, `X[0]` holds the fiber's result and `Return`
/// exits the process through the existing normal/abnormal paths.
///
/// Atoms are interned against `sched`'s atom table so the `CallExt`'s module +
/// function indices match what the dispatcher resolves at call time.
fn build_fiber_module(sched: &Scheduler) -> DreamModule {
    let atoms = sched.atom_table();
    let mod_idx = atoms
        .intern(FIBER_MODULE)
        .expect("atom table cap: fiber module");
    let boot_fn = atoms
        .intern(FIBER_BOOT_FN)
        .expect("atom table cap: fiber boot");
    let boot_trap_fn = atoms
        .intern(FIBER_BOOT_TRAP_FN)
        .expect("atom table cap: fiber boot_trap");
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::CallExt {
            arity: 1,
            dest: ExtFunc {
                module: mod_idx.clone(),
                function: boot_trap_fn,
                arity: 1,
                bif_slot: None,
            },
        },
        Instruction::Return,
    ];
    let mut label_offsets = LabelOffsets::new();
    label_offsets.insert(Label(1), 0);

    DreamModule::with_defaults(
        mod_idx,
        vec![FunctionIr {
            name: boot_fn,
            arity: 1,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    )
}

/// Build AND register the synthetic fiber module on `sched`, returning it for
/// [`spawn_fiber`]. Call once after `Scheduler::new` (and after
/// [`register_fiber_bif`] seeded the BIF table).
///
/// # Panics
///
/// Panics if the fixed synthetic module violates its construction invariant
/// and fails strict dispatch-only registration.
pub fn install_fiber_module(sched: &mut Scheduler) -> DreamModule {
    let module = build_fiber_module(sched);
    sched
        .try_register_dispatch_only_module(Arc::new(module.clone()))
        .expect("the synthetic fiber module has no fallible linked imports");
    module
}

/// Spawn `fiber` as a BEAM process on the synthetic fiber module (installed at
/// scheduler construction), returning its pid.
///
/// Deposits the built `FiberFuture` under a one-shot token, spawns the process
/// with that token as its entry argument, and marks it a fiber (so the
/// scheduler drives its trap through the fiber-aware branch) with the
/// `off_heap` message-queue mode the fiber contract requires, so
/// message-backed borrows stay sound across suspends.
///
/// Deposit runs on this thread; the fiber then runs on this scheduler (it is
/// pinned as a permanently-`TrapWaiting` process), so the bootstrap pops the
/// deposit from the same thread-local registry. The synthetic module is
/// retrieved from the registry rather than passed in, so an off-VM caller
/// (`Node::spawn_process`) whose factory holds only `&mut Scheduler` can spawn a
/// fiber with no module reference to thread through.
pub fn spawn_fiber(sched: &mut Scheduler, fiber: dreamvm_fiber::FiberFuture) -> dreamvm_term::Pid {
    spawn_fiber_with_opts(sched, fiber, SpawnOpts::default())
}

/// Spawn a fiber with process-local spawn policy.
///
/// # Panics
///
/// Panics if interning `FIBER_BOOT_FN` (`"boot"`) fails, or if the pid this
/// call just spawned via `sched.spawn` does not resolve to a local pid under
/// `sched`'s own identity domain. Neither is reachable in practice:
/// [`install_fiber_module`] interns `FIBER_BOOT_FN` once at scheduler
/// construction (required wiring order, see the module docs), and
/// [`AtomTable::intern`](dreamvm_atom_table::AtomTable::intern)'s fast path
/// for an already-known name succeeds even when the table is otherwise at
/// its cap -- so this call can never be the one that first exhausts it. The
/// pid check mirrors `Scheduler::spawn`'s own local-identity guarantee for a
/// pid it just minted.
pub fn spawn_fiber_with_opts(
    sched: &mut Scheduler,
    fiber: dreamvm_fiber::FiberFuture,
    mut opts: SpawnOpts,
) -> dreamvm_term::Pid {
    let install_identity_domain = fiber.identity_domain_setter();
    install_identity_domain(sched.vm_identity_domain().clone());
    let module = installed_fiber_module(sched);
    let token = dreamvm_fiber::deposit_pending_fiber(fiber);
    let boot_fn = sched
        .atom_table()
        .intern(FIBER_BOOT_FN)
        .expect("atom table cap: fiber boot");
    let pid = sched.spawn_beam_fiber_entry(
        module,
        EntryPoint {
            function: boot_fn,
            args: vec![Term::int(token)],
        },
        {
            opts.message_queue_data_off_heap = Some(true);
            opts
        },
    );
    pid.local_parts(sched.vm_identity_domain())
        .expect("fiber process must belong to this VM");
    sched.track_pending_fiber_bootstrap(pid.clone(), token);
    pid
}

impl Scheduler {
    pub(crate) fn activate_pending_child_fiber(
        &mut self,
        pid: &dreamvm_term::Pid,
        generation: DirectoryGeneration,
        expected_gate: &crate::spawn_child::ChildDriveGate,
    ) -> Result<(), crate::ChildAdmissionError> {
        let module = installed_fiber_module(self);
        let boot_fn = self
            .atom_table()
            .intern(FIBER_BOOT_FN)
            .map_err(|_| crate::ChildAdmissionError::ActivationFailed)?;
        let entry_ip = module
            .resolve_function(&boot_fn, 1)
            .ok_or(crate::ChildAdmissionError::ActivationFailed)?;
        let directory = self.kernel.state().pid_directory_handle();
        let mut lease = self
            .kernel
            .residents
            .lease_pid(pid)
            .map_err(|_| crate::ChildAdmissionError::ActivationFailed)?
            .ok_or(crate::ChildAdmissionError::ActivationFailed)?;
        let directory_activation = match directory.prepare_pending_spawn_activation(pid, generation)
        {
            Ok(activation) => activation,
            Err(_) => {
                lease.finish_parked();
                return Err(crate::ChildAdmissionError::ActivationFailed);
            }
        };
        let fiber =
            match lease.prepare_pending_beam_fiber_activation(pid, generation, expected_gate) {
                Ok(fiber) => fiber,
                Err(_) => {
                    drop(directory_activation);
                    lease.finish_parked();
                    return Err(crate::ChildAdmissionError::ActivationFailed);
                }
            };
        let token = dreamvm_fiber::deposit_pending_fiber(fiber);
        let mut interp = ProcessImpl::<LatencyPolicy>::new(pid.clone());
        interp.set_args(&[Term::int(token)]);
        interp.ip = entry_ip;
        let task = Task::new(pid.clone(), interp, module);
        if !lease.commit_pending_beam_fiber_activation(pid, generation, expected_gate, task) {
            let _ = dreamvm_fiber::take_pending_fiber(token);
            drop(directory_activation);
            lease.finish_parked();
            return Err(crate::ChildAdmissionError::ActivationFailed);
        }
        directory_activation.publish();
        lease.finish_parked();
        self.track_pending_fiber_bootstrap(pid.clone(), token);
        Ok(())
    }

    pub(crate) fn release_pending_child_fiber(
        &mut self,
        pid: &dreamvm_term::Pid,
        generation: DirectoryGeneration,
        drive_gate: &crate::spawn_child::ChildDriveGate,
    ) -> bool {
        if !self
            .kernel
            .release_fiber_drive_gate(pid, generation, drive_gate)
        {
            return false;
        }
        let Some(mut lease) = self.kernel.residents.lease_pid(pid).ok().flatten() else {
            return false;
        };
        if lease.process().status != ProcessStatus::TrapWaiting {
            lease.finish_parked();
            return false;
        }
        lease.process_mut().status = ProcessStatus::Runnable;
        lease.finish_queued(false);
        true
    }

    pub(crate) fn release_pending_child_startup_wait(
        &mut self,
        pid: &dreamvm_term::Pid,
        generation: DirectoryGeneration,
    ) -> bool {
        if self
            .kernel
            .state()
            .pid_directory_handle()
            .directory_generation(pid)
            != Some(generation)
        {
            return false;
        }
        let Some(mut lease) = self.kernel.residents.lease_pid(pid).ok().flatten() else {
            return false;
        };
        let released = lease.release_beam_fiber_startup_wait(pid, generation);
        lease.finish_parked();
        if released {
            self.kernel.publish_pending_trap(pid);
        }
        released
    }

    fn track_pending_fiber_bootstrap(&mut self, pid: dreamvm_term::Pid, token: i64) {
        let key = pid
            .local_parts(self.vm_identity_domain())
            .expect("a pending fiber bootstrap belongs to this VM");
        let replaced = self.pending_fiber_bootstraps.insert(key, token);
        debug_assert!(
            replaced.is_none(),
            "a fresh pid cannot replace a pending fiber"
        );
    }

    /// Drop a fiber that exited before its bootstrap BIF claimed the deposit.
    pub(crate) fn reap_pending_fiber_bootstrap(&mut self, pid: &dreamvm_term::Pid) {
        let Some(key) = pid.local_parts(self.vm_identity_domain()) else {
            return;
        };
        if let Some(token) = self.pending_fiber_bootstraps.remove(&key) {
            let _ = dreamvm_fiber::take_pending_fiber(token);
        }
    }
}

/// The synthetic `dreamvm_fiber:boot/1` module, retrieved from the dispatch
/// registry it was registered into at construction ([`install_fiber_module`],
/// called from `Scheduler::build`). Panics if it is absent -- the fiber tier is
/// baked into every scheduler, so its absence is a construction-wiring bug.
pub(crate) fn installed_fiber_module(sched: &Scheduler) -> std::sync::Arc<DreamModule> {
    let mod_idx = sched
        .atom_table()
        .intern(FIBER_MODULE)
        .expect("atom table cap: fiber module");
    sched
        .registered_module(&mod_idx)
        .expect("the synthetic fiber module is installed at scheduler construction")
}

#[cfg(test)]
mod startup_wait_tests {
    use super::*;
    use dreamvm_process::{FiberPark, ProcessStatus, SpawnOpts};

    fn scheduler() -> Scheduler {
        Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        )
    }

    #[test]
    fn synthetic_fiber_module_is_dispatch_only_and_not_loaded_code() {
        let scheduler = scheduler();
        let name = scheduler
            .atom_table()
            .intern(FIBER_MODULE)
            .expect("fiber module atom is installed at construction");
        let dispatch = scheduler
            .registered_module(&name)
            .expect("fiber trampoline is dispatchable");
        let snapshot = scheduler.module_table();
        assert!(Arc::ptr_eq(
            &dispatch,
            snapshot
                .get(&name)
                .expect("dispatch snapshot retains the exact fiber Arc")
        ));
        let code_server = scheduler.code_server();
        assert!(code_server.lookup_current(name.atom()).is_none());
        assert!(
            !code_server.is_loaded(name.atom()),
            "code:all_loaded must exclude the internal fiber trampoline"
        );
    }

    fn parked_fiber(
        scheduler: &mut Scheduler,
        park: FiberPark,
    ) -> (dreamvm_term::Pid, DirectoryGeneration) {
        let pid = scheduler.test_admit_resident(SpawnOpts::default());
        let generation = scheduler
            .test_resident_generation(&pid)
            .expect("a resident fiber has one current generation");
        scheduler
            .test_with_resident_mut_rescheduled(&pid, |process| {
                process.flags.is_fiber = true;
                process.status = ProcessStatus::TrapWaiting;
                process.set_fiber_park(park);
            })
            .expect("a resident fiber has one directory generation");
        (pid, generation)
    }

    #[test]
    fn exact_startup_release_is_one_shot_and_generation_qualified() {
        let mut scheduler = scheduler();
        let (pid, generation) = parked_fiber(&mut scheduler, FiberPark::StartupWaiting);
        let (_other, stale_generation) = parked_fiber(&mut scheduler, FiberPark::StartupWaiting);

        assert_ne!(generation, stale_generation);
        assert!(
            !scheduler.release_pending_child_startup_wait(&pid, stale_generation),
            "another directory generation cannot release this fiber"
        );
        assert!(
            scheduler
                .test_with_resident(&pid, |process| {
                    matches!(process.fiber_park(), Some(FiberPark::StartupWaiting))
                })
                .unwrap_or(false)
        );

        assert!(scheduler.release_pending_child_startup_wait(&pid, generation));
        assert!(
            scheduler
                .test_with_resident(&pid, |process| {
                    matches!(process.fiber_park(), Some(FiberPark::StartupReleased))
                })
                .unwrap_or(false)
        );
        assert!(
            !scheduler.release_pending_child_startup_wait(&pid, generation),
            "a duplicate exact wake is inert"
        );
        assert_eq!(
            scheduler.test_take_pending_trap_pids(),
            vec![pid],
            "the exact release publishes one terminal fiber poll"
        );
    }

    #[test]
    fn startup_release_does_not_consume_an_ordinary_fiber_park() {
        let mut scheduler = scheduler();
        let deadline_ms = 17;
        let (pid, generation) = parked_fiber(&mut scheduler, FiberPark::Sleep { deadline_ms });

        assert!(!scheduler.release_pending_child_startup_wait(&pid, generation));
        assert!(
            scheduler
                .test_with_resident(&pid, |process| {
                    matches!(
                        process.fiber_park(),
                        Some(FiberPark::Sleep { deadline_ms: 17 })
                    )
                })
                .unwrap_or(false)
        );
        assert!(
            scheduler.test_take_pending_trap_pids().is_empty(),
            "ordinary timer semantics receive no startup publication"
        );
    }
}
