// The BEAM execution component of `dreamvm-sched`. Its process kernel owns
// resident Process state, boxed interpreter Tasks, and run-lane membership in
// one ResidentStore. The surrounding Scheduler owns disjoint interpreter I/O,
// services, and observations for each exact leased slot.

#[cfg(test)]
rustler::init!("Elixir.PortedNif.Native");

pub mod affinity;
#[cfg(feature = "test-observability")]
pub mod authority_observation;
mod autoload;
mod break_info;
mod code_service;
pub mod controllers;
mod crashdump;
mod dist_outbox;
pub mod drive_ledger;
mod environment;
pub mod fiber;
#[cfg(feature = "test-observability")]
pub mod gc_root_observation;
mod io;
mod module_registry;
mod on_load;
mod root_inventory;
pub mod routing;
mod run_loop;
#[cfg(all(feature = "scoped-transaction-jit", feature = "test-observability"))]
#[doc(hidden)]
pub use run_loop::with_native_transaction_workspace_refusal;
pub mod scheduler_set;
mod task;
#[cfg(feature = "test-observability")]
pub mod work_observation;

#[doc(hidden)]
pub use code_service::ELIXIR_STARTUP_PREWARM_COHORT;

pub use controllers::application::{
    AppCallback, AppKeys, AppKeysLoadError, MaxLimit, kernel_app_keys_from_code_path,
    load_app_keys_from_bytes, pack_app_descriptor_etf,
};
pub use controllers::boot_executor::{
    BootExecError, BootExecutor, BootWaiter, DEFAULT_APPLY_SLOT_BUDGET, ensure_prim_loader_config,
};
pub use crashdump::CrashDumpHandle;
pub use dist_outbox::{DistOutbox, DistOutboxPublisher};
pub use dreamvm_node_substrate::{
    BreakInfoKind, ProcessKillEntry, SubstrateQuery, SubstrateQuerySender, query_break_info,
    query_kill_process, query_process_killer_list,
};
pub use environment::{BifDispatch, Environment, HaltKind, InitStopCompletion};
pub use io::SchedulerIo;
// The native callback handle is implemented in `dreamvm-node-substrate` so
// lower-layer consumers can use it without depending on the scheduler crate.
// Re-export it here as part of the scheduler's public surface.
pub use dreamvm_node_substrate::{
    NativeCallbackError, NativeCallbackHandle, NativeCallbackReceiveError, NativeCallbackReceiver,
    NativeCallbackTryRecvError,
};
pub use routing::{Channel, CrossSchedSignal, Receiver, Sender, StagedToken};
pub use run_loop::SchedulerDriveContext;
pub use scheduler_set::{SchedulerSet, home_index};
pub use task::Task;

/// Failure to hand interactive boot completion to its init relay.
#[doc(hidden)]
#[derive(Debug, thiserror::Error)]
pub enum InitStartedCompletionError {
    /// No registered init process can perform the notifications.
    #[error("interactive boot completion requires the registered init relay")]
    MissingInit,
    /// The scheduler rejected the notification cohort before publication.
    #[error("interactive boot notification queue is closed")]
    QueueClosed,
    /// A stale notification target panicked during guard-free retirement.
    #[error("interactive boot notification target retirement failed")]
    RetirementFailed,
}

/// Failure to publish OTP's dynamic-name key in this VM's persistent-term table.
#[derive(Debug, thiserror::Error)]
pub enum DynamicNodeNameKeyError {
    /// One of the two fixed key atoms could not be admitted.
    #[error("dynamic-name key atom admission failed")]
    AtomAdmission,
    /// The same-VM tuple key could not be detached.
    #[error("dynamic-name key construction failed")]
    KeyBuild,
    /// The immutable persistent-term replacement could not be published.
    #[error("dynamic-name key publication failed")]
    Put,
    /// The current value could not be read before OTP's conditional erase.
    #[error("dynamic-name key lookup failed")]
    Lookup,
    /// The immutable persistent-term erase could not be published.
    #[error("dynamic-name key erase failed")]
    Erase,
}

/// Failure to publish the boot default for the standard I/O servers.
#[derive(Debug, thiserror::Error)]
pub enum StdioDefaultEncodingKeyError {
    /// A fixed key atom could not be admitted.
    #[error("standard I/O encoding key atom admission failed")]
    AtomAdmission,
    /// The same-VM tuple key could not be detached.
    #[error("standard I/O encoding key construction failed")]
    KeyBuild,
    /// The canonical persistent-term publication rejected the candidate.
    #[error("standard I/O encoding publication failed: {rejection:?}")]
    Publication {
        /// The selected store's exact rejection.
        rejection: dreamvm_term::ResidentPersistentTermRejection,
    },
}

/// Recommended stack size for any OS thread that drives `Scheduler::run_one`
/// against a real-world Phoenix/Elixir workload.
///
/// External-fun dispatch can recursively enter the interpreter through
/// `apply_fun_inner`. Real Elixir workloads, including logging and protocol
/// dispatch, can therefore exceed the small default stacks used by some thread
/// builders and async runtimes.
///
/// # Sizing rationale
///
/// External-fun recursion is bounded by the interpreter's
/// `APPLY_FUN_MAX_DEPTH` of 256. Measurements put release frames around
/// 8.5 KiB per level, or roughly 2.2 MiB at the limit. Sixteen MiB leaves
/// room for the surrounding scheduler, BIF, and runtime call graph.
///
/// Debug frames are substantially larger and can exceed this recommendation
/// near the artificial recursion limit. Deep interpreter stress tests should
/// use a release build or choose a larger stack explicitly.
pub const BEAM_INTERP_STACK_SIZE: usize = 16 * 1024 * 1024;

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, MutexGuard, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

type RoutedHostOpSender = dreamvm_node_substrate::HostOpSender;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_bif_erlang::VmRegistries;

#[cfg(any(test, not(target_pointer_width = "64")))]
use dreamvm_code_server::StageModuleError;
use dreamvm_code_server::{
    ActivatedExecutionModule, CodePath, CodeServer, GenerationCommitError, StagedModuleToken,
};
#[cfg(target_pointer_width = "64")]
use dreamvm_code_server::{
    ModuleActivationBatchPreparationFailure, ModuleActivationBatchReservationFailure,
    StageModuleInvariantError,
};
use dreamvm_config::BootMode;

use dreamvm_ets::{
    ResidentAcTabApplicationMastersStep, ResidentAcTabHostKey, ResidentAcTabHostQueryRejection,
    ResidentAcTabHostQueryStep,
};
use dreamvm_ir::DreamModule;
use dreamvm_persistent_term::PersistentTermTable as PtTable;
use dreamvm_port::PortTable;

use dreamvm_process::PendingOwnedDistSend;
use dreamvm_process::{ExitReason, NameRegError, ProcessStatus, RegName};
use dreamvm_resources::DistInboxSender;
use dreamvm_resources::socket_delivery::SocketDeliveryRegistry;

use dreamvm_term::OwnedTerm;
#[cfg(test)]
use dreamvm_term::VmWireIdentity;
use dreamvm_term::{AtomIndex, Pid as DreamPid, Ref as DreamRef};

use erly_symbols::Mfa;
#[cfg(test)]
use erly_symbols::Pid as ErlPid;

const NATIVE_RESOURCE_FINALIZER_BATCH: usize = 64;

/// The NIF resource callback environment, which names an owner not a table.
///
/// Finalizers run at a scheduler boundary without a calling resident. The
/// process kernel lends identity, atom, liveness, and selected delivery
/// capabilities through this callback-scoped environment.
pub(crate) struct SchedulerResourceCallbackEnv<'a, 'scope> {
    kernel: &'a mut ProcessKernel,
    _scope: std::marker::PhantomData<&'scope mut ()>,
}

impl<'a, 'scope> SchedulerResourceCallbackEnv<'a, 'scope> {
    /// Lend the canonical kernel owner only for this callback invocation.
    pub(crate) fn new(kernel: &'a mut ProcessKernel) -> Self {
        Self {
            kernel,
            _scope: std::marker::PhantomData,
        }
    }
}

impl dreamvm_bif_traits::NifResourceCallbackEnv for SchedulerResourceCallbackEnv<'_, '_> {
    fn make_ref(&mut self) -> dreamvm_term::Ref {
        let counter = dreamvm_term::next_ref_counter();
        let words = dreamvm_term::ref_counter_words(counter);
        let identity_domain = self.kernel.state().identity_domain();
        identity_domain
            .mint_ref(words)
            .expect("fresh resource callback ref has valid words")
    }

    fn decode_nif_external_term_selected(
        &mut self,
        data: &[u8],
        safe: bool,
    ) -> Option<(
        std::sync::Arc<dreamvm_bif_traits::NifCallTermDocument>,
        usize,
    )> {
        dreamvm_bif_erlang::decode_nif_external_term_selected(
            data,
            safe,
            self.kernel.state().atom_table(),
            self.kernel.state().export_lookup().map(Arc::as_ref),
            self.kernel.state().identity_domain(),
        )
    }
    fn local_node(&self) -> erly_symbols::Atom {
        let identity_domain = self.kernel.state().identity_domain();
        identity_domain.wire_identity().atom().clone()
    }

    fn local_pid_domain(&mut self) -> dreamvm_bif_traits::LocalPidDomain {
        let identity_domain = self.kernel.state().identity_domain();
        dreamvm_bif_traits::LocalPidDomain::from_vm_domain(identity_domain.clone())
    }

    fn resource_identity_domain(&mut self) -> dreamvm_term::VmIdentityDomain {
        let identity_domain = self.kernel.state().identity_domain();
        identity_domain.clone()
    }

    fn intern_atom_utf8(
        &mut self,
        name: &str,
    ) -> Result<erly_symbols::Atom, dreamvm_bif_traits::NifResourceAtomAdmissionFailure> {
        self.kernel
            .state()
            .atom_table()
            .intern(name)
            .map(|atom| atom.atom().clone())
            .map_err(|_| dreamvm_bif_traits::NifResourceAtomAdmissionFailure::SystemLimit)
    }

    fn intern_atom_latin1(
        &mut self,
        bytes: &[u8],
    ) -> Result<erly_symbols::Atom, dreamvm_bif_traits::NifResourceAtomAdmissionFailure> {
        self.kernel
            .state()
            .atom_table()
            .intern_latin1(bytes)
            .map(|atom| atom.atom().clone())
            .map_err(|_| dreamvm_bif_traits::NifResourceAtomAdmissionFailure::SystemLimit)
    }

    fn existing_atom_latin1(&mut self, bytes: &[u8]) -> Option<erly_symbols::Atom> {
        let atom_table = self.kernel.state().atom_table();
        atom_table
            .existing_latin1(bytes)
            .map(|atom| atom.atom().clone())
    }

    fn canonical_local_pid(&mut self, pid: &dreamvm_term::Pid) -> Option<dreamvm_term::Pid> {
        let identity_domain = self.kernel.state().identity_domain();
        pid.local_parts(identity_domain)?;
        Some(pid.clone())
    }

    fn is_process_alive(&mut self, pid: &dreamvm_term::Pid) -> bool {
        let identity_domain = self.kernel.state().identity_domain();
        if pid.local_parts(identity_domain).is_none() {
            return false;
        }

        self.kernel.resident_is_alive_observed(pid)
    }

    fn whereis(&mut self, name: &erly_symbols::Atom) -> Option<dreamvm_term::Pid> {
        let atom_table = self.kernel.state().atom_table();
        let name = atom_table.existing(name.as_str())?;
        let registered = self.kernel.state().whereis_name(&name);
        match registered {
            Some(RegName::Pid(pid)) => Some(pid),
            Some(RegName::Port(_)) | None => None,
        }
    }

    fn nif_send_selected(
        &mut self,
        target: &dreamvm_term::Pid,
        msg: std::sync::Arc<dreamvm_bif_traits::NifCallTermDocument>,
    ) -> bool {
        use dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure;

        let route = match self.kernel.state().prepare_resident_delivery_route(target) {
            Ok(Some(route)) => route,
            Ok(None) | Err(()) => return false,
        };
        let recipe = match dreamvm_nif::EncodeSource::from_owned(msg)
            .seal_in(self.kernel.state().identity_domain())
        {
            Ok(recipe) => recipe,
            Err(_) => return false,
        };
        let (owned, plan) = recipe.into_parts();
        let atom_table = self.kernel.state().arc_atom_table();
        let built = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
            self.kernel.state().term_domain_lease(),
            owned,
            plan,
            |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
        );
        let message = match built {
            Ok((message, retirement_incident)) => {
                if retirement_incident {
                    tracing::error!(
                        target: "dreamvm_sched::resource_callback",
                        "selected callback message build contained a retirement panic"
                    );
                }
                message
            }
            Err(
                OffVmRecoverableOwnedTermBuildFailure::Retry { .. }
                | OffVmRecoverableOwnedTermBuildFailure::Fatal { .. },
            ) => return false,
        };
        let mut roles = Vec::new();
        if roles.try_reserve_exact(1).is_err() {
            return false;
        }
        let staged = dreamvm_process::ResidentOwnedSendPayload::from_owned_message(message)
            .into_local_message_with_storage(
                false,
                dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known(
                    "undefined",
                )),
                roles,
            );
        let delivery = match route.prepare_user_message_recover(staged) {
            Ok(delivery) => delivery,
            Err((_route, _staged)) => return false,
        };
        match self.kernel.with_resident_owner(|owner| {
            dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
        }) {
            Ok(published) => published,
            Err(incident) => {
                // Message and arrival-notice publication precede the only
                // fallible callback. The message is accepted even when waking
                // the destination scheduler reports an incident.
                crate::host_attachment::retire_panic_contained(incident);
                true
            }
        }
    }

    fn remove_selected_process_tracer_on_status(
        &mut self,
        session_id: u64,
        tracee: &dreamvm_term::Pid,
    ) {
        let Some(registries) = self.kernel.arc_vm_registries() else {
            return;
        };
        let mut displaced = None;
        let aggregate_flags = {
            let mut sessions = registries.trace_write();
            let Ok(reservation) = sessions.reserve_selected_tracee(session_id, 0) else {
                return;
            };
            let aggregate = sessions.sessions.iter().fold(0, |flags, (sid, row)| {
                if *sid == session_id {
                    flags
                } else {
                    flags
                        | row
                            .selected_tracees
                            .get(tracee)
                            .map_or(0, |(session_flags, _, _)| *session_flags)
                }
            });
            self.kernel.with_resident_ops(|ops| {
                ops.with_selected_tracee_aggregate(tracee, aggregate, || {
                    displaced = sessions
                        .publish_selected_tracee(
                            &reservation,
                            tracee.clone(),
                            dreamvm_trace::registry::SelectedTraceePublication::Remove,
                        )
                        .ok();
                });
            });
            aggregate
        };
        self.kernel.with_beam_task_mut(tracee, |task| {
            task.interp
                .refresh_selected_current_trace_flags(aggregate_flags);
        });
        drop(displaced);
    }
}

// ---------------------------------------------------------------------------
// Pillar-3 virtual time: the test-side clock verbs
// ---------------------------------------------------------------------------

/// The test-side control surface over a VM's virtual clock (testing-experience
/// pillar 3): the Rust analogue of `DreamVM.Test.Clock`.
///
/// Obtain one from [`Scheduler::enable_virtual_clock`] (which grants the
/// capability at VM construction) or [`Scheduler::test_clock`] (which returns
/// [`ClockCapabilityError`] on a VM that never enabled it). Cloning shares the
/// same VM clock; every clone drives the one time source.
///
/// The verbs move the VM's single virtual monotonic value, which every
/// monotonic reader in DREAM funnels through -- timer arming, timer firing, and
/// `erlang:monotonic_time` -- so freezing holds a `receive ... after`
/// deadline indefinitely and [`advance`](Self::advance) fires it deterministically.
/// Each verb also pokes the scheduler's inbox notify so a timer-parked scheduler
/// wakes and expires the now-due timers on its next slot instead of waiting out
/// its park cap.
#[derive(Clone, Debug)]
pub struct TestClock {
    clock: Arc<dreamvm_timer::VirtualClock>,
    doorbells: Arc<crate::environment::SchedulerDoorbells>,
}

impl TestClock {
    /// Capture the current real monotonic time and hold it: subsequent time
    /// reads on this VM return a constant until [`advance`](Self::advance) moves
    /// it or [`unfreeze`](Self::unfreeze) restores real time.
    pub fn freeze(&self) {
        self.clock.freeze();
        self.doorbells.ring_all();
    }

    /// Advance virtual time by `delta`, freezing first if the clock was running.
    ///
    /// A parked scheduler holding a `receive ... after` timer whose virtual
    /// deadline this crosses wakes and fires it on its next slot.
    pub fn advance(&self, delta: Duration) {
        let delta_ns = u64::try_from(delta.as_nanos()).unwrap_or(u64::MAX);
        self.clock.advance(delta_ns);
        self.doorbells.ring_all();
    }

    /// Release the freeze: time reads resume from the real OS monotonic clock.
    /// Also leaves timeout-compression mode.
    pub fn unfreeze(&self) {
        self.clock.unfreeze();
        self.doorbells.ring_all();
    }

    /// Engage timeout-compression mode: freeze time (if it was running), then
    /// let an idle scheduler jump virtual now straight to the next timer
    /// deadline. A retry loop that sleeps 30 s per attempt collapses to
    /// milliseconds with no explicit [`advance`](Self::advance) call -- every
    /// `receive ... after` and `timer:sleep` fires the instant the VM would
    /// otherwise sit idle waiting for it.
    ///
    /// Compression only skips time while the VM is genuinely idle: an in-flight
    /// async-I/O trap, an armed socket, or an open port suspends it, so a test
    /// mixing real I/O with virtual time never skips the time that I/O waits on.
    /// [`unfreeze`](Self::unfreeze) leaves compression and restores real time.
    pub fn compress(&self) {
        self.clock.freeze();
        self.clock.set_compression(true);
        self.doorbells.ring_all();
    }

    /// Whether virtual time is currently frozen (or advanced) on this VM.
    #[must_use]
    pub fn is_frozen(&self) -> bool {
        self.clock.is_enabled()
    }

    /// Whether timeout-compression mode is engaged on this VM.
    #[must_use]
    pub fn is_compressing(&self) -> bool {
        self.clock.is_compression_enabled()
    }
}

/// A [`TestClock`] was requested from a VM that was not constructed with the
/// virtual-clock test capability. The capability is granted only at VM
/// construction, so a production or pure-BEAM VM can never be frozen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockCapabilityError;

impl std::fmt::Display for ClockCapabilityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "this VM was not constructed with the virtual-clock test capability; \
             enable it at VM construction to freeze or advance time",
        )
    }
}

impl std::error::Error for ClockCapabilityError {}

// ---------------------------------------------------------------------------
// GC root-scan extent helper (used by run_loop/mod.rs)
// ---------------------------------------------------------------------------

/// Compute the X-register root-scan extent for the slot-boundary GC.
///
/// Returns the number of X-registers the GC must trace, given the most recent
/// `live` hint observed from a BEAM op (`gc_bif1/2/3`, `allocate`, `test_heap`)
/// and the size of the register file.
///
/// `Some(live)`: the narrowed extent matching BEAM's live-register convention,
/// `min(live, x_reg_len)`. `None`: fall back to scanning the full register
/// file. Conservative but safe: over-traces dead slots without dropping live
/// roots. This is the path
/// taken on the first slot of a fresh process, after an exception unwind that
/// did not pass through a live-bearing op, or in any other situation where the
/// hint was never set.
///
/// OTP source: `erts/emulator/beam/erl_gc.c` -- `garbage_collect_main` passes
/// `objv = reg, nobj = LIVE_REGS` (the live operand from the call site); the
/// root scan walks `objv[0..nobj]` only.
pub(crate) fn gc_x_root_extent(live_hint: Option<u16>, x_reg_len: usize) -> usize {
    match live_hint {
        Some(live) => (live as usize).min(x_reg_len),
        None => x_reg_len,
    }
}

// ---------------------------------------------------------------------------
// Public re-exports from deps used by callers
// ---------------------------------------------------------------------------

/// Re-export `LatencyPolicy` so callers don't need to import `dreamvm-interp`
/// directly for the scheduler's concrete policy type.
pub use dreamvm_interp::LatencyPolicy;

/// Re-export the interpreter error used by [`SchedulerEntryError`].
pub use dreamvm_interp::InterpError;

/// Re-export `InitArgs` so the CLI can populate the scheduler's
/// command-line flag table without a direct `dreamvm-interp` dependency.
pub use dreamvm_interp::InitArgs;

/// Re-export `SpawnOpts` so callers can configure spawn options without a
/// direct dependency on `dreamvm-process`.
pub use dreamvm_process::SpawnOpts;

// ---------------------------------------------------------------------------
// EntryPoint
// ---------------------------------------------------------------------------

/// The function to invoke when a process slot runs.
///
/// Carries the resolved `AtomIndex` of the function name and the argument
/// terms loaded into `X[0..args.len()]` before the slot begins.
pub struct EntryPoint {
    /// Atom index of the function name within the module.
    pub function: AtomIndex,

    /// Canonical argument owners imported into the unpublished child heap.
    pub args: Vec<OwnedTerm>,
}

/// A typed failure before a direct BEAM child becomes observable.
///
/// Direct scheduler admission resolves the exact module entry and retains all
/// fallible capacity before publishing a pid. BEAM `spawn` BIFs use the
/// separate [`dreamvm_process::SpawnIntent`] path and retain their ordinary
/// asynchronous `undef` semantics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirectSpawnError {
    /// The activated execution owner belongs to another VM.
    ForeignModule {
        /// Canonical module identity carried by the foreign owner.
        module: erly_symbols::Atom,
    },
    /// The argument vector cannot be represented by BEAM's `u32` arity.
    ArityOverflow {
        /// Host-side argument count that overflowed the BEAM arity field.
        arity: usize,
    },
    /// The requested function and arity do not exist in this module.
    UndefinedFunction {
        /// Module whose function index was consulted.
        module: AtomIndex,
        /// Requested function atom.
        function: AtomIndex,
        /// Checked BEAM arity.
        arity: u32,
    },
    /// `+P` or an exact backing-store reservation could not be retained.
    SystemLimit,
}

/// Failure to publish one joined callable and dispatch generation.
#[derive(Debug, thiserror::Error)]
pub enum SchedulerModuleRegistrationError {
    /// The activated execution owner belongs to another VM.
    #[error("activated module {module} belongs to another VM")]
    ForeignVm {
        /// Canonical module identity carried by the foreign owner.
        module: erly_symbols::Atom,
    },
    /// Strict linked-import validation rejected the candidate before either
    /// module authority changed.
    #[error(transparent)]
    StrictImport(#[from] dreamvm_nif::imports::StrictImportViolation),
}

/// Unchanged portable inputs waiting for the code writer permission.
#[doc(hidden)]
pub struct PortableModuleBatchPermissionRetry {
    modules: Vec<Arc<DreamModule>>,
    retry: dreamvm_code_server::CodePermissionRetry,
}

impl std::fmt::Debug for PortableModuleBatchPermissionRetry {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PortableModuleBatchPermissionRetry")
            .finish_non_exhaustive()
    }
}

impl PortableModuleBatchPermissionRetry {
    /// Recover unchanged inputs and the exact permission-release observation.
    pub fn into_parts(
        self,
    ) -> (
        Vec<Arc<DreamModule>>,
        dreamvm_code_server::CodePermissionRetry,
    ) {
        (self.modules, self.retry)
    }
}

/// Failure to bind and publish one portable module batch for direct execution.
///
/// Portable [`DreamModule`] owners are preactivation input only. Success
/// returns the exact immutable snapshot reloaded from the scheduler's single
/// dispatch registry after one composite publication.
#[doc(hidden)]
#[derive(Debug, thiserror::Error)]
pub enum PortableModuleBatchActivationError {
    /// Another code transaction owns the writer; no portable input was staged.
    #[error("portable module activation awaits code permission")]
    PermissionBusy {
        /// Unchanged source cohort and exact wakeable retry.
        retry: PortableModuleBatchPermissionRetry,
    },
    /// The code server closed before portable inputs could be staged.
    #[error("portable module activation code server is closed")]
    CodeClosed,
    /// Host storage for the exact activated-owner cohort could not be retained.
    #[error("portable module activation cohort storage allocation failed")]
    Storage,
    /// One portable batch named the same canonical module more than once.
    #[error("portable module activation batch repeats module {module}")]
    DuplicateModule {
        /// Canonical repeated module name.
        module: erly_symbols::Atom,
    },
    /// Default-runtime staging rejected the complete portable cohort.
    #[cfg(not(target_pointer_width = "64"))]
    #[error("portable module batch staging failed: {source}")]
    Staging {
        /// Exact code-server staging failure.
        #[source]
        source: StageModuleError,
    },
    /// Selected batch reservation rejected the complete portable cohort.
    #[cfg(target_pointer_width = "64")]
    #[error("portable module batch reservation failed: {source}")]
    BatchReservation {
        /// Complete reservation diagnosis.
        #[source]
        source: ModuleActivationBatchReservationFailure,
    },
    /// Selected destination activation rejected one batch member.
    #[cfg(target_pointer_width = "64")]
    #[error("portable module batch activation failed: {source}")]
    BatchPreparation {
        /// Exact destination activation failure.
        #[source]
        source: ModuleActivationBatchPreparationFailure,
    },
    /// Selected activation failed and exact batch retirement also failed.
    #[cfg(target_pointer_width = "64")]
    #[error("portable module batch activation failed ({preparation}) and abort failed: {abort}")]
    BatchPreparationAbort {
        /// First activation failure.
        preparation: ModuleActivationBatchPreparationFailure,
        /// Exact reservation-abort failure.
        abort: StageModuleInvariantError,
    },
    /// Allocation-complete selected staging rejected an internal invariant.
    #[cfg(target_pointer_width = "64")]
    #[error("portable module batch completion failed: {source}")]
    BatchCompletion {
        /// Exact candidate invariant rejection.
        #[source]
        source: StageModuleInvariantError,
    },
    /// CodeServer prepublication validation rejected the staged cohort.
    #[error("portable module batch callable publication failed: {source}")]
    CallablePublication {
        /// Exact generation commit rejection.
        #[source]
        source: GenerationCommitError,
    },
    /// The complete activated cohort failed registry validation before publish.
    #[error(transparent)]
    Registration(#[from] SchedulerModuleRegistrationError),
}

/// Failure to lower and publish the boot-time ERTS preloaded cohort.
///
/// The portable source cohort is lowered completely before any name is marked
/// preloaded. Once lowering succeeds, every name is registered as preloaded
/// and sticky before the existing joined callable-and-dispatch publication.
#[doc(hidden)]
#[derive(Debug, thiserror::Error)]
pub enum PreloadedModuleBatchActivationError {
    /// One source module could not be lowered with this VM's frozen BIF table.
    #[error("preloaded module {module} could not be lowered: {source}")]
    Lower {
        /// Canonical module identity.
        module: erly_symbols::Atom,
        /// Exact IR-lowering failure.
        #[source]
        source: dreamvm_ir::IrError,
    },
    /// A concurrent code mutation already owns one preloaded module name.
    #[error("preloaded module {module} collided with an activation in progress")]
    Registration {
        /// Canonical module identity.
        module: erly_symbols::Atom,
        /// Exact activation retry retained for diagnosis.
        retry: dreamvm_code_server::ModuleActivationRetry,
    },
    /// Joined callable-and-dispatch publication rejected the complete cohort.
    #[error(transparent)]
    Activation(#[from] PortableModuleBatchActivationError),
}

impl From<crate::module_registry::ForeignDispatchModule> for SchedulerModuleRegistrationError {
    fn from(error: crate::module_registry::ForeignDispatchModule) -> Self {
        Self::ForeignVm {
            module: error.module,
        }
    }
}

impl std::fmt::Display for DirectSpawnError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ForeignModule { module } => {
                write!(f, "direct entry module {module} belongs to another VM")
            }
            Self::ArityOverflow { arity } => {
                write!(f, "direct entry arity {arity} exceeds BEAM's u32 arity")
            }
            Self::UndefinedFunction {
                module,
                function,
                arity,
            } => write!(
                f,
                "direct entry {module:?}:{function:?}/{arity} is undefined"
            ),
            Self::SystemLimit => write!(f, "direct process admission reached system_limit"),
        }
    }
}

impl std::error::Error for DirectSpawnError {}

// ---------------------------------------------------------------------------
// RunResult
// ---------------------------------------------------------------------------

/// Heap-independent value surfaced by a completed scheduler drive.
#[doc(hidden)]
pub type SchedulerRunValue = dreamvm_term::OwnedTerm;

/// A terminal outcome that prevents a scheduled entry from returning a value.
///
/// A node halt is distinct from an entry exception or node-termination reason.
/// Runtime integrations may return its requested status to their host without
/// terminating the embedding Rust process.
#[derive(Debug, thiserror::Error)]
#[allow(
    clippy::large_enum_variant,
    reason = "retain the original move-only interpreter error without allocating at the entry boundary"
)]
pub enum SchedulerEntryError {
    /// The entry or scheduler failed, retaining the original interpreter cause.
    #[error(transparent)]
    Interpreter(#[from] InterpError),
    /// The node requested termination with this status.
    #[error("node halt requested with status {0}")]
    HaltRequested(i32),
}

/// Heap-independent reason surfaced after one scheduler-owned process close.
///
/// Process-internal [`ExitReason`] uses a resident root for arbitrary selected
/// reasons because it also drives live signal delivery. A completed scheduler
/// result outlives that resident, so the selected boundary carries the exact
/// immutable owner instead. `normal` remains the semantic sentinel; every
/// other reason is reported as an abnormal owned value.
#[derive(Debug)]
pub enum SchedulerExitReason {
    /// The process completed with the canonical `normal` reason.
    Normal,
    /// The process completed with any non-`normal` reason.
    Abnormal(dreamvm_term::OwnedTerm),
}

impl SchedulerExitReason {
    pub(crate) fn from_owned(reason: dreamvm_term::OwnedTerm) -> Self {
        if reason
            .as_portable_atom()
            .is_some_and(|atom| atom.as_str() == "normal")
        {
            Self::Normal
        } else {
            Self::Abnormal(reason)
        }
    }
}

/// A completed scheduler operation that could not return normally.
///
/// Uncaught exceptions retain their detached reason and stacktrace after the
/// process closes. Materialization failures leave the process resident and
/// preserve their typed cause.
#[derive(Debug, thiserror::Error)]
pub enum SchedulerRunError {
    /// An uncaught exception whose process has completed close.
    #[error("uncaught exception: {0:?}")]
    OwnedUncaughtException(dreamvm_interp::OwnedUncaughtException),
    /// A resident operand could not be materialized.
    #[error("operand materialization failed: {0}")]
    OperandMaterializationFailed(#[source] dreamvm_interp::OperandMaterializationFailure),
    /// A resident select value could not be materialized.
    #[error("select_val materialization failed: {0}")]
    SelectValMaterializationFailed(#[source] dreamvm_interp::SelectValMaterializationFailure),
    /// A pending module activation retry could not be installed.
    #[error("module activation retry trap installation failed")]
    ModuleActivationRetryInstallFailed,
}

impl From<SchedulerRunError> for InterpError {
    fn from(error: SchedulerRunError) -> Self {
        match error {
            SchedulerRunError::OwnedUncaughtException(value) => Self::OwnedUncaughtException(value),
            SchedulerRunError::OperandMaterializationFailed(value) => {
                Self::OperandMaterializationFailed(value)
            }
            SchedulerRunError::SelectValMaterializationFailed(value) => {
                Self::SelectValMaterializationFailed(value)
            }
            SchedulerRunError::ModuleActivationRetryInstallFailed => {
                Self::ModuleActivationRetryInstallFailed
            }
        }
    }
}

/// The outcome of a `Scheduler::run_one()` or `Scheduler::run()` call.
#[derive(Debug)]
// Carry the completed interpreter outcome inline: returning an exception
// must not allocate after its process has retired.
#[allow(clippy::large_enum_variant)]
pub enum RunResult {
    /// No process is runnable *right now*.
    ///
    /// This is emphatically NOT "all processes have exited". Live processes
    /// may still be parked on a `receive`, on a timer, or -- since whole-file
    /// I/O and module loading became trap-offloaded -- on an in-flight host
    /// operation running off the scheduler thread. In every one of those
    /// cases the run queue is legitimately empty while work is still
    /// outstanding, and a later `run_one()` will resume.
    ///
    /// So `Drained` alone is not evidence of a deadlock, and a drive loop
    /// that counts consecutive `Drained` results to detect one is counting
    /// spins, not time: with a trap in flight the loop can burn a budget of
    /// thousands in microseconds while the host read is still perfectly
    /// healthy. Use [`Scheduler::park_for_pending_trap`] to wait out an
    /// offload, [`Scheduler::park_for_io_public`] for port data, and
    /// [`Scheduler::has_runnable_work`] to ask the direct question. The
    /// production drive loops (`Scheduler::run`, `Scheduler::run_entry`) do
    /// exactly this before treating a drain as terminal.
    Drained,
    /// A retained scheduler operation needs one process-admission seat and
    /// cannot make progress until the shared capacity epoch advances.
    ///
    /// Unlike [`Self::Drained`], this is an explicit one-slot wait contract.
    /// Runtime owners must park through
    /// [`Scheduler::park_for_process_capacity`] before retrying so a release
    /// between observation and notification arming cannot be lost.
    ProcessCapacityWait(ProcessCapacityWait),
    /// A selected resident Action remains retained behind a bounded blocker.
    ///
    /// Production drive loops arm the scheduler notifier and park for at most
    /// 10 ms before retrying, so a notification can wake them early while the
    /// bounded fallback prevents a missed notification from stranding work.
    /// Direct one-slot callers can observe the exact resident that withheld
    /// quiescence without treating the empty run lane as fully drained.
    ResidentActionWait(dreamvm_term::Pid),
    /// A retained OTP system-profile event could not be published yet.
    /// Drive loops park briefly, then retry it before another BEAM slot.
    ProfileDeliveryWait,
    /// Exact VM-wide trace control withholds ordinary process dispatch.
    /// Runtime owners keep driving accepted control and terminal work and park
    /// briefly between attempts through [`Scheduler::park_for_io_public`].
    TraceLifecycleWait,
    /// The process ended an execution slice and was re-enqueued.
    ///
    /// The scheduler returned control to the caller; the process will run
    /// again when `run_one()` or `run()` is called again. A real scheduling
    /// checkpoint closes its allowance; an internal Service return retains it.
    Yielded(dreamvm_term::Pid),
    /// The given process exited normally (its top-level function returned).
    ///
    /// The third field is the process's return value (`X[0]` at the moment
    /// of normal return). For the entry process this is the call result;
    /// for worker processes spawned by `spawn/3` it is typically `ok` or
    /// a sentinel, but callers should not rely on that.
    Exited(
        dreamvm_term::Pid,
        SchedulerExitReason,
        dreamvm_term::OwnedTerm,
    ),
    /// A process reported a completed exception or a typed scheduler failure.
    ///
    /// An uncaught exception follows process close. Materialization and
    /// activation retry failures retain the process as described by
    /// [`SchedulerRunError`].
    Exception(dreamvm_term::Pid, SchedulerRunError),
    /// The given process blocked on a `receive` with no matching message.
    ///
    /// The process is parked; it will be re-enqueued when a message arrives.
    Waiting(dreamvm_term::Pid),
    /// An application controller or tracked application master exited in a way
    /// that takes the node down. The term carries the controller's exit reason
    /// or the OTP `{application_terminated, App, Reason}` shape from the
    /// scheduler-side model. The driving loop stops and surfaces it; a real
    /// node maps it to VM shutdown.
    ///
    /// OTP source: `application_controller:handle_info({'EXIT', Pid, Reason})`
    /// returns `{stop, {application_terminated, AppName, Reason}}` for a
    /// `permanent` app (or `transient` with a non-`normal` reason), which
    /// terminates the `application_controller` `gen_server` and thus the node
    /// (`application_controller.erl:1251`).
    NodeTerminated(dreamvm_term::OwnedTerm),
    /// A BEAM process called `init:stop(N)`, `init:stop()`, or `init:reboot()`.
    ///
    /// The integer payload is the requested OS exit code:
    /// - `>= 0`: exit with that code (`init:stop/0` = 0, `init:stop(N)` = N).
    /// - `-1`: reboot requested (`init:reboot/0`); the daemon should exit with
    ///   code 1 so heart / systemd restarts the node.
    ///
    /// The daemon loop breaks out immediately and propagates the code to the
    /// OS `exit()`. Application teardown is left to the teardown sweep
    /// already in place for `NodeTerminated`.
    HaltRequested(i32),
}

/// One scheduler slot's source-free system events in publication order.
/// The profile seats retain their existing bound; a slot admits its schedule
/// pair before dispatch, so the out edge cannot exhaust the queue.
///
/// This has no allocator path at an activity edge. A refused front stays in
/// place and stops the next BEAM dispatch until publication or target loss.
pub(crate) struct PendingSelectedSystemProfiles {
    entries: Box<[Option<PendingSelectedSystemEvent>; 12]>,
    len: usize,
    gc_retry_seat: Option<crate::run_loop::GcRetrySeat>,
    vm: std::sync::Weak<dreamvm_bif_erlang::vm_registries::VmRegistries>,
}

/// Original execution disposition retained across system publication retry.
/// A scheduler Service return does not end the logical BEAM turn.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum BeamTurnCompletion {
    Service,
    ScheduleOut,
}

/// The existing completed slot and prepared close retained behind its out edge.
/// Its outputs are immutable owned values; the original prepared close keeps
/// its existing selected lifecycle authority until publication.
pub(crate) struct PendingSelectedCompletedSlot {
    pub(crate) turn_completion: BeamTurnCompletion,
    pub(crate) driven:
        crate::process_kernel::DrivenBeam<(RunResult, crate::run_loop::PostBeamSlotEffect)>,
    pub(crate) on_load_effect: Option<crate::task::OnLoadCoordinatorTerminalEffect>,
    // Derived from the original exact task lease, not a task-state mirror.
    pub(crate) gc_start_trace_pending: bool,
    // Rootless cleanup incident, selected before the original out edge. Close
    // cannot consume the resident until that edge crosses the existing FIFO.
    pub(crate) cleanup_incident: Option<PendingSelectedSlotIncident>,
}

/// One invoking slot's caught cleanup incident. This carries no terminal
/// authority; only the canonical selector can claim the still-current owner.
/// Aborted FIFO/slot retirement contains an arbitrary panic-payload destructor.
pub(crate) struct PendingSelectedSlotIncident {
    pid: dreamvm_term::Pid,
    payload: Option<crate::host_attachment::HostPanic>,
}

impl PendingSelectedSlotIncident {
    pub(crate) fn new(pid: dreamvm_term::Pid, payload: crate::host_attachment::HostPanic) -> Self {
        Self {
            pid,
            payload: Some(payload),
        }
    }

    pub(crate) fn take(&mut self) -> (dreamvm_term::Pid, crate::host_attachment::HostPanic) {
        (
            self.pid.clone(),
            self.payload
                .take()
                .expect("one slot incident transfers once"),
        )
    }
}

impl Drop for PendingSelectedSlotIncident {
    fn drop(&mut self) {
        if let Some(payload) = self.payload.take() {
            crate::host_attachment::retire_panic_contained(payload);
        }
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "completed slot retains its terminal effect without allocating at suspension"
)]
pub(crate) enum PendingSelectedSystemEvent {
    Profile(dreamvm_bif_erlang::system_profile::SelectedProfileEvent),
    Capture(crate::process_kernel::PendingSelectedScheduleCapture),
    Schedule(crate::process_kernel::PendingSelectedScheduleTrace),
    GarbageCollection(crate::process_kernel::PendingSelectedGcTrace),
    CompletedSlot(PendingSelectedCompletedSlot),
}

impl PendingSelectedSystemProfiles {
    pub(crate) fn has_pending(&self) -> bool {
        self.len != 0
    }

    pub(crate) fn new(vm: &Arc<dreamvm_bif_erlang::vm_registries::VmRegistries>) -> Self {
        // Allocate the bounded seats during construction, without first
        // placing the complete terminal-event array on the caller's stack.
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(12)
            .expect("scheduler construction reserves its system event seats");
        entries.resize_with(12, || None);
        let entries = entries
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("system event seats retain their exact bound"));
        Self {
            entries,
            len: 0,
            gc_retry_seat: None,
            vm: Arc::downgrade(vm),
        }
    }

    /// Admit an empty retry seat before any opcode can enable GC tracing.
    #[inline(never)]
    pub(crate) fn take_gc_retry_seat(&mut self) -> Result<crate::run_loop::GcRetrySeat, ()> {
        if let Some(seat) = self.gc_retry_seat.take() {
            return Ok(seat);
        }
        let mut seat = Vec::new();
        seat.try_reserve_exact(1).map_err(|_| ())?;
        seat.push(None);
        seat.into_boxed_slice().try_into().map_err(|_| ())
    }

    pub(crate) fn restore_gc_retry_seat(&mut self, seat: crate::run_loop::GcRetrySeat) {
        assert!(
            seat[0].is_none(),
            "scratch retains no GC purpose or process value"
        );
        if self.gc_retry_seat.is_none() {
            self.gc_retry_seat = Some(seat);
        }
    }

    /// Check fixed FIFO seats before admitting another irreversible callback.
    pub(crate) fn can_admit_profile_events(&self, count: usize) -> bool {
        count <= self.entries.len() - self.len
    }

    pub(crate) fn push(&mut self, event: dreamvm_bif_erlang::system_profile::SelectedProfileEvent) {
        assert!(
            self.len < self.entries.len(),
            "one slot exceeded its profile event seats"
        );
        self.entries[self.len] = Some(PendingSelectedSystemEvent::Profile(event));
        self.len += 1;
    }

    pub(crate) fn front(
        &self,
    ) -> Option<&dreamvm_bif_erlang::system_profile::SelectedProfileEvent> {
        match self.entries[0].as_ref() {
            Some(PendingSelectedSystemEvent::Profile(event)) => Some(event),
            _ => None,
        }
    }

    pub(crate) fn capture_front(
        &self,
    ) -> Option<&crate::process_kernel::PendingSelectedScheduleCapture> {
        match self.entries[0].as_ref() {
            Some(PendingSelectedSystemEvent::Capture(request)) => Some(request),
            _ => None,
        }
    }

    pub(crate) fn replace_capture_front(
        &mut self,
        event: crate::process_kernel::PendingSelectedScheduleTrace,
    ) {
        assert!(
            matches!(
                self.entries[0],
                Some(PendingSelectedSystemEvent::Capture(_))
            ),
            "one admitted edge replaces its capture purpose"
        );
        self.entries[0] = Some(PendingSelectedSystemEvent::Schedule(event));
    }

    pub(crate) fn push_capture(
        &mut self,
        request: crate::process_kernel::PendingSelectedScheduleCapture,
    ) {
        assert!(
            self.len < self.entries.len(),
            "an admitted edge owns its capture seat"
        );
        self.entries[self.len] = Some(PendingSelectedSystemEvent::Capture(request));
        self.len += 1;
    }

    pub(crate) fn schedule_front_mut(
        &mut self,
    ) -> Option<&mut crate::process_kernel::PendingSelectedScheduleTrace> {
        match self.entries[0].as_mut() {
            Some(PendingSelectedSystemEvent::Schedule(event)) => Some(event),
            _ => None,
        }
    }

    pub(crate) fn schedule_pair_fits(&self) -> bool {
        self.entries.len().saturating_sub(self.len) >= 4
    }

    pub(crate) fn push_schedule(
        &mut self,
        event: crate::process_kernel::PendingSelectedScheduleTrace,
    ) {
        assert!(
            self.len < self.entries.len(),
            "an admitted schedule edge owns its FIFO seat"
        );
        self.entries[self.len] = Some(PendingSelectedSystemEvent::Schedule(event));
        self.len += 1;
    }

    pub(crate) fn gc_front_mut(
        &mut self,
    ) -> Option<&mut crate::process_kernel::PendingSelectedGcTrace> {
        match self.entries[0].as_mut() {
            Some(PendingSelectedSystemEvent::GarbageCollection(event)) => Some(event),
            _ => None,
        }
    }

    pub(crate) fn push_gc(&mut self, event: crate::process_kernel::PendingSelectedGcTrace) {
        assert!(
            self.len < self.entries.len(),
            "one admitted collection owns its end seat"
        );
        self.entries[self.len] = Some(PendingSelectedSystemEvent::GarbageCollection(event));
        self.len += 1;
    }

    pub(crate) fn completed_slot_is_front(&self) -> bool {
        matches!(
            self.entries[0],
            Some(PendingSelectedSystemEvent::CompletedSlot(_))
        )
    }

    pub(crate) fn push_completed_slot(&mut self, slot: PendingSelectedCompletedSlot) {
        assert!(
            self.len < self.entries.len(),
            "an admitted out edge owns its completion seat"
        );
        self.entries[self.len] = Some(PendingSelectedSystemEvent::CompletedSlot(slot));
        self.len += 1;
    }

    pub(crate) fn take_completed_slot(&mut self) -> Option<PendingSelectedCompletedSlot> {
        if !self.completed_slot_is_front() {
            return None;
        }
        let Some(PendingSelectedSystemEvent::CompletedSlot(slot)) = self.entries[0].take() else {
            unreachable!("the completed FIFO front was checked");
        };
        self.pop();
        Some(slot)
    }

    pub(crate) fn take_shutdown_front(&mut self) -> Option<PendingSelectedSystemEvent> {
        let event = self.entries[0].take()?;
        self.pop();
        Some(event)
    }

    pub(crate) fn pop(&mut self) {
        assert!(self.len != 0, "profile FIFO pop requires one event");
        let retired = self.entries[0].take();
        for index in 1..self.len {
            self.entries[index - 1] = self.entries[index].take();
        }
        self.entries[self.len - 1] = None;
        self.len -= 1;
        let incident = match retired {
            Some(PendingSelectedSystemEvent::Schedule(event)) => event.retire(),
            Some(PendingSelectedSystemEvent::GarbageCollection(event)) => event.retire(),
            event => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(event))),
        };
        if let Err(incident) = incident {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }
}

impl Drop for PendingSelectedSystemProfiles {
    fn drop(&mut self) {
        if let Some(vm) = self.vm.upgrade() {
            for event in self.entries.iter().flatten() {
                if let PendingSelectedSystemEvent::Profile(event) = event {
                    vm.cancel_selected_system_profile_delivery(event.sequence);
                }
            }
        }
    }
}

/// Scalar view of one selected process-exit trace mailbox message.
///
/// This test-only observation keeps resident execution words and heap
/// authority inside the scheduler. Integration tests use it to prove that a
/// real BEAM terminal published the exact process-tracer event.
#[cfg(feature = "test-observability")]
#[doc(hidden)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SelectedExitTraceObservation {
    /// PID named by the trace message.
    pub tracee: dreamvm_term::Pid,
    /// Atom exit reason when the observed reason is an atom.
    pub reason_atom: Option<String>,
    /// Wall-clock timestamp tuple for a `trace_ts` event.
    pub timestamp: Option<[i64; 3]>,
}

/// Scalar observation carried by [`RunResult::ProcessCapacityWait`].
///
/// It contains no process or coordinator authority. The owning scheduler uses
/// it only to arm its existing notifier and recheck the shared admission epoch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProcessCapacityWait {
    epoch: u64,
}

impl ProcessCapacityWait {
    /// The exact process-capacity generation observed by the rejected work.
    #[must_use]
    pub const fn epoch(self) -> u64 {
        self.epoch
    }
}

// ---------------------------------------------------------------------------
// SchedulerId
// ---------------------------------------------------------------------------

/// One-based scheduler identity, matching
/// `erlang:system_info(scheduler_id)`.
///
/// OTP numbers schedulers `1..=erlang:system_info(schedulers)`
/// (`erts/emulator/beam/erl_process.h` -- `ErtsSchedulerData.no`). DREAM
/// mirrors that numbering across every scheduler in a [`SchedulerSet`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SchedulerId(pub u32);

impl SchedulerId {
    /// The primary scheduler's id.
    pub const FIRST: SchedulerId = SchedulerId(1);

    /// The raw 1-based scheduler number (the value
    /// `erlang:system_info(scheduler_id)` returns).
    pub fn get(self) -> u32 {
        self.0
    }
}

// ---------------------------------------------------------------------------
// Scheduler
// ---------------------------------------------------------------------------

/// Immutable exact-owner dispatch snapshot acquired from one scheduler VM.
#[doc(hidden)]
pub type ModuleDispatchSnapshot = Arc<dreamvm_interp::ModuleDispatchTable>;
type PlacementHomeResolver = Box<dyn Fn(&DreamPid) -> Option<usize> + Send + Sync>;

struct SlotContextCache {
    init_args_generation: u64,
    init_args: Arc<dreamvm_interp::InitArgs>,
    #[cfg(feature = "beam")]
    cleanup_spare: Option<crate::process_kernel::PreparedResidentTerminalCleanupOwner>,
    #[cfg(feature = "beam")]
    materialization_spare: crate::task::ResidentMaterializationSeat,
}

impl SlotContextCache {
    fn new(env: &Environment) -> Self {
        let init_args_generation = env
            .init_args_generation
            .load(std::sync::atomic::Ordering::Acquire);
        let init_args = Arc::clone(
            &*env
                .init_args
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        Self {
            init_args_generation,
            init_args,
            #[cfg(feature = "beam")]
            cleanup_spare: None,
            #[cfg(feature = "beam")]
            materialization_spare: crate::task::ResidentMaterializationSeat::default(),
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn materialization_spare(
        &mut self,
    ) -> &mut crate::task::ResidentMaterializationSeat {
        &mut self.materialization_spare
    }

    #[cfg(feature = "beam")]
    pub(crate) fn cleanup_spare(
        &mut self,
    ) -> &mut Option<crate::process_kernel::PreparedResidentTerminalCleanupOwner> {
        &mut self.cleanup_spare
    }

    #[cfg(feature = "beam")]
    pub(crate) fn refill_cleanup_spare(&mut self) {
        if self.cleanup_spare.is_none() {
            // Keep the VM account, but charge scheduler workspace to Other
            // while slot entry has the process category installed.
            self.cleanup_spare = dreamvm_alloc::with_current_category(
                dreamvm_alloc::AllocationCategory::Other,
                || crate::process_kernel::PreparedResidentTerminalCleanupOwner::try_new().ok(),
            );
        }
    }

    fn refresh_init_args(&mut self, env: &Environment) {
        let generation = env
            .init_args_generation
            .load(std::sync::atomic::Ordering::Acquire);
        if self.init_args_generation != generation {
            self.init_args = Arc::clone(
                &*env
                    .init_args
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            );
            self.init_args_generation = generation;
        }
    }

    #[cfg(feature = "beam")]
    fn dispatch_parts(
        &mut self,
    ) -> (
        &Arc<dreamvm_interp::InitArgs>,
        &mut Option<crate::process_kernel::PreparedResidentTerminalCleanupOwner>,
    ) {
        (&self.init_args, &mut self.cleanup_spare)
    }
}

/// Top-level coordinator that drives one fixed-home resident store.
///
/// `ProcessKernel` owns common process state and native host ingress.
/// `Environment` owns VM-wide services, while `SchedulerIo` and the remaining
/// fields drive BEAM execution and per-scheduler I/O.
pub struct Scheduler {
    /// Common process ownership, native host ingress, and VM-local capability
    /// identity shared with the native-only runtime.
    kernel: ProcessKernel,
    /// VM environment: atoms, BIF tables, ETS registry, module registry,
    /// code server, code path, persistent terms, and VM-wide registries.
    ///
    /// Sibling schedulers share this state. Mutable process state remains in
    /// each scheduler's process kernel.
    env: Arc<Environment>,
    /// This actual scheduler's topology-minted safe-boundary authority.
    trace_lifecycle_owner: Option<dreamvm_resources::trace_lifecycle::TraceLifecycleOwnerGrant>,
    /// Per-VM Rustler finalizer queue and this scheduler's lifecycle
    /// acknowledgement.
    native_resource_domain: Arc<dreamvm_resources::NativeResourceDomain>,
    _native_resource_scheduler: dreamvm_resources::NativeResourceSchedulerLease,
    /// Per-scheduler context snapshots and preadmitted effect cleanup.
    ///
    /// The authoritative state remains in `Environment`; cached snapshots
    /// avoid read locks when they have not changed since this scheduler last
    /// built a `ProcessBifCtx`.
    /// It also retains a reusable empty terminal-cleanup owner when admitted.
    slot_context_cache: SlotContextCache,
    /// Task-less process used when a runtime-owned operation needs a local pid.
    ///
    /// It is not registered and has no application-controller role. OTP's
    /// interpreted application controller owns application state.
    runtime_helper_pid: dreamvm_term::Pid,
    /// The boot driver pid used as the parent identity of OTP kernel processes.
    ///
    /// The process has normally exited by runtime shutdown, but
    /// `application_controller` still recognizes its identity in the special
    /// `{'EXIT', Parent, shutdown}` message that invokes the controller's
    /// sequential terminate callback.
    boot_parent_pid: Option<dreamvm_term::Pid>,
    /// Original controller selected for teardown. Name removal and semantic
    /// death precede final resident cleanup, which can await another home.
    shutdown_controller_pid: Option<dreamvm_term::Pid>,
    /// Per-scheduler BEAM I/O state: ports, distribution ingress, wake signals,
    /// pending wire replies, and halt state.
    io: SchedulerIo,
    /// Cooperative, VM-wide crashdump capture lane.
    crashdump: crashdump::CrashDumpControl,
    /// Submission handle and scheduler-owned state for explicit `code:*`
    /// operations that may perform filesystem work.
    code_service: dreamvm_interp::CodeServiceHandle,
    code_operations: crate::code_service::CodeOperationState,
    /// Root-free coordinator terminals waiting for settlement or recovery
    /// process admission.
    on_load_terminal_effects: VecDeque<crate::task::OnLoadCoordinatorTerminalEffect>,
    /// Existing scheduler wake signals fanned out after a shared `+P` seat is
    /// released. The process-capacity epoch decides whether a poke is relevant.
    process_capacity_notifies: Arc<[Arc<tokio::sync::Notify>]>,
    /// Last shared capacity epoch whose release was fanned out to every
    /// scheduler notifier. All siblings share this scalar so one RAII release
    /// observer produces one wake fanout even when terminal cleanup unwinds.
    process_capacity_notified_epoch: Arc<std::sync::atomic::AtomicU64>,
    /// Per-scheduler identity and the source of
    /// `erlang:system_info(scheduler_id)`.
    id: SchedulerId,

    /// Monotonic logical-slot clock used to bound ordinary ingress latency.
    ///
    /// Advanced once per scheduler slot. The run loop uses the low bits to
    /// force periodic module, distribution, host-operation, and substrate-query
    /// drains even when local reductions stay continuously runnable. This is a
    /// scheduler-local cadence counter, not resident movement authority.
    logical_slot_clock: u64,

    /// Whether this scheduler thread currently counts as *active* for
    /// `system_profile(_, [scheduler])` -- i.e. it has emitted an unmatched
    /// `active` edge and not yet its paired `inactive`.
    ///
    /// OTP fires `profile_scheduler(no, active|inactive)` when a scheduler thread
    /// resumes from / goes to the idle wait (`sched_active` / `sched_waiting`,
    /// `erl_process.c:2946`/`2941`), rather than per process slot. DREAM tracks that same
    /// thread-level edge here: the flag flips false->true the first time
    /// [`Self::run_one`] dispatches a process after being idle (the busy edge,
    /// emitting `active`) and true->false when `run_one` finds the run queue
    /// drained and is about to park (the idle edge, emitting `inactive`). A
    /// scheduler that runs many back-to-back slots stays `active` and emits
    /// nothing between the wake and the next park -- matching OTP.
    ///
    /// Paired with the VM-global [`Environment::active_scheduler_count`]: the busy
    /// edge increments it (and reports the new value), the idle edge decrements
    /// it. Gating the decrement on this flag alone (not on the profiler being
    /// attached) keeps the counter consistent across an enable/disable cycle. A
    /// plain `bool` (mutated only on this scheduler's own thread).
    sched_profile_active: bool,
    /// Fixed, source-free profile FIFO. One process slot emits at most its
    /// runnable-in, scheduler-busy, and runnable-out edges; the next slot
    /// drains these before producing more, so eight inline seats suffice.
    pending_profile_events: PendingSelectedSystemProfiles,

    /// Debug-only count of wedge-sentinel detections on this scheduler (a
    /// process found `Runnable` but absent from the run queue at the slot
    /// boundary). A correct slot leaves it unchanged; the wakeup-loss-wedge
    /// regression test asserts it stays 0 across an inbound-dist wake. Per
    /// scheduler (not a process-global) so parallel test binaries that
    /// deliberately inject a wedge do not cross-contaminate the count. The field
    /// + the sentinel are both debug-only.
    #[cfg(debug_assertions)]
    wedge_detections: u64,

    /// Scheduler-local ordinary running-process GC root composition.
    ///
    /// The field and every recording statement are compile-time absent unless
    /// the nondefault `test-observability` feature is enabled. Hibernate and
    /// taskless collection paths do not contribute.
    #[cfg(feature = "test-observability")]
    gc_root_observation: crate::gc_root_observation::RunningProcessGcRootCounters,

    /// Scheduler-local work and queue counters.
    ///
    /// The field and every recording statement are compile-time absent unless
    /// the nondefault `test-observability` feature is enabled.
    #[cfg(feature = "test-observability")]
    work_observation: crate::work_observation::SchedulerWorkCounters,

    /// Scheduler-local physical authority-boundary counters.
    #[cfg(feature = "test-observability")]
    authority_observation: crate::authority_observation::SchedulerAuthorityCounters,

    /// Per-scheduler async-BIF attribution slot.
    ///
    /// Holds this scheduler's slot-attribution state. The scheduler installs it
    /// with the current pid via `async_bif::set_current_slot` at the top of
    /// every dispatch step; socket/TLS BIFs read the pid via
    /// `async_bif::owning_pid_attribution()` to attribute a newly-created (or
    /// transferred) socket to its owner.
    ///
    /// This is per scheduler because the currently running process is a
    /// scheduler-local fact. Sharing one cell would let sibling slot threads
    /// overwrite each other's attribution. Contrast the node-global registries
    /// (`socket_delivery_registry`, `native_message_inbox`): those route by a
    /// node-global id/pid and are correctly shared via `Environment`.
    async_bif_vm_state: Arc<dreamvm_resources::async_bif::AsyncBifVmState>,

    /// Fibers deposited for a synthetic bootstrap that has not run yet.
    ///
    /// The future itself lives in `dreamvm_fiber`'s scheduler-thread-local
    /// registry. Keeping the token beside its pid gives every pre-bootstrap
    /// exit path an explicit owner that can remove and drop that future on the
    /// scheduler thread. Once `dreamvm_fiber:boot_trap/1` hands the future to
    /// `Process::pending_trap`, the run loop removes this entry.
    pending_fiber_bootstraps: HashMap<(u32, u32), i64>,

    /// Per-scheduler native-drive ledger: timing and attribution for the
    /// [`Self::drive_rust_hosts`] pass, keyed by native driver type.
    ///
    /// Untouched on schedulers without native hosts or the file-device service.
    /// It is scheduler-local because attribution records which driver type ran
    /// in this slot. Read via [`Self::drive_ledger`] and exposed through
    /// `dreamvm:native_info`.
    drive_ledger: crate::drive_ledger::DriveLedger,

    /// Shared active-runtime ownership for the VM identity domain.
    ///
    /// Declared last so the last scheduler drops its process, I/O,
    /// environment, and native-resource state before retained identity
    /// projections freeze at Terminal.
    _identity_runtime_owner: dreamvm_term::VmIdentityRuntimeOwner,
}

impl Drop for Scheduler {
    fn drop(&mut self) {
        let _accounting = self
            .env
            .vm_registries
            .memory_accounting
            .context(dreamvm_alloc::AllocationCategory::Other)
            .enter();
        fn retain_first_panic(
            result: std::thread::Result<()>,
            first: &mut Option<Box<dyn std::any::Any + Send>>,
        ) {
            crate::process_kernel::retain_first_panic(result, first);
        }

        let already_panicking = std::thread::panicking();
        let mut first_panic = None;
        let _capacity_release_wake_guard = self.process_capacity_release_wake_guard();
        // Queued effects are already root-free. Move them into the shutdown
        // journal before consuming the embedded kernel authority so no later
        // cleanup unwind can make their typed destinations unreachable.
        let mut effects = std::mem::take(&mut self.on_load_terminal_effects);
        // The out gate can retain an already extracted original close. Consume
        // it before the embedded sweep so halt cannot replace its monitor,
        // link, notification, or startup-ticket publication tail.
        effects.reserve(self.pending_profile_events.len);
        while let Some(event) = self.pending_profile_events.take_shutdown_front() {
            match event {
                PendingSelectedSystemEvent::Profile(event) => {
                    self.env
                        .vm_registries
                        .cancel_selected_system_profile_delivery(event.sequence);
                }
                PendingSelectedSystemEvent::CompletedSlot(slot) => {
                    // Shutdown closes the actual resident through its existing
                    // sweep. The rootless first incident retires independently
                    // of arbitrary value/terminal destructor unwinding below.
                    drop(slot.cleanup_incident);
                    if let Some(effect) = slot.on_load_effect {
                        effects.push_back(effect);
                    }
                    if let Some(prepared) = slot.driven.prepared_terminal {
                        retain_first_panic(
                            self.finish_system_slot_close_for_shutdown(prepared),
                            &mut first_panic,
                        );
                    }
                    retain_first_panic(
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            drop(slot.driven.value);
                        })),
                        &mut first_panic,
                    );
                }
                PendingSelectedSystemEvent::Schedule(event) => {
                    retain_first_panic(event.retire(), &mut first_panic)
                }
                PendingSelectedSystemEvent::GarbageCollection(event) => {
                    retain_first_panic(event.retire(), &mut first_panic)
                }
                event => retain_first_panic(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        drop(event);
                    })),
                    &mut first_panic,
                ),
            }
        }

        // Fixations live in the shared registry and may outlive this scheduler.
        // End each arena borrow before table-source retirement or capacity wait.
        self.kernel
            .settle_resident_recovery()
            .expect("local fixation teardown restores resident recovery");
        for seat in 0..self.kernel.shutdown_resident_seat_count() {
            if let Some(pid) = self
                .kernel
                .shutdown_resident_pid_at_seat(seat)
                .expect("local fixation teardown observes an exact resident seat")
            {
                retain_first_panic(
                    self.kernel
                        .cancel_running_classic_birth_before_close(&pid, &mut self.io.port_table),
                    &mut first_panic,
                );
                if matches!(
                    self.env.halt_cell.get(),
                    Some((_, crate::environment::HaltKind::Immediate))
                ) {
                    if let Some(incident) = self
                        .env
                        .resident_ets_registry
                        .shutdown_owner_without_heir(&pid, drop)
                    {
                        retain_first_panic(Err(incident), &mut first_panic);
                    }
                } else {
                    retain_first_panic(
                        crate::process_kernel::release_selected_ets_fixations_for_teardown(
                            &self.env.resident_ets_registry,
                            &pid,
                        ),
                        &mut first_panic,
                    );
                    retain_first_panic(
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            self.cleanup_owned_ets_tables(&pid);
                        })),
                        &mut first_panic,
                    );
                }
            }
        }

        // Live halt selection cannot borrow a Closing directory row. Finish its
        // already admitted terminal claim before consuming the kernel authority.
        let closing_extent = self.kernel.shutdown_resident_seat_count();
        effects.reserve(closing_extent);
        for seat in 0..closing_extent {
            let Some(pid) = self
                .kernel
                .shutdown_resident_pid_at_seat(seat)
                .expect("shutdown seats preserve exact installed ownership")
            else {
                continue;
            };
            let Some((prepared, displaced, on_load)) = self
                .kernel
                .residents
                .take_shutdown_prepared_terminal(&pid)
                .expect("shutdown withdraws only an exact installed closing claim")
            else {
                continue;
            };
            if let Some(effect) = on_load {
                effects.push_back(effect);
            }
            retain_first_panic(
                self.finish_system_slot_close_for_shutdown(prepared),
                &mut first_panic,
            );
            retain_first_panic(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(displaced))),
                &mut first_panic,
            );
        }

        self.retire_arrival_notices_for_shutdown();

        {
            let mut shutdown = self.kernel.consume_embedded_shutdown_authority();

            {
                let retired = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    shutdown.retire_selected_ingress();
                }));
                retain_first_panic(retired, &mut first_panic);
                let pending_senders = std::mem::take(
                    &mut *self
                        .io
                        .native_apply_pending
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner),
                );
                for sender in pending_senders.into_values() {
                    let retired = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        drop(sender);
                    }));
                    retain_first_panic(retired, &mut first_panic);
                }
                if let Some(pending) = self.io.pending_selected_apply_mfa.take() {
                    let retired = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        drop(pending);
                    }));
                    retain_first_panic(retired, &mut first_panic);
                }
                if let Some(pending) = self.io.pending_selected_native_apply_fun.take() {
                    let retired = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        drop(pending);
                    }));
                    retain_first_panic(retired, &mut first_panic);
                }
                self.io.pending_selected_native_apply_result_head = None;
                self.io.pending_selected_native_apply_result_tail = None;
                for route in std::mem::take(&mut self.io.apply_result_routes).into_values() {
                    let retired = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        drop(route);
                    }));
                    retain_first_panic(retired, &mut first_panic);
                }
                let module_load_intents = std::mem::take(&mut self.io.module_load_intents);
                self.io.spawn_module_load_intents.clear();
                for (intent_id, intent) in module_load_intents {
                    let discarded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        self.env
                            .autoload
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .discard_intent(intent_id);
                    }));
                    retain_first_panic(discarded, &mut first_panic);
                    let retired = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        drop(intent);
                    }));
                    retain_first_panic(retired, &mut first_panic);
                }
            }
            let recovery = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                shutdown
                    .settle_resident_recovery()
                    .expect("scheduler shutdown restores resident recovery")
            }));
            retain_first_panic(recovery, &mut first_panic);

            let pids = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                shutdown.resident_pids()
            })) {
                Ok(pids) => pids,
                Err(payload) => {
                    retain_first_panic(Err(payload), &mut first_panic);
                    Vec::new()
                }
            };
            // All destination journaling capacity exists before the first
            // resident is detached or terminal cleanup begins.
            let reserved = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                effects.reserve(pids.len());
            }));
            retain_first_panic(reserved, &mut first_panic);

            for pid in pids {
                let terminal = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if let Some(effect) = shutdown.take_on_load_terminal_effect(&pid) {
                        effects.push_back(effect);
                    }
                    shutdown.halt_resident(&pid);
                }));
                retain_first_panic(terminal, &mut first_panic);
            }

            {
                let retired = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    shutdown.retire_selected_ingress();
                }));
                retain_first_panic(retired, &mut first_panic);
            }

            let empty = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                assert!(
                    shutdown.is_empty(),
                    "embedded scheduler shutdown leaves an empty resident graph"
                );
            }));
            retain_first_panic(empty, &mut first_panic);
        }

        // Scheduler-local teardown does not seal a surviving sibling's shared
        // code or term admission. The exact last owner closes only after its
        // own execution graph has reached terminal. A close panic cannot
        // prevent typed route settlement below.
        if self.env.release_scheduler_owner() {
            let close = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.env.begin_vm_shutdown();
            }));
            retain_first_panic(close, &mut first_panic);
            retain_first_panic(
                self.env.persistent_term_table.finish_runtime_releases(),
                &mut first_panic,
            );
        }

        for mut effect in effects {
            effect.phase = dreamvm_interp::OnLoadCoordinatorPhase::FailedTerminal;
            effect.retry_after_capacity_epoch = None;
            let settled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.settle_on_load_terminal_effect(effect);
            }));
            retain_first_panic(settled, &mut first_panic);
        }

        assert!(self.on_load_terminal_effects.is_empty());
        if !already_panicking && let Some(payload) = first_panic {
            std::panic::resume_unwind(payload);
        }
    }
}

// SAFETY: `Scheduler` is the narrow ownership boundary certified for thread
// relocation. Its ProcessKernel/ResidentStore owns each Process heap beside
// the boxed BEAM Task whose interpreter registers may contain raw Terms into
// that heap. The scheduler also owns the I/O and attachment registries joined
// to those residents. Starting a scheduler thread moves this complete graph
// once; the final thread claims the Store home before any resident is driven
// or destroyed. Stopping joins that thread before the complete Scheduler may
// move back. No API clones a scheduler or exposes concurrent access to its raw
// terms.
//
// This impl deliberately does not certify `Sync`: the graph always has one
// mutable owner. New Scheduler fields must be either part of this exclusive
// graph or independently `Send`; cross-thread shared fields must store detached
// terms. `scheduler_ownership_graph_survives_exclusive_thread_move` is the
// regression test for the move-out/use/move-back lifecycle.
#[allow(unsafe_code)]
unsafe impl Send for Scheduler {}

#[allow(dead_code)]
fn assert_scheduler_is_send() {
    fn assert_send<T: Send>() {}
    assert_send::<Scheduler>();
}

/// Checked VM policies installed before a BEAM scheduler can publish work.
///
/// This value exists only while the scheduler is assembled. The selected
/// policies are owned by their process-layer stores after construction, so the
/// scheduler retains no duplicate configuration or runtime selector.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SchedulerRuntimeLimits {
    process_limit: dreamvm_process::ProcessLimit,
    pending_work_limits: dreamvm_process::PendingWorkLimits,
    distributed_spawn_cleanup_limit: dreamvm_process::DistributedSpawnCleanupLimit,
}

impl SchedulerRuntimeLimits {
    /// Join the checked construction-time policies for one VM.
    #[must_use]
    pub const fn new(
        process_limit: dreamvm_process::ProcessLimit,
        pending_work_limits: dreamvm_process::PendingWorkLimits,
        distributed_spawn_cleanup_limit: dreamvm_process::DistributedSpawnCleanupLimit,
    ) -> Self {
        Self {
            process_limit,
            pending_work_limits,
            distributed_spawn_cleanup_limit,
        }
    }
}

/// Which subsystem owns one resident's execution.
///
/// The wedge renderer needs this because "the resident has no BEAM task"
/// pid" means opposite things per owner: for a BEAM process it is a real
/// anomaly worth reporting, and for a Rust host or a native fiber it is the
/// normal shape.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ExecutionOwner {
    /// An interpreter task, present or (anomalously) absent.
    Beam,
    /// An opaque `DriveRustProcess` attachment.
    NativeHost,
    /// A `dreamvm_fiber` coroutine held in the kernel's fiber registry.
    Fiber,
}

/// Owned per-process facts for one wedge-report line.
///
/// Captured through a scoped resident operation and rendered after that scope
/// is released, so the diagnostic never exposes resident authority.
struct ProcessSnapshotRow {
    listed_pid: dreamvm_term::Pid,
    resident_pid: Option<dreamvm_term::Pid>,
    name: Option<String>,
    status: &'static str,
    mailbox_len: usize,
    messages: Vec<String>,
    initial_call: Option<(String, String, u32)>,
    pending_signals: usize,
    staged_messages: usize,
}

fn wedge_status_name(status: &str) -> &'static str {
    match status {
        "created" => "Created",
        "runnable" => "Runnable",
        "running" => "Running",
        "waiting" => "Waiting",
        "trap_waiting" => "TrapWaiting",
        "hibernated" => "Hibernated",
        "suspended" => "Suspended",
        "exiting" => "Exiting",
        "exited" => "Exited",
        _ => "<unknown>",
    }
}

impl Scheduler {
    /// Clone the primary scheduler's existing idle wake for its host runtime.
    #[doc(hidden)]
    pub fn host_runtime_wake_notify(&self) -> Arc<tokio::sync::Notify> {
        self.kernel.external_ingress_notify_handle()
    }

    /// Record the blocking-pool ceiling selected by this VM's runtime
    /// composition root.
    ///
    /// A host-lent runtime supplies `None`; DREAM-owned runtimes supply the exact
    /// configured cap. The accounting handle itself remains stable so an
    /// already-installed native offload seam cannot retain stale state.
    #[doc(hidden)]
    pub fn configure_blocking_pool_size(&self, pool_size: Option<usize>) {
        self.env
            .vm_registries
            .blocking_pool
            .configure_pool_size(pool_size);
    }

    /// Create a new scheduler with an empty resident Store.
    ///
    /// `atom_table` is wrapped in `Arc` and shared with `ProcessState`
    /// so atom indices interned by either party are from the same table and
    /// compare correctly. This closes the atom-index disjoint-table bug that
    /// would arise if the two subsystems had separate tables.
    ///
    /// The scheduler owns one VM identity domain. Distribution activation
    /// installs the node's wire alias separately; it does not replace the
    /// scheduler's resident identity authority.
    ///
    /// # Errors
    ///
    /// Returns host clock qualification failure before publishing the scheduler.
    pub fn new(
        atom_table: AtomTable,
        bif_table: BifTable,
    ) -> Result<Self, dreamvm_timer::ClockError> {
        Self::build(
            Arc::new(atom_table),
            bif_table,
            None,
            None,
            None,
            SchedulerRuntimeLimits::default(),
        )
    }

    /// Construct a scheduler using a backend already owned by its VM facade.
    ///
    /// # Errors
    ///
    /// Returns host clock qualification failure before publishing the scheduler.
    #[doc(hidden)]
    pub fn with_logging_backend(
        atom_table: AtomTable,
        bif_table: BifTable,
        logging_backend: Arc<dreamvm_logging::Backend>,
    ) -> Result<Self, dreamvm_timer::ClockError> {
        Self::build(
            Arc::new(atom_table),
            bif_table,
            Some(logging_backend),
            None,
            None,
            SchedulerRuntimeLimits::default(),
        )
    }

    /// Construct a scheduler with VM-owned logging and environment state.
    ///
    /// # Errors
    ///
    /// Returns host clock qualification failure before publishing the scheduler.
    #[doc(hidden)]
    pub fn with_logging_backend_and_environment(
        atom_table: AtomTable,
        bif_table: BifTable,
        logging_backend: Arc<dreamvm_logging::Backend>,
        environment: Arc<dreamvm_resources::env_store::EnvStore>,
    ) -> Result<Self, dreamvm_timer::ClockError> {
        Self::build(
            Arc::new(atom_table),
            bif_table,
            Some(logging_backend),
            Some(environment),
            None,
            SchedulerRuntimeLimits::default(),
        )
    }

    /// Construct a scheduler with an explicitly curated VM environment.
    ///
    /// Tests and embedding layers use this to provide an empty or curated
    /// environment. The ordinary constructors snapshot the host environment.
    ///
    /// # Errors
    ///
    /// Returns host clock qualification failure before publishing the scheduler.
    #[doc(hidden)]
    pub fn with_environment(
        atom_table: AtomTable,
        bif_table: BifTable,
        environment: Arc<dreamvm_resources::env_store::EnvStore>,
    ) -> Result<Self, dreamvm_timer::ClockError> {
        Self::build(
            Arc::new(atom_table),
            bif_table,
            None,
            Some(environment),
            None,
            SchedulerRuntimeLimits::default(),
        )
    }

    /// Construct a scheduler with curated environment and the sole opaque
    /// native-code service owner.
    ///
    /// # Errors
    ///
    /// Returns host clock qualification failure before publishing the scheduler.
    #[doc(hidden)]
    pub fn with_environment_and_native_code_service(
        atom_table: AtomTable,
        bif_table: BifTable,
        environment: Arc<dreamvm_resources::env_store::EnvStore>,
        native_code_service: impl Into<crate::SelectedNativeServiceConstruction>,
    ) -> Result<Self, dreamvm_timer::ClockError> {
        Self::build(
            Arc::new(atom_table),
            bif_table,
            None,
            Some(environment),
            Some(native_code_service.into()),
            SchedulerRuntimeLimits::default(),
        )
    }

    /// Construct a scheduler around an atom table already owned by a low-level
    /// VM facade.
    ///
    /// # Errors
    ///
    /// Returns host clock qualification failure before publishing the scheduler.
    #[doc(hidden)]
    pub fn with_shared_atom_table_and_logging_backend(
        atom_table: Arc<AtomTable>,
        bif_table: BifTable,
        logging_backend: Arc<dreamvm_logging::Backend>,
    ) -> Result<Self, dreamvm_timer::ClockError> {
        Self::build(
            atom_table,
            bif_table,
            Some(logging_backend),
            None,
            None,
            SchedulerRuntimeLimits::default(),
        )
    }

    /// Construct a scheduler with shared atom and logging state plus an
    /// optional opaque native-code service owner.
    ///
    /// # Errors
    ///
    /// Returns host clock qualification failure before publishing the scheduler.
    #[doc(hidden)]
    pub fn with_shared_atom_table_logging_and_native_code_service(
        atom_table: Arc<AtomTable>,
        bif_table: BifTable,
        logging_backend: Arc<dreamvm_logging::Backend>,
        native_code_service: Option<crate::SelectedNativeServiceConstruction>,
        runtime_limits: SchedulerRuntimeLimits,
    ) -> Result<Self, dreamvm_timer::ClockError> {
        Self::build(
            atom_table,
            bif_table,
            Some(logging_backend),
            None,
            native_code_service,
            runtime_limits,
        )
    }

    /// Construct a scheduler with shared atom, logging, and environment state.
    ///
    /// # Errors
    ///
    /// Returns host clock qualification failure before publishing the scheduler.
    #[doc(hidden)]
    pub fn with_shared_atom_table_logging_and_environment(
        atom_table: Arc<AtomTable>,
        bif_table: BifTable,
        logging_backend: Arc<dreamvm_logging::Backend>,
        environment: Arc<dreamvm_resources::env_store::EnvStore>,
    ) -> Result<Self, dreamvm_timer::ClockError> {
        Self::build(
            atom_table,
            bif_table,
            Some(logging_backend),
            Some(environment),
            None,
            SchedulerRuntimeLimits::default(),
        )
    }

    /// Construct a scheduler with shared atom, logging, environment, and an
    /// optional opaque native-code service owner.
    ///
    /// # Errors
    ///
    /// Returns host clock qualification failure before publishing the scheduler.
    #[doc(hidden)]
    pub fn with_shared_atom_table_logging_environment_and_native_code_service(
        atom_table: Arc<AtomTable>,
        bif_table: BifTable,
        logging_backend: Arc<dreamvm_logging::Backend>,
        environment: Arc<dreamvm_resources::env_store::EnvStore>,
        native_code_service: Option<crate::SelectedNativeServiceConstruction>,
        runtime_limits: SchedulerRuntimeLimits,
    ) -> Result<Self, dreamvm_timer::ClockError> {
        Self::build(
            atom_table,
            bif_table,
            Some(logging_backend),
            Some(environment),
            native_code_service,
            runtime_limits,
        )
    }

    /// Construct a scheduler from shared inputs and their original account.
    ///
    /// Imported backing retains its allocation origin. This constructor does
    /// not install an allocator observer or certify memory coverage.
    ///
    /// # Errors
    ///
    /// Returns host clock qualification failure before publishing the scheduler.
    #[doc(hidden)]
    pub fn with_shared_state_and_accounting(
        atom_table: Arc<AtomTable>,
        bif_table: BifTable,
        logging_backend: Arc<dreamvm_logging::Backend>,
        environment: Option<Arc<dreamvm_resources::env_store::EnvStore>>,
        native_code_service: Option<crate::SelectedNativeServiceConstruction>,
        runtime_limits: SchedulerRuntimeLimits,
        accounting: dreamvm_alloc::VmAccounting,
    ) -> Result<Self, dreamvm_timer::ClockError> {
        let _scope = accounting
            .context(dreamvm_alloc::AllocationCategory::Other)
            .enter();
        let clock = Arc::new(dreamvm_timer::VmClock::new(
            dreamvm_timer::TimeWarpMode::Multi,
        )?);
        Ok(Self::build_with_clock(
            atom_table,
            bif_table,
            Some(logging_backend),
            environment,
            native_code_service,
            runtime_limits,
            (clock, accounting),
        ))
    }

    fn build(
        atom_table: Arc<AtomTable>,
        bif_table: BifTable,
        logging_backend: Option<Arc<dreamvm_logging::Backend>>,
        environment: Option<Arc<dreamvm_resources::env_store::EnvStore>>,
        native_code_service: Option<crate::SelectedNativeServiceConstruction>,
        runtime_limits: SchedulerRuntimeLimits,
    ) -> Result<Self, dreamvm_timer::ClockError> {
        let accounting = dreamvm_alloc::VmAccounting::new();
        let _accounting_scope = accounting
            .context(dreamvm_alloc::AllocationCategory::Other)
            .enter();
        let clock = Arc::new(dreamvm_timer::VmClock::new(
            dreamvm_timer::TimeWarpMode::Multi,
        )?);
        Ok(Self::build_with_clock(
            atom_table,
            bif_table,
            logging_backend,
            environment,
            native_code_service,
            runtime_limits,
            (clock, accounting),
        ))
    }

    /// Construct a scheduler with an already qualified boot-policy clock.
    #[doc(hidden)]
    pub fn with_environment_clock_and_native_code_service(
        atom_table: AtomTable,
        bif_table: BifTable,
        environment: Arc<dreamvm_resources::env_store::EnvStore>,
        native_code_service: Option<crate::SelectedNativeServiceConstruction>,
        clock: Arc<dreamvm_timer::VmClock>,
    ) -> Self {
        Self::with_environment_clock_native_code_service_and_accounting(
            atom_table,
            bif_table,
            environment,
            native_code_service,
            clock,
            dreamvm_alloc::VmAccounting::new(),
        )
    }

    /// Construct with the original boot accounting owner and qualified clock.
    /// Supplied atom storage keeps its original allocation attribution.
    #[doc(hidden)]
    pub fn with_environment_clock_native_code_service_and_accounting(
        atom_table: AtomTable,
        bif_table: BifTable,
        environment: Arc<dreamvm_resources::env_store::EnvStore>,
        native_code_service: Option<crate::SelectedNativeServiceConstruction>,
        clock: Arc<dreamvm_timer::VmClock>,
        accounting: dreamvm_alloc::VmAccounting,
    ) -> Self {
        let _accounting_scope = accounting
            .context(dreamvm_alloc::AllocationCategory::Other)
            .enter();
        Self::build_with_clock(
            dreamvm_alloc::with_current_category(dreamvm_alloc::AllocationCategory::Atom, || {
                Arc::new(atom_table)
            }),
            bif_table,
            None,
            Some(environment),
            native_code_service,
            SchedulerRuntimeLimits::default(),
            (clock, accounting),
        )
    }

    fn build_with_clock(
        atom_table: Arc<AtomTable>,
        mut bif_table: BifTable,
        logging_backend: Option<Arc<dreamvm_logging::Backend>>,
        environment: Option<Arc<dreamvm_resources::env_store::EnvStore>>,
        native_code_service: Option<crate::SelectedNativeServiceConstruction>,
        runtime_limits: SchedulerRuntimeLimits,
        clock_and_accounting: (Arc<dreamvm_timer::VmClock>, dreamvm_alloc::VmAccounting),
    ) -> Self {
        let (clock, accounting) = clock_and_accounting;
        let _accounting_scope = accounting
            .context(dreamvm_alloc::AllocationCategory::Other)
            .enter();
        // Host filesystem probes belong to VM setup, before any BEAM process
        // can occupy this scheduler. `system_info/1` reads the cached snapshot.
        dreamvm_interp::warm_host_system_info();

        let SchedulerRuntimeLimits {
            process_limit,
            pending_work_limits,
            distributed_spawn_cleanup_limit,
        } = runtime_limits;
        let spawn_defaults = Arc::new(dreamvm_process::SpawnDefaultsStore::new());
        let pending_work_defaults = Arc::new(
            dreamvm_process::PendingWorkDefaultsStore::with_limits(pending_work_limits),
        );
        // Register the bootstrap BIF before the table is frozen into the
        // dispatch structures below. The synthetic `dreamvm_fiber:boot/1`
        // module is installed after construction, once the atom table and
        // module registry exist.
        crate::fiber::register_fiber_bif(&mut bif_table);

        let identity_domain = dreamvm_term::VmIdentityDomain::new();

        let identity_runtime_owner =
            dreamvm_term::VmIdentityRuntimeOwner::new(identity_domain.clone());

        let (term_domain_owner, term_domain_lease) = identity_runtime_owner
            .claim_term_domain_owner()
            .expect("a fresh VM runtime-owner group claims its term domain once");

        let mut state = dreamvm_process::ProcessState::new_with_runtime_limits_in_term_domain(
            Arc::clone(&atom_table),
            Arc::clone(&spawn_defaults),
            pending_work_defaults,
            process_limit,
            identity_domain,
            term_domain_lease,
        );

        state.set_dist_spawn_cleanup_limit(distributed_spawn_cleanup_limit);
        let environment = environment
            .unwrap_or_else(|| Arc::new(dreamvm_resources::env_store::EnvStore::from_host()));
        let vm_registries = Arc::new(
            VmRegistries::with_spawn_defaults_environment_identity_clock_and_accounting(
                spawn_defaults,
                environment,
                state.identity_domain().clone(),
                clock,
                state.clock_monitor_registry(),
                accounting,
            ),
        );
        let module_registry = crate::module_registry::ModuleRegistry::new(
            state.identity_domain().clone(),
            Arc::clone(&vm_registries),
            Arc::new(dreamvm_interp::CodeLoadEpoch::new()),
        );
        let export_lookup = module_registry.export_lookup();
        // Hook the registry up so `erlang:function_exported/3` answers
        // through this Scheduler's view rather than a process-wide static
        // (the prior shape leaked exports across Scheduler instances).
        state.set_export_lookup(Arc::clone(&export_lookup));
        // OTP ordinary `receive` tracing fires when a message becomes visible
        // in the receiver's mailbox. The resident owner owns that visibility
        // point; trace term construction and routing remain in bif-erlang.

        // Spawn a task-less local pid for runtime-owned ETS operations.
        let mut kernel = ProcessKernel::from_state(Arc::clone(&atom_table), state, 0);
        kernel.set_vm_registries(Arc::clone(&vm_registries));
        let runtime_helper_pid = kernel.admit_runtime_helper();

        // Lower the DREAM-shipped support modules before VM construction, but
        // do not activate or publish them until the primary Scheduler and its
        // exact term lease have been joined below:
        //
        // - `dreamvm_boot_driver.beam`: the boot-script driver
        //   (`BootExecutor::run` spawns this on a stable long-lived process
        //   with `trap_exit = true`, mirroring OTP `init.erl::do_boot/2`).
        // - `dreamvm_dist_ac.beam`: distributed-application controller skeleton
        //   (the DREAM-equivalent of OTP `dist_ac.erl`). Pre-loaded so a boot
        //   script can start it as a `kernelProcess(dist_ac, dreamvm_dist_ac,
        //   start_link, [])` directive without needing it on the code path.
        //
        // These modules ship embedded so the loads are offline and
        // path-independent:
        // every Scheduler has them available regardless of which code path the
        // operator configured. A failure here is an unrecoverable wiring fault
        // (the workspace shipped a broken .beam fixture); fail-fast at
        // construction so the daemon / tests crash loud rather than silently
        // degrading at the first application:start.
        let support_modules = vm_registries
            .memory_accounting
            .context(dreamvm_alloc::AllocationCategory::Code)
            .with_scope(|| controllers::fixtures::preload_dream_fixtures(&bif_table));

        // `ac_tab` is not pre-created by `Scheduler::new`. The real OTP
        // `application_controller.beam`
        // `init/2` calls `ets:new(ac_tab, [set, public, named_table, ...])`
        // (kernel/application_controller.erl:544) which would badarg on a
        // pre-existing table. Scheduler-side host/test helpers can still create
        // a compatible table on demand; daemon environment seeding runs after
        // the OTP controller starts.
        kernel
            .state_mut()
            .set_os_signal_inbox(Arc::clone(&vm_registries.os_signal_inbox));
        let io = SchedulerIo::new(
            Arc::clone(&vm_registries.io_accounting),
            Arc::clone(&vm_registries.environment),
            dreamvm_port::PortIdGenerator::new(),
            kernel.state().identity_domain().clone(),
            0,
        );
        kernel.install_scheduler_doorbell(Arc::clone(&io.doorbell));
        // Dirty workers submit read-only process queries through the scheduler
        // owner rather than touching resident storage off-slot. Notify after every
        // successful enqueue: the receiver may already be parked, and a worker
        // synchronously waiting for its reply must not depend on the idle
        // safety-net timeout. Dropping the scheduler receiver closes either
        // channel and turns shutdown into a loud NIF failure instead of a
        // stranded worker.
        // The identity runtime-owner group can claim exactly one term domain.
        // Claim before publishing Environment so there is never a shared
        // environment without its owner, and retain the atomically returned
        // first lease for this primary scheduler.

        let env = Arc::new(Environment::new(
            native_code_service,
            Arc::clone(&atom_table),
            bif_table,
            module_registry,
            vm_registries,
            logging_backend.unwrap_or_else(|| Arc::new(dreamvm_logging::Backend::default())),
            kernel.state().identity_domain().clone(),
            term_domain_owner,
        ));
        env.scheduler_doorbells
            .register(&io.doorbell, &io.sched_inbox_notify);
        env.tcp_registry.bind_classic_membership(
            kernel.state().identity_domain().clone(),
            io.port_table.selected_port_membership(),
        );
        env.udp_registry.bind_classic_membership(
            kernel.state().identity_domain().clone(),
            io.port_table.selected_port_membership(),
        );
        kernel
            .state()
            .pid_directory_handle()
            .bind_trace_lifecycle(&env.trace_lifecycle);
        let mut trace_owners = env
            .trace_lifecycle
            .try_set_owners(1)
            .expect("primary assembly admits its trace control owner");
        let trace_lifecycle_owner = trace_owners.pop();
        // OTP's trace_pattern takes effect through a code barrier, so already-
        // running code observes a new pattern at its next call. Install the
        // VM's code-generation bump as the post-publication barrier: the
        // trace-pattern BIFs invoke it so native regions compiled before the
        // mutation deopt at their next guarded external-call site instead of
        // skipping the interpreter's call-profile and call-trace hooks.
        kernel.state_mut().set_trace_code_barrier({
            let barrier = env
                .code_server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .trace_code_barrier_handle();
            Arc::new(move || barrier.bump())
        });
        let slot_context_cache = SlotContextCache::new(&env);
        // Port IDs are shared by every scheduler-local PortTable. Bind the
        // table-maintained live index before the first BEAM open can commit.

        env.vm_registries.bind_system_profile_port_liveness({
            let ports = io.port_table.id_generator();
            let domain = kernel.state().identity_domain().clone();
            Arc::new(move |port| {
                port.local_parts(&domain)
                    .is_some_and(|id| ports.selected_port_is_live(id))
            })
        });

        io.port_table.bind_selected_port_profile_timestamp(
            {
                let vm_registries = Arc::downgrade(&env.vm_registries);
                Arc::new(move || {
                    vm_registries.upgrade().and_then(|vm| {
                        dreamvm_bif_erlang::system_profile::selected_runnable_port_timestamp(&vm)
                    })
                })
            },
            {
                let vm_registries = Arc::downgrade(&env.vm_registries);
                Arc::new(move |sequence| {
                    if let Some(vm) = vm_registries.upgrade() {
                        vm.cancel_selected_system_profile_delivery(sequence);
                    }
                })
            },
        );

        io.port_table
            .id_generator()
            .bind_selected_port_close_observer({
                let vm_registries = Arc::downgrade(&env.vm_registries);
                let domain = kernel.state().identity_domain().clone();
                Arc::new(move |id| {
                    if let Some(vm_registries) = vm_registries.upgrade() {
                        let port = domain
                            .mint_port(id)
                            .expect("a retired port ID was minted in this VM");
                        dreamvm_bif_erlang::trace::retire_selected_system_profile_target_on(
                            &vm_registries,
                            &dreamvm_bif_erlang::vm_registries::SelectedSystemProfileTarget::Port(
                                port,
                            ),
                        );
                    }
                })
            });
        // Finish both sides of the controller transfer/exit handshake before
        // any BEAM process can open or transfer a socket in this VM.
        let live_set = kernel.state().live_set_handle();
        env.vm_registries.bind_system_monitor_receiver_liveness({
            let live_set = Arc::clone(&live_set);
            Arc::new(move |pid| live_set.contains(pid))
        });
        live_set.register_close_observer({
            let classic_wake = env.socket_delivery_registry.waker();
            let sockets = Arc::downgrade(&env.prim_socket_registry);
            let vm_registries = Arc::downgrade(&env.vm_registries);
            Arc::new(move |pid| {
                // The canonical Closing publication precedes this callback.
                // Existing Home wakes let pending classic accepts qualify that
                // exact caller generation without inventing a process monitor.
                classic_wake.wake();
                if let Some(sockets) = sockets.upgrade() {
                    sockets.close_owned_by(pid);
                }
                if let Some(vm_registries) = vm_registries.upgrade() {
                    dreamvm_bif_erlang::trace::retire_system_monitor_receiver_on(
                        &vm_registries,
                        pid,
                    );

                    dreamvm_bif_erlang::trace::retire_selected_system_profile_target_on(
                        &vm_registries,
                        &dreamvm_bif_erlang::vm_registries::SelectedSystemProfileTarget::Process(
                            pid.clone(),
                        ),
                    );
                }
            })
        });
        env.prim_socket_registry.bind_process_liveness({
            let live_set = Arc::clone(&live_set);
            Arc::new(move |pid| live_set.contains(pid))
        });
        let native_resource_domain = env
            .code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .native_resource_domain();
        native_resource_domain.bind_process_liveness(kernel.services.local_pid_domain(), live_set);
        let native_resource_scheduler =
            native_resource_domain.attach_scheduler(true, Arc::clone(&io.sched_inbox_notify));
        kernel.set_gc_accounting(Arc::clone(&env.vm_registries.gc_accounting));

        kernel.set_selected_tracer_runtime(
            crate::selected_tracer_event::SelectedTracerEventContext::new(&env),
            SchedulerId::FIRST.0,
        );

        kernel.set_persistent_term_table(Arc::clone(&env.persistent_term_table));
        kernel.set_literal_release_queue(Arc::clone(&env.literal_release_queue));
        kernel.set_code_server(Arc::clone(&env.code_server));
        kernel.set_resource_owner_registry(Arc::clone(&env.resource_owner_registry));

        let code_service = Arc::new(crate::code_service::SchedulerCodeService::new(
            SchedulerId::FIRST,
            Arc::clone(&env.code_operations),
            Arc::clone(&env.code_operation_pending),
            Arc::clone(&io.sched_inbox_notify),
            #[cfg(feature = "test-observability")]
            Arc::clone(&env.code_service_observation),
        ));
        let crashdump = crashdump::CrashDumpControl::new_primary(
            Arc::clone(&env),
            SchedulerId::FIRST,
            Arc::clone(&io.doorbell),
            Arc::clone(&io.sched_inbox_notify),
        );
        let process_capacity_notifies = Arc::from([Arc::clone(&io.sched_inbox_notify)]);
        let process_capacity_notified_epoch = Arc::new(std::sync::atomic::AtomicU64::new(
            kernel.state().process_capacity_epoch(),
        ));

        // A bare scheduler has the same canonical query lane as a wired set.
        // Set assembly replaces this local topology before any sibling runs.
        kernel.install_substrate_query_router(
            0,
            vec![kernel.substrate_query_sender()],
            vec![Arc::clone(&io.sched_inbox_notify)],
        );
        let pending_profile_events = PendingSelectedSystemProfiles::new(&env.vm_registries);
        kernel
            .residents
            .retain_identity_runtime_owner(&identity_runtime_owner);
        kernel.activate_embedded_shutdown_authority();
        let mut sched = Self {
            kernel,
            env,
            trace_lifecycle_owner,
            native_resource_domain,
            _native_resource_scheduler: native_resource_scheduler,
            slot_context_cache,
            runtime_helper_pid,
            boot_parent_pid: None,
            shutdown_controller_pid: None,
            io,
            crashdump,
            code_service,
            code_operations: crate::code_service::CodeOperationState::new(),
            on_load_terminal_effects: VecDeque::new(),
            process_capacity_notifies,
            process_capacity_notified_epoch,
            // The primary scheduler is 1; SchedulerSet assigns the remaining
            // one-based ids when it builds siblings.
            id: SchedulerId::FIRST,
            logical_slot_clock: 0,
            sched_profile_active: false,

            pending_profile_events,
            #[cfg(debug_assertions)]
            wedge_detections: 0,
            #[cfg(feature = "test-observability")]
            gc_root_observation: crate::gc_root_observation::RunningProcessGcRootCounters::default(
            ),
            #[cfg(feature = "test-observability")]
            work_observation: crate::work_observation::SchedulerWorkCounters::default(),
            #[cfg(feature = "test-observability")]
            authority_observation:
                crate::authority_observation::SchedulerAuthorityCounters::default(),
            // Current-process attribution is scheduler-local, so each
            // scheduler receives a fresh slot.
            async_bif_vm_state: Arc::new(dreamvm_resources::async_bif::AsyncBifVmState::new()),
            pending_fiber_bootstraps: HashMap::new(),
            drive_ledger: crate::drive_ledger::DriveLedger::default(),
            _identity_runtime_owner: identity_runtime_owner,
        };
        // Observe the actual one-home queue before a pool replaces this view
        // with its complete sibling set.
        sched.install_run_queue_observer(vec![(
            sched.resident_run_queue_observer(),
            sched.async_bif_vm_state(),
        )]);
        sched.register_socket_delivery_waker();

        sched.register_selected_trace_session_retirement_waker();
        sched.install_native_entry_catalog();
        sched.install_initial_support_modules(support_modules);
        // Install the synthetic fiber module now that the atom table and module
        // registry exist and ordinary support generations are current.
        // Siblings share the environment and inherit it.
        crate::fiber::install_fiber_module(&mut sched);
        crate::on_load::install_on_load_coordinator_module(&mut sched);
        sched
    }

    /// Build a *sibling* scheduler that shares this scheduler's
    /// `Arc<Environment>`, `Arc<PidGenerator>`, and atomic port-ID sequence but
    /// owns a distinct `ProcessState` / `ResidentStore` / `SchedulerIo` and carries the
    /// supplied [`SchedulerId`].
    ///
    /// This is the cardinality constructor: the *primary* scheduler is built the
    /// usual way ([`Scheduler::new`]) and preloads the boot
    /// fixtures + the application controller into a fresh `Environment`; each
    /// additional scheduler thread is built here, sharing that one `Environment`
    /// (atoms, frozen BIF tables, ETS, code server, persistent terms, VM
    /// registries, the halt cell, the scheduler-count) by `Arc::clone`. The
    /// shared identity generators keep every minted pid and port unique across
    /// the N owners, so an identity allocated on any scheduler is distinct from
    /// every sibling allocation (the home-by-pid-id routing below relies on the
    /// pid half of that contract).
    ///
    /// Each sibling gets a task-less runtime helper pid. The sibling's state
    /// shares the export registry so `function_exported/3` answers consistently
    /// across schedulers.
    ///
    /// Used by [`SchedulerSet::build`]; not a hot path (called N-1 times at VM
    /// construction).
    ///
    /// # Panics
    ///
    /// Panics if the sibling's freshly admitted runtime helper is not resident
    /// immediately after publication. Admission and lookup happen back to back
    /// on an owner no other thread can yet observe, so a miss is an internal
    /// publication invariant failure.
    pub fn new_sibling(&self, id: SchedulerId) -> Self {
        let _accounting_scope = self
            .env
            .vm_registries
            .memory_accounting
            .context(dreamvm_alloc::AllocationCategory::Other)
            .enter();
        let env = Arc::clone(&self.env);
        let slot_context_cache = SlotContextCache::new(&env);
        let io_accounting = Arc::clone(&env.vm_registries.io_accounting);
        let environment = Arc::clone(&env.vm_registries.environment);
        let port_id_generator = self.io.port_table.id_generator();
        let pid_directory = self.kernel.state().pid_directory_handle();
        let atom_table = Arc::clone(&env.atom_table);
        let identity_domain = self.kernel.state().identity_domain().clone();

        let term_domain_lease = env
            .acquire_scheduler_term_lease()
            .expect("scheduler siblings are constructed only while the VM domain is open");
        let mut state = dreamvm_process::ProcessState::with_pid_directory_and_defaults_in_domain(
            pid_directory,
            Arc::clone(&atom_table),
            Arc::clone(&env.vm_registries.spawn_defaults),
            self.kernel.state().pending_work_defaults_store(),
            identity_domain.clone(),
            term_domain_lease,
        );
        // Siblings constructed after scheduler-set wiring join the same
        // canonical route facade before their runtime helper is published.
        // Initial set assembly still installs routes once for its early siblings.
        if self.kernel.state().inbox_directory_installed() {
            state.install_inbox_directory(state.pid_directory_handle().enable_inbox_routes());
        }
        state.set_os_signal_inbox(Arc::clone(&env.vm_registries.os_signal_inbox));
        if let Some(lookup) = self.kernel.state().export_lookup() {
            state.set_export_lookup(Arc::clone(lookup));
        }
        if let Some(barrier) = self.kernel.state().trace_code_barrier() {
            state.set_trace_code_barrier(barrier);
        };
        // Join the primary's node-global registered-name registry. BEAM's
        // registered-name namespace is one node-global table; a name
        // registered by a process homed on any scheduler must be visible to a
        // `whereis` on any other. Without this, each sibling kept its own empty
        // registry -> a name registered on one scheduler read as `undefined` on
        // another, the kernel/mnesia startup-burst `{noproc}` race.
        state.set_name_registry(self.kernel.state().name_registry_handle());
        // A peer connection stays coordinator-owned, but an inbound named
        // monitor may select a process on any sibling. Share only the compact
        // ref-to-selection index so demonitor, exit, and node-down converge on
        // the same relationship without sharing process records.
        state.share_inbound_dist_name_monitors_with(self.kernel.state());
        // Join the primary's node-global alias table. An alias ref carries no
        // home-scheduler encoding, so a send to an alias must resolve against
        // one shared table. Otherwise an alias-targeted send (Elixir
        // `Task.async`/`Task.await` replies to the task's alias `ref`) running on
        // a different scheduler than the alias owner dropped the message,
        // crashing parallel protocol consolidation in `mix compile` at N>1.
        state.set_alias_registry(self.kernel.state().alias_registry_handle());
        // Join the primary's node-global live-pid set. A pid placed on a sibling
        // is absent from the caller's per-scheduler
        // process map, so a bare `is_process_alive` read reports a false `false`.
        // Sharing the set lets a cross-scheduler liveness query (OTP's logger
        // asserts `is_process_alive(OlpPid)` on every log event) see every live
        // node-local pid regardless of which scheduler owns it.
        // A task-less local pid for runtime-owned operations. Spawn from the
        // shared generator so it is unique across the scheduler set.
        let mut kernel = ProcessKernel::from_state(atom_table, state, (id.get() - 1) as usize);
        kernel.set_vm_registries(Arc::clone(&env.vm_registries));
        let runtime_helper_pid = kernel.admit_runtime_helper();
        kernel.set_gc_accounting(Arc::clone(&env.vm_registries.gc_accounting));

        kernel.set_selected_tracer_runtime(
            crate::selected_tracer_event::SelectedTracerEventContext::new(&env),
            id.0,
        );

        kernel.set_persistent_term_table(Arc::clone(&env.persistent_term_table));
        kernel.set_literal_release_queue(Arc::clone(&env.literal_release_queue));
        kernel.set_code_server(Arc::clone(&env.code_server));
        kernel.set_resource_owner_registry(Arc::clone(&env.resource_owner_registry));
        let mut io = SchedulerIo::new(
            io_accounting,
            environment,
            port_id_generator,
            identity_domain,
            usize::try_from(
                id.get()
                    .checked_sub(1)
                    .expect("scheduler IDs are one based"),
            )
            .expect("configured scheduler home fits usize"),
        );
        kernel.install_scheduler_doorbell(Arc::clone(&io.doorbell));
        io.port_table.set_max_ports(self.io.port_table.max_ports());

        io.port_table.bind_selected_port_profile_timestamp(
            {
                let vm_registries = Arc::downgrade(&env.vm_registries);
                Arc::new(move || {
                    vm_registries.upgrade().and_then(|vm| {
                        dreamvm_bif_erlang::system_profile::selected_runnable_port_timestamp(&vm)
                    })
                })
            },
            {
                let vm_registries = Arc::downgrade(&env.vm_registries);
                Arc::new(move |sequence| {
                    if let Some(vm) = vm_registries.upgrade() {
                        vm.cancel_selected_system_profile_delivery(sequence);
                    }
                })
            },
        );
        let native_resource_domain = Arc::clone(&self.native_resource_domain);
        let native_resource_scheduler =
            native_resource_domain.attach_scheduler(false, Arc::clone(&io.sched_inbox_notify));
        env.scheduler_doorbells
            .register(&io.doorbell, &io.sched_inbox_notify);
        // Clone identity ownership before acquiring the fresh non-cloneable
        // term lease. If a later construction step unwinds, reverse local-drop
        // order releases the lease before this runtime-owner clone. Successful
        // construction preserves the same order in Scheduler's final fields.
        let identity_runtime_owner = self._identity_runtime_owner.clone();
        let code_service = Arc::new(crate::code_service::SchedulerCodeService::new(
            id,
            Arc::clone(&env.code_operations),
            Arc::clone(&env.code_operation_pending),
            Arc::clone(&io.sched_inbox_notify),
            #[cfg(feature = "test-observability")]
            Arc::clone(&env.code_service_observation),
        ));
        let crashdump = crashdump::CrashDumpControl::new_sibling(
            &self.crashdump,
            id,
            Arc::clone(&io.doorbell),
            Arc::clone(&io.sched_inbox_notify),
        );
        let process_capacity_notifies = Arc::from([Arc::clone(&io.sched_inbox_notify)]);
        let process_capacity_notified_epoch = Arc::clone(&self.process_capacity_notified_epoch);

        let pending_profile_events = PendingSelectedSystemProfiles::new(&env.vm_registries);
        kernel
            .residents
            .retain_identity_runtime_owner(&identity_runtime_owner);
        kernel.activate_embedded_shutdown_authority();
        let sched = Self {
            kernel,
            env,
            trace_lifecycle_owner: None,
            native_resource_domain,
            _native_resource_scheduler: native_resource_scheduler,
            slot_context_cache,
            runtime_helper_pid,
            boot_parent_pid: None,
            shutdown_controller_pid: None,
            io,
            crashdump,
            code_service,
            code_operations: crate::code_service::CodeOperationState::new(),
            on_load_terminal_effects: VecDeque::new(),
            process_capacity_notifies,
            process_capacity_notified_epoch,
            id,
            logical_slot_clock: 0,
            sched_profile_active: false,

            pending_profile_events,
            #[cfg(debug_assertions)]
            wedge_detections: 0,
            #[cfg(feature = "test-observability")]
            gc_root_observation: crate::gc_root_observation::RunningProcessGcRootCounters::default(
            ),
            #[cfg(feature = "test-observability")]
            work_observation: crate::work_observation::SchedulerWorkCounters::default(),
            #[cfg(feature = "test-observability")]
            authority_observation:
                crate::authority_observation::SchedulerAuthorityCounters::default(),
            // Each sibling owns a distinct current-process attribution slot.
            async_bif_vm_state: Arc::new(dreamvm_resources::async_bif::AsyncBifVmState::new()),
            // A sibling is built and moved onto its own OS thread before its
            // first slot. Store home claim, fiber boot, poll, close, and drop
            // therefore all occur on that final owner thread.
            pending_fiber_bootstraps: HashMap::new(),
            drive_ledger: crate::drive_ledger::DriveLedger::default(),
            _identity_runtime_owner: identity_runtime_owner,
        };
        sched.env.retain_scheduler_owner();
        sched.register_socket_delivery_waker();

        sched.register_selected_trace_session_retirement_waker();
        sched
    }

    /// Install compiled Rust factories before BEAM application startup.
    ///
    /// Returns the unchanged capability if this VM already has its factory owner.
    #[doc(hidden)]
    pub fn install_compiled_native_child_factories(
        &self,
        factories: Arc<dyn crate::SelectedNativeChildFactories>,
    ) -> Result<(), Arc<dyn crate::SelectedNativeChildFactories>> {
        self.env.compiled_native_child_factories.set(factories)
    }

    /// Clone the shared environment used to construct and wire sibling schedulers.
    pub fn arc_environment(&self) -> Arc<Environment> {
        Arc::clone(&self.env)
    }

    pub(crate) fn install_trace_lifecycle_owner(
        &mut self,
        grant: dreamvm_resources::trace_lifecycle::TraceLifecycleOwnerGrant,
    ) {
        // Rewiring before the first accepted control supersedes the primary's
        // assembly grant; the same control owner checks the topology stamp.
        drop(self.trace_lifecycle_owner.replace(grant));
    }

    /// Clone the shared static-placement override directory.
    ///
    /// Scheduler-set assembly records a process here only when its pre-wiring
    /// owner differs from the configured base-home resolver. Runtime execution
    /// never changes process ownership. The owning scheduler scrubs the static
    /// entry at process exit. The directory remains empty at `N == 1`.
    pub fn migration_override(&self) -> Arc<dreamvm_resources::cross_sched::MigrationOverride> {
        Arc::clone(&self.env.migration_override)
    }

    /// Per-VM lifecycle and trace registries.
    ///
    /// Exposed so the daemon's seed paths (`seed_default_cookie`,
    /// `seed_node_alive`, `seed_live_node`) can target the Scheduler's
    /// actual `Arc<VmRegistries>` before the first dispatch slot
    /// installs it into the per-thread slot.
    pub fn vm_registries(&self) -> Arc<VmRegistries> {
        Arc::clone(&self.env.vm_registries)
    }

    /// Remove selected send registry authority for one NIF-init fault test.
    #[doc(hidden)]
    #[cfg(feature = "fault-inject")]
    pub fn clear_nif_init_send_registry_authority_for_test(&mut self) {
        self.kernel.clear_vm_registries_for_nif_init_send_fault();
    }

    /// Refuse the next NIF-init cursor reservation on this scheduler thread.
    #[doc(hidden)]
    #[cfg(feature = "fault-inject")]
    pub fn refuse_next_nif_init_cursor_reservation_for_test(&self) {
        self.kernel.set_nif_init_cursor_reservation_fault();
    }

    /// Report whether the one-shot cursor reservation fault is still armed.
    #[doc(hidden)]
    #[cfg(feature = "fault-inject")]
    pub fn nif_init_cursor_reservation_fault_pending_for_test(&self) -> bool {
        self.kernel.nif_init_cursor_reservation_fault_pending()
    }

    /// Poison the code-server lock immediately before a NIF-init abort.
    #[doc(hidden)]
    #[cfg(feature = "fault-inject")]
    pub fn poison_code_server_for_nif_init_test(&self) {
        let code_server = Arc::clone(&self.env.code_server);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _guard = code_server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            panic!("injected NIF-init code-server poison");
        }));
    }

    /// Per-VM outbound distribution connect state.
    ///
    /// Off-scheduler producers and the distribution driver clone this handle;
    /// scheduler-thread BIFs reach the same state through `VmRegistries`.
    pub fn connect_state(&self) -> Arc<dreamvm_resources::connect_queue::ConnectState> {
        Arc::clone(&self.env.vm_registries.connect_state)
    }

    /// Per-VM on-demand distribution start queue.
    pub fn net_kernel_start_queue(&self) -> Arc<dreamvm_bif_erlang::NetKernelStartQueue> {
        Arc::clone(&self.env.vm_registries.net_kernel_start_queue)
    }

    /// Per-VM on-demand distribution stop queue.
    pub fn net_kernel_stop_queue(&self) -> Arc<dreamvm_bif_erlang::NetKernelStopQueue> {
        Arc::clone(&self.env.vm_registries.net_kernel_stop_queue)
    }

    /// Per-VM live net-ticktime state and mutation queue.
    pub fn net_ticktime_state(&self) -> Arc<dreamvm_resources::net_ticktime::NetTicktimeState> {
        Arc::clone(&self.env.vm_registries.net_ticktime_state)
    }

    /// Arm this VM's interactive boot-completion transition.
    ///
    /// Only the interactive CLI calls this, before shell processes can observe
    /// `init:notify_when_started/1`. Other runtime shapes leave the gate
    /// disarmed and retain the immediate `started` response.
    ///
    /// # Errors
    ///
    /// Returns `RetirementFailed` after all stale targets retire if any target
    /// destructor panics. The incident is contained outside the gate mutex.
    #[doc(hidden)]
    pub fn arm_interactive_init_started_gate(&self) -> Result<(), InitStartedCompletionError> {
        self.env.init_started_gate.arm().map_err(|incident| {
            crate::host_attachment::retire_panic_contained(incident);
            InitStartedCompletionError::RetirementFailed
        })
    }

    /// Complete interactive boot through the registered init relay.
    ///
    /// The relay sends each notification with ordinary BEAM destination
    /// validation, tracing and late name lookup. Subscribers retain OTP's
    /// reverse subscription order, including repeated subscriptions.
    ///
    /// # Errors
    ///
    /// Returns an error if init is absent or notification admission is closed.
    #[doc(hidden)]
    pub fn complete_interactive_init_started_gate(
        &mut self,
    ) -> Result<(), InitStartedCompletionError> {
        let Some(name) = self.env.atom_table.existing("init") else {
            return Err(InitStartedCompletionError::MissingInit);
        };
        let Some(RegName::Pid(init)) = self.kernel.services.whereis_name(&name) else {
            return Err(InitStartedCompletionError::MissingInit);
        };
        // The relay remains on its exact resident owner when a sibling
        // completes the shared gate. Admit that ingress before withdrawing
        // the subscription cohort.
        let sender = if self.kernel.contains_resident(&init) {
            // A standalone owner has no scheduler-set coordination directory.
            self.host_op_sender()
        } else {
            let Some(sender) = self.kernel.host_op_sender_for_resident(&init) else {
                return Err(InitStartedCompletionError::MissingInit);
            };
            sender
        };
        let mut subscribers = self.env.init_started_gate.mark_started();
        if subscribers.is_empty() {
            return Ok(());
        }
        subscribers.reverse();
        let source = dreamvm_node_substrate::SelectedHostSendSource::from_typed((
            erly_symbols::Atom::from_utf8(b"dreamvm_init_started").expect("static atom"),
            subscribers,
        ));
        if let Err(rejected) =
            sender.send_recovering(dreamvm_node_substrate::HostOp::OffVmSendSource {
                from: init.clone(),
                dest: dreamvm_node_substrate::SendDest::LocalPid(init),
                source,
            })
        {
            let dreamvm_node_substrate::HostOp::OffVmSendSource { source, .. } = rejected.into_op()
            else {
                unreachable!("rejected notification preserves its operation");
            };
            if let Some(incident) = source.retire_with_incident() {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return Err(InitStartedCompletionError::QueueClosed);
        }
        Ok(())
    }

    /// BEAM-visible scalar settings owned by this VM.
    pub fn vm_settings(&self) -> Arc<dreamvm_resources::vm_settings::VmSettings> {
        Arc::clone(&self.env.vm_registries.settings)
    }

    /// Environment table sampled and owned by this VM.
    pub fn environment(&self) -> Arc<dreamvm_resources::env_store::EnvStore> {
        Arc::clone(&self.env.vm_registries.environment)
    }

    /// Clone this VM's live UDP resource registry.
    #[doc(hidden)]
    pub fn udp_registry(&self) -> Arc<dreamvm_bif_inet::UdpRegistry> {
        Arc::clone(&self.env.udp_registry)
    }

    /// Clone this VM's live TCP resource registry.
    #[doc(hidden)]
    pub fn tcp_registry(&self) -> Arc<dreamvm_bif_inet::TcpRegistry> {
        Arc::clone(&self.env.tcp_registry)
    }

    /// Clone this VM's modern `socket` resource registry.
    #[doc(hidden)]
    pub fn prim_socket_registry(&self) -> Arc<dreamvm_bif_inet::PrimSocketRegistry> {
        Arc::clone(&self.env.prim_socket_registry)
    }

    /// Clone this VM's port and native-transport I/O accounting handle.
    pub fn io_accounting(&self) -> Arc<dreamvm_resources::io_accounting::IoAccounting> {
        Arc::clone(&self.env.vm_registries.io_accounting)
    }

    /// Structured logging backend owned by this VM.
    pub fn logging_backend(&self) -> Arc<dreamvm_logging::Backend> {
        Arc::clone(&self.env.logging_backend)
    }

    /// Clone this VM's process spawn-default store.
    pub fn spawn_defaults_store(&self) -> Arc<dreamvm_process::SpawnDefaultsStore> {
        Arc::clone(&self.env.vm_registries.spawn_defaults)
    }

    /// Clone this VM's native-import diagnostics and strict-mode state.
    pub fn native_import_state(&self) -> Arc<dreamvm_nif::imports::NativeImportState> {
        Arc::clone(&self.env.native_imports)
    }

    /// Per-VM socket-delivery registry.
    ///
    /// Exposed for tests that want to assert cross-VM isolation by
    /// constructing two Schedulers and verifying their registries are
    /// distinct.  Production callers (BIFs, the daemon) go through the
    /// thread-local slot the Scheduler installs each dispatch step.
    pub fn socket_delivery_registry(&self) -> Arc<SocketDeliveryRegistry> {
        Arc::clone(&self.env.socket_delivery_registry)
    }

    /// This scheduler's async-BIF attribution slot.
    ///
    /// Sibling schedulers must hold distinct `AsyncBifVmState` values so
    /// `owning_pid_attribution()` reads the process running on the owning
    /// scheduler. Production callers use the slot installed for each dispatch
    /// step.
    pub fn async_bif_vm_state(&self) -> Arc<dreamvm_resources::async_bif::AsyncBifVmState> {
        Arc::clone(&self.async_bif_vm_state)
    }

    /// Install the live per-normal-scheduler run-queue observer into the shared
    /// `VmRegistries`, so `statistics(run_queue_lengths | active_tasks |
    /// total_* | run_queues)` can take a live snapshot.
    ///
    /// `entries` is one `(RunQueueObserver, AsyncBifVmState)` pair per normal
    /// scheduler in scheduler-id order (`1..=N`). `SchedulerSet` assembles it
    /// from every scheduler's resident run-queue observer and
    /// [`Scheduler::async_bif_vm_state`] once the set is wired. The installed
    /// closure reads, per scheduler:
    ///
    ///   - `run_queue_len` = the summed depth of the Store's priority lanes.
    ///     The opaque observer uses a lock-free atomic
    ///     read valid from any thread, so a snapshot taken on the scheduler
    ///     running `statistics/1` observes every sibling's live queue depth. The
    ///     currently-executing process has been popped off the queue, so this is
    ///     OTP's `rq->len` (waiting, not running).
    ///   - `executing` = whether that scheduler's `AsyncBifVmState` says a
    ///     process slot is active. The scheduler sets this at the top of every
    ///     dispatch step and clears it at slot end. This is the OTP
    ///     `ERTS_RUNQ_FLG_EXEC` analogue that `active_tasks` adds on top of
    ///     `run_queue_len`.
    ///
    /// Called once during scheduler-set wiring; a re-install replaces the prior observer.
    pub(crate) fn install_run_queue_observer(
        &self,
        entries: Vec<(
            crate::resident_store::ResidentRunQueueObserver,
            Arc<dreamvm_resources::async_bif::AsyncBifVmState>,
        )>,
    ) {
        let observer: dreamvm_bif_erlang::vm_registries::RunQueueObserver = Arc::new(move || {
            entries
                .iter()
                .map(|(queue, vm_state)| {
                    let len = queue.len() as u64;
                    let executing = vm_state.is_executing();
                    (len, executing)
                })
                .collect()
        });
        self.env.vm_registries.install_run_queue_observer(observer);
    }

    /// Per-VM native-to-BEAM message inbox.
    ///
    /// Exposed for tests that assert cross-VM isolation by constructing two
    /// Schedulers and verifying their inboxes are distinct allocations (so one
    /// VM's like-numbered-pid message can never be drained by the other).
    /// Production callers capture this `Arc` on-slot and push to it; the
    /// scheduler drains the same `Arc` each slot.
    pub fn native_message_inbox(&self) -> Arc<dreamvm_resources::NativeMessageInbox> {
        Arc::clone(&self.env.native_message_inbox)
    }

    /// Per-VM classic-inet monitor registry.
    ///
    /// Exposed for tests that construct multiple VMs and assert their socket
    /// monitor state cannot cross-deliver even when local pid and reference
    /// identities collide.
    pub fn inet_monitor_registry(&self) -> Arc<dreamvm_bif_inet::InetMonitorRegistry> {
        Arc::clone(&self.env.inet_monitor_registry)
    }

    /// Set the distribution buffer busy limit (from `+zdbbl`).
    ///
    /// The `configure_vm_flags` path calls this before any BEAM code runs.
    /// The value (in bytes) is threaded into `ProcessBifCtx::scheduler_info`
    /// each slot so `erlang:system_info(dist_buf_busy_limit)` returns it.
    ///
    /// This uses interior mutability because the setting belongs to the shared
    /// VM environment.
    pub fn set_dist_buf_busy_limit(&self, limit_bytes: u64) {
        self.env
            .dist_buf_busy_limit
            .store(limit_bytes, std::sync::atomic::Ordering::Relaxed);
    }

    /// Return the configured distribution buffer busy limit (bytes).
    ///
    /// Companion getter for [`Self::set_dist_buf_busy_limit`]. Exposed so
    /// `configure_vm_flags` unit tests can assert that `+zdbbl` is wired
    /// through to the scheduler without driving a full BIF invocation.
    pub fn dist_buf_busy_limit(&self) -> u64 {
        self.env
            .dist_buf_busy_limit
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Set the DREAM-only mailbox hard cap (`[resilience]
    /// max_message_queue_len`).
    ///
    /// `0` means off or unbounded (the default). A non-zero `N` arms the
    /// cap: a process whose mailbox length reaches `N` is terminated
    /// with `{message_queue_overflow, N}` at its next scheduler slot boundary.
    /// The boot path calls this from the resolved `SchedulerConfig`.
    ///
    /// Returns an error without changing policy when `cap` is too large to be
    /// represented in the overflow reason. Takes `&self`; the shared defaults
    /// store provides interior mutability.
    ///
    /// # Errors
    ///
    /// Returns [`dreamvm_process::PendingWorkLimitError`] when `cap` is
    /// nonzero and exceeds [`dreamvm_process::PendingWorkLimit::MAX`]
    /// (`i64::MAX`), the largest value the `{message_queue_overflow, N}` exit
    /// reason can carry. A `cap` of `0` always succeeds (it disables the
    /// limit and never reaches the range check).
    pub fn set_max_message_queue_len(
        &self,
        cap: u64,
    ) -> Result<(), dreamvm_process::PendingWorkLimitError> {
        let limit = if cap == 0 {
            None
        } else {
            Some(dreamvm_process::PendingWorkLimit::new(cap)?)
        };
        self.kernel
            .state()
            .pending_work_defaults()
            .set_limit(dreamvm_process::PendingWorkKind::PendingMessages, limit);
        Ok(())
    }

    /// Return the configured mailbox hard cap (`0` means unbounded).
    /// [`Self::set_max_message_queue_len`].
    pub fn max_message_queue_len(&self) -> u64 {
        self.kernel
            .state()
            .pending_work_defaults()
            .get()
            .pending_messages()
            .map(dreamvm_process::PendingWorkLimit::get)
            .unwrap_or(0)
    }

    /// Set the DREAM-only pending-signal hard cap.
    ///
    /// `0` means off or unbounded (the default). A non-zero `N` arms the
    /// additive cap: a process whose typed signal queue reaches `N` is
    /// terminated with `{signal_queue_overflow, N}` at its next owner boundary.
    /// OTP places no length bound on the pending signal queue, so the default
    /// (`0`) preserves OTP's unbounded behavior. Signals are never dropped or
    /// reordered.
    ///
    /// Returns an error without changing policy when `cap` is too large to be
    /// represented in the overflow reason.
    ///
    /// # Errors
    ///
    /// Returns [`dreamvm_process::PendingWorkLimitError`] when `cap` is
    /// nonzero and exceeds [`dreamvm_process::PendingWorkLimit::MAX`]
    /// (`i64::MAX`), the largest value the `{signal_queue_overflow, N}` exit
    /// reason can carry. A `cap` of `0` always succeeds (it disables the
    /// limit and never reaches the range check).
    pub fn set_max_signal_queue_len(
        &self,
        cap: u64,
    ) -> Result<(), dreamvm_process::PendingWorkLimitError> {
        let limit = if cap == 0 {
            None
        } else {
            Some(dreamvm_process::PendingWorkLimit::new(cap)?)
        };
        self.kernel
            .state()
            .pending_work_defaults()
            .set_limit(dreamvm_process::PendingWorkKind::PendingSignals, limit);
        Ok(())
    }

    /// Return the configured signal-queue hard cap (`0` means unbounded).
    pub fn max_signal_queue_len(&self) -> u64 {
        self.kernel
            .state()
            .pending_work_defaults()
            .get()
            .pending_signals()
            .map(dreamvm_process::PendingWorkLimit::get)
            .unwrap_or(0)
    }

    /// Return the configured late distributed-spawn cleanup budget.
    ///
    /// This owned scalar is test instrumentation for runtime-limit wiring. It
    /// exposes neither ProcessState nor the shared cleanup registry.
    #[doc(hidden)]
    pub fn test_dist_spawn_cleanup_limit(&self) -> dreamvm_process::DistributedSpawnCleanupLimit {
        self.kernel.state().dist_spawn_cleanup_registry().limit()
    }

    /// Replace the empty distributed-spawn cleanup registry for a test.
    ///
    /// ProcessState enforces the same assembly-time emptiness invariant as
    /// runtime configuration; no registry handle escapes this operation.
    #[doc(hidden)]
    pub fn test_set_dist_spawn_cleanup_limit(
        &mut self,
        limit: dreamvm_process::DistributedSpawnCleanupLimit,
    ) {
        self.kernel.state_mut().set_dist_spawn_cleanup_limit(limit);
    }

    /// Count retained distributed-spawn cleanup records for a test.
    #[doc(hidden)]
    pub fn test_dist_spawn_cleanup_len(&self) -> usize {
        self.kernel.state().dist_spawn_cleanup_len()
    }

    /// Queue one owned distributed-spawn request through ProcessState.
    ///
    /// This test instrument preserves the production DistOutbox drain
    /// boundary without exposing the underlying queue or ProcessState.
    #[doc(hidden)]
    pub fn test_queue_dist_spawn_request(
        &mut self,
        request: dreamvm_process::PendingDistSpawnRequest,
    ) {
        self.kernel.state_mut().queue_dist_spawn_request(request);
    }

    /// Queue one owned distributed-spawn reply through ProcessState.
    ///
    /// This test instrument preserves the production DistOutbox drain
    /// boundary without exposing the underlying queue or ProcessState.
    #[doc(hidden)]
    pub fn test_queue_dist_spawn_reply(&mut self, reply: dreamvm_process::PendingDistSpawnReply) {
        self.kernel.state_mut().queue_dist_spawn_reply(reply);
    }

    /// Queue one owned distributed-spawn link through ProcessState.
    ///
    /// This test instrument preserves the production DistOutbox drain
    /// boundary without exposing the underlying queue or ProcessState.
    #[doc(hidden)]
    pub fn test_queue_dist_spawn_link(&mut self, link: dreamvm_process::PendingDistSpawnLink) {
        self.kernel.state_mut().queue_dist_spawn_link(link);
    }

    /// Set the code-loading mode for this scheduler.
    ///
    /// The daemon calls this from `run_node` after activating the VM identity
    /// domain and before any BEAM code runs, reflecting
    /// `VmConfig::boot.boot_mode`.
    ///
    /// - `Interactive` (the default): on-demand loading through the shared
    ///   module-keyed autoload transaction.
    /// - `Embedded`: autoload is skipped; `ModuleNotLoaded` arms `failed_autoload`
    ///   directly so the re-run raises a catchable `undef`. OTP reference:
    ///   `code.erl:ensure_loaded/1` -- `embedded -> {error, embedded}`.
    ///
    /// The shared environment stores this through interior mutability.
    pub fn set_boot_mode(&self, mode: BootMode) {
        self.env.boot_mode.set(mode);
    }

    /// Stop external admission while cooperative shutdown runs resident work.
    #[doc(hidden)]
    pub fn begin_cooperative_shutdown(&mut self) {
        if self.env.halt_cell.pause_stop_action() {
            // The original announcement must not consume callback drive slots.
            self.io.halt_drain = None;
        }
        self.kernel.begin_cooperative_shutdown();
    }

    /// Whether a selected init stop awaits post-application completion.
    #[doc(hidden)]
    pub fn has_pending_init_stop(&self) -> bool {
        self.env.halt_cell.has_stop_action()
    }

    /// Advance the accepted init stop after application shutdown completes.
    ///
    /// The fixed EXIT payload was admitted by the original init receiver.
    /// Publication retries retain it; successful publication is never replayed.
    /// Keep sibling workers driving until this returns `Complete`, so heart can
    /// acknowledge its port shutdown on its actual resident owner.
    #[doc(hidden)]
    pub fn advance_init_stop_completion(&mut self) -> InitStopCompletion {
        let heart = self.env.pending_init_stop_heart();
        let sender = heart
            .as_ref()
            .and_then(|pid| self.kernel.host_op_sender_for_resident(pid));
        let watch = self
            .kernel
            .with_resident_ops(|residents| residents.resident_exit_watch());
        self.env
            .advance_init_stop_completion(sender.as_ref(), |pid| {
                !watch.all_absent(core::slice::from_ref(pid))
            })
    }

    /// Enter the one-way VM-wide shutdown phase.
    ///
    /// Runtime owners call this after cooperative host shutdown completes or
    /// expires, or when an immediate halt becomes authoritative. The operation
    /// is idempotent and nonblocking. It seals new term publication; cooperative
    /// hooks and resident cleanup must finish before that seal.
    /// Scheduler-local [`Self::begin_shutdown_drain`] deliberately does not
    /// call this method because a sibling worker drain is not itself a VM-wide
    /// shutdown decision.
    pub fn begin_vm_shutdown(&self) {
        self.env.begin_vm_shutdown();
    }

    /// Trigger a VM-wide halt.
    ///
    /// Publishes `code` and `kind` into the shared `Environment` halt cell
    /// (first-writer-wins). Every scheduler polls the cell at slot entry, so at
    /// N>1 this halts the whole VM regardless of which thread calls it. Returns
    /// `true` if this call set the cell (it was previously unset), `false` if a
    /// halt was already pending. Takes `&self` (interior atomic) so it is
    /// callable on a shared `Arc<Environment>` and from any scheduler thread.
    ///
    /// `kind` decides whether schedulers may keep handing out process slots
    /// while the VM winds down: [`HaltKind::Drain`] for the `init:stop` shape,
    /// [`HaltKind::Immediate`] for the `erlang:halt` shape. It is explicit
    /// rather than defaulted because conflating the two is precisely what let
    /// `erlang:halt` run other processes on past the halt.
    pub fn request_global_halt(&self, code: i32, kind: crate::environment::HaltKind) -> bool {
        self.env.request_global_halt(code, kind)
    }

    /// Set the runtime BEAM-scheduler count (`+S`) that
    /// `erlang:system_info(schedulers / schedulers_online)` reports
    /// across the VM. The scheduler set calls this when it builds the workers,
    /// and every `system_info` reply reads the shared value. Takes `&self`
    /// through the environment's interior atomics.
    pub fn set_scheduler_count(&self, n: u32) {
        self.set_scheduler_counts(n, n);
    }

    /// Set the fixed total and initially-online scheduler counts at VM boot.
    ///
    /// This is the `+S N:M` counterpart of [`Self::set_scheduler_count`]. The
    /// runtime still creates and drives all `N` scheduler workers. Workers with ids
    /// above `M` retain complete local progress and admit local descendants under
    /// pinned residency even while reported offline.
    /// The dirty-CPU compatibility total and online readback are initialized
    /// to the same pair. They back `system_info` / `system_flag` only and do
    /// not create or gate a separate worker topology.
    ///
    /// # Panics
    ///
    /// Panics if `total` is `0`, if `online` is `0`, or if `online` exceeds
    /// `total`. These are caller-supplied scheduler-set parameters, not
    /// values derived from BEAM code: the scheduler-set builder computes them
    /// once from `+S`/`+S N:M` at boot, before any process runs, so a
    /// violation here is a VM-configuration bug rather than something
    /// reachable from `system_flag(schedulers_online, ...)` at runtime (that
    /// path clamps to the already-validated `total` instead of calling back
    /// in here).
    pub fn set_scheduler_counts(&self, total: u32, online: u32) {
        assert!(total >= 1, "scheduler count must be at least one");
        assert!(online >= 1, "online scheduler count must be at least one");
        assert!(online <= total, "online schedulers cannot exceed total");
        self.env
            .scheduler_count
            .store(total, std::sync::atomic::Ordering::Relaxed);
        // Mirror both counts into the per-VM registries. ONLINE starts at `M`
        // while TOTAL starts at `N`; `erlang:system_flag(schedulers_online, K)`
        // later adjusts the online cell against the fixed total (see
        // `system_flag/2`'s `schedulers_online` arm).
        // Statistics gathers enumerate `total_schedulers`, not this mutable
        // online count: OTP includes offline normal schedulers in its replies.
        self.env
            .vm_registries
            .online_schedulers
            .store(online as usize, std::sync::atomic::Ordering::Relaxed);
        self.env
            .vm_registries
            .total_schedulers
            .store(total as usize, std::sync::atomic::Ordering::Relaxed);
        // Seed logical dirty-CPU seats from the finalized normal composition,
        // unless explicitly configured via +SDcpu / +SDPcpu.
        // Their online count governs callback entry on the existing backend;
        // changing it leaves already-running callbacks uninterrupted.
        if !self
            .env
            .vm_registries
            .dirty_cpu_configured
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            self.env
                .vm_registries
                .dirty_cpu_schedulers
                .store(total as usize, std::sync::atomic::Ordering::Relaxed);
            self.env
                .vm_registries
                .dirty_cpu_schedulers_online
                .store(online as usize, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Set the number of dirty I/O schedulers on this VM.
    pub fn set_dirty_io_schedulers(&self, count: usize) {
        self.env.vm_registries.set_dirty_io_schedulers(count);
    }

    /// Set the total and initially-online dirty CPU scheduler counts.
    pub fn set_dirty_cpu_scheduler_counts(&self, total: usize, online: usize) {
        self.env
            .vm_registries
            .set_dirty_cpu_scheduler_counts(total, online);
    }

    /// Install the parsed command-line flags for `init:get_argument/1`.
    ///
    /// The CLI calls this once after it parses `--vm-args` + any inline
    /// `-flag value` tokens (the same source the code-path assembly
    /// reads). Subsequent slots see the new table via the next
    /// `ProcessBifCtx` snapshot.
    ///
    /// The shared environment stores this through interior mutability.
    pub fn set_init_args(&self, init_args: dreamvm_interp::InitArgs) {
        let mut guard = self
            .env
            .init_args
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = std::sync::Arc::new(init_args);
        self.env
            .init_args_generation
            .fetch_add(1, std::sync::atomic::Ordering::Release);
    }

    /// Read back the current init args table.
    ///
    /// Exposed for CLI tests that verify `configure_init_args` seeds the
    /// expected flags (e.g. that `-progname` is always present after boot).
    ///
    /// Returns a read guard wrapping `Arc<InitArgs>`; callers dereference
    /// through it as `&InitArgs` via double deref coercion (guard -> Arc ->
    /// InitArgs). Callers that need a slot-long snapshot should `Arc::clone`
    /// from the guard and drop the guard immediately.
    pub fn init_args(
        &self,
    ) -> std::sync::RwLockReadGuard<'_, std::sync::Arc<dreamvm_interp::InitArgs>> {
        self.env
            .init_args
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Access the per-VM persistent-term store.
    ///
    /// Test code uses this to call `dreamvm_persistent_term::diag_get` and
    /// `dreamvm_persistent_term::reset_for_test` without going through the interpreter.
    pub fn persistent_term_table(&self) -> &PtTable {
        &self.env.persistent_term_table
    }

    /// Publish the host's dynamic node mode through OTP's persistent-term key.
    ///
    /// `erts_internal:dynamic_node_name/{0,1}` are preloaded BEAM functions.
    /// Host startup and shutdown use this same key instead of a second flag.
    ///
    /// # Errors
    ///
    /// Returns `AtomAdmission` when the key atoms cannot be interned, or
    /// the key construction and persistent-term publication failure.
    pub fn set_dynamic_node_name_key(&self, enabled: bool) -> Result<(), DynamicNodeNameKeyError> {
        let module = self
            .atom_table()
            .intern("erts_internal")
            .map_err(|_| DynamicNodeNameKeyError::AtomAdmission)?;
        let name = self
            .atom_table()
            .intern("dynamic_node_name")
            .map_err(|_| DynamicNodeNameKeyError::AtomAdmission)?;
        let build_key = || {
            self.kernel
                .state()
                .term_domain_lease()
                .build_trap_return_tuple2_atoms(&module, &name)
                .map_err(|_| DynamicNodeNameKeyError::KeyBuild)?
                .into_owned()
                .map_err(|_| DynamicNodeNameKeyError::KeyBuild)
        };
        if enabled {
            self.persistent_term_table()
                .put(
                    build_key()?,
                    OwnedTerm::portable_atom(erly_symbols::Atom::known("true")),
                )
                .map_err(|_| DynamicNodeNameKeyError::Put)
        } else {
            let current = self
                .persistent_term_table()
                .lookup(build_key()?)
                .map_err(|_| DynamicNodeNameKeyError::Lookup)?;
            // The pinned BEAM body retains an explicitly stored `false` and
            // erases the key only when its getter observes a non-false value.
            if current.as_ref().is_none_or(|value| {
                value
                    .as_portable_atom()
                    .is_some_and(|atom| atom.as_str() == "false")
            }) {
                return Ok(());
            }
            self.persistent_term_table()
                .erase(build_key()?)
                .map(|_| ())
                .map_err(|_| DynamicNodeNameKeyError::Erase)
        }
    }

    /// Publish the boot-resolved encoding before starting the standard I/O servers.
    ///
    /// The BEAM servers read this canonical persistent-term key when they start.
    ///
    /// # Errors
    /// Returns an atom, tuple construction, or persistent-term publication failure.
    pub fn set_stdio_default_encoding_key(
        &self,
        encoding: dreamvm_resources::vm_settings::StdioEncoding,
    ) -> Result<(), StdioDefaultEncodingKeyError> {
        let module = self
            .atom_table()
            .intern("dreamvm_user_io")
            .map_err(|_| StdioDefaultEncodingKeyError::AtomAdmission)?;
        let name = self
            .atom_table()
            .intern("encoding")
            .map_err(|_| StdioDefaultEncodingKeyError::AtomAdmission)?;
        let key = self
            .kernel
            .state()
            .term_domain_lease()
            .build_trap_return_tuple2_atoms(&module, &name)
            .map_err(|_| StdioDefaultEncodingKeyError::KeyBuild)?
            .into_owned()
            .map_err(|_| StdioDefaultEncodingKeyError::KeyBuild)?;
        let value = OwnedTerm::portable_atom(erly_symbols::Atom::known(match encoding {
            dreamvm_resources::vm_settings::StdioEncoding::Latin1 => "latin1",
            dreamvm_resources::vm_settings::StdioEncoding::Unicode => "unicode",
        }));
        self.persistent_term_table()
            .put_if_changed(key, value)
            .map(|_| ())
            .map_err(|failure| {
                let (key, value, rejection) = failure.into_parts();
                // Publication has released the store lock. Retire each rejected
                // owner independently so a first incident cannot skip the second.
                for owner in [key, value] {
                    if let Err(incident) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(owner)))
                    {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                }
                StdioDefaultEncodingKeyError::Publication { rejection }
            })
    }

    /// Access the runtime code search path.
    ///
    /// The daemon/`Vm` boot path sets this from the resolved code-path
    /// precedence (`-pa` / `-pz` / `ERL_LIBS` / `dream.toml [code]` / `.boot {path}`) so
    /// on-demand loads can resolve `<module>.beam` on disk. The `code:*` BIFs
    /// (`get_path`, `add_path*`) also operate on it.
    pub fn code_path_mut(&self) -> RwLockWriteGuard<'_, CodePath> {
        self.env
            .code_path
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Read-only access to the runtime code search path.
    pub fn code_path(&self) -> RwLockReadGuard<'_, CodePath> {
        self.env
            .code_path
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Supply the canonical virtual-file reader to the VM-local file service.
    ///
    /// The service resolves an exact pathname at open admission and retains
    /// only its immutable bytes in the ordinary device. This reader shares
    /// the same code-path owner used by loaded code and archive lookup.
    #[doc(hidden)]
    pub fn selected_loader_file_source(&self) -> dreamvm_process::SelectedLoaderFileSource {
        let code_path = Arc::clone(&self.env.code_path);
        dreamvm_process::SelectedLoaderFileSource::new(
            Arc::from([]),
            move |path| {
                code_path
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .read_loader_virtual_file(path)
            },
            |_| None,
        )
    }

    /// Locked access to the runtime code-server registry.
    ///
    /// Runtime observations may borrow through the guard. Initial VM assembly
    /// also uses it to publish the callable record before the new scheduler is
    /// exposed to execution.
    pub fn code_server(&self) -> MutexGuard<'_, CodeServer> {
        self.env
            .code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// VM-local Rustler resource-finalizer domain.
    #[doc(hidden)]
    pub fn native_resource_domain(&self) -> Arc<dreamvm_resources::NativeResourceDomain> {
        Arc::clone(&self.native_resource_domain)
    }

    fn drain_native_resource_finalizers(&mut self) -> usize {
        let domain = &self.native_resource_domain;
        if !domain.has_pending_finalizers() {
            return 0;
        }
        let mut callback_env = SchedulerResourceCallbackEnv {
            kernel: &mut self.kernel,
            _scope: std::marker::PhantomData,
        };
        domain.drain_finalizers(&mut callback_env, NATIVE_RESOURCE_FINALIZER_BATCH)
    }

    /// This scheduler's one-based identity.
    ///
    /// This is the source of truth for
    /// `erlang:system_info(scheduler_id)`.
    pub fn scheduler_id(&self) -> SchedulerId {
        self.id
    }

    /// The current online-scheduler count (`erlang:system_info(schedulers_online)`),
    /// the mutable cell `erlang:system_flag(schedulers_online, M)` writes.
    ///
    /// Boots equal to the fixed total (`schedulers_online == schedulers`); a
    /// `system_flag(schedulers_online, M)` reduces or raises it within
    /// `1..=schedulers`. The count is an observable topology and future-placement
    /// input; pinned owners still run complete local slots. Clamped to `>= 1`
    /// (the primary is always online).
    pub fn online_scheduler_count(&self) -> usize {
        self.env
            .vm_registries
            .online_schedulers
            .load(std::sync::atomic::Ordering::Relaxed)
            .max(1)
    }

    /// Whether this scheduler has any runnable process on its run queue.
    ///
    /// The public view of eligible Store run-lane membership. Bound processes
    /// whose scheduler is offline remain queued but cannot start a slice. In the selected
    /// profile it also remains true while bounded native continuation or
    /// HostOp-cutoff work owns the next scheduler turn.
    pub fn has_runnable_work(&self) -> bool {
        let runnable = self
            .kernel
            .has_online_runnable_resident(self.online_scheduler_count())
            || self.has_runnable_on_load_terminal_effect();

        runnable || self.selected_native_continuation_pending()
    }

    /// Whether this scheduler is currently online per `schedulers_online`.
    ///
    /// Schedulers `1..=schedulers_online` admit ordinary process execution.
    /// An offline physical owner drains control and timers, transfers unbound
    /// BEAM residents to an online owner, and suspends explicitly bound
    /// residents until their home returns online. Already accepted lifecycle
    /// settlement can finish without running new opcodes. The primary
    /// (`id == 1`) is always online (`online >= 1`).
    pub fn is_online(&self) -> bool {
        (self.id.get() as usize) <= self.online_scheduler_count()
    }

    /// Activate the complete hidden native-entry inventory for this VM.
    ///
    /// Grouping by canonical module gives every native MFA one stable function
    /// entry while retaining no per-call raw module. Each portable image passes
    /// through the exact CodeServer reservation, term-lease preparation, and
    /// private direct completion sequence before the immutable Environment
    /// catalog becomes visible.
    fn install_native_entry_catalog(&mut self) {
        let inventory = self.env.bifs.native_mfa_inventory();
        let mut grouped = std::collections::BTreeMap::<erly_symbols::Atom, Vec<Mfa>>::new();
        for mfa in inventory {
            grouped.entry(mfa.module.clone()).or_default().push(mfa);
        }

        let entry_count = grouped.values().map(Vec::len).sum();
        let mut activated_entries = Vec::with_capacity(entry_count);
        for (module_name, mfas) in grouped {
            let portable = Arc::new(
                DreamModule::native_entry_module(&module_name, mfas.clone())
                    .expect("the canonical native inventory builds one portable module"),
            );
            #[cfg(not(target_pointer_width = "64"))]
            let activated = self
                .env
                .code_server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .activate_default_direct(portable)
                .expect("the fixed native-entry module activates in its VM");
            #[cfg(target_pointer_width = "64")]
            let activated = self.activate_hidden_module(portable);
            for mfa in mfas {
                let entry_ip = activated
                    .module()
                    .resolve_function(&mfa.function, mfa.arity)
                    .expect("the grouped native module contains every inventory entry");
                activated_entries.push((mfa, Arc::clone(&activated), entry_ip));
            }
        }

        self.env.install_native_entries(activated_entries);
    }

    /// Reserve, activate, and privately complete one hidden portable module.
    #[cfg(target_pointer_width = "64")]
    fn activate_hidden_module(
        &mut self,
        module: Arc<DreamModule>,
    ) -> Arc<ActivatedExecutionModule> {
        let info = module.loaded_info();
        let mut claim = {
            let mut code_server = self
                .env
                .code_server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            code_server
                .reserve_module_activation(module, info, None)
                .unwrap_or_else(|error| {
                    panic!("hidden module activation reservation failed: {error}")
                })
        };

        if let Err(prepare_error) =
            claim.prepare_activation(self.kernel.state().term_domain_lease())
        {
            let abort = {
                let mut code_server = self
                    .env
                    .code_server
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                code_server.abort_module_activation(&mut claim)
            };
            drop(claim);
            if let Err(abort_error) = abort {
                panic!(
                    "hidden module activation failed ({prepare_error}) and its exact abort was rejected: {abort_error}"
                );
            }
            panic!("hidden module activation failed: {prepare_error}");
        }

        let candidate = claim
            .into_prepared()
            .expect("a prepared hidden module claim is allocation-complete");
        let completed = {
            let mut code_server = self
                .env
                .code_server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            code_server.complete_activated_direct(candidate)
        };
        completed.unwrap_or_else(|rejection| {
            panic!(
                "the exact hidden module activation must complete: {}",
                rejection.error()
            )
        })
    }

    /// Clone the original VM-wide numeric Port allocator.
    #[doc(hidden)]
    #[must_use]
    pub fn port_id_generator(&self) -> dreamvm_port::PortIdGenerator {
        self.io.port_table.id_generator()
    }

    /// Access the port table for opening ports.
    ///
    /// Callers that open ports (e.g. `erlang:open_port/2` BIF) receive a
    /// `&mut PortTable` here. The scheduler is the sole owner and closes
    /// ports automatically when their owner process exits.
    pub fn port_table_mut(&mut self) -> &mut PortTable {
        &mut self.io.port_table
    }

    /// Stage a complete portable batch without publishing callable current or
    /// scheduler dispatch state.
    #[cfg(not(target_pointer_width = "64"))]
    fn stage_portable_module_batch(
        &mut self,
        modules: Vec<Arc<DreamModule>>,
    ) -> Result<Vec<StagedModuleToken>, PortableModuleBatchActivationError> {
        let mut candidates = Vec::new();
        candidates
            .try_reserve_exact(modules.len())
            .map_err(|_| PortableModuleBatchActivationError::Storage)?;
        for module in modules {
            let info = module.loaded_info();
            candidates.push((module, info, None));
        }
        self.env
            .code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .stage_modules_atomically(candidates)
            .map_err(|source| PortableModuleBatchActivationError::Staging { source })
    }

    /// Stage a complete selected portable batch without publishing callable
    /// current or scheduler dispatch state.
    #[cfg(target_pointer_width = "64")]
    fn stage_portable_module_batch(
        &mut self,
        modules: Vec<Arc<DreamModule>>,
    ) -> Result<Vec<StagedModuleToken>, PortableModuleBatchActivationError> {
        let mut candidates = Vec::new();
        candidates
            .try_reserve_exact(modules.len())
            .map_err(|_| PortableModuleBatchActivationError::Storage)?;
        for module in modules {
            let info = module.loaded_info();
            candidates.push((module, info, None));
        }

        let claim = self
            .env
            .code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .reserve_module_activation_batch(candidates)
            .map_err(
                |rejection| PortableModuleBatchActivationError::BatchReservation {
                    source: rejection.failure().clone(),
                },
            )?;
        let activated = match claim.prepare_all(self.kernel.state().term_domain_lease()) {
            Ok(activated) => activated,
            Err(rejection) => {
                let (preparation, mut batch) = rejection.into_failure_and_batch();
                let abort = self
                    .env
                    .code_server
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .abort_module_activation_batch(&mut batch);
                drop(batch);
                return match abort {
                    Ok(()) => Err(PortableModuleBatchActivationError::BatchPreparation {
                        source: preparation,
                    }),
                    Err(abort) => Err(PortableModuleBatchActivationError::BatchPreparationAbort {
                        preparation,
                        abort,
                    }),
                };
            }
        };
        let staged = self
            .env
            .code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .stage_activated_batch(activated.into_prepared());
        staged.map_err(
            |rejection| PortableModuleBatchActivationError::BatchCompletion {
                source: rejection.error().clone(),
            },
        )
    }

    /// Activate and publish one complete portable scheduler-seed batch.
    ///
    /// Every portable owner is consumed as preactivation input. Strict import
    /// and exact-VM validation cover the full activated cohort. Callable
    /// current and the dispatch successor are both prepared before the
    /// allocation-free joined commit publishes them with the same exact
    /// owners. The returned snapshot is the snapshot installed by that commit,
    /// so callers cannot execute through a parallel table.
    #[doc(hidden)]
    pub fn activate_portable_module_batch(
        &mut self,
        modules: Vec<Arc<DreamModule>>,
    ) -> Result<ModuleDispatchSnapshot, PortableModuleBatchActivationError> {
        let _accounting = self
            .env
            .vm_registries
            .memory_accounting
            .context(dreamvm_alloc::AllocationCategory::Code)
            .enter();
        for (position, module) in modules.iter().enumerate() {
            if modules[..position]
                .iter()
                .any(|earlier| earlier.module_name() == module.module_name())
            {
                return Err(PortableModuleBatchActivationError::DuplicateModule {
                    module: module.module_name().clone(),
                });
            }
        }

        if modules.is_empty() {
            return Ok(self.acquire_current_dispatch_snapshot());
        }

        let permission = {
            let server = self
                .env
                .code_server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match server.try_code_permission(dreamvm_code_server::CodePermissionPurpose::Mutation) {
                dreamvm_code_server::CodePermissionAdmission::Acquired(permission) => permission,
                dreamvm_code_server::CodePermissionAdmission::Busy(retry) => {
                    return Err(PortableModuleBatchActivationError::PermissionBusy {
                        retry: PortableModuleBatchPermissionRetry { modules, retry },
                    });
                }
                dreamvm_code_server::CodePermissionAdmission::Closed => {
                    return Err(PortableModuleBatchActivationError::CodeClosed);
                }
            }
        };
        let mut pending = Vec::new();
        pending
            .try_reserve_exact(modules.len())
            .map_err(|_| PortableModuleBatchActivationError::Storage)?;
        let mut tokens = self.stage_portable_module_batch(modules)?;
        let mut server = self
            .env
            .code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let instrumented = self.env.vm_registries.debugger_line_breakpoints_enabled();
        let coverage_mode = self.env.vm_registries.coverage_mode();
        for token in &tokens {
            let pending_owner = server
                .acquire_pending_for_on_load(token)
                .expect("the exact staged portable token retains its pending owner");
            pending_owner.set_line_breakpoint_instrumented(instrumented);
            pending_owner.configure_coverage_mode(coverage_mode);
            pending.push(pending_owner);
        }

        if let Err(error) = pending.iter().try_for_each(|module| {
            self.validate_module_vm(module)?;
            self.validate_module_registration(module)?;
            Ok::<(), SchedulerModuleRegistrationError>(())
        }) {
            for token in tokens {
                server
                    .abort_staged_module(token)
                    .expect("prepublication validation retains every exact staged token");
            }
            drop(server);
            drop(pending);
            return Err(error.into());
        }

        let link_publication = server.suspend_call_link_admission();
        let prepared_callable = server
            .prepare_staged_modules_for_publication(&permission, &mut tokens)
            .map_err(|source| PortableModuleBatchActivationError::CallablePublication { source })?;
        let prepared_registration =
            match self.env.modules.prepare_registration_batch(&pending, true) {
                Ok(prepared) => prepared,
                Err(crate::module_registry::ModuleRegistrationBatchPreparationError::Foreign(
                    error,
                )) => {
                    drop(prepared_callable);
                    drop(server);
                    drop(pending);
                    return Err(SchedulerModuleRegistrationError::from(error).into());
                }
                Err(crate::module_registry::ModuleRegistrationBatchPreparationError::Storage) => {
                    drop(prepared_callable);
                    drop(server);
                    drop(pending);
                    return Err(PortableModuleBatchActivationError::Storage);
                }
            };

        let _ = prepared_callable.commit_and_seal();
        for pending_owner in &pending {
            let current = server
                .current_module(pending_owner.module().module_name())
                .expect("the joined CodeServer commit installs every staged portable owner");
            assert!(
                std::ptr::eq(pending_owner.as_ref(), current),
                "the callable and dispatch publications retain one exact owner",
            );
        }
        let (snapshot, trace_retirement) = prepared_registration.commit();
        drop(link_publication);
        drop(server);
        trace_retirement
            .retire()
            .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
        Ok(snapshot.dispatch)
    }

    /// Lower and publish the complete boot-time ERTS preloaded cohort.
    ///
    /// This method is intentionally narrower than an eager `ensure_loaded`
    /// surface. The CLI supplies the validated, sorted ERTS source cohort
    /// before any BEAM process exists. The scheduler lowers every member with
    /// its exact frozen BIF table before mutating the code server, marks every
    /// name preloaded and sticky, then delegates to the ordinary joined batch
    /// transaction so callable current and dispatch retain identical owners.
    /// No loaded filename is supplied, so code queries retain the atom
    /// `preloaded` rather than exposing the host or archive source path.
    ///
    /// # Errors
    ///
    /// Returns the exact lowering, preloaded-registration, or joined batch
    /// activation failure. Runtime setup treats every failure as fatal before
    /// admitting BEAM execution.
    #[doc(hidden)]
    pub fn activate_preloaded_module_batch(
        &mut self,
        modules: Vec<dreamvm_loader::ModuleRepr>,
    ) -> Result<ModuleDispatchSnapshot, PreloadedModuleBatchActivationError> {
        let _accounting = self
            .env
            .vm_registries
            .memory_accounting
            .context(dreamvm_alloc::AllocationCategory::Code)
            .enter();
        for (position, module) in modules.iter().enumerate() {
            if modules[..position]
                .iter()
                .any(|earlier| earlier.name == module.name)
            {
                return Err(PortableModuleBatchActivationError::DuplicateModule {
                    module: module.name.clone(),
                }
                .into());
            }
        }
        let mut portable = Vec::new();
        portable
            .try_reserve_exact(modules.len())
            .map_err(|_| PortableModuleBatchActivationError::Storage)?;
        for mut module in modules {
            // The core already admits the full pinned helper for bare BEAM
            // callers. The trusted ERTS boot cohort retains that exact current
            // executable; an unrelated replacement still uses ordinary code
            // version and preloaded-module validation below.
            if module.name.as_str() == "erts_internal" {
                let server = self
                    .env
                    .code_server
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if server
                    .current_module(&module.name)
                    .is_some_and(|current| current.module().loaded_info().md5 == module.md5)
                {
                    continue;
                }
            }
            // OTP's make_preload strips the Line chunk from the executable
            // ERTS cohort. Installed ebin files still contain it; preserve the
            // preloaded execution origin rather than their disk line metadata.
            module.line_table = None;
            // Parsing already resolved ordinary line markers into instruction
            // locations. Withdraw those derived coordinates from the same
            // preloaded source before lowering rebuilds its executable map.
            for function in &mut module.functions {
                for instruction in &mut function.instructions {
                    instruction.location = None;
                }
            }
            let module_name = module.name.clone();
            let module =
                dreamvm_ir::lower(&module, self.env.bifs.bif_table.as_ref()).map_err(|source| {
                    PreloadedModuleBatchActivationError::Lower {
                        module: module_name,
                        source,
                    }
                })?;
            portable.push(Arc::new(module));
        }

        {
            let mut server = self
                .env
                .code_server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for module in &portable {
                let module_name = module.module_name().clone();
                server
                    .register_preloaded(module_name.clone())
                    .map_err(|retry| PreloadedModuleBatchActivationError::Registration {
                        module: module_name,
                        retry,
                    })?;
            }
        }

        self.activate_portable_module_batch(portable)
            .map_err(PreloadedModuleBatchActivationError::from)
    }

    /// Activate and publish one portable module, returning its registry owner.
    ///
    /// This single-module convenience entry delegates to the same atomic batch
    /// transaction used by facade assembly. The returned owner comes from the
    /// exact committed dispatch snapshot and is never raw preactivation input.
    #[doc(hidden)]
    pub fn activate_portable_module(
        &mut self,
        module: Arc<DreamModule>,
    ) -> Result<Arc<ActivatedExecutionModule>, PortableModuleBatchActivationError> {
        let _accounting = self
            .env
            .vm_registries
            .memory_accounting
            .context(dreamvm_alloc::AllocationCategory::Code)
            .enter();
        let portable_name = module.module_name().clone();
        let snapshot = self.activate_portable_module_batch(vec![module])?;
        let name = self
            .env
            .atom_table
            .existing(portable_name.as_str())
            .expect("portable activation admits the canonical module atom");
        Ok(snapshot
            .get(&name)
            .expect("the committed single-module batch appears in its registry snapshot")
            .clone())
    }

    /// Activate, commit, and publish the complete embedded support batch.
    fn install_initial_support_modules(&mut self, modules: Vec<Arc<DreamModule>>) {
        // Bare BEAM runtimes use the same real ERTS helper as CLI boot.
        self.env
            .code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .register_preloaded(erly_symbols::Atom::known("erts_internal"))
            .expect("initial ERTS helper registration has no competing activation");
        self.activate_portable_module_batch(modules)
            .unwrap_or_else(|error| panic!("embedded support publication rejected: {error}"));
    }

    /// Publish one already activated callable generation into dispatch.
    ///
    /// The CodeServer activation transaction must already own and commit this
    /// exact generation. Transactional runtime loading uses the private mirror
    /// path when the successful code-index flip already published ETF state.
    ///
    /// Strict native-import validation runs before the dispatch and ETF
    /// mirrors publish it.
    pub fn register_module(&mut self, module: Arc<ActivatedExecutionModule>) {
        if let Err(error) = self.try_register_module(module) {
            tracing::error!(error = %error, "module registration rejected");
        }
    }

    /// Register an activated module after revalidating this VM's linked imports.
    /// Strict mode returns structured context and leaves dispatch unchanged.
    ///
    /// # Errors
    ///
    /// Returns [`SchedulerModuleRegistrationError::StrictImport`], wrapping
    /// [`dreamvm_nif::imports::StrictImportViolation`], when this VM runs with
    /// strict native-import validation on (the default) and `module`'s exports
    /// leave one or more Rust-native imports linked against it without a
    /// matching `module:function/arity`; the dispatch table is not swapped.
    /// With strict validation off, a native-import violation is logged rather
    /// than returned. [`Self::register_module`] logs a rejection for its
    /// infallible caller.
    pub fn try_register_module(
        &mut self,
        module: Arc<ActivatedExecutionModule>,
    ) -> Result<(), SchedulerModuleRegistrationError> {
        self.validate_module_vm(&module)?;
        self.validate_module_registration(&module)?;
        self.publish_module_registration(module, true)?;
        Ok(())
    }

    fn validate_module_vm(
        &self,
        activated: &ActivatedExecutionModule,
    ) -> Result<(), crate::module_registry::ForeignDispatchModule> {
        activated
            .belongs_to_vm(self.vm_identity_domain())
            .then_some(())
            .ok_or_else(|| crate::module_registry::ForeignDispatchModule {
                module: activated.module().module_name().clone(),
            })
    }

    fn validate_module_registration(
        &self,
        activated: &ActivatedExecutionModule,
    ) -> Result<(), dreamvm_nif::imports::StrictImportViolation> {
        let module = activated.module();
        let module_name = module.module_name().as_str();
        let missing =
            self.env
                .native_imports
                .validate_module_reload(module_name, |_, function, arity| {
                    if module
                        .metadata
                        .exports
                        .iter()
                        .any(|(export, export_arity)| {
                            module
                                .atom(*export)
                                .expect("an export belongs to its module atom image")
                                .as_str()
                                == function
                                && *export_arity == arity
                        })
                    {
                        dreamvm_nif::imports::ImportTargetStatus::Ok
                    } else {
                        dreamvm_nif::imports::ImportTargetStatus::MissingExport
                    }
                })?;
        if !missing.is_empty() {
            let targets = missing
                .iter()
                .map(|reg| format!("{}:{}/{}", reg.module, reg.function, reg.arity))
                .collect::<Vec<_>>()
                .join(", ");
            tracing::warn!(
                module = module_name,
                targets,
                "loaded module breaks native imports"
            );
        }
        Ok(())
    }

    fn publish_module_registration(
        &self,
        module: Arc<ActivatedExecutionModule>,
        publish_etf_entries: bool,
    ) -> Result<(), crate::module_registry::ForeignDispatchModule> {
        self.env.modules.register(module, publish_etf_entries)?;
        Ok(())
    }

    #[cfg(test)]
    fn publish_module_registration_batch(
        &self,
        modules: Vec<Arc<ActivatedExecutionModule>>,
    ) -> Result<(), SchedulerModuleRegistrationError> {
        for module in &modules {
            self.validate_module_vm(module)?;
            self.validate_module_registration(module)?;
        }
        self.env.modules.register_batch(modules, true)?;
        Ok(())
    }

    /// Drop `module` from the cross-module dispatch table (mirror of
    /// [`Self::register_module`]).
    ///
    /// Code-service deletion publishes directly through the registry. Explicit
    /// scheduler callers use this method to remove the same current view while
    /// already acquired snapshots and live frames retain their exact owners.
    pub fn unregister_module(&mut self, module: &AtomIndex) {
        self.env.modules.remove(module);
    }

    /// Acquire the exact current execution owner for one dispatchable module.
    #[doc(hidden)]
    pub fn acquire_current_dispatch_module(
        &self,
        module: &AtomIndex,
    ) -> Option<Arc<ActivatedExecutionModule>> {
        self.env.modules.acquire_current_dispatch(module)
    }

    fn acquire_current_dispatch_snapshot(&self) -> ModuleDispatchSnapshot {
        self.env
            .modules
            .acquire_current_dispatch_snapshot()
            .dispatch
    }

    /// Whether the named module is currently dispatchable.
    pub fn is_module_dispatchable(&self, module: &AtomIndex) -> bool {
        self.env.modules.contains(module)
    }

    /// Observe one current module without acquiring execution authority.
    pub fn observe_current_module<R>(
        &self,
        module: &AtomIndex,
        observe: impl FnOnce(Option<&DreamModule>) -> R,
    ) -> R {
        self.env.modules.observe_current(module, observe)
    }

    /// Refresh line breakpoint instrumentation across activated modules to match
    /// the current VM registry state.
    pub fn refresh_activated_debugger_instrumentation(&self) {
        let instrumented = self.env.vm_registries.debugger_line_breakpoints_enabled();
        for module in self
            .env
            .modules
            .acquire_current_dispatch_snapshot()
            .dispatch
            .values()
        {
            module.set_line_breakpoint_instrumented(instrumented);
        }
        self.env
            .code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .refresh_activated_debugger_instrumentation(instrumented);
    }

    /// Refresh coverage mode across activated modules to match
    /// the current VM registry state.
    pub fn refresh_activated_coverage_mode(&self) {
        let mode = self.env.vm_registries.coverage_mode();
        for module in self
            .env
            .modules
            .acquire_current_dispatch_snapshot()
            .dispatch
            .values()
        {
            module.configure_coverage_mode(mode);
        }
        self.env
            .code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .refresh_activated_coverage_mode(mode);
    }

    /// Report whether `module:function/arity` is currently callable.
    ///
    /// `Some(true)` means the target is a native BIF or an exported function in
    /// a loaded module. `Some(false)` means the module is loaded but does not
    /// export the target. `None` means the module has not been loaded yet.
    ///
    /// This is the read-only composition seam used by boot-time native-import
    /// validation. It deliberately follows the scheduler's complete dispatch
    /// surface rather than consulting only the bytecode module table: an import
    /// of `erlang:self/0`, `ets:lookup/2`, or another native target is callable
    /// even though no ordinary `DreamModule` owns that implementation.
    pub fn export_status(&self, module: &str, function: &str, arity: u32) -> Option<bool> {
        let module_atom = erly_symbols::Atom::from_utf8(module.as_bytes()).ok()?;
        let function_atom = erly_symbols::Atom::from_utf8(function.as_bytes()).ok()?;
        if self
            .env
            .native_entry(&module_atom, &function_atom, arity)
            .is_some()
        {
            return Some(true);
        }

        let module_index = self.env.atom_table.existing(module);
        if let Some(exported) = module_index.and_then(|module_index| {
            self.observe_current_module(&module_index, |image| {
                image.map(|image| {
                    if image.metadata.exports.is_empty() {
                        image.functions.iter().any(|f| {
                            image
                                .atom(f.name)
                                .is_some_and(|name| name.as_str() == function && f.arity == arity)
                        })
                    } else {
                        image.metadata.exports.iter().any(|(f, a)| {
                            image
                                .atom(*f)
                                .is_some_and(|name| name.as_str() == function && *a == arity)
                        })
                    }
                })
            })
        }) {
            return Some(exported);
        }

        self.code_server().is_loaded(&module_atom).then_some(false)
    }

    /// Render a one-line-per-process snapshot of every live process in the
    /// scheduler: `pid=N [name=...] status=... module=... ip=N mbox=N`.
    ///
    /// Iter 36 wedge diagnostic: when [`BootExecutor::run`] hits the
    /// "run queue drained while target still alive" path, the previous
    /// error gave no information about *why* every process parked. With
    /// this snapshot the wedge reason names each parked process by pid,
    /// status (Running / Waiting / ...), current module, IP, and mailbox
    /// depth -- enough to grep the disasm and find the parked instruction.
    ///
    /// The module shown is the **currently-executing** module
    /// (`process.dispatch_module`), not necessarily the process's original
    /// entry module. The
    /// lazy `process.module` snapshot is the entry module only and was
    /// misleading on wedge paths after a process entered another module.
    ///
    /// Registered names from `ProcessState` are shown when present so
    /// `logger_server`, `code_server`, `kernel_sup` etc. are named without
    /// having to grep the disasm.
    ///
    /// The scheduler's internal placeholder pid has no BEAM task by design and
    /// is flagged
    /// `[internal-placeholder]` rather than shown as `Runnable module=<no-task>`,
    /// which read as "stuck runnable process" but is the placeholder's
    /// permanent state.
    ///
    /// `kind` names the execution owner, not just "does this resident hold a
    /// task": `native` for a Rust host, `fiber` for a native coroutine,
    /// `placeholder` for the internal helper, `task` for a BEAM process. Only
    /// the last of those is supposed to own an interpreter task, so
    /// `kind=task module=<no-task>` now means a genuine anomaly instead of
    /// being how every non-BEAM process rendered. A process with no task falls
    /// back to its initial call, which for a native host is
    /// `dreamvm_native:<type>/0` and therefore says WHICH host is parked.
    ///
    /// `mbox` counts FOLDED messages only, so two classes of pending work are
    /// reported alongside it and would otherwise be invisible: `sigs` for
    /// queued signals (`InboxEntry::Signal`, which `Inbox::message_len`
    /// excludes and `Inbox::peek_all` skips) and `staged` for messages still in
    /// the cross-scheduler staging buffer. Both are omitted when zero, so a
    /// bare `mbox=0` is an honest "nothing pending" rather than an unmeasured
    /// one -- a wedge report that says a process has nothing to do while it
    /// holds an unprocessed exit signal sends the reader after the wrong
    /// waiter.
    ///
    /// The caller must hold the stopped scheduler exclusively. Resident facts
    /// become owned values before task rendering begins, so the live
    /// diagnostic never joins raw resident and execution authority.
    /// Resident facts use the existing scalar-only
    /// [`dreamvm_bif_traits::ProcessSummary`]. The snapshot reports exact queue
    /// depth and
    /// pending-work counts but does not detach arbitrary message graphs merely
    /// for a terminal diagnostic.
    ///
    /// Resident and Task snapshots are by-pid scans, cost O(n_processes), and
    /// are only emitted on the wedge path.
    pub fn render_process_snapshot(&mut self) -> String {
        use std::fmt::Write;
        let mut out = String::from("live processes:\n");
        // Execution-owner facts, captured before the resident bind takes the
        // table's mutable borrow. A process whose owner is a Rust host or a
        // native fiber has no BEAM task by construction; without these sets the
        // renderer's only question is "is there a task?" and every such process
        // is reported as a BEAM process whose module went missing.
        let native_host_pids = self.kernel.rust_host_pids();
        let fiber_pids = self.kernel.fiber_pids();
        let mut snapshots = self.kernel.with_resident_ops(|residents| {
            residents
                .resident_pids()
                .into_iter()
                .map(|listed_pid| {
                    let resident_pid = residents.resident_pid(&listed_pid);
                    let name = resident_pid
                        .as_ref()
                        .and_then(|pid| residents.name_of_pid(pid))
                        .map(|name| name.atom().as_str().to_owned());
                    // The resident observation reports the FOLDED mailbox only:
                    // `Inbox::message_len` excludes `InboxEntry::Signal` and
                    // `Inbox::peek_all` skips them, and neither sees the
                    // cross-scheduler staging buffer. The summary carries both,
                    // so a wedge on a process holding pending work never
                    // renders as an idle process with an empty mailbox.
                    let summary = residents.process_summary(&listed_pid);
                    let pending_signals = summary
                        .as_ref()
                        .map_or(0, |summary| summary.pending_signal_count);
                    let pending_messages = summary
                        .as_ref()
                        .map_or(0, |summary| summary.pending_message_count);

                    let (status, mailbox_len, messages, initial_call) =
                        summary.as_ref().map_or_else(
                            || ("<gone>", 0, Vec::<String>::new(), None),
                            |snapshot| {
                                (
                                    wedge_status_name(snapshot.status),
                                    snapshot.message_queue_len,
                                    Vec::new(),
                                    snapshot.initial_call.as_ref().map(
                                        |(module, function, arity)| {
                                            (
                                                module.as_str().to_owned(),
                                                function.as_str().to_owned(),
                                                *arity,
                                            )
                                        },
                                    ),
                                )
                            },
                        );
                    ProcessSnapshotRow {
                        listed_pid,
                        resident_pid,
                        name,
                        status,
                        mailbox_len,
                        messages,
                        initial_call,
                        pending_signals,
                        staged_messages: pending_messages.saturating_sub(mailbox_len),
                    }
                })
                .collect::<Vec<_>>()
        });
        // Deterministic order so a wedge reproduction reads the same way
        // across runs.
        snapshots.sort_by_key(|row| row.listed_pid.id());
        let runtime_helper_pid = &self.runtime_helper_pid;
        for ProcessSnapshotRow {
            listed_pid: pid,
            resident_pid,
            name,
            status: status_str,
            mailbox_len,
            messages,
            initial_call,
            pending_signals,
            staged_messages,
        } in snapshots
        {
            let owner = resident_pid.as_ref().map_or(ExecutionOwner::Beam, |pid| {
                if native_host_pids.contains(pid) {
                    ExecutionOwner::NativeHost
                } else if fiber_pids.contains(pid) {
                    ExecutionOwner::Fiber
                } else {
                    ExecutionOwner::Beam
                }
            });
            let (module_name, ip, kind) = match resident_pid
                .as_ref()
                .filter(|_| owner == ExecutionOwner::Beam)
                .and_then(|pid| {
                    self.kernel
                        .with_beam_task(pid, |task| {
                            let owner = task.interp.current_dispatch_activated_module();
                            let module_name = match owner {
                                Some(owner) => {
                                    let module = owner.module();
                                    let name = owner.atom(module.name)?.atom().as_str();
                                    match module.function_at_ip(task.interp.ip) {
                                        Some(func) => format!(
                                            "{name}:{}/{}",
                                            owner.atom(func.name)?.atom().as_str(),
                                            func.arity
                                        ),
                                        None => name.to_owned(),
                                    }
                                }
                                None => "<no-module>".to_string(),
                            };
                            Some((module_name, task.interp.ip, "task"))
                        })
                        .flatten()
                }) {
                Some(location) => location,
                None => {
                    // No BEAM task. That is a DEFECT only for a process whose
                    // execution owner is supposed to be the interpreter; for a
                    // Rust host, a native fiber, and the scheduler's own
                    // placeholder it is the normal shape, and reporting it as
                    // `kind=task module=<no-task>` invented a missing module
                    // that was never there. Name the real owner, and fall back
                    // to the initial call -- for a native host that is
                    // `dreamvm_native:<type>/0`, which says WHICH host.
                    let label = initial_call.as_ref().map_or_else(
                        || "<no-task>".to_string(),
                        |(module, function, arity)| format!("{module}:{function}/{arity}"),
                    );
                    match owner {
                        ExecutionOwner::NativeHost => (label, 0, "native"),
                        ExecutionOwner::Fiber => (label, 0, "fiber"),
                        ExecutionOwner::Beam if pid == *runtime_helper_pid => {
                            ("<internal-placeholder>".to_string(), 0, "placeholder")
                        }
                        ExecutionOwner::Beam => (label, 0, "task"),
                    }
                }
            };
            // `mbox` counts FOLDED messages. Two other classes of pending work
            // are invisible to it, and a wedge report that omits them tells the
            // reader this process has nothing to do when it does: queued
            // signals (`InboxEntry::Signal`, which `message_len` excludes and
            // `peek_all` skips) and messages still in the cross-scheduler
            // staging buffer. Both are elided when zero, so their absence is
            // the honest "nothing pending" rather than "not measured".
            let pending = match (pending_signals, staged_messages) {
                (0, 0) => String::new(),
                (sigs, 0) => format!(" sigs={sigs}"),
                (0, staged) => format!(" staged={staged}"),
                (sigs, staged) => format!(" sigs={sigs} staged={staged}"),
            };
            let _ = match name {
                Some(n) => writeln!(
                    out,
                    "  pid={pid_id} name={n} kind={kind} status={status_str} module={module_name} ip={ip} mbox={mailbox_len}{pending}",
                    pid_id = pid.id()
                ),
                None => writeln!(
                    out,
                    "  pid={pid_id} kind={kind} status={status_str} module={module_name} ip={ip} mbox={mailbox_len}{pending}",
                    pid_id = pid.id()
                ),
            };
            // The caller chain, nearest frame first. Which function parked is
            // rarely the whole answer -- `gen_server:loop/7` is the same park
            // for every server on the node, and only its callers say which
            // request it is serving. Capped so a deep recursion cannot bury the
            // rest of the snapshot.
            if let Some(callers) = resident_pid
                .as_ref()
                .filter(|_| owner == ExecutionOwner::Beam)
                .and_then(|pid| self.kernel.with_beam_task(pid, Self::render_caller_frames))
                && !callers.is_empty()
            {
                let _ = writeln!(out, "      callers={callers}");
            }
            // Preview mailbox contents: a parked process with an
            // unmatched message tells us *why* it's parked (selective
            // receive whose mailbox holds a `{'EXIT', ...}` from a
            // crashed link means the link partner died). Cap each
            // rendered term so a giant state record doesn't blow the
            // panic message length out.
            if mailbox_len > 0 {
                for (i, msg) in messages.into_iter().enumerate() {
                    let rendered = msg;
                    // Cap at 2KB per message: long enough for a 6-8 frame
                    // stacktrace with `[{ip, N}]` slots; short enough that
                    // a panic body with a few wedged processes stays
                    // readable.
                    let preview = if rendered.len() > 2048 {
                        format!(
                            "{}...<{} bytes truncated>",
                            &rendered[..2048],
                            rendered.len() - 2048
                        )
                    } else {
                        rendered
                    };
                    let _ = writeln!(out, "      msg[{i}]={preview}");
                }
            }
        }
        out
    }

    /// The caller chain of one parked task, nearest frame first, as
    /// `module:function/arity` entries separated by ` <- `.
    ///
    /// Frames carry a return IP and, for a cross-module call, the module that
    /// owns it; an intra-module frame inherits the module of the nearest frame
    /// below it, which is how the dispatch loop itself resolves a `Return`.
    fn render_caller_frames(task: &crate::task::Task) -> String {
        /// Enough frames to identify the request a generic server is serving
        /// without letting a deep recursion bury the rest of the snapshot.
        const MAX_FRAMES: usize = 8;
        let mut module = task.interp.current_dispatch_activated_module();
        let mut frames = Vec::new();
        if task.interp.frozen_native_integer_bank_pending() {
            match task
                .pending_native_execution
                .as_ref()
                .and_then(|control| control.frozen_parent_frames(&task.interp, MAX_FRAMES))
            {
                Some((native, active)) => {
                    frames = native;
                    if active > MAX_FRAMES {
                        frames.push("...".to_owned());
                        return frames.join(" <- ");
                    }
                }
                None => frames.push("<unavailable-native-frames>".to_owned()),
            }
        }
        for control in &task.parked_native_callers {
            if let Some((native, active)) =
                control.frozen_parent_frames_at(&task.interp, None, MAX_FRAMES - frames.len())
            {
                let remaining = MAX_FRAMES - frames.len();
                frames.extend(native);
                if active > remaining {
                    frames.push("...".to_owned());
                    return frames.join(" <- ");
                }
                break;
            }
        }
        for (index, frame) in task.interp.call_stack.iter().enumerate().rev() {
            if frames.len() == MAX_FRAMES {
                frames.push("...".to_owned());
                break;
            }
            if frame.return_activated_module().is_some() {
                module = frame.return_activated_module();
            }
            let Some(owner) = module else {
                frames.push("<no-module>".to_owned());
                continue;
            };
            let portable = owner.module();
            let Some(name) = owner.atom(portable.name).map(|atom| atom.atom().as_str()) else {
                frames.push("<invalid-module-atom>".to_owned());
                continue;
            };
            frames.push(match portable.function_at_ip(frame.return_ip) {
                Some(func) => match owner.atom(func.name) {
                    Some(function) => {
                        format!("{name}:{}/{}", function.atom().as_str(), func.arity)
                    }
                    None => "<invalid-function-atom>".to_owned(),
                },
                None => name.to_owned(),
            });
            for control in &task.parked_native_callers {
                if let Some((native, active)) = control.frozen_parent_frames_at(
                    &task.interp,
                    Some(index),
                    MAX_FRAMES.saturating_sub(frames.len()),
                ) {
                    let remaining = MAX_FRAMES.saturating_sub(frames.len());
                    frames.extend(native);
                    if active > remaining {
                        frames.push("...".to_owned());
                        return frames.join(" <- ");
                    }
                    break;
                }
            }
        }
        frames.join(" <- ")
    }

    /// Whether any process is parked on an in-flight blocking-I/O BIF trap (K1).
    ///
    /// The node drive loop consults this to distinguish a genuinely idle node
    /// (all processes parked, nothing pending -> block on the next event) from
    /// one merely awaiting async I/O (a trap in flight -> keep interleaving
    /// reductions with the tokio reactor so the trap result is drained promptly).
    ///
    /// Identified by `TrapWaiting` status AND a non-`None` `pending_trap` field.
    /// O(n_processes) but called once per idle drive loop iteration, not per
    /// process slot.
    pub fn has_pending_traps(&self) -> bool {
        let mut parked = false;
        self.kernel.visit_residents(|process| {
            parked |=
                process.status == ProcessStatus::TrapWaiting && process.pending_trap.is_some();
        });
        parked
    }

    /// Whether a parked trap is currently eligible for a scheduler poll.
    ///
    /// Ordinary async traps remain published while their future is pending.
    /// Fibers are different: after one readiness check they leave the
    /// publication set until a mailbox or timer event can satisfy their park.
    /// Drive loops use this method for their busy/idle decision so an idle
    /// fiber does not prevent the scheduler from parking. Use
    /// [`Self::has_pending_traps`] when the question is whether any trap exists,
    /// irrespective of current readiness.
    pub fn has_pollable_traps(&self) -> bool {
        self.kernel.has_pending_trap_candidates()
    }

    /// How long until the nearest VM timer or original clock correction check.
    ///
    /// `Some(Duration::ZERO)` prevents an external wait when work is due.
    /// With an enabled virtual clock, only explicit VM timers contribute:
    /// real host correction checks cannot advance or repeatedly wake frozen
    /// test time. `None` then means no VM timer is armed.
    ///
    /// This reads the scheduler's original owners between slots, independently
    /// of the clock installed for another VM on the calling thread.
    ///
    /// # Panics
    /// Panics if an established VM's qualified clock cannot be observed.
    pub fn time_until_next_timer(&mut self) -> Option<Duration> {
        let virtual_clock = &self.env.vm_registries.virtual_clock;
        let clock = &self.env.vm_registries.clock;
        let timer = self.kernel.next_scheduler_deadline().map(|deadline| {
            let monotonic_ns = if virtual_clock.is_enabled() {
                virtual_clock.mono_ns()
            } else {
                clock
                    .observe()
                    .expect("an established VM retains its qualified clock")
                    .monotonic_ns
            };
            let now = u64::try_from(monotonic_ns.max(0) / 1_000_000).unwrap_or(u64::MAX);
            Duration::from_millis(deadline.saturating_sub(now))
        });
        let clock_work = self.kernel.has_beam_tasks()
            || !self
                .env
                .vm_registries
                .clock_monitors
                .lock()
                .entries()
                .is_empty();
        let correction = (!virtual_clock.is_enabled() && clock_work).then(|| {
            clock
                .time_until_update()
                .expect("an established VM retains its correction deadline")
        });
        match (timer, correction) {
            (Some(timer), Some(correction)) => Some(timer.min(correction)),
            (timer, None) => timer,
            (None, correction) => correction,
        }
    }

    /// Borrow this scheduler's per-type timing and reduction ledger for native
    /// driver work.
    ///
    /// A diagnostic read seam. Empty when no native driver is installed.
    /// `dreamvm:native_info` projects these measurements to BEAM code.
    pub fn drive_ledger(&self) -> &crate::drive_ledger::DriveLedger {
        &self.drive_ledger
    }

    /// Snapshot this scheduler's ordinary running-process GC root composition.
    ///
    /// Counters are scheduler-local plain integers. Runtime owners merge
    /// sibling snapshots only after joining or otherwise stopping every worker.
    /// Hibernate and taskless collections belong to separate collection paths
    /// and are intentionally excluded.
    #[cfg(feature = "test-observability")]
    pub fn running_process_gc_root_observation(
        &self,
    ) -> crate::gc_root_observation::RunningProcessGcRootSnapshot {
        self.gc_root_observation.snapshot()
    }

    /// Take and reset this stopped scheduler's running-process GC root counters.
    #[cfg(feature = "test-observability")]
    pub fn take_running_process_gc_root_observation(
        &mut self,
    ) -> crate::gc_root_observation::RunningProcessGcRootSnapshot {
        self.gc_root_observation.take()
    }

    /// Snapshot this stopped scheduler's work counters.
    ///
    /// Counters are scheduler-local plain integers. Runtime owners merge
    /// sibling snapshots only after joining or otherwise stopping every worker.
    #[cfg(feature = "test-observability")]
    pub fn scheduler_work_observation(&self) -> crate::work_observation::SchedulerWorkSnapshot {
        self.work_observation.snapshot()
    }

    /// Take and reset this stopped scheduler's work counters.
    #[cfg(feature = "test-observability")]
    pub fn take_scheduler_work_observation(
        &mut self,
    ) -> crate::work_observation::SchedulerWorkSnapshot {
        self.work_observation.take()
    }

    /// Snapshot this stopped scheduler's physical authority-boundary work.
    ///
    /// This combines scheduler-owned routing and register-boundary counters
    /// with the Store-owned run-lane membership authority.
    #[cfg(feature = "test-observability")]
    pub fn scheduler_authority_observation(
        &self,
    ) -> crate::authority_observation::SchedulerAuthoritySnapshot {
        let mut snapshot = self.authority_observation.snapshot();
        snapshot.merge_wake_membership(self.kernel.resident_wake_observation());
        snapshot
    }

    /// Take and reset this stopped scheduler's physical authority counters.
    #[cfg(feature = "test-observability")]
    pub fn take_scheduler_authority_observation(
        &mut self,
    ) -> crate::authority_observation::SchedulerAuthoritySnapshot {
        let mut snapshot = self.authority_observation.take();
        snapshot.merge_wake_membership(self.kernel.take_resident_wake_observation());
        snapshot
    }

    /// Snapshot the stopped resident owner's lookup, activity, and wake posts.
    #[cfg(feature = "test-observability")]
    pub fn process_authority_observation(
        &self,
    ) -> dreamvm_process::authority_observation::ProcessAuthoritySnapshot {
        self.kernel.resident_authority_observation()
    }

    /// Take and reset the stopped resident owner's physical authority counters.
    #[cfg(feature = "test-observability")]
    pub fn take_process_authority_observation(
        &mut self,
    ) -> dreamvm_process::authority_observation::ProcessAuthoritySnapshot {
        self.kernel.take_resident_authority_observation()
    }

    /// Snapshot this stopped scheduler's message-path counters.
    #[cfg(feature = "test-observability")]
    pub fn message_observation(&self) -> dreamvm_process::message_observation::MessageSnapshot {
        self.kernel.resident_message_observation()
    }

    /// Snapshot shared source activity advances after every sibling stops.
    ///
    /// The tracker includes resident and host-operation routes. Read it
    /// once at the VM boundary and do not merge one snapshot per scheduler.
    #[cfg(feature = "test-observability")]
    pub fn cross_scheduler_activity_observation(
        &self,
    ) -> Option<dreamvm_resources::cross_sched::CrossSchedulerActivitySnapshot> {
        self.kernel.state().cross_scheduler_activity_observation()
    }

    /// Take shared source activity advances after every sibling stops.
    #[cfg(feature = "test-observability")]
    pub fn take_cross_scheduler_activity_observation(
        &self,
    ) -> Option<dreamvm_resources::cross_sched::CrossSchedulerActivitySnapshot> {
        self.kernel
            .state()
            .take_cross_scheduler_activity_observation()
    }

    /// Snapshot the VM-shared static-placement override after every sibling stops.
    ///
    /// The directory is shared, so read this once at the VM boundary. Do not
    /// merge one snapshot per scheduler.
    #[cfg(feature = "test-observability")]
    pub fn migration_override_observation(
        &self,
    ) -> dreamvm_resources::cross_sched::MigrationOverrideSnapshot {
        self.env.migration_override.observation()
    }

    /// Take and reset the VM-shared override counters after every sibling stops.
    #[cfg(feature = "test-observability")]
    pub fn take_migration_override_observation(
        &self,
    ) -> dreamvm_resources::cross_sched::MigrationOverrideSnapshot {
        self.env.migration_override.take_observation()
    }

    /// Clone the VM-local explicit code-service observer.
    ///
    /// Runtime owners retain this handle until every scheduler and service
    /// worker has stopped, then consume one shared snapshot rather than one
    /// snapshot per scheduler.
    #[cfg(feature = "test-observability")]
    pub fn code_service_observation(
        &self,
    ) -> Arc<dreamvm_interp::code_service_observation::CodeServiceObservation> {
        Arc::clone(&self.env.code_service_observation)
    }

    /// Borrow the VM services that do not require resident authority.
    #[doc(hidden)]
    pub fn process_services(&self) -> &dreamvm_process::ProcessServices {
        &self.kernel.services
    }

    /// Count the VM's live aliases without exposing resident state.
    ///
    /// The host runtime samples this scalar while proving quiescence and
    /// cancellation cleanup. It is the BEAM scheduler counterpart of the
    /// native-only kernel observation with the same name.
    #[doc(hidden)]
    #[must_use]
    pub fn channel_alias_count_for_runtime_observation(&self) -> usize {
        self.kernel.channel_alias_count_for_runtime_observation()
    }

    /// Take one immutable mailbox message through its exact resident heap scope.
    #[cfg(any(test, feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_take_mailbox_message(
        &mut self,
        pid: &DreamPid,
    ) -> Result<
        Option<dreamvm_term::OwnedTerm>,
        crate::process_kernel::SelectedFileDeviceMailboxTakeFailure,
    > {
        self.claim_test_resident_home();
        self.kernel.test_take_mailbox_message(pid)
    }

    /// Run one storage-independent resident operation for an integration test.
    ///
    /// This is test instrumentation, not runtime resident authority. The
    /// callback is the same scoped [`dreamvm_process::ResidentOps`] binding
    /// used by production consumers, so no backend, resident body, task, or
    /// queue borrow can escape the call.
    #[doc(hidden)]
    pub fn test_with_resident_ops<R>(
        &mut self,
        run: impl for<'scope, 'owner> FnOnce(&mut dreamvm_process::ResidentOps<'scope, 'owner>) -> R,
    ) -> R {
        self.claim_test_resident_home();
        self.kernel.with_resident_ops(run)
    }

    /// Claim the current thread before compiled test instrumentation mutates
    /// the resident graph. Tests may assemble and move an unclaimed scheduler,
    /// but their first resident operation commits it to the operating thread
    /// just like a production run entry.
    fn claim_test_resident_home(&mut self) {
        self.kernel
            .claim_resident_home()
            .expect("test resident operations run on the scheduler home thread");
    }

    /// Inspect one resident's process state for an integration test.
    ///
    /// The higher-ranked callback cannot return a borrow. It sees only the
    /// [`dreamvm_process::Process`], never its execution payload or queue
    /// membership.
    #[doc(hidden)]
    pub fn test_with_resident<R>(
        &self,
        pid: &DreamPid,
        inspect: impl for<'scope> FnOnce(&'scope dreamvm_process::Process) -> R,
    ) -> Option<R> {
        self.kernel.with_resident(pid, inspect)
    }

    /// Observe one live Rust host under its exact owner-scoped heap loan.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_with_rust_host_term_scope<R>(
        &mut self,
        pid: &DreamPid,
        inspect: impl for<'scope> FnOnce(
            &'scope dreamvm_process::Process,
            &mut dreamvm_gc::ProcessTermScope<'scope>,
        ) -> R,
    ) -> Option<R> {
        self.claim_test_resident_home();
        self.kernel.test_with_rust_host_term_scope(pid, inspect)
    }

    /// Make the scheduler end the slot after every yielded BIF slice on this
    /// thread, so a test observes a parked continuation between slices.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_surrender_slot_per_yielded_slice(&self, on: bool) {
        crate::run_loop::set_surrender_slot_per_yielded_slice(on);
    }

    /// Count the successful PID route resolutions this VM's directory has served.
    ///
    /// A scalar test projection: two readings bracket the lookups one workload
    /// costs, whatever scheduler performed them.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_route_resolutions(&self) -> u64 {
        self.kernel
            .state()
            .pid_directory_handle()
            .lifecycle_observation()
            .lookup_pin_acquisitions()
    }

    /// Count directory generation lookups, including unsuccessful observations.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_generation_reads(&self) -> u64 {
        self.kernel
            .state()
            .pid_directory_handle()
            .lifecycle_observation()
            .generation_reads()
    }

    /// Observe whether one selected BEAM task retains a resident yielding BIF.
    ///
    /// This scalar test projection exposes neither the interpreter nor task
    /// authority.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_has_resident_yielding_bif(&self, pid: &DreamPid) -> bool {
        self.kernel.test_has_resident_yielding_bif(pid)
    }

    /// Count exact direct yield completions for one PID within a test scope.
    ///
    /// Construction yields are excluded. The thread-local scalar observation
    /// clears on return or unwind and exposes no task or term authority.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_observe_direct_yields<R>(pid: &DreamPid, action: impl FnOnce() -> R) -> (R, usize) {
        crate::run_loop::direct_yield_observation::observe(pid, action)
    }

    /// Observe whether one selected BEAM task retains a completed return.
    ///
    /// This scalar test projection exposes no task or value authority.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_has_completed_return(&self, pid: &DreamPid) -> bool {
        self.kernel.test_has_completed_return(pid)
    }

    /// Submit a major collection through the selected system-task protocol.
    ///
    /// The request identifier is imported by the destination, and the actual
    /// requester receives the ordinary tagged completion message.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_request_major_gc(
        &mut self,
        target: &DreamPid,
        requester: &DreamPid,
        request_id: i64,
    ) -> bool {
        self.claim_test_resident_home();
        self.kernel
            .test_request_major_gc(target, requester, request_id)
    }

    /// Submit a minor collection through the selected system-task protocol.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_request_minor_gc(
        &mut self,
        target: &DreamPid,
        requester: &DreamPid,
        request_id: i64,
    ) -> bool {
        self.claim_test_resident_home();
        self.kernel.test_request_gc(
            target,
            requester,
            request_id,
            dreamvm_process::GcRequest::Minor,
        )
    }

    /// Publish an owned test message through selected destination ingress.
    ///
    /// This uses a system-message source and preserves the receiver's current
    /// sequential-trace token without manufacturing a sending process.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_deliver_owned_message(&mut self, target: &DreamPid, payload: OwnedTerm) -> bool {
        self.claim_test_resident_home();
        self.kernel.test_deliver_owned_message(target, payload)
    }

    /// Observe the exact retained trace-pattern request's source detach.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_trace_pattern_detach_installed(&self, pid: &DreamPid) -> bool {
        self.kernel.test_trace_pattern_detach_installed(pid)
    }

    /// Project selected process-exit trace messages without exporting terms.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_selected_exit_trace_observations(
        &mut self,
        pid: &DreamPid,
    ) -> Vec<SelectedExitTraceObservation> {
        self.claim_test_resident_home();
        self.kernel.selected_exit_trace_observations(pid)
    }

    /// Mutate non-scheduling process state for an integration test.
    ///
    /// The store verifies that status and priority still imply the original
    /// membership. Tests that intentionally change either must use
    /// [`Self::test_with_resident_mut_rescheduled`].
    #[doc(hidden)]
    pub fn test_with_resident_mut_preserving_membership<R>(
        &mut self,
        pid: &DreamPid,
        update: impl for<'scope> FnOnce(&'scope mut dreamvm_process::Process) -> R,
    ) -> Option<R> {
        self.claim_test_resident_home();
        self.kernel.with_resident_mut(pid, update)
    }

    /// Set one resident's save-calls depth without exposing Task authority.
    ///
    /// This test instrument changes only process tracing state, so it preserves
    /// the resident's run-lane membership.
    #[doc(hidden)]
    pub fn test_set_save_calls_depth(&mut self, pid: &DreamPid, depth: Option<usize>) -> bool {
        self.claim_test_resident_home();
        self.kernel
            .with_resident_mut(pid, |process| process.flags.save_calls_depth = depth)
            .is_some()
    }

    /// Mutate process state and derive its resulting membership for a test.
    ///
    /// This remains a scoped Process-only projection. The resident store
    /// restores the exact body to the lane or parked state implied by the
    /// status left by `update`.
    #[doc(hidden)]
    pub fn test_with_resident_mut_rescheduled<R>(
        &mut self,
        pid: &DreamPid,
        update: impl for<'scope> FnOnce(&'scope mut dreamvm_process::Process) -> R,
    ) -> Option<R> {
        self.claim_test_resident_home();
        self.kernel.with_rescheduled_resident_mut(pid, update)
    }

    /// Admit one parked taskless resident for an integration-test fixture.
    #[doc(hidden)]
    pub fn test_admit_resident(&mut self, opts: SpawnOpts) -> DreamPid {
        self.kernel.spawn_resident(opts)
    }

    /// Try to admit one parked taskless resident for a limit test.
    #[doc(hidden)]
    pub fn try_test_admit_resident(
        &mut self,
        opts: SpawnOpts,
    ) -> Result<DreamPid, dreamvm_process::SpawnLimitError> {
        self.kernel.try_spawn_resident(opts)
    }

    /// Whether this scheduler owns the exact resident named by `pid`.
    #[doc(hidden)]
    pub fn test_contains_resident(&self, pid: &DreamPid) -> bool {
        self.kernel.contains_resident(pid)
    }

    /// Snapshot the resident pids owned by this scheduler for a test.
    #[doc(hidden)]
    pub fn test_resident_pids(&self) -> Vec<DreamPid> {
        self.kernel.resident_pids()
    }

    /// Count every resident owned by this scheduler for a test.
    #[doc(hidden)]
    pub fn test_resident_count(&self) -> usize {
        self.kernel.resident_count()
    }

    /// Begin one real actor turn with a test-selected reduction allowance.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_begin_beam_turn_with_allowance(&mut self, pid: &DreamPid, allowance: i32) -> bool {
        assert!(allowance > dreamvm_interp::LatencyPolicy::SLOT_BUDGET);
        self.claim_test_resident_home();
        let metrics = Arc::clone(&self.env.vm_registries.runtime_metrics);
        self.kernel
            .with_beam_task_mut(pid, |task| {
                task.reduction_accounting
                    .begin_turn(&mut task.interp, &metrics);
                task.interp.fcalls = allowance;
            })
            .is_some()
    }

    /// Inspect the actor's current original source and remaining reductions.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_beam_source_and_allowance(
        &self,
        pid: &DreamPid,
    ) -> Option<(dreamvm_ir::InstructionSource, i32)> {
        self.kernel
            .with_beam_task(pid, |task| {
                let module = task
                    .interp
                    .current_dispatch_activated_module()
                    .unwrap_or(task.module.as_ref())
                    .module();
                let function = module.function_at_ip(task.interp.ip)?;
                Some((
                    dreamvm_ir::InstructionSource {
                        function: dreamvm_ir::FunctionSourceIdentity {
                            module: module.semantic_identity(),
                            entry: function.entry,
                        },
                        offset: dreamvm_ir::InstructionOffset::new(task.interp.ip),
                    },
                    task.interp.fcalls,
                ))
            })
            .flatten()
    }

    /// Read the exact resident receive timer through its original timer owner.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_receive_timer_remaining(&self, pid: &DreamPid) -> Option<(usize, Duration)> {
        let (reference, ip) = self.kernel.with_resident(pid, |process| {
            Some((process.receive_timer.clone()?, process.receive_timeout_ip?))
        })??;
        let now = u64::try_from(self.env.vm_registries.virtual_clock.mono_ns().max(0) / 1_000_000)
            .unwrap_or(u64::MAX);
        let remaining = self.kernel.state().timers().read(&reference, now)?;
        Some((ip, Duration::from_millis(remaining)))
    }

    /// Expire due process timers through the production state owner for a test.
    #[doc(hidden)]
    pub fn test_expire_timers(&mut self, now: u64) -> usize {
        self.claim_test_resident_home();
        self.kernel.expire_timers(now)
    }

    /// Arm one resident receive timer through the production owner operation.
    #[doc(hidden)]
    pub fn test_arm_receive_timer(&mut self, pid: &DreamPid, deadline: u64, resume_ip: usize) {
        self.claim_test_resident_home();
        self.kernel.arm_receive_timer(pid, deadline, resume_ip);
    }

    /// Admit one parentless BEAM resident in its published PendingSpawn phase.
    ///
    /// This test instrument uses the production boundary admission and returns
    /// no process-state or resident-store authority.
    #[doc(hidden)]
    pub fn test_admit_pending_beam(
        &mut self,
        opts: SpawnOpts,
        intent: dreamvm_process::SpawnIntent,
    ) -> Result<DreamPid, dreamvm_process::SpawnLimitError> {
        self.kernel.test_admit_pending_beam(opts, intent)
    }

    /// Resolve one immutable route observation for an integration test.
    ///
    /// The owned observation may become stale immediately and cannot mutate
    /// the shared PID directory.
    #[doc(hidden)]
    pub fn test_resolve_resident_route(
        &self,
        pid: &DreamPid,
    ) -> Result<dreamvm_process::ResolvedPidRoute, dreamvm_process::PidMigrationError> {
        self.kernel.test_resolve_resident_route(pid)
    }

    /// Qualify the original native-fiber send receipt before wire admission.
    #[doc(hidden)]
    pub fn selected_dist_fiber_receipt_matches(
        &self,
        pid: &DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        receipt: &dreamvm_term::Ref,
    ) -> bool {
        self.kernel
            .selected_dist_fiber_receipt_matches(pid, generation, receipt)
    }

    /// Copy the directory generation of one currently published resident.
    ///
    /// This scalar test observation remains available in a single-scheduler
    /// fixture where cross-scheduler route resolution is intentionally absent.
    #[doc(hidden)]
    pub fn test_resident_generation(
        &self,
        pid: &DreamPid,
    ) -> Option<dreamvm_process::DirectoryGeneration> {
        self.kernel.test_resident_generation(pid)
    }

    /// Fail the next selected owner-exit monitor-tag reservation before its
    /// resident close is published.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_force_next_selected_owner_exit_monitor_tag_reservation_failure(&self) {
        self.kernel
            .test_force_next_selected_owner_exit_monitor_tag_reservation_failure();
    }

    /// Whether the current scheduler thread still holds the injected failure.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    #[must_use]
    pub fn test_selected_owner_exit_monitor_tag_reservation_failure_pending(&self) -> bool {
        self.kernel
            .test_selected_owner_exit_monitor_tag_reservation_failure_pending()
    }

    /// Install one channel alias in this scheduler owner's alias registry.
    ///
    /// This test instrument consumes the owned sender and exposes neither the
    /// shared registry nor resident-state authority.
    #[doc(hidden)]
    pub fn test_insert_channel_alias(
        &mut self,
        alias: DreamRef,
        sender: dreamvm_process::CompletionSender,
    ) -> bool {
        self.kernel.state_mut().insert_channel_alias(alias, sender)
    }

    /// Remove one exact channel alias from this scheduler owner's registry.
    ///
    /// Returning the owned sender preserves the production cancellation and
    /// remote-demonitor cleanup performed by `ProcessState` without lending
    /// the registry itself.
    #[doc(hidden)]
    pub fn test_take_channel_alias(
        &mut self,
        alias: &DreamRef,
    ) -> Option<dreamvm_process::CompletionSender> {
        self.kernel.state_mut().take_channel_alias(alias)
    }

    /// Route one owned typed signal through the production sibling router.
    ///
    /// This test instrument exposes the routing result, not the outbox or PID
    /// directory that selected it.
    #[doc(hidden)]
    pub fn test_try_route_cross_sched(&self, signal: CrossSchedSignal) -> bool {
        self.kernel.try_route_cross_sched(signal)
    }

    /// Bind one owned child-spawn lane to an exact resident generation.
    ///
    /// The resulting capability revalidates its retained generation on every
    /// send. This test instrument exposes neither the directory nor the local
    /// key used to construct that capability.
    #[doc(hidden)]
    pub fn test_child_spawner_for(&self, parent: &DreamPid) -> Option<ResidentChildSpawner> {
        let parent = self.kernel.resident_pid(parent)?;
        let parent_key = dreamvm_process::LocalPidKey::validated(
            self.kernel.state().identity_domain(),
            &parent,
        )?;
        let directory = self.kernel.state().pid_directory_handle();
        let generation = directory.directory_generation(&parent)?;
        Some(ResidentChildSpawner::new(
            self.kernel.spawn_child_sender(),
            parent,
            parent_key,
            generation,
            directory,
        ))
    }

    /// Drain the exact published trap-candidate index once for a test.
    ///
    /// This delegates to the production owner operation and returns only its
    /// owned PID batch, preserving the one-shot publication semantics.
    #[doc(hidden)]
    pub fn test_take_pending_trap_pids(&mut self) -> Vec<DreamPid> {
        self.claim_test_resident_home();
        self.kernel.pids_with_pending_traps()
    }

    /// Whether a real selected BEAM trap retains its exact direct ProcessBIF
    /// continuation while parked.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    #[must_use]
    pub fn test_has_parked_direct_process_bif_trap(&self, pid: &DreamPid) -> bool {
        self.kernel.test_has_parked_direct_process_bif_trap(pid)
    }

    /// Observe only the original imported introspection request root.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_has_resident_introspect_source(&self, pid: &DreamPid) -> bool {
        self.kernel.test_has_resident_introspect_source(pid)
    }

    /// Observe the root count, remaining reductions, and parked materializer
    /// of one callback-complete counters terminal.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_selected_once_terminal_observation(
        &mut self,
        pid: &DreamPid,
    ) -> Option<(usize, i32, bool)> {
        self.claim_test_resident_home();
        self.kernel.test_selected_once_terminal_observation(pid)
    }

    /// Observe the rooted offender retained by a map-size badmap retry.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_selected_map_size_badmap_observation(
        &mut self,
        pid: &DreamPid,
    ) -> Option<(usize, bool)> {
        self.claim_test_resident_home();
        self.kernel.test_selected_map_size_badmap_observation(pid)
    }

    /// Observe an exact activated function's ordinary receive park.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_at_receive_boundary(
        &self,
        pid: &DreamPid,
        module: &str,
        function: &str,
        arity: u32,
    ) -> bool {
        self.kernel
            .test_at_receive_boundary(pid, module, function, arity)
    }

    /// Observe the real query helper with its unmatched messages retained.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_at_process_info_receive_boundary(&self, pid: &DreamPid) -> bool {
        self.kernel.test_at_process_info_receive_boundary(pid)
    }

    /// Observe the original private process-info owner wait and logical allowance.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_at_process_info_owner_query_boundary(&self, pid: &DreamPid) -> bool {
        self.kernel.test_at_process_info_owner_query_boundary(pid)
    }

    /// Retire one queued process-info probe before its target owner can read it.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_discard_process_info_probe_query(&mut self) -> bool {
        self.claim_test_resident_home();
        self.kernel.test_discard_process_info_probe_query()
    }

    /// Observe only the original private process-info query's logical allowance.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_process_info_probe_allowance(&self, pid: &DreamPid) -> Option<(i64, bool)> {
        self.kernel.test_process_info_probe_allowance(pid)
    }

    /// Observe the frozen process-info result, remaining allowance and open turn.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_process_info_probe_frozen_result(
        &self,
        pid: &DreamPid,
    ) -> Option<(OwnedTerm, i64, bool)> {
        self.kernel.test_process_info_probe_frozen_result(pid)
    }

    /// Refuse one original frozen process-info result before caller installation.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_refuse_process_info_probe_install_once(&mut self) {
        self.claim_test_resident_home();
        ProcessKernel::test_refuse_process_info_probe_install_once();
    }

    /// Observe only scalar heap state for one selected resident.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_selected_process_heap_observation(
        &mut self,
        pid: &DreamPid,
    ) -> Option<dreamvm_process::ProcessHeapObservation> {
        self.claim_test_resident_home();
        self.kernel.test_selected_process_heap_observation(pid)
    }

    /// Inspect the first active frozen native parent without projecting a term.
    /// The execution Task remains seated in its original resident owner.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_frozen_native_integer_parent_word(
        &self,
        pid: &DreamPid,
    ) -> Option<dreamvm_term::ExecutionWord> {
        self.kernel
            .with_beam_task(pid, |task| {
                task.interp.test_frozen_native_integer_parent_word()
            })
            .flatten()
    }

    /// Observe the frozen current Y0 and its exact frame extent in a test.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_frozen_native_integer_current_y0(
        &self,
        pid: &DreamPid,
    ) -> Option<(u16, u8, usize, dreamvm_term::ExecutionWord)> {
        self.kernel
            .with_beam_task(pid, |task| {
                task.interp.test_frozen_native_integer_current_y0()
            })
            .flatten()
    }

    /// Observe whether the resident retains a frozen native frame bank.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_frozen_native_integer_bank_pending(&self, pid: &DreamPid) -> bool {
        self.kernel
            .with_beam_task(pid, |task| task.interp.frozen_native_integer_bank_pending())
            .unwrap_or(false)
    }

    /// Inspect actual pending and frame-attached native banks without a view.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_retained_native_integer_banks(
        &self,
        pid: &DreamPid,
    ) -> Option<(usize, usize, usize, Option<dreamvm_term::ExecutionWord>)> {
        self.kernel
            .with_beam_task(pid, |task| task.interp.test_retained_native_integer_banks())
    }

    /// Exercise the installed trace/code barrier before native reentry.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_trace_code_barrier(&self) {
        self.kernel
            .state()
            .trace_code_barrier()
            .expect("the selected scheduler installs its trace barrier")();
    }

    /// Make the next committed RegionSet-replacing process term build report
    /// an old-owner retirement incident.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_arm_process_region_term_build_retirement_incident(&mut self) {
        self.claim_test_resident_home();
        dreamvm_gc::test_arm_process_region_term_build_retirement_incident();
    }

    /// Refuse the next valid direct-port call before it arms continuation
    /// credit.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_arm_direct_port_call_refusal(&mut self) {
        self.claim_test_resident_home();
        dreamvm_interp::test_arm_direct_port_call_refusal();
    }

    /// Take selected resident-build retirement reports on this test thread.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_take_selected_resident_build_retirement_reports() -> usize {
        crate::process_kernel::ProcessKernel::test_take_selected_resident_build_retirement_reports()
    }

    /// Force one callback-complete counters terminal to repark before
    /// destination settlement.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_force_selected_once_terminal_settlement_retry_after(&mut self, skips: u8) {
        self.claim_test_resident_home();
        ProcessKernel::test_force_selected_once_terminal_settlement_retry_after(skips);
    }

    /// Refuse one fully prepared map-size badmap terminal before publication.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_force_next_map_size_badmap_prepublication_refusal(&mut self) {
        self.claim_test_resident_home();
        ProcessKernel::test_force_next_map_size_badmap_prepublication_refusal();
    }

    /// Take map-size badmap settlement attempts on this test thread.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_take_map_size_badmap_attempts() -> usize {
        ProcessKernel::test_take_map_size_badmap_attempts()
    }

    /// Refuse one fully prepared crypto private-NIF error before publication.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_force_next_crypto_hash_nif_error_refusal(&mut self) {
        self.claim_test_resident_home();
        ProcessKernel::test_force_next_crypto_hash_nif_error_refusal();
    }

    /// Take crypto private-NIF error destination attempts on this test thread.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_take_crypto_hash_nif_error_attempts() -> usize {
        ProcessKernel::test_take_crypto_hash_nif_error_attempts()
    }

    /// Refuse one fully prepared selected `prim_file:list_dir/1` terminal
    /// before warning or return publication.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_force_next_prim_file_list_dir_prepublication_refusal(&mut self) {
        self.claim_test_resident_home();
        ProcessKernel::test_force_next_prim_file_list_dir_prepublication_refusal();
    }

    /// Take list-directory destination attempts and committed warnings from
    /// the current scheduler test thread.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_take_prim_file_list_dir_resume_observation(&mut self) -> (usize, usize) {
        self.claim_test_resident_home();
        ProcessKernel::test_take_prim_file_list_dir_resume_observation()
    }

    /// Refuse one fully prepared selected mailbox-await terminal before its
    /// receive trace, mailbox removal, cleanup, or return publication.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_force_next_selected_mailbox_await_prepublication_refusal(&mut self) {
        self.claim_test_resident_home();
        ProcessKernel::test_force_next_selected_mailbox_await_prepublication_refusal();
    }

    /// Take selected mailbox-await terminal attempts and committed returns
    /// from the current scheduler test thread.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_take_selected_mailbox_await_terminal_observation(&mut self) -> (usize, usize) {
        self.claim_test_resident_home();
        ProcessKernel::test_take_selected_mailbox_await_terminal_observation()
    }

    /// Observe the selected node-up retry cursor, retained FIFO depth, and
    /// whether the named Rust host incorrectly acquired an Action.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_selected_nodeup_rust_host_retry_observation(
        &self,
        target: &DreamPid,
    ) -> (
        Option<(erly_symbols::NodeName, Option<DreamPid>)>,
        usize,
        bool,
    ) {
        let pending = self
            .io
            .pending_selected_nodeup
            .as_ref()
            .map(|pending| (pending.node.clone(), pending.net_kernel.clone()));
        (
            pending,
            self.io.dist_inbox_rx.depth(),
            self.kernel.test_resident_has_pending_action(target),
        )
    }

    /// Exercise the lower recovering trap-seat transaction without arming an
    /// interpreter continuation. Real fixture tests cover the paired lane.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_install_pending_direct_process_bif_trap(
        &mut self,
        pid: &DreamPid,
        future: dreamvm_process::TrapFuture,
    ) -> Result<(), dreamvm_process::TrapFuture> {
        self.claim_test_resident_home();
        self.kernel
            .test_install_pending_direct_process_bif_trap(pid, future)
    }

    /// Borrow resident-independent process state during stopped scheduler-set
    /// assembly.
    pub(crate) fn process_state(&self) -> &dreamvm_process::ProcessState {
        self.kernel.state()
    }

    /// Mutably borrow resident-independent process state during stopped
    /// scheduler-set assembly.
    pub(crate) fn process_state_mut(&mut self) -> &mut dreamvm_process::ProcessState {
        self.kernel.state_mut()
    }

    /// Publish selected arrival-cell routes without eagerly installing ingress.
    pub(crate) fn publish_initial_resident_routes(&mut self, home: usize) {
        let directory = self.kernel.state.pid_directory_handle();
        for (pid, generation) in self.kernel.residents.stopped_resident_routes() {
            let mut resident_route = self
                .kernel
                .residents
                .install_initial_route(&pid, generation, home)
                .expect("scheduler assembly updates the same exact resident route");
            directory
                .prepare_initial_route(resident_route.generation_claim_mut(), home)
                .expect("scheduler assembly preflights one exact directory route")
                .publish();
            resident_route.commit();
        }
    }

    pub(crate) fn resident_pids(&self) -> Vec<DreamPid> {
        self.kernel.resident_pids()
    }

    pub(crate) fn has_trap_waiting_resident(&self) -> bool {
        self.kernel.has_trap_waiting_resident()
    }

    pub(crate) fn sibling_may_compute_for(&self, pid: &DreamPid) -> bool {
        self.kernel.state().has_cross_sched_outbox() && self.kernel.contains_resident(pid)
    }

    pub(crate) fn next_process_timer_deadline(&mut self) -> Option<u64> {
        self.kernel.next_scheduler_deadline()
    }

    /// Revalidate a local boot wait through its original timer or interpreter.
    /// The retained PID is only an address for the next canonical read.
    pub(crate) fn boot_external_wait_pending(
        &mut self,
        observed_node_waiter: &mut Option<DreamPid>,
    ) -> bool {
        // Scheduler retry/backoff deadlines cannot justify themselves here.
        if self.kernel.state_mut().next_timer_deadline().is_some() {
            return true;
        }
        if observed_node_waiter
            .as_ref()
            .is_some_and(|pid| self.boot_node_waiter_is_pending(pid))
        {
            return true;
        }
        *observed_node_waiter = None;
        // Discovery is cold: only at budget exhaustion or after a witnessed
        // owner stops qualifying. A quiet valid wait uses one PID lookup.
        for pid in self.kernel.resident_pids() {
            if self.boot_node_waiter_is_pending(&pid) {
                *observed_node_waiter = Some(pid);
                return true;
            }
        }
        false
    }

    fn boot_node_waiter_is_pending(&self, pid: &DreamPid) -> bool {
        // Native service subscriptions can remain installed while their
        // ordinary driver is idle. They are not an interpreted boot wait.
        self.kernel.with_beam_task(pid, |_| ()).is_some()
            && self
                .kernel
                .with_resident(pid, |process| {
                    process.status == ProcessStatus::Waiting
                        && !process.flags.monitor_nodes.is_empty()
                })
                .unwrap_or(false)
    }

    pub(crate) fn recoverable_stuck_waiters(&self) -> Vec<DreamPid> {
        self.kernel
            .resident_pids()
            .into_iter()
            .filter(|pid| {
                self.kernel
                    .with_resident(pid, |process| {
                        process.wake_eligible() && !process.inbox.message_is_empty()
                    })
                    .unwrap_or(false)
            })
            .collect()
    }

    pub(crate) fn queue_resident_wakeup(&mut self, pid: DreamPid) {
        self.kernel.with_rescheduled_resident_mut(&pid, |process| {
            if process.wake_eligible() {
                process.status = ProcessStatus::Runnable;
            }
        });
    }

    /// Capture one owned resident identity for boot-time native validation.
    ///
    /// Resident iteration deliberately ends Store authority before the host
    /// runtime borrows atom or ETS state.
    #[doc(hidden)]
    pub fn native_registration_validation_caller(&mut self) -> Option<DreamPid> {
        self.kernel
            .with_resident_ops(|residents| residents.resident_pids().into_iter().next())
    }

    /// Borrow the identity domain shared by every component of this VM.
    #[doc(hidden)]
    pub fn vm_identity_domain(&self) -> &dreamvm_term::VmIdentityDomain {
        self.kernel.services.identity_domain()
    }

    /// Capture a VM-scoped resource owner for a live process homed on this
    /// scheduler.
    #[doc(hidden)]
    pub fn capture_resource_owner(
        &self,
        pid: &DreamPid,
    ) -> Option<dreamvm_resources::ResourceOwner> {
        self.kernel.capture_resource_owner(pid)
    }

    /// Roll back a process home whose off-scheduler body could not be
    /// launched after its pid was installed.
    #[doc(hidden)]
    pub fn reap_failed_process_home_spawn(&mut self, pid: &DreamPid) {
        let _capacity_release_wake_guard = self.process_capacity_release_wake_guard();
        self.kernel.reap_failed_process_home_spawn(pid);
    }

    /// Terminate a process through the scheduler's complete lifecycle policy.
    ///
    /// Runtime adapters use this hidden seam instead of naming resident
    /// storage, which would skip ports, ETS, resources, application policy,
    /// exit tracing, and the composite close tail. The initial terminal
    /// selection runs with this scheduler's VM context installed so any
    /// deferred-close deadline uses the clock later scheduler turns observe.
    /// An ordinary close can still require later scheduler turns to finish.
    #[doc(hidden)]
    pub fn terminate_process(&mut self, pid: &DreamPid, reason: ExitReason) {
        if pid
            .local_parts(self.kernel.state().identity_domain())
            .is_none()
        {
            return;
        }
        let mut drive = self.drive_context();
        drive
            .scheduler_mut()
            .terminate_process_immediately(pid, reason);
    }

    /// Reap a hosted-service reservation whose drive task never started.
    #[doc(hidden)]
    pub fn reap_failed_hosted_service_start(&mut self, pid: &DreamPid) {
        if pid
            .local_parts(self.kernel.state().identity_domain())
            .is_none()
        {
            return;
        }
        let _capacity_release_wake_guard = self.process_capacity_release_wake_guard();
        // A native child can be seated on a non-default static home before
        // its drive task starts. Terminal prevalidation must succeed before
        // its routing row disappears; the kernel then removes that optional
        // row before the common halt walk and composite close.
        self.kernel.reap_failed_hosted_service_start_with_placement(
            pid,
            Some(&self.env.migration_override),
        );
    }

    /// Set this VM's process-admission limit.
    ///
    /// Runtime configuration uses this state operation rather than borrowing
    /// the current resident-storage backend.
    pub fn set_max_processes(&self, limit: u32) {
        if self.kernel.state().set_max_processes(limit) {
            self.notify_process_capacity_epoch();
        }
    }

    /// Return this VM's process-admission limit.
    pub fn max_processes(&self) -> u32 {
        self.kernel.state().max_processes()
    }

    /// Set the maximum number of tables admitted by this VM's ETS owner.
    pub fn set_max_ets_tables(&self, limit: u32) {
        self.env.resident_ets_registry.set_max_tables(limit);
    }

    /// Return the maximum number of tables admitted by this VM's ETS owner.
    pub fn max_ets_tables(&self) -> u32 {
        self.env.resident_ets_registry.max_tables()
    }

    /// Borrow this scheduler's outbound distribution outbox.
    ///
    /// A node driver claims parked outbound signals through this seam once per
    /// drive turn. See [`DistOutbox`] for why the categories are claimed
    /// separately rather than as one batch.
    pub fn dist_outbox(&mut self) -> DistOutbox<'_> {
        DistOutbox {
            kernel: &mut self.kernel,
        }
    }

    /// Observe selected canonical owned distribution sends before claim.
    pub fn pending_dist_sends(&self) -> &[dreamvm_process::Stamped<PendingOwnedDistSend>] {
        self.kernel.state().pending_owned_dist_sends()
    }

    /// Whether the exact VM-local channel alias is still live.
    ///
    /// Visible reference fields are not authority: a reference from another
    /// VM identity domain cannot address this VM's channel registry, however
    /// identical its fields look.
    pub fn has_channel_alias(&self, alias: &DreamRef) -> bool {
        self.kernel.state().has_channel_alias(alias)
    }

    /// Claim peers whose next abandoned distributed-spawn relationship could
    /// not fit in the VM cleanup registry and therefore need their connection
    /// torn down.
    ///
    /// The quarantine itself stays armed until node-down cleanup releases it;
    /// this claims only the edge-triggered notification.
    pub fn take_dist_spawn_cleanup_quarantines(
        &self,
    ) -> Vec<(erly_symbols::NodeName, dreamvm_term::VmNodeConnectionEpoch)> {
        self.kernel.state().take_dist_spawn_cleanup_quarantines()
    }

    /// Snapshot peers held disconnected until every scheduler has applied
    /// their node-down.
    pub fn dist_spawn_cleanup_quarantined_peers(
        &self,
    ) -> Vec<(erly_symbols::NodeName, dreamvm_term::VmNodeConnectionEpoch)> {
        self.kernel.state().dist_spawn_cleanup_quarantined_peers()
    }

    /// Whether `node` must stay disconnected until node-down cleanup lands.
    pub fn dist_spawn_cleanup_peer_quarantined(&self, node: &erly_symbols::NodeName) -> bool {
        self.kernel
            .state()
            .dist_spawn_cleanup_peer_quarantined(node)
    }

    /// Whether one process homed on this scheduler is alive.
    ///
    /// A resident read, so it answers `false` for a pid this scheduler does
    /// not hold as well as for one that is exiting or exited. A driver uses it
    /// to skip work whose owner died between parking the record and the drive
    /// turn that would route it.
    ///
    /// This reads the status flag directly, as `erlang:link/1` and
    /// `erlang:monitor/2` do. It is not the `erlang:is_process_alive/1`
    /// answer, which additionally honours an undrained fatal exit signal.
    pub fn is_alive(&self, pid: &DreamPid) -> bool {
        self.kernel.is_alive(pid)
    }

    /// Register `name` for a process homed on this scheduler.
    ///
    /// The registry is node-global, so this is the same admission
    /// `erlang:register/2` performs, including its observed-liveness check.
    ///
    /// # Errors
    ///
    /// Returns [`NameRegError`] when the name or the process already holds a
    /// registration, or when the process is not observably alive.
    pub fn register_name(&mut self, name: AtomIndex, pid: DreamPid) -> Result<(), NameRegError> {
        self.kernel
            .with_resident_ops(|residents| residents.register_name(name, pid))
    }

    /// Retire exact abandoned cleanup for a request whose frame was not installed.
    #[doc(hidden)]
    pub fn retire_uninstalled_dist_spawn_request(
        &self,
        requester: &DreamPid,
        request_ref: &DreamRef,
    ) -> bool {
        let cleanup = self
            .kernel
            .state()
            .take_dist_spawn_cleanup(requester, request_ref);
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(cleanup))).is_err()
    }

    /// Bind an original distributed-spawn request to its selected live connection.
    #[doc(hidden)]
    pub fn bind_selected_dist_spawn_connection_epoch(
        &mut self,
        requester: &DreamPid,
        request_ref: &DreamRef,
        epoch: &dreamvm_term::VmNodeConnectionEpoch,
    ) -> crate::SelectedDistSpawnConnectionBinding {
        self.kernel
            .bind_selected_dist_spawn_connection_epoch(requester, request_ref, epoch)
    }

    /// Clone the distribution-inbox sender.
    ///
    /// The distribution coordinator holds a clone for each connection. Each
    /// `push` on the returned sender
    /// enqueues a `DistEvent` for the scheduler to drain at the next
    /// [`Self::run_one`] slot entry via `Self::drain_dist_inbox`.
    ///
    /// Multiple clones may push concurrently; the backing `Arc<Mutex<Vec>>`
    /// keeps the inbox consistent.
    pub fn dist_inbox_sender(&self) -> DistInboxSender {
        self.io.dist_inbox_tx.clone()
    }

    /// Install the complete distribution-inbox shard set.
    pub(crate) fn install_dist_inbox_routes(&mut self, routes: crate::io::DistInboxRoutes) {
        self.io.dist_inbox_routes = Some(routes);
    }

    /// Return the distribution-inbox wake signal.
    ///
    /// The daemon's idle select awaits `notify.notified()` so it wakes
    /// immediately when the dist coordinator pushes events rather than
    /// blocking for the full 5-second safety-net timeout.
    ///
    /// The caller signals it by calling `notify.notify_one()` after a
    /// `poll_all` that pushed at least one event. `tokio::sync::Notify`
    /// stores a permit on `notify_one`, so a push that races the await
    /// arm still wakes the waiter on its next `.notified()` call.
    ///
    /// This lives in the scheduler rather than `dreamvm-resources` so the
    /// distribution inbox remains independent of the async runtime.
    pub fn dist_inbox_notify(&self) -> Arc<tokio::sync::Notify> {
        Arc::clone(&self.io.dist_inbox_notify)
    }

    /// Return the active-mode socket-delivery wake signal.
    ///
    /// Mirrors [`Self::dist_inbox_notify`]: a socket reader task that pushes a
    /// [`dreamvm_resources::socket_delivery::SocketMessage`] fires the registered
    /// waker (installed by `Self::register_socket_delivery_waker`), which pokes
    /// this `Notify`. The daemon's idle-select and `park_for_io` await it so a
    /// scheduler parked idle drains the delivery within one loop trip instead of
    /// waiting out its bounded re-poll -- the active-mode delivery wakeup seam.
    ///
    /// `notify_one` stores a permit, so a push that races the await arm still
    /// wakes the waiter on its next `.notified()` call. Lives in the scheduler
    /// so `socket_delivery.rs` remains independent of the async runtime.
    pub fn socket_delivery_notify(&self) -> Arc<tokio::sync::Notify> {
        Arc::clone(&self.io.socket_delivery_notify)
    }

    /// Install this scheduler's idle-wake poke into the per-VM socket-delivery
    /// registry, closing the reader-push to scheduler-drain wakeup seam.
    ///
    /// Called once at construction. The registry (per-VM, shared across the N
    /// scheduler threads) keeps a fan-out list of these pokes; a socket reader
    /// task fires every one after each push, so any parked scheduler wakes and
    /// drains the deliveries it owns (`drain_where`). At N>1 each sibling
    /// registers its own `socket_delivery_notify`, so a push wakes every parked
    /// sibling -- a spurious wake of a non-owner costs one idle re-poll trip,
    /// never a hang (the same conservative wakeup the cross-scheduler poke uses).
    ///
    /// The registry holds the poke type-erased (`Fn()`), so `dreamvm-resources`
    /// (layer 5) never names tokio, matching the other typed ingress lanes.
    fn register_socket_delivery_waker(&self) {
        let home = (self.id.get() as usize)
            .checked_sub(1)
            .expect("scheduler IDs are one-based");
        let notify = Arc::clone(&self.io.socket_delivery_notify);
        let doorbell = Arc::clone(&self.io.doorbell);
        self.env
            .socket_delivery_registry
            .register_home_waker(
                home,
                Arc::new(move || {
                    doorbell.ring();
                    notify.notify_one();
                }),
            );
    }

    /// Wake this scheduler when a final session handle queues retirement.
    fn register_selected_trace_session_retirement_waker(&self) {
        let notify = Arc::clone(&self.io.socket_delivery_notify);
        let doorbell = Arc::clone(&self.io.doorbell);
        self.env
            .vm_registries
            .register_selected_trace_session_retirement_waker(Arc::new(move || {
                doorbell.ring();
                notify.notify_one();
            }))
            .expect("scheduler construction reserves its trace retirement waker");
    }

    /// Clone the trusted native-host effect sender.
    ///
    /// A native host drive task constructs a
    /// [`dreamvm_node_substrate::DreamSubstrateTx`] around the returned
    /// sender, then pushes a [`dreamvm_node_substrate::HostOp`] for every
    /// state-mutating `NodeSubstrate` op. The scheduler drains them at slot
    /// entry via `drain_host_ops`, applying each through the owning kernel.
    ///
    /// Multiple clones may push concurrently; the backing `std::sync::mpsc`
    /// channel serialises them onto the single scheduler consumer. A successful
    /// push also pokes the scheduler's idle wake, because a host callback may
    /// finish after the scheduler has parked.
    pub fn host_op_sender(&self) -> dreamvm_node_substrate::HostOpSender {
        self.kernel.host_op_sender()
    }

    pub(crate) fn raw_host_op_sender(&self) -> dreamvm_node_substrate::HostOpSender {
        self.kernel.raw_host_op_sender()
    }

    pub(crate) fn quiescence_wake_handle(&self) -> Arc<std::sync::atomic::AtomicBool> {
        self.kernel.quiescence_wake_handle()
    }

    pub(crate) fn install_host_op_router(
        &mut self,
        home: usize,
        senders: Vec<RoutedHostOpSender>,
        notifies: Vec<Arc<tokio::sync::Notify>>,
        home_of: Arc<dyn Fn(&dreamvm_term::Pid) -> usize + Send + Sync>,
        activity: Arc<dreamvm_resources::CrossSchedulerActivity>,
        quiescence_wakes: Vec<Arc<std::sync::atomic::AtomicBool>>,
    ) {
        self.kernel.install_host_op_router(
            home,
            senders,
            notifies,
            home_of,
            activity,
            quiescence_wakes,
        );
    }

    pub(crate) fn install_migration_home(
        &mut self,
        home: crate::offline_evacuation::MigrationHome,
    ) {
        // Topology installation is infallible and precedes execution, like its
        // original Vec, Arc and channel construction. This sole cold owner
        // keeps complete inverse custody inline without per-slot copies.
        let _accounting = self
            .env
            .vm_registries
            .memory_accounting
            .context(dreamvm_alloc::AllocationCategory::Other)
            .enter();
        self.kernel.install_migration_home(Box::new(home));
    }

    pub(crate) fn install_online_transitions(
        &mut self,
        transitions: Arc<crate::offline_evacuation::SchedulerOnlineTransitions>,
    ) {
        self.kernel.install_online_transitions(transitions);
    }

    pub(crate) fn install_selected_beam_birth_routes(
        &mut self,
        routes: Arc<[crate::spawn_child::SelectedBeamBirthRoute]>,
    ) {
        self.kernel.install_selected_beam_birth_routes(routes);
    }

    /// Clone the runtime child-spawn request sender.
    ///
    /// A tokio-hosted supervisor's start / restart closure builds a
    /// [`SpawnChildRequest`] containing a factory and reply channel, then waits
    /// off the scheduler thread. The scheduler runs the factory under
    /// `&mut Scheduler` at a slot boundary. Unclaimed successful replies retain
    /// cleanup ownership and queue a reap request when dropped.
    pub fn spawn_child_sender(&self) -> crate::ChildRequestSender {
        self.kernel.spawn_child_sender()
    }

    /// Clone the selected bounded external-ingress `HostOp` sender.
    ///
    /// Calling this activates the same kernel-owned ingress lane as the
    /// default sender above, while preserving selected move-only sources.
    pub fn host_op_bounded_sender(&self) -> dreamvm_node_substrate::SelectedBoundedHostOpSender {
        self.kernel.host_op_bounded_sender()
    }

    /// Clone the VM scope used to validate dormant dynamic-distribution wiring.
    ///
    /// Unlike [`Self::host_op_sender`] and [`Self::host_op_bounded_sender`],
    /// this accessor does not activate either host-ingress lane. The optional
    /// distribution bridge uses it while the VM is still dormant, then acquires
    /// its bounded quiescence-fence sender only when activation actually starts.
    #[doc(hidden)]
    #[must_use]
    pub fn dynamic_distribution_vm_scope(&self) -> dreamvm_node_substrate::ReplyScope {
        self.kernel.reply_scope()
    }

    /// Whether any host-ingress capability has activated this scheduler's
    /// external lane.
    ///
    /// This is a narrow assembly invariant probe for the dormant
    /// dynamic-distribution bridge. Application code should obtain the
    /// appropriate host handle instead of branching on this state.
    #[doc(hidden)]
    #[must_use]
    pub fn dynamic_distribution_external_ingress_is_active(&self) -> bool {
        self.kernel.external_ingress_is_active()
    }

    /// A [`NativeCallbackHandle`] for the native-callback-into-BEAM primitive: a
    /// native Rust operation (for example, the distribution coordinator or a
    /// socket operation) applies an Erlang fun/MFA on the VM and awaits the
    /// result.
    ///
    /// The native-facing counterpart to [`Self::host_op_sender`]: it queues a
    /// `HostOp::ApplyMfaNative` on the same channel but carries a one-shot result
    /// sink so a native caller with no device mailbox can receive the outcome.
    /// A consumer clones this at wiring time (as it clones `host_op_sender`) and
    /// hands it to the native op site. See `dreamvm-sched`'s `native_callback`
    /// module.
    pub fn native_callback_handle(&self) -> NativeCallbackHandle {
        NativeCallbackHandle::new(
            self.host_op_sender(),
            Arc::clone(&self.io.native_apply_pending),
            Arc::clone(&self.io.native_apply_token),
        )
    }

    /// A `dreamvm_node_substrate::EvalHandle` for the off-VM `eval` primitive:
    /// a `Node`
    /// handle running `M:F(Args)` on a crash-isolated, BEAM-visible transient
    /// process and receiving a tagged return or raised exception through a
    /// channel alias.
    ///
    /// Unlike [`Self::native_callback_handle`] (an ON-slot BIF site, one-shot
    /// reply) this rides the BOUNDED external-ingress lane -- an off-VM producer
    /// is untrusted, so calling this latches that lane ON exactly as
    /// [`Self::host_op_bounded_sender`] does. The handle deposits its reply sender
    /// in the process kernel and the drain routes the reply through the alias
    /// registry (the same reply substrate
    /// `Node::call` uses). Clone it at wiring time and hand it to the `Node`.
    pub fn eval_handle(&self) -> dreamvm_node_substrate::EvalHandle {
        self.kernel.eval_handle()
    }

    pub(crate) fn try_eval_handle(&self) -> Option<dreamvm_node_substrate::EvalHandle> {
        self.kernel.try_eval_handle()
    }

    /// Number of transient off-VM eval runners awaiting completion.
    ///
    /// Runtime-boundary cancellation tests and diagnostics use this alongside
    /// the channel-alias registry count. It does not expose runner identities or
    /// mutable scheduler state.
    #[doc(hidden)]
    pub fn off_vm_eval_runner_count(&self) -> usize {
        self.io.eval_runners.len()
    }

    /// Number of off-VM reply senders waiting for the scheduler to accept
    /// their eval or call operation.
    ///
    /// Runtime-boundary cancellation tests use this to distinguish an ingress
    /// handoff leak from an already-registered channel alias.
    #[doc(hidden)]
    pub fn off_vm_eval_pending_count(&self) -> usize {
        self.kernel.off_vm_eval_pending_count()
    }

    /// Admit one scheduler-owned root Rust host without exposing resident
    /// storage or a separate attachment-install phase.
    #[doc(hidden)]
    pub fn admit_root_rust_host<T: dreamvm_rust_process::RustProcess>(
        &mut self,
        process: T,
        config: crate::RootRustHostConfig,
    ) -> Result<DreamPid, crate::RootRustHostAdmissionError> {
        let placement_directory = Arc::clone(&self.env.migration_override);
        self.kernel.admit_root_rust_host_with_static_placement(
            process,
            config,
            &placement_directory,
        )
    }

    /// Install the scheduler-owned, nonresident file-device mailbox driver.
    ///
    /// The driver publishes reserved device mailboxes and drains their
    /// messages through a narrow context. It has no process identity and is not
    /// registered as a Rust host or resident execution attachment.
    ///
    /// # Panics
    ///
    /// Panics if this scheduler already owns a file-device service.
    #[doc(hidden)]
    pub fn install_file_device_service(
        &mut self,
        service: Box<dyn crate::FileDeviceServiceDriver>,
    ) {
        self.kernel.install_file_device_service(service);
    }

    /// Clone this scheduler's authoritative-read query sender.
    ///
    /// The request/reply mirror of [`Self::host_op_sender`]: a host needing an
    /// authoritative `is_process_alive` / `whereis` for an arbitrary pid/name
    /// (the global host) builds its
    /// [`dreamvm_node_substrate::DreamSubstrateTx`] with `with_query` around a
    /// clone of this sender, pushes a
    /// [`dreamvm_node_substrate::SubstrateQuery`] carrying a one-shot reply, and
    /// blocks on the reply. The scheduler answers it through scoped resident
    /// operations
    /// in `drain_substrate_queries`. Hosts that answer reads from their own
    /// snapshot (file / code / io) never clone this.
    pub fn substrate_query_sender(&self) -> dreamvm_node_substrate::SubstrateQuerySender {
        self.kernel.substrate_query_sender()
    }

    pub(crate) fn install_substrate_query_router(
        &mut self,
        home: usize,
        senders: Vec<dreamvm_node_substrate::SubstrateQuerySender>,
        notifies: Vec<Arc<tokio::sync::Notify>>,
    ) {
        self.kernel
            .install_substrate_query_router(home, senders, notifies);
    }

    /// Clone this scheduler's cross-scheduler inbox sender.
    ///
    /// A sibling holds the clone and pushes raw scheduler controls or
    /// compatibility records onto it. Staged process delivery uses
    /// [`Self::routed_pid_inbox_sender`] instead. This scheduler drains both
    /// lanes at slot entry.
    ///
    /// `SchedulerSet` collects these senders and wires every ProcessState
    /// outbox to the full sibling vector. A one-scheduler runtime installs no
    /// outbox, so this inbox remains empty.
    pub fn cross_sched_inbox_sender(
        &self,
    ) -> dreamvm_resources::cross_sched::Sender<dreamvm_resources::cross_sched::CrossSchedSignal>
    {
        self.io.sched_inbox_tx.clone()
    }

    pub(crate) fn trace_delivered_participant_sender(
        &self,
    ) -> dreamvm_resources::cross_sched::Sender<crate::io::SelectedTraceDeliveredParticipant> {
        self.io.trace_delivered_participant_sender()
    }

    pub(crate) fn install_trace_delivered_routes(
        &mut self,
        routes: Arc<[crate::io::SelectedTraceDeliveredRoute]>,
    ) {
        self.io.install_trace_delivered_routes(routes);
    }

    /// Delay this scheduler's next selected trace-barrier acknowledgement.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_delay_trace_delivered_participant_once(&mut self) {
        self.io.delay_trace_delivered_participant_once = true;
    }

    /// Refuse the next selected trace-barrier allocation on this scheduler.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_refuse_trace_delivered_allocation_once(&mut self) {
        self.io.refuse_trace_delivered_allocation_once = true;
    }

    /// Snapshot this scheduler's selected trace-barrier causal counts.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_trace_delivered_observation(&self) -> crate::io::SelectedTraceDeliveredObservation {
        self.io.trace_delivered_observation
    }

    /// Clone this scheduler's exact-route PID-control sender.
    #[doc(hidden)]
    pub fn routed_pid_inbox_sender(
        &self,
    ) -> dreamvm_resources::cross_sched::Sender<dreamvm_process::RoutedPidSignal> {
        self.io.routed_pid_inbox_tx.clone()
    }

    /// Clone this scheduler's selected exact-ingress notice sender.
    #[doc(hidden)]
    pub fn arrival_inbox_sender(
        &self,
    ) -> dreamvm_resources::cross_sched::Sender<dreamvm_process::ArrivalWakeNotice> {
        self.io.arrival_inbox_tx.clone()
    }

    /// Return the scheduler-inbox wake signal.
    ///
    /// A sibling that enqueues cross-scheduler work and an off-thread module
    /// preparation both signal this `Notify`. An idle owner can therefore wake
    /// and drain either inbox without waiting for its park timeout. The signal
    /// lives in the scheduler (layer 7) so the lower resource layers stay
    /// independent of the async runtime.
    pub fn scheduler_inbox_notify(&self) -> Arc<tokio::sync::Notify> {
        Arc::clone(&self.io.sched_inbox_notify)
    }

    pub(crate) fn scheduler_doorbell(
        &self,
    ) -> Arc<dreamvm_resources::scheduler_doorbell::SchedulerDoorbell> {
        Arc::clone(&self.io.doorbell)
    }

    pub(crate) fn scheduler_doorbells(&self) -> Arc<crate::environment::SchedulerDoorbells> {
        Arc::clone(&self.env.scheduler_doorbells)
    }

    /// Install the existing per-scheduler wake signals as the VM-wide process
    /// capacity release fanout.
    pub(crate) fn install_process_capacity_notifies(
        &mut self,
        notifies: Vec<Arc<tokio::sync::Notify>>,
    ) {
        debug_assert!(!notifies.is_empty());
        self.process_capacity_notifies = Arc::from(notifies);
    }

    /// Enable this VM's pillar-3 virtual-clock test capability and hand back the
    /// [`TestClock`] the freeze/advance/unfreeze verbs drive.
    ///
    /// Call this at VM construction, before the scheduler moves onto its thread.
    /// It flips the [`VmRegistries::virtual_clock_capable`] gate the run loop
    /// consults each slot: only then does the scheduler install the VM's
    /// [`VirtualClock`](dreamvm_timer::VirtualClock) into the `dreamvm-timer`
    /// thread-local, so a production VM that never calls this keeps its
    /// unchanged real-clock fast path and the surface stays absent.
    pub fn enable_virtual_clock(&self) -> TestClock {
        self.env
            .vm_registries
            .virtual_clock_capable
            .store(true, std::sync::atomic::Ordering::Relaxed);
        TestClock {
            clock: Arc::clone(&self.env.vm_registries.virtual_clock),
            doorbells: Arc::clone(&self.env.scheduler_doorbells),
        }
    }

    /// Record this VM's construction-time test capability tags on its
    /// registries, so introspection (`function_exported/3`, `is_builtin/3`)
    /// reports capability-gated BIFs as present only on a VM that enabled their
    /// tag. Call once at construction with the same set that built the BIF table.
    pub fn set_test_capabilities(&self, tags: &[&'static str]) {
        self.env.vm_registries.set_test_capabilities(tags);
    }

    /// Enable this VM's `dream_extensions` capability.
    ///
    /// Call this at VM construction. It sets the `dream_extensions` flag on the
    /// VM's [`VmSettings`](dreamvm_resources::vm_settings::VmSettings): the
    /// effect gate the extension BIF paths (e.g. the generic `aes_ofb` cipher
    /// alias) read to expose their BEAM-visible extras. A production/default VM
    /// never calls this, so its behaviour on pure-BEAM input matches the pinned
    /// OTP. This is the compatibility analogue of [`Self::enable_virtual_clock`]
    /// for the extension surface.
    pub fn enable_dream_extensions(&self) {
        self.env.vm_registries.settings.set_dream_extensions(true);
    }

    /// Return this VM's [`TestClock`] if it was constructed virtual-clock
    /// capable, else a typed [`ClockCapabilityError`].
    ///
    /// Unlike [`Self::enable_virtual_clock`] this does not grant the capability:
    /// a VM that never enabled it cannot be frozen after the fact, which keeps
    /// the surface unreachable from a production or pure-BEAM VM.
    ///
    /// # Errors
    ///
    /// [`ClockCapabilityError`] when the VM lacks the virtual-clock capability.
    pub fn test_clock(&self) -> Result<TestClock, ClockCapabilityError> {
        if self
            .env
            .vm_registries
            .virtual_clock_capable
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            Ok(TestClock {
                clock: Arc::clone(&self.env.vm_registries.virtual_clock),
                doorbells: Arc::clone(&self.env.scheduler_doorbells),
            })
        } else {
            Err(ClockCapabilityError)
        }
    }

    /// Pillar-3 timeout compression: when this VM's virtual clock is in
    /// compression mode and the scheduler is idle with a future timer as the
    /// only pending work, jump virtual now to that timer's deadline so it fires
    /// on the next slot. A retry loop's `receive ... after` / `timer:sleep`
    /// waits collapse to milliseconds with no explicit `advance`.
    ///
    /// Returns `true` when it moved the clock, so the caller re-drives instead
    /// of parking. A no-op (`false`) unless compression is engaged on this VM
    /// (so a production VM pays only one relaxed atomic load at its idle-park
    /// boundary), and never while a real async-I/O source is pending -- an
    /// in-flight trap, an armed socket, or an open port -- because compressing
    /// then would skip the wall-clock time that operation is waiting on.
    ///
    /// Called at the Drained park decision, where an empty run queue is already
    /// established, so the only reason to sit idle is a future timer.
    pub fn compress_idle_virtual_clock(&mut self) -> bool {
        if !self
            .env
            .vm_registries
            .virtual_clock
            .is_compression_enabled()
        {
            return false;
        }
        // A real async-I/O completion is tied to wall-clock time, so leave
        // virtual time where it is until that work drains.
        if self.has_pollable_traps()
            || self.env.socket_delivery_registry.registration_count() > 0
            || !self.io.port_table.is_empty()
        {
            return false;
        }
        let Some(deadline) = self.kernel.next_scheduler_deadline() else {
            return false;
        };
        self.env
            .vm_registries
            .virtual_clock
            .advance_to_mono_ms(deadline)
    }

    /// Clone this scheduler's opaque read-only run-queue observer.
    pub(crate) fn resident_run_queue_observer(
        &self,
    ) -> crate::resident_store::ResidentRunQueueObserver {
        self.kernel.resident_run_queue_observer()
    }

    /// Install the cross-scheduler outbox on this scheduler's `ProcessState`.
    /// `home` is this scheduler's zero-based index; `senders`
    /// holds one inbox `Sender` per scheduler; `home_of` resolves a target pid
    /// to its home index. After install, a send/signal to a sibling-owned pid
    /// routes onto that sibling's inbox instead of local delivery. Called once
    /// per scheduler by [`SchedulerSet`].
    pub fn install_cross_sched_outbox(
        &mut self,
        home: usize,
        senders: Vec<
            dreamvm_resources::cross_sched::Sender<
                dreamvm_resources::cross_sched::CrossSchedSignal,
            >,
        >,
        home_of: Box<dyn Fn(&DreamPid) -> usize + Send + Sync>,
    ) {
        self.kernel
            .state_mut()
            .install_cross_sched_outbox(home, senders, home_of);
    }

    /// Install an outbox publisher that flushes pending distribution signals
    /// before owner transfer or scheduler-offline acknowledgement.
    pub fn install_dist_outbox_publisher(&mut self, publisher: Box<dyn DistOutboxPublisher>) {
        self.kernel.install_dist_outbox_publisher(publisher);
    }

    /// Install the exact-route sibling lane after the raw coordination outbox.
    #[doc(hidden)]
    pub fn install_routed_cross_sched_outbox(
        &mut self,
        senders: Vec<dreamvm_resources::cross_sched::Sender<dreamvm_process::RoutedPidSignal>>,
        placement_home: PlacementHomeResolver,
    ) {
        self.kernel
            .state_mut()
            .install_routed_cross_sched_outbox(senders, placement_home);
    }

    /// Install the selected exact-ingress notice topology.
    #[doc(hidden)]
    pub fn install_arrival_cross_sched_outbox(
        &mut self,
        senders: Vec<dreamvm_resources::cross_sched::Sender<dreamvm_process::ArrivalWakeNotice>>,
    ) {
        self.kernel
            .state_mut()
            .install_arrival_cross_sched_outbox(senders);
    }

    /// Whether this scheduler's cross-scheduler inbox is currently empty.
    pub fn cross_sched_inbox_is_empty(&self) -> bool {
        self.io.sched_inbox_rx.is_empty() && self.io.routed_pid_inbox_rx.is_empty() && {
            self.io.arrival_inbox_rx.is_empty()
        }
    }

    /// Park the scheduler for up to `max_wait_ms` milliseconds, waking early on
    /// port data or a cross-scheduler inbox signal.
    pub fn park_for_io_public(&mut self, max_wait_ms: u64) {
        self.park_for_io(max_wait_ms);
    }

    /// Wait out an in-flight trap after `run_one()` returned
    /// [`RunResult::Drained`].
    ///
    /// Returns `true` when a trap was in flight and this call parked for it,
    /// meaning the drain carried no information about liveness and the caller
    /// should retry without charging whatever deadlock budget it keeps.
    /// Returns `false` when nothing is outstanding, so the drain is the
    /// caller's to interpret.
    ///
    /// This exists because [`RunResult::Drained`] cannot distinguish "nothing
    /// left to do" from "everything is waiting on the host", and once
    /// whole-file I/O and module loading became trap-offloaded, a drive loop
    /// that counted consecutive drains was counting spins against host I/O
    /// latency. Callers still need their own bound: a trap that never
    /// completes keeps this returning `true`, which is a real hang and should
    /// be reported as one rather than parked on forever.
    pub fn park_for_pending_trap(&mut self, max_wait_ms: u64) -> bool {
        if !self.has_pending_traps() {
            return false;
        }
        self.park_for_io(max_wait_ms);
        true
    }

    /// Whether a host-effect sender can still wake this scheduler.
    ///
    /// Boot-time controllers use this to distinguish a drained local run queue
    /// from quiescence while a hosted service may still be preparing a reply.
    pub(crate) fn hosted_ingress_may_complete(&self) -> bool {
        self.kernel.external_ingress_is_active() && !self.kernel.native_drivers_are_empty()
    }

    /// Read the runtime scheduler count (`+S`), as reported by
    /// `erlang:system_info(schedulers)`.
    pub fn scheduler_count(&self) -> u32 {
        self.env
            .scheduler_count
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Borrow the `AtomTable`.
    ///
    /// Exposed for BIFs that need to intern atoms during execution
    /// (e.g., `spawn/3` interning the module and function names).
    ///
    /// Returns `&AtomTable` via `Deref` through the inner `Arc`. Callers that
    /// need to clone the `Arc` itself (e.g., to pass shared ownership to
    /// another subsystem) can call `Arc::clone` on the value returned by
    /// `arc_atom_table()` instead.
    pub fn atom_table(&self) -> &AtomTable {
        &self.env.atom_table
    }

    /// Return a clone of the `Arc<AtomTable>` for callers that need shared
    /// ownership, such as wiring the table into a BIF context.
    pub fn arc_atom_table(&self) -> Arc<AtomTable> {
        Arc::clone(&self.env.atom_table)
    }

    /// Return a clone of this node's `Arc<PidGenerator>`, the same generator
    /// the owning `ProcessState` spawns from.
    ///
    /// Feeds the in-process erly host seam: a `SubstrateWiring` built from this
    /// hands `DreamSubstrateTx` the state's generator, so a host's minted
    /// self-pid can never collide with a runtime-admitted pid.
    /// Mirrors [`Self::arc_atom_table`].
    pub fn arc_pid_gen(&self) -> Arc<dreamvm_process::PidGenerator> {
        self.kernel.state().arc_pid_gen()
    }

    /// Return whether OTP's application controller reports `app` as running.
    ///
    /// Observe the live named table through its immutable resident snapshot.
    /// A missing table or key returns `false`.
    ///
    /// # Panics
    ///
    /// Panics if `app` cannot be admitted to the VM atom table.
    pub fn is_application_running(&self, app: &str) -> bool {
        let application = self
            .env
            .atom_table
            .intern(app)
            .expect("atom table cap")
            .atom()
            .clone();
        let Ok(Some(mut query)) = self.env.resident_ets_registry.begin_ac_tab_host_query(
            &self.runtime_helper_pid,
            ResidentAcTabHostKey::ApplicationMaster(application),
        ) else {
            return false;
        };
        loop {
            match query.advance() {
                Ok(ResidentAcTabHostQueryStep::Pending) => {}
                Ok(ResidentAcTabHostQueryStep::Found { .. }) => return true,
                Ok(ResidentAcTabHostQueryStep::Missing) | Err(_) => return false,
            }
        }
    }

    /// Read one independently owned value from OTP's named `ac_tab`.
    fn application_env_value(&self, app: &str, key: &str) -> Option<OwnedTerm> {
        let application = self.env.atom_table.intern(app).ok()?.atom().clone();
        let key = self.env.atom_table.intern(key).ok()?.atom().clone();
        let mut query = self
            .env
            .resident_ets_registry
            .begin_ac_tab_host_query(
                &self.runtime_helper_pid,
                ResidentAcTabHostKey::Environment { application, key },
            )
            .ok()??;
        loop {
            match query.advance() {
                Ok(ResidentAcTabHostQueryStep::Pending) => {}
                Ok(ResidentAcTabHostQueryStep::Found { value }) => return value,
                Ok(ResidentAcTabHostQueryStep::Missing) | Err(_) => return None,
            }
        }
    }

    /// Whether the `kernel` application configuration sets `dist_auto_connect`
    /// to the atom `never`.
    ///
    /// When `never`, automatic distribution connects (from message sends,
    /// links, monitors, or remote spawns) are refused by the node driver,
    /// matching OTP's `net_kernel:do_auto_connect_2/2`. Explicit
    /// `net_kernel:connect_node/1` calls still connect normally.
    pub fn dist_auto_connect_is_never(&self) -> bool {
        self.application_env_value("kernel", "dist_auto_connect")
            .as_ref()
            .and_then(|term| term.as_portable_atom())
            .is_some_and(|atom| atom.as_str() == "never")
    }

    /// Seed the `kernel` application's `dist_auto_connect` setting in `ac_tab`
    /// for testing.
    #[doc(hidden)]
    pub fn test_seed_dist_auto_connect(&mut self, setting: &str) {
        use dreamvm_gc::Rootset;
        use dreamvm_term::{
            OwnedTermRolePath, PreparedTermBuildPlan, TermBuildRootMap, exact_hash_atom_tuple3,
        };

        self.init_otp_ac_tab_ets();
        let lease = self.kernel.state().term_domain_lease();
        let atoms = &self.env.atom_table;
        let setting_atom = atoms
            .intern(setting)
            .expect("atom table cap")
            .atom()
            .clone();
        let plan = PreparedTermBuildPlan::build(0, move |builder, _| {
            let env = builder.atom(erly_symbols::Atom::known("env"))?;
            let kernel = builder.atom(erly_symbols::Atom::known("kernel"))?;
            let key_atom = builder.atom(erly_symbols::Atom::known("dist_auto_connect"))?;
            let key = builder.tuple(&[env, kernel, key_atom])?;
            let val = builder.atom(setting_atom)?;
            let row = builder.tuple(&[key, val])?;
            builder.select_result(row)
        })
        .unwrap();
        let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(lease).unwrap();
        let mut detach_retirement = None;
        let detached = heap.with_term_scope(|mut scope| {
            let commit = scope
                .prepare_term_build(
                    lease,
                    plan,
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                    |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                    |_| Ok::<_, core::convert::Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()?;
            let (built, _, _, incident) = commit.into_parts();
            assert!(!incident);
            let mut row_word = scope.nil();
            built.publish_into(&mut row_word);
            let hash = exact_hash_atom_tuple3([
                &erly_symbols::Atom::known("env"),
                &erly_symbols::Atom::known("kernel"),
                &erly_symbols::Atom::known("dist_auto_connect"),
            ]);
            Ok::<_, dreamvm_term::RegionSetTermBuildRejection>((
                hash,
                scope.detach_owned_term(lease, row_word, &mut detach_retirement),
            ))
        });
        if let Some(cancellation) = detach_retirement.take() {
            cancellation
                .retire()
                .expect("ac_tab seed cancellation retires after heap scope");
        }
        let (hash, detached_row) = detached.expect("ac_tab seed build");
        let row = detached_row.result.expect("ac_tab seed detaches");
        let path = OwnedTermRolePath::root().tuple_field(0).unwrap();
        let key = row
            .clone()
            .select_same_backing_roles(Box::new([path]))
            .unwrap_or_else(|_| panic!("key projection"))
            .into_roles()
            .into_iter()
            .next()
            .unwrap();
        let dreamvm_ets::ResidentEtsTableLookup::Live(table) = self
            .env
            .resident_ets_registry
            .resolve_name(&erly_symbols::Atom::known("ac_tab"))
        else {
            panic!("isolated application table exists");
        };
        let table = table.hash().expect("ac_tab is a set");
        let route = table.snapshot().query(hash).unwrap();
        let mut selected = None;
        for index in 0..route.candidate_count() {
            let candidate = route.candidate(index).unwrap().unwrap();
            let actual = dreamvm_etf::owned_to_etf(candidate.key).unwrap();
            let expected = dreamvm_etf::owned_to_etf(key.clone()).unwrap();
            if actual == expected {
                selected = Some(index);
                break;
            }
        }
        let candidate_count = route.candidate_count();
        let mutation = match selected {
            Some(index) => route.select(index).unwrap().prepare_replace(key, vec![row]),
            None => route.prepare_missing_insert(key, vec![row], candidate_count),
        }
        .unwrap_or_else(|_| panic!("dist_auto_connect row preparation"));
        table
            .commit(mutation)
            .unwrap_or_else(|_| panic!("dist_auto_connect row publication"));
    }

    fn selected_shutdown_func_atoms(value: OwnedTerm) -> Option<(String, String)> {
        use dreamvm_term::{OwnedTermRolePath, OwnedTermRoleSelectionRejection};

        let root = OwnedTermRolePath::root();
        let third = root.tuple_field(2).ok()?;
        // The first two fields below prove a tuple with at least two fields.
        // Absence of the third field makes its arity exactly two.
        if !matches!(
            value
                .clone()
                .select_same_backing_roles(Box::new([third])),
            Err(failure) if failure.rejection == OwnedTermRoleSelectionRejection::InvalidPath
        ) {
            return None;
        }
        let first = root.tuple_field(0).ok()?;
        let second = root.tuple_field(1).ok()?;
        let roles = value
            .select_same_backing_roles(Box::new([first, second]))
            .ok()?
            .into_roles();
        let mut roles = roles.iter();
        Some((
            roles.next()?.as_portable_atom()?.as_str().to_owned(),
            roles.next()?.as_portable_atom()?.as_str().to_owned(),
        ))
    }

    fn selected_positive_shutdown_ms(value: OwnedTerm) -> Option<u64> {
        use dreamvm_term::{
            FragmentBigIntSign, OwnedTermBoundedVisitEvent, OwnedTermBoundedVisitor,
            OwnedTermVisitCursor, OwnedTermVisitCursorProgress,
        };

        #[derive(Default)]
        struct Integer {
            stage: u8,
            value: Option<u64>,
            invalid: bool,
        }

        impl OwnedTermBoundedVisitor for Integer {
            type Error = core::convert::Infallible;

            fn visit(&mut self, event: OwnedTermBoundedVisitEvent) -> Result<(), Self::Error> {
                match (self.stage, event) {
                    (0, OwnedTermBoundedVisitEvent::Small(number)) if number > 0 => {
                        self.value = Some(number as u64);
                        self.stage = 3;
                    }
                    (
                        0,
                        OwnedTermBoundedVisitEvent::BeginBigInt {
                            sign: FragmentBigIntSign::Positive,
                            limb_count: 1,
                        },
                    ) => self.stage = 1,
                    (1, OwnedTermBoundedVisitEvent::BigIntLimb(number))
                        if number > 0 && number <= i64::MAX as u64 =>
                    {
                        self.value = Some(number);
                        self.stage = 2;
                    }
                    (2, OwnedTermBoundedVisitEvent::EndBigInt) => self.stage = 3,
                    _ => self.invalid = true,
                }
                Ok(())
            }
        }

        let mut cursor = OwnedTermVisitCursor::new_for_diagnostic_observation(value);
        let mut integer = Integer::default();
        loop {
            let progress = cursor.resume(&mut integer, 1).ok()?;
            if integer.invalid {
                return None;
            }
            match progress {
                OwnedTermVisitCursorProgress::Pending { .. } => {}
                OwnedTermVisitCursorProgress::Ready { .. } => {
                    return (integer.stage == 3).then_some(integer.value).flatten();
                }
                OwnedTermVisitCursorProgress::NeedCapacity { required, .. } => {
                    cursor.reserve_work_capacity(required).ok()?;
                }
            }
        }
    }

    /// Remember the process identity OTP kernel processes recorded as their
    /// parent during boot.
    pub(crate) fn record_boot_parent(&mut self, pid: dreamvm_term::Pid) {
        self.boot_parent_pid = Some(pid);
    }

    /// Whether graceful shutdown can run through the real OTP application
    /// controller instead of DREAM's direct fallback.
    fn has_application_controller_shutdown_path(&self) -> bool {
        if self.boot_parent_pid.is_none() {
            return false;
        }
        let Ok(name) = self.env.atom_table.intern("application_controller") else {
            return false;
        };
        matches!(
            self.kernel.services.whereis_name(&name),
            Some(RegName::Pid(_))
        )
    }

    /// Whether graceful shutdown still owns a live application process.
    ///
    /// An empty run queue is only a momentary idle state when an application
    /// stop callback is waiting on a timer or I/O. Runtime owners use this to
    /// keep driving the bounded shutdown until the OTP application controller,
    /// or a directly managed fallback master, has actually exited. Controller
    /// unregistration alone does not finish its cross-home resource cleanup.
    #[doc(hidden)]
    pub fn graceful_shutdown_pending(&mut self) -> bool {
        if let Some(controller) = &self.shutdown_controller_pid {
            // Closing withdraws the name and live visibility before port
            // cleanup on sibling homes finishes. Wait for physical retirement.
            return self
                .kernel
                .state()
                .pid_directory_handle()
                .is_published_non_dead(controller);
        }
        if self.has_application_controller_shutdown_path() {
            return true;
        }

        let application_masters = match self.running_application_masters() {
            Ok(masters) => masters,
            Err(_) => return true,
        };
        let exit_watch = self
            .kernel
            .with_resident_ops(|residents| residents.resident_exit_watch());
        !exit_watch.all_absent(&application_masters)
    }

    /// Snapshot every matching application-master PID from the resident
    /// `ac_tab` publication without building a process term or imposing a
    /// table-size cap. A failed observation keeps shutdown pending.
    fn running_application_masters(
        &self,
    ) -> Result<Vec<dreamvm_term::Pid>, ResidentAcTabHostQueryRejection> {
        let Some(mut query) = self
            .env
            .resident_ets_registry
            .begin_ac_tab_application_masters(&self.runtime_helper_pid)?
        else {
            return Ok(Vec::new());
        };
        let mut masters = Vec::new();
        loop {
            match query.advance()? {
                ResidentAcTabApplicationMastersStep::Pending => {}
                ResidentAcTabApplicationMastersStep::Master(pid) => {
                    masters
                        .try_reserve(1)
                        .map_err(|_| ResidentAcTabHostQueryRejection::Allocation)?;
                    masters.push(pid);
                }
                ResidentAcTabApplicationMastersStep::End => return Ok(masters),
            }
        }
    }

    /// Publish an isolated-boot `logger` table with OTP's primary config row.
    ///
    /// Full OTP boot removes this helper-owned table before `logger_server`
    /// creates its own. The entire row enters an unpublished resident table.
    ///
    /// # Panics
    ///
    /// Panics if the VM atom table cannot admit the required logger atoms.
    pub fn init_otp_logger_ets(&mut self) {
        use dreamvm_ets::ResidentEtsTableLookup;
        use dreamvm_term::{CanonicalMapBuildBudget, OwnedTermRolePath, PreparedTermBuildPlan};

        let atoms = &self.env.atom_table;
        let logger = atoms
            .intern("logger")
            .expect("atom table cap")
            .atom()
            .clone();
        if matches!(
            self.env.resident_ets_registry.resolve_name(&logger),
            ResidentEtsTableLookup::Live(_)
        ) {
            return;
        }
        let named = |name: &'static str| atoms.intern(name).expect("atom table cap").atom().clone();
        let primary_key = named("$primary_config$");
        let level = named("level");
        let notice = named("notice");
        let filter_default = named("filter_default");
        let log = named("log");
        let filters = named("filters");
        let handlers = named("handlers");
        let metadata = named("metadata");
        let key_hash = dreamvm_term::exact_hash_atom(&primary_key);
        let budget = CanonicalMapBuildBudget::new(5, 64, 100_000, 65_536);
        let plan = match PreparedTermBuildPlan::build(0, move |builder, _roots| {
            let primary_key = builder.atom(primary_key)?;
            let level = builder.atom(level)?;
            let notice = builder.atom(notice)?;
            let filter_default = builder.atom(filter_default)?;
            let log = builder.atom(log)?;
            let filters = builder.atom(filters)?;
            let handlers = builder.atom(handlers)?;
            let metadata = builder.atom(metadata)?;
            let nil = builder.nil()?;
            let empty_map = builder.canonical_map(&[], budget)?;
            let config = builder.canonical_map(
                &[
                    (level, notice),
                    (filter_default, log),
                    (filters, nil),
                    (handlers, nil),
                    (metadata, empty_map),
                ],
                budget,
            )?;
            let row = builder.tuple(&[primary_key, config])?;
            builder.select_result(row)
        }) {
            Ok(plan) => plan,
            Err(reason) => {
                tracing::warn!(?reason, "the isolated logger row could not be planned");
                return;
            }
        };
        let (row, retirement_incident) = match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
            self.kernel.state().term_domain_lease(),
            plan,
            |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
        ) {
            Ok(built) => built,
            Err(reason) => {
                tracing::warn!(?reason, "the isolated logger row could not be built");
                return;
            }
        };
        if retirement_incident {
            tracing::warn!("the isolated logger row could not be retired safely");
            return;
        }
        let key_path = match OwnedTermRolePath::root().tuple_field(0) {
            Ok(path) => path,
            Err(reason) => {
                tracing::warn!(?reason, "the isolated logger key path is invalid");
                return;
            }
        };
        let key = match row.clone().select_same_backing_roles(Box::new([key_path])) {
            Ok(selected) => {
                let mut roles = selected.into_roles().into_iter();
                roles.next().filter(|_| roles.next().is_none())
            }
            Err(reason) => {
                tracing::warn!(?reason, "the isolated logger key could not be selected");
                return;
            }
        };
        let Some(key) = key else {
            tracing::warn!("the isolated logger key selection was incomplete");
            return;
        };
        if let Err(reason) = self.env.resident_ets_registry.publish_synthetic_logger(
            self.runtime_helper_pid.clone(),
            key,
            row,
            key_hash,
        ) {
            tracing::warn!(?reason, "the isolated logger table could not be published");
        }
    }

    /// Remove only the helper-owned logger table before full OTP boot.
    #[doc(hidden)]
    pub fn remove_synthetic_otp_logger_ets(&mut self) {
        if let Err(reason) = self
            .env
            .resident_ets_registry
            .remove_synthetic_logger(&self.runtime_helper_pid)
        {
            tracing::warn!(?reason, "the synthetic logger table could not be removed");
        }
    }

    /// Seed one application-master row without executing the named target.
    ///
    /// # Errors
    ///
    /// Returns the selected build rejection for an inadmissible PID identity.
    ///
    /// # Panics
    ///
    /// Panics if the isolated fixture cannot build or publish its fixed row,
    /// or an unrelated key collides with its fixed lexical hash.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_seed_application_master(
        &mut self,
        master: dreamvm_term::Pid,
    ) -> Result<(), dreamvm_term::RegionSetTermBuildRejection> {
        use dreamvm_gc::Rootset;
        use dreamvm_term::{PreparedTermBuildPlan, TermBuildRootMap};
        self.init_otp_ac_tab_ets();
        let lease = self.kernel.state().term_domain_lease();
        let atoms = &self.env.atom_table;
        let plan = PreparedTermBuildPlan::build(0, move |builder, _| {
            let tag = builder.atom(erly_symbols::Atom::known("application_master"))?;
            let name = builder.atom(erly_symbols::Atom::known("shutdown_liveness_test"))?;
            let key = builder.tuple(&[tag, name])?;
            let master = builder.pid(master)?;
            let row = builder.tuple(&[key, master])?;
            builder.select_result(row)
        })
        .unwrap();
        let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(lease).unwrap();
        let mut detach_retirement = None;
        let detached = heap.with_term_scope(|mut scope| {
            let commit = scope
                .prepare_term_build(
                    lease,
                    plan,
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                    |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                    |_| Ok::<_, core::convert::Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()?;
            let (built, _, _, incident) = commit.into_parts();
            assert!(!incident);
            let mut row_word = scope.nil();
            built.publish_into(&mut row_word);
            let hash = scope
                .with_term_ref(row_word, |row| {
                    row.with_tuple_element(0, |key| key.try_exact_hash_atom_pair(64))
                })
                .unwrap()
                .unwrap()
                .unwrap()
                .unwrap()
                .unwrap()
                .0;
            Ok::<_, dreamvm_term::RegionSetTermBuildRejection>((
                hash,
                scope.detach_owned_term(lease, row_word, &mut detach_retirement),
            ))
        });
        if let Some(cancellation) = detach_retirement.take() {
            cancellation
                .retire()
                .expect("application-master seed cancellation retires after heap scope");
        }
        let (hash, detached_row) = detached?;
        let row = detached_row
            .result
            .expect("application-master seed detaches");
        let path = dreamvm_term::OwnedTermRolePath::root()
            .tuple_field(0)
            .unwrap();
        let key = row
            .clone()
            .select_same_backing_roles(Box::new([path]))
            .unwrap_or_else(|_| panic!("application-master key projection"))
            .into_roles()
            .into_iter()
            .next()
            .unwrap();
        let dreamvm_ets::ResidentEtsTableLookup::Live(table) = self
            .env
            .resident_ets_registry
            .resolve_name(&erly_symbols::Atom::known("ac_tab"))
        else {
            panic!("isolated application table exists");
        };
        let table = table.hash().expect("ac_tab is a set");
        let route = table.snapshot().query(hash).unwrap();
        let mut selected = None;
        for index in 0..route.candidate_count() {
            let candidate = route.candidate(index).unwrap().unwrap();
            let actual = dreamvm_etf::owned_to_etf(candidate.key).unwrap();
            let expected = dreamvm_etf::owned_to_etf(key.clone()).unwrap();
            if actual == expected {
                selected = Some(index);
                break;
            }
        }
        let mutation = match selected {
            Some(index) => route.select(index).unwrap().prepare_replace(key, vec![row]),
            None => {
                assert_eq!(
                    route.candidate_count(),
                    0,
                    "the fixed fixture key has no unrelated collision"
                );
                route.prepare_missing_insert(key, vec![row], 0)
            }
        }
        .unwrap_or_else(|_| panic!("application-master row preparation"));
        table
            .commit(mutation)
            .unwrap_or_else(|_| panic!("application-master row publication"));
        Ok(())
    }
    /// Publish the isolated-boot `ac_tab` through one unpublished resident
    /// table draft. OTP's application controller creates its own table during
    /// full boot, so an existing name is left untouched.
    ///
    /// # Panics
    ///
    /// Panics if the VM atom table cannot admit the required table atoms.
    pub fn init_otp_ac_tab_ets(&mut self) {
        use dreamvm_ets::ResidentEtsTableLookup;
        use dreamvm_term::{OwnedTermRolePath, PreparedTermBuildPlan};

        let ac_tab = self
            .env
            .atom_table
            .intern("ac_tab")
            .expect("atom table cap");
        if matches!(
            self.env.resident_ets_registry.resolve_name(ac_tab.atom()),
            ResidentEtsTableLookup::Live(_)
        ) {
            return;
        }

        let build_row = |setting: &'static str| -> Option<(OwnedTerm, OwnedTerm)> {
            let atoms = &self.env.atom_table;
            let env = atoms.intern("env").expect("atom table cap").atom().clone();
            let kernel = atoms
                .intern("kernel")
                .expect("atom table cap")
                .atom()
                .clone();
            let setting = atoms
                .intern(setting)
                .expect("atom table cap")
                .atom()
                .clone();
            let truth = atoms.intern("true").expect("atom table cap").atom().clone();
            let plan = PreparedTermBuildPlan::build(0, move |builder, _roots| {
                let env = builder.atom(env)?;
                let kernel = builder.atom(kernel)?;
                let setting = builder.atom(setting)?;
                let truth = builder.atom(truth)?;
                let key = builder.tuple(&[env, kernel, setting])?;
                let row = builder.tuple(&[key, truth])?;
                builder.select_result(row)
            })
            .ok()?;
            let (row, retirement_incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
                self.kernel.state().term_domain_lease(),
                plan,
                |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
            )
            .ok()?;
            if retirement_incident {
                return None;
            }
            let key_path = OwnedTermRolePath::root().tuple_field(0).ok()?;
            let mut selected = row
                .clone()
                .select_same_backing_roles(Box::new([key_path]))
                .ok()?
                .into_roles()
                .into_iter();
            let key = selected.next()?;
            if selected.next().is_some() {
                return None;
            }
            Some((key, row))
        };

        let (Some(connect_all), Some(prevent_overlapping_partitions)) = (
            build_row("connect_all"),
            build_row("prevent_overlapping_partitions"),
        ) else {
            tracing::warn!("the isolated ac_tab environment rows could not be built");
            return;
        };
        if let Err(reason) = self.env.resident_ets_registry.publish_synthetic_ac_tab(
            self.runtime_helper_pid.clone(),
            connect_all,
            prevent_overlapping_partitions,
        ) {
            tracing::warn!(?reason, "the isolated ac_tab table could not be published");
        }
    }

    /// Number of resident BEAM tasks owned by this scheduler's Store.
    ///
    /// This includes parked tasks, not only tasks currently present on a run
    /// queue. Task-less runtime helpers and native processes are not counted.
    pub fn process_count(&self) -> usize {
        self.kernel.beam_task_count()
    }

    /// Whether `pid` has a resident BEAM task in this scheduler's Store.
    ///
    /// The task may be runnable or parked. Task-less runtime helpers, native
    /// processes, and tasks resident on another scheduler return `false`.
    pub fn has_task(&self, pid: &DreamPid) -> bool {
        if pid
            .local_parts(self.kernel.state().identity_domain())
            .is_none()
        {
            return false;
        }
        matches!(
            self.kernel.resident_execution_kind(pid),
            Some(crate::resident_store::ResidentExecutionKind::Beam)
        )
    }

    // -----------------------------------------------------------------------
    // Crashdump / introspection snapshot
    // -----------------------------------------------------------------------

    /// Populate a crashdump from this scheduler and the VM state it shares.
    ///
    /// This synchronous convenience is intended for a scheduler that is
    /// quiescent on the calling thread, including single-scheduler tests. It
    /// includes only this scheduler's resident Store and port table.
    /// For a running VM, use [`Scheduler::crashdump_handle`]; that handle asks
    /// every scheduler owner for its local contribution without crossing the
    /// ownership boundary.
    ///
    /// The node/distribution section remains the composition root's concern.
    #[doc(hidden)]
    pub fn fill_quiescent_crashdump(&self, dump: &mut dreamvm_logging::CrashDump) {
        use dreamvm_logging::crashdump::{EtsTableInfo, ModuleInfo, ProcessInfo};

        // Atom table: the count for OTP's `Atoms:` header line and the names
        // for its `=atoms` section body (`erl_crash_dump.c`'s `dump_atoms`).
        dump.atom_count = Some(self.env.atom_table.len() as u64);
        dump.atoms = self
            .env
            .atom_table
            .names()
            .iter()
            .map(|name| name.to_string())
            .collect();

        // This method is called on the scheduler that initiated capture. OTP's
        // header reports that scheduler's real 1-based id; do not substitute
        // the primary scheduler when a sibling captures the dump.
        let scheduler_id = self.id.get();
        dump.triggering_thread = Some(format!("scheduler:{scheduler_id}"));

        // This synchronous path intentionally captures one scheduler. Running
        // multi-scheduler VMs use CrashDumpHandle's cooperative aggregation.
        dump.schedulers = vec![dreamvm_logging::crashdump::SchedulerInfo {
            id: scheduler_id,
            current_process: None,
            run_queue_len: Some(self.kernel.runnable_resident_count() as u64),
        }];

        // Per-process snapshot.
        //
        // `spawned_as`, `reductions`, and `stack_heap_words` come from the
        // layer-6 `ProcessSnapshot` (populated from Process and ProcessState
        // from `Process::initial_call`, `Process::reductions`, and the heap lens).
        //
        // `current_function` is derived from the resident's BEAM Task: each
        // process that has an active `Task` carries a `ProcessImpl` with the
        // live program counter (`ip`) and the current module (`dispatch_module`).
        // `DreamModule::function_at_ip` maps the ip back to the `FunctionIr`
        // whose body contains it -- the same lookup used by the stacktrace path.
        //
        // OTP: "Current call" in `erl_crash.dump` is written by
        // `erl_crash_dump.c::print_process_info` via `erts_lookup_function_info`
        // which walks the code index to map a pc to `{Module, Function, Arity}`.
        // This convenience API is restricted to a scheduler that is quiescent
        // on the calling thread. Keep its stopped snapshot visibly distinct
        // from the cooperative live path in `crashdump.rs`, which must enter
        // resident storage through `ResidentOps` at a scheduler slot boundary.
        let resident_pids = self.kernel.resident_pids();
        let current_functions = self.crashdump_current_functions(&resident_pids);
        dump.processes = self
            .kernel
            .resident_snapshot()
            .into_iter()
            .map(|s| {
                let current_function = current_functions.get(&s.pid).cloned();
                ProcessInfo {
                    pid: s.pid,
                    registered_name: s.registered_name,
                    state: s.state,
                    spawned_as: s.spawned_as,
                    current_function,
                    reductions: Some(s.reductions),
                    stack_heap_words: Some(s.stack_heap_words),
                    message_queue_len: Some(s.message_queue_len),
                }
            })
            .collect();

        // Loaded-module snapshot.
        //
        // Two sources cover the complete set of modules the VM can dispatch to:
        //
        // 1. `code_server`: the two-version registry (current + old). Populated
        //    by the boot path via `ensure_loaded` / `primLoad`. Includes old
        //    generations awaiting purge. Code size estimated from instruction
        //    count (each IR instruction = 1 machine word = 8 bytes on 64-bit).
        //
        // 2. `module_table`: the interpreter dispatch table. Populated by
        //    `register_module` (the direct-load path used for the boot driver,
        //    tests, and direct in-memory loads that bypass `code_server`).
        //    A module in `module_table` but not `code_server` appears here with
        //    `old_size_bytes: None`.
        //
        // The two sets overlap in production (boot populates both). The union
        // ensures the dump is complete under all load paths.
        //
        // OTP: "Loaded Module Information" in `erl_crash.dump` is written by
        // `print_loaded_modules` in `erl_crash_dump.c`, which walks the code
        // index emitting `=mod:<name>` sections with "Current size" and "Old
        // size" byte counts.
        {
            use std::collections::HashSet;

            let mut modules: Vec<ModuleInfo> = self
                .env
                .code_server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .module_snapshot()
                .into_iter()
                .map(|m| ModuleInfo {
                    name: m.name,
                    current_size_bytes: m.current_size_bytes,
                    old_size_bytes: m.old_size_bytes,
                })
                .collect();

            // Collect names already covered by code_server to avoid duplicates.
            let covered: HashSet<String> = modules.iter().map(|m| m.name.clone()).collect();

            // Supplement from the interpreter dispatch table: modules loaded
            // via `register_module` that did not go through `code_server`.
            // Crashdump assembly observes detached metadata from one immutable
            // publication snapshot and never acquires executable owners.
            let observations = self.env.modules.metadata_observations();
            for observation in observations {
                if !covered.contains(observation.name.as_str()) {
                    let name = observation.name.as_str().to_owned();
                    let size_bytes =
                        (observation.instruction_count * std::mem::size_of::<usize>()) as u64;
                    modules.push(ModuleInfo {
                        name,
                        current_size_bytes: Some(size_bytes),
                        old_size_bytes: None,
                    });
                }
            }
            dump.modules = modules;
        }

        match self.env.resident_ets_registry.snapshot_host_table_infos() {
            Ok(tables) => {
                dump.ets_tables = tables
                    .into_iter()
                    .map(|table| EtsTableInfo {
                        owner: table.owner.to_string(),
                        name: table.name.to_string(),
                        table_type: match table.table_type {
                            dreamvm_ets::TableType::Set => "set",
                            dreamvm_ets::TableType::OrderedSet => "ordered_set",
                            dreamvm_ets::TableType::Bag => "bag",
                            dreamvm_ets::TableType::DuplicateBag => "duplicate_bag",
                        }
                        .to_owned(),
                        object_count: Some(table.object_count as u64),
                        words: None,
                    })
                    .collect();
            }
            Err(reason) => tracing::warn!(?reason, "ETS crashdump snapshot unavailable"),
        }

        // Port snapshot (`=port:<Id>`). The scheduler is the sole owner of the
        // `PortTable`; `port_snapshot` is a read-only pass over its in-memory
        // maps. Covers the OS spawn / fd ports (full byte counters) and the
        // in-VM ram_file driver ports; ownerless IP-tracer sinks are omitted
        // (see `PortTable::port_snapshot`).
        //
        // OTP: `erl_crash_dump.c` walks the port table emitting `=port:<Id>`
        // blocks via `io.c::dump_port` (Slot / Connected / driver name /
        // Input / Output / Queue).
        dump.ports = self
            .io
            .port_table
            .port_snapshot()
            .into_iter()
            .map(|s| dreamvm_logging::crashdump::PortInfo {
                id: s.id,
                slot: Some(s.slot),
                connected_pid: Some(s.connected_pid),
                name: Some(s.name),
                binary_mode: s.binary_mode,
                input_bytes: s.input_bytes,
                output_bytes: s.output_bytes,
                queue_bytes: s.queue_bytes,
            })
            .collect();

        // Memory totals (`=memory`). DREAM has no `alloc_util` carrier
        // accounting, so it reports only the keys it can compose from VM state;
        // every other key stays `None` and the encoder omits its line.
        //
        // - `processes`: sum of per-process stack+heap words x 8 (the same
        //   heap lens the `=proc` sections report). A real aggregate of real
        //   per-process memory.
        // - `code`: sum of loaded-module current code sizes (the same figure
        //   the `=loaded_modules` total reports).
        //
        // `total` is left `None` rather than emit a partial sum that silently
        // omits the untracked carriers (system / binary / atom / ets).
        //
        // OTP: `erl_alloc.c` writes the `=memory` key/value lines
        // (`total`, `processes`, `system`, `atom`, `binary`, `code`, `ets`).
        {
            let processes_bytes: u64 = dump
                .processes
                .iter()
                .filter_map(|p| p.stack_heap_words)
                .map(|w| w.saturating_mul(8))
                .sum();
            let code_bytes: u64 = dump
                .modules
                .iter()
                .filter_map(|m| m.current_size_bytes)
                .sum();
            dump.memory = Some(dreamvm_logging::crashdump::MemoryStats {
                processes: Some(processes_bytes),
                code: Some(code_bytes),
                ..dreamvm_logging::crashdump::MemoryStats::default()
            });
        }
    }

    /// If `pid` was woken by a `receive ... after` timer firing, advance its
    /// interpreter IP to the post-receive `timeout` opcode so it runs the
    /// `after` clause on resume (A4).
    ///
    /// The process-state timeout projection returns `Some(ip)` only
    /// when `expire_timers` recorded a timeout for this process; a message
    /// arrival leaves it `None`, so the process resumes at the LoopRec IP that
    /// was stored when it parked. Idempotent: the IP is taken (cleared) here so
    /// a later wakeup-drain pass does not re-apply it.
    ///
    /// OTP: the proc-timer callback writes `c_p->def_arg_reg[0]` (the
    /// instruction after `wait_timeout`) into `c_p->i` on expiry
    /// (`emu/msg_instrs.tab` `wait.src`/`wait.int`).
    pub(crate) fn resume_after_timeout(&mut self, pid: &DreamPid) {
        if let Some(timeout_ip) = self.kernel.take_receive_timeout_resume_ip(pid) {
            self.kernel.with_beam_task_mut(pid, |task| {
                task.interp.ip = timeout_ip;
            });
        }
    }

    /// Set a process's scheduling priority and reflect it in the run queue.
    ///
    /// Updates the authoritative `Process.flags.priority`. The Store reads it
    /// when it republishes the resident's next run-lane membership. This is
    /// the wiring point for `process_flag(priority, P)`.
    ///
    /// OTP: `erts_set_process_priority` (`erl_process.c:9456-9470`).
    pub fn set_process_priority(&mut self, pid: &DreamPid, prio: dreamvm_process::ProcessPriority) {
        if pid
            .local_parts(self.kernel.state().identity_domain())
            .is_none()
        {
            return;
        }
        self.kernel.with_rescheduled_resident_mut(pid, |proc| {
            proc.flags.priority = prio;
        });
    }

    /// Re-enqueue a parked process that received a typed signal.
    ///
    /// In production this transition is driven by the `signal_wakeups` drain
    /// inside `run_one` (populated by `ProcessBifCtx` when a BIF calls
    /// `push_signal` on a target during a slot). This method exposes the same
    /// transition for integration tests that stage signals through scoped
    /// resident operations without an active BIF slot, including the
    /// production drain's parked arms. A `Suspended` process receives owner
    /// signal service without publishing its saved task, while a
    /// `TrapWaiting` process with a fatal or direct exit is routed through
    /// `interrupt_trap_with_exit_signal`, exactly as the in-slot drain routes
    /// it. Without those arms mirrored here, this call would silently no-op
    /// for targets whose `wake_eligible()` correctly refuses an ordinary
    /// wake.
    ///
    /// No-op if the process is not parked, has no interrupting exit while
    /// trap-parked, or is not resident in this Store.
    ///
    /// OTP: mirrors `erts_proc_notify_new_sig` in `erl_proc_sig_queue.c`,
    /// which transitions the receiving process `Waiting -> Runnable` whenever
    /// a non-message signal is enqueued in the outer queue.
    pub fn wake_for_signal(&mut self, pid: dreamvm_term::Pid) {
        let Some(_) = pid.local_parts(self.kernel.state().identity_domain()) else {
            return;
        };
        let pid_key = pid.clone();
        if matches!(
            self.kernel.resident_execution_kind(&pid),
            Some(crate::resident_store::ResidentExecutionKind::PendingSpawn)
        ) {
            return;
        }
        if !matches!(
            self.kernel.resident_execution_kind(&pid),
            Some(crate::resident_store::ResidentExecutionKind::Beam)
        ) {
            self.drain_taskless_process_work(&pid);
            // A fiber may have converted a lifecycle signal into a mailbox
            // message and become pollable. Runtime helpers and Rust hosts have
            // no run-queue entry to publish here.
            let _ = self.route_fiber_trap_wake(&pid);
            return;
        }
        if self
            .kernel
            .with_resident(&pid_key, |p| p.wake_eligible())
            .unwrap_or(false)
        {
            self.kernel.with_rescheduled_resident_mut(&pid_key, |proc| {
                proc.status = ProcessStatus::Runnable;
            });
            return;
        }
        if self
            .kernel
            .with_resident(&pid_key, |p| p.status == ProcessStatus::Suspended)
            .unwrap_or(false)
        {
            self.service_suspended_process_signals(&pid);
            return;
        }
        // The production signal drain's TrapWaiting arm (`run_loop/drain.rs`):
        // fatal exits and direct exit/2 interrupt. A trapped linked exit waits
        // for the I/O result, preserving OTP's signal ordering.
        let interrupt = self
            .kernel
            .with_resident(&pid_key, |p| {
                matches!(p.status, ProcessStatus::TrapWaiting)
                    && p.has_pending_trap_interrupt_exit()
            })
            .unwrap_or(false);
        if interrupt {
            self.interrupt_trap_with_exit_signal(&pid, &mut false);
        }
    }

    /// Apply the kernel env shutdown hooks before beginning the drain.
    ///
    /// Reads two keys from `application:get_env(kernel, ...)` and acts on each:
    ///
    /// * `shutdown_timeout` -- if set to a non-zero integer, overrides
    ///   `shutdown_time_ms` (the `-shutdown_time` CLI deadline) with the
    ///   env value.  Matches OTP `application_controller:terminate/2` lines
    ///   1271-1274 (`application_controller.erl`).
    ///
    /// * `shutdown_func = {Mod, Fun}` -- if set to a `{atom, atom}` tuple,
    ///   spawns a BEAM process calling `Mod:Fun(shutdown)` and drives it to
    ///   completion before the caller proceeds with `begin_shutdown_drain`.
    ///   The call is `catch Mod:Fun(Reason)` in OTP, so abnormal exits from
    ///   the function are tolerated.  Matches OTP
    ///   `application_controller:terminate/2` lines 1264-1270.
    ///
    /// # OTP reference
    ///
    /// `application_controller.erl:terminate/2` (lines 1264-1280):
    /// ```erlang
    /// terminate(Reason, S) ->
    ///     case application:get_env(kernel, shutdown_func) of
    ///         {ok, {M, F}} -> catch M:F(Reason);
    ///         _ -> ok
    ///     end,
    ///     ShutdownTimeout = case application:get_env(kernel, shutdown_timeout) of
    ///         undefined -> infinity;
    ///         {ok, T}   -> T
    ///     end,
    ///     foreach(fun({_AppName, Id}) when is_pid(Id) ->
    ///         ...
    ///         after ShutdownTimeout -> exit(Id, kill) ...
    ///     end, S#state.running), ...
    /// ```
    pub fn apply_kernel_shutdown_hooks(&mut self, shutdown_time_ms: &mut Option<u64>) {
        let _ = self.apply_kernel_shutdown_hooks_inner(shutdown_time_ms, None);
    }

    /// Apply kernel shutdown hooks under the same wall-clock deadline as the
    /// caller's subsequent drain.
    ///
    /// `started` is the beginning of the whole shutdown operation.
    /// `fallback_ms` applies when neither the caller nor kernel environment set
    /// `shutdown_time_ms`. Returns `false` if the deadline expires while the
    /// optional `shutdown_func` is running.
    pub fn apply_kernel_shutdown_hooks_bounded(
        &mut self,
        shutdown_time_ms: &mut Option<u64>,
        started: Instant,
        fallback_ms: u64,
    ) -> bool {
        self.apply_kernel_shutdown_hooks_inner(shutdown_time_ms, Some((started, fallback_ms)))
    }

    /// Apply the kernel environment's shutdown deadline when the caller did
    /// not provide one explicitly.
    ///
    /// Runtime owners use this before settling already-runnable work so the
    /// kernel deadline covers the whole graceful shutdown, not only the
    /// application-master teardown which follows it.
    pub fn apply_kernel_shutdown_timeout(&self, shutdown_time_ms: &mut Option<u64>) {
        let timeout_val = self
            .application_env_value("kernel", "shutdown_timeout")
            .and_then(Self::selected_positive_shutdown_ms);
        if let Some(ms) = timeout_val
            && shutdown_time_ms.is_none()
        {
            tracing::info!(
                shutdown_timeout_ms = ms,
                "kernel env: shutdown_timeout overrides shutdown_time deadline"
            );
            *shutdown_time_ms = Some(ms);
        }
    }

    fn apply_kernel_shutdown_hooks_inner(
        &mut self,
        shutdown_time_ms: &mut Option<u64>,
        bounded: Option<(Instant, u64)>,
    ) -> bool {
        // 1. Read shutdown_timeout: if set as a positive integer, override the
        //    `-shutdown_time` CLI value.  OTP uses it as a per-app wait in the
        //    AC terminate foreach loop; here we apply it to the overall drain
        //    deadline when no CLI value was provided (matching the intent of
        //    giving operators control via the kernel env).
        self.apply_kernel_shutdown_timeout(shutdown_time_ms);

        // A live OTP application controller owns shutdown_func and the ordered
        // application-master walk in its terminate callback. Running the hook
        // here as well would invoke it twice. Isolated schedulers without a
        // controller continue through the direct fallback below.
        if self.has_application_controller_shutdown_path() {
            return true;
        }

        // 2. Read shutdown_func: {Mod, Fun}.  If present and valid, spawn a
        //    BEAM process that calls Mod:Fun(shutdown) and drive it to
        //    completion before the caller hands off to begin_shutdown_drain.
        //    OTP: `catch M:F(Reason)` -- errors are non-fatal.

        let shutdown_func = self
            .application_env_value("kernel", "shutdown_func")
            .and_then(Self::selected_shutdown_func_atoms);

        let Some((mod_name, fun_name)) = shutdown_func else {
            return true;
        };

        let deadline = bounded.and_then(|(started, fallback_ms)| {
            started.checked_add(Duration::from_millis(
                shutdown_time_ms.unwrap_or(fallback_ms),
            ))
        });
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return false;
        }

        tracing::info!(
            module = %mod_name,
            function = %fun_name,
            "kernel env: calling shutdown_func before drain"
        );

        // Intern the module and function atoms.
        let mod_idx = match self.env.atom_table.intern(&mod_name) {
            Ok(idx) => idx,
            Err(_) => {
                tracing::warn!("shutdown_func: atom table full; skipping {mod_name}:{fun_name}");
                return true;
            }
        };
        let fun_idx = match self.env.atom_table.intern(&fun_name) {
            Ok(idx) => idx,
            Err(_) => {
                tracing::warn!("shutdown_func: atom table full; skipping {mod_name}:{fun_name}");
                return true;
            }
        };

        // Resolve the module from the dispatch table.  If it is not loaded we
        // skip the call (mirrors OTP `catch` semantics on an undefined module:
        // the error is swallowed, shutdown proceeds normally).
        let dm = match self.acquire_current_dispatch_module(&mod_idx) {
            Some(module) => module,
            None => {
                tracing::warn!("shutdown_func: module {mod_name} not loaded; skipping hook");
                return true;
            }
        };

        // Build the `shutdown` atom argument (OTP passes `Reason`).

        let shutdown_arg = OwnedTerm::portable_atom(erly_symbols::Atom::known("shutdown"));

        // Spawn Mod:Fun(shutdown) as an ordinary transient process.
        let hook_pid = match self.try_spawn_activated_module(
            dm,
            EntryPoint {
                function: fun_idx,
                args: vec![shutdown_arg],
            },
            SpawnOpts::default(),
        ) {
            Ok(pid) => pid,
            Err(error) => {
                tracing::warn!(
                    %error,
                    "shutdown_func {mod_name}:{fun_name}/1 could not be spawned; skipping hook"
                );
                return true;
            }
        };

        // Drive until the hook process exits or the slot budget is exhausted.
        // OTP uses `catch`, so any exit reason (normal or abnormal) is fine.
        // Budget: generous but bounded to prevent a wedged shutdown_func
        // from hanging the node indefinitely.
        const SHUTDOWN_FUNC_SLOT_BUDGET: usize = 500_000;
        for _ in 0..SHUTDOWN_FUNC_SLOT_BUDGET {
            let result = loop {
                let result = self.run_one();
                if matches!(
                    result,
                    RunResult::ResidentActionWait(_)
                        | RunResult::ProfileDeliveryWait
                        | RunResult::TraceLifecycleWait
                ) {
                    self.park_for_io(10);
                    continue;
                }
                break result;
            };
            match result {
                RunResult::Exited(pid, _, _) if pid == hook_pid => {
                    tracing::debug!("shutdown_func {mod_name}:{fun_name}/1 completed");
                    return true;
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => return true,
                RunResult::ProcessCapacityWait(wait) => {
                    self.park_for_process_capacity(wait);
                }
                _ => {}
            }
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return false;
            }
        }
        tracing::warn!(
            "shutdown_func {mod_name}:{fun_name}/1 did not complete within \
             {SHUTDOWN_FUNC_SLOT_BUDGET} slots; proceeding with drain"
        );
        true
    }

    /// Enqueue `exit(Master, shutdown)` to every running application master,
    /// preparing for a graceful teardown drain.
    ///
    /// Call once after receiving the shutdown signal, then drive `run_one()`
    /// until `Drained` or `NodeTerminated` or `HaltRequested` to complete
    /// the drain.
    ///
    /// OTP: mirrors `application_controller:terminate/2`
    /// (`application_controller.erl:1263`) which sends shutdown to every
    /// running master; and `init.erl:shutdown_pids/4` which drives the drain
    /// loop bounded by the `-shutdown_time` flag.
    ///
    /// # Panics
    ///
    /// Panics if an unwind-abandoned resident lease cannot be settled on the
    /// Store's claimed home before shutdown starts.
    pub fn begin_shutdown_drain(&mut self) {
        self.kernel
            .settle_resident_recovery()
            .expect("shutdown restores any unwind-abandoned resident lease");
        self.native_resource_domain.begin_stopping();
        self.deliver_node_teardown();
    }

    /// Whether original hosted terminal or driver retirement custody remains.
    #[doc(hidden)]
    pub fn hosted_shutdown_pending(&self) -> bool {
        self.kernel.hosted_shutdown_pending()
    }

    /// Returns `true` when the resident Store holds no live processes.
    ///
    /// Note: `Scheduler::new` always spawns a task-less runtime helper, so this
    /// returns `false` on any freshly-constructed
    /// scheduler. To ask whether the scheduler can run a process now, use
    /// [`Self::has_runnable_work`] or inspect [`RunResult::Drained`] from
    /// [`Self::run_one`].
    pub fn is_resident_store_empty(&self) -> bool {
        self.kernel.has_no_residents()
    }

    /// Activate a portable unit-test module without publishing it.
    #[cfg(test)]
    pub(crate) fn activate_test_module_unpublished(
        &mut self,
        module: DreamModule,
    ) -> Arc<ActivatedExecutionModule> {
        activate_test_module_for_state(self.kernel.state(), module)
    }
}

/// Activate one portable test module in an exact process-state VM domain.
///
/// Unit fixtures that construct a `Task` without a full `Scheduler` still
/// require the same activated execution owner as production. This helper
/// creates no dispatch or callable publication authority.
#[cfg(test)]
pub(crate) fn activate_test_module_for_state(
    state: &dreamvm_process::ProcessState,
    module: DreamModule,
) -> Arc<ActivatedExecutionModule> {
    let module = Arc::new(module);
    let mut code_server = CodeServer::new(state.identity_domain().clone(), state.arc_atom_table());

    #[cfg(not(target_pointer_width = "64"))]
    {
        code_server
            .activate_default_direct(module)
            .expect("portable test module activates in its exact VM domain")
    }

    #[cfg(target_pointer_width = "64")]
    {
        let info = module.loaded_info();
        let mut claim = code_server
            .reserve_module_activation(module, info, None)
            .expect("portable test module reserves its exact activation");
        claim
            .prepare_activation(state.term_domain_lease())
            .expect("portable test module prepares its selected image");
        let candidate = claim
            .into_prepared()
            .expect("prepared test activation retains its exact candidate");
        code_server
            .complete_activated_direct(candidate)
            .unwrap_or_else(|rejection| {
                panic!(
                    "portable test module activation must complete: {}",
                    rejection.error()
                )
            })
    }
}

/// Activate one portable test module in an exact process-table VM domain.
#[cfg(test)]
pub(crate) fn activate_test_module_for_table(
    table: &dreamvm_process::ProcessTable,
    module: DreamModule,
) -> Arc<ActivatedExecutionModule> {
    let module = Arc::new(module);
    let mut code_server = CodeServer::new(table.identity_domain().clone(), table.arc_atom_table());

    #[cfg(not(target_pointer_width = "64"))]
    {
        code_server
            .activate_default_direct(module)
            .expect("portable test module activates in its exact VM domain")
    }

    #[cfg(target_pointer_width = "64")]
    {
        let info = module.loaded_info();
        let mut claim = code_server
            .reserve_module_activation(module, info, None)
            .expect("portable test module reserves its exact activation");
        claim
            .prepare_activation(table.term_domain_lease())
            .expect("portable test module prepares its selected image");
        let candidate = claim
            .into_prepared()
            .expect("prepared test activation retains its exact candidate");
        code_server
            .complete_activated_direct(candidate)
            .unwrap_or_else(|rejection| {
                panic!(
                    "portable test module activation must complete: {}",
                    rejection.error()
                )
            })
    }
}

/// Build the minimal portable module used by scheduler ownership fixtures.
#[cfg(test)]
pub(crate) fn portable_return_test_module(name: &str) -> DreamModule {
    let module_name = name
        .parse::<erly_symbols::Atom>()
        .expect("test module name is a canonical atom");
    let atom_image = dreamvm_ir::PortableModuleAtomImage::new(vec![module_name.clone()])
        .expect("test module atom image contains one canonical identity");
    let module_locus = atom_image
        .locus_of(&module_name)
        .expect("test module name belongs to its atom image");
    DreamModule::with_defaults(
        atom_image,
        module_locus,
        vec![],
        vec![dreamvm_ir::Instruction::Return],
        dreamvm_ir::LabelOffsets::from_iter([(dreamvm_ir::Label(1), 0)]),
    )
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Mutex, mpsc};

    use super::*;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_bif_erlang::BifTable;
    use dreamvm_ir::{
        DreamModule, ExtFunc, FunctionIr, Instruction, Label, ModuleAtomIndex, ModuleValue,
        Operand, PortableModuleAtomImage, Register,
    };
    use dreamvm_process::{ProcessPriority, SpawnOpts};
    use dreamvm_resources::{DistEvent, NifResource, OnOwnerDown, Resource, ResourceOwnerError};
    use dreamvm_term::{AtomIndex, Pid as DreamPid, Ref as DreamRef};

    // The ordinary loaded tracer NIF boundary contains a Rust panic as its
    // genuine rust_panic outcome. The accepted Home start must still finish.
    mod start_callback_probe {
        use std::sync::atomic::{AtomicUsize, Ordering};
        pub(super) static OPEN: AtomicUsize = AtomicUsize::new(0);
        pub(super) static OUT: AtomicUsize = AtomicUsize::new(0);
        rustler::atoms! { open, out, trace, ok }
        #[rustler::nif]
        fn enabled(
            _tag: rustler::Atom,
            _state: rustler::Term<'_>,
            _subject: rustler::Term<'_>,
        ) -> rustler::Atom {
            trace()
        }
        #[rustler::nif(name = "trace")]
        fn emit<'a>(
            env: rustler::Env<'a>,
            tag: rustler::Atom,
            state: rustler::Term<'a>,
            subject: rustler::Term<'a>,
            message: rustler::Term<'a>,
            _options: rustler::Term<'a>,
        ) -> rustler::NifResult<rustler::Atom> {
            if tag == open() {
                OPEN.fetch_add(1, Ordering::SeqCst);
                panic!("original Open tracer callback failure");
            }
            if tag == out() {
                OUT.fetch_add(1, Ordering::SeqCst);
            }
            let observer: rustler::LocalPid = state.decode()?;
            env.send(&observer, (trace(), subject, tag, message))
                .map_err(|_| rustler::Error::BadArg)?;
            Ok(ok())
        }
    }

    // Both sources enter the real Home FIFO before either reads the Port row.
    // The second probe must observe the first accepted publication, including
    // when the original service actor no longer has a resident body.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn port_trace_home_serializes_original_requests_before_probing() {
        use dreamvm_bif_traits::SelectedTraceAdmissionCohort;
        use dreamvm_error::{
            SelectedTraceChangeOutcome as Outcome, YieldingTrace4Purpose, YieldingTrace4Request,
            YieldingTraceDestination, YieldingTraceTarget,
        };
        use dreamvm_node_substrate::selected_port_trace_mutation::SelectedPortTraceMutation;
        use dreamvm_process::{SelectedTraceChangeAck, SelectedTraceChangeRequest, Signal};
        use std::future::Future;
        use std::pin::Pin;
        use std::task::{Context, Poll, Waker};

        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let mut sched =
            Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
        sched
            .kernel
            .claim_resident_home()
            .expect("original physical Home");
        let domain = sched.vm_identity_domain().clone();
        let actor = domain.mint_pid(901, 0).expect("local absent actor");
        let port = sched
            .port_table_mut()
            .open_port(
                &dreamvm_port::PortConfig {
                    program: "/bin/cat".into(),
                    binary_mode: true,
                    ..Default::default()
                },
                actor.clone(),
                &tokio::runtime::Handle::current(),
            )
            .expect("original live Port");
        let admission = match crate::selected_tracer_callback::admit_selected_trace_transaction(
            &sched.env.code_server,
            &sched.env.bifs.bif_table,
            &sched.env.bifs.process_bif_table,
            &domain,
        )
        .expect("original code permission")
        {
            crate::selected_tracer_callback::SelectedTracerAdmissionProgress::Admitted(value) => {
                value
            }
            _ => panic!("fresh code owner admits the trace transaction"),
        };
        let admission: Arc<dyn SelectedTraceAdmissionCohort> = admission;
        let mut waits = Vec::new();
        for enable in [true, false] {
            let (ack, wait) = SelectedTraceChangeAck::channel();
            waits.push(wait);
            let source = SelectedTraceChangeRequest {
                request: YieldingTrace4Request {
                    purpose: YieldingTrace4Purpose::Ordinary,
                    session_id: dreamvm_trace::registry::SESSION_DEFAULT,
                    target: YieldingTraceTarget::Port(port.clone()),
                    enable,
                    flags: dreamvm_trace::flags::TRACE_PORTS,
                    destination: enable.then(|| YieldingTraceDestination::Process(actor.clone())),
                },
                session: None,
                admission: Some(Arc::clone(&admission)),
                probe: None,
                ack,
            };
            let transfer = SelectedPortTraceMutation::new(
                domain.clone(),
                actor.clone(),
                Box::new(Signal::SelectedTraceChange { request: source }),
            );
            sched
                .raw_host_op_sender()
                .send_recovering(dreamvm_node_substrate::HostOp::SelectedPortTraceMutation(
                    transfer,
                ))
                .expect("same original Home ingress");
        }
        let mut context = Context::from_waker(Waker::noop());
        for wait in &mut waits {
            assert_eq!(Pin::new(wait).poll(&mut context), Poll::Pending);
        }
        for _ in 0..64 {
            let _ = sched.run_one();
            if waits
                .iter_mut()
                .all(|wait| matches!(Pin::new(wait).poll(&mut context), Poll::Ready(_)))
            {
                break;
            }
        }
        for wait in &mut waits {
            assert_eq!(
                Pin::new(wait).poll(&mut context),
                Poll::Ready(Outcome::Applied { changed: false })
            );
        }
        let registries = sched.vm_registries();
        {
            let sessions = registries.trace.read().expect("trace observation");
            assert!(
                !sessions
                    .get(dreamvm_trace::registry::SESSION_DEFAULT)
                    .expect("default session")
                    .selected_port_tracees
                    .contains_key(&port)
            );
        }
        // Exercise the newly retained input phase through the same real Home
        // ingress. The installed OS driver closes only after RECEIVE has
        // published the original {Caller,close} input to a resident tracer.
        let tracer = sched.test_admit_resident(SpawnOpts::default());
        let (ack, mut wait) = SelectedTraceChangeAck::channel();
        let source = SelectedTraceChangeRequest {
            request: YieldingTrace4Request {
                purpose: YieldingTrace4Purpose::Ordinary,
                session_id: dreamvm_trace::registry::SESSION_DEFAULT,
                target: YieldingTraceTarget::Port(port.clone()),
                enable: true,
                flags: dreamvm_trace::flags::TRACE_RECEIVE
                    | dreamvm_trace::flags::TRACE_SCHED_PORTS,
                destination: Some(YieldingTraceDestination::Process(tracer.clone())),
            },
            session: None,
            admission: Some(Arc::clone(&admission)),
            probe: None,
            ack,
        };
        sched
            .raw_host_op_sender()
            .send_recovering(dreamvm_node_substrate::HostOp::SelectedPortTraceMutation(
                SelectedPortTraceMutation::new(
                    domain.clone(),
                    actor.clone(),
                    Box::new(Signal::SelectedTraceChange { request: source }),
                ),
            ))
            .expect("original RECEIVE association ingress");
        for _ in 0..64 {
            let _ = sched.run_one();
            if matches!(Pin::new(&mut wait).poll(&mut context), Poll::Ready(_)) {
                break;
            }
        }
        assert_eq!(
            Pin::new(&mut wait).poll(&mut context),
            Poll::Ready(Outcome::Applied { changed: false })
        );
        // Drive a real queued non-bang connect through the same Home. Its
        // message-free input emits SCHEDULE around the operation, then the
        // RECEIVE trace follows the committed owner change.
        let (connect_reply_tx, connect_reply_rx) = std::sync::mpsc::channel();
        let connect_caller = dreamvm_node_substrate::ResidentHostEffects::try_bind_current(
            dreamvm_node_substrate::HostOpSender::without_wake_in_domain(
                connect_reply_tx,
                domain.clone(),
            )
            .with_pid_directory(sched.kernel.state().pid_directory_handle()),
            tracer.clone(),
        )
        .unwrap();
        sched
            .raw_host_op_sender()
            .send_recovering(dreamvm_node_substrate::HostOp::SelectedPortHome(Box::new(
                dreamvm_node_substrate::selected_port_home::SelectedPortHomeRequest {
                    command_execution: dreamvm_node_substrate::selected_port_home::SelectedPortCommandExecution::Queued,
                    port: port.clone(),
                    resume_ip: 16,
                    call: dreamvm_node_substrate::selected_port_home::SelectedPortHomeCall::Call(
                        dreamvm_port::ResidentPortCall::Connect {
                            port: port.clone(),
                            new_owner: tracer.clone(),
                        },
                    ),
                    completion: connect_caller.into(),
                },
            )))
            .expect("original non-bang connect Home ingress");
        {
            use erly_etf::Term;
            use erly_symbols::Atom;
            let atom = |name| Term::Atom(Atom::known(name));
            let schedule = |tag| {
                Term::Tuple(vec![
                    atom("trace"),
                    Term::Port(port.to_erly()),
                    atom(tag),
                    Term::Integer(0),
                ])
            };
            let expected = vec![
                schedule("in"),
                Term::Tuple(vec![
                    atom("trace"),
                    Term::Port(port.to_erly()),
                    atom("receive"),
                    Term::Tuple(vec![
                        Term::Pid(tracer.to_erly()),
                        Term::Tuple(vec![atom("connect"), Term::Pid(tracer.to_erly())]),
                    ]),
                ]),
                schedule("out"),
            ];
            let mut observed = Vec::new();
            let mut completion = None;
            for _ in 0..1000 {
                let _ = sched.run_one();
                match sched.test_take_mailbox_message(&tracer) {
                    Ok(Some(message)) => {
                        let mut value = dreamvm_etf::owned_to_etf(message).unwrap();
                        if let Term::Tuple(fields) = &mut value
                            && fields.len() == 4
                            && fields[3] == Term::SmallInteger(0)
                        {
                            fields[3] = Term::Integer(0);
                        }
                        if value == expected[1] {
                            assert_eq!(
                                sched.io.port_table.owner_snapshot(&port).unwrap(),
                                Some(tracer.clone()),
                                "non-bang RECEIVE follows the committed owner change"
                            );
                        }
                        observed.push(value);
                    }
                    Ok(None)
                    | Err(crate::process_kernel::SelectedFileDeviceMailboxTakeFailure::Source(
                        dreamvm_process::ResidentNativeMailboxTakeFailure::Pending,
                    )) => {}
                    Err(error) => panic!("original connect trace observation failed: {error:?}"),
                }
                if completion.is_none() {
                    completion = connect_reply_rx.try_recv().ok();
                }
                if completion.is_some() && observed.len() == expected.len() {
                    break;
                }
                tokio::task::yield_now().await;
            }
            assert_eq!(
                observed, expected,
                "connect preserves SCHEDULE/RECEIVE order"
            );
            let dreamvm_node_substrate::HostOp::Resident { subject, op, .. } =
                completion.expect("original non-bang connect completion")
            else {
                panic!("the original caller receives its connect completion");
            };
            let dreamvm_node_substrate::ResidentHostOp::PortHomeCompleted(completion) = *op else {
                panic!("the original caller receives its connect completion");
            };
            assert_eq!(subject, tracer);
            assert!(completion.incident.is_none());
            assert!(matches!(
                completion.result,
                dreamvm_node_substrate::selected_port_home::SelectedPortHomeResult::Call(Ok(_))
            ));
            assert_eq!(
                sched.io.port_table.owner_snapshot(&port).unwrap(),
                Some(tracer.clone()),
                "original connect installs its target owner"
            );
            let identity =
                dreamvm_trace::registry::SelectedPortTraceIdentity::qualify(&port, &domain)
                    .expect("original connect Port identity");
            let displaced = {
                let mut sessions = registries.trace_write();
                let reservation = sessions
                    .reserve_selected_port_tracee(dreamvm_trace::registry::SESSION_DEFAULT, 1)
                    .unwrap();
                sessions
                    .publish_selected_port_tracee(
                        &reservation,
                        &identity,
                        &domain,
                        dreamvm_trace::registry::SelectedTraceePublication::Set {
                            flags: dreamvm_trace::flags::TRACE_RECEIVE,
                            association: dreamvm_trace::registry::SelectedTraceeAssociation::Direct(
                                dreamvm_trace::registry::SelectedTraceDestination::Process(
                                    tracer.clone(),
                                ),
                            ),
                        },
                    )
                    .unwrap()
            };
            drop(displaced);
        }
        let source_plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
            let nil = builder.nil()?;
            let a = builder.small(i64::from(b'a'))?;
            let a_tail = builder.cons(a, nil)?;
            let l = builder.small(i64::from(b'l'))?;
            let inner = builder.cons(l, a_tail)?;
            let binary =
                builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(b"t\n".to_vec()))?;
            let binary_tail = builder.cons(binary, nil)?;
            let inner_tail = builder.cons(inner, binary_tail)?;
            let f = builder.small(i64::from(b'f'))?;
            let source = builder.cons(f, inner_tail)?;
            builder.select_result(source)
        })
        .unwrap();
        let (source, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
            sched.kernel.state().term_domain_lease(),
            source_plan,
            |atom: erly_symbols::Atom| sched.atom_table().intern(atom.as_str()),
        )
        .unwrap();
        assert!(!incident);
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        let caller = dreamvm_node_substrate::ResidentHostEffects::try_bind_current(
            dreamvm_node_substrate::HostOpSender::without_wake_in_domain(reply_tx, domain.clone())
                .with_pid_directory(sched.kernel.state().pid_directory_handle()),
            tracer.clone(),
        )
        .unwrap();
        sched.raw_host_op_sender().send_recovering(
            dreamvm_node_substrate::HostOp::SelectedPortHome(Box::new(
                dreamvm_node_substrate::selected_port_home::SelectedPortHomeRequest {
            command_execution: dreamvm_node_substrate::selected_port_home::SelectedPortCommandExecution::Queued,
                    port: port.clone(), resume_ip: 17,
                    call: dreamvm_node_substrate::selected_port_home::SelectedPortHomeCall::CommandSource {
                        data: source,
                        policy: dreamvm_port::ResidentPortCommandPolicy::default(),
                        return_role: dreamvm_port::ResidentPortReturnRole::True,
                    },
                    completion: caller.into(),
                },
            )),
        ).expect("original flat command Home ingress");
        let mut completion = None;
        for _ in 0..64 {
            let _ = sched.run_one();
            if let Ok(op) = reply_rx.try_recv() {
                completion = Some(op);
                break;
            }
        }
        let dreamvm_node_substrate::HostOp::Resident { subject, op, .. } =
            completion.expect("actual original caller completion")
        else {
            panic!("the original command returns only its resident Home completion");
        };
        let dreamvm_node_substrate::ResidentHostOp::PortHomeCompleted(mut completion) = *op else {
            panic!("the original command returns only its resident Home completion");
        };
        assert_eq!(subject, tracer);
        assert_eq!(completion.port, port);
        assert_eq!(completion.resume_ip, 17);
        assert!(completion.incident.is_none());
        let dreamvm_node_substrate::selected_port_home::SelectedPortHomeResult::Call(Ok(
            ref mut terminal,
        )) = completion.result
        else {
            panic!("actual OS command completes successfully");
        };
        let (outcome, suspended, role) = terminal.take_write().unwrap();
        assert!(!suspended);
        assert_eq!(role, dreamvm_port::ResidentPortReturnRole::True);
        let dreamvm_port::SelectedPortWriteOutcome::Command(
            dreamvm_resources::native_trap::SelectedTrapAdmission::Trap(future),
        ) = outcome
        else {
            panic!("the original OS worker owns its real write trap");
        };
        let dreamvm_error::TrapCompletion::Resume(recipe) =
            tokio::time::timeout(std::time::Duration::from_secs(1), future)
                .await
                .expect("the original cat write completes");
        // Physical echo proves the successful write independently of the opaque
        // destination recipe. Existing BEAM command proofs cover its true return.
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(recipe))).is_ok());
        completion.retire().unwrap();
        let expected_input = erly_etf::Term::Tuple(vec![
            erly_etf::Term::Atom(erly_symbols::Atom::known("trace")),
            erly_etf::Term::Port(port.to_erly()),
            erly_etf::Term::Atom(erly_symbols::Atom::known("receive")),
            erly_etf::Term::Tuple(vec![
                erly_etf::Term::Pid(tracer.to_erly()),
                erly_etf::Term::Tuple(vec![
                    erly_etf::Term::Atom(erly_symbols::Atom::known("command")),
                    erly_etf::Term::Binary(b"flat\n".to_vec()),
                ]),
            ]),
        ]);
        let expected_echo = erly_etf::Term::Tuple(vec![
            erly_etf::Term::Port(port.to_erly()),
            erly_etf::Term::Tuple(vec![
                erly_etf::Term::Atom(erly_symbols::Atom::known("data")),
                erly_etf::Term::Binary(b"flat\n".to_vec()),
            ]),
        ]);
        let mut input_seen = false;
        let mut echo_seen = false;
        for _ in 0..1000 {
            let _ = sched.run_one();
            match sched.test_take_mailbox_message(&tracer) {
                Ok(Some(message)) => {
                    let value = dreamvm_etf::owned_to_etf(message).unwrap();
                    if value == expected_input {
                        assert!(!input_seen, "the original command emits RECEIVE once");
                        input_seen = true;
                    } else {
                        assert_eq!(value, expected_echo);
                        assert!(!echo_seen, "the original driver echoes the command once");
                        assert!(input_seen, "RECEIVE precedes the actual driver output");
                        echo_seen = true;
                    }
                }
                Ok(None) => {}
                Err(crate::process_kernel::SelectedFileDeviceMailboxTakeFailure::Source(
                    dreamvm_process::ResidentNativeMailboxTakeFailure::Pending,
                )) => {}
                Err(error) => panic!("original flat command observation failed: {error:?}"),
            }
            if input_seen && echo_seen {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        assert!(
            input_seen && echo_seen,
            "the same source reaches RECEIVE and the real cat worker"
        );
        assert!(
            reply_rx.try_recv().is_err(),
            "one original command completion"
        );
        // The owning pipe proof qualifies one completed raw buffer. This real
        // OS driver reuses the same Home engine for its framed SEND arrivals.
        {
            use erly_etf::Term;
            use erly_symbols::Atom;
            let line_port = sched
                .port_table_mut()
                .open_port(
                    &dreamvm_port::PortConfig {
                        program: "/bin/sh".into(),
                        args: vec!["-c".into(), "printf 'flat\\n'; read ignored".into()],
                        binary_mode: true,
                        eof: true,
                        packet: dreamvm_port::PacketMode::Line(2),
                        ..Default::default()
                    },
                    tracer.clone(),
                    &tokio::runtime::Handle::current(),
                )
                .expect("real OS line driver");
            let identity =
                dreamvm_trace::registry::SelectedPortTraceIdentity::qualify(&line_port, &domain)
                    .expect("same VM Port source");
            {
                let registries = sched.vm_registries();
                let mut sessions = registries.trace_write();
                assert!(sched.io.port_table.is_port_open(&line_port).unwrap());
                let reservation = sessions
                    .reserve_selected_port_tracee(dreamvm_trace::registry::SESSION_DEFAULT, 1)
                    .unwrap();
                let displaced = sessions
                    .publish_selected_port_tracee(
                        &reservation,
                        &identity,
                        &domain,
                        dreamvm_trace::registry::SelectedTraceePublication::Set {
                            flags: dreamvm_trace::flags::TRACE_SEND
                                | dreamvm_trace::flags::TRACE_SCHED_PORTS,
                            association: dreamvm_trace::registry::SelectedTraceeAssociation::Direct(
                                dreamvm_trace::registry::SelectedTraceDestination::Process(
                                    tracer.clone(),
                                ),
                            ),
                        },
                    )
                    .unwrap();
                drop(sessions);
                drop(displaced);
                drop(reservation);
            }
            let atom = |name| Term::Atom(Atom::known(name));
            let line = |tag, bytes: &[u8]| {
                Term::Tuple(vec![
                    Term::Port(line_port.to_erly()),
                    Term::Tuple(vec![
                        atom("data"),
                        Term::Tuple(vec![atom(tag), Term::Binary(bytes.to_vec())]),
                    ]),
                ])
            };
            let first = line("noeol", b"fl");
            let second = line("eol", b"at");
            let scheduling = |tag| {
                Term::Tuple(vec![
                    atom("trace"),
                    Term::Port(line_port.to_erly()),
                    atom(tag),
                    Term::Integer(0),
                ])
            };
            let send = |message: Term| {
                Term::Tuple(vec![
                    atom("trace"),
                    Term::Port(line_port.to_erly()),
                    atom("send"),
                    message,
                    Term::Pid(tracer.to_erly()),
                ])
            };
            let expected = vec![send(first.clone()), first, send(second.clone()), second];
            let mut inside_input = false;
            let mut completed_output = false;
            let mut observed = Vec::new();
            for _ in 0..1000 {
                let _ = sched.run_one();
                match sched.test_take_mailbox_message(&tracer) {
                    Ok(Some(message)) => {
                        let mut value = dreamvm_etf::owned_to_etf(message).unwrap();
                        if let Term::Tuple(fields) = &mut value
                            && fields.len() == 4
                            && fields[3] == Term::SmallInteger(0)
                        {
                            fields[3] = Term::Integer(0);
                        }
                        if value == scheduling("in") {
                            assert!(!inside_input, "original input episodes do not nest");
                            inside_input = true;
                        } else if value == scheduling("out") {
                            assert!(inside_input, "Out completes its admitted input");
                            inside_input = false;
                            completed_output = observed.len() == expected.len();
                        } else {
                            assert!(
                                inside_input,
                                "each SEND and actual arrival is inside its input callback"
                            );
                            observed.push(value);
                        }
                    }
                    Ok(None) => {}
                    Err(crate::process_kernel::SelectedFileDeviceMailboxTakeFailure::Source(
                        dreamvm_process::ResidentNativeMailboxTakeFailure::Pending,
                    )) => {}
                    Err(error) => panic!("original OS callback observation failed: {error:?}"),
                }
                if completed_output {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
            assert!(completed_output, "the original final output reaches Out");
            assert_eq!(
                observed, expected,
                "qualified input episodes bracket both original SEND arrivals"
            );
            sched
                .port_table_mut()
                .close_port(&line_port)
                .unwrap()
                .unwrap()
                .retire_port_data()
                .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
        }
        let receipt =
            dreamvm_port::PortOwnerExitReceipt::new(Arc::clone(sched.io.port_table.data_notify()));
        sched.raw_host_op_sender().send_recovering(
            dreamvm_node_substrate::HostOp::SelectedPortHome(Box::new(
                dreamvm_node_substrate::selected_port_home::SelectedPortHomeRequest {
            command_execution: dreamvm_node_substrate::selected_port_home::SelectedPortCommandExecution::Queued,
                    port: port.clone(),
                    resume_ip: 0,
                    call: dreamvm_node_substrate::selected_port_home::SelectedPortHomeCall::Call(
                        dreamvm_port::ResidentPortCall::Close { port: port.clone() },
                    ),
                    completion: dreamvm_node_substrate::selected_port_home::SelectedPortHomeDestination::OwnerExit {
                        subject: actor.clone(),
                        domain: domain.clone(),
                        receipt: dreamvm_node_substrate::selected_port_home::SelectedPortOwnerExitCompletion(receipt.clone()),
                    },
                },
            )),
        ).expect("original close ingress");
        let mut observed_input_before_close = false;
        for _ in 0..64 {
            let _ = sched.run_one();
            let messages = sched
                .test_with_resident(&tracer, |process| process.inbox.message_len())
                .expect("original tracer remains live");
            let live = sched.io.port_table.is_port_open(&port).unwrap();
            observed_input_before_close |= live && messages == 1;
            if !live {
                assert_eq!(
                    messages, 1,
                    "close effect follows actual RECEIVE publication"
                );
            }
            if receipt.is_settled() {
                break;
            }
        }
        assert!(
            observed_input_before_close,
            "the input callback completes while the original driver is still live"
        );
        assert!(receipt.is_settled(), "the same close completion retires");
        assert!(!sched.io.port_table.is_port_open(&port).unwrap());
        let mut message = None;
        for _ in 0..64 {
            match sched.test_take_mailbox_message(&tracer) {
                Ok(value) => {
                    message = value;
                    break;
                }
                Err(crate::process_kernel::SelectedFileDeviceMailboxTakeFailure::Source(
                    dreamvm_process::ResidentNativeMailboxTakeFailure::Pending,
                )) => {}
                Err(error) => panic!("original input observation failed: {error:?}"),
            }
        }
        assert_eq!(
            dreamvm_etf::owned_to_etf(message.expect("original RECEIVE message")).unwrap(),
            erly_etf::Term::Tuple(vec![
                erly_etf::Term::Atom(erly_symbols::Atom::known("trace")),
                erly_etf::Term::Port(port.to_erly()),
                erly_etf::Term::Atom(erly_symbols::Atom::known("receive")),
                erly_etf::Term::Tuple(vec![
                    erly_etf::Term::Pid(actor.to_erly()),
                    erly_etf::Term::Atom(erly_symbols::Atom::known("close")),
                ]),
            ])
        );
        admission
            .retire()
            .expect("original code admission retires offloan");
        // The same real Home also owns ordinary driver start before its
        // callback prefix. A real loaded caller keeps its prepared result in
        // the inventoried interpreter holder, not in this test observer.
        {
            use dreamvm_trace::registry::{
                SelectedTraceDestination, SelectedTraceeAssociation, SelectedTraceePublication,
            };
            use erly_symbols::Atom;
            fn take_start(sched: &mut Scheduler, tracer: &DreamPid) -> Option<erly_etf::Term> {
                for _ in 0..64 {
                    match sched.test_take_mailbox_message(tracer) {
                        Ok(value) => {
                            return value.map(|value| dreamvm_etf::owned_to_etf(value).unwrap());
                        }
                        Err(
                            crate::process_kernel::SelectedFileDeviceMailboxTakeFailure::Source(
                                dreamvm_process::ResidentNativeMailboxTakeFailure::Pending,
                            ),
                        ) => {}
                        Err(error) => panic!("original start observation failed: {error:?}"),
                    }
                }
                panic!("original start mailbox detach settles")
            }
            let wrappers =
                dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("otp/erlang"))
                    .unwrap();
            let fixture = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
                "trace_port_lifecycle",
            ))
            .unwrap();
            let name = sched.atom_table().intern(fixture.name.as_str()).unwrap();
            let owners = sched
                .activate_preloaded_module_batch(vec![wrappers, fixture])
                .unwrap();
            let owner = Arc::clone(owners.get(&name).unwrap());
            let registries = sched.vm_registries();
            {
                let mut sessions = registries.trace_write();
                let reservation = sessions
                    .reserve_selected_tracee(dreamvm_trace::registry::SESSION_DEFAULT, 0)
                    .unwrap();
                let displaced = sessions
                    .publish_selected_new_port_trace(
                        &reservation,
                        SelectedTraceePublication::Set {
                            flags: dreamvm_trace::flags::TRACE_PORTS
                                | dreamvm_trace::flags::TRACE_SCHED_PORTS,
                            association: SelectedTraceeAssociation::Direct(
                                SelectedTraceDestination::Process(tracer.clone()),
                            ),
                        },
                    )
                    .unwrap();
                assert!(displaced.is_none());
            }
            for (executable, cancelled, callback_incident) in [
                ("/bin/cat", false, false),
                ("/dream-file02-missing-executable", false, false),
                ("/bin/cat", true, false),
                ("/bin/cat", false, true),
            ] {
                if callback_incident {
                    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
                        "Elixir.PortedNif.Native",
                    ))
                    .unwrap();
                    let module =
                        dreamvm_ir::lower(&repr, sched.arc_environment().bifs.bif_table.as_ref())
                            .unwrap();
                    let module = sched.activate_portable_module(Arc::new(module)).unwrap();
                    let load = sched.atom_table().intern("load").unwrap();
                    let loader = sched.spawn_activated_module(
                        module,
                        EntryPoint {
                            function: load,
                            args: Vec::new(),
                        },
                        SpawnOpts::default(),
                    );
                    let mut loaded = false;
                    for _ in 0..1000 {
                        if matches!(sched.run_one(), RunResult::Exited(ref pid, SchedulerExitReason::Normal, _) if pid == &loader)
                        {
                            loaded = true;
                            break;
                        }
                    }
                    assert!(loaded, "genuine Rustler initialization completes");
                    start_callback_probe::OPEN.store(0, std::sync::atomic::Ordering::SeqCst);
                    start_callback_probe::OUT.store(0, std::sync::atomic::Ordering::SeqCst);
                    let state_plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
                        let observer = builder.pid(tracer.clone())?;
                        builder.select_result(observer)
                    })
                    .unwrap();
                    let (state, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
                        sched.kernel.state().term_domain_lease(),
                        state_plan,
                        |atom: Atom| sched.atom_table().intern(atom.as_str()),
                    )
                    .unwrap();
                    assert!(!incident);
                    let displaced = {
                        let mut sessions = registries.trace_write();
                        let reservation = sessions
                            .reserve_selected_tracee(dreamvm_trace::registry::SESSION_DEFAULT, 0)
                            .unwrap();
                        sessions
                            .publish_selected_new_port_trace(
                                &reservation,
                                SelectedTraceePublication::Set {
                                    flags: dreamvm_trace::flags::TRACE_PORTS
                                        | dreamvm_trace::flags::TRACE_SCHED_PORTS,
                                    association: SelectedTraceeAssociation::Direct(
                                        SelectedTraceDestination::Module {
                                            module: Atom::known("Elixir.PortedNif.Native"),
                                            state,
                                        },
                                    ),
                                },
                            )
                            .unwrap()
                    };
                    drop(displaced);
                }
                let mut args = Vec::new();
                for observer in [true, false] {
                    let plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
                        let value = if observer {
                            builder.pid(tracer.clone())?
                        } else {
                            let mut tail = builder.nil()?;
                            for byte in executable.bytes().rev() {
                                let head = builder.small(i64::from(byte))?;
                                tail = builder.cons(head, tail)?;
                            }
                            tail
                        };
                        builder.select_result(value)
                    })
                    .unwrap();
                    let (argument, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
                        sched.kernel.state().term_domain_lease(),
                        plan,
                        |atom: Atom| sched.atom_table().intern(atom.as_str()),
                    )
                    .unwrap();
                    assert!(!incident);
                    args.push(argument);
                }
                let function = sched.atom_table().intern("start_probe").unwrap();
                let caller = sched.spawn_activated_module(
                    Arc::clone(&owner),
                    EntryPoint { function, args },
                    SpawnOpts::default(),
                );
                let mut reserved = None;
                for _ in 0..1000 {
                    let _ = sched.run_one();
                    if let Some(port) = sched.kernel.test_pending_port_start_identity(&caller) {
                        reserved = Some(port);
                        break;
                    }
                }
                let reserved =
                    reserved.expect("real open reaches accepted Home before driver start");
                assert!(!sched.io.port_table.is_port_open(&reserved).unwrap());
                sched.kernel.test_collect_pending_port_start(&caller);
                if cancelled {
                    use crate::process_kernel::ResidentTerminalStart;
                    match sched
                        .kernel
                        .select_resident_exit(&caller, ExitReason::Normal)
                        .unwrap()
                    {
                        ResidentTerminalStart::Ready(selected) => {
                            sched.kernel.park_selected_owner_exit_retry(selected, 0, 0);
                        }
                        ResidentTerminalStart::Prepared(prepared) => {
                            sched
                                .kernel
                                .park_prepared_selected_owner_exit_retry(prepared, 0, 0);
                        }
                        _ => panic!("original caller selects its qualified terminal"),
                    }
                }
                let mut events = Vec::new();
                let mut result = None;
                let mut closed = false;
                for _ in 0..20_000 {
                    let _ = sched.run_one();
                    while let Some(message) = take_start(&mut sched, &tracer) {
                        let erly_etf::Term::Tuple(fields) = &message else {
                            panic!("actual start envelope")
                        };
                        if fields.first() == Some(&erly_etf::Term::Atom(Atom::known("trace"))) {
                            assert_eq!(fields[1], erly_etf::Term::Port(reserved.to_erly()));
                            let erly_etf::Term::Atom(operation) = &fields[2] else {
                                panic!("actual trace operation")
                            };
                            if cancelled && events.len() >= 4 {
                                if operation.as_str() == "in" {
                                    assert_eq!(fields[3], erly_etf::Term::SmallInteger(0));
                                } else if operation.as_str() == "closed" {
                                    assert_eq!(
                                        fields[3],
                                        erly_etf::Term::Atom(Atom::known("normal"))
                                    );
                                }
                            }
                            closed |= operation.as_str() == "closed";
                            events.push(operation.as_str().to_owned());
                        } else {
                            assert!(result.is_none(), "one original caller result");
                            result = Some(fields.clone());
                        }
                    }
                    if cancelled && closed && !sched.kernel.contains_resident(&caller)
                        || !cancelled && result.is_some()
                    {
                        break;
                    }
                    sched.park_for_pending_trap(1);
                    tokio::task::yield_now().await;
                }
                if cancelled {
                    assert!(
                        result.is_none(),
                        "caller death does not fabricate its result"
                    );
                    assert_eq!(
                        events,
                        ["open", "in", "out", "getting_linked", "in", "closed"],
                        "alive={}, resident={}, owner_exit={}, port_open={}",
                        sched.is_alive(&caller),
                        sched.kernel.contains_resident(&caller),
                        sched.kernel.resident_has_pending_owner_exit(&caller),
                        sched.io.port_table.is_port_open(&reserved).unwrap()
                    );
                    assert!(!sched.io.port_table.is_port_open(&reserved).unwrap());
                    assert!(
                        !sched.kernel.contains_resident(&caller),
                        "original terminal waits for exact start/Out/Exit receipt"
                    );
                } else if executable == "/bin/cat" {
                    if callback_incident {
                        assert_eq!(events, ["in", "out", "getting_linked"]);
                        assert_eq!(
                            start_callback_probe::OPEN.load(std::sync::atomic::Ordering::SeqCst),
                            1
                        );
                        assert_eq!(
                            start_callback_probe::OUT.load(std::sync::atomic::Ordering::SeqCst),
                            1
                        );
                        assert!(
                            sched
                                .kernel
                                .test_pending_port_start_identity(&caller)
                                .is_none(),
                            "the original accepted callback/start head has retired"
                        );
                    } else {
                        assert_eq!(events, ["open", "in", "out", "getting_linked"]);
                    }
                    assert_eq!(
                        result.unwrap(),
                        vec![
                            erly_etf::Term::Atom(Atom::known("start_done")),
                            erly_etf::Term::Pid(caller.to_erly()),
                            erly_etf::Term::Port(reserved.to_erly())
                        ]
                    );
                    let plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
                        let close = builder.atom(Atom::known("port_start_close"))?;
                        builder.select_result(close)
                    })
                    .unwrap();
                    sched
                        .kernel
                        .publish_selected_message_build_plan(&caller, plan, true)
                        .unwrap();
                    // This proof uses the current queued Home close. It does
                    // not certify OTP's separate immediate-close admission.
                    let mut close_events = Vec::new();
                    for _ in 0..1000 {
                        let _ = sched.run_one();
                        if let Some(message) = take_start(&mut sched, &tracer) {
                            let erly_etf::Term::Tuple(fields) = &message else {
                                panic!("actual close trace")
                            };
                            assert_eq!(fields[0], erly_etf::Term::Atom(Atom::known("trace")));
                            assert_eq!(fields[1], erly_etf::Term::Port(reserved.to_erly()));
                            if fields[2] == erly_etf::Term::Atom(Atom::known("in")) {
                                assert_eq!(fields[3], erly_etf::Term::SmallInteger(0));
                            } else {
                                assert_eq!(fields[2], erly_etf::Term::Atom(Atom::known("closed")));
                                assert_eq!(fields[3], erly_etf::Term::Atom(Atom::known("normal")));
                                closed = true;
                            }
                            close_events.push(fields[2].clone());
                        }
                        if closed && !sched.is_alive(&caller) {
                            break;
                        }
                        sched.park_for_pending_trap(1);
                        tokio::task::yield_now().await;
                    }
                    assert!(closed && !sched.is_alive(&caller));
                    assert_eq!(
                        close_events,
                        vec![
                            erly_etf::Term::Atom(Atom::known("in")),
                            erly_etf::Term::Atom(Atom::known("closed")),
                        ]
                    );
                } else {
                    assert_eq!(events, ["open", "in", "out"]);
                    assert_eq!(
                        result.unwrap(),
                        vec![
                            erly_etf::Term::Atom(Atom::known("start_failed")),
                            erly_etf::Term::Pid(caller.to_erly()),
                            erly_etf::Term::Atom(Atom::known("enoent"))
                        ]
                    );
                    assert!(!sched.io.port_table.is_port_open(&reserved).unwrap());
                }
            }
            let removed = {
                let mut sessions = registries.trace_write();
                let reservation = sessions
                    .reserve_selected_tracee(dreamvm_trace::registry::SESSION_DEFAULT, 0)
                    .unwrap();
                sessions
                    .publish_selected_new_port_trace(
                        &reservation,
                        SelectedTraceePublication::Remove,
                    )
                    .unwrap()
            };
            drop(removed);
        }
        // Reuse the actual Home mutation route for a genuine tcp_inet birth.
        // ETF alone cannot observe retained iov backing, so inspect the same
        // qualified binary ranges before projecting the envelope shape.
        {
            use dreamvm_term::{
                OwnedTermBoundedVisitEvent as Event, OwnedTermBoundedVisitor, OwnedTermVisitCursor,
                OwnedTermVisitCursorProgress as Progress, Port as DreamPort, RetainedBinaryRange,
            };
            use erly_symbols::Atom;
            #[derive(Default)]
            struct Geometry {
                ports: Vec<DreamPort>,
                ranges: Vec<RetainedBinaryRange>,
            }
            impl OwnedTermBoundedVisitor for Geometry {
                type Error = ();
                fn wants_retained_binary(&self) -> bool {
                    true
                }
                fn retain_binary(&mut self, range: RetainedBinaryRange) -> Result<bool, ()> {
                    self.ranges.push(range);
                    Ok(true)
                }
                fn visit(&mut self, event: Event) -> Result<(), ()> {
                    if let Event::Port(port) = event {
                        self.ports.push(port);
                    }
                    Ok(())
                }
            }
            fn observe(source: OwnedTerm) -> Geometry {
                let mut cursor = OwnedTermVisitCursor::new(source);
                let mut result = Geometry::default();
                loop {
                    match cursor.resume(&mut result, 64).unwrap() {
                        Progress::Ready { .. } => return result,
                        Progress::Pending { .. } => {}
                        Progress::NeedCapacity { required, .. } => {
                            cursor.reserve_work_capacity(required).unwrap()
                        }
                    }
                }
            }
            fn take(sched: &mut Scheduler, pid: &DreamPid) -> Option<OwnedTerm> {
                for _ in 0..64 {
                    match sched.test_take_mailbox_message(pid) {
                        Ok(value) => return value,
                        Err(
                            crate::process_kernel::SelectedFileDeviceMailboxTakeFailure::Source(
                                dreamvm_process::ResidentNativeMailboxTakeFailure::Pending,
                            ),
                        ) => {}
                        Err(error) => panic!("original TCP trace observation failed: {error:?}"),
                    }
                }
                panic!("original mailbox detach settles within its bounded turns")
            }
            let otp = dreamvm_test_toolchain::OtpInstallation::discover().unwrap();
            for path in otp.ebin_dirs().unwrap() {
                sched.code_path_mut().add_pathz(path);
            }
            // The start proof already activates the same sticky erlang wrapper.

            // Public gen_tcp defaults belong to the real inet_db process, normally
            // initialized by kernel boot before any socket request.
            // inet_config requires the genuine application environment owner.
            let atoms = sched.arc_atom_table();
            let kernel_keys = crate::kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
                .expect("kernel.app on the genuine OTP code path");
            let packed_kernel = crate::pack_app_descriptor_etf("kernel", &kernel_keys, &atoms)
                .expect("pack the original kernel application descriptor");
            crate::BootExecutor::new(&mut sched)
                .run(&dreamvm_code_server::BootScript {
                    name: "inet-db-private-trace-startup".into(),
                    version: "1.0".into(),
                    instructions: vec![
                        dreamvm_code_server::BootInstruction::KernelProcess(
                            dreamvm_code_server::KernelProcessEntry {
                                name: erly_symbols::Atom::from_utf8(b"application_controller")
                                    .expect("AC atom"),
                                module: erly_symbols::Atom::from_utf8(b"application_controller")
                                    .expect("AC atom"),
                                function: erly_symbols::Atom::from_utf8(b"start")
                                    .expect("start atom"),
                                args: vec![packed_kernel],
                            },
                        ),
                        dreamvm_code_server::BootInstruction::Apply(
                            dreamvm_code_server::ApplyEntry {
                                module: Atom::from_utf8(b"inet_db").expect("module atom"),
                                function: Atom::from_utf8(b"start").expect("function atom"),
                                args: vec![],
                            },
                        ),
                    ],
                })
                .expect("initialize genuine inet defaults before original traced TCP admission");

            let fixture = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
                "dream_inet_socket_opts_probe",
            ))
            .unwrap();
            let fixture_name = sched.atom_table().intern(fixture.name.as_str()).unwrap();
            let owner = sched
                .activate_preloaded_module_batch(vec![fixture])
                .unwrap();
            let owner = Arc::clone(owner.get(&fixture_name).unwrap());
            let plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
                let value = builder.pid(tracer.clone())?;
                builder.select_result(value)
            })
            .unwrap();
            let (argument, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
                sched.kernel.state().term_domain_lease(),
                plan,
                |atom: erly_symbols::Atom| sched.atom_table().intern(atom.as_str()),
            )
            .unwrap();
            assert!(!incident);
            let function = sched.atom_table().intern("tcp_outputv_trace").unwrap();
            let tcp_actor = sched.spawn_activated_module(
                owner,
                EntryPoint {
                    function,
                    args: vec![argument],
                },
                SpawnOpts::default(),
            );
            let mut ready = None;
            for _ in 0..20_000 {
                let _ = sched.run_one();
                if let Some(message) = take(&mut sched, &tracer) {
                    ready = Some(message);
                    break;
                }
                sched.park_for_pending_trap(1);
                tokio::task::yield_now().await;
            }
            let ready = ready.expect("genuine connected TCP reports its original Port");
            let geometry = observe(ready);
            assert_eq!(geometry.ports.len(), 1);
            let tcp_port = geometry.ports[0].clone();
            let tcp_admission: Arc<dyn SelectedTraceAdmissionCohort> =
                match crate::selected_tracer_callback::admit_selected_trace_transaction(
                    &sched.env.code_server,
                    &sched.env.bifs.bif_table,
                    &sched.env.bifs.process_bif_table,
                    &domain,
                )
                .unwrap()
                {
                    crate::selected_tracer_callback::SelectedTracerAdmissionProgress::Admitted(
                        value,
                    ) => value,
                    _ => panic!("actual loaded TCP wrapper cohort admits trace"),
                };
            let (ack, mut tcp_wait) = SelectedTraceChangeAck::channel();
            let source = SelectedTraceChangeRequest {
                request: YieldingTrace4Request {
                    purpose: YieldingTrace4Purpose::Ordinary,
                    session_id: dreamvm_trace::registry::SESSION_DEFAULT,
                    target: YieldingTraceTarget::Port(tcp_port.clone()),
                    enable: true,
                    flags: dreamvm_trace::flags::TRACE_RECEIVE
                        | dreamvm_trace::flags::TRACE_SCHED_PORTS,
                    destination: Some(YieldingTraceDestination::Process(tracer.clone())),
                },
                session: None,
                admission: Some(Arc::clone(&tcp_admission)),
                probe: None,
                ack,
            };
            sched
                .raw_host_op_sender()
                .send_recovering(dreamvm_node_substrate::HostOp::SelectedPortTraceMutation(
                    SelectedPortTraceMutation::new(
                        domain.clone(),
                        tcp_actor.clone(),
                        Box::new(Signal::SelectedTraceChange { request: source }),
                    ),
                ))
                .unwrap();
            for _ in 0..64 {
                let _ = sched.run_one();
                if matches!(Pin::new(&mut tcp_wait).poll(&mut context), Poll::Ready(_)) {
                    break;
                }
            }
            assert_eq!(
                Pin::new(&mut tcp_wait).poll(&mut context),
                Poll::Ready(Outcome::Applied { changed: false })
            );
            // The trace transaction ends before ordinary wrapper autoload.
            // The installed association owns its routes independently.
            tcp_admission.retire().unwrap();
            // Inject one genuine registration at the exact postlease Admission
            // seam of the first real BIF command. Sending before go would be
            // drained before Admission and would not exercise this exclusion.
            let earlier_name = Atom::known("tcp_command_earlier_arrival");
            crate::process_kernel::TEST_PORT_COMMAND_PRIOR_ARRIVAL.with(|arrival| {
                assert!(
                    arrival
                        .borrow_mut()
                        .replace((
                            tcp_actor.clone(),
                            dreamvm_node_substrate::HostOp::Register {
                                name: earlier_name.clone(),
                                pid: tracer.clone(),
                            },
                        ))
                        .is_none()
                );
            });
            let go = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
                let value = builder.atom(Atom::known("tcp_outputv_go"))?;
                builder.select_result(value)
            })
            .unwrap();
            sched
                .kernel
                .publish_selected_message_build_plan(&tcp_actor, go, true)
                .unwrap();
            let mut commands = Vec::new();
            let mut command_schedule = Vec::new();
            let mut callback_order = Vec::new();
            let mut done = false;
            for _ in 0..20_000 {
                let _ = sched.run_one();
                while let Some(message) = take(&mut sched, &tracer) {
                    let envelope = dreamvm_etf::owned_to_etf(message.clone()).unwrap();
                    if envelope == erly_etf::Term::Atom(Atom::known("tcp_outputv_done")) {
                        done = true;
                    } else {
                        if let erly_etf::Term::Tuple(fields) = &envelope
                            && fields.len() == 4
                        {
                            if matches!(&fields[2], erly_etf::Term::Atom(operation)
                                    if operation.as_str() == "in" || operation.as_str() == "out")
                            {
                                let location = match fields[3] {
                                    erly_etf::Term::Integer(0)
                                    | erly_etf::Term::SmallInteger(0) => erly_etf::Term::Integer(0),
                                    _ => fields[3].clone(),
                                };
                                callback_order.push((fields[2].clone(), location));
                            }
                            if fields[3] == erly_etf::Term::Atom(Atom::known("command"))
                                && matches!(&fields[2], erly_etf::Term::Atom(operation)
                                        if operation.as_str() == "in" || operation.as_str() == "out")
                            {
                                assert_eq!(fields[0], erly_etf::Term::Atom(Atom::known("trace")));
                                assert_eq!(fields[1], erly_etf::Term::Port(tcp_port.to_erly()));
                                command_schedule.push(fields[2].clone());
                            }
                            if let erly_etf::Term::Tuple(input) = &fields[3]
                                && input.len() == 2
                                && let erly_etf::Term::Tuple(command) = &input[1]
                                && command.first()
                                    == Some(&erly_etf::Term::Atom(Atom::known("command")))
                            {
                                assert_eq!(fields[1], erly_etf::Term::Port(tcp_port.to_erly()));
                                assert_eq!(input[0], erly_etf::Term::Pid(tcp_actor.to_erly()));
                                callback_order.push((
                                    erly_etf::Term::Atom(Atom::known("receive")),
                                    erly_etf::Term::Atom(Atom::known("command")),
                                ));
                                commands.push(observe(message));
                            }
                        }
                    }
                }
                if done {
                    break;
                }
                sched.park_for_pending_trap(1);
                tokio::task::yield_now().await;
            }
            assert!(done, "both actual TCP callbacks and peer payload settle");
            assert_eq!(
                command_schedule,
                vec![
                    erly_etf::Term::Atom(Atom::known("in")),
                    erly_etf::Term::Atom(Atom::known("out")),
                ],
                "the unblocked second same-Home BIF command executes immediate callbacks once"
            );
            crate::process_kernel::TEST_PORT_COMMAND_PRIOR_ARRIVAL.with(|arrival| {
                assert!(
                    arrival.borrow().is_none(),
                    "the real first command consumed the exact seam"
                );
            });
            let registered_name = sched.atom_table().intern(earlier_name.as_str()).unwrap();
            assert_eq!(
                sched.kernel.services.whereis_name(&registered_name),
                Some(RegName::Pid(tracer.clone())),
                "the older original HostOp publishes before the queued command completes"
            );
            let command_positions: Vec<_> = callback_order
                .iter()
                .enumerate()
                .filter_map(|(index, (operation, _))| {
                    (operation == &erly_etf::Term::Atom(Atom::known("receive"))).then_some(index)
                })
                .collect();
            assert_eq!(command_positions.len(), 2);
            for (position, location) in command_positions.into_iter().zip([
                erly_etf::Term::Integer(0),
                erly_etf::Term::Atom(Atom::known("command")),
            ]) {
                assert!(position > 0 && position + 1 < callback_order.len());
                assert_eq!(
                    callback_order[position - 1],
                    (erly_etf::Term::Atom(Atom::known("in")), location.clone())
                );
                assert_eq!(
                    callback_order[position + 1],
                    (erly_etf::Term::Atom(Atom::known("out")), location)
                );
            }
            // RECEIVE also observes wrapper control callbacks. Command events
            // are exactly the messages with retained binary-vector leaves.
            assert_eq!(
                commands.len(),
                2,
                "exact original command inputs publish once"
            );
            let short = commands
                .iter()
                .find(|event| event.ranges.len() == 3)
                .unwrap_or_else(|| {
                    panic!(
                        "short outputv has three genuine windows, observed {:?}",
                        commands
                            .iter()
                            .map(|event| event
                                .ranges
                                .iter()
                                .map(|range| (
                                    range.bytes().len(),
                                    range.refc_info().map(|info| info.size)
                                ))
                                .collect::<Vec<_>>())
                            .collect::<Vec<_>>()
                    )
                });
            let first = short.ranges[0].bytes();
            let header = 2 + usize::from(u16::from_be_bytes([first[0], first[1]]));
            assert_eq!(
                short
                    .ranges
                    .iter()
                    .map(|range| range.bytes().len())
                    .collect::<Vec<_>>(),
                vec![header + 3, 300, 301]
            );
            assert_eq!(
                short
                    .ranges
                    .iter()
                    .map(|range| range.refc_info().unwrap().size)
                    .collect::<Vec<_>>(),
                vec![header + 304, 1024, header + 304]
            );
            assert_eq!(
                short.ranges[0].refc_info().unwrap().id,
                short.ranges[2].refc_info().unwrap().id
            );
            assert_eq!(short.ranges[1].bytes(), vec![0x5a; 300]);
            assert_eq!(&short.ranges[2].bytes()[..300], vec![0x5a; 300]);
            let packed = commands
                .iter()
                .find(|event| event.ranges.len() == 1 && event.ranges[0].bytes().len() >= 1640)
                .expect("packed outputv has one copied window");
            let bytes = packed.ranges[0].bytes();
            let header = 2 + usize::from(u16::from_be_bytes([bytes[0], bytes[1]]));
            assert_eq!(bytes.len(), header + 1640);
            assert_eq!(packed.ranges[0].refc_info().unwrap().size, bytes.len());
            let stop = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
                let value = builder.atom(Atom::known("tcp_outputv_stop"))?;
                builder.select_result(value)
            })
            .unwrap();
            sched
                .kernel
                .publish_selected_message_build_plan(&tcp_actor, stop, true)
                .unwrap();
            for _ in 0..20_000 {
                let _ = sched.run_one();
                if !sched.test_contains_resident(&tcp_actor) {
                    break;
                }
                sched.park_for_pending_trap(1);
                tokio::task::yield_now().await;
            }
            assert!(!sched.test_contains_resident(&tcp_actor));
        }
    }

    #[test]
    fn host_dynamic_name_uses_otp_persistent_term_key() {
        let scheduler = Scheduler::new(AtomTable::default(), BifTable::default())
            .expect("qualified test VM clock");
        let key = || {
            let module = scheduler.atom_table().intern("erts_internal").unwrap();
            let name = scheduler.atom_table().intern("dynamic_node_name").unwrap();
            scheduler
                .kernel
                .state()
                .term_domain_lease()
                .build_trap_return_tuple2_atoms(&module, &name)
                .unwrap()
                .into_owned()
                .unwrap()
        };
        scheduler.set_dynamic_node_name_key(true).unwrap();
        let value = scheduler
            .persistent_term_table()
            .lookup(key())
            .unwrap()
            .unwrap();
        assert_eq!(
            value.as_portable_atom().map(|atom| atom.as_str()),
            Some("true")
        );

        scheduler
            .persistent_term_table()
            .put(
                key(),
                OwnedTerm::portable_atom(erly_symbols::Atom::known("false")),
            )
            .unwrap();
        scheduler.set_dynamic_node_name_key(false).unwrap();
        let value = scheduler
            .persistent_term_table()
            .lookup(key())
            .unwrap()
            .unwrap();
        assert_eq!(
            value.as_portable_atom().map(|atom| atom.as_str()),
            Some("false")
        );

        scheduler
            .persistent_term_table()
            .put(
                key(),
                OwnedTerm::portable_atom(erly_symbols::Atom::known("marker")),
            )
            .unwrap();
        scheduler.set_dynamic_node_name_key(false).unwrap();
        assert!(
            scheduler
                .persistent_term_table()
                .lookup(key())
                .unwrap()
                .is_none()
        );
    }

    static LIVE_PORT_OWNER_PROBES: AtomicUsize = AtomicUsize::new(0);

    struct SchedulerFinalizerProbe {
        callbacks: Arc<AtomicUsize>,
        drops: Arc<AtomicUsize>,
    }

    impl Drop for SchedulerFinalizerProbe {
        fn drop(&mut self) {
            self.drops
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    fn scheduler_finalizer_probe(
        value: Box<dyn std::any::Any + Send>,
        _env: &mut dyn dreamvm_bif_traits::NifResourceCallbackEnv,
        _lease: dreamvm_resources::NativeResourceTypeLease,
    ) {
        let value = *value.downcast::<SchedulerFinalizerProbe>().unwrap();
        value
            .callbacks
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        drop(value);
    }

    fn selected_callback_local_fun_document(
        identity_domain: &dreamvm_term::VmIdentityDomain,
    ) -> Arc<dreamvm_bif_traits::NifCallTermDocument> {
        use dreamvm_bif_traits::{
            FunKind, TermDocument, TermDocumentParts, TermFunHeader, TermNode, TermNodeId,
            TermNodeKind,
        };

        let document = Arc::new(TermDocument::from_bounded_visit(TermDocumentParts {
            nodes: vec![
                TermNode {
                    kind: TermNodeKind::Fun(TermFunHeader {
                        kind: FunKind::Local,
                        module: erly_symbols::Atom::known("callback_fun"),
                        function: erly_symbols::Atom::known("callback_fun"),
                        arity: 1,
                        fun_label: u32::MAX,
                        index: 11,
                        old_index: 13,
                        old_uniq: 17,
                        new_uniq: Some([7; 16]),
                        creator: Some(
                            identity_domain
                                .mint_pid(0, 0)
                                .expect("the callback VM has an init pid"),
                        ),
                        env_len: 1,
                    }),
                    parent: None,
                    first_child: Some(TermNodeId(1)),
                    last_child: Some(TermNodeId(1)),
                    next_sibling: None,
                },
                TermNode {
                    kind: TermNodeKind::Small(7),
                    parent: Some(TermNodeId(0)),
                    first_child: None,
                    last_child: None,
                    next_sibling: None,
                },
            ],
            root: TermNodeId(0),
            limbs: Vec::new(),
            bytes: Vec::new(),
            native_field_names: Vec::new(),
        }));
        Arc::new(dreamvm_bif_traits::NifCallTermDocument::Bounded {
            node: document.root(),
            document,
        })
    }

    struct SchedulerDownProbe {
        callbacks: Arc<AtomicUsize>,
        targets: Arc<Mutex<Vec<DreamPid>>>,
    }

    fn scheduler_down_probe(
        value: &dyn std::any::Any,
        _env: &mut dyn dreamvm_bif_traits::NifResourceCallbackEnv,
        _lease: dreamvm_resources::NativeResourceTypeLease,
        pid: DreamPid,
        _pid_domain: dreamvm_bif_traits::LocalPidDomain,
        _monitor: dreamvm_resources::NativeResourceMonitor,
    ) {
        let value = value.downcast_ref::<SchedulerDownProbe>().unwrap();
        value
            .callbacks
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        value.targets.lock().unwrap().push(pid);
    }

    /// Direct signal wakes can arrive after typed BEAM admission publishes the
    /// child but before the spawn-intent drain installs its Task. That state is
    /// PendingSpawn, not Taskless, so frame work must remain parked.
    #[test]
    fn wake_for_signal_preserves_pending_spawn_introspection() {
        use dreamvm_resources::cross_sched::{
            IntrospectItems, ResidentIntrospectReplyAck, ResidentIntrospectResult,
        };
        use std::future::Future;
        use std::task::{Context, Poll, Waker};

        let mut sched =
            Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
        sched
            .kernel
            .claim_resident_home()
            .expect("the direct arrival publisher runs on its final Store home");
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("factorial"))
            .expect("real factorial fixture");
        let module_ir =
            dreamvm_ir::lower(&repr, &BifTable::new()).expect("lower factorial fixture");
        sched
            .activate_portable_module(Arc::new(module_ir))
            .expect("activate factorial");
        let module = sched.atom_table().intern("factorial").unwrap();
        let function = sched.atom_table().intern("fact").unwrap();
        let child = sched
            .test_admit_pending_beam(
                SpawnOpts::default(),
                dreamvm_process::SpawnIntent::Mfa {
                    module,
                    function,
                    args: vec![OwnedTerm::portable_small(0).unwrap()],
                },
            )
            .expect("pending BEAM child admission");
        let requester = sched.test_admit_resident(SpawnOpts::default());
        let (ack, mut wait) = ResidentIntrospectReplyAck::channel();
        let reply = sched
            .kernel
            .state()
            .prepare_resident_delivery_route(&requester)
            .expect("requester route")
            .expect("live requester")
            .prepare_introspect_reply(ack)
            .expect("prepared reply fence");
        let request = sched
            .kernel
            .state()
            .prepare_resident_delivery_route(&child)
            .unwrap()
            .expect("the pending child retains its exact route")
            .prepare_introspect_request(IntrospectItems::CurrentFunction, reply, false)
            .unwrap();
        assert!(
            sched
                .kernel
                .with_resident_owner(|owner| {
                    dreamvm_process::commit_prepared_resident_signal_delivery(owner, request)
                })
                .unwrap()
        );
        sched.wake_for_signal(child.clone());
        let mut context = Context::from_waker(Waker::noop());
        assert!(
            matches!(
                std::pin::Pin::new(&mut wait).poll(&mut context),
                Poll::Pending
            ),
            "PendingSpawn wake cannot publish a frameless result"
        );
        assert!(
            sched
                .test_with_resident(&child, |process| process.has_staged_arrival()
                    || !process.pending_introspect_is_empty())
                .unwrap_or(false),
            "pending child retains its frame request"
        );
        let mut snapshot = None;
        for _ in 0..16 {
            let _ = sched.run_one();
            if let Poll::Ready(result) = std::pin::Pin::new(&mut wait).poll(&mut context) {
                snapshot = Some(result);
                break;
            }
        }
        let Some(ResidentIntrospectResult::Term(snapshot)) = snapshot else {
            panic!("activated task must publish a frame snapshot");
        };
        let snapshot = snapshot.into_owned().unwrap();
        use dreamvm_term::{
            OwnedTermBoundedVisitEvent as Event, OwnedTermBoundedVisitor, OwnedTermVisitCursor,
            OwnedTermVisitCursorProgress,
        };
        struct Frame(usize);
        impl OwnedTermBoundedVisitor for Frame {
            type Error = core::convert::Infallible;
            fn visit(&mut self, event: Event) -> Result<(), Self::Error> {
                let correct = match (self.0, &event) {
                    (0, Event::BeginTuple { arity: 2 }) => true,
                    (1, Event::Atom(atom)) => atom.as_str() == "current_function",
                    (2, Event::BeginTuple { arity: 3 }) => true,
                    (3, Event::Atom(atom)) => atom.as_str() == "factorial",
                    (4, Event::Atom(atom)) => atom.as_str() == "fact",
                    (5, Event::Small(1)) => true,
                    (6 | 7, Event::End) => true,
                    _ => false,
                };
                assert!(
                    correct,
                    "current_function must contain the exact factorial:fact/1 frame"
                );
                self.0 += 1;
                Ok(())
            }
        }
        let mut cursor = OwnedTermVisitCursor::new(snapshot);
        let mut frame = Frame(0);
        loop {
            match cursor
                .resume(&mut frame, 1)
                .unwrap_or_else(|_| panic!("frame snapshot projection"))
            {
                OwnedTermVisitCursorProgress::Pending { .. } => {}
                OwnedTermVisitCursorProgress::NeedCapacity { required, .. } => {
                    cursor
                        .reserve_work_capacity(required)
                        .unwrap_or_else(|_| panic!("frame cursor capacity"));
                }
                OwnedTermVisitCursorProgress::Ready { .. } => break,
            }
        }
        assert_eq!(frame.0, 8);
    }

    #[test]
    fn sibling_process_exit_queues_resource_down_on_shared_vm_domain() {
        let mut primary = make_scheduler_with_atom_table(AtomTable::default());
        let mut sibling = primary.new_sibling(SchedulerId(2));
        let target = sibling.test_admit_resident(dreamvm_process::SpawnOpts::default());
        let domain = primary.native_resource_domain();
        let mut transaction =
            dreamvm_resources::NativeResourceTransaction::new("down_module", "test");
        transaction
            .register(
                dreamvm_resources::NativeResourceRegistration::new::<SchedulerDownProbe>()
                    .with_name("scheduler-down-probe")
                    .with_down_callback(Some(scheduler_down_probe)),
            )
            .unwrap();
        let set = Arc::new(
            transaction
                .finish()
                .bind_to_domain(Arc::clone(&domain), "down_module"),
        );
        let callbacks = Arc::new(AtomicUsize::new(0));
        let targets = Arc::new(Mutex::new(Vec::new()));
        let resource = dreamvm_resources::NativeResourceArc::new(
            SchedulerDownProbe {
                callbacks: Arc::clone(&callbacks),
                targets: Arc::clone(&targets),
            },
            set.lease_for::<SchedulerDownProbe>().unwrap(),
            primary
                .vm_identity_domain()
                .mint_ref([2, 0, 0])
                .expect("active scheduler identity domain"),
        )
        .unwrap();
        let monitors: Vec<_> = (0..18)
            .map(|_| {
                resource
                    .monitor_process(&target)
                    .expect("the sibling process is live")
            })
            .collect();
        assert!(resource.demonitor_process(monitors[5], None));

        sibling.claim_test_resident_home();
        sibling.terminate_process(&target, dreamvm_process::ExitReason::Normal);
        for _ in 0..64 {
            if !sibling.test_contains_resident(&target) {
                break;
            }
            // Advance only this original terminal. An ordinary run_one also
            // drains the shared resource queue, whose cross-owner consumption
            // this proof deliberately leaves to the primary scheduler.
            let due = sibling
                .kernel
                .pending_owner_exit_retry_deadline()
                .expect("the original close retains its due carrier");
            match sibling.kernel.drive_due_pending_owner_exit(due) {
                Some(crate::process_kernel::PendingSelectedOwnerExitDrive::Prepared(prepared)) => {
                    sibling.finish_prepared_selected_process_immediately(prepared);
                }
                Some(
                    crate::process_kernel::PendingSelectedOwnerExitDrive::Deferred
                    | crate::process_kernel::PendingSelectedOwnerExitDrive::Reparked,
                ) => {}
                _ => panic!("the original normal close retains its purpose"),
            }
        }
        assert!(
            !sibling.test_contains_resident(&target),
            "the original owner exit physically closes before resource DOWN observation"
        );
        assert!(domain.has_pending_finalizers());
        let _ = primary.run_one();
        assert_eq!(callbacks.load(std::sync::atomic::Ordering::Relaxed), 17);
        assert_eq!(&*targets.lock().unwrap(), &vec![target; 17]);
    }

    #[test]
    fn resource_destructors_enqueue_successors_after_an_empty_drain_and_while_stopping() {
        struct Chain {
            next: Option<dreamvm_resources::NativeResourceArc<Chain>>,
            callbacks: Arc<AtomicUsize>,
        }
        fn destructor(
            value: Box<dyn std::any::Any + Send>,
            _env: &mut dyn dreamvm_bif_traits::NifResourceCallbackEnv,
            _lease: dreamvm_resources::NativeResourceTypeLease,
        ) {
            let value = *value.downcast::<Chain>().unwrap();
            value
                .callbacks
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            drop(value.next);
        }
        for stopping in [false, true] {
            let mut scheduler = make_scheduler_with_atom_table(AtomTable::default());
            let domain = scheduler.native_resource_domain();
            assert_eq!(scheduler.drain_native_resource_finalizers(), 0);
            let mut transaction =
                dreamvm_resources::NativeResourceTransaction::new("chain_finalizer_module", "test");
            transaction
                .register(
                    dreamvm_resources::NativeResourceRegistration::new::<Chain>()
                        .with_name("chain-finalizer-probe")
                        .with_destructor(Some(destructor)),
                )
                .unwrap();
            let types = Arc::new(
                transaction
                    .finish()
                    .bind_to_domain(Arc::clone(&domain), "chain_finalizer_module"),
            );
            types.open_resource_types().unwrap();
            let lease = types.lease_for::<Chain>().unwrap();
            let callbacks = Arc::new(AtomicUsize::new(0));
            let count = NATIVE_RESOURCE_FINALIZER_BATCH * 2 + 1;
            let mut next = None;
            for sequence in 1..=count {
                next = Some(
                    dreamvm_resources::NativeResourceArc::new(
                        Chain {
                            next,
                            callbacks: Arc::clone(&callbacks),
                        },
                        lease.clone(),
                        scheduler
                            .vm_identity_domain()
                            .mint_ref([1, 0, sequence as u32])
                            .unwrap(),
                    )
                    .unwrap(),
                );
            }
            if stopping {
                domain.begin_stopping();
            }
            drop(next);
            assert_eq!(
                scheduler.drain_native_resource_finalizers(),
                NATIVE_RESOURCE_FINALIZER_BATCH
            );
            assert!(domain.has_pending_finalizers());
            assert!(matches!(scheduler.run_one(), RunResult::Drained));
            assert_eq!(callbacks.load(std::sync::atomic::Ordering::Relaxed), count);
            assert!(!domain.has_pending_finalizers());
        }
    }

    #[test]
    fn idle_scheduler_drains_resource_finalizers_before_reporting_drained() {
        let mut scheduler = make_scheduler_with_atom_table(AtomTable::default());
        let domain = scheduler.native_resource_domain();
        let mut transaction =
            dreamvm_resources::NativeResourceTransaction::new("finalizer_module", "test");
        transaction
            .register(
                dreamvm_resources::NativeResourceRegistration::new::<SchedulerFinalizerProbe>()
                    .with_name("scheduler-finalizer-probe")
                    .with_destructor(Some(scheduler_finalizer_probe)),
            )
            .unwrap();
        let set = Arc::new(
            transaction
                .finish()
                .bind_to_domain(Arc::clone(&domain), "finalizer_module"),
        );
        set.open_resource_types().unwrap();

        let callbacks = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        let resource = dreamvm_resources::NativeResourceArc::new(
            SchedulerFinalizerProbe {
                callbacks: Arc::clone(&callbacks),
                drops: Arc::clone(&drops),
            },
            set.lease_for::<SchedulerFinalizerProbe>().unwrap(),
            scheduler
                .vm_identity_domain()
                .mint_ref([1, 0, 0])
                .expect("active scheduler identity domain"),
        )
        .unwrap();

        std::thread::spawn(move || drop(resource)).join().unwrap();
        assert!(domain.has_pending_finalizers());
        assert_eq!(callbacks.load(std::sync::atomic::Ordering::Relaxed), 0);
        assert!(matches!(scheduler.run_one(), RunResult::Drained));
        assert_eq!(callbacks.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert_eq!(drops.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert!(!domain.has_pending_finalizers());
    }

    #[test]
    fn selected_callback_send_refusal_retires_the_exact_source_clone() {
        let mut scheduler = make_scheduler_with_atom_table(AtomTable::default());
        let missing = scheduler
            .vm_identity_domain()
            .mint_pid(91_337, 0)
            .expect("valid local pid outside the resident directory");
        let source = Arc::new(dreamvm_bif_traits::NifCallTermDocument::Tuple(vec![
            Arc::new(dreamvm_bif_traits::NifCallTermDocument::Atom(
                erly_symbols::Atom::known("callback_refusal"),
            )),
        ]));
        let weak = Arc::downgrade(&source);
        let baseline = Arc::strong_count(&source);

        let delivered = {
            let mut callback = SchedulerResourceCallbackEnv {
                kernel: &mut scheduler.kernel,
                _scope: std::marker::PhantomData,
            };
            dreamvm_bif_traits::NifResourceCallbackEnv::nif_send_selected(
                &mut callback,
                &missing,
                Arc::clone(&source),
            )
        };

        assert!(!delivered);
        assert_eq!(Arc::strong_count(&source), baseline);
        assert!(weak.upgrade().is_some());
        drop(source);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn selected_callback_send_publishes_a_local_fun_before_containing_a_routed_wake_panic() {
        let set = SchedulerSet::build(make_scheduler_with_atom_table(AtomTable::default()), 2);
        let mut schedulers = set.into_schedulers();
        let mut sender = schedulers.remove(0);
        let mut receiver = schedulers.remove(0);
        let target = spawn_waiting_pid(&mut receiver);
        sender
            .kernel
            .state_mut()
            .set_cross_sched_waker(Box::new(|_| panic!("injected routed wake panic")));
        let message = selected_callback_local_fun_document(sender.vm_identity_domain());

        let accepted = {
            let mut callback = SchedulerResourceCallbackEnv {
                kernel: &mut sender.kernel,
                _scope: std::marker::PhantomData,
            };
            dreamvm_bif_traits::NifResourceCallbackEnv::nif_send_selected(
                &mut callback,
                &target,
                message,
            )
        };

        assert!(accepted, "mailbox publication precedes the wake incident");
        settle_selected_dist_fixture_inputs(&mut receiver);
        assert!(
            !receiver.kernel.resident_has_staged_ingress(&target),
            "the original accepted arrival settles before mailbox observation"
        );
        assert_eq!(
            receiver
                .test_with_resident(&target, |process| process.inbox.message_len())
                .expect("callback target remains resident"),
            1,
            "the accepted callback value remains published"
        );
    }

    struct PortOwnerProbe(mpsc::Sender<DreamPid>);

    impl NifResource for PortOwnerProbe {
        const RESOURCE_NAME: &'static str = "abnormal_port_owner_probe";

        fn live_count() -> &'static AtomicUsize {
            &LIVE_PORT_OWNER_PROBES
        }
    }

    impl OnOwnerDown for PortOwnerProbe {
        fn on_owner_down(&self, owner: &DreamPid) {
            self.0
                .send(owner.clone())
                .expect("owner-down observer remains live");
        }
    }

    macro_rules! lit {
        ($value:expr) => {
            Operand::Literal(Box::new(ModuleValue::Small($value)))
        };
    }

    fn start_selected_test_timer(
        sched: &mut Scheduler,
        pid: DreamPid,
        deadline: u64,
        payload: OwnedTerm,
        kind: dreamvm_timer::DeliveryKind,
    ) -> DreamRef {
        if matches!(
            kind,
            dreamvm_timer::DeliveryKind::ReceiveTimeout
                | dreamvm_timer::DeliveryKind::AwaitTimeout
                | dreamvm_timer::DeliveryKind::FiberWake
        ) {
            // Scheduler deadlines own no message payload. Use the same
            // resident-deadline producer as receive and native await.
            return sched
                .kernel
                .state_mut()
                .arm_resident_deadline(&pid, deadline, kind);
        }
        let reference = sched.kernel.state().reserve_selected_timer_ref();
        let payload = if kind == dreamvm_timer::DeliveryKind::Wrapped {
            // The selected wheel receives the complete envelope from its
            // producer. This fixture's wrapped payload is one scalar.
            let value = payload
                .as_portable_small()
                .expect("the timer fixture payload is scalar");
            let plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
                let tag = builder.atom(erly_symbols::Atom::known("timeout"))?;
                let timer = builder.reference(reference.clone())?;
                let message = builder.small(value)?;
                let result = builder.tuple(&[tag, timer, message])?;
                builder.select_result(result)
            })
            .unwrap();
            let (envelope, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
                sched.kernel.state().term_domain_lease(),
                plan,
                |atom: erly_symbols::Atom| sched.atom_table().intern(atom.as_str()),
            )
            .unwrap();
            assert!(!incident);
            envelope
        } else {
            payload
        };
        let state = sched.kernel.state_mut();
        state.reserve_selected_timer_insertion().unwrap();
        state
            .commit_selected_timer(
                reference.clone(),
                deadline,
                dreamvm_timer::SelectedTimerDestination::Pid(pid),
                payload,
                kind,
            )
            .unwrap_or_else(|_| panic!("the prepared fixture timer commits once"));
        reference
    }

    fn spawn_portable_test_module(
        scheduler: &mut Scheduler,
        module: DreamModule,
        entry: EntryPoint,
        opts: SpawnOpts,
    ) -> DreamPid {
        let module = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate the test module through the joined authority");
        scheduler.spawn_activated_module(module, entry, opts)
    }

    // -----------------------------------------------------------------------
    // Test helpers
    // -----------------------------------------------------------------------

    /// Assemble a minimal `DreamModule` from a flat instruction list.
    ///
    /// Scans for `Label` instructions and records their offsets. Registers a
    /// function entry at `entry_label` with the given name and arity. The
    /// function atom is interned into `atom_table`.
    fn make_module(
        atom_table: &AtomTable,
        name: &str,
        func_name: &str,
        arity: u32,
        entry_label: u32,
        instructions: Vec<Instruction>,
    ) -> (DreamModule, AtomIndex) {
        make_module_with_atoms(atom_table, name, func_name, arity, entry_label, [], |_| {
            instructions
        })
    }

    /// Assemble a portable test module whose instructions name additional
    /// atoms in the same exact image as the module and entry function.
    fn make_module_with_atoms<const N: usize>(
        atom_table: &AtomTable,
        name: &str,
        func_name: &str,
        arity: u32,
        entry_label: u32,
        atom_names: [&str; N],
        build_instructions: impl FnOnce([ModuleAtomIndex; N]) -> Vec<Instruction>,
    ) -> (DreamModule, AtomIndex) {
        let module_atom = name
            .parse::<erly_symbols::Atom>()
            .expect("test module name is a canonical atom");
        let function_atom = func_name
            .parse::<erly_symbols::Atom>()
            .expect("test function name is a canonical atom");
        let additional_atoms = atom_names.map(|name| {
            name.parse::<erly_symbols::Atom>()
                .expect("test instruction atom is canonical")
        });
        let atom_image = PortableModuleAtomImage::deduplicated(
            std::iter::once(module_atom.clone())
                .chain(std::iter::once(function_atom.clone()))
                .chain(additional_atoms.iter().cloned()),
        )
        .expect("test module atom image");
        let module_locus = atom_image
            .locus_of(&module_atom)
            .expect("test module name belongs to its image");
        let function_locus = atom_image
            .locus_of(&function_atom)
            .expect("test function name belongs to its image");
        let additional_loci = additional_atoms.map(|atom| {
            atom_image
                .locus_of(&atom)
                .expect("test instruction atom belongs to its image")
        });
        let instructions = build_instructions(additional_loci);
        let func_idx = atom_table.intern(func_name).unwrap();

        let mut label_offsets = dreamvm_ir::LabelOffsets::new();
        for (i, instr) in instructions.iter().enumerate() {
            if let Instruction::Label { n } = instr {
                label_offsets.insert(Label(*n), i);
            }
        }

        let entry = Label(entry_label);
        let functions = vec![FunctionIr {
            name: function_locus,
            arity,
            entry,
        }];

        let module = DreamModule::with_defaults(
            atom_image,
            module_locus,
            functions,
            instructions,
            label_offsets,
        );

        (module, func_idx)
    }

    /// Build a trivial "return a constant" module.
    fn trivial_module(atom_table: &AtomTable, name: &str, value: i64) -> (DreamModule, AtomIndex) {
        make_module(
            atom_table,
            name,
            "run",
            0,
            1,
            vec![
                Instruction::Label { n: 1 },
                Instruction::Move {
                    src: lit!(value),
                    dst: Register::X(0),
                },
                Instruction::Return,
            ],
        )
    }

    /// Build a tight infinite-loop module: `Label(1); CallOnly Label(1)`.
    ///
    /// This is the shape `loop() -> loop().` actually compiles to: the only
    /// iteration construct Erlang has is recursion, so the compiler emits a
    /// `call_only` back to the function's own entry label. It matters that the
    /// fixture is that shape rather than a bare `Jump`: reductions are charged
    /// per *call*, so a call-free backward branch burns no reductions at all
    /// and only ever ends its slot on the `SLOT_STEP_CAP` safety valve. The
    /// self tail call charges one reduction per iteration, so the process burns
    /// a full `SLOT_BUDGET` per slot and yields at the reduction boundary --
    /// which is what the preemption tests are about (A.3).
    fn infinite_loop_module(atom_table: &AtomTable, name: &str) -> (DreamModule, AtomIndex) {
        make_module(
            atom_table,
            name,
            "run",
            0,
            1,
            vec![
                Instruction::Label { n: 1 },
                Instruction::CallOnly {
                    arity: 0,
                    label: Label(1),
                },
            ],
        )
    }

    /// Build a tail-recursive loop that calls a multi-cost BIF every iteration,
    /// aligned so the slot's reduction boundary falls *inside* the BIF charge.
    ///
    /// ```text
    /// Label(1)  CallOnly Label(2)          -- 1 reduction  \  two-reduction
    /// Label(2)  CallOnly Label(3)          -- 1 reduction  /  prologue
    /// Label(3)  CallExt  os:env/0          -- 1 (call) + 9 (BIF body)  \ loop,
    ///           CallOnly Label(3)          -- 1 reduction              / 11 each
    /// ```
    ///
    /// Only calls and returns charge a reduction, and an *instruction* charge
    /// is always 1, so an instruction can never drive `fcalls` below zero: the
    /// dispatcher subtracts the cost and yields on `fcalls <= 0` before running
    /// the instruction, landing exactly on zero. Overshoot can therefore only
    /// come from a BIF body charging more than the budget left after the
    /// `CallExt` that reached it -- which is precisely the accounting under
    /// test, and precisely what the alignment below arranges.
    ///
    /// The authored `CallExt` owns a direct call's entry reduction, so a BIF is
    /// charged its declared cost less that one. `os:env/0` declares 10, a body
    /// of 9. (`os:timestamp/0` declares none, as in OTP, and cannot overshoot.)
    /// The loop costs 11 reductions per iteration, and `SLOT_BUDGET` is 4000,
    /// which is 7 (mod 11). The two-reduction prologue offsets the loop's
    /// starting budget to 3998 == 5 (mod 11), so after 363 iterations the loop
    /// head is reached with exactly 5 reductions left: the `CallExt` takes it to
    /// 4 (no yield), and the BIF body of 9 takes it to -5. The loop never
    /// returns; the scheduler preempts it at the reduction boundary.
    fn heavy_bif_loop_module(atom_table: &AtomTable, name: &str) -> (DreamModule, AtomIndex) {
        make_module_with_atoms(
            atom_table,
            name,
            "run",
            0,
            1,
            ["os", "env"],
            |[os, env_fn]| {
                vec![
                    Instruction::Label { n: 1 },
                    Instruction::CallOnly {
                        arity: 0,
                        label: Label(2),
                    },
                    Instruction::Label { n: 2 },
                    Instruction::CallOnly {
                        arity: 0,
                        label: Label(3),
                    },
                    Instruction::Label { n: 3 },
                    Instruction::CallExt {
                        arity: 0,
                        dest: ExtFunc {
                            module: os,
                            function: env_fn,
                            arity: 0,
                            bif_slot: None,
                            import_index: None,
                        },
                    },
                    Instruction::CallOnly {
                        arity: 0,
                        label: Label(3),
                    },
                ]
            },
        )
    }

    /// Build a scheduler wired with a fresh atom table and BIF table.
    fn make_scheduler_with_atom_table(atom_table: AtomTable) -> Scheduler {
        let bif_table = BifTable::new();
        Scheduler::new(atom_table, bif_table).expect("qualified test VM clock")
    }

    #[test]
    fn ets_fold_callback_return_keeps_its_export_span_at_the_resume_stop() {
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let mut scheduler = Scheduler::new(AtomTable::default(), bifs)
            .expect("the parked-fold scheduler has its process BIF resolver");
        scheduler
            .kernel
            .claim_resident_home()
            .expect("the test scheduler owns its resident home");

        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
            "ets_foldl_receive_park_test",
        ))
        .expect("parse the committed parked-fold fixture");
        let module_ir = Arc::new(
            dreamvm_ir::lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
                .expect("lower the committed parked-fold fixture"),
        );
        let entry_function = module_ir
            .functions
            .iter()
            .find(|function| {
                function.arity == 0
                    && module_ir
                        .atom(function.name)
                        .is_some_and(|name| name.as_str() == "fold_with_callback_wait")
            })
            .expect("the fixture's observable fold entry exists");
        let fold_call_ip = module_ir
            .function_instruction_range(entry_function)
            .expect("the observable fold entry has an instruction range")
            .find_map(|ip| {
                let dest = match &module_ir.instructions[ip] {
                    dreamvm_ir::Instruction::CallExt { dest, .. }
                    | dreamvm_ir::Instruction::CallExtOnly { dest, .. } => dest,
                    _ => return None,
                };
                (module_ir.atom(dest.module)?.as_str() == "ets"
                    && module_ir.atom(dest.function)?.as_str() == "foldl"
                    && dest.arity == 3)
                    .then_some(ip)
            })
            .expect("the observable entry calls ets:foldl/3");
        let activated = scheduler
            .activate_portable_module(Arc::clone(&module_ir))
            .expect("activate the exact parked-fold fixture");
        let function = scheduler
            .atom_table()
            .intern("fold_with_callback_wait")
            .expect("the fixture entry atom");
        let entry = scheduler
            .prepare_selected_direct_entry(function, &[])
            .expect("prepare the real fixture entry");
        let fixture_owner = Arc::clone(&activated);
        let pid = scheduler.spawn_activated_module(activated, entry, SpawnOpts::default());

        // Keep a real BEAM task runnable so quiet refill cannot replace the
        // fold process's deliberately small call allowance.
        let spinner_repr =
            dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("signal_drain_sites"))
                .expect("parse the committed signal fixture");
        let spinner_ir = Arc::new(
            dreamvm_ir::lower(
                &spinner_repr,
                scheduler.arc_environment().bifs.bif_table.as_ref(),
            )
            .expect("lower the committed signal fixture"),
        );
        let spinner_module = scheduler
            .activate_portable_module(spinner_ir)
            .expect("activate the committed signal fixture");
        let spin = scheduler
            .atom_table()
            .intern("spin")
            .expect("the fixture loop atom");
        let spinner_entry = scheduler
            .prepare_selected_direct_entry(spin, &[])
            .expect("prepare the real fixture loop");
        let _spinner_pid =
            scheduler.spawn_activated_module(spinner_module, spinner_entry, SpawnOpts::default());

        let mut saw_fold_callback = false;
        for _ in 0..20_000 {
            let result = scheduler.run_one();
            let observation = scheduler.kernel.with_beam_task(&pid, |task| {
                let fixture_module = task
                    .interp
                    .current_dispatch_activated_module()
                    .is_some_and(|module| std::ptr::eq(module, fixture_owner.as_ref()));
                let fold_callback =
                    fixture_module
                        && task.interp.call_stack.iter().any(|frame| {
                            frame.return_ip == dreamvm_interp::APPLY_FUN_RETURN_SENTINEL
                        })
                        && module_ir
                            .function_at_ip(task.interp.ip)
                            .is_some_and(|function| function.arity == 2);
                (
                    fold_callback,
                    fixture_module && task.interp.ip == fold_call_ip,
                    task.interp.saved_otp_argument_register_count(),
                )
            });
            let Some((fold_callback, fold_resume, saved_span)) = observation else {
                panic!("the fold process retired before its resume boundary: {result:?}");
            };
            saw_fold_callback |= fold_callback;

            if saw_fold_callback
                && fold_resume
                && matches!(&result, RunResult::Yielded(yielded) if yielded == &pid)
            {
                assert_eq!(
                    saved_span,
                    Some(3),
                    "the restored fold holder owns ets:foldl/3 at its retry IP"
                );
                return;
            }

            if fold_callback
                && matches!(
                    &result,
                    RunResult::Waiting(waiting) | RunResult::Yielded(waiting) if waiting == &pid
                )
            {
                // Carry an exhausted slot allowance across the fixture's real
                // timeout wake so callback Return stops at the ETS retry.
                scheduler
                    .kernel
                    .with_beam_task_mut(&pid, |task| {
                        task.reduction_accounting.open = true;
                        task.interp.fcalls = 0;
                    })
                    .expect("the waiting callback retains its original task");
            }
        }

        panic!("the parked ETS callback never stopped at its fold retry IP");
    }

    fn drain_os_signal_queue(scheduler: &mut Scheduler) {
        {
            for _ in 0..64 {
                scheduler.deliver_async_io_messages();
                if !scheduler.vm_registries().os_signal_inbox.has_pending()
                    && scheduler.io.pending_selected_os_signal.is_none()
                {
                    return;
                }
            }
            panic!("selected OS-signal fan-out exceeded its bounded stage budget");
        }
    }

    #[test]
    fn trace_lifecycle_pause_preserves_the_original_queued_beam_slot() {
        std::thread::Builder::new()
            .name("trace-lifecycle-pause".into())
            .stack_size(crate::BEAM_INTERP_STACK_SIZE)
            .spawn(|| {
                let mut sched = make_scheduler_with_atom_table(AtomTable::default());
                sched
                    .kernel
                    .claim_resident_home()
                    .expect("the canonical Store home");
                let repr =
                    dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("arith"))
                        .expect("the committed arithmetic fixture");
                let module =
                    dreamvm_ir::lower(&repr, sched.arc_environment().bifs.bif_table.as_ref())
                        .expect("lower the real arithmetic fixture");
                let module = sched
                    .activate_portable_module(Arc::new(module))
                    .expect("activate the exact module owner");
                let function = sched
                    .atom_table()
                    .intern("add")
                    .expect("the existing entry");
                let entry = sched
                    .prepare_selected_direct_entry(
                        function,
                        &[
                            erly_etf::Term::SmallInteger(1),
                            erly_etf::Term::SmallInteger(2),
                        ],
                    )
                    .expect("the real add/2 arguments");
                let pid = sched.spawn_activated_module(module, entry, SpawnOpts::default());
                let original = sched
                    .kernel
                    .with_beam_task(&pid, |task| (task.interp.ip, task.interp.fcalls))
                    .expect("the actual queued task is seated");
                let generation = sched
                    .kernel
                    .test_resident_generation(&pid)
                    .expect("the published original seat");
                let residents = sched.resident_pids();
                let environment = sched.arc_environment();
                let permit = environment
                    .trace_lifecycle
                    .try_admit()
                    .expect("one prior publication");
                let reservation = environment
                    .trace_lifecycle
                    .try_reserve()
                    .expect("the reversible control");
                assert!(matches!(sched.run_one(), RunResult::TraceLifecycleWait));
                let reservation = match reservation.try_exclusive() {
                    Err(reservation) => reservation,
                    Ok(_) => panic!("a live publication prevents owner acknowledgement"),
                };
                assert_eq!(
                    sched
                        .kernel
                        .with_beam_task(&pid, |task| (task.interp.ip, task.interp.fcalls)),
                    Some(original)
                );
                assert_eq!(
                    sched.kernel.test_resident_generation(&pid),
                    Some(generation)
                );
                assert_eq!(sched.resident_pids(), residents);
                drop(permit);
                environment.trace_lifecycle.flush_wake_after_restore();
                assert!(matches!(sched.run_one(), RunResult::TraceLifecycleWait));
                let exclusive = match reservation.try_exclusive() {
                    Ok(exclusive) => exclusive,
                    Err(_) => {
                        panic!("the installed owner acknowledges only after admission drains")
                    }
                };
                assert!(exclusive.with_current(|| ()).is_some());
                assert!(matches!(sched.run_one(), RunResult::TraceLifecycleWait));
                assert_eq!(
                    sched
                        .kernel
                        .with_beam_task(&pid, |task| (task.interp.ip, task.interp.fcalls)),
                    Some(original)
                );
                assert_eq!(
                    sched.kernel.test_resident_generation(&pid),
                    Some(generation)
                );
                assert_eq!(sched.resident_pids(), residents);
                drop(exclusive);
                environment.trace_lifecycle.flush_wake_after_restore();
                let mut completed = false;
                for _ in 0..16 {
                    if let RunResult::Exited(exited, SchedulerExitReason::Normal, result) =
                        sched.run_one()
                        && exited == pid
                    {
                        assert_eq!(result.as_portable_small(), Some(3));
                        completed = true;
                        break;
                    }
                }
                assert!(completed, "release resumes the same real BEAM entry");
                assert!(!sched.resident_pids().contains(&pid));
            })
            .expect("start the real fixture thread")
            .join()
            .expect("the pause fixture completes");
    }

    #[test]
    fn same_home_spawn_parent_takeover_preserves_original_call_and_sources() {
        std::thread::Builder::new()
            .name("same-home-spawn-takeover".into())
            .stack_size(crate::BEAM_INTERP_STACK_SIZE)
            .spawn(|| {
                let mut sched = make_scheduler_with_atom_table(AtomTable::default());
                sched
                    .kernel
                    .claim_resident_home()
                    .expect("exact local Store home");
                let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
                    "trace_spawn_link_events",
                ))
                .expect("committed real linked-spawn fixture");
                let module =
                    dreamvm_ir::lower(&repr, sched.arc_environment().bifs.bif_table.as_ref())
                        .expect("lower existing fixture with canonical providers");
                let module = sched
                    .activate_portable_module(Arc::new(module))
                    .expect("activate existing fixture");
                let run = sched
                    .atom_table()
                    .intern("run")
                    .expect("existing entry name");
                let parent = sched.spawn_activated_module(
                    module,
                    EntryPoint {
                        function: run,
                        args: vec![],
                    },
                    SpawnOpts::default(),
                );
                let original_residents = sched.resident_pids();
                crate::process_kernel::TEST_LOCAL_SPAWN_REVOKED_PROOFS.with(|count| count.set(0));
                crate::process_kernel::TEST_LOCAL_SPAWN_PARENT_TAKEOVER.with(|armed| {
                    assert!(
                        armed
                            .borrow_mut()
                            .replace(sched.arc_environment())
                            .is_none()
                    );
                });
                let mut halted = false;
                for _ in 0..64 {
                    if let RunResult::HaltRequested(code) = sched.run_one() {
                        assert_eq!(code, 39);
                        halted = true;
                        break;
                    }
                }
                assert!(halted, "the actual producer reaches terminal takeover");
                crate::process_kernel::TEST_LOCAL_SPAWN_PARENT_TAKEOVER
                    .with(|armed| assert!(armed.borrow().is_none()));
                crate::process_kernel::TEST_LOCAL_SPAWN_REVOKED_PROOFS
                    .with(|count| assert_eq!(count.replace(0), 1));
                assert_eq!(
                    sched.resident_pids(),
                    original_residents,
                    "private child and its admission roll back before any child opcode"
                );
                // The restored postlease driver retires prepared sources without
                // consuming the original call or publishing its terminal result.
                let pending = sched
                    .kernel
                    .with_beam_task_mut(&parent, |task| {
                        match task.pending_resident_materialization.take() {
                            Some(crate::task::PendingResidentMaterialization::LocalSpawn(
                                pending,
                            )) => pending,
                            _ => panic!("the original call remains in its same cold seat"),
                        }
                    })
                    .expect("the original parent remains retained");
                assert!(pending.call.is_some());
                assert!(matches!(
                    pending.phase,
                    crate::task::PendingResidentLocalSpawnPhase::Ready
                ));
                pending
                    .retire()
                    .expect("guard-free original call retirement");
                assert!(
                    sched
                        .kernel
                        .with_beam_task(&parent, |task| task
                            .pending_resident_materialization
                            .is_none())
                        .expect("same parent after cleanup")
                );
                assert_eq!(sched.resident_pids(), original_residents);
            })
            .expect("start exact real fixture thread")
            .join()
            .expect("revocation fixture completes");
    }

    #[test]
    fn cleanup_source_halt_finishes_the_invoking_slot_without_another_opcode() {
        std::thread::Builder::new()
            .name("cleanup-source-halt".into())
            .stack_size(crate::BEAM_INTERP_STACK_SIZE)
            .spawn(|| {
                fn first_x(
                    interp: &mut dreamvm_interp::ProcessImpl,
                ) -> dreamvm_term::ExecutionWord {
                    let mut first = None;
                    interp.visit_execution_roots_mut(
                        dreamvm_interp::InterpreterExecutionRootLifecycle::Running {
                            x_extent: 1,
                            y_extent: 0,
                        },
                        |role, word| {
                            if role == dreamvm_interp::InterpreterExecutionRootRole::XRegister {
                                first = Some(*word);
                            }
                        },
                        |_, _, _, _, _| {},
                        |_, _, _, _| {},
                        |_, _, _, _| {},
                        |_, _, _, _, _| {},
                        |_, _, _, _, _, _| {},
                    );
                    first.expect("the real entry's first argument is inventoried")
                }
                struct HaltOnDrop {
                    environment: Arc<crate::environment::Environment>,
                    drops: Arc<std::sync::atomic::AtomicUsize>,
                }
                impl Drop for HaltOnDrop {
                    fn drop(&mut self) {
                        self.drops.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        self.environment
                            .request_global_halt(23, crate::HaltKind::Immediate);
                    }
                }
                impl dreamvm_term::ErasedResource for HaltOnDrop {
                    fn is_closed(&self) -> bool {
                        false
                    }
                    fn force_close(&self) {}
                    fn as_any(&self) -> &dyn std::any::Any {
                        self
                    }
                }

                let mut sched = make_scheduler_with_atom_table(AtomTable::default());
                sched
                    .kernel
                    .claim_resident_home()
                    .expect("the direct cleanup fixture claims its canonical Store home");
                let repr =
                    dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("arith"))
                        .expect("parse real arithmetic fixture");
                let module =
                    dreamvm_ir::lower(&repr, sched.arc_environment().bifs.bif_table.as_ref())
                        .expect("lower real arithmetic fixture");
                let module = sched
                    .activate_portable_module(Arc::new(module))
                    .expect("activate exact arithmetic owner");
                let function = sched.atom_table().intern("add").expect("add entry");
                let entry = sched
                    .prepare_selected_direct_entry(
                        function,
                        &[
                            erly_etf::Term::SmallInteger(1),
                            erly_etf::Term::SmallInteger(2),
                        ],
                    )
                    .expect("prepare genuine add/2 arguments");
                let pid = sched.spawn_activated_module(module, entry, SpawnOpts::default());

                let environment = sched.arc_environment();
                let drops = Arc::new(std::sync::atomic::AtomicUsize::new(0));
                let resource = dreamvm_term::ResourceRef::from_erased(
                    Arc::new(HaltOnDrop {
                        environment: Arc::clone(&environment),
                        drops: Arc::clone(&drops),
                    }),
                    "cleanup_halt_resource",
                );
                let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, _| {
                    let resource = builder.resource(resource)?;
                    builder.select_result(resource)
                })
                .expect("prepare the same owned resource recipe used by cancellation tests");
                let (source, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
                    sched.kernel.state().term_domain_lease(),
                    plan,
                    |_| -> Result<dreamvm_term::AtomIndex, std::convert::Infallible> {
                        unreachable!()
                    },
                )
                .expect("build immutable resource source");
                assert!(!incident);
                let plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
                    let nil = builder.nil()?;
                    builder.select_result(nil)
                })
                .expect("prepare the source-free output recipe");
                let original = sched
                    .kernel
                    .with_beam_task_mut(&pid, |task| {
                        let original = (task.interp.ip, first_x(&mut task.interp));
                        task.interp.retain_resident_code_mutation_retirement(
                            dreamvm_interp::ResidentCodeMutationRetirement::OwnedBuildRecipe(
                                vec![source],
                                plan,
                            ),
                        );
                        original
                    })
                    .expect("the real BEAM task retains its canonical source receipt");
                let switches = environment.vm_registries.runtime_metrics.context_switches();
                let mut halted = false;
                for _ in 0..400 {
                    match sched.run_one() {
                        RunResult::HaltRequested(23) => {
                            halted = true;
                            break;
                        }
                        RunResult::Yielded(ref owner) if owner == &pid => {}
                        RunResult::ProfileDeliveryWait | RunResult::TraceLifecycleWait => {}
                        other => panic!("cleanup halt must not execute add/2: {other:?}"),
                    }
                }
                assert!(halted);
                assert_eq!(drops.load(std::sync::atomic::Ordering::SeqCst), 1);
                assert_eq!(
                    sched.kernel.with_beam_task_mut(&pid, |task| (
                        task.interp.ip,
                        first_x(&mut task.interp)
                    )),
                    Some(original)
                );
                assert_eq!(
                    environment.vm_registries.runtime_metrics.context_switches() - switches,
                    1
                );
                // Immediate halt seals term publication during cleanup. This
                // case proves the invoking slot without publishing after that seal.
                assert_eq!(
                    sched.test_with_resident(&pid, |process| process.reductions),
                    Some(0)
                );
            })
            .expect("spawn canonical BEAM stack")
            .join()
            .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
    }

    #[test]
    fn cleanup_source_panic_delivers_the_invoking_slot_edges_before_close() {
        std::thread::Builder::new()
            .name("cleanup-source-panic".into())
            .stack_size(crate::BEAM_INTERP_STACK_SIZE)
            .spawn(|| {
                fn first_x(
                    interp: &mut dreamvm_interp::ProcessImpl,
                ) -> dreamvm_term::ExecutionWord {
                    let mut first = None;
                    interp.visit_execution_roots_mut(
                        dreamvm_interp::InterpreterExecutionRootLifecycle::Running {
                            x_extent: 1,
                            y_extent: 0,
                        },
                        |role, word| {
                            if role == dreamvm_interp::InterpreterExecutionRootRole::XRegister {
                                first = Some(*word);
                            }
                        },
                        |_, _, _, _, _| {},
                        |_, _, _, _| {},
                        |_, _, _, _| {},
                        |_, _, _, _, _| {},
                        |_, _, _, _, _, _| {},
                    );
                    first.expect("the real entry's first argument is inventoried")
                }
                struct PanicOnDrop {
                    drops: Arc<std::sync::atomic::AtomicUsize>,
                }
                impl Drop for PanicOnDrop {
                    fn drop(&mut self) {
                        self.drops.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        panic!("selected cleanup source incident");
                    }
                }
                impl dreamvm_bif_traits::SelectedMetaTraceCallbackOwner for PanicOnDrop {
                    fn emit_trace(
                        &mut self,
                        _environment: &mut dyn dreamvm_bif_traits::NifResourceCallbackEnv,
                        _arguments: &[Arc<dreamvm_bif_traits::NifCallTermDocument>; 5],
                    ) -> dreamvm_bif_traits::SelectedTracerCallbackResult {
                        unreachable!("a withdrawn cleanup owner cannot emit another trace")
                    }

                    fn retire(self: Box<Self>) -> std::thread::Result<()> {
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self)))
                    }
                }

                let mut sched = make_scheduler_with_atom_table(AtomTable::default());
                // Seat and park a genuine BEAM receive owner before the
                // arithmetic producer exists. Complete its trace arrivals
                // without executing the receiver during containment.
                let tracer_repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
                    "waiting_suspend",
                ))
                .expect("parse genuine parked receive fixture");
                let tracer_module = dreamvm_ir::lower(
                    &tracer_repr,
                    sched.arc_environment().bifs.bif_table.as_ref(),
                )
                .expect("lower genuine parked receive fixture");
                let tracer_module = sched
                    .activate_portable_module(Arc::new(tracer_module))
                    .expect("activate genuine receive owner");
                let watched = sched.atom_table().intern("watched").expect("watched entry");
                let tracer_entry = sched
                    .prepare_selected_direct_entry(watched, &[])
                    .expect("prepare genuine watched/0 entry");
                let tracer =
                    sched.spawn_activated_module(tracer_module, tracer_entry, SpawnOpts::default());
                let mut parked = false;
                for _ in 0..64 {
                    match sched.run_one() {
                        RunResult::Waiting(ref owner) if owner == &tracer => {
                            parked = true;
                            break;
                        }
                        RunResult::Yielded(ref owner) if owner == &tracer => {}
                        other => {
                            panic!("watched/0 must park before the producer starts: {other:?}")
                        }
                    }
                }
                assert!(
                    parked,
                    "the genuine receive owner parks within its bounded entry drive"
                );
                let repr =
                    dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("arith"))
                        .expect("parse real arithmetic fixture");
                let module =
                    dreamvm_ir::lower(&repr, sched.arc_environment().bifs.bif_table.as_ref())
                        .expect("lower real arithmetic fixture");
                let module = sched
                    .activate_portable_module(Arc::new(module))
                    .expect("activate exact arithmetic owner");
                let function = sched.atom_table().intern("add").expect("add entry");
                let entry = sched
                    .prepare_selected_direct_entry(
                        function,
                        &[
                            erly_etf::Term::SmallInteger(1),
                            erly_etf::Term::SmallInteger(2),
                        ],
                    )
                    .expect("prepare genuine add/2 arguments");
                let pid = sched.spawn_activated_module(module, entry, SpawnOpts::default());

                let environment = sched.arc_environment();
                {
                    let mut sessions = environment.vm_registries.trace_write();
                    let reservation = sessions
                        .reserve_selected_tracee(dreamvm_trace::registry::SESSION_DEFAULT, 1)
                        .expect("reserve the running tracee");
                    let displaced = sessions
                        .publish_selected_tracee(
                            &reservation,
                            pid.clone(),
                            dreamvm_trace::registry::SelectedTraceePublication::Set {
                                flags: dreamvm_trace::flags::TRACE_SCHED
                                    | dreamvm_trace::flags::TRACE_SCHED_EXIT,
                                association:
                                    dreamvm_trace::registry::SelectedTraceeAssociation::Direct(
                                        dreamvm_trace::registry::SelectedTraceDestination::Process(
                                            tracer.clone(),
                                        ),
                                    ),
                            },
                        )
                        .expect("publish canonical running trace association");
                    drop(sessions);
                    drop(displaced);
                    drop(reservation);
                }
                sched
                    .test_with_resident_mut_preserving_membership(&pid, |process| {
                        process.flags.trace_flags = dreamvm_trace::flags::TRACE_SCHED
                            | dreamvm_trace::flags::TRACE_SCHED_EXIT;
                    })
                    .expect("retain the producer's running trace gate");

                let drops = Arc::new(std::sync::atomic::AtomicUsize::new(0));
                // An actual callback-owner cleanup incident propagates through
                // this receipt. Fragment resource destructors instead contain
                // their panic internally and do not select process containment.
                let callback = Box::new(PanicOnDrop {
                    drops: Arc::clone(&drops),
                });
                let original = sched
                    .kernel
                    .with_beam_task_mut(&pid, |task| {
                        let original = (task.interp.ip, first_x(&mut task.interp));
                        task.interp.retain_resident_code_mutation_retirement(
                            dreamvm_interp::ResidentCodeMutationRetirement::MetaCallback(callback),
                        );
                        original
                    })
                    .expect("the real BEAM task retains its canonical source receipt");
                let switches = environment.vm_registries.runtime_metrics.context_switches();
                let mut closed = false;
                for _ in 0..64 {
                    // A retained completion may already own the directory's
                    // close claim. Ordinary task loans apply only before that
                    // one-way transition; the same FIFO completes physical close.
                    if sched.kernel.test_resident_generation(&pid).is_some() {
                        let current = sched
                            .kernel
                            .with_beam_task_mut(&pid, |task| {
                                (task.interp.ip, first_x(&mut task.interp))
                            })
                            .expect("the live invoking owner retains its task");
                        assert_eq!(current, original, "cleanup never advances add/2");
                    }
                    match sched.run_one() {
                        RunResult::Yielded(ref owner) | RunResult::Waiting(ref owner)
                            if owner == &pid => {}
                        RunResult::ProfileDeliveryWait | RunResult::TraceLifecycleWait => {}
                        other => panic!("cleanup incident must not execute add/2: {other:?}"),
                    }
                    if !sched.kernel.resident_pids().contains(&pid)
                        && !sched.test_contains_resident(&pid)
                    {
                        closed = true;
                        break;
                    }
                }
                assert!(
                    closed,
                    "the invoking resident closes within the bounded completion drive"
                );
                assert_eq!(drops.load(std::sync::atomic::Ordering::SeqCst), 1);
                assert_eq!(
                    environment.vm_registries.runtime_metrics.context_switches() - switches,
                    1,
                );
                assert!(
                    sched
                        .kernel
                        .residents
                        .with_beam_task(&tracer, |_| ())
                        .unwrap()
                        .is_some()
                );
                // The VM stays open after source cleanup containment. Finish
                // the exact parked receiver's arrivals without executing it.
                for _ in 0..64 {
                    sched.kernel.drain_selected_process_signals_with_ports(
                        &tracer,
                        Some(true),
                        &mut sched.io.port_table,
                        &sched.env.socket_delivery_registry,
                    );
                    if sched.test_with_resident(&tracer, |process| process.inbox.message_len())
                        == Some(3)
                    {
                        break;
                    }
                }
                assert_eq!(
                    sched.test_with_resident(&tracer, |process| process.inbox.message_len()),
                    Some(3),
                    "invoking slot and physical-close edges reach the exact tracer mailbox"
                );
                let mut operations = Vec::new();
                loop {
                    let mut observed = None;
                    for _ in 0..64 {
                        match sched.test_take_mailbox_message(&tracer) {
                            Ok(message) => {
                                observed = Some(message);
                                break;
                            }
                            Err(
                                crate::process_kernel::SelectedFileDeviceMailboxTakeFailure::Source(
                                    dreamvm_process::ResidentNativeMailboxTakeFailure::Pending,
                                ),
                            ) => {}
                            Err(error) => panic!("running trace observation failed: {error:?}"),
                        }
                    }
                    let Some(message) = observed.expect("bounded mailbox observation completes")
                    else {
                        break;
                    };
                    let erly_etf::Term::Tuple(ref fields) =
                        dreamvm_etf::owned_to_etf(message).unwrap()
                    else {
                        panic!("running trace is a tuple");
                    };
                    assert_eq!(fields.len(), 4);
                    assert_eq!(
                        fields[0],
                        erly_etf::Term::Atom(erly_symbols::Atom::known("trace"))
                    );
                    assert_eq!(fields[1], erly_etf::Term::Pid(pid.to_erly()));
                    operations.push(fields[2].clone());
                }
                // The invoking slot contributes in/out_exiting. Its retained
                // completion admits out_exited before consuming physical close.
                assert_eq!(
                    operations,
                    vec![
                        erly_etf::Term::Atom(erly_symbols::Atom::known("in")),
                        erly_etf::Term::Atom(erly_symbols::Atom::known("out_exiting")),
                        erly_etf::Term::Atom(erly_symbols::Atom::known("out_exited")),
                    ]
                );
            })
            .expect("spawn canonical BEAM stack")
            .join()
            .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
    }

    #[test]
    fn scheduler_drop_closes_retained_on_load_effect_after_resident_sweep() {
        let mut scheduler = make_scheduler_with_atom_table(AtomTable::default());
        let environment = scheduler.arc_environment();
        scheduler.on_load_terminal_effects.push_back(
            crate::task::OnLoadCoordinatorTerminalEffect {
                destination: crate::task::OnLoadCoordinatorDestination::CodeService {
                    operation: 7,
                },
                module: erly_symbols::Atom::from_utf8(b"shutdown_on_load")
                    .expect("test module atom"),
                phase: dreamvm_interp::OnLoadCoordinatorPhase::PurgingFailed,
                outcome: crate::task::OnLoadCoordinatorTerminalOutcome::Terminated,
                retry_after_capacity_epoch: Some(0),
            },
        );

        drop(scheduler);

        assert!(
            environment
                .code_server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_closed(),
            "retained shutdown work fails closed instead of losing its route"
        );
    }

    #[test]

    fn scheduler_drop_discards_only_its_shared_autoload_intents() {
        let mut first = make_scheduler_with_atom_table(AtomTable::default());
        let mut second = first.new_sibling(SchedulerId(2));
        let environment = first.arc_environment();
        let module = AtomIndex::pack(
            erly_symbols::Atom::from_utf8(b"native_apply_shutdown_autoload")
                .expect("test module atom"),
            0,
            0,
        );
        let first_intent = crate::autoload::ModuleLoadIntentId::new(first.id, 41);
        let second_intent = crate::autoload::ModuleLoadIntentId::new(second.id, 42);
        let first_wake = first.runtime_helper_pid.clone();
        let second_wake = second.runtime_helper_pid.clone();
        let flight = {
            let mut coordinator = environment
                .autoload
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let crate::autoload::BeginFlight::Leader(flight) =
                coordinator.begin_intent(&module, first_intent, &first_wake)
            else {
                panic!("the first scheduler owns the test flight")
            };
            assert!(matches!(
                coordinator.begin_intent(&module, second_intent, &second_wake),
                crate::autoload::BeginFlight::Waiting
            ));
            flight
        };

        for (scheduler, intent, pid) in [
            (&mut first, first_intent, first_wake),
            (&mut second, second_intent, second_wake.clone()),
        ] {
            let key = pid
                .local_parts(scheduler.vm_identity_domain())
                .expect("the helper belongs to the shared VM");
            assert!(
                scheduler
                    .io
                    .module_load_intents
                    .insert(
                        intent,
                        crate::io::PendingModuleLoadOperation::SpawnIntent {
                            pid,
                            module: module.clone(),
                            completion: None,
                        },
                    )
                    .is_none()
            );
            assert!(
                scheduler
                    .io
                    .spawn_module_load_intents
                    .insert(key, intent)
                    .is_none()
            );
        }

        drop(first);

        let mut coordinator = environment
            .autoload
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let wakes =
            coordinator.complete(&module, flight, crate::autoload::AutoloadCompletion::Loaded);
        assert_eq!(wakes.intent_owners, vec![second_wake]);
        assert!(coordinator.take_intent_completion(first_intent).is_none());
        assert!(matches!(
            coordinator.take_intent_completion(second_intent),
            Some(crate::autoload::AutoloadCompletion::Loaded)
        ));
        drop(coordinator);
        drop(second);
    }

    #[test]
    fn retained_on_load_recovery_reports_and_wakes_one_capacity_wait() {
        let mut scheduler = make_scheduler_with_atom_table(AtomTable::default());
        let full = scheduler.test_resident_count() as u32;
        scheduler.set_max_processes(full);
        scheduler.on_load_terminal_effects.push_back(
            crate::task::OnLoadCoordinatorTerminalEffect {
                destination: crate::task::OnLoadCoordinatorDestination::CodeService {
                    operation: 11,
                },
                module: erly_symbols::Atom::from_utf8(b"capacity_on_load")
                    .expect("test module atom"),
                phase: dreamvm_interp::OnLoadCoordinatorPhase::PurgingFailed,
                outcome: crate::task::OnLoadCoordinatorTerminalOutcome::Terminated,
                retry_after_capacity_epoch: None,
            },
        );

        let wait = match scheduler.run_one() {
            RunResult::ProcessCapacityWait(wait) => wait,
            other => panic!("retained recovery must report capacity wait, got {other:?}"),
        };
        assert_eq!(scheduler.on_load_terminal_effects.len(), 1);
        assert_eq!(
            scheduler.on_load_terminal_effects[0].retry_after_capacity_epoch,
            Some(wait.epoch())
        );

        let notified = scheduler.scheduler_inbox_notify().notified_owned();
        tokio::pin!(notified);
        notified.as_mut().enable();
        scheduler.set_max_processes(full + 1);
        assert_ne!(
            scheduler.kernel.state().process_capacity_epoch(),
            wait.epoch(),
            "a full admission gaining one seat advances the exact epoch"
        );
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("capacity wake test runtime")
            .block_on(notified);
        scheduler.park_for_process_capacity(wait);
    }

    #[test]
    fn failed_host_reaper_wakes_sibling_capacity_wait_for_one_recovery() {
        struct IdleHost;

        impl dreamvm_rust_process::RustProcess for IdleHost {
            fn handle_message_owned(&mut self, _msg: dreamvm_term::OwnedTerm) {}
        }

        let set = SchedulerSet::build(make_scheduler_with_atom_table(AtomTable::default()), 2);
        let mut schedulers = set.into_schedulers();
        let mut waiter = schedulers.remove(0);
        let mut reaper = schedulers.remove(0);
        let failed_host = reaper
            .admit_root_rust_host(
                IdleHost,
                crate::RootRustHostConfig::new(SpawnOpts::default(), "capacity_reap_host"),
            )
            .expect("the failed-host fixture reserves one process seat");
        let full = (waiter.test_resident_count() + reaper.test_resident_count()) as u32;
        waiter.set_max_processes(full);
        waiter
            .on_load_terminal_effects
            .push_back(crate::task::OnLoadCoordinatorTerminalEffect {
                destination: crate::task::OnLoadCoordinatorDestination::CodeService {
                    operation: 13,
                },
                module: erly_symbols::Atom::from_utf8(b"capacity_reap_on_load")
                    .expect("test module atom"),
                phase: dreamvm_interp::OnLoadCoordinatorPhase::PurgingFailed,
                outcome: crate::task::OnLoadCoordinatorTerminalOutcome::Terminated,
                retry_after_capacity_epoch: None,
            });

        let wait = match waiter.run_one() {
            RunResult::ProcessCapacityWait(wait) => wait,
            other => panic!("full sibling must report capacity wait, got {other:?}"),
        };
        let notified = waiter.scheduler_inbox_notify().notified_owned();
        tokio::pin!(notified);
        notified.as_mut().enable();

        reaper.reap_failed_hosted_service_start(&failed_host);
        assert_eq!(
            waiter.kernel.state().process_capacity_epoch(),
            wait.epoch() + 1,
            "the exact failed-host close releases one shared process seat"
        );
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("cross-scheduler capacity wake runtime")
            .block_on(notified);
        waiter.park_for_process_capacity(wait);

        let _ = waiter.run_one();
        assert!(
            waiter.on_load_terminal_effects.is_empty(),
            "one epoch movement consumes the sole retained recovery effect"
        );
        let settled_epoch = waiter.kernel.state().process_capacity_epoch();
        reaper.reap_failed_hosted_service_start(&failed_host);
        assert_eq!(
            waiter.kernel.state().process_capacity_epoch(),
            settled_epoch,
            "reaping the same failed host again cannot release or wake twice"
        );
    }

    #[test]
    fn borrowed_dispatch_entry_retains_its_view_and_reacquires_after_publication() {
        let atoms = AtomTable::default();
        let (first, _) = trivial_module(&atoms, "borrowed_entry_reload", 1);
        let (second, _) = trivial_module(&atoms, "borrowed_entry_reload", 2);
        let mut scheduler = make_scheduler_with_atom_table(atoms);
        let name = scheduler
            .atom_table()
            .intern("borrowed_entry_reload")
            .unwrap();
        let first = scheduler.activate_portable_module(Arc::new(first)).unwrap();
        let entry = scheduler.env.modules.borrow_current_dispatch_snapshot();
        let original_epoch = scheduler.env.code_load_epoch.load();
        assert!(Arc::ptr_eq(entry.dispatch().get(&name).unwrap(), &first));

        let second = scheduler
            .activate_portable_module(Arc::new(second))
            .unwrap();
        assert!(scheduler.env.code_load_epoch.load() > original_epoch);
        assert!(Arc::ptr_eq(entry.dispatch().get(&name).unwrap(), &first));
        let resumed = scheduler.env.modules.borrow_current_dispatch_snapshot();
        assert!(Arc::ptr_eq(resumed.dispatch().get(&name).unwrap(), &second));
        assert!(!Arc::ptr_eq(entry.dispatch(), resumed.dispatch()));

        scheduler.unregister_module(&name);
        assert!(Arc::ptr_eq(resumed.dispatch().get(&name).unwrap(), &second));
        assert!(
            !scheduler
                .env
                .modules
                .borrow_current_dispatch_snapshot()
                .dispatch()
                .contains_key(&name)
        );
    }

    #[test]
    fn portable_activation_rejects_a_third_unpurged_generation_without_mutation() {
        let atom_table = AtomTable::default();
        let (first, _) = trivial_module(&atom_table, "joined_register_limit", 1);
        let (second, _) = trivial_module(&atom_table, "joined_register_limit", 2);
        let (third, _) = trivial_module(&atom_table, "joined_register_limit", 3);
        let mut scheduler = make_scheduler_with_atom_table(atom_table);
        let name = scheduler
            .atom_table()
            .intern("joined_register_limit")
            .expect("test module atom");
        let first = scheduler
            .activate_portable_module(Arc::new(first))
            .expect("first generation joins both authorities");
        let second = scheduler
            .activate_portable_module(Arc::new(second))
            .expect("second generation joins both authorities");
        let third = scheduler
            .activate_portable_module(Arc::new(third))
            .expect_err("a third portable owner requires the old generation to be purged");
        #[cfg(not(target_pointer_width = "64"))]
        assert!(matches!(
            third,
            PortableModuleBatchActivationError::Staging {
                source: StageModuleError::NotPurged { .. }
            }
        ));
        #[cfg(target_pointer_width = "64")]
        assert!(matches!(
            third,
            PortableModuleBatchActivationError::BatchReservation {
                source: ModuleActivationBatchReservationFailure::Rejected(ref failures)
            } if matches!(failures.as_slice(), [StageModuleError::NotPurged { .. }])
        ));

        let dispatch = scheduler
            .acquire_current_dispatch_module(&name)
            .expect("second generation remains the sole current dispatch owner");
        let callable = scheduler
            .code_server()
            .acquire_current_for_dispatch(name.atom())
            .expect("second generation remains callable current");
        assert!(Arc::ptr_eq(&dispatch, &second));
        assert!(Arc::ptr_eq(&callable, &second));
        assert!(!Arc::ptr_eq(&dispatch, &first));
    }

    #[test]
    fn sibling_registration_reads_the_same_exact_dispatch_owner() {
        let atom_table = AtomTable::default();
        let (first, _) = trivial_module(&atom_table, "joined_register_siblings", 1);
        let (second, _) = trivial_module(&atom_table, "joined_register_siblings", 2);
        let mut scheduler = make_scheduler_with_atom_table(atom_table);
        let name = scheduler
            .atom_table()
            .intern("joined_register_siblings")
            .expect("test module atom");
        let first = scheduler
            .activate_portable_module(Arc::new(first))
            .expect("first generation joins both authorities");
        let second = scheduler
            .activate_portable_module(Arc::new(second))
            .expect("second generation joins both authorities");
        let set = SchedulerSet::build(scheduler, 2);
        let mut schedulers = set.into_schedulers();
        let left = schedulers.remove(0);
        let right = schedulers.remove(0);

        let left_dispatch = left
            .acquire_current_dispatch_module(&name)
            .expect("one sibling generation remains dispatchable");
        let right_dispatch = right
            .acquire_current_dispatch_module(&name)
            .expect("the sibling registry exposes the same current owner");
        assert!(Arc::ptr_eq(&left_dispatch, &right_dispatch));
        assert!(Arc::ptr_eq(&right_dispatch, &second));
        assert!(!Arc::ptr_eq(&right_dispatch, &first));
    }

    #[test]
    fn unpublished_activation_is_not_executable_until_registry_commit() {
        let atom_table = AtomTable::default();
        let (first, _) = trivial_module(&atom_table, "portable_publish_barrier", 1);
        let (second, _) = trivial_module(&atom_table, "portable_publish_barrier", 2);
        let mut scheduler = make_scheduler_with_atom_table(atom_table);
        let name = scheduler
            .atom_table()
            .intern("portable_publish_barrier")
            .expect("test module atom");
        let first = scheduler
            .activate_portable_module(Arc::new(first))
            .expect("first generation enters the dispatch registry");
        let second = scheduler.activate_test_module_unpublished(second);

        let before = scheduler
            .acquire_current_dispatch_module(&name)
            .expect("the first generation remains current before publication");
        assert!(Arc::ptr_eq(&before, &first));
        assert!(!Arc::ptr_eq(&before, &second));

        scheduler
            .publish_module_registration_batch(vec![Arc::clone(&second)])
            .expect("the exact activated owner publishes atomically");
        let after = scheduler
            .acquire_current_dispatch_module(&name)
            .expect("the published generation becomes current");
        assert!(Arc::ptr_eq(&after, &second));
    }

    #[test]
    fn selected_wedge_snapshot_uses_the_owned_process_summary() {
        let mut scheduler = make_scheduler_with_atom_table(AtomTable::default());
        let placeholder = scheduler.runtime_helper_pid.clone();
        let taskless = scheduler.test_admit_resident(SpawnOpts::default());
        assert!(placeholder.id() < taskless.id());

        let name = scheduler.atom_table().intern("wedge_named").unwrap();
        scheduler
            .test_with_resident_ops(|residents| residents.register_name(name, taskless.clone()))
            .unwrap();
        scheduler
            .test_with_resident_mut_rescheduled(&taskless, |process| {
                process.status = ProcessStatus::Suspended;
            })
            .unwrap();

        let expected = format!(
            concat!(
                "live processes:\n",
                "  pid={} kind=placeholder status=Runnable ",
                "module=<internal-placeholder> ip=0 mbox=0\n",
                "  pid={} name=wedge_named kind=task status=Suspended ",
                "module=<no-task> ip=0 mbox=0\n",
            ),
            placeholder.id(),
            taskless.id(),
        );
        assert_eq!(Scheduler::render_process_snapshot(&mut scheduler), expected);
    }

    /// A wedge report must not describe a native (Rust-hosted) process as a
    /// BEAM task with no code.
    ///
    /// The renderer's only execution-owner question used to be "does a BEAM
    /// task exist for this pid?". A native host never has one, so every
    /// Rust-hosted process rendered `kind=task module=<no-task>` -- which reads
    /// as a BEAM process whose module went missing, i.e. as a VM bug, rather
    /// than as a process whose execution owner is a Rust host that the report
    /// simply is not describing.
    #[test]
    fn wedge_snapshot_names_a_native_host_rather_than_calling_it_a_codeless_task() {
        use dreamvm_rust_process::RustProcess;

        struct Idle;
        impl RustProcess for Idle {
            fn handle_message_owned(&mut self, _msg: dreamvm_term::OwnedTerm) {}
        }

        let mut scheduler = make_scheduler_with_atom_table(AtomTable::default());
        let host = scheduler
            .admit_root_rust_host(
                Idle,
                crate::RootRustHostConfig::new(SpawnOpts::default(), "wedge_probe_host"),
            )
            .expect("test process capacity");

        let snapshot = Scheduler::render_process_snapshot(&mut scheduler);
        let line = snapshot
            .lines()
            .find(|line| line.contains(&format!("pid={}", host.id())))
            .unwrap_or_else(|| panic!("the native host must appear in the snapshot:\n{snapshot}"));

        assert!(
            line.contains("kind=native"),
            "a Rust-hosted process must be reported as native, got: {line}"
        );
        assert!(
            !line.contains("<no-task>"),
            "a native host has no BEAM task by construction; reporting the \
             absence as a missing module is a false defect report: {line}"
        );
        assert!(
            line.contains("wedge_probe_host"),
            "the report must name the native host type so the reader knows \
             which host to look at: {line}"
        );
    }

    /// A wedge report must not describe a process that holds a queued signal as
    /// having nothing to do.
    ///
    /// `mbox` counts folded MESSAGES only: `Inbox::message_len` excludes
    /// `InboxEntry::Signal`, and `Inbox::peek_all` skips them. A process parked
    /// with an unprocessed link/monitor/exit signal therefore rendered exactly
    /// like an idle process with an empty mailbox, which sends the reader
    /// looking for the wrong waiter.
    #[test]
    fn wedge_snapshot_reports_a_queued_signal_instead_of_an_empty_mailbox() {
        let mut scheduler = make_scheduler_with_atom_table(AtomTable::default());
        let parked = scheduler.test_admit_resident(SpawnOpts::default());
        let linker = scheduler.test_admit_resident(SpawnOpts::default());

        scheduler
            .test_with_resident_mut_preserving_membership(&parked, |process| {
                process.push_signal(dreamvm_process::Signal::link(linker.clone()));
            })
            .expect("freshly spawned resident");

        let snapshot = Scheduler::render_process_snapshot(&mut scheduler);
        let line = snapshot
            .lines()
            .find(|line| line.contains(&format!("pid={} ", parked.id())))
            .unwrap_or_else(|| panic!("the parked process must appear:\n{snapshot}"));

        assert!(
            line.contains("mbox=0"),
            "a signal is not a message, so the message count stays 0: {line}"
        );
        assert!(
            line.contains("sigs=1"),
            "a queued signal is pending work and must be reported, otherwise \
             the wedge report claims this process has nothing to do: {line}"
        );
    }

    /// `SpawnOpts` with `ProcessPriority::High`.
    fn high_priority_opts() -> SpawnOpts {
        SpawnOpts {
            priority: Some(ProcessPriority::High),
            ..Default::default()
        }
    }

    /// A contained panic that unwound while holding a shared environment lock
    /// must not make the VM unusable for every scheduler that follows.
    ///
    /// The code server and code path are held by every scheduler on module-miss
    /// and code-loading paths. Resolving a poisoned one with `unwrap` re-raised
    /// the original panic on whichever scheduler thread arrived next, outside
    /// any `catch_unwind`, turning one contained `rust_panic` into a permanent
    /// VM-wide failure. Their critical sections are plain container work, so
    /// recovery is correct; see the "Mutex poisoning" section of
    /// `docs/stewardship/resilience.md`. Dispatch publication is lock-free and
    /// remains independently observable after either panic.
    #[test]
    fn poisoned_environment_locks_still_serve_code_queries() {
        let sched = make_scheduler_with_atom_table(AtomTable::default());
        let env = Arc::clone(&sched.env);

        for poison in [0usize, 1] {
            let env = Arc::clone(&env);
            let panicked = std::thread::spawn(move || {
                match poison {
                    0 => {
                        let _g = env.code_server.lock().unwrap();
                        panic!("contained panic while holding the code server");
                    }
                    _ => {
                        let _g = env.code_path.write().unwrap();
                        panic!("contained panic while holding the code path");
                    }
                };
            })
            .join();
            assert!(panicked.is_err(), "the helper thread must have panicked");
        }

        // Every reader still answers rather than re-raising the panic.
        let missing = sched.atom_table().intern("nope").expect("atom capacity");
        assert!(sched.acquire_current_dispatch_module(&missing).is_none());
        let _path = sched.code_path();
        let _server = sched.code_server();
    }

    #[test]
    fn abnormal_port_exit_revokes_the_non_trapping_owner_exactly_once() {
        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        sched
            .kernel
            .claim_resident_home()
            .expect("the proof owns the exact resident home");
        let pid = sched.test_admit_resident(SpawnOpts::default());
        let owner = sched
            .capture_resource_owner(&pid)
            .expect("new process has an owner capability");
        let (down_tx, down_rx) = mpsc::channel();
        let resource =
            Resource::new_owned(PortOwnerProbe(down_tx), &owner).expect("track the port owner");
        let port = sched
            .vm_identity_domain()
            .mint_port(7)
            .expect("the test port fits this scheduler VM");
        let reason = OwnedTerm::portable_atom(erly_symbols::Atom::known("port_failure"));
        let delivery = match sched.kernel.state().prepare_resident_port_exit(
            &pid,
            &pid,
            &port,
            dreamvm_process::PreparedResidentPortExitReason::Abnormal(&reason),
        ) {
            dreamvm_process::PreparedResidentPortExit::Ready(delivery) => delivery,
            _ => panic!("the live port owner accepts its prepared exit"),
        };
        sched
            .kernel
            .commit_selected_natural_port_exit(delivery)
            .unwrap();
        assert!(sched.kernel.resident_has_staged_ingress(&pid));
        let staged = sched
            .kernel
            .drain_selected_resident_staging_with_tracer_context(
                &pid,
                Some(&mut sched.io.port_table),
                &crate::selected_tracer_event::SelectedTracerEventContext::new(&sched.env),
                sched.id.0,
            );
        assert!(
            matches!(
                staged,
                crate::process_kernel::ResidentStagedDrainOutcome::SignalBoundary {
                    retirement_incident: false,
                }
            ),
            "the accepted Port exit reaches the original arrival-ordered inbox"
        );
        sched.drain_taskless_process_work(&pid);
        assert_eq!(
            sched.kernel.pending_owner_exit_retry_len(),
            1,
            "the original Port-signal terminal remains in scheduler cleanup custody"
        );
        assert!(
            down_rx.try_recv().is_err(),
            "owner hooks wait for the canonical external cleanup join"
        );
        let _ = sched.run_one();

        assert!(!sched.is_alive(&pid));
        assert_eq!(
            down_rx
                .recv_timeout(std::time::Duration::from_secs(1))
                .expect("port-owner cleanup fires"),
            pid
        );
        assert!(
            down_rx
                .recv_timeout(std::time::Duration::from_millis(25))
                .is_err(),
            "port-owner hook fires exactly once"
        );
        assert_eq!(
            resource.track_owner(&owner),
            Err(ResourceOwnerError::OwnerExited)
        );
    }

    struct PanickingRustHost;

    impl dreamvm_rust_process::RustProcess for PanickingRustHost {
        fn handle_message_owned(&mut self, _msg: dreamvm_term::OwnedTerm) {
            panic!("scheduler-driven Rust host failed")
        }
    }

    #[test]
    fn rust_host_panic_reports_into_owner_aware_scheduler_teardown() {
        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let pid = sched
            .admit_root_rust_host(
                PanickingRustHost,
                crate::RootRustHostConfig::new(SpawnOpts::default(), "panic_probe"),
            )
            .expect("test process capacity");
        let owner = sched
            .capture_resource_owner(&pid)
            .expect("native host has an owner capability");
        let (down_tx, down_rx) = mpsc::channel();
        let resource =
            Resource::new_owned(PortOwnerProbe(down_tx), &owner).expect("track native host owner");
        publish_native_test_message(&mut sched, &pid, 1);

        // Detach admission and callback dispatch can occupy separate owner turns.
        for _ in 0..64 {
            if !sched.is_alive(&pid) {
                break;
            }
            let _ = sched.run_one();
        }

        assert!(!sched.is_alive(&pid));
        assert_eq!(
            down_rx
                .recv_timeout(std::time::Duration::from_secs(1))
                .expect("native host owner-down fires"),
            pid
        );
        assert!(
            down_rx
                .recv_timeout(std::time::Duration::from_millis(25))
                .is_err(),
            "native host owner-down fires exactly once"
        );
        assert_eq!(
            resource.track_owner(&owner),
            Err(ResourceOwnerError::OwnerExited)
        );
    }

    // -----------------------------------------------------------------------
    // Test: Scheduler::new() creates empty state
    // -----------------------------------------------------------------------

    #[test]
    fn new_scheduler_has_no_runnable_tasks_but_reserves_an_internal_pid() {
        // Scheduler-side ETS helpers have an unregistered owner pid. It is not
        // the BEAM application controller and has no runnable task.
        let sched = make_scheduler_with_atom_table(AtomTable::default());
        assert_eq!(
            sched.process_count(),
            0,
            "fresh scheduler must have no runnable tasks"
        );
        assert_eq!(
            sched.test_resident_count(),
            1,
            "the scheduler retains its internal ETS-owner resident"
        );
    }

    #[test]
    fn external_wait_observes_the_nearest_vm_timer_deadline() {
        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        assert_eq!(sched.time_until_next_timer(), None);

        let clock = sched.enable_virtual_clock();
        clock.freeze();
        assert_eq!(sched.time_until_next_timer(), None);
        let now = u64::try_from(sched.env.vm_registries.virtual_clock.mono_ns().max(0) / 1_000_000)
            .unwrap();
        let pid = sched.test_admit_resident(SpawnOpts::default());
        sched.test_arm_receive_timer(&pid, now + 125, 0);

        assert_eq!(
            sched.time_until_next_timer(),
            Some(Duration::from_millis(125))
        );

        clock.advance(Duration::from_millis(200));
        assert_eq!(
            sched.time_until_next_timer(),
            Some(Duration::ZERO),
            "an overdue timer must prevent an external runtime wait"
        );
    }

    // -----------------------------------------------------------------------
    // Test: Scheduler::spawn enqueues a runnable task; pid returned
    // -----------------------------------------------------------------------

    #[test]
    fn direct_spawn_joins_activation_before_enqueuing_a_runnable_task() {
        let atom_table = AtomTable::default();
        let (module, func_idx) = trivial_module(&atom_table, "trivial", 42);

        let mut sched = make_scheduler_with_atom_table(atom_table);
        let module_name = sched
            .atom_table()
            .intern("trivial")
            .expect("test module atom");
        let pid = sched.spawn(
            module,
            EntryPoint {
                function: func_idx,
                args: vec![],
            },
            SpawnOpts::default(),
        );

        assert_eq!(sched.process_count(), 1, "one task must be enqueued");
        assert!(sched.test_contains_resident(&pid), "pid must be resident");
        let dispatch = sched
            .acquire_current_dispatch_module(&module_name)
            .expect("direct spawn publishes one dispatch owner");
        let callable = sched
            .code_server()
            .acquire_current_for_dispatch(module_name.atom())
            .expect("direct spawn publishes one callable owner");
        assert!(Arc::ptr_eq(&dispatch, &callable));
    }

    #[test]
    fn bare_erts_helper_survives_matching_preloaded_boot_cohort() {
        let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new())
            .expect("the minimal core inventory admits its real helper");
        let name = scheduler.atom_table().intern("erts_internal").unwrap();
        let original = scheduler.acquire_current_dispatch_module(&name).unwrap();
        assert!(scheduler.code_server().is_preloaded(name.atom()));
        assert!(scheduler.code_server().is_sticky(name.atom()));
        let bytes = dreamvm_test_fixtures::fixture_bytes("otp/erts_internal");
        let repr = dreamvm_loader::parse_beam(bytes).unwrap();
        scheduler
            .activate_preloaded_module_batch(vec![repr.clone()])
            .unwrap();
        let retained = scheduler.acquire_current_dispatch_module(&name).unwrap();
        assert!(
            Arc::ptr_eq(&original, &retained),
            "trusted boot retains the already current executable"
        );
        let module =
            dreamvm_ir::lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref()).unwrap();
        assert!(
            scheduler
                .activate_portable_module(Arc::new(module))
                .is_err(),
            "ordinary user loading retains preloaded replacement rules"
        );
        let retained = scheduler.acquire_current_dispatch_module(&name).unwrap();
        assert!(Arc::ptr_eq(&original, &retained));
        assert!(
            scheduler
                .activate_preloaded_module_batch(vec![repr.clone(), repr])
                .is_err(),
            "matching helper retention cannot hide a duplicate boot member"
        );
    }

    #[test]
    fn selected_direct_entry_imports_owned_arguments_before_publication() {
        let atom_table = AtomTable::default();
        let (module, function) = make_module(
            &atom_table,
            "selected_direct_argument",
            "run",
            1,
            1,
            vec![Instruction::Label { n: 1 }, Instruction::Return],
        );
        let mut scheduler = make_scheduler_with_atom_table(atom_table);
        let argument = erly_etf::Term::Tuple(vec![
            erly_etf::Term::Atom(erly_symbols::Atom::known("owned")),
            erly_etf::Term::Integer(41),
        ]);
        let entry = scheduler
            .prepare_selected_direct_entry(function, std::slice::from_ref(&argument))
            .expect("portable argument preparation succeeds");
        let pid = scheduler
            .try_spawn(module, entry, SpawnOpts::default())
            .expect("the private child imports and publishes");

        let result = scheduler
            .run_entry(&pid)
            .expect("the entry returns its first argument");
        let result = dreamvm_etf::owned_to_etf(result)
            .expect("the selected return owner converts to portable ETF");
        let erly_etf::Term::Tuple(ref fields) = result else {
            panic!("the original tuple argument must be returned");
        };
        assert_eq!(fields.len(), 2);
        assert_eq!(
            fields[0],
            erly_etf::Term::Atom(erly_symbols::Atom::known("owned"))
        );
        assert!(matches!(
            fields[1],
            erly_etf::Term::Integer(41) | erly_etf::Term::SmallInteger(41)
        ));
    }

    #[test]
    fn portable_batch_returns_the_exact_postpublication_registry_snapshot() {
        let atom_table = AtomTable::default();
        let (first, _) = trivial_module(&atom_table, "portable_batch_first", 1);
        let (second, _) = trivial_module(&atom_table, "portable_batch_second", 2);
        let first = Arc::new(first);
        let second = Arc::new(second);
        let mut scheduler = make_scheduler_with_atom_table(atom_table);
        let first_name = scheduler
            .atom_table()
            .intern("portable_batch_first")
            .expect("test atom capacity");
        let second_name = scheduler
            .atom_table()
            .intern("portable_batch_second")
            .expect("test atom capacity");

        let snapshot = scheduler
            .activate_portable_module_batch(vec![Arc::clone(&first), Arc::clone(&second)])
            .expect("the portable batch activates and publishes atomically");

        for (name, source) in [(first_name, first), (second_name, second)] {
            let from_batch = snapshot
                .get(&name)
                .expect("the committed snapshot contains every batch member");
            let from_registry = scheduler
                .acquire_current_dispatch_module(&name)
                .expect("the exact batch member is current");
            assert!(Arc::ptr_eq(from_batch, &from_registry));
            assert!(std::ptr::eq(from_batch.module(), source.as_ref()));
        }
    }

    #[test]
    fn preloaded_batch_installs_every_exact_callable_and_dispatch_owner() {
        let modules = ["compare", "factorial"]
            .into_iter()
            .map(|fixture| {
                dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(fixture))
                    .unwrap_or_else(|error| panic!("parse {fixture} fixture: {error}"))
            })
            .collect::<Vec<_>>();
        let names = modules
            .iter()
            .map(|module| module.name.clone())
            .collect::<Vec<_>>();
        let mut scheduler = make_scheduler_with_atom_table(AtomTable::default());

        let snapshot = scheduler
            .activate_preloaded_module_batch(modules)
            .expect("the complete preloaded cohort lowers and publishes");

        for name in names {
            let index = scheduler
                .atom_table()
                .existing(name.as_str())
                .expect("preloaded activation admits the canonical module atom");
            let server = scheduler.code_server();
            assert!(server.is_preloaded(&name));
            assert!(server.is_sticky(&name));
            assert!(server.is_curr_loaded(&name));
            assert!(matches!(
                server.source_path(&name),
                Some(dreamvm_code_server::LoadedFilename::Atom(filename))
                    if filename == "preloaded"
            ));
            let callable = server
                .acquire_current_for_dispatch(&name)
                .expect("every preloaded module is callable current");
            drop(server);

            let dispatch = scheduler
                .acquire_current_dispatch_module(&index)
                .expect("every preloaded module is dispatch current");
            let returned = snapshot
                .get(&index)
                .expect("the returned batch snapshot contains every preloaded module");
            assert!(Arc::ptr_eq(&callable, &dispatch));
            assert!(Arc::ptr_eq(&dispatch, returned));
        }
    }

    #[test]
    fn portable_batch_joins_callable_and_dispatch_owner_identity() {
        let atom_table = AtomTable::default();
        let (first, _) = trivial_module(&atom_table, "portable_joined_owner", 1);
        let (second, _) = trivial_module(&atom_table, "portable_joined_owner", 2);
        let mut scheduler = make_scheduler_with_atom_table(atom_table);
        let name = scheduler
            .atom_table()
            .intern("portable_joined_owner")
            .expect("test atom capacity");

        let first = scheduler
            .activate_portable_module(Arc::new(first))
            .expect("the first generation joins both publication owners");
        let first_lease = scheduler
            .env
            .code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .admit_current_module(name.atom())
            .expect("the first generation is callable current");
        assert!(std::ptr::eq(first_lease.module(), first.as_ref()));

        let second = scheduler
            .activate_portable_module(Arc::new(second))
            .expect("the replacement joins both publication owners");
        let second_lease = scheduler
            .env
            .code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .admit_current_module(name.atom())
            .expect("the replacement is callable current");
        let dispatch = scheduler
            .acquire_current_dispatch_module(&name)
            .expect("the replacement is dispatch current");
        assert!(std::ptr::eq(second_lease.module(), second.as_ref()));
        assert!(Arc::ptr_eq(&dispatch, &second));
        assert!(std::ptr::eq(first_lease.module(), first.as_ref()));
        assert!(!std::ptr::eq(first_lease.module(), second_lease.module()));

        assert!(matches!(
            scheduler
                .env
                .code_server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .admit_local_fun_identity(name.atom(), Some(&[0x5a; 16])),
            dreamvm_code_server::CallableGenerationAdmission::Unloaded
        ));
    }

    #[test]
    fn portable_batch_precommit_failure_preserves_both_current_owners() {
        let atom_table = AtomTable::default();
        let (first, _) = trivial_module(&atom_table, "portable_join_failure", 1);
        let (rejected, _) = trivial_module(&atom_table, "portable_join_failure", 2);
        let (retry, _) = trivial_module(&atom_table, "portable_join_failure", 3);
        let mut scheduler = make_scheduler_with_atom_table(atom_table);
        let name = scheduler
            .atom_table()
            .intern("portable_join_failure")
            .expect("test atom capacity");
        let first = scheduler
            .activate_portable_module(Arc::new(first))
            .expect("the first generation joins both publication owners");
        let held_reader = scheduler.acquire_current_dispatch_snapshot();
        assert!(Arc::ptr_eq(
            held_reader
                .get(&name)
                .expect("held reader has current code"),
            &first
        ));

        crate::module_registry::reject_next_module_registration_preparation();
        assert!(matches!(
            scheduler.activate_portable_module(Arc::new(rejected)),
            Err(PortableModuleBatchActivationError::Storage)
        ));
        let dispatch = scheduler
            .acquire_current_dispatch_module(&name)
            .expect("registry current survives precommit rejection");
        let callable = scheduler
            .env
            .code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .acquire_current_for_dispatch(name.atom())
            .expect("callable current survives precommit rejection");
        assert!(Arc::ptr_eq(&dispatch, &first));
        assert!(Arc::ptr_eq(&callable, &first));

        let retry = scheduler
            .activate_portable_module(Arc::new(retry))
            .expect("the rejected staged candidate leaves no mutation lane occupied");
        let callable = scheduler
            .env
            .code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .acquire_current_for_dispatch(name.atom())
            .expect("the retry is callable current");
        assert!(Arc::ptr_eq(&callable, &retry));
        assert!(Arc::ptr_eq(
            held_reader
                .get(&name)
                .expect("old reader retains its published generation"),
            &first
        ));
        let current_reader = scheduler.acquire_current_dispatch_snapshot();
        assert!(Arc::ptr_eq(
            current_reader
                .get(&name)
                .expect("current reader sees the replacement generation"),
            &retry
        ));
    }

    #[test]
    fn portable_batch_rejects_duplicate_input_before_registry_publication() {
        let atom_table = AtomTable::default();
        let (module, _) = trivial_module(&atom_table, "portable_batch_duplicate", 1);
        let module = Arc::new(module);
        let mut scheduler = make_scheduler_with_atom_table(atom_table);
        let name = scheduler
            .atom_table()
            .intern("portable_batch_duplicate")
            .expect("test atom capacity");

        let error = scheduler
            .activate_portable_module_batch(vec![Arc::clone(&module), module])
            .err()
            .expect("duplicate portable input must be rejected");

        assert!(matches!(
            error,
            PortableModuleBatchActivationError::DuplicateModule { .. }
        ));
        assert!(scheduler.acquire_current_dispatch_module(&name).is_none());
    }

    #[test]
    fn process_exit_scrubs_static_placement_before_key_reuse() {
        let atom_table = AtomTable::default();
        let (module, function) = trivial_module(&atom_table, "placed_exit", 42);
        let set = SchedulerSet::build(make_scheduler_with_atom_table(atom_table), 2);
        let mut schedulers = set.into_schedulers();
        let mut scheduler = schedulers.remove(0);
        let home = scheduler.scheduler_id().get() as usize - 1;
        let module = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate placement fixture module");

        let placed = loop {
            let pid = scheduler.spawn_activated_module(
                Arc::clone(&module),
                EntryPoint {
                    function: function.clone(),
                    args: vec![],
                },
                SpawnOpts::default(),
            );
            if scheduler.migration_override().get(&pid) == Some(home) {
                break pid;
            }
            scheduler.terminate_process(&pid, ExitReason::Normal);
        };

        scheduler.terminate_process(&placed, ExitReason::Normal);
        for _ in 0..16 {
            if !scheduler.kernel.contains_resident(&placed) {
                break;
            }
            let _ = scheduler.run_one();
        }
        assert!(
            !scheduler.kernel.contains_resident(&placed),
            "the exact selected exit completes before placement reuse"
        );
        assert_eq!(
            scheduler.migration_override().get(&placed),
            None,
            "the common exit boundary retires the non-default static home"
        );

        scheduler
            .migration_override()
            .prepare_fresh_set(&placed, home ^ 1)
            .expect("reusing the exact placement key must find no dead resident")
            .publish();
        assert_eq!(scheduler.migration_override().get(&placed), Some(home ^ 1));
        assert!(scheduler.migration_override().remove(&placed));
        assert_eq!(scheduler.migration_override().get(&placed), None);
    }

    /// Every direct-admission authority is still private at its injected stop.
    /// The process reservation may consume a monotonic pid number, but it must
    /// restore exactly the `+P` count and leave that pid undiscoverable.
    #[cfg(feature = "fault-inject")]
    #[test]
    fn direct_admission_failpoints_leave_no_publication_residue() {
        use crate::run_loop::{
            DirectAdmissionFailpoint, arm_direct_admission_failpoint, take_abandoned_direct_pid,
        };

        for stage in [
            DirectAdmissionFailpoint::BeforeProcessReservation,
            DirectAdmissionFailpoint::AfterProcessReservation,
            DirectAdmissionFailpoint::AfterPlacementReservation,
            DirectAdmissionFailpoint::BeforePublication,
        ] {
            let atom_table = AtomTable::default();
            let (module, function) = trivial_module(&atom_table, "reserved_direct", 42);
            let module = Arc::new(module);
            let set = SchedulerSet::build(make_scheduler_with_atom_table(atom_table), 2);
            let mut schedulers = set.into_schedulers();
            let mut scheduler = schedulers.remove(0);
            let baseline_live = scheduler.test_resident_pids();
            let baseline_admission = scheduler.test_resident_count() as u32;
            let baseline_tasks = scheduler.process_count();
            let opts = SpawnOpts {
                pending_work_limits: dreamvm_process::PendingWorkLimits::new()
                    .try_with_pending_messages(1)
                    .expect("one is a finite pending-message limit"),
                ..SpawnOpts::default()
            };
            scheduler.set_max_processes(baseline_admission + 1);

            arm_direct_admission_failpoint(stage);
            let error = scheduler
                .try_spawn_module_arc(
                    Arc::clone(&module),
                    EntryPoint {
                        function: function.clone(),
                        args: vec![],
                    },
                    opts.clone(),
                )
                .expect_err("the selected direct-admission stage must stop");
            assert_eq!(error, DirectSpawnError::SystemLimit);
            assert_eq!(
                scheduler.test_resident_count() as u32,
                baseline_admission,
                "{stage:?} must return exactly its +P reservation"
            );
            assert_eq!(
                scheduler.test_resident_pids(),
                baseline_live,
                "{stage:?} must publish no live pid"
            );
            assert_eq!(scheduler.process_count(), baseline_tasks);
            assert!(!scheduler.has_runnable_work());
            if let Some(abandoned) = take_abandoned_direct_pid() {
                assert!(!scheduler.test_contains_resident(&abandoned));
                assert!(!scheduler.is_alive(&abandoned));
                assert!(scheduler.test_resolve_resident_route(&abandoned).is_err());
                assert_eq!(scheduler.migration_override().get(&abandoned), None);
                if matches!(
                    stage,
                    DirectAdmissionFailpoint::AfterPlacementReservation
                        | DirectAdmissionFailpoint::BeforePublication
                ) {
                    let home = scheduler.scheduler_id().get() as usize - 1;
                    assert_ne!(
                        crate::scheduler_set::home_index(
                            &abandoned,
                            scheduler.vm_identity_domain(),
                            2,
                        ),
                        Some(home),
                        "the placement-stage probe must retain a real override shard"
                    );
                }
            } else {
                assert_eq!(stage, DirectAdmissionFailpoint::BeforeProcessReservation);
            }

            // A successful admission under the one remaining slot proves the
            // failed private candidate returned capacity. Its pid number may
            // advance past an abandoned number and is deliberately not reused.
            let admitted = scheduler
                .try_spawn_module_arc(
                    module,
                    EntryPoint {
                        function,
                        args: vec![],
                    },
                    opts,
                )
                .expect("the returned +P slot must be immediately reusable");
            assert_eq!(
                scheduler.test_resident_count() as u32,
                baseline_admission + 1
            );
            let home = scheduler.scheduler_id().get() as usize - 1;
            assert!(scheduler.test_contains_resident(&admitted));
            assert!(scheduler.is_alive(&admitted));
            assert!(matches!(
                scheduler
                    .test_resolve_resident_route(&admitted)
                    .expect("admitted process has a route")
                    .state(),
                dreamvm_process::ResolvedPidRouteState::Active { home: route_home }
                    if route_home == home
            ));
            assert!(scheduler.has_runnable_work());
            assert!(
                scheduler
                    .test_with_resident(&admitted, |process| {
                        !process.pending_work_limits().is_empty()
                    })
                    .unwrap_or(false)
            );
            let base_home =
                crate::scheduler_set::home_index(&admitted, scheduler.vm_identity_domain(), 2);
            assert_eq!(
                scheduler.migration_override().get(&admitted),
                (base_home != Some(home)).then_some(home)
            );
        }
    }

    /// Boot-specific process fields are installed before the final fault
    /// boundary, so abandoning that private candidate must return every
    /// admission authority without publishing its prepared state.
    #[cfg(feature = "fault-inject")]
    #[test]
    fn boot_driver_preparation_rolls_back_before_publication() {
        use crate::run_loop::{
            DirectAdmissionFailpoint, arm_direct_admission_failpoint, take_abandoned_direct_pid,
        };

        let atom_table = AtomTable::default();
        let (module, function) = trivial_module(&atom_table, "reserved_boot_driver", 42);
        let mut scheduler = make_scheduler_with_atom_table(atom_table);
        let module = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("the boot fixture activates in the scheduler VM");
        let baseline_live = scheduler.test_resident_pids();
        let baseline_admission = scheduler.test_resident_count() as u32;
        let baseline_tasks = scheduler.process_count();
        scheduler.set_max_processes(baseline_admission + 1);

        arm_direct_admission_failpoint(DirectAdmissionFailpoint::BeforePublication);
        let error = scheduler
            .try_spawn_activated_boot_driver(
                module.clone(),
                EntryPoint {
                    function: function.clone(),
                    args: vec![],
                },
            )
            .expect_err("the private boot candidate is refused before publication");
        assert_eq!(error, DirectSpawnError::SystemLimit);
        let abandoned = take_abandoned_direct_pid().expect("reserved pid was captured");

        assert_eq!(scheduler.test_resident_pids(), baseline_live);
        assert_eq!(scheduler.test_resident_count() as u32, baseline_admission);
        assert_eq!(scheduler.process_count(), baseline_tasks);
        assert!(!scheduler.has_runnable_work());
        assert!(!scheduler.test_contains_resident(&abandoned));
        assert!(!scheduler.is_alive(&abandoned));
        assert!(scheduler.test_resolve_resident_route(&abandoned).is_err());
        assert_eq!(scheduler.migration_override().get(&abandoned), None);

        let admitted = scheduler
            .try_spawn_activated_module(
                module,
                EntryPoint {
                    function,
                    args: vec![],
                },
                SpawnOpts::default(),
            )
            .expect("prepared boot rollback returns its exact +P slot");
        assert!(scheduler.test_contains_resident(&admitted));
        assert_eq!(
            scheduler.test_resident_count() as u32,
            baseline_admission + 1
        );
    }

    /// Exercises the exact unsafe `Send` lifecycle: the interpreter record and
    /// its process-owned arena move to another OS thread together, are used
    /// there, and the drained scheduler moves back only after that thread ends.
    #[test]
    fn scheduler_ownership_graph_survives_exclusive_thread_move() {
        let atom_table = AtomTable::default();
        let (module, func_idx) = trivial_module(&atom_table, "thread_move", 42);
        let mut scheduler = make_scheduler_with_atom_table(atom_table);
        let pid = spawn_portable_test_module(
            &mut scheduler,
            module,
            EntryPoint {
                function: func_idx,
                args: vec![],
            },
            SpawnOpts::default(),
        );

        let scheduler = std::thread::spawn(move || {
            assert!(matches!(scheduler.run_one(), RunResult::Yielded(ref ran) if ran == &pid));
            let mut exited = false;
            for _ in 0..64 {
                match scheduler.run_one() {
                    RunResult::Yielded(ref ran) if ran == &pid => {
                        scheduler
                            .kernel
                            .with_beam_task(&pid, |task| {
                                assert_eq!(task.interp.ip, 2, "the original Return remains seated");
                                assert!(
                                    task.interp.fcalls > 0,
                                    "owner progress retains reduction headroom"
                                );
                            })
                            .expect("the moved scheduler retains its exact interpreter");
                    }
                    RunResult::Exited(ref ran, SchedulerExitReason::Normal, ref value)
                        if ran == &pid && value.as_portable_small() == Some(42) =>
                    {
                        exited = true;
                        break;
                    }
                    result => panic!("unexpected moved-owner completion: {result:?}"),
                }
            }
            assert!(
                exited,
                "the original Return completes within bounded owner turns"
            );
            scheduler
                .kernel
                .test_shutdown_residents_contained()
                .expect("the claimed scheduler thread drains its resident graph");
            assert_eq!(scheduler.test_resident_count(), 0);
            scheduler
        })
        .join()
        .expect("scheduler thread must not panic");

        assert_eq!(scheduler.process_count(), 0);
    }

    // -----------------------------------------------------------------------
    // Test: Scheduler::run() drains all processes and returns Drained
    // -----------------------------------------------------------------------

    #[test]
    fn run_drains_cleanly_exiting_process() {
        let atom_table = AtomTable::default();
        let (module, func_idx) = trivial_module(&atom_table, "trivial", 1);

        let mut sched = make_scheduler_with_atom_table(atom_table);
        let pid = spawn_portable_test_module(
            &mut sched,
            module,
            EntryPoint {
                function: func_idx,
                args: vec![],
            },
            SpawnOpts::default(),
        );

        // run() drains every Store lane; always returns Drained.
        let result = sched.run();
        assert!(
            matches!(result, RunResult::Drained),
            "run() must return Drained after all processes exit; got: {:?}",
            result
        );
        assert_eq!(
            sched.process_count(),
            0,
            "Store run lanes must be empty after process exits"
        );
        assert!(
            !sched.test_contains_resident(&pid),
            "process must be removed on exit"
        );
    }

    // -----------------------------------------------------------------------
    // Test: Multiple processes interleave (FIFO within same priority)
    // -----------------------------------------------------------------------

    // -----------------------------------------------------------------------
    // Test: a real timer fires through the scheduler with concurrent activity
    // -----------------------------------------------------------------------

    /// Registers a `start_timer`-equivalent in the wheel targeting a parked
    /// process, then drives the scheduler with a concurrent worker. The
    /// production `expire_timers` must deliver `{timeout, Ref, Msg}` into the
    /// target's mailbox and wake it before the queued worker finishes.
    ///
    /// Uses a delay of 0 ms so the timer is due immediately on the next slot;
    /// the worker process provides the "concurrent activity" that keeps the
    /// scheduler running (the idle-wakeup case is the documented follow-up).
    #[test]
    fn timer_fires_and_delivers_timeout_tuple_with_concurrent_activity() {
        use dreamvm_process::{ProcessStatus, SpawnOpts};

        let atom_table = AtomTable::default();
        let (worker_module, worker_fn) = trivial_module(&atom_table, "worker", 1);
        let mut sched = make_scheduler_with_atom_table(atom_table);

        // A real BEAM execution owner exercises the scheduler wake policy.
        let target_pid = spawn_waiting_dist_beam(&mut sched);

        // Register a due-now timer targeting the parked process. Delay 0 means
        // `now_ms()` (any value) is already >= the deadline.
        let now = dreamvm_timer::now_ms();
        let timer_ref = start_selected_test_timer(
            &mut sched,
            target_pid.clone(),
            now,
            OwnedTerm::portable_small(99).unwrap(),
            dreamvm_timer::DeliveryKind::Wrapped,
        );

        // Concurrent activity: a worker queued while expiry advances, then
        // driven to completion beside the awakened target.
        let worker_pid = spawn_portable_test_module(
            &mut sched,
            worker_module,
            EntryPoint {
                function: worker_fn,
                args: vec![],
            },
            SpawnOpts::default(),
        );
        // Observe the production expiry and wake boundary before a scheduler
        // slice can run the target and park its taskless body again.
        for _ in 0..64 {
            sched.test_expire_timers(dreamvm_timer::now_ms());
            if !sched.kernel.has_pending_selected_timer_delivery() {
                break;
            }
        }
        assert!(!sched.kernel.has_pending_selected_timer_delivery());
        sched.test_drain_resident_signal_wakeups();
        assert!(
            sched
                .test_with_resident(&target_pid, |process| {
                    process.status == ProcessStatus::Runnable
                })
                .expect("target remains resident"),
            "timeout delivery wakes the parked target"
        );
        for _ in 0..16 {
            if !sched.test_contains_resident(&worker_pid) {
                break;
            }
            let _ = sched.run_one();
        }
        assert!(
            !sched.test_contains_resident(&worker_pid),
            "the concurrent worker completes"
        );

        // The target's mailbox must now hold {timeout, Ref, 99}.
        let mut received = None;
        for _ in 0..64 {
            match sched.test_take_mailbox_message(&target_pid) {
                Ok(message) => {
                    received = message;
                    break;
                }
                Err(crate::process_kernel::SelectedFileDeviceMailboxTakeFailure::Source(
                    dreamvm_process::ResidentNativeMailboxTakeFailure::Pending,
                )) => {}
                Err(failure) => panic!("timer mailbox detach failed: {failure:?}"),
            }
        }
        let message = received.expect("the parked target receives the complete timer message");
        assert_eq!(
            dreamvm_etf::owned_to_etf(message).unwrap(),
            erly_etf::Term::Tuple(vec![
                erly_etf::Term::Atom(erly_symbols::Atom::known("timeout")),
                erly_etf::Term::Reference(timer_ref.to_erly()),
                erly_etf::Term::SmallInteger(99),
            ])
        );
        assert!(
            sched
                .test_take_mailbox_message(&target_pid)
                .unwrap()
                .is_none()
        );
        sched.terminate_process(&target_pid, dreamvm_process::ExitReason::Kill);
    }

    #[test]
    fn multiple_processes_run_in_fifo_order() {
        let atom_table = AtomTable::default();
        let (module_a, func_a) = trivial_module(&atom_table, "proc_a", 10);
        let (module_b, func_b) = trivial_module(&atom_table, "proc_b", 20);

        let mut sched = make_scheduler_with_atom_table(atom_table);

        let pid_a = spawn_portable_test_module(
            &mut sched,
            module_a,
            EntryPoint {
                function: func_a,
                args: vec![],
            },
            SpawnOpts::default(),
        );
        let pid_b = spawn_portable_test_module(
            &mut sched,
            module_b,
            EntryPoint {
                function: func_b,
                args: vec![],
            },
            SpawnOpts::default(),
        );

        // Drive both to completion via run_one(), collecting exit order.
        let mut exited: Vec<DreamPid> = vec![];
        loop {
            match sched.run_one() {
                RunResult::Drained => break,
                RunResult::ProcessCapacityWait(wait) => {
                    panic!("unexpected process-capacity wait: {wait:?}")
                }

                RunResult::ResidentActionWait(_)
                | RunResult::ProfileDeliveryWait
                | RunResult::TraceLifecycleWait => {}
                RunResult::Exited(pid, _, _) => exited.push(pid),
                RunResult::Yielded(_) => {}
                RunResult::Exception(_, err) => panic!("unexpected exception: {:?}", err),
                RunResult::Waiting(_) => {}
                RunResult::NodeTerminated(r) => panic!("unexpected node termination: {:?}", r),
                RunResult::HaltRequested(c) => panic!("unexpected halt requested: {c}"),
            }
        }

        assert_eq!(exited.len(), 2, "both processes must exit");
        assert_eq!(
            exited[0], pid_a,
            "pid_a must exit first (FIFO within Normal)"
        );
        assert_eq!(exited[1], pid_b, "pid_b must exit second");
    }

    // -----------------------------------------------------------------------
    // High priority strictly precedes normal
    //
    // OTP selects Max, then High, then the shared Normal/Low queue by priority
    // bit (`pick_next_process` in `erl_process.c`). The eight-pass schedule
    // count in `check_requeue_process` applies within the Normal/Low queue, not
    // between High and Normal.
    // -----------------------------------------------------------------------

    #[test]
    fn high_priority_strictly_preempts_normal() {
        let atom_table = AtomTable::default();
        let (module_normal, func_normal) = trivial_module(&atom_table, "normal_proc", 1);
        let (module_high, func_high) = trivial_module(&atom_table, "high_proc", 2);

        let mut sched = make_scheduler_with_atom_table(atom_table);

        // Spawn normal first, then high -- high must still run first.
        let pid_normal = spawn_portable_test_module(
            &mut sched,
            module_normal,
            EntryPoint {
                function: func_normal,
                args: vec![],
            },
            SpawnOpts::default(),
        );
        let pid_high = spawn_portable_test_module(
            &mut sched,
            module_high,
            EntryPoint {
                function: func_high,
                args: vec![],
            },
            high_priority_opts(),
        );

        let mut exited = Vec::new();
        for _ in 0..100 {
            match sched.run_one() {
                RunResult::Exited(pid, SchedulerExitReason::Normal, _) => {
                    exited.push(pid);
                    if exited.len() == 2 {
                        break;
                    }
                }
                RunResult::Yielded(pid) | RunResult::Waiting(pid) => {
                    if exited.is_empty() {
                        assert_eq!(pid, pid_high, "high must own every slot before its exit");
                    }
                }
                other => panic!("unexpected scheduler result: {other:?}"),
            }
        }
        assert_eq!(exited.len(), 2, "both normal terminals must complete");
        let first_pid = &exited[0];
        let second_pid = &exited[1];

        assert_eq!(first_pid, &pid_high, "high-priority process must run first");
        assert_eq!(
            second_pid, &pid_normal,
            "normal-priority process must run second"
        );
    }

    // -----------------------------------------------------------------------
    // Test: Reduction budget is reset to SLOT_BUDGET at the start of each slot
    // -----------------------------------------------------------------------
    //
    // The dispatch_loop now suspends at the reduction boundary (A.3): when
    // `fcalls` reaches zero it returns `Yielded` and the scheduler re-enqueues
    // the process. The budget reset ensures each slot starts fresh, so a
    // process that yielded last slot does not start the next slot with a
    // non-positive counter and immediately re-yield.
    //
    // This test verifies:
    // 1. A trivial process (< SLOT_BUDGET instructions) completes through its
    //    owner publication turns without reaching the reduction boundary.
    // 2. The scheduler correctly marks the process as exited.

    #[test]
    fn slot_budget_reset_on_each_run() {
        let atom_table = AtomTable::default();
        // A trivial process: Label + Move + Return = 3 instructions.
        let (module, func_idx) = trivial_module(&atom_table, "budget_test", 0);

        let mut sched = make_scheduler_with_atom_table(atom_table);
        let pid = spawn_portable_test_module(
            &mut sched,
            module,
            EntryPoint {
                function: func_idx,
                args: vec![],
            },
            SpawnOpts::default(),
        );

        // Return first retains its exact source holder for the next inventory.
        // This owner handoff does not exhaust or reset the original slot budget.
        assert!(matches!(sched.run_one(), RunResult::Yielded(ref ran) if ran == &pid));
        sched
            .kernel
            .with_beam_task(&pid, |task| {
                assert_eq!(task.interp.ip, 2, "the original Return is retained");
                assert!(task.interp.fcalls > 0, "the slot budget is not exhausted");
            })
            .expect("the exact returned process remains seated");
        let mut exited = false;
        for _ in 0..64 {
            match sched.run_one() {
                RunResult::Yielded(ref ran) if ran == &pid => {
                    sched
                        .kernel
                        .with_beam_task(&pid, |task| {
                            assert_eq!(
                                task.interp.ip, 2,
                                "owner progress does not replay instructions"
                            );
                            assert!(
                                task.interp.fcalls > 0,
                                "the renewed slot retains reduction headroom"
                            );
                        })
                        .expect("the exact returned process remains seated");
                }
                RunResult::Exited(ref ran, SchedulerExitReason::Normal, ref value)
                    if ran == &pid && value.as_portable_small() == Some(0) =>
                {
                    exited = true;
                    break;
                }
                result => panic!("unexpected budget-proof completion: {result:?}"),
            }
        }
        assert!(
            exited,
            "the original Return completes within bounded owner turns"
        );
        assert_eq!(
            sched.process_count(),
            0,
            "Store lanes must be empty after exit"
        );
    }

    // -----------------------------------------------------------------------
    // Test (multi-sched R4): boundary-op overshoot is carried into the
    // per-process reduction tally, not clamped at the budget.
    // -----------------------------------------------------------------------
    //
    // The final BIF of a slot can charge more reductions than remain in
    // `fcalls`, driving it negative (`saturating_sub`). OTP counts that
    // overshoot: at schedule-out `actual_reds = context_reds - reds` where
    // `reds` (the leftover budget) may be negative, so `actual_reds >
    // context_reds` (`erl_process.c:10437`). DREAM previously clamped with
    // `SLOT_BUDGET - max(0, fcalls)`, silently dropping the overshoot. R4
    // removes the clamp.
    //
    // `heavy_bif_loop_module` is aligned so the last `os:env/0` of the slot is
    // entered with four reductions left after its call and charges nine more,
    // driving `fcalls` to -5 (see that fixture's arithmetic). The reduction tally after the
    // yield slot must therefore be STRICTLY GREATER than SLOT_BUDGET. Before
    // the fix it was exactly SLOT_BUDGET. A passing assertion on
    // `> SLOT_BUDGET` would have failed under the old clamp.
    #[test]
    fn boundary_op_overshoot_is_counted_in_reductions_r4() {
        let atom_table = AtomTable::default();
        let (module, loop_fn) = heavy_bif_loop_module(&atom_table, "overshooter");

        let mut sched = make_scheduler_with_atom_table(atom_table);
        let pid = spawn_portable_test_module(
            &mut sched,
            module,
            EntryPoint {
                function: loop_fn,
                args: vec![],
            },
            // Keep this reduction-boundary test independent of the allocation-
            // pressure boundary. `os:env/0` allocates the environment list each
            // iteration; the normal 233-word heap now (correctly) yields for GC
            // before consuming a 4000-reduction slot.
            SpawnOpts {
                min_heap_size: Some(8_000_000),
                ..SpawnOpts::default()
            },
        );

        // One slot: the loop burns the budget and yields at the reduction
        // boundary, overshooting on the final BIF charge.
        let result = sched.run_one();
        assert!(
            matches!(result, RunResult::Yielded(ref p) if p == &pid),
            "the timestamp loop must yield after exhausting its budget; got: {:?}",
            result
        );

        let reds = sched
            .test_with_resident(&pid, |process| process.reductions)
            .expect("yielded process is still live");
        let budget = LatencyPolicy::SLOT_BUDGET as u64;
        assert!(
            reds > budget,
            "overshoot must be carried into the reduction tally: reductions \
             ({reds}) must exceed SLOT_BUDGET ({budget}); the old clamp \
             reported exactly the budget"
        );
    }

    #[test]
    fn vm_reductions_track_workload_and_are_isolated_across_recreation() {
        let atom_table_a = AtomTable::default();
        let (light_module, light_fn) = trivial_module(&atom_table_a, "light_vm", 1);
        let mut light = make_scheduler_with_atom_table(atom_table_a);
        let light_metrics = light.vm_registries().runtime_metrics.clone();
        let sibling = light.new_sibling(SchedulerId(2));
        assert!(Arc::ptr_eq(
            &light_metrics,
            &sibling.vm_registries().runtime_metrics
        ));
        drop(sibling);

        let atom_table_b = AtomTable::default();
        let (heavy_module, heavy_fn) = infinite_loop_module(&atom_table_b, "heavy_vm");
        let mut heavy = make_scheduler_with_atom_table(atom_table_b);
        let heavy_metrics = heavy.vm_registries().runtime_metrics.clone();

        spawn_portable_test_module(
            &mut light,
            light_module,
            EntryPoint {
                function: light_fn,
                args: vec![],
            },
            SpawnOpts::default(),
        );
        light.run_one();
        let light_total = light_metrics.reductions_total();
        assert!(
            light_total > 0,
            "a completed interpreter slot must be counted"
        );
        assert_eq!(heavy_metrics.reductions_total(), 0, "VM B starts isolated");

        spawn_portable_test_module(
            &mut heavy,
            heavy_module,
            EntryPoint {
                function: heavy_fn,
                args: vec![],
            },
            SpawnOpts::default(),
        );
        heavy.run_one();
        let heavy_total = heavy_metrics.reductions_total();
        assert!(
            heavy_total >= LatencyPolicy::SLOT_BUDGET as u64,
            "a budget-exhausting workload must report real charged work"
        );
        assert!(
            heavy_total > light_total,
            "reduction totals must be workload-sensitive"
        );
        assert_eq!(light_metrics.reductions_total(), light_total);

        drop(light);
        let recreated = make_scheduler_with_atom_table(AtomTable::default());
        assert_eq!(
            recreated.vm_registries().runtime_metrics.reductions_total(),
            0,
            "a recreated VM gets a fresh reduction epoch"
        );
    }

    // -----------------------------------------------------------------------
    // Test (A.3): a tight infinite loop yields the slot instead of running
    // to completion -- it does NOT starve another runnable process.
    // -----------------------------------------------------------------------
    //
    // Before A.3, the dispatch loop's yield check was a no-op: a process with
    // a tight loop ran forever in its slot and `run_one` never returned, so a
    // second runnable process could never make progress. With reduction-budget
    // preemption, the looping process yields after SLOT_BUDGET reductions and
    // the scheduler runs the other process, which exits cleanly.

    #[test]
    fn tight_loop_yields_and_does_not_starve_other_process() {
        let atom_table = AtomTable::default();
        let (loop_mod, loop_fn) = infinite_loop_module(&atom_table, "spinner");
        let (done_mod, done_fn) = trivial_module(&atom_table, "worker", 42);

        let mut sched = make_scheduler_with_atom_table(atom_table);

        // Spawn the spinner FIRST so it is dequeued first. If it ran to
        // completion (no preemption) the worker would never run.
        let spinner = spawn_portable_test_module(
            &mut sched,
            loop_mod,
            EntryPoint {
                function: loop_fn,
                args: vec![],
            },
            SpawnOpts::default(),
        );
        let worker = spawn_portable_test_module(
            &mut sched,
            done_mod,
            EntryPoint {
                function: done_fn,
                args: vec![],
            },
            SpawnOpts::default(),
        );

        // Drive a bounded number of slots. The spinner yields each slot; the
        // worker must exit within a couple of slots. We cap iterations so a
        // regression (no preemption) fails fast rather than hanging forever.
        let mut spinner_yielded = false;
        let mut worker_exited = false;
        for _ in 0..16 {
            match sched.run_one() {
                RunResult::Yielded(pid) => {
                    if pid == spinner {
                        sched
                            .kernel
                            .with_beam_task(&pid, |task| {
                                assert!(task.interp.fcalls <= 0, "the spinner exhausts its budget");
                            })
                            .expect("the exact spinner remains seated");
                        spinner_yielded = true;
                    } else {
                        assert_eq!(pid, worker, "only the original worker may hand off Return");
                        sched
                            .kernel
                            .with_beam_task(&pid, |task| {
                                assert_eq!(task.interp.ip, 2, "the worker retains its Return");
                                assert!(task.interp.fcalls > 0);
                            })
                            .expect("the exact worker return remains seated");
                    }
                }
                RunResult::Exited(pid, SchedulerExitReason::Normal, _) => {
                    assert_eq!(pid, worker, "only the worker should exit");
                    worker_exited = true;
                    break;
                }
                other => panic!("unexpected run result: {:?}", other),
            }
        }

        assert!(
            spinner_yielded,
            "the tight-loop process must yield the slot (A.3 preemption)"
        );
        assert!(
            worker_exited,
            "the worker must make progress -- the spinner must not starve it"
        );
    }

    // -----------------------------------------------------------------------
    // Test (A.3): a single tight-loop process yields rather than hanging.
    // -----------------------------------------------------------------------
    //
    // Pins the mechanism directly: one slot of a tight loop returns Yielded
    // (not Drained, not Exited), and the resume IP is set so the next slot
    // continues the loop.

    #[test]
    fn tight_loop_single_process_yields_each_slot() {
        let atom_table = AtomTable::default();
        let (loop_mod, loop_fn) = infinite_loop_module(&atom_table, "spinner");

        let mut sched = make_scheduler_with_atom_table(atom_table);
        let spinner = spawn_portable_test_module(
            &mut sched,
            loop_mod,
            EntryPoint {
                function: loop_fn,
                args: vec![],
            },
            SpawnOpts::default(),
        );

        for _ in 0..4 {
            match sched.run_one() {
                RunResult::Yielded(pid) => assert_eq!(pid, spinner),
                other => panic!("tight loop must yield, got: {:?}", other),
            }
        }
    }

    // -----------------------------------------------------------------------
    // Test (A.3): `erlang:yield/0` forces a yield, then the process resumes
    // and exits.
    // -----------------------------------------------------------------------
    //
    // The default path zeroes `fcalls` at its dispatch site to emulate OTP's
    // `i_yield` instruction, so the next instruction trips the reduction
    // boundary and the process surrenders the slot. On the following slot the
    // budget is reset and the process runs `Move ok` / `Return` to completion.

    // -----------------------------------------------------------------------
    // Test: RunResult::Drained when no processes are present
    // -----------------------------------------------------------------------

    #[test]
    fn run_on_empty_scheduler_returns_drained() {
        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let result = sched.run_one();
        assert!(
            matches!(result, RunResult::Drained),
            "empty scheduler must return Drained"
        );
    }

    // -----------------------------------------------------------------------
    // Test: park/wake smoke test (Fix 11)
    //
    // Park a PID -> dequeue returns None (it's blocked).
    // Wake it -> dequeue returns the PID again.
    // -----------------------------------------------------------------------

    // -----------------------------------------------------------------------
    // Test (F-0005): spawn of an undefined function does not run at offset 0
    // -----------------------------------------------------------------------

    /// A direct entry whose function is absent is rejected before admission.
    /// BEAM-visible asynchronous `undef` remains owned by the SpawnIntent path;
    /// a host-side direct call must not manufacture and then kill a fake child.
    #[test]
    fn direct_spawn_undefined_function_publishes_no_pid_or_task() {
        let atom_table = AtomTable::default();
        let (module, _real_fn) = trivial_module(&atom_table, "has_run", 7);
        // Resolve an atom that is NOT a function in the module.
        let missing_fn = atom_table.intern("does_not_exist").unwrap();
        let module_name = atom_table.intern("has_run").expect("test module atom");

        let mut sched = make_scheduler_with_atom_table(atom_table);
        let live_before = sched.test_resident_pids();
        let error = sched
            .try_spawn(
                module,
                EntryPoint {
                    function: missing_fn.clone(),
                    args: vec![],
                },
                SpawnOpts::default(),
            )
            .expect_err("an undefined direct MFA must be rejected");
        assert_eq!(
            error,
            DirectSpawnError::UndefinedFunction {
                module: module_name,
                function: missing_fn,
                arity: 0,
            }
        );

        assert_eq!(
            sched.process_count(),
            0,
            "undefined-function spawn must not enqueue a runnable task"
        );
        assert_eq!(sched.test_resident_pids(), live_before);
        assert!(matches!(sched.run_one(), RunResult::Drained));
    }

    // -----------------------------------------------------------------------
    // Test (F-0010): exit(normal) is a clean exit, not an exception
    // -----------------------------------------------------------------------

    /// A module: `Label(1); Move normal X(0); CallExt erlang:exit/1`.
    /// `erlang:exit(normal)` raises an exit-class exception with reason
    /// `normal`, which the scheduler must surface as a clean `Exited`.
    fn exit_normal_module(atom_table: &AtomTable) -> (DreamModule, AtomIndex) {
        make_module_with_atoms(
            atom_table,
            "exiter",
            "run",
            0,
            1,
            ["erlang", "exit", "normal"],
            |[erlang, exit_fn, normal]| {
                vec![
                    Instruction::Label { n: 1 },
                    Instruction::Move {
                        src: Operand::Literal(Box::new(ModuleValue::Atom(normal))),
                        dst: Register::X(0),
                    },
                    Instruction::CallExt {
                        arity: 1,
                        dest: ExtFunc {
                            module: erlang,
                            function: exit_fn,
                            arity: 1,
                            bif_slot: None,
                            import_index: None,
                        },
                    },
                ]
            },
        )
    }

    /// `erlang:exit(normal)` from the entry process is a normal termination:
    /// `run_one` returns `Exited(_, Normal, _)` and `run_entry` returns `Ok`.
    /// C BEAM treats `exit(normal)` as a clean process exit, not an exception
    /// (`beam_emu.c:505-514`).
    #[test]
    fn exit_normal_is_clean_exit_not_exception() {
        let atom_table = AtomTable::default();
        let (module, func_idx) = exit_normal_module(&atom_table);

        let mut sched = make_scheduler_with_atom_table(atom_table);
        let pid = spawn_portable_test_module(
            &mut sched,
            module,
            EntryPoint {
                function: func_idx,
                args: vec![],
            },
            SpawnOpts::default(),
        );

        let result = sched.run_one();
        match result {
            RunResult::Exited(p, SchedulerExitReason::Normal, _) => {
                assert_eq!(p, pid, "the exiting process must be reported as Exited")
            }
            other => panic!("exit(normal) must surface as Exited(Normal); got {other:?}"),
        }
    }

    /// `run_entry` must return `Ok` when the entry process calls
    /// `exit(normal)` -- not `Err`.
    #[test]
    fn run_entry_returns_ok_when_entry_exits_normal() {
        let atom_table = AtomTable::default();
        let (module, func_idx) = exit_normal_module(&atom_table);

        let mut sched = make_scheduler_with_atom_table(atom_table);
        let pid = spawn_portable_test_module(
            &mut sched,
            module,
            EntryPoint {
                function: func_idx,
                args: vec![],
            },
            SpawnOpts::default(),
        );

        let result = sched.run_entry(&pid);
        assert!(
            result.is_ok(),
            "run_entry must return Ok for exit(normal); got {result:?}"
        );
    }

    // -----------------------------------------------------------------------
    // Test (F-0011): process_flag(priority) change reflected in scheduling
    // -----------------------------------------------------------------------

    /// A priority change made while a process is runnable takes effect on its
    /// next re-enqueue, matching C BEAM (`erts_set_process_priority` updates
    /// the state word; `enqueue_process` reads it on the next requeue --
    /// `erl_process.c:9456-9470`, `:3953-3971`). DREAM's Store reads the
    /// process flag when it selects the yield or wake lane.
    ///
    /// Two Normal spinners round-robin in the Normal queue. Once spinner_a is
    /// raised to High, after its next yield it re-enqueues at High and is then
    /// always picked before spinner_b.
    #[test]
    fn priority_change_reflected_on_next_reenqueue() {
        use dreamvm_process::ProcessPriority;

        let atom_table = AtomTable::default();
        let (mod_a, fn_a) = infinite_loop_module(&atom_table, "spinner_a");
        let (mod_b, fn_b) = infinite_loop_module(&atom_table, "spinner_b");

        let mut sched = make_scheduler_with_atom_table(atom_table);
        let spinner_a = spawn_portable_test_module(
            &mut sched,
            mod_a,
            EntryPoint {
                function: fn_a,
                args: vec![],
            },
            SpawnOpts::default(),
        );
        let spinner_b = spawn_portable_test_module(
            &mut sched,
            mod_b,
            EntryPoint {
                function: fn_b,
                args: vec![],
            },
            SpawnOpts::default(),
        );

        // Round-robin baseline: a then b then a ... (FIFO in Normal queue).
        assert_eq!(yielder(&mut sched), spinner_a);
        assert_eq!(yielder(&mut sched), spinner_b);

        // Raise spinner_a to High. It is currently in the Normal queue (just
        // re-enqueued after its yield); the change takes effect when it next
        // re-enqueues.
        sched.set_process_priority(&spinner_a, ProcessPriority::High);

        // Next pick is spinner_a (it was at the front of Normal). When it
        // yields it re-enqueues at High. From then on, High strict-priority
        // means spinner_a is ALWAYS picked before spinner_b.
        assert_eq!(yielder(&mut sched), spinner_a);
        for _ in 0..4 {
            assert_eq!(
                yielder(&mut sched),
                spinner_a,
                "spinner_a raised to High must monopolise the scheduler over Normal spinner_b"
            );
        }
    }

    /// Drive one slot and return the PID that yielded (the spinners only
    /// ever yield). Panics on any other outcome.
    #[cfg(test)]
    fn yielder(sched: &mut Scheduler) -> DreamPid {
        match sched.run_one() {
            RunResult::Yielded(p) => p,
            other => panic!("expected a yield, got {other:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // apply_dist_events tests (task #5 chunk 2 audit T1)
    // -----------------------------------------------------------------------

    /// Construct a remote `ErlPid` from a node name string.
    ///
    /// Uses pid id=99999 to avoid colliding with any pids that the scheduler
    /// might allocate during initialization (which start from low ids).
    fn make_erl_pid_remote(node: &str) -> ErlPid {
        let node_atom = erly_symbols::Atom::from_utf8(node.as_bytes()).unwrap();
        ErlPid::new(node_atom, 99999, 0, 0)
    }

    /// Construct an `erly_symbols::Ref` suitable for use as a monitor ref.
    fn make_local_ref(sched: &Scheduler, n: u32) -> DreamRef {
        sched
            .vm_identity_domain()
            .mint_ref([n, 0, 0])
            .expect("valid reference in the scheduler VM")
    }

    /// Admit a process and set its status to
    /// `Waiting` so that `deliver_external` will flip it to `Runnable` and
    /// record a wakeup entry. Returns the spawned exact DREAM pid.
    fn spawn_waiting_pid(sched: &mut Scheduler) -> DreamPid {
        use dreamvm_process::{ProcessStatus, SpawnOpts};
        let pid = sched.test_admit_resident(SpawnOpts::default());
        sched
            .test_with_resident_mut_rescheduled(&pid, |process| {
                process.status = ProcessStatus::Waiting;
            })
            .expect("freshly admitted");
        pid
    }

    /// Clone the identity of a process known to be resident in this scheduler's
    /// Store.
    fn resident_pid(_sched: &Scheduler, pid: &DreamPid) -> DreamPid {
        pid.clone()
    }

    /// Mint an intentionally absent PID in this scheduler's identity domain.
    ///
    /// Tests use this for dead-local routing. The numeric fields are fixture
    /// data; VM authority comes from the scheduler domain, not from inspecting
    /// the canonical node/creation fields.
    fn absent_local_pid(sched: &Scheduler, pid: &ErlPid) -> DreamPid {
        sched
            .vm_identity_domain()
            .mint_pid(pid.id(), pid.serial())
            .expect("active scheduler identity domain")
    }

    /// Mint a local reference from fixture words whose VM provenance is known
    /// by construction (aliases and local monitor state).
    fn local_fixture_ref(_sched: &Scheduler, reference: &DreamRef) -> DreamRef {
        reference.clone()
    }

    fn selected_dist_test_message(
        scheduler: &Scheduler,
        value: i64,
    ) -> dreamvm_resources::OwnedMessageEnvelope {
        selected_dist_test_message_with_priority(scheduler, value, false)
    }

    fn selected_dist_test_message_with_priority(
        scheduler: &Scheduler,
        value: i64,
        priority: bool,
    ) -> dreamvm_resources::OwnedMessageEnvelope {
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.small(value)?;
            builder.select_result(value)
        })
        .expect("the distribution fixture prepares its immediate payload");
        let (payload, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
            scheduler.kernel.state().term_domain_lease(),
            plan,
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        )
        .expect("the distribution fixture builds one immutable payload");
        assert!(!incident);
        dreamvm_resources::OwnedMessageEnvelope::new(
            payload,
            dreamvm_resources::StagedToken::Reset,
            priority,
            dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known("undefined")),
        )
    }

    fn settle_selected_dist_fixture_inputs(scheduler: &mut Scheduler) {
        use crate::resident_store::PendingResidentKind;
        for _ in 0..64 {
            scheduler.run_one();
            if scheduler.io.dist_inbox_rx.is_empty()
                && scheduler.io.sched_inbox_rx.is_empty()
                && scheduler.io.arrival_inbox_rx.is_empty()
                && scheduler.io.routed_pid_inbox_rx.is_empty()
                && scheduler.io.pending_selected_nodeup.is_none()
                && scheduler.io.pending_selected_nodedown.is_none()
                && scheduler
                    .kernel
                    .residents
                    .pending_len(PendingResidentKind::Action)
                    == 0
                && scheduler
                    .kernel
                    .residents
                    .pending_len(PendingResidentKind::Service)
                    == 0
                && scheduler.kernel.pending_owner_exit_retry_len() == 0
                && !scheduler.kernel.selected_host_op_cutoff_active()
            {
                return;
            }
        }
        panic!("original distribution input and resident service did not settle");
    }

    fn spawn_waiting_dist_beam(scheduler: &mut Scheduler) -> DreamPid {
        let (module, function) = infinite_loop_module(scheduler.atom_table(), "dist_waiting");
        let pid = spawn_portable_test_module(
            scheduler,
            module,
            EntryPoint {
                function,
                args: vec![],
            },
            SpawnOpts::default(),
        );
        scheduler
            .test_with_resident_mut_rescheduled(&pid, |process| {
                process.status = dreamvm_process::ProcessStatus::Waiting;
            })
            .expect("the exact BEAM destination is resident");
        pid
    }

    /// The distribution inbox delivers a live destination's message and
    /// changes its waiting status to runnable.
    #[test]
    fn apply_send_live_target_delivers_message() {
        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let pid = spawn_waiting_dist_beam(&mut sched);
        let dream_pid = resident_pid(&sched, &pid);

        sched.dist_inbox_sender().push(DistEvent::Send {
            to: dream_pid,
            message: selected_dist_test_message(&sched, 42),
        });
        assert!(matches!(sched.run_one(), RunResult::Yielded(ref ran) if *ran == pid));

        assert_eq!(
            sched
                .test_with_resident(&pid, |process| process.inbox.message_len())
                .unwrap(),
            1,
            "Send must land in mailbox"
        );
        assert_eq!(
            sched
                .test_with_resident(&pid, |process| process.status.clone())
                .unwrap(),
            dreamvm_process::ProcessStatus::Runnable,
            "Send wakes the exact waiting resident",
        );
        assert_eq!(
            sched
                .kernel
                .test_take_mailbox_message(&pid)
                .unwrap()
                .unwrap()
                .as_portable_small(),
            Some(42)
        );
    }

    /// `apply_dist_events` with `DistEvent::Send` to a dead pid is a silent
    /// no-op: the message is dropped and no wakeup is recorded.
    #[test]
    fn apply_send_dead_target_is_noop() {
        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);
        sched.claim_test_resident_home();

        let dead = make_erl_pid_remote("nonode@nohost");
        let queued = sched.kernel.residents.run_queue_observer().len();
        let resident_count = sched.test_resident_count();

        sched.dist_inbox_sender().push(DistEvent::Send {
            to: absent_local_pid(&sched, &dead),
            message: selected_dist_test_message(&sched, 1),
        });
        assert!(matches!(sched.run_one(), RunResult::Drained));

        assert_eq!(sched.kernel.residents.run_queue_observer().len(), queued);
        assert_eq!(sched.test_resident_count(), resident_count);
        assert!(
            !sched
                .kernel
                .residents
                .resident_has_pending_action(&absent_local_pid(&sched, &dead))
                .unwrap()
        );
    }

    /// `apply_dist_events` with `DistEvent::RegSend` to a registered name
    /// delivers the message to the resolved pid's mailbox.
    #[test]
    fn apply_reg_send_live_name_delivers_message() {
        let atom_table = AtomTable::default();
        let name_idx = atom_table.intern("my_service").unwrap();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let pid = spawn_waiting_dist_beam(&mut sched);
        let registered_pid = resident_pid(&sched, &pid);
        sched
            .test_with_resident_ops(|residents| residents.register_name(name_idx, registered_pid))
            .unwrap();

        sched.dist_inbox_sender().push(DistEvent::RegSend {
            to_name: "my_service".to_string(),
            message: selected_dist_test_message(&sched, 77),
        });
        assert!(matches!(sched.run_one(), RunResult::Yielded(ref ran) if *ran == pid));

        assert_eq!(
            sched
                .test_with_resident(&pid, |process| process.inbox.message_len())
                .unwrap(),
            1,
            "RegSend must land in mailbox"
        );
        assert_eq!(
            sched
                .kernel
                .test_take_mailbox_message(&pid)
                .unwrap()
                .unwrap()
                .as_portable_small(),
            Some(77)
        );
        assert_eq!(sched.kernel.residents.run_queue_observer().len(), 1);
    }

    /// A retained registered delivery keeps its first selected recipient even
    /// when the registered name changes while that owner is withdrawn.
    #[test]
    fn apply_reg_send_retry_preserves_selected_pid_after_rename() {
        let atom_table = AtomTable::default();
        let name = atom_table.intern("retry_service").unwrap();
        // Routed ingress requires the complete original sibling wiring and
        // both live scheduler owners through delivery and teardown.
        let mut schedulers =
            SchedulerSet::build(make_scheduler_with_atom_table(atom_table), 2).into_schedulers();
        let sched = &mut schedulers[0];
        let original = spawn_waiting_dist_beam(sched);
        let replacement = spawn_waiting_dist_beam(sched);
        sched
            .test_with_resident_ops(|residents| {
                residents.register_name(name.clone(), original.clone())
            })
            .unwrap();
        let (source, body) = sched
            .kernel
            .residents
            .withdraw_migration(&original)
            .unwrap();
        sched.dist_inbox_sender().push(DistEvent::RegSend {
            to_name: "retry_service".to_string(),
            message: selected_dist_test_message(sched, 77),
        });
        let _ = sched.run_one();
        let retained = sched
            .io
            .dist_inbox_rx
            .take_front()
            .expect("withdrawn owner retains delivery");
        assert!(matches!(&retained, DistEvent::Send { to, .. } if *to == original));
        assert!(sched.test_with_resident_ops(|residents| residents.unregister_name(&name)));
        sched
            .test_with_resident_ops(|residents| residents.register_name(name, replacement.clone()))
            .unwrap();
        sched
            .kernel
            .residents
            .abort_prepared_migration(source, body)
            .unwrap_or_else(|_| panic!("original unchanged seat restores"));
        sched.io.dist_inbox_rx.restore_front(retained);
        // Routed delivery crosses the original local PID inbox before its
        // accepted arrival reaches the mailbox. Settle those existing lanes
        // before observing either recipient.
        settle_selected_dist_fixture_inputs(sched);
        assert_eq!(
            sched
                .kernel
                .test_take_mailbox_message(&original)
                .unwrap()
                .unwrap()
                .as_portable_small(),
            Some(77)
        );
        assert_eq!(
            sched
                .test_with_resident(&replacement, |process| process.inbox.message_len())
                .unwrap(),
            0
        );
    }

    /// `apply_dist_events` with `DistEvent::RegSend` to an unregistered name
    /// is silently dropped -- no panic, no wakeup.
    #[test]
    fn apply_reg_send_unknown_name_is_noop() {
        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);
        sched.claim_test_resident_home();

        let queued = sched.kernel.residents.run_queue_observer().len();
        let resident_count = sched.test_resident_count();

        sched.dist_inbox_sender().push(DistEvent::RegSend {
            to_name: "nobody_registered_this".to_string(),
            message: selected_dist_test_message(&sched, 0),
        });
        assert!(matches!(sched.run_one(), RunResult::Drained));

        // No resident or wake nomination, just a silent drop.
        assert_eq!(sched.kernel.residents.run_queue_observer().len(), queued);
        assert_eq!(sched.test_resident_count(), resident_count);
    }

    /// A link-propagated distribution kill remains trappable and retains the
    /// exact remote sender and kill reason in the EXIT message.
    #[test]
    fn apply_exit_link_exit_pushes_signal_to_live_target() {
        use dreamvm_term::Pid as DreamPid;

        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let pid = spawn_waiting_pid(&mut sched);
        let from = make_erl_pid_remote("remote@host");
        let from_dream = DreamPid::external(from);

        sched
            .test_with_resident_mut_preserving_membership(&pid, |process| {
                process.flags.trap_exit = true;
                process.try_reserve_selected_process_link().unwrap();
                process.commit_selected_process_link(from_dream.clone());
            })
            .unwrap();

        sched.dist_inbox_sender().push(DistEvent::Exit {
            to: resident_pid(&sched, &pid),
            from: from_dream.clone(),
            envelope: dreamvm_resources::SelectedEtfExitEnvelope::new(
                dreamvm_resources::SelectedEtfExitReason::Kill,
                None,
            ),
            link_exit: true,
        });
        let _ = sched.run_one();

        assert!(
            sched.is_alive(&pid),
            "a trapping peer survives a linked kill"
        );
        let exit = sched
            .test_take_mailbox_message(&pid)
            .unwrap()
            .expect("linked kill is trapped");
        assert_eq!(
            dreamvm_etf::owned_to_etf(exit).unwrap(),
            erly_etf::Term::Tuple(vec![
                erly_etf::Term::Atom(erly_symbols::Atom::known("EXIT")),
                erly_etf::Term::Pid(from_dream.to_erly()),
                erly_etf::Term::Atom(erly_symbols::Atom::known("kill")),
            ])
        );
        assert_eq!(
            sched.test_with_resident(&pid, |process| process
                .selected_process_link_state(&from_dream)),
            Some((false, false))
        );
        assert!(sched.test_take_mailbox_message(&pid).unwrap().is_none());
    }

    /// `apply_dist_events` with `DistEvent::Exit` to a dead pid is a silent
    /// no-op -- no process to deliver to.
    #[test]
    fn apply_exit_dead_target_is_noop() {
        use dreamvm_term::Pid as DreamPid;

        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let dead = make_erl_pid_remote("nonode@nohost");
        let from = make_erl_pid_remote("remote@host");

        let resident_count = sched.test_resident_count();
        sched.claim_test_resident_home();
        sched.dist_inbox_sender().push(DistEvent::Exit {
            to: absent_local_pid(&sched, &dead),
            from: DreamPid::external(from),
            envelope: dreamvm_resources::SelectedEtfExitEnvelope::new(
                dreamvm_resources::SelectedEtfExitReason::Normal,
                None,
            ),
            link_exit: false,
        });
        assert!(matches!(sched.run_one(), RunResult::Drained));

        assert_eq!(sched.test_resident_count(), resident_count);
        assert_eq!(sched.kernel.residents.run_queue_observer().len(), 0);
        assert!(
            !sched
                .kernel
                .residents
                .resident_has_pending_action(&absent_local_pid(&sched, &dead))
                .unwrap()
        );
    }

    /// A distribution link folds into the live target's relationship state
    /// while its exhausted receive remains parked.
    #[test]
    fn apply_link_live_target_pushes_signal() {
        use dreamvm_term::Pid as DreamPid;

        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let pid = spawn_waiting_dist_beam(&mut sched);
        let from = make_erl_pid_remote("remote@host");
        let remote = DreamPid::external(from);

        sched.dist_inbox_sender().push(DistEvent::Link {
            to: resident_pid(&sched, &pid),
            from: remote.clone(),
        });
        settle_selected_dist_fixture_inputs(&mut sched);

        sched
            .test_with_resident(&pid, |process| {
                assert_eq!(process.selected_process_link_state(&remote), (true, false));
                assert_eq!(process.status, dreamvm_process::ProcessStatus::Waiting);
                assert_eq!(process.pending_message_len(), 0);
                assert!(!process.has_pending_signals());
                assert!(!process.has_staged_arrival());
            })
            .unwrap();
        assert!(!sched.has_runnable_work());
        assert_eq!(sched.kernel.residents.run_queue_observer().len(), 0);
        assert!(sched.dist_outbox().take_relationship_noprocs().is_empty());
    }

    /// `apply_dist_events` with `DistEvent::Link` to a dead pid parks an exact
    /// `noproc` response for the daemon.
    #[test]
    fn apply_link_dead_target_queues_noproc_response() {
        use dreamvm_process::PendingDistRelationshipNoproc;
        use dreamvm_term::Pid as DreamPid;

        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let dead = make_erl_pid_remote("nonode@nohost");
        let from = make_erl_pid_remote("remote@host");

        let resident_count = sched.test_resident_count();
        sched.claim_test_resident_home();
        sched.dist_inbox_sender().push(DistEvent::Link {
            to: absent_local_pid(&sched, &dead),
            from: DreamPid::external(from.clone()),
        });
        assert!(matches!(sched.run_one(), RunResult::Drained));

        assert_eq!(sched.test_resident_count(), resident_count);
        assert_eq!(sched.kernel.residents.run_queue_observer().len(), 0);
        assert_eq!(
            sched.dist_outbox().take_relationship_noprocs(),
            vec![PendingDistRelationshipNoproc::Link {
                local: absent_local_pid(&sched, &dead),
                remote: DreamPid::external(from),
            }]
        );
    }

    /// A distribution monitor folds into the live target's incoming monitor
    /// state while its exhausted receive remains parked.
    #[test]
    fn apply_monitor_p_live_target_pushes_signal() {
        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let pid = spawn_waiting_dist_beam(&mut sched);
        let watcher = make_erl_pid_remote("watcher@host");
        let ref_ = make_local_ref(&sched, 55);

        let remote = DreamPid::external(watcher);
        sched.dist_inbox_sender().push(DistEvent::MonitorP {
            to: resident_pid(&sched, &pid),
            peer_node: erly_symbols::NodeName::parse("watcher@host").unwrap(),
            ref_: ref_.clone(),
            by: remote.clone(),
        });
        settle_selected_dist_fixture_inputs(&mut sched);

        sched
            .test_with_resident(&pid, |process| {
                assert_eq!(
                    process.rare_opt().unwrap().monitors_in.get(&ref_),
                    Some(&remote)
                );
                assert_eq!(process.status, dreamvm_process::ProcessStatus::Waiting);
                assert_eq!(process.pending_message_len(), 0);
                assert!(!process.has_pending_signals());
                assert!(!process.has_staged_arrival());
            })
            .unwrap();
        assert!(!sched.has_runnable_work());
        assert_eq!(sched.kernel.residents.run_queue_observer().len(), 0);
        assert!(sched.dist_outbox().take_relationship_noprocs().is_empty());
    }

    /// `apply_dist_events` with `DistEvent::MonitorP` to a dead pid pushes a
    /// `NoprocReply` onto `pending_dist_replies`.
    ///
    /// OTP replies immediately with `DOP_MONITOR_P_EXIT reason=noproc` when the
    /// target pid is absent (`dist.c:2379-2412`).  The scheduler cannot reach
    /// the wire directly; it parks the reply for the distribution runtime to
    /// flush.
    #[test]
    fn apply_monitor_p_dead_target_pushes_noproc_reply() {
        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let dead = make_erl_pid_remote("nonode@nohost");
        let watcher = make_erl_pid_remote("watcher@host");
        let ref_ = make_local_ref(&sched, 91);

        let resident_count = sched.test_resident_count();
        sched.claim_test_resident_home();
        sched.dist_inbox_sender().push(DistEvent::MonitorP {
            to: absent_local_pid(&sched, &dead),
            peer_node: erly_symbols::NodeName::parse("watcher@host").unwrap(),
            ref_: ref_.clone(),
            by: DreamPid::external(watcher.clone()),
        });
        assert!(matches!(sched.run_one(), RunResult::Drained));

        assert_eq!(sched.test_resident_count(), resident_count);
        assert_eq!(sched.kernel.residents.run_queue_observer().len(), 0);

        // A NoprocReply must be parked for the distribution runtime to flush.
        let replies = sched.dist_outbox().take_relationship_noprocs();
        assert_eq!(
            replies.len(),
            1,
            "MonitorP to dead pid must push exactly one NoprocReply"
        );
        assert_eq!(
            replies,
            vec![dreamvm_process::PendingDistRelationshipNoproc::Monitor {
                local: absent_local_pid(&sched, &dead),
                watcher: DreamPid::external(watcher),
                ref_,
            }]
        );
    }

    #[test]
    fn distribution_incarnation_reset_discards_pending_wire_replies() {
        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        sched.claim_test_resident_home();
        sched.dist_inbox_sender().push(DistEvent::MonitorP {
            to: absent_local_pid(&sched, &make_erl_pid_remote("nonode@nohost")),
            peer_node: erly_symbols::NodeName::parse("watcher@host").unwrap(),
            ref_: make_local_ref(&sched, 92),
            by: DreamPid::external(make_erl_pid_remote("watcher@host")),
        });
        assert!(matches!(sched.run_one(), RunResult::Drained));
        let mut replies = sched.dist_outbox().take_relationship_noprocs();
        assert_eq!(replies.len(), 1);
        let pending = sched
            .kernel
            .state_mut()
            .prepare_dist_relationship_noproc(replies.pop().unwrap())
            .expect("the exact old-incarnation reply retains admission");
        sched
            .kernel
            .state_mut()
            .commit_dist_relationship_noproc(pending);

        sched.reset_distribution_incarnation();

        assert!(
            sched.dist_outbox().take_relationship_noprocs().is_empty(),
            "a noproc reply from the old peer connection must not reach a new incarnation"
        );
    }

    /// `apply_dist_events` with a name-target `DistEvent::MonitorPName` to a
    /// dead/unregistered name pushes a `NoprocReply` carrying the *watched
    /// name* (not a pid), so the daemon's wire reply names the name in the
    /// `Watched` slot (OTP `{Name, Node}` DOWN).
    ///
    /// OTP citation: `dist.c:2407` -- `erts_dsig_send_m_exit(ctx, watcher,
    /// watched, ref, am_noproc)` where `watched` is the name atom for the
    /// `is_atom(watched)` branch (`dist.c:2367-2371`).
    #[test]
    fn apply_monitor_p_name_unregistered_noproc_reply_names_the_name() {
        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let watcher = make_erl_pid_remote("watcher@host");
        let ref_ = make_local_ref(&sched, 71);
        sched.claim_test_resident_home();

        let resident_count = sched.test_resident_count();
        sched.dist_inbox_sender().push(DistEvent::MonitorPName {
            name: "no_such_name".to_string(),
            peer_node: erly_symbols::NodeName::parse("watcher@host").unwrap(),
            ref_: ref_.clone(),
            by: DreamPid::external(watcher.clone()),
        });
        assert!(matches!(sched.run_one(), RunResult::Drained));
        assert_eq!(sched.test_resident_count(), resident_count);
        assert_eq!(sched.kernel.residents.run_queue_observer().len(), 0);

        let replies = sched.dist_outbox().take_relationship_noprocs();
        assert_eq!(
            replies.len(),
            1,
            "unregistered name must push one NoprocReply"
        );
        assert_eq!(
            replies,
            vec![
                dreamvm_process::PendingDistRelationshipNoproc::MonitorName {
                    name: erly_symbols::Atom::known("no_such_name"),
                    watcher: DreamPid::external(watcher),
                    ref_,
                }
            ]
        );
    }

    /// A distribution name monitor retains the registered identity on the
    /// resolved target and produces no noproc reply.
    #[test]
    fn apply_monitor_p_name_live_name_delivers_monitor_signal() {
        let atom_table = AtomTable::default();
        let name_idx = atom_table.intern("live_server").unwrap();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let target = spawn_waiting_dist_beam(&mut sched);
        let registered_target = resident_pid(&sched, &target);
        sched
            .test_with_resident_ops(|residents| {
                residents.register_name(name_idx.clone(), registered_target)
            })
            .unwrap();
        let watcher = make_erl_pid_remote("watcher@host");
        let ref_ = make_local_ref(&sched, 72);

        let remote = DreamPid::external(watcher);
        sched.dist_inbox_sender().push(DistEvent::MonitorPName {
            name: "live_server".to_string(),
            peer_node: erly_symbols::NodeName::parse("watcher@host").unwrap(),
            ref_: ref_.clone(),
            by: remote.clone(),
        });
        settle_selected_dist_fixture_inputs(&mut sched);

        assert!(
            sched.dist_outbox().take_relationship_noprocs().is_empty(),
            "a live name-target monitor must NOT push a noproc reply"
        );
        sched
            .test_with_resident(&target, |process| {
                let rare = process.rare_opt().unwrap();
                assert_eq!(rare.monitors_in.get(&ref_), Some(&remote));
                assert_eq!(rare.name_monitors_in.get(&ref_), Some(&name_idx));
                assert_eq!(process.status, dreamvm_process::ProcessStatus::Waiting);
                assert_eq!(process.pending_message_len(), 0);
                assert!(!process.has_pending_signals());
                assert!(!process.has_staged_arrival());
            })
            .unwrap();
        assert!(!sched.has_runnable_work());
        assert_eq!(sched.kernel.residents.run_queue_observer().len(), 0);
    }

    /// A registered-name distribution exit reaches its resolved target even
    /// when the sender has no link to that target.
    ///
    /// OTP: dist.c:2654-2683 (NAME flag -> whereis; EXIT flag ->
    /// erts_proc_sig_send_dist_exit, a direct exit).
    #[test]
    fn apply_reg_exit_live_name_pushes_direct_exit() {
        use dreamvm_term::Pid as DreamPid;

        let atom_table = AtomTable::default();
        let name_idx = atom_table.intern("exit_target").unwrap();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let target = spawn_waiting_pid(&mut sched);
        let registered_target = resident_pid(&sched, &target);
        sched
            .test_with_resident_ops(|residents| {
                residents.register_name(name_idx, registered_target)
            })
            .unwrap();
        let from = make_erl_pid_remote("remote@host");
        let remote = DreamPid::external(from);
        sched
            .test_with_resident_mut_preserving_membership(&target, |process| {
                process.flags.trap_exit = true;
                assert_eq!(process.selected_process_link_state(&remote), (false, false));
            })
            .unwrap();
        let recipe = dreamvm_etf::SelectedEtfTermBuildRecipe::from_structurally_validated(
            &erly_etf::Term::Atom(erly_symbols::Atom::known("shutdown")),
            sched.vm_identity_domain(),
            dreamvm_etf::SelectedEtfTermBuildLimits::new(16, 1024),
        )
        .expect("the named exit prepares its semantic reason before ingress");
        sched.dist_inbox_sender().push(DistEvent::RegExit {
            name: "exit_target".to_string(),
            from: remote.clone(),
            envelope: dreamvm_resources::SelectedEtfExitEnvelope::new(
                dreamvm_resources::SelectedEtfExitReason::abnormal(recipe),
                None,
            ),
        });
        let _ = sched.run_one();

        assert!(sched.is_alive(&target));
        let exit = sched
            .test_take_mailbox_message(&target)
            .unwrap()
            .expect("the direct name exit is trapped");
        assert_eq!(
            dreamvm_etf::owned_to_etf(exit).unwrap(),
            erly_etf::Term::Tuple(vec![
                erly_etf::Term::Atom(erly_symbols::Atom::known("EXIT")),
                erly_etf::Term::Pid(remote.to_erly()),
                erly_etf::Term::Atom(erly_symbols::Atom::known("shutdown")),
            ])
        );
        assert!(sched.test_take_mailbox_message(&target).unwrap().is_none());
    }

    /// The op-37 TOKEN flag reaches the trapped EXIT mailbox message for a
    /// name-targeted and an alias-targeted exit, not only the pid-targeted one.
    ///
    /// OTP reads `token` once for the whole `DOP_ALTACT_SIG_SEND` opcode and
    /// passes it to `erts_proc_sig_send_dist_exit` regardless of which target
    /// form the flag bits select, so all three arms install it.
    #[test]
    fn apply_altact_exits_install_the_wire_trace_token() {
        let atom_table = AtomTable::default();
        let name_idx = atom_table.intern("token_exit_target").unwrap();
        let mut sched = make_scheduler_with_atom_table(atom_table);
        let named = spawn_waiting_pid(&mut sched);
        sched
            .test_with_resident_ops(|residents| residents.register_name(name_idx, named.clone()))
            .unwrap();
        let owner = spawn_waiting_pid(&mut sched);
        let alias_ref = make_local_ref(&sched, 91);
        sched.test_with_resident_ops(|residents| {
            residents.insert_alias(alias_ref.clone(), owner.clone())
        });
        for pid in [&named, &owner] {
            sched
                .test_with_resident_mut_preserving_membership(pid, |process| {
                    process.flags.trap_exit = true
                })
                .unwrap();
        }

        let from = DreamPid::external(make_erl_pid_remote("remote@host"));
        let limits = dreamvm_etf::SelectedEtfTermBuildLimits::new(16, 1024);
        let reason = dreamvm_etf::SelectedEtfTermBuildRecipe::from_structurally_validated(
            &erly_etf::Term::Atom(erly_symbols::Atom::known("shutdown")),
            sched.vm_identity_domain(),
            limits,
        )
        .expect("the exit reason compiles before ingress");
        let label = dreamvm_etf::SelectedEtfTermBuildRecipe::from_structurally_validated(
            &erly_etf::Term::Integer(77),
            sched.vm_identity_domain(),
            limits,
        )
        .expect("the exact wire label compiles before ingress");
        let token = dreamvm_resources::SelectedEtfSeqTraceToken::from_scalars(
            Arc::new(label),
            0,
            4,
            false,
            false,
            false,
            false,
            false,
            false,
            Some(from.clone().into()),
        );
        let envelope = dreamvm_resources::SelectedEtfExitEnvelope::new(
            dreamvm_resources::SelectedEtfExitReason::abnormal(reason),
            Some(token),
        );
        sched.dist_inbox_sender().push(DistEvent::RegExit {
            name: "token_exit_target".to_string(),
            from: from.clone(),
            envelope: envelope.clone(),
        });
        sched.dist_inbox_sender().push(DistEvent::AliasExit {
            alias: alias_ref,
            from: from.clone(),
            envelope,
            priority: false,
        });
        settle_selected_dist_fixture_inputs(&mut sched);

        for (pid, what) in [(&named, "RegExit"), (&owner, "AliasExit")] {
            let message = sched
                .test_take_mailbox_message(pid)
                .unwrap()
                .unwrap_or_else(|| panic!("{what} must deliver its trapped EXIT"));
            assert_eq!(
                dreamvm_etf::owned_to_etf(message).unwrap(),
                erly_etf::Term::Tuple(vec![
                    erly_etf::Term::Atom(erly_symbols::Atom::known("EXIT")),
                    erly_etf::Term::Pid(from.to_erly()),
                    erly_etf::Term::Atom(erly_symbols::Atom::known("shutdown")),
                ])
            );
            let mut lease = sched
                .kernel
                .residents
                .lease_pid(pid)
                .unwrap()
                .expect("the trapping target survives");
            let observed = lease
                .with_taskless_gc_scope(|process, mut heap, _| {
                    let (label, metadata) = process
                        .selected_seq_trace_snapshot(&mut heap)
                        .unwrap()
                        .unwrap()
                        .unwrap_or_else(|| panic!("{what} must retain its nonempty wire token"));
                    let nil = heap.nil();
                    let label = heap
                        .with_pinned_term_ref_pair(&label, nil, |label, _| label.as_small())
                        .unwrap();
                    (
                        label,
                        metadata.selected_flag_bits(),
                        metadata.selected_serial_pair(),
                        metadata.selected_sender(pid),
                    )
                })
                .unwrap();
            assert_eq!(
                observed,
                (Some(77), 0, (0, 4), from.clone().into()),
                "{what} installs the exact token"
            );
            lease.finish_parked();
            assert!(sched.test_take_mailbox_message(pid).unwrap().is_none());
        }
    }
    /// `apply_dist_events` with `DistEvent::RegExit` to an unregistered name is
    /// a silent no-op -- OTP drops an ALTACT name-exit when whereis does not
    /// resolve to an internal pid (NO noproc reply, unlike a monitor).
    ///
    /// OTP: dist.c:2658-2666 ("No such process registered; drop message").
    #[test]
    fn apply_reg_exit_unregistered_name_is_noop() {
        use dreamvm_term::Pid as DreamPid;

        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let from = make_erl_pid_remote("remote@host");
        let resident_count = sched.test_resident_count();
        sched.claim_test_resident_home();
        sched.dist_inbox_sender().push(DistEvent::RegExit {
            name: "nobody".to_string(),
            from: DreamPid::external(from),
            envelope: dreamvm_resources::SelectedEtfExitEnvelope::new(
                dreamvm_resources::SelectedEtfExitReason::Kill,
                None,
            ),
        });
        assert!(matches!(sched.run_one(), RunResult::Drained));

        assert_eq!(sched.test_resident_count(), resident_count);
        assert_eq!(sched.kernel.residents.run_queue_observer().len(), 0);
        assert!(
            sched.dist_outbox().take_relationship_noprocs().is_empty(),
            "RegExit must NOT push a noproc reply (OTP drops the message)"
        );
    }

    /// A distribution alias kill resolves the owning pid and terminates even
    /// a trapping owner, publishing the killed reason to its monitor.
    ///
    /// OTP: dist.c:2649-2683 (ALIAS flag keeps `to` a ref; EXIT flag ->
    /// erts_proc_sig_send_dist_exit resolves the alias owner).
    #[test]
    fn apply_alias_exit_live_alias_pushes_direct_exit_to_owner() {
        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let owner = spawn_waiting_pid(&mut sched);
        let observer = spawn_waiting_pid(&mut sched);
        let alias_ref = make_local_ref(&sched, 81);
        let monitor_ref = make_local_ref(&sched, 82);
        sched
            .test_with_resident_mut_preserving_membership(&owner, |process| {
                process.flags.trap_exit = true
            })
            .unwrap();
        sched.test_with_resident_ops(|residents| {
            residents.insert_alias(alias_ref.clone(), owner.clone());
            residents
                .monitor(&observer, &owner, monitor_ref.clone())
                .expect("the alias owner is monitored");
        });
        sched.dist_inbox_sender().push(DistEvent::AliasExit {
            alias: alias_ref.clone(),
            from: DreamPid::external(make_erl_pid_remote("remote@host")),
            envelope: dreamvm_resources::SelectedEtfExitEnvelope::new(
                dreamvm_resources::SelectedEtfExitReason::Kill,
                None,
            ),
            priority: false,
        });
        settle_selected_dist_fixture_inputs(&mut sched);
        assert!(
            !sched.is_alive(&owner),
            "direct alias kill remains untrappable"
        );
        assert!(
            sched
                .test_with_resident_ops(|residents| residents.resolve_alias(&alias_ref))
                .is_none()
        );
        let down = sched
            .test_take_mailbox_message(&observer)
            .unwrap()
            .expect("the monitor observes the killed owner");
        assert_eq!(
            dreamvm_etf::owned_to_etf(down).unwrap(),
            erly_etf::Term::Tuple(vec![
                erly_etf::Term::Atom(erly_symbols::Atom::known("DOWN")),
                erly_etf::Term::Reference(monitor_ref.to_erly()),
                erly_etf::Term::Atom(erly_symbols::Atom::known("process")),
                erly_etf::Term::Pid(owner.to_erly()),
                erly_etf::Term::Atom(erly_symbols::Atom::known("killed")),
            ])
        );
        assert!(
            sched
                .test_take_mailbox_message(&observer)
                .unwrap()
                .is_none()
        );
    }
    /// `apply_dist_events` with `DistEvent::AliasExit` for a deregistered alias
    /// is a silent no-op.
    #[test]
    fn apply_alias_exit_absent_alias_is_noop() {
        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let from = make_erl_pid_remote("remote@host");
        let alias_ref = make_local_ref(&sched, 82); // never inserted into alias_table
        let resident_count = sched.test_resident_count();
        sched.claim_test_resident_home();
        sched.dist_inbox_sender().push(DistEvent::AliasExit {
            alias: local_fixture_ref(&sched, &alias_ref),
            from: DreamPid::external(from),
            envelope: dreamvm_resources::SelectedEtfExitEnvelope::new(
                dreamvm_resources::SelectedEtfExitReason::Kill,
                None,
            ),
            priority: false,
        });
        assert!(matches!(sched.run_one(), RunResult::Drained));

        assert_eq!(sched.test_resident_count(), resident_count);
        assert_eq!(sched.kernel.residents.run_queue_observer().len(), 0);
        assert!(sched.dist_outbox().take_relationship_noprocs().is_empty());
    }

    #[test]
    fn inbound_alias_send_routes_to_sibling_owner() {
        let set = SchedulerSet::build(make_scheduler_with_atom_table(AtomTable::default()), 2);
        let mut schedulers = set.into_schedulers();
        let mut primary = schedulers.remove(0);
        let mut sibling = schedulers.remove(0);
        let owner = spawn_waiting_pid(&mut sibling);
        let alias_ref = make_local_ref(&sibling, 85);
        sibling.test_with_resident_ops(|residents| {
            residents.insert_alias(alias_ref.clone(), owner.clone())
        });

        primary.dist_inbox_sender().push(DistEvent::AliasSend {
            alias: local_fixture_ref(&primary, &alias_ref),
            message: selected_dist_test_message(&primary, 42),
        });
        let _ = primary.run_one();
        assert_eq!(
            sibling.test_with_resident(&owner, |process| process.inbox.message_len()),
            Some(0),
            "the foreign scheduler cannot fold the alias owner's staged arrival"
        );
        let _ = sibling.run_one();
        assert_eq!(
            sibling
                .test_take_mailbox_message(&owner)
                .unwrap()
                .expect("the sibling owner receives the alias payload")
                .as_portable_small(),
            Some(42)
        );
        assert!(sibling.test_take_mailbox_message(&owner).unwrap().is_none());
        assert_eq!(
            sibling.test_with_resident_ops(|residents| residents.resolve_alias(&alias_ref)),
            Some(owner)
        );
    }

    fn selected_test_off_vm_call_source(value: i64) -> dreamvm_node_substrate::OffVmCallSource {
        struct Request(i64);
        impl dreamvm_node_substrate::SelectedOffVmCallRecipe for Request {
            fn try_seal(
                self: Box<Self>,
                _identity_domain: &dreamvm_term::VmIdentityDomain,
            ) -> Result<
                (
                    Vec<dreamvm_term::OwnedTerm>,
                    dreamvm_term::PreparedTermBuildPlan,
                ),
                dreamvm_node_substrate::SelectedOffVmCallRecipeSealFailure,
            > {
                let value = self.0;
                match dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, _| {
                    let request = builder.small(value)?;
                    builder.select_result(request)
                }) {
                    Ok(plan) => Ok((Vec::new(), plan)),
                    Err(_) => {
                        Err(dreamvm_node_substrate::SelectedOffVmCallRecipeSealFailure::Retry(self))
                    }
                }
            }
        }
        dreamvm_node_substrate::OffVmCallSource::new(Request(value))
    }

    #[test]
    fn alias_send_completes_established_remote_call_once_and_queues_cleanup() {
        use std::sync::{Arc, Mutex};

        use dreamvm_process::{
            CompletionSender, OffVmRemoteAction, OffVmRemoteChannelTarget,
            PendingOffVmRemoteChannelDemonitor,
        };
        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);
        let alias = make_local_ref(&sched, 83);
        let peer = "remote@host".parse::<erly_symbols::Atom>().expect("atom");
        let target = ErlPid::new(peer, 8, 0, 0);
        let outcomes = Arc::new(Mutex::new(Vec::new()));
        let outcomes_w = Arc::clone(&outcomes);
        sched
            .eval_handle()
            .try_request_call(
                alias.clone(),
                CompletionSender::new_monitored_owned(move |outcome| {
                    outcomes_w.lock().expect("outcome lock").push(
                        outcome
                            .map(|value| dreamvm_etf::owned_to_etf(value).unwrap())
                            .map_err(|value| dreamvm_etf::owned_to_etf(value).unwrap()),
                    )
                }),
                dreamvm_node_substrate::SendDest::RemotePid(DreamPid::external(target.clone())),
                selected_test_off_vm_call_source(1),
            )
            .expect("the selected off-VM call enters bounded ingress");
        settle_selected_dist_fixture_inputs(&mut sched);
        let mut monitors = sched.dist_outbox().take_off_vm_channel_monitors();
        assert_eq!(monitors.len(), 1);
        let call = monitors.pop().unwrap();
        assert_eq!(call.ref_, alias);
        assert_eq!(
            call.target,
            OffVmRemoteChannelTarget::Pid(DreamPid::external(target.clone()))
        );
        assert!(sched.has_channel_alias(&alias));
        assert!(sched.dist_outbox().establish_off_vm_channel_monitor(&call));
        let OffVmRemoteAction::Call { payload, admission } = call.action else {
            panic!("the admitted call retains its selected request send");
        };
        sched
            .dist_outbox()
            .commit_off_vm_channel_call(admission, payload);

        // A reply and the target's monitor exit may arrive in one peer poll.
        // The reply wins by wire order; the later exit finds a spent alias.
        // Inbound wire messages retain the router's ETF recipe, including
        // channel aliases whose one-shot consumer builds outside the VM.
        let reply_message = |value| {
            let recipe = dreamvm_etf::SelectedEtfTermBuildRecipe::from_structurally_validated(
                &erly_etf::Term::SmallInteger(value),
                sched.vm_identity_domain(),
                dreamvm_etf::SelectedEtfTermBuildLimits::new(16, 1024),
            )
            .expect("the peer reply retains its validated ETF source");
            dreamvm_resources::OwnedMessageEnvelope::from_etf_recipe(
                recipe,
                dreamvm_resources::StagedToken::Reset,
                true,
                dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known(
                    "remote@host",
                )),
            )
        };
        let reply = reply_message(42);
        sched.dist_inbox_sender().push(DistEvent::AliasSend {
            alias: local_fixture_ref(&sched, &alias),
            message: reply,
        });
        sched.dist_inbox_sender().push(DistEvent::MonitorPExit {
            recipient: dreamvm_resources::DistMonitorRecipient::ChannelAlias,
            ref_: local_fixture_ref(&sched, &alias),
            from: dreamvm_resources::DistMonitorObject::Pid(DreamPid::external(target)),
            reason: dreamvm_resources::SelectedEtfExitReason::Normal,
        });
        let late = reply_message(99);
        sched.dist_inbox_sender().push(DistEvent::AliasSend {
            alias: local_fixture_ref(&sched, &alias),
            message: late,
        });
        settle_selected_dist_fixture_inputs(&mut sched);

        assert_eq!(
            *outcomes.lock().expect("outcome lock"),
            vec![Ok(erly_etf::Term::SmallInteger(42))],
            "the first reply must complete the caller and later events must drop"
        );
        assert_eq!(
            sched.dist_outbox().take_off_vm_channel_demonitors(),
            vec![PendingOffVmRemoteChannelDemonitor {
                target_node: erly_symbols::NodeName::parse("remote@host").unwrap(),
                ref_: alias,
            }],
            "reply consumption queues exactly one connection cleanup"
        );
    }

    /// `DemonitorPName` targets the process selected at monitor time even when
    /// the registered name has since moved.
    ///
    /// OTP: dist.c:2440-2456 (`is_atom(watched)` -> delete the name-keyed
    /// monitor by ref).
    #[test]
    fn apply_demonitor_p_name_uses_original_ref_binding_after_rename() {
        let atom_table = AtomTable::default();
        let name_idx = atom_table.intern("mon_target").unwrap();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let target = spawn_waiting_pid(&mut sched);
        let replacement = spawn_waiting_pid(&mut sched);
        let registered_target = resident_pid(&sched, &target);
        sched
            .test_with_resident_ops(|residents| {
                residents.register_name(name_idx.clone(), registered_target)
            })
            .unwrap();
        let watcher = make_erl_pid_remote("watcher@host");
        let ref_ = make_local_ref(&sched, 83);

        let remote = DreamPid::external(watcher);
        sched.dist_inbox_sender().push(DistEvent::MonitorPName {
            name: "mon_target".to_string(),
            peer_node: erly_symbols::NodeName::parse("watcher@host").unwrap(),
            ref_: ref_.clone(),
            by: remote.clone(),
        });
        let _ = sched.run_one();
        sched
            .test_with_resident(&target, |process| {
                let rare = process.rare_opt().unwrap();
                assert_eq!(rare.monitors_in.get(&ref_), Some(&remote));
                assert_eq!(rare.name_monitors_in.get(&ref_), Some(&name_idx));
            })
            .unwrap();
        assert!(sched.test_with_resident_ops(|residents| residents.unregister_name(&name_idx)));
        let registered_replacement = resident_pid(&sched, &replacement);
        sched
            .test_with_resident_ops(|residents| {
                residents.register_name(name_idx, registered_replacement)
            })
            .unwrap();

        sched.dist_inbox_sender().push(DistEvent::DemonitorPName {
            peer_node: erly_symbols::NodeName::parse("watcher@host").unwrap(),
            name: "mon_target".to_string(),
            ref_: ref_.clone(),
        });
        let _ = sched.run_one();
        sched
            .test_with_resident(&target, |process| {
                let rare = process.rare_opt().unwrap();
                assert!(!rare.monitors_in.contains_key(&ref_));
                assert!(!rare.name_monitors_in.contains_key(&ref_));
            })
            .unwrap();
        assert_eq!(
            sched
                .test_with_resident(&replacement, |process| process.inbox.signal_len())
                .unwrap(),
            0,
            "replacement owner must not receive the old monitor's demonitor"
        );
    }

    /// `apply_dist_events` with `DistEvent::DemonitorPName` for an unregistered
    /// name is a silent no-op (nothing to resolve, nothing to remove).
    #[test]
    fn apply_demonitor_p_name_unknown_name_is_noop() {
        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let ref_ = make_local_ref(&sched, 84);
        let count = sched.test_resident_count();
        sched.claim_test_resident_home();
        sched.dist_inbox_sender().push(DistEvent::DemonitorPName {
            peer_node: erly_symbols::NodeName::parse("watcher@host").unwrap(),
            name: "ghost_name".to_string(),
            ref_,
        });
        assert!(matches!(sched.run_one(), RunResult::Drained));
        assert_eq!(sched.test_resident_count(), count);
        assert_eq!(sched.kernel.residents.run_queue_observer().len(), 0);
        assert!(sched.dist_outbox().take_relationship_noprocs().is_empty());
    }

    /// `apply_dist_events` with `DistEvent::DemonitorP` removes the `monitors_in`
    /// entry from the live watched process through its ordered signal queue.
    #[test]
    fn apply_demonitor_p_live_target_removes_entry() {
        use dreamvm_process::SpawnOpts;
        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);
        sched
            .kernel
            .claim_resident_home()
            .expect("the direct distribution drain runs on its Store home");

        let watched = sched.test_admit_resident(SpawnOpts::default());
        let watcher = make_erl_pid_remote("watcher@host");
        let ref_ = make_local_ref(&sched, 64);

        let remote = DreamPid::external(watcher);
        sched.dist_inbox_sender().push(DistEvent::MonitorP {
            to: resident_pid(&sched, &watched),
            peer_node: erly_symbols::NodeName::parse("watcher@host").unwrap(),
            ref_: ref_.clone(),
            by: remote.clone(),
        });
        let _ = sched.run_one();
        sched
            .test_with_resident(&watched, |process| {
                assert_eq!(
                    process.rare_opt().unwrap().monitors_in.get(&ref_),
                    Some(&remote)
                );
            })
            .unwrap();

        sched.dist_inbox_sender().push(DistEvent::DemonitorP {
            to: resident_pid(&sched, &watched),
            ref_: ref_.clone(),
        });
        let _ = sched.run_one();

        assert!(
            sched
                .test_with_resident(&watched, |process| {
                    !process
                        .rare_opt()
                        .is_some_and(|r| r.monitors_in.contains_key(&ref_))
                })
                .unwrap_or(false),
            "DemonitorP must remove the monitors_in entry"
        );
    }

    /// `apply_dist_events` with `DistEvent::DemonitorP` to a dead pid is a
    /// silent no-op (nothing to remove, no panic).
    #[test]
    fn apply_demonitor_p_dead_target_is_noop() {
        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let dead = make_erl_pid_remote("nonode@nohost");
        let ref_ = make_local_ref(&sched, 7);

        let resident_count = sched.test_resident_count();
        sched.claim_test_resident_home();
        sched.dist_inbox_sender().push(DistEvent::DemonitorP {
            to: absent_local_pid(&sched, &dead),
            ref_,
        });
        assert!(matches!(sched.run_one(), RunResult::Drained));
        assert_eq!(sched.test_resident_count(), resident_count);
        assert_eq!(sched.kernel.residents.run_queue_observer().len(), 0);
        assert!(sched.dist_outbox().take_relationship_noprocs().is_empty());
    }

    #[test]
    fn direct_dist_monitor_routes_to_sibling_owner_via_directory() {
        let set = SchedulerSet::build(make_scheduler_with_atom_table(AtomTable::default()), 2);
        let mut schedulers = set.into_schedulers();
        let mut primary = schedulers.remove(0);
        let mut sibling = schedulers.remove(0);
        let target = spawn_waiting_pid(&mut sibling);
        let resident_target = resident_pid(&sibling, &target);
        let watcher = DreamPid::external(make_erl_pid_remote("watcher@host"));
        let ref_ = make_local_ref(&primary, 86);

        // Exercise the direct event arm rather than the initial dist-inbox
        // owner selection. The process directory remains authoritative.
        primary.io.dist_inbox_routes = None;
        primary.dist_inbox_sender().push(DistEvent::MonitorP {
            peer_node: erly_symbols::NodeName::parse("watcher@host").unwrap(),
            to: resident_target.clone(),
            ref_: ref_.clone(),
            by: watcher.clone(),
        });
        let _ = primary.run_one();
        assert!(
            sibling
                .test_with_resident(&target, |process| process
                    .rare_opt()
                    .is_some_and(|rare| rare.monitors_in.contains_key(&ref_)))
                .is_some_and(|present| !present),
            "the receiving scheduler cannot fold the sibling's monitor"
        );
        let _ = sibling.run_one();
        sibling
            .test_with_resident(&target, |process| {
                assert_eq!(
                    process.rare_opt().unwrap().monitors_in.get(&ref_),
                    Some(&watcher)
                );
            })
            .unwrap();
        assert!(
            primary.dist_outbox().take_relationship_noprocs().is_empty(),
            "a live sibling target must not produce noproc"
        );
    }

    #[test]
    fn direct_dist_monitor_dead_sibling_target_queues_remote_noproc() {
        let set = SchedulerSet::build(make_scheduler_with_atom_table(AtomTable::default()), 2);
        let mut schedulers = set.into_schedulers();
        let mut primary = schedulers.remove(0);
        let _sibling = schedulers.remove(0);
        let dead = absent_local_pid(&primary, &make_erl_pid_remote("nonode@nohost"));
        let watcher = DreamPid::external(make_erl_pid_remote("watcher@host"));
        let peer_node = erly_symbols::NodeName::parse("watcher@host").unwrap();
        let ref_ = make_local_ref(&primary, 93);

        primary.io.dist_inbox_routes = None;
        primary.dist_inbox_sender().push(DistEvent::MonitorP {
            peer_node: peer_node.clone(),
            to: dead.clone(),
            ref_: ref_.clone(),
            by: watcher.clone(),
        });
        let _ = primary.run_one();

        assert_eq!(
            primary.dist_outbox().take_relationship_noprocs(),
            vec![dreamvm_process::PendingDistRelationshipNoproc::Monitor {
                local: dead,
                watcher,
                ref_,
            }]
        );
    }

    #[test]
    fn direct_dist_monitor_closed_sibling_target_queues_remote_noproc() {
        let set = SchedulerSet::build(make_scheduler_with_atom_table(AtomTable::default()), 2);
        let mut schedulers = set.into_schedulers();
        let mut primary = schedulers.remove(0);
        let mut sibling = schedulers.remove(0);
        let target = spawn_waiting_pid(&mut sibling);
        let watcher = DreamPid::external(make_erl_pid_remote("watcher@host"));
        let peer_node = erly_symbols::NodeName::parse("watcher@host").unwrap();
        let ref_ = make_local_ref(&primary, 94);

        // Closing the original ingress requires the prepared terminal claim,
        // not only the process status of an otherwise empty resident.
        let selected = match sibling
            .kernel
            .select_resident_exit(&target, ExitReason::Normal)
            .expect("the original owner selects the terminal")
        {
            crate::process_kernel::ResidentTerminalStart::Ready(selected) => selected,
            _ => panic!("the waiting sibling selects one original terminal"),
        };
        let mut prepared = sibling
            .kernel
            .prepare_selected_resident_terminal(selected)
            .unwrap_or_else(|_| panic!("terminal admission uses the original owner"));
        for _ in 0..64 {
            if prepared.is_some() {
                break;
            }
            let due = sibling
                .kernel
                .pending_owner_exit_retry_deadline()
                .expect("the original terminal retains its due preparation");
            match sibling.kernel.drive_due_pending_owner_exit(due) {
                Some(crate::process_kernel::PendingSelectedOwnerExitDrive::Prepared(original)) => {
                    prepared = Some(original);
                }
                Some(
                    crate::process_kernel::PendingSelectedOwnerExitDrive::Deferred
                    | crate::process_kernel::PendingSelectedOwnerExitDrive::Reparked,
                ) => {}
                _ => panic!("the original close retains its preparation purpose"),
            }
        }
        let prepared = prepared.expect("original closing preparation settles before the race");
        // Retain the original closing claim across the admission race. Parking
        // it as due would let the shared lifecycle consumer finish it first.
        primary.io.dist_inbox_routes = None;
        primary.dist_inbox_sender().push(DistEvent::MonitorP {
            peer_node: peer_node.clone(),
            to: target.clone(),
            ref_: ref_.clone(),
            by: watcher.clone(),
        });
        settle_selected_dist_fixture_inputs(&mut primary);

        assert_eq!(
            primary.dist_outbox().take_relationship_noprocs(),
            vec![dreamvm_process::PendingDistRelationshipNoproc::Monitor {
                local: target.clone(),
                watcher,
                ref_,
            }]
        );
        assert_eq!(
            prepared.pid(),
            &target,
            "the original terminal claim owns the closing target"
        );
        assert!(
            sibling.test_with_resident(&target, |_| ()).is_none(),
            "ordinary observation cannot borrow a canonically closing body"
        );
        assert!(
            !sibling.kernel.resident_has_staged_ingress(&target),
            "refused producer admission installs no new arrival"
        );
        sibling.claim_test_resident_home();
        sibling.finish_prepared_selected_process_immediately(prepared);
    }

    #[test]
    fn direct_dist_monitor_unregistered_name_at_n2_queues_remote_noproc() {
        let set = SchedulerSet::build(make_scheduler_with_atom_table(AtomTable::default()), 2);
        let mut schedulers = set.into_schedulers();
        let mut primary = schedulers.remove(0);
        let _sibling = schedulers.remove(0);
        let name = primary.atom_table().intern("absent_server").unwrap();
        let watcher = DreamPid::external(make_erl_pid_remote("watcher@host"));
        let peer_node = erly_symbols::NodeName::parse("watcher@host").unwrap();
        let ref_ = make_local_ref(&primary, 95);

        assert_eq!(
            primary.test_with_resident_ops(|residents| residents.whereis_name(&name)),
            None
        );
        primary.io.dist_inbox_routes = None;
        primary.dist_inbox_sender().push(DistEvent::MonitorPName {
            peer_node: peer_node.clone(),
            name: "absent_server".to_string(),
            ref_: ref_.clone(),
            by: watcher.clone(),
        });
        let _ = primary.run_one();

        assert_eq!(
            primary.dist_outbox().take_relationship_noprocs(),
            vec![
                dreamvm_process::PendingDistRelationshipNoproc::MonitorName {
                    name: erly_symbols::Atom::known("absent_server"),
                    watcher,
                    ref_,
                }
            ]
        );
        assert!(
            primary.dist_outbox().take_name_monitor_binds().is_empty(),
            "an absent name cannot publish a monitor binding"
        );
    }

    #[test]
    fn direct_dist_link_routes_to_sibling_owner_via_directory() {
        let set = SchedulerSet::build(make_scheduler_with_atom_table(AtomTable::default()), 2);
        let mut schedulers = set.into_schedulers();
        let mut primary = schedulers.remove(0);
        let mut sibling = schedulers.remove(0);
        let target = spawn_waiting_pid(&mut sibling);
        let resident_target = resident_pid(&sibling, &target);
        let linker = DreamPid::external(make_erl_pid_remote("linker@host"));

        primary.io.dist_inbox_routes = None;
        primary.dist_inbox_sender().push(DistEvent::Link {
            to: resident_target.clone(),
            from: linker.clone(),
        });
        let _ = primary.run_one();
        assert_eq!(
            sibling.test_with_resident(&target, |process| process
                .selected_process_link_state(&linker)),
            Some((false, false)),
            "the receiving scheduler cannot fold the sibling's link"
        );
        let _ = sibling.run_one();
        assert_eq!(
            sibling.test_with_resident(&target, |process| process
                .selected_process_link_state(&linker)),
            Some((true, false))
        );
        assert!(
            primary.dist_outbox().take_relationship_noprocs().is_empty(),
            "a live sibling target must not produce noproc"
        );
    }

    #[test]
    fn direct_dist_demonitor_routes_to_sibling_owner_via_directory() {
        let set = SchedulerSet::build(make_scheduler_with_atom_table(AtomTable::default()), 2);
        let mut schedulers = set.into_schedulers();
        let mut primary = schedulers.remove(0);
        let mut sibling = schedulers.remove(0);
        let target = spawn_waiting_pid(&mut sibling);
        let resident_target = resident_pid(&sibling, &target);
        let ref_ = make_local_ref(&primary, 87);

        primary.io.dist_inbox_routes = None;
        let watcher = DreamPid::external(make_erl_pid_remote("watcher@host"));
        primary.dist_inbox_sender().push(DistEvent::MonitorP {
            peer_node: erly_symbols::NodeName::parse("watcher@host").unwrap(),
            to: resident_target.clone(),
            ref_: ref_.clone(),
            by: watcher.clone(),
        });
        let _ = primary.run_one();
        let _ = sibling.run_one();
        sibling
            .test_with_resident(&target, |process| {
                assert_eq!(
                    process.rare_opt().unwrap().monitors_in.get(&ref_),
                    Some(&watcher)
                );
            })
            .unwrap();
        primary.dist_inbox_sender().push(DistEvent::DemonitorP {
            to: resident_target.clone(),
            ref_: ref_.clone(),
        });
        let _ = primary.run_one();
        sibling
            .test_with_resident(&target, |process| {
                assert!(
                    process.rare_opt().unwrap().monitors_in.contains_key(&ref_),
                    "the original binding remains until its owner drains"
                );
            })
            .unwrap();
        let _ = sibling.run_one();
        sibling
            .test_with_resident(&target, |process| {
                assert!(!process.rare_opt().unwrap().monitors_in.contains_key(&ref_));
            })
            .unwrap();
    }

    /// Distribution monitor exits fold default and custom-tagged DOWN messages
    /// into the subscribed watcher's mailbox and wake its real scheduler task.
    #[test]
    fn apply_monitor_p_exit_live_target_pushes_down_signal() {
        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let watcher_pid = spawn_waiting_dist_beam(&mut sched);
        let watched = make_erl_pid_remote("remote@host");
        let watched_pid = DreamPid::external(watched.clone());
        let ref_ = make_local_ref(&sched, 77);
        let tagged_ref = make_local_ref(&sched, 78);
        let custom_tag = erly_symbols::Atom::known("custom_down");
        sched
            .test_with_resident_mut_preserving_membership(&watcher_pid, |process| {
                process
                    .try_reserve_selected_process_monitor_origin()
                    .unwrap();
                process.try_reserve_selected_monitor_tag().unwrap();
                process.commit_selected_process_monitor_origin(ref_.clone(), watched_pid.clone());
                process
                    .try_reserve_selected_process_monitor_origin()
                    .unwrap();
                process.commit_selected_process_monitor_origin(
                    tagged_ref.clone(),
                    watched_pid.clone(),
                );
                process.rare_mut().selected_monitor_tags.insert(
                    tagged_ref.clone(),
                    OwnedTerm::portable_atom(custom_tag.clone()),
                );
            })
            .unwrap();

        sched.dist_inbox_sender().push(DistEvent::MonitorPExit {
            recipient: dreamvm_resources::DistMonitorRecipient::Process(resident_pid(
                &sched,
                &watcher_pid,
            )),
            ref_: local_fixture_ref(&sched, &ref_),
            from: dreamvm_resources::DistMonitorObject::Pid(watched_pid.clone()),
            reason: dreamvm_resources::SelectedEtfExitReason::Normal,
        });
        sched.dist_inbox_sender().push(DistEvent::MonitorPExit {
            recipient: dreamvm_resources::DistMonitorRecipient::Process(resident_pid(
                &sched,
                &watcher_pid,
            )),
            ref_: local_fixture_ref(&sched, &tagged_ref),
            from: dreamvm_resources::DistMonitorObject::Pid(watched_pid.clone()),
            reason: dreamvm_resources::SelectedEtfExitReason::Normal,
        });
        settle_selected_dist_fixture_inputs(&mut sched);

        let down = sched
            .test_take_mailbox_message(&watcher_pid)
            .unwrap()
            .expect("the subscribed watcher receives DOWN");
        let tagged_down = sched
            .test_take_mailbox_message(&watcher_pid)
            .unwrap()
            .expect("the subscribed watcher receives custom-tagged DOWN");
        assert_eq!(
            vec![
                dreamvm_etf::owned_to_etf(down).unwrap(),
                dreamvm_etf::owned_to_etf(tagged_down).unwrap(),
            ],
            vec![
                erly_etf::Term::Tuple(vec![
                    erly_etf::Term::Atom(erly_symbols::Atom::known("DOWN")),
                    erly_etf::Term::Reference(ref_.to_erly()),
                    erly_etf::Term::Atom(erly_symbols::Atom::known("process")),
                    erly_etf::Term::Pid(watched_pid.to_erly()),
                    erly_etf::Term::Atom(erly_symbols::Atom::known("normal")),
                ]),
                erly_etf::Term::Tuple(vec![
                    erly_etf::Term::Atom(custom_tag),
                    erly_etf::Term::Reference(tagged_ref.to_erly()),
                    erly_etf::Term::Atom(erly_symbols::Atom::known("process")),
                    erly_etf::Term::Pid(watched_pid.to_erly()),
                    erly_etf::Term::Atom(erly_symbols::Atom::known("normal")),
                ]),
            ]
        );
        sched
            .test_with_resident(&watcher_pid, |process| {
                assert_eq!(process.status, dreamvm_process::ProcessStatus::Runnable);
                let rare = process.rare_opt().unwrap();
                assert!(!rare.monitors_out.contains_key(&ref_));
                assert!(!rare.monitors_out.contains_key(&tagged_ref));
                assert!(!rare.selected_monitor_tags.contains_key(&tagged_ref));
            })
            .unwrap();
        assert!(
            sched.has_runnable_work(),
            "the watcher remains scheduled after its bounded slice"
        );
        assert!(
            sched
                .test_take_mailbox_message(&watcher_pid)
                .unwrap()
                .is_none()
        );
    }

    /// `apply_dist_events` with `DistEvent::MonitorPExit` to a dead watcher
    /// is a silent no-op.
    #[test]
    fn apply_monitor_p_exit_dead_target_is_noop() {
        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let dead = make_erl_pid_remote("nonode@nohost");
        let watched = make_erl_pid_remote("remote@host");
        let ref_ = make_local_ref(&sched, 88);
        sched.dist_inbox_sender().push(DistEvent::MonitorPExit {
            recipient: dreamvm_resources::DistMonitorRecipient::Process(absent_local_pid(
                &sched, &dead,
            )),
            ref_: local_fixture_ref(&sched, &ref_),
            from: dreamvm_resources::DistMonitorObject::Pid(DreamPid::external(watched)),
            reason: dreamvm_resources::SelectedEtfExitReason::Normal,
        });
        assert!(matches!(sched.run_one(), RunResult::Drained));

        assert!(
            !sched.has_runnable_work(),
            "a dead watcher creates no runnable work"
        );
        assert_eq!(sched.kernel.residents.run_queue_observer().len(), 0);
    }

    #[test]
    fn apply_monitor_p_exit_channel_completes_exact_server_reason() {
        use std::sync::{Arc, Mutex};

        use dreamvm_process::CompletionSender;
        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);
        let ref_ = make_local_ref(&sched, 89);
        let watched = make_erl_pid_remote("remote@host");
        let reason = erly_etf::Term::Atom(erly_symbols::Atom::known("noproc"));
        let recipe = dreamvm_etf::SelectedEtfTermBuildRecipe::from_structurally_validated(
            &reason,
            sched.vm_identity_domain(),
            dreamvm_etf::SelectedEtfTermBuildLimits::new(16, 1024),
        )
        .expect("the exact channel reason compiles before ingress");
        let outcomes = Arc::new(Mutex::new(Vec::new()));
        let outcomes_w = Arc::clone(&outcomes);
        sched.test_insert_channel_alias(
            ref_.clone(),
            CompletionSender::new_monitored_owned(move |outcome| {
                outcomes_w.lock().expect("outcome lock").push(
                    outcome
                        .map(|value| dreamvm_etf::owned_to_etf(value).unwrap())
                        .map_err(|value| dreamvm_etf::owned_to_etf(value).unwrap()),
                )
            }),
        );

        sched.dist_inbox_sender().push(DistEvent::MonitorPExit {
            recipient: dreamvm_resources::DistMonitorRecipient::ChannelAlias,
            ref_: local_fixture_ref(&sched, &ref_),
            from: dreamvm_resources::DistMonitorObject::Pid(DreamPid::external(watched)),
            reason: dreamvm_resources::SelectedEtfExitReason::abnormal(recipe),
        });
        let _ = sched.run_one();

        assert_eq!(*outcomes.lock().expect("outcome lock"), vec![Err(reason)]);
        assert!(!sched.has_channel_alias(&ref_));
        sched.dist_inbox_sender().push(DistEvent::MonitorPExit {
            recipient: dreamvm_resources::DistMonitorRecipient::ChannelAlias,
            ref_: ref_.clone(),
            from: dreamvm_resources::DistMonitorObject::Pid(DreamPid::external(
                make_erl_pid_remote("remote@host"),
            )),
            reason: dreamvm_resources::SelectedEtfExitReason::Normal,
        });
        let _ = sched.run_one();
        assert_eq!(
            outcomes.lock().expect("outcome lock").len(),
            1,
            "a retired channel alias cannot complete its one-shot sender twice"
        );
        assert!(
            sched
                .dist_outbox()
                .take_off_vm_channel_demonitors()
                .is_empty(),
            "a terminal monitor exit must not send a redundant demonitor"
        );
    }

    #[test]
    fn driver_missing_peer_finishes_unestablished_remote_call() {
        use std::sync::{Arc, Mutex};

        use dreamvm_process::CompletionSender;

        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);
        let ref_ = make_local_ref(&sched, 90);
        let peer = "remote@host".parse::<erly_symbols::Atom>().expect("atom");
        let outcomes = Arc::new(Mutex::new(Vec::new()));
        let outcomes_w = Arc::clone(&outcomes);
        sched
            .eval_handle()
            .try_request_call(
                ref_.clone(),
                CompletionSender::new_monitored_owned(move |outcome| {
                    outcomes_w.lock().expect("outcome lock").push(
                        outcome
                            .map(|value| dreamvm_etf::owned_to_etf(value).unwrap())
                            .map_err(|value| dreamvm_etf::owned_to_etf(value).unwrap()),
                    )
                }),
                dreamvm_node_substrate::SendDest::RemotePid(DreamPid::external(ErlPid::new(
                    peer.clone(),
                    9,
                    0,
                    0,
                ))),
                selected_test_off_vm_call_source(90),
            )
            .expect("off-VM call enters the scheduler");
        settle_selected_dist_fixture_inputs(&mut sched);

        assert!(
            sched.has_channel_alias(&ref_),
            "the admitted call awaits connection establishment"
        );
        assert!(outcomes.lock().expect("outcome lock").is_empty());
        // The node driver's flush_pending_off_vm_remote_channel_monitors
        // consumes this exact request before reporting a missing connection.
        let queued = sched.dist_outbox().take_off_vm_channel_monitors();
        let [pending] = queued.as_slice() else {
            panic!("the original call must enqueue exactly one remote monitor");
        };
        assert_eq!(pending.ref_, ref_);
        assert_eq!(pending.target.node_atom(), peer);
        assert!(
            sched
                .dist_outbox()
                .complete_channel_alias_server_down_owned(
                    &pending.ref_,
                    OwnedTerm::portable_atom(erly_symbols::Atom::known("noconnection")),
                )
        );

        let noconnection = erly_etf::Term::Atom(erly_symbols::Atom::known("noconnection"));
        assert_eq!(
            *outcomes.lock().expect("outcome lock"),
            vec![Err(noconnection)]
        );
        assert!(!sched.has_channel_alias(&ref_));
        assert!(
            sched
                .dist_outbox()
                .take_off_vm_channel_monitors()
                .is_empty()
        );
    }

    /// A cross-scheduler `Monitor` whose target is already DEAD delivers an
    /// immediate `noproc` `Signal::Down` to the watcher.
    ///
    /// At N>1, `erlang:monitor(process, Pid)` for a dead pid homed on a sibling
    /// routes a `CrossSchedSignal::Monitor` to that sibling (the local fast path
    /// in `monitor_setup` only fires the immediate DOWN when the target is
    /// self-owned). The sibling finds the target absent (dead) and MUST fire the
    /// `{'DOWN', Ref, process, Pid, noproc}` OTP delivers for a dead target. A
    /// missing else-branch in the `Monitor` drain arm dropped this DOWN, which
    /// hung `Task.shutdown/2` (it `:erlang.monitor`s the just-exited async-diff
    /// task) and wedged Phoenix.Presence -- every `GenServer.call(Presence_shard,
    /// {:list, _})` timed out, breaking single-node LiveView Presence. This is
    /// the unit-level guard for that regression (the `liveview_wire` acceptance
    /// test is the end-to-end one).
    #[test]
    fn cross_sched_monitor_dead_target_delivers_noproc_down() {
        use dreamvm_resources::cross_sched::CrossSchedSignal;
        let mut sched = make_scheduler_with_atom_table(AtomTable::new(1_024));
        let watcher = spawn_waiting_dist_beam(&mut sched);
        let name = sched.atom_table().intern("dead_named_target").unwrap();
        let node = sched.test_with_resident_ops(|residents| residents.local_node());
        let node_index = sched.atom_table().intern(node.as_str()).unwrap();
        let noproc = sched.atom_table().intern("noproc").unwrap();
        let ref_ = make_local_ref(&sched, 91);
        let dead = absent_local_pid(&sched, &make_erl_pid_remote("nonode@nohost"));
        sched
            .test_with_resident_mut_preserving_membership(&watcher, |process| {
                process
                    .try_reserve_selected_process_monitor_origin()
                    .expect("the original watcher reserves its outgoing monitor");
                process.commit_selected_process_name_monitor_origin(
                    ref_.clone(),
                    name.clone(),
                    node_index.clone(),
                );
            })
            .expect("the watcher owns the monitor before target delivery");
        while sched.env.atom_table().len() < sched.env.atom_table().capacity() {
            let suffix = sched.env.atom_table().len();
            sched
                .env
                .atom_table()
                .intern(&format!("dead_name_monitor_cap_sentinel_{suffix}"))
                .expect("each remaining atom-table slot must be fillable");
        }

        sched
            .cross_sched_inbox_sender()
            .send(CrossSchedSignal::Monitor {
                target: dead,
                from: watcher.clone(),
                mref: ref_.clone(),
                registered_name: Some(name.clone()),
            });
        settle_selected_dist_fixture_inputs(&mut sched);
        let down = sched
            .test_take_mailbox_message(&watcher)
            .unwrap()
            .expect("the dead target publishes noproc DOWN");
        assert_eq!(
            dreamvm_etf::owned_to_etf(down).unwrap(),
            erly_etf::Term::Tuple(vec![
                erly_etf::Term::Atom(erly_symbols::Atom::known("DOWN")),
                erly_etf::Term::Reference(ref_.to_erly()),
                erly_etf::Term::Atom(erly_symbols::Atom::known("process")),
                erly_etf::Term::Tuple(vec![
                    erly_etf::Term::Atom(name.atom().clone()),
                    erly_etf::Term::Atom(node)
                ]),
                erly_etf::Term::Atom(noproc.atom().clone()),
            ])
        );
        assert_eq!(
            sched.test_with_resident(&watcher, |process| process.status.clone()),
            Some(dreamvm_process::ProcessStatus::Runnable)
        );
        assert!(
            sched.has_runnable_work(),
            "the watcher is queued after its bounded slice"
        );
        assert!(sched.test_take_mailbox_message(&watcher).unwrap().is_none());
        assert_eq!(
            sched.env.atom_table().len(),
            sched.env.atom_table().capacity(),
            "dead-target name projection cannot require new atom admission"
        );
    }
    /// A dead worker target monitored by a remote watcher must publish the
    /// relationship failure to the distribution coordinator. Routing a local
    /// `MonitorDown` cannot reach an off-node pid.
    #[test]
    fn cross_sched_monitor_dead_target_queues_remote_noproc_reply() {
        use dreamvm_process::PendingDistRelationshipNoproc;
        use dreamvm_resources::cross_sched::CrossSchedSignal;
        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let dead = make_erl_pid_remote("nonode@nohost");
        let watcher = make_erl_pid_remote("watcher@host");
        let ref_ = make_local_ref(&sched, 92);
        let dead_local = absent_local_pid(&sched, &dead);
        sched.claim_test_resident_home();
        sched
            .cross_sched_inbox_sender()
            .send(CrossSchedSignal::Monitor {
                target: dead_local.clone(),
                from: DreamPid::external(watcher.clone()),
                mref: ref_.clone(),
                registered_name: None,
            });
        settle_selected_dist_fixture_inputs(&mut sched);
        assert!(matches!(sched.run_one(), RunResult::Drained));

        assert_eq!(
            sched.dist_outbox().take_relationship_noprocs(),
            vec![PendingDistRelationshipNoproc::Monitor {
                local: dead_local,
                watcher: DreamPid::external(watcher),
                ref_: ref_.clone(),
            }]
        );
    }

    /// A distribution unlink with a nonzero id removes the live target's
    /// existing link while its exhausted receive remains parked.
    ///
    /// The connection generates `UNLINK_ID_ACK` before admitting this event.
    #[test]
    fn apply_unlink_live_target_pushes_signal() {
        use dreamvm_term::Pid as DreamPid;

        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let pid = spawn_waiting_dist_beam(&mut sched);
        let from = make_erl_pid_remote("remote@host");
        let remote = DreamPid::external(from);
        sched
            .test_with_resident_mut_preserving_membership(&pid, |process| {
                process.try_reserve_selected_process_link().unwrap();
                process.commit_selected_process_link(remote.clone());
                assert_eq!(process.selected_process_link_state(&remote), (true, false));
            })
            .unwrap();

        sched.dist_inbox_sender().push(DistEvent::Unlink {
            to: resident_pid(&sched, &pid),
            from: remote.clone(),
            id: 42,
        });
        settle_selected_dist_fixture_inputs(&mut sched);

        sched
            .test_with_resident(&pid, |process| {
                assert_eq!(process.selected_process_link_state(&remote), (false, false));
                assert_eq!(process.status, dreamvm_process::ProcessStatus::Waiting);
                assert_eq!(process.pending_message_len(), 0);
                assert!(!process.has_pending_signals());
                assert!(!process.has_staged_arrival());
            })
            .unwrap();
        assert!(!sched.has_runnable_work());
        assert_eq!(sched.kernel.residents.run_queue_observer().len(), 0);
    }

    /// `apply_dist_events` with `DistEvent::Unlink` to a dead pid is a silent
    /// no-op -- no signal pushed, no wakeup recorded.
    #[test]
    fn apply_unlink_dead_target_is_noop() {
        use dreamvm_term::Pid as DreamPid;

        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let dead = make_erl_pid_remote("nonode@nohost");
        let from = make_erl_pid_remote("remote@host");

        let count = sched.test_resident_count();
        sched.claim_test_resident_home();
        sched.dist_inbox_sender().push(DistEvent::Unlink {
            to: absent_local_pid(&sched, &dead),
            from: DreamPid::external(from),
            id: 7,
        });
        assert!(matches!(sched.run_one(), RunResult::Drained));

        assert_eq!(sched.test_resident_count(), count);
        assert_eq!(sched.kernel.residents.run_queue_observer().len(), 0);
        assert!(!sched.has_runnable_work());
    }

    /// `apply_dist_events` with `DistEvent::NodeUp` delivers `{nodeup, Node}`
    /// to every process whose `monitor_nodes_count` is non-zero.
    /// The node coordinator pushes `DistEvent::NodeUp` when a peer joins; the
    /// scheduler delivers subscriber messages at slot entry via
    /// `apply_nodeup_to_subscribers`.
    ///
    /// OTP: `net_kernel.erl::mark_nodeup_send`.
    #[test]
    fn apply_node_up_delivers_to_subscribers() {
        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let subscriber = sched.test_admit_resident(SpawnOpts::default());
        let unsubscribed = sched.test_admit_resident(SpawnOpts::default());
        sched
            .test_with_resident_mut_preserving_membership(&subscriber, |process| {
                process
                    .flags
                    .monitor_nodes
                    .push(dreamvm_process::MonitorNodesOpts::BARE);
            })
            .unwrap();
        sched.dist_inbox_sender().push(DistEvent::NodeUp {
            is_hidden: false,
            node: erly_symbols::NodeName::parse("peer@host").unwrap(),
            connection_id: None,
        });
        let _ = sched.run_one();
        let message = sched
            .test_take_mailbox_message(&subscriber)
            .unwrap()
            .expect("the subscriber receives nodeup");
        assert_eq!(
            dreamvm_etf::owned_to_etf(message).unwrap(),
            erly_etf::Term::Tuple(vec![
                erly_etf::Term::Atom(erly_symbols::Atom::known("nodeup")),
                erly_etf::Term::Atom(erly_symbols::Atom::known("peer@host")),
            ])
        );
        assert!(
            sched
                .test_take_mailbox_message(&subscriber)
                .unwrap()
                .is_none()
        );
        assert!(
            sched
                .test_take_mailbox_message(&unsubscribed)
                .unwrap()
                .is_none()
        );
    }
    /// The OS-signal drain fans `{notify, SigAtom}` out to native
    /// `Env::trap_signal` subscribers and services the watcher-arm request.
    #[test]
    fn empty_signal_poll_preserves_watcher_arms_and_concurrent_publication_order() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::{Duration, Instant};

        let mut scheduler = make_scheduler_with_atom_table(AtomTable::default());
        let subscriber = scheduler.test_admit_resident(SpawnOpts::default());
        scheduler.test_with_resident_ops(|residents| {
            residents.subscribe_signal(subscriber.clone(), "sigterm");
            residents.subscribe_signal(subscriber.clone(), "sigcont");
        });
        let inbox = Arc::clone(&scheduler.vm_registries().os_signal_inbox);
        assert!(inbox.has_pending_arms());
        scheduler.deliver_async_io_messages();
        assert!(
            !inbox.has_pending_arms(),
            "empty events do not skip watcher arms"
        );
        assert!(!inbox.has_pending());
        assert!(scheduler.io.pending_selected_os_signal.is_none());

        let published = AtomicBool::new(false);
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let inbox = &inbox;
            let published = &published;
            let start = &start;
            scope.spawn(move || {
                start.wait();
                for index in 0..32 {
                    inbox.push(if index % 2 == 0 { "sigterm" } else { "sigcont" });
                    std::thread::yield_now();
                }
                published.store(true, Ordering::Release);
            });
            start.wait();
            let deadline = Instant::now() + Duration::from_secs(3);
            while !published.load(Ordering::Acquire)
                || inbox.has_pending()
                || scheduler.io.pending_selected_os_signal.is_some()
            {
                assert!(
                    Instant::now() < deadline,
                    "periodic OS-signal drain deadline"
                );
                scheduler.deliver_async_io_messages();
                std::thread::yield_now();
            }
        });
        assert!(matches!(
            scheduler
                .kernel
                .drain_selected_resident_staging(&subscriber, None),
            crate::process_kernel::ResidentStagedDrainOutcome::Drained {
                retirement_incident: false
            }
        ));
        for index in 0..32 {
            let message = scheduler
                .test_take_mailbox_message(&subscriber)
                .unwrap()
                .unwrap();
            assert_eq!(
                dreamvm_etf::owned_to_etf(message).unwrap(),
                erly_etf::Term::Tuple(vec![
                    erly_etf::Term::Atom(erly_symbols::Atom::known("notify")),
                    erly_etf::Term::Atom(erly_symbols::Atom::known(if index % 2 == 0 {
                        "sigterm"
                    } else {
                        "sigcont"
                    })),
                ])
            );
        }
        assert!(
            scheduler
                .test_take_mailbox_message(&subscriber)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn signal_drain_fans_out_to_native_trap_signal_subscribers() {
        use dreamvm_process::SpawnOpts;
        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        // Arm a subscriber exactly as `Env::trap_signal(Sig::Winch)` does.
        let sub = sched.test_admit_resident(SpawnOpts::default());
        sched
            .test_with_resident_mut_preserving_membership(&sub, |process| {
                process
                    .flags
                    .arm_kernel(dreamvm_messaging::KernelMask::SIGNALS);
            })
            .unwrap();
        sched.test_with_resident_ops(|residents| {
            residents.subscribe_signal(sub.clone(), "sigwinch")
        });

        // The OS watcher would push the signal name; inject it and run the drain.
        sched.vm_registries().os_signal_inbox.push("sigwinch");
        drain_os_signal_queue(&mut sched);

        assert!(matches!(
            sched.kernel.drain_selected_resident_staging(&sub, None),
            crate::process_kernel::ResidentStagedDrainOutcome::Drained { .. }
        ));
        let message = sched
            .test_take_mailbox_message(&sub)
            .unwrap()
            .expect("the trap_signal subscriber receives its notification");
        assert_eq!(
            dreamvm_etf::owned_to_etf(message).unwrap(),
            erly_etf::Term::Tuple(vec![
                erly_etf::Term::Atom(erly_symbols::Atom::known("notify")),
                erly_etf::Term::Atom(erly_symbols::Atom::known("sigwinch")),
            ])
        );
        assert!(sched.test_take_mailbox_message(&sub).unwrap().is_none());
    }

    #[test]
    fn signal_delivery_isolated_across_alternating_and_recreated_vms() {
        use dreamvm_process::SpawnOpts;

        fn subscribe(scheduler: &mut Scheduler) -> DreamPid {
            let pid = scheduler.test_admit_resident(SpawnOpts::default());
            scheduler.test_with_resident_ops(|residents| {
                residents.subscribe_signal(pid.clone(), "sigwinch")
            });
            pid
        }

        fn message_count(scheduler: &mut Scheduler, pid: &DreamPid) -> usize {
            assert!(matches!(
                scheduler.kernel.drain_selected_resident_staging(pid, None),
                crate::process_kernel::ResidentStagedDrainOutcome::Drained { .. }
            ));
            scheduler
                .test_with_resident(pid, |process| process.inbox.message_len())
                .expect("subscriber remains live")
        }

        let mut vm_a = make_scheduler_with_atom_table(AtomTable::default());
        let mut vm_b = make_scheduler_with_atom_table(AtomTable::default());
        let a = subscribe(&mut vm_a);
        let b = subscribe(&mut vm_b);
        vm_a.vm_registries().os_signal_inbox.push("sigwinch");
        vm_b.vm_registries().os_signal_inbox.push("sigwinch");
        drain_os_signal_queue(&mut vm_a);
        drain_os_signal_queue(&mut vm_b);
        vm_a.vm_registries().os_signal_inbox.push("sigwinch");
        vm_b.vm_registries().os_signal_inbox.push("sigwinch");
        drain_os_signal_queue(&mut vm_b);
        drain_os_signal_queue(&mut vm_a);
        assert_eq!(message_count(&mut vm_a, &a), 2);
        assert_eq!(message_count(&mut vm_b, &b), 2);

        drop(vm_a);
        let mut vm_c = make_scheduler_with_atom_table(AtomTable::default());
        let c = subscribe(&mut vm_c);
        vm_b.vm_registries().os_signal_inbox.push("sigwinch");
        vm_c.vm_registries().os_signal_inbox.push("sigwinch");
        drain_os_signal_queue(&mut vm_c);
        drain_os_signal_queue(&mut vm_b);
        assert_eq!(message_count(&mut vm_c, &c), 1);
        assert_eq!(message_count(&mut vm_b, &b), 3);
    }

    #[test]
    fn signal_server_delivery_mode_is_owned_per_vm() {
        use dreamvm_process::SpawnOpts;

        fn install_server(scheduler: &mut Scheduler) -> DreamPid {
            let pid = scheduler.test_admit_resident(SpawnOpts::default());
            let name = scheduler
                .env
                .atom_table()
                .intern("erl_signal_server")
                .unwrap();
            scheduler
                .test_with_resident_ops(|residents| residents.register_name(name, pid.clone()))
                .unwrap();
            pid
        }

        let mut vm_a = make_scheduler_with_atom_table(AtomTable::default());
        let mut vm_b = make_scheduler_with_atom_table(AtomTable::default());
        let server_a = install_server(&mut vm_a);
        let server_b = install_server(&mut vm_b);
        vm_a.vm_registries()
            .os_signal_inbox
            .set_server_delivery("sigterm", true);
        vm_b.vm_registries()
            .os_signal_inbox
            .set_server_delivery("sigterm", false);

        vm_a.vm_registries().os_signal_inbox.push("sigterm");
        vm_b.vm_registries().os_signal_inbox.push("sigterm");
        drain_os_signal_queue(&mut vm_b);
        drain_os_signal_queue(&mut vm_a);
        assert!(matches!(
            vm_a.kernel.drain_selected_resident_staging(&server_a, None),
            crate::process_kernel::ResidentStagedDrainOutcome::Drained { .. }
        ));
        assert!(matches!(
            vm_b.kernel.drain_selected_resident_staging(&server_b, None),
            crate::process_kernel::ResidentStagedDrainOutcome::Drained { .. }
        ));
        assert_eq!(
            vm_a.test_with_resident(&server_a, |process| process.inbox.message_len())
                .unwrap(),
            1
        );
        assert_eq!(
            vm_b.test_with_resident(&server_b, |process| process.inbox.message_len())
                .unwrap(),
            0
        );
    }

    #[test]
    fn selected_signal_fanout_routes_to_a_sibling_in_event_order_after_wake_incidents() {
        use dreamvm_process::SpawnOpts;

        let set = SchedulerSet::build(make_scheduler_with_atom_table(AtomTable::default()), 2);
        let mut schedulers = set.into_schedulers();
        let mut sender = schedulers.remove(0);
        let mut receiver = schedulers.remove(0);
        let subscriber = receiver.test_admit_resident(SpawnOpts::default());
        receiver.test_with_resident_ops(|residents| {
            residents.subscribe_signal(subscriber.clone(), "sigterm");
            residents.subscribe_signal(subscriber.clone(), "sigcont");
        });
        sender
            .kernel
            .state_mut()
            .set_cross_sched_waker(Box::new(|_| panic!("injected OS-signal wake panic")));
        sender.vm_registries().os_signal_inbox.push("sigterm");
        sender.vm_registries().os_signal_inbox.push("sigcont");

        drain_os_signal_queue(&mut sender);
        // Both messages commit before their routed wake callbacks report the
        // injected incidents. A later drive must not replay either event.
        drain_os_signal_queue(&mut sender);
        settle_selected_dist_fixture_inputs(&mut receiver);
        assert!(
            !receiver.kernel.resident_has_staged_ingress(&subscriber),
            "the original accepted arrival settles before mailbox observation"
        );
        for signal in ["sigterm", "sigcont"] {
            let message = receiver
                .test_take_mailbox_message(&subscriber)
                .unwrap()
                .expect("the sibling subscriber receives each ordered notification");
            assert_eq!(
                dreamvm_etf::owned_to_etf(message).unwrap(),
                erly_etf::Term::Tuple(vec![
                    erly_etf::Term::Atom(erly_symbols::Atom::known("notify")),
                    erly_etf::Term::Atom(erly_symbols::Atom::known(signal)),
                ])
            );
        }
        assert!(
            receiver
                .test_take_mailbox_message(&subscriber)
                .unwrap()
                .is_none()
        );
        assert!(!sender.vm_registries().os_signal_inbox.has_pending());
        assert!(sender.io.pending_selected_os_signal.is_none());
    }

    #[test]
    fn terminating_a_native_subscriber_removes_its_signal_subscriptions() {
        use dreamvm_process::SpawnOpts;

        let mut scheduler = make_scheduler_with_atom_table(AtomTable::default());
        let subscriber = scheduler.test_admit_resident(SpawnOpts::default());
        scheduler.test_with_resident_ops(|residents| {
            residents.subscribe_signal(subscriber.clone(), "sigterm")
        });
        assert!(
            scheduler
                .vm_registries()
                .os_signal_inbox
                .has_native_subscribers("sigterm")
        );

        scheduler.terminate_process(&subscriber, ExitReason::Kill);

        assert!(
            !scheduler
                .vm_registries()
                .os_signal_inbox
                .has_native_subscribers("sigterm"),
            "a dead process must not keep a signal watcher armed"
        );
    }

    #[test]
    fn selected_signal_fanout_prunes_dead_native_targets_after_advancing() {
        use dreamvm_process::SpawnOpts;

        let mut scheduler = make_scheduler_with_atom_table(AtomTable::default());
        let subscriber = scheduler.test_admit_resident(SpawnOpts::default());
        scheduler.test_with_resident_ops(|residents| {
            residents.subscribe_signal(subscriber.clone(), "sigterm")
        });
        scheduler.terminate_process(&subscriber, ExitReason::Kill);
        scheduler.vm_registries().os_signal_inbox.push("sigterm");

        drain_os_signal_queue(&mut scheduler);

        assert!(
            !scheduler
                .vm_registries()
                .os_signal_inbox
                .has_native_subscribers("sigterm")
        );
        assert!(!scheduler.vm_registries().os_signal_inbox.has_pending());
    }

    #[test]
    fn dropping_a_signal_holder_releases_the_exact_suffix_to_a_sibling() {
        use dreamvm_process::SpawnOpts;

        let set = SchedulerSet::build(make_scheduler_with_atom_table(AtomTable::default()), 2);
        let mut schedulers = set.into_schedulers();
        let mut first = schedulers.remove(0);
        let mut survivor = schedulers.remove(0);
        let subscriber = survivor.test_admit_resident(SpawnOpts::default());
        survivor.test_with_resident_ops(|residents| {
            residents.subscribe_signal(subscriber.clone(), "sigterm")
        });
        first.vm_registries().os_signal_inbox.push("sigterm");

        // The first transition claims the VM-global front and retains Source.
        first.deliver_async_io_messages();
        assert!(first.io.pending_selected_os_signal.is_some());
        drop(first);

        drain_os_signal_queue(&mut survivor);
        assert!(matches!(
            survivor
                .kernel
                .drain_selected_resident_staging(&subscriber, None),
            crate::process_kernel::ResidentStagedDrainOutcome::Drained { .. }
        ));
        let message = survivor
            .test_take_mailbox_message(&subscriber)
            .unwrap()
            .expect("the surviving subscriber receives the retained notification");
        assert_eq!(
            dreamvm_etf::owned_to_etf(message).unwrap(),
            erly_etf::Term::Tuple(vec![
                erly_etf::Term::Atom(erly_symbols::Atom::known("notify")),
                erly_etf::Term::Atom(erly_symbols::Atom::known("sigterm")),
            ])
        );
        assert!(
            survivor
                .test_take_mailbox_message(&subscriber)
                .unwrap()
                .is_none()
        );
        assert!(!survivor.vm_registries().os_signal_inbox.has_pending());
    }

    #[test]
    fn sibling_schedulers_share_prepared_code_registry() {
        let primary = make_scheduler_with_atom_table(AtomTable::default());
        let sibling = primary.new_sibling(SchedulerId(2));

        assert!(Arc::ptr_eq(
            &primary.vm_registries().prepared_code,
            &sibling.vm_registries().prepared_code,
        ));
    }

    #[test]
    fn scheduler_components_receive_one_vm_identity_at_construction() {
        let mut primary = make_scheduler_with_atom_table(AtomTable::default());
        primary.io.port_table.set_max_ports(32_768);
        let sibling = primary.new_sibling(SchedulerId(2));
        assert_eq!(
            sibling.io.port_table.max_ports(),
            primary.io.port_table.max_ports()
        );
        let independent = make_scheduler_with_atom_table(AtomTable::default());

        let domain = primary.vm_identity_domain();
        assert!(domain.same_vm(primary.io.port_table.identity_domain()));
        assert!(primary.kernel.reply_scope().belongs_to(domain));
        assert!(domain.same_vm(primary.eval_handle().vm_identity_domain()));
        assert!(domain.same_vm(sibling.vm_identity_domain()));
        assert!(domain.same_vm(sibling.io.port_table.identity_domain()));
        assert!(sibling.kernel.reply_scope().belongs_to(domain));
        assert!(domain.same_vm(sibling.eval_handle().vm_identity_domain()));
        assert!(
            !domain.same_vm(independent.vm_identity_domain()),
            "independently constructed VMs must not alias at nonode@nohost/0"
        );
    }

    #[test]
    fn preexisting_sibling_handles_observe_one_complete_activation_snapshot() {
        let primary = make_scheduler_with_atom_table(AtomTable::default());
        let sibling = primary.new_sibling(SchedulerId(2));
        let primary_handle = primary.eval_handle();
        let sibling_handle = sibling.eval_handle();
        let primary_domain = primary.vm_identity_domain();
        let sibling_domain = sibling.vm_identity_domain();
        let primary_port_domain = primary.io.port_table.identity_domain();
        let sibling_port_domain = sibling.io.port_table.identity_domain();
        let primary_reply_scope = primary.kernel.reply_scope();
        let sibling_reply_scope = sibling.kernel.reply_scope();
        let existing_pid = primary.runtime_helper_pid.clone();
        let wire = VmWireIdentity::new(
            erly_symbols::NodeName::parse("activated@host").expect("valid node name"),
            41,
        );

        let incarnation = primary
            .vm_identity_domain()
            .begin_distribution_incarnation()
            .unwrap();
        let mut reservation =
            dreamvm_term::NodeIdentityReservation::exact(wire.node().clone(), wire.creation())
                .unwrap();
        primary
            .vm_identity_domain()
            .activate_distribution(&incarnation, &mut reservation)
            .unwrap();

        for (label, domain) in [
            (
                "primary retained handle",
                primary_handle.vm_identity_domain(),
            ),
            (
                "sibling retained handle",
                sibling_handle.vm_identity_domain(),
            ),
            ("primary process kernel", primary_domain),
            ("sibling process kernel", sibling_domain),
            ("primary port table", primary_port_domain),
            ("sibling port table", sibling_port_domain),
        ] {
            assert!(
                primary_domain.same_vm(domain),
                "{label} remains in the primary VM domain"
            );
            assert_eq!(
                domain.wire_identity(),
                wire,
                "{label} observes the exact complete activation snapshot"
            );
        }

        assert!(primary_reply_scope.belongs_to(primary_domain));
        assert!(sibling_reply_scope.belongs_to(primary_domain));
        assert_eq!(
            primary.vm_identity_domain().wire_identity().node().as_str(),
            wire.node().as_str()
        );
        assert_eq!(
            sibling.vm_identity_domain().wire_identity().node().as_str(),
            wire.node().as_str()
        );
        assert!(primary.is_alive(&existing_pid));
    }

    #[test]
    fn local_scheduler_drop_releases_nested_nonowner_fixations() {
        use dreamvm_ets::{
            ResidentEtsCreateOptions, ResidentEtsCreateRequest, ResidentEtsFixationTime,
            ResidentEtsTableLookup,
        };

        let mut primary = make_scheduler_with_atom_table(AtomTable::default());
        let mut sibling = primary.new_sibling(SchedulerId(2));
        let owner = primary.test_admit_resident(SpawnOpts::default());
        let fixer = sibling.test_admit_resident(SpawnOpts::default());
        let registry = Arc::clone(&primary.env.resident_ets_registry);
        let name = erly_symbols::Atom::known("local_teardown_fixation");
        let prepared = registry
            .prepare_create(ResidentEtsCreateRequest::new(
                name.clone(),
                owner.clone(),
                ResidentEtsCreateOptions {
                    named_table: true,
                    access: dreamvm_ets::AccessMode::Public,
                    ..ResidentEtsCreateOptions::default()
                },
            ))
            .unwrap_or_else(|_| panic!("the shared table creation is admitted"));
        let table = registry
            .commit_create(prepared)
            .unwrap_or_else(|_| panic!("the shared table creation commits"));
        let time = ResidentEtsFixationTime {
            monotonic: 7,
            timestamp: [0, 0, 7],
        };
        for _ in 0..2 {
            let mut request =
                registry.prepare_fixation(Arc::clone(&table), fixer.clone(), false, true, time);
            for _ in 0..400 {
                if registry.advance_fixation(&mut request, 64).unwrap() {
                    break;
                }
            }
            let displaced = registry.commit_fixation(&mut request, time).unwrap();
            if let Some(displaced) = displaced {
                drop(displaced);
            }
            request.retire().unwrap();
        }
        let mut before = table.prepare_fixation_observation().unwrap();
        assert!(before.advance(64).unwrap());
        assert_eq!(before.snapshot().unwrap().processes, vec![(fixer, 2)]);
        assert_eq!(before.snapshot().unwrap().total, 2);
        before.retire().unwrap();

        drop(sibling);

        assert!(primary.is_alive(&owner));
        let ResidentEtsTableLookup::Live(current) = registry.resolve_name(&name) else {
            panic!("the surviving owner's shared table remains registered")
        };
        assert!(Arc::ptr_eq(&current, &table));
        let mut after = table.prepare_fixation_observation().unwrap();
        assert!(after.advance(64).unwrap());
        let observation = after.snapshot().unwrap();
        assert_eq!(observation.total, 0);
        assert!(observation.processes.is_empty());
        assert_eq!(observation.time, None);
        after.retire().unwrap();
    }

    #[test]
    fn only_the_last_scheduler_drop_terminalizes_the_shared_domain() {
        let primary = make_scheduler_with_atom_table(AtomTable::default());
        let sibling = primary.new_sibling(SchedulerId(2));
        let retained = primary.vm_identity_domain().clone();
        let first = VmWireIdentity::new(
            erly_symbols::NodeName::parse("first@host").expect("valid node name"),
            41,
        );
        let second = VmWireIdentity::new(
            erly_symbols::NodeName::parse("second@host").expect("valid node name"),
            42,
        );

        let first_incarnation = retained.begin_distribution_incarnation().unwrap();
        let mut first_reservation =
            dreamvm_term::NodeIdentityReservation::exact(first.node().clone(), first.creation())
                .unwrap();
        retained
            .activate_distribution(&first_incarnation, &mut first_reservation)
            .unwrap();
        drop(primary);
        retained
            .finish_distribution_stop(first_incarnation)
            .unwrap();
        let second_incarnation = retained.begin_distribution_incarnation().unwrap();
        let mut second_reservation =
            dreamvm_term::NodeIdentityReservation::exact(second.node().clone(), second.creation())
                .unwrap();
        retained
            .activate_distribution(&second_incarnation, &mut second_reservation)
            .unwrap();

        drop(sibling);
        assert_eq!(retained.wire_identity(), second);
        assert!(matches!(
            retained.finish_distribution_stop(second_incarnation),
            Err(dreamvm_term::VmIdentityLifecycleError::Terminal)
        ));
    }

    #[test]
    fn sibling_schedulers_share_blocking_pool_accounting() {
        let primary = make_scheduler_with_atom_table(AtomTable::default());
        let sibling = primary.new_sibling(SchedulerId(2));

        assert!(Arc::ptr_eq(
            &primary.vm_registries().blocking_pool,
            &sibling.vm_registries().blocking_pool,
        ));
    }

    fn assert_selected_node_info_message(
        sched: &mut Scheduler,
        pid: &DreamPid,
        tag: &str,
        node: &str,
        info: erly_etf::Term,
    ) {
        let message = sched
            .test_take_mailbox_message(pid)
            .unwrap()
            .expect("the subscribed node notification arrives");
        let message = dreamvm_etf::owned_to_etf(message).unwrap();
        let erly_etf::Term::Tuple(fields) = &message else {
            panic!("the node notification is a tuple");
        };
        assert_eq!(fields.len(), 3);
        assert_eq!(
            fields[0],
            erly_etf::Term::Atom(erly_symbols::Atom::known(tag))
        );
        assert_eq!(
            fields[1],
            erly_etf::Term::Atom(erly_symbols::Atom::known(node))
        );
        match (&fields[2], &info) {
            (erly_etf::Term::Map(actual), erly_etf::Term::Map(expected)) => {
                assert_eq!(
                    actual.len(),
                    expected.len(),
                    "Info contains exactly the requested keys"
                );
                for pair in expected {
                    assert!(
                        actual.contains(pair),
                        "Info retains the exact key and value: {pair:?}"
                    );
                }
            }
            (actual, expected) => assert_eq!(actual, expected),
        }
    }

    /// A `monitor_nodes` MAP-option subscriber
    /// (`net_kernel:monitor_nodes(true, #{connection_id => true})`, which is
    /// what OTP 29's `global_name_server` uses) must receive a MAP-shaped
    /// nodeup Info `{nodeup, Node, #{connection_id => CId, node_type =>
    /// visible}}`, while a legacy LIST-option subscriber must still receive
    /// the proplist `{nodeup, Node, [{node_type, visible}]}`.
    ///
    /// This is the global-convergence shape proof. Before the fix, BOTH
    /// info-style subscribers received the proplist; `global.erl:1433` matches
    /// `{nodeup, Node, #{connection_id := CId}}` and rejects the proplist, so
    /// the cross-node name registry never synced. The connection_id value is
    /// threaded from `DistEvent::NodeUp { connection_id }`.
    ///
    /// OTP: `lib/kernel/src/net_kernel.erl::monitor_nodes/2`;
    /// `erts/emulator/beam/dist.c::send_nodes_mon_msgs`;
    /// `lib/kernel/src/global.erl:1433`.
    #[test]
    fn apply_node_up_map_subscriber_gets_map_info() {
        use dreamvm_process::{MonitorNodesOpts, NodeTypeOpt, SpawnOpts};

        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        // The global shape: `monitor_nodes(true, #{connection_id => true})`
        // -- with_info=1, with_map=1, with_conn_id=1, NO node_type. OTP
        // delivers `#{connection_id => CId}` with NO `node_type` key (the
        // emulator only adds `node_type` when the subscriber passed a
        // `node_type` option). OTP: `dist.c::send_nodes_mon_msgs`,
        // `net_kernel.erl::monitor_nodes/2`.
        let map_sub = sched.test_admit_resident(SpawnOpts::default());
        sched
            .test_with_resident_mut_preserving_membership(&map_sub, |process| {
                process.flags.monitor_nodes.push(MonitorNodesOpts {
                    info_map: true,
                    conn_id: true,
                    node_type: NodeTypeOpt::None,
                    reason: false,
                });
            })
            .unwrap();

        // A `monitor_nodes(true, #{node_type => all})` subscriber. OTP delivers
        // `#{node_type => visible}` with NO `connection_id` key.
        let nt_sub = sched.test_admit_resident(SpawnOpts::default());
        sched
            .test_with_resident_mut_preserving_membership(&nt_sub, |process| {
                process.flags.monitor_nodes.push(MonitorNodesOpts {
                    info_map: true,
                    conn_id: false,
                    node_type: NodeTypeOpt::All,
                    reason: false,
                });
            })
            .unwrap();

        // A legacy LIST subscriber `monitor_nodes(true, [connection_id])`. OTP
        // delivers the proplist `[{connection_id, CId}]`.
        let list_sub = sched.test_admit_resident(SpawnOpts::default());
        sched
            .test_with_resident_mut_preserving_membership(&list_sub, |process| {
                process.flags.monitor_nodes.push(MonitorNodesOpts {
                    info_map: false,
                    conn_id: true,
                    node_type: NodeTypeOpt::None,
                    reason: false,
                });
            })
            .unwrap();

        // An empty-options subscriber `monitor_nodes(true, #{})`: info_map set,
        // no other key. OTP delivers the EMPTY map `{nodeup, Node, #{}}`.
        let empty_sub = sched.test_admit_resident(SpawnOpts::default());
        sched
            .test_with_resident_mut_preserving_membership(&empty_sub, |process| {
                process.flags.monitor_nodes.push(MonitorNodesOpts {
                    info_map: true,
                    conn_id: false,
                    node_type: NodeTypeOpt::None,
                    reason: false,
                });
            })
            .unwrap();

        sched.dist_inbox_sender().push(DistEvent::NodeUp {
            is_hidden: false,
            node: erly_symbols::NodeName::parse("peer@host").unwrap(),
            connection_id: Some(42),
        });
        settle_selected_dist_fixture_inputs(&mut sched);

        let atom = |name| erly_etf::Term::Atom(erly_symbols::Atom::known(name));
        assert_selected_node_info_message(
            &mut sched,
            &map_sub,
            "nodeup",
            "peer@host",
            erly_etf::Term::Map(vec![(
                atom("connection_id"),
                erly_etf::Term::SmallInteger(42),
            )]),
        );
        assert_selected_node_info_message(
            &mut sched,
            &nt_sub,
            "nodeup",
            "peer@host",
            erly_etf::Term::Map(vec![(atom("node_type"), atom("visible"))]),
        );
        assert_selected_node_info_message(
            &mut sched,
            &empty_sub,
            "nodeup",
            "peer@host",
            erly_etf::Term::Map(vec![]),
        );
        assert_selected_node_info_message(
            &mut sched,
            &list_sub,
            "nodeup",
            "peer@host",
            erly_etf::Term::List {
                elements: vec![erly_etf::Term::Tuple(vec![
                    atom("connection_id"),
                    erly_etf::Term::SmallInteger(42),
                ])],
                tail: Box::new(erly_etf::Term::Nil),
            },
        );
        for pid in [&map_sub, &nt_sub, &empty_sub, &list_sub] {
            assert!(sched.test_take_mailbox_message(pid).unwrap().is_none());
        }
    }

    /// `monitor_nodes` `node_type` filtering + reporting for a HIDDEN peer.
    ///
    /// OTP's `send_nodes_mon_msgs` (`dist.c:6961-6979`) filters each
    /// subscription by the peer's actual visibility:
    ///   * a `node_type => visible` (or default-no-option) subscriber is NOT
    ///     notified for a hidden node;
    ///   * a `node_type => hidden` subscriber IS, and its Info reports
    ///     `node_type => hidden`;
    ///   * a `node_type => all` subscriber IS, and its Info reports the node's
    ///     ACTUAL type (`hidden`), not a hardcoded `visible`.
    ///
    /// Before this fix DREAM ignored the peer's visibility: every subscriber was
    /// notified and the reported `node_type` was always `visible`. A real
    /// divergence -- a `visible`-only subscriber would wrongly receive
    /// `{nodeup, HiddenNode, #{node_type => visible}}`.
    ///
    /// Differential oracle (OTP 29.0.5): a controller subscribes with
    /// `#{node_type => all, nodedown_reason => true}` and a HIDDEN peer joins
    /// (`erl -hidden` / a `peer` with no `?DFLAG_PUBLISHED`):
    ///   `{nodeup, Peer, #{node_type => hidden}}`
    ///   `{nodedown, Peer, #{node_type => hidden, nodedown_reason => connection_closed}}`
    ///
    /// OTP source: `erts/emulator/beam/dist.c::send_nodes_mon_msgs`
    /// (6961-6979 filter, 7021-7026 reported `type`).
    #[test]
    fn apply_node_up_down_hidden_peer_node_type_filter_and_report() {
        use dreamvm_process::{MonitorNodesOpts, NodeTypeOpt, SpawnOpts};

        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        // visible-only (the DEFAULT, no node_type option) -- must NOT see a
        // hidden node up/down.
        let visible_sub = sched.test_admit_resident(SpawnOpts::default());
        sched
            .test_with_resident_mut_preserving_membership(&visible_sub, |process| {
                process.flags.monitor_nodes.push(MonitorNodesOpts {
                    info_map: true,
                    conn_id: false,
                    node_type: NodeTypeOpt::Visible,
                    reason: false,
                });
            })
            .unwrap();

        // hidden-only -- must see the hidden node, Info reports `hidden`.
        let hidden_sub = sched.test_admit_resident(SpawnOpts::default());
        sched
            .test_with_resident_mut_preserving_membership(&hidden_sub, |process| {
                process.flags.monitor_nodes.push(MonitorNodesOpts {
                    info_map: true,
                    conn_id: false,
                    node_type: NodeTypeOpt::Hidden,
                    reason: false,
                });
            })
            .unwrap();

        // all -- must see the hidden node, Info reports the ACTUAL type `hidden`.
        let all_sub = sched.test_admit_resident(SpawnOpts::default());
        sched
            .test_with_resident_mut_preserving_membership(&all_sub, |process| {
                process.flags.monitor_nodes.push(MonitorNodesOpts {
                    info_map: true,
                    conn_id: false,
                    node_type: NodeTypeOpt::All,
                    reason: false,
                });
            })
            .unwrap();

        // A HIDDEN peer joins.
        sched.dist_inbox_sender().push(DistEvent::NodeUp {
            is_hidden: true,
            node: erly_symbols::NodeName::parse("hidden@host").unwrap(),
            connection_id: Some(7),
        });
        settle_selected_dist_fixture_inputs(&mut sched);

        assert!(
            sched
                .test_take_mailbox_message(&visible_sub)
                .unwrap()
                .is_none()
        );
        let hidden_info = erly_etf::Term::Map(vec![(
            erly_etf::Term::Atom(erly_symbols::Atom::known("node_type")),
            erly_etf::Term::Atom(erly_symbols::Atom::known("hidden")),
        )]);
        for pid in [&hidden_sub, &all_sub] {
            assert_selected_node_info_message(
                &mut sched,
                pid,
                "nodeup",
                "hidden@host",
                hidden_info.clone(),
            );
            assert!(sched.test_take_mailbox_message(pid).unwrap().is_none());
        }

        // Now the hidden peer goes down. Same filtering applies.
        sched.dist_inbox_sender().push(DistEvent::NodeDown {
            connection_epoch: None,
            is_hidden: true,
            node: erly_symbols::NodeName::parse("hidden@host").unwrap(),
            cause: dreamvm_resources::DistInboxNodeDownCause::ConnectionClosed,
            notify_node_observers: true,
            link_pairs: vec![],
            local_monitors: vec![],
        });
        settle_selected_dist_fixture_inputs(&mut sched);

        assert!(
            sched
                .test_take_mailbox_message(&visible_sub)
                .unwrap()
                .is_none()
        );
        for pid in [&hidden_sub, &all_sub] {
            assert_selected_node_info_message(
                &mut sched,
                pid,
                "nodedown",
                "hidden@host",
                hidden_info.clone(),
            );
            assert!(sched.test_take_mailbox_message(pid).unwrap().is_none());
        }
    }

    /// `monitor_nodes` `nodedown_reason` distinguishes a forced
    /// `erlang:disconnect_node/1` (`disconnect`) from a passive drop
    /// (`connection_closed`).
    ///
    /// OTP's `net_kernel.erl` (`m:net_kernel#nodedown_reasons`) reports
    /// `disconnect` -- "the connection was disconnected (forced from the current
    /// node)" -- when the local node calls `erlang:disconnect_node/1`, versus
    /// `connection_closed` when the peer closes / the socket drops. The
    /// `DreamNode::disconnect_and_fanout` path carries
    /// `DistInboxNodeDownCause::Disconnect`; every other nodedown carries
    /// `ConnectionClosed` / a tick cause. Both still deliver `noconnection` to
    /// links/monitors -- this `nodedown_reason` info-field is the ONLY observable
    /// that separates the two. This pins the mapping at the scheduler fan-out
    /// (the real resident Store plus real message synthesis, no VM mock).
    ///
    /// OTP source: `lib/kernel/src/net_kernel.erl` `disconnect_ctrlr`
    /// (`exit(Ctrlr, disconnect)`) + `m:net_kernel#nodedown_reasons`.
    #[test]
    fn nodedown_reason_disconnect_vs_connection_closed() {
        use dreamvm_process::{MonitorNodesOpts, NodeTypeOpt, SpawnOpts};

        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        // One subscriber with `#{node_type => all, nodedown_reason => true}` --
        // the shape that opts into the `nodedown_reason` Info key.
        let sub = sched.test_admit_resident(SpawnOpts::default());
        sched
            .test_with_resident_mut_preserving_membership(&sub, |process| {
                process.flags.monitor_nodes.push(MonitorNodesOpts {
                    info_map: true,
                    conn_id: false,
                    node_type: NodeTypeOpt::All,
                    reason: true,
                });
            })
            .unwrap();

        // Fire a FORCED disconnect first, then a PASSIVE drop. A monitor_nodes
        // subscriber sees every nodedown regardless of node, so the one mailbox
        // ends with two messages we can contrast directly.
        sched.dist_inbox_sender().push(DistEvent::NodeDown {
            connection_epoch: None,
            is_hidden: false,
            node: erly_symbols::NodeName::parse("forced@host").unwrap(),
            cause: dreamvm_resources::DistInboxNodeDownCause::Disconnect,
            notify_node_observers: true,
            link_pairs: vec![],
            local_monitors: vec![],
        });
        sched.dist_inbox_sender().push(DistEvent::NodeDown {
            connection_epoch: None,
            is_hidden: false,
            node: erly_symbols::NodeName::parse("dropped@host").unwrap(),
            cause: dreamvm_resources::DistInboxNodeDownCause::ConnectionClosed,
            notify_node_observers: true,
            link_pairs: vec![],
            local_monitors: vec![],
        });
        settle_selected_dist_fixture_inputs(&mut sched);

        let atom = |name| erly_etf::Term::Atom(erly_symbols::Atom::known(name));
        for (node, reason) in [
            ("forced@host", "disconnect"),
            ("dropped@host", "connection_closed"),
        ] {
            assert_selected_node_info_message(
                &mut sched,
                &sub,
                "nodedown",
                node,
                erly_etf::Term::Map(vec![
                    (atom("node_type"), atom("visible")),
                    (atom("nodedown_reason"), atom(reason)),
                ]),
            );
        }
        assert!(sched.test_take_mailbox_message(&sub).unwrap().is_none());
    }

    /// A SINGLE process holding TWO DISTINCT `monitor_nodes` subscriptions must
    /// receive TWO distinct nodeup messages -- one per subscription -- on a
    /// single nodeup event. This is the case the prior aggregate-counter model
    /// could not represent: with `#{connection_id => true}` AND
    /// `#{node_type => all}` live on one process, the counters recorded
    /// `with_conn_id=1, with_node_type=1, with_map=2` and could not tell that
    /// from one subscription wanting BOTH keys. It would have mis-delivered
    /// (e.g. one `#{connection_id, node_type}` + one `#{}`), diverging from OTP.
    ///
    /// OTP delivers one message per live nodes-monitor, each carrying ONLY its
    /// own subscription's keys. Verified differentially against OTP 29.0.5
    /// (`escript` with two `net_kernel:monitor_nodes/2` subscriptions on `self()`
    /// plus one node event -> two messages: `#{connection_id => CId}` then
    /// `#{node_type => visible}`).
    ///
    /// OTP source: `erts/emulator/beam/dist.c::send_nodes_mon_msgs` (the
    /// per-monitor `erts_monitor_list_foreach` emit loop).
    #[test]
    fn apply_node_up_one_process_two_distinct_subscriptions_gets_two_messages() {
        use dreamvm_process::{MonitorNodesOpts, NodeTypeOpt, SpawnOpts};

        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        // One process, two DISTINCT map subscriptions: connection_id-only and
        // node_type-only. Subscription order is conn_id first, then node_type.
        let sub = sched.test_admit_resident(SpawnOpts::default());
        sched
            .test_with_resident_mut_preserving_membership(&sub, |process| {
                let flags = &mut process.flags;
                flags.monitor_nodes.push(MonitorNodesOpts {
                    info_map: true,
                    conn_id: true,
                    node_type: NodeTypeOpt::None,
                    reason: false,
                });
                flags.monitor_nodes.push(MonitorNodesOpts {
                    info_map: true,
                    conn_id: false,
                    node_type: NodeTypeOpt::All,
                    reason: false,
                });
            })
            .unwrap();

        sched.dist_inbox_sender().push(DistEvent::NodeUp {
            is_hidden: false,
            node: erly_symbols::NodeName::parse("peer@host").unwrap(),
            connection_id: Some(42),
        });
        settle_selected_dist_fixture_inputs(&mut sched);

        let atom = |name| erly_etf::Term::Atom(erly_symbols::Atom::known(name));
        assert_selected_node_info_message(
            &mut sched,
            &sub,
            "nodeup",
            "peer@host",
            erly_etf::Term::Map(vec![(
                atom("connection_id"),
                erly_etf::Term::SmallInteger(42),
            )]),
        );
        assert_selected_node_info_message(
            &mut sched,
            &sub,
            "nodeup",
            "peer@host",
            erly_etf::Term::Map(vec![(atom("node_type"), atom("visible"))]),
        );
        assert!(sched.test_take_mailbox_message(&sub).unwrap().is_none());
    }

    /// `apply_dist_events` with `DistEvent::NodeDown` synthesizes EXIT signals
    /// for linked pids, DOWN signals for local-origin monitors, and
    /// `{nodedown, Node}` for monitor_nodes subscribers.
    ///
    /// Chunk-3b wiring: the node coordinator pushes `DistEvent::NodeDown` when
    /// a peer drops; the scheduler delivers all three categories at slot entry
    /// via `apply_nodedown_to_table`. This replaces the old no-op arm and the
    /// deleted `DreamNode::nodedown_fanout` + `deliver_nodedown_to_subscribers`.
    ///
    /// OTP: `erts/emulator/beam/dist.c::erts_do_net_exits`.
    #[test]
    fn apply_node_down_delivers_signals_and_subscriber_messages() {
        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let linker = sched.test_admit_resident(SpawnOpts::default());
        let watcher = sched.test_admit_resident(SpawnOpts::default());
        let subscriber = sched.test_admit_resident(SpawnOpts::default());
        let remote = DreamPid::external(make_erl_pid_remote("gone@host"));
        let monitor_ref = make_local_ref(&sched, 202);
        sched
            .test_with_resident_mut_preserving_membership(&subscriber, |process| {
                process
                    .flags
                    .monitor_nodes
                    .push(dreamvm_process::MonitorNodesOpts::BARE);
            })
            .unwrap();
        sched
            .test_with_resident_mut_preserving_membership(&linker, |process| {
                process.flags.trap_exit = true;
                process.try_reserve_selected_process_link().unwrap();
                process.commit_selected_process_link(remote.clone());
            })
            .unwrap();
        sched
            .test_with_resident_mut_preserving_membership(&watcher, |process| {
                process
                    .try_reserve_selected_process_monitor_origin()
                    .unwrap();
                process.commit_selected_process_monitor_origin(monitor_ref.clone(), remote.clone());
            })
            .unwrap();
        sched.dist_inbox_sender().push(DistEvent::NodeDown {
            connection_epoch: None,
            is_hidden: false,
            node: erly_symbols::NodeName::parse("gone@host").unwrap(),
            cause: dreamvm_resources::DistInboxNodeDownCause::ConnectionClosed,
            notify_node_observers: true,
            link_pairs: vec![(linker.clone(), remote.clone())],
            local_monitors: vec![(
                dreamvm_resources::DistMonitorRecipient::Process(watcher.clone()),
                monitor_ref.clone(),
                dreamvm_resources::DistMonitorObject::Pid(remote.clone()),
            )],
        });
        settle_selected_dist_fixture_inputs(&mut sched);
        let reason = erly_etf::Term::Atom(erly_symbols::Atom::known("noconnection"));
        let exit = sched
            .test_take_mailbox_message(&linker)
            .unwrap()
            .expect("the linked peer receives EXIT");
        assert_eq!(
            dreamvm_etf::owned_to_etf(exit).unwrap(),
            erly_etf::Term::Tuple(vec![
                erly_etf::Term::Atom(erly_symbols::Atom::known("EXIT")),
                erly_etf::Term::Pid(remote.to_erly()),
                reason.clone(),
            ])
        );
        let down = sched
            .test_take_mailbox_message(&watcher)
            .unwrap()
            .expect("the monitor receives DOWN");
        assert_eq!(
            dreamvm_etf::owned_to_etf(down).unwrap(),
            erly_etf::Term::Tuple(vec![
                erly_etf::Term::Atom(erly_symbols::Atom::known("DOWN")),
                erly_etf::Term::Reference(monitor_ref.to_erly()),
                erly_etf::Term::Atom(erly_symbols::Atom::known("process")),
                erly_etf::Term::Pid(remote.to_erly()),
                reason,
            ])
        );
        let notification = sched
            .test_take_mailbox_message(&subscriber)
            .unwrap()
            .expect("the subscriber receives nodedown");
        assert_eq!(
            dreamvm_etf::owned_to_etf(notification).unwrap(),
            erly_etf::Term::Tuple(vec![
                erly_etf::Term::Atom(erly_symbols::Atom::known("nodedown")),
                erly_etf::Term::Atom(erly_symbols::Atom::known("gone@host")),
            ])
        );
        for pid in [&linker, &watcher, &subscriber] {
            assert!(
                sched.test_take_mailbox_message(pid).unwrap().is_none(),
                "each subscription completes once"
            );
        }
        assert_eq!(
            sched.test_with_resident(&linker, |process| process
                .selected_process_link_state(&remote)),
            Some((false, false))
        );
        sched
            .test_with_resident(&watcher, |process| {
                assert!(
                    !process
                        .rare_opt()
                        .unwrap()
                        .monitors_out
                        .contains_key(&monitor_ref)
                );
            })
            .unwrap();
    }

    /// An ordinary close retains only the relationships of its original
    /// connection. A later connection may close before the scheduler reaches
    /// the first node-down FIFO head, even when both use the same node name and
    /// Erlang creation. OTP `erts_do_net_exits` walks the dying connection's
    /// relationship tables, not every current relationship for that name.
    #[test]
    fn ordinary_nodedown_does_not_retire_later_connection_relationships() {
        use dreamvm_term::VmNodeVisibility;

        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let node = erly_symbols::NodeName::parse("reconnected@host").unwrap();
        let domain = sched.vm_identity_domain().clone();
        let old_remote = DreamPid::external(ErlPid::new(node.as_atom().clone(), 100_001, 0, 39));
        let later_remote = DreamPid::external(ErlPid::new(node.as_atom().clone(), 100_002, 0, 39));
        let old_linker = sched.test_admit_resident(SpawnOpts::default());
        let old_watcher = sched.test_admit_resident(SpawnOpts::default());
        let later_linker = sched.test_admit_resident(SpawnOpts::default());
        let later_watcher = sched.test_admit_resident(SpawnOpts::default());
        let old_ref = make_local_ref(&sched, 301);
        let later_ref = make_local_ref(&sched, 302);

        let old_connection = domain
            .prepare_node_entry(node.as_atom().clone())
            .unwrap()
            .commit_pending()
            .publish_connection(39, VmNodeVisibility::Visible)
            .unwrap();
        let old_epoch = old_connection.epoch();
        sched
            .test_with_resident_mut_preserving_membership(&old_linker, |process| {
                process.flags.trap_exit = true;
                process.try_reserve_selected_process_link().unwrap();
                process.commit_selected_process_link(old_remote.clone());
            })
            .unwrap();
        sched
            .test_with_resident_mut_preserving_membership(&old_watcher, |process| {
                process
                    .try_reserve_selected_process_monitor_origin()
                    .unwrap();
                process.commit_selected_process_monitor_origin(old_ref.clone(), old_remote.clone());
            })
            .unwrap();

        // Source publication precedes every later relationship admission.
        sched.dist_inbox_sender().push(DistEvent::NodeDown {
            connection_epoch: Some(old_epoch.clone()),
            is_hidden: false,
            node: node.clone(),
            cause: dreamvm_resources::DistInboxNodeDownCause::ConnectionClosed,
            notify_node_observers: true,
            link_pairs: vec![(old_linker.clone(), old_remote.clone())],
            local_monitors: vec![(
                dreamvm_resources::DistMonitorRecipient::Process(old_watcher.clone()),
                old_ref.clone(),
                dreamvm_resources::DistMonitorObject::Pid(old_remote.clone()),
            )],
        });
        drop(old_connection);

        let later_connection = domain
            .prepare_node_entry(node.as_atom().clone())
            .unwrap()
            .commit_pending()
            .publish_connection(39, VmNodeVisibility::Visible)
            .unwrap();
        let later_epoch = later_connection.epoch();
        assert_ne!(old_epoch, later_epoch);
        sched
            .test_with_resident_mut_preserving_membership(&later_linker, |process| {
                process.flags.trap_exit = true;
                process.try_reserve_selected_process_link().unwrap();
                process.commit_selected_process_link(later_remote.clone());
            })
            .unwrap();
        sched
            .test_with_resident_mut_preserving_membership(&later_watcher, |process| {
                process
                    .try_reserve_selected_process_monitor_origin()
                    .unwrap();
                process.commit_selected_process_monitor_origin(
                    later_ref.clone(),
                    later_remote.clone(),
                );
            })
            .unwrap();
        sched.dist_inbox_sender().push(DistEvent::NodeDown {
            connection_epoch: Some(later_epoch.clone()),
            is_hidden: false,
            node: node.clone(),
            cause: dreamvm_resources::DistInboxNodeDownCause::ConnectionClosed,
            notify_node_observers: true,
            link_pairs: vec![(later_linker.clone(), later_remote.clone())],
            local_monitors: vec![(
                dreamvm_resources::DistMonitorRecipient::Process(later_watcher.clone()),
                later_ref.clone(),
                dreamvm_resources::DistMonitorObject::Pid(later_remote.clone()),
            )],
        });
        drop(later_connection);
        assert_eq!(domain.connected_node_epoch(node.as_atom()), None);

        // Each run_one withdraws at most one FIFO head. Stop after the old
        // head completes, before the later head is admitted for settlement.
        let mut old_head_completed = false;
        for _ in 0..32 {
            let _ = sched.run_one();
            assert_eq!(
                sched.test_with_resident(&later_linker, |process| {
                    process.selected_process_link_state(&later_remote)
                }),
                Some((true, false)),
                "old node-down retired a later connection's link"
            );
            sched
                .test_with_resident(&later_watcher, |process| {
                    assert!(
                        process
                            .rare_opt()
                            .unwrap()
                            .monitors_out
                            .contains_key(&later_ref)
                    );
                })
                .unwrap();
            assert!(
                sched
                    .test_take_mailbox_message(&later_linker)
                    .unwrap()
                    .is_none()
            );
            assert!(
                sched
                    .test_take_mailbox_message(&later_watcher)
                    .unwrap()
                    .is_none()
            );
            if sched.io.pending_selected_nodedown.is_none() {
                let next = sched
                    .io
                    .dist_inbox_rx
                    .take_front()
                    .expect("later close stays queued");
                assert!(matches!(
                    &next,
                    DistEvent::NodeDown {
                        connection_epoch: Some(epoch),
                        ..
                    } if epoch == &later_epoch
                ));
                sched.io.dist_inbox_rx.restore_front(next);
                old_head_completed = true;
                break;
            }
        }
        assert!(
            old_head_completed,
            "old node-down did not finish its bounded fan-out"
        );
        let old_exit = sched
            .test_take_mailbox_message(&old_linker)
            .unwrap()
            .unwrap();
        let old_down = sched
            .test_take_mailbox_message(&old_watcher)
            .unwrap()
            .unwrap();
        assert!(
            matches!(dreamvm_etf::owned_to_etf(old_exit).unwrap(), erly_etf::Term::Tuple(ref fields) if fields == &vec![
                erly_etf::Term::Atom(erly_symbols::Atom::known("EXIT")),
                erly_etf::Term::Pid(old_remote.to_erly()),
                erly_etf::Term::Atom(erly_symbols::Atom::known("noconnection")),
            ])
        );
        assert!(
            matches!(dreamvm_etf::owned_to_etf(old_down).unwrap(), erly_etf::Term::Tuple(ref fields) if fields == &vec![
                erly_etf::Term::Atom(erly_symbols::Atom::known("DOWN")),
                erly_etf::Term::Reference(old_ref.to_erly()),
                erly_etf::Term::Atom(erly_symbols::Atom::known("process")),
                erly_etf::Term::Pid(old_remote.to_erly()),
                erly_etf::Term::Atom(erly_symbols::Atom::known("noconnection")),
            ])
        );

        settle_selected_dist_fixture_inputs(&mut sched);
        let later_exit = sched
            .test_take_mailbox_message(&later_linker)
            .unwrap()
            .unwrap();
        let later_down = sched
            .test_take_mailbox_message(&later_watcher)
            .unwrap()
            .unwrap();
        assert!(
            matches!(dreamvm_etf::owned_to_etf(later_exit).unwrap(), erly_etf::Term::Tuple(ref fields) if fields == &vec![
                erly_etf::Term::Atom(erly_symbols::Atom::known("EXIT")),
                erly_etf::Term::Pid(later_remote.to_erly()),
                erly_etf::Term::Atom(erly_symbols::Atom::known("noconnection")),
            ])
        );
        assert!(
            matches!(dreamvm_etf::owned_to_etf(later_down).unwrap(), erly_etf::Term::Tuple(ref fields) if fields == &vec![
                erly_etf::Term::Atom(erly_symbols::Atom::known("DOWN")),
                erly_etf::Term::Reference(later_ref.to_erly()),
                erly_etf::Term::Atom(erly_symbols::Atom::known("process")),
                erly_etf::Term::Pid(later_remote.to_erly()),
                erly_etf::Term::Atom(erly_symbols::Atom::known("noconnection")),
            ])
        );
        assert!(
            sched
                .test_take_mailbox_message(&old_linker)
                .unwrap()
                .is_none()
        );
        assert!(
            sched
                .test_take_mailbox_message(&old_watcher)
                .unwrap()
                .is_none()
        );
        assert!(
            sched
                .test_take_mailbox_message(&later_linker)
                .unwrap()
                .is_none()
        );
        assert!(
            sched
                .test_take_mailbox_message(&later_watcher)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn replacement_cleanup_retires_monitors_without_notifying_node_observers() {
        use std::sync::{Arc, Mutex};
        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let watcher = sched.test_admit_resident(SpawnOpts::default());
        let subscriber = sched.test_admit_resident(SpawnOpts::default());
        sched
            .test_with_resident_mut_preserving_membership(&subscriber, |process| {
                process
                    .flags
                    .monitor_nodes
                    .push(dreamvm_process::MonitorNodesOpts::BARE);
            })
            .unwrap();
        let remote = DreamPid::external(make_erl_pid_remote("peer@host"));
        let process_ref = make_local_ref(&sched, 203);
        let channel_ref = make_local_ref(&sched, 204);
        sched
            .test_with_resident_mut_preserving_membership(&watcher, |process| {
                process
                    .try_reserve_selected_process_monitor_origin()
                    .unwrap();
                process.commit_selected_process_monitor_origin(process_ref.clone(), remote.clone());
            })
            .unwrap();
        let outcomes = Arc::new(Mutex::new(Vec::new()));
        let outcomes_w = Arc::clone(&outcomes);
        sched
            .eval_handle()
            .try_request_call(
                channel_ref.clone(),
                dreamvm_process::CompletionSender::new_monitored_owned(move |outcome| {
                    outcomes_w.lock().expect("outcome lock").push(
                        outcome
                            .map(|value| dreamvm_etf::owned_to_etf(value).unwrap())
                            .map_err(|value| dreamvm_etf::owned_to_etf(value).unwrap()),
                    )
                }),
                dreamvm_node_substrate::SendDest::RemotePid(remote.clone()),
                selected_test_off_vm_call_source(1),
            )
            .expect("the off-VM call enters selected ingress");
        // The original call crosses ingress, sealing, build, and publication.
        let mut monitors = Vec::new();
        for _ in 0..16 {
            let _ = sched.run_one();
            monitors = sched.dist_outbox().take_off_vm_channel_monitors();
            if !monitors.is_empty() {
                break;
            }
        }
        assert_eq!(monitors.len(), 1);
        let call = monitors.pop().unwrap();
        assert_eq!(call.ref_, channel_ref);
        assert!(sched.dist_outbox().establish_off_vm_channel_monitor(&call));
        let dreamvm_process::OffVmRemoteAction::Call { payload, admission } = call.action else {
            panic!("the selected call retains its request admission");
        };
        sched
            .dist_outbox()
            .commit_off_vm_channel_call(admission, payload);

        sched.dist_inbox_sender().push(DistEvent::NodeDown {
            connection_epoch: None,
            node: erly_symbols::NodeName::parse("peer@host").unwrap(),
            cause: dreamvm_resources::DistInboxNodeDownCause::ConnectionClosed,
            is_hidden: false,
            notify_node_observers: false,
            link_pairs: vec![],
            local_monitors: vec![
                (
                    dreamvm_resources::DistMonitorRecipient::Process(watcher.clone()),
                    process_ref.clone(),
                    dreamvm_resources::DistMonitorObject::Pid(remote.clone()),
                ),
                (
                    dreamvm_resources::DistMonitorRecipient::ChannelAlias,
                    channel_ref.clone(),
                    dreamvm_resources::DistMonitorObject::Pid(remote.clone()),
                ),
            ],
        });
        let _ = sched.run_one();
        let down = sched
            .test_take_mailbox_message(&watcher)
            .unwrap()
            .expect("the process monitor receives DOWN");
        assert_eq!(
            dreamvm_etf::owned_to_etf(down).unwrap(),
            erly_etf::Term::Tuple(vec![
                erly_etf::Term::Atom(erly_symbols::Atom::known("DOWN")),
                erly_etf::Term::Reference(process_ref.to_erly()),
                erly_etf::Term::Atom(erly_symbols::Atom::known("process")),
                erly_etf::Term::Pid(remote.to_erly()),
                erly_etf::Term::Atom(erly_symbols::Atom::known("noconnection")),
            ])
        );
        // NodeDown retains one original relationship per bounded handoff.
        // The channel alias follows the already delivered process monitor.
        for _ in 0..16 {
            if !outcomes.lock().expect("outcome lock").is_empty() {
                break;
            }
            let _ = sched.run_one();
        }
        assert_eq!(
            *outcomes.lock().expect("outcome lock"),
            vec![Err(erly_etf::Term::Atom(erly_symbols::Atom::known(
                "noconnection"
            )))]
        );
        assert!(!sched.has_channel_alias(&channel_ref));
        assert!(sched.test_take_mailbox_message(&watcher).unwrap().is_none());
        assert!(
            sched
                .test_take_mailbox_message(&subscriber)
                .unwrap()
                .is_none(),
            "connection replacement must not look like an observable nodedown"
        );
        assert!(
            sched
                .dist_outbox()
                .take_off_vm_channel_demonitors()
                .is_empty(),
            "terminal cleanup does not emit a demonitor"
        );
    }
    // -----------------------------------------------------------------------
    // drain_dist_inbox tests (task #5 chunk 3)
    // -----------------------------------------------------------------------

    /// A `DistEvent::Send` pushed onto the scheduler's inbox sender arrives in
    /// the target's mailbox after one `run_one` call.
    ///
    /// The scheduler exposes a `dist_inbox_sender()`, the caller pushes a
    /// `DistEvent::Send`, and `run_one` drains the inbox at slot entry and
    /// delivers the message without exposing resident mutation authority.
    ///
    /// The process has no runnable task (it was admitted as a parked resident,
    /// not via `Scheduler::spawn`), so `run_one` returns
    /// `Drained` after the drain step.  That is intentional: the test asserts
    /// only that the drain ran, not that the process was scheduled.
    #[test]
    fn dist_inbox_drain_delivers_send_via_run_one() {
        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        // Admit a parked resident and set it Waiting.
        let pid = spawn_waiting_pid(&mut sched);
        let dream_pid = resident_pid(&sched, &pid);

        // Obtain the inbox sender without borrowing resident authority.
        let tx = sched.dist_inbox_sender();

        // Push through the same inbox sender used by distribution ingress.
        tx.push(DistEvent::Send {
            to: dream_pid,
            message: selected_dist_test_message(&sched, 99),
        });

        // One run_one call: drain_dist_inbox fires at slot entry, delivers the
        // message, then Store selection finds no runnable resident -> Drained.
        let result = sched.run_one();
        assert!(
            matches!(result, RunResult::Drained),
            "no runnable task -> Drained; got {result:?}"
        );

        // The message must be in the target's mailbox now.
        assert_eq!(
            sched
                .test_with_resident(&pid, |process| process.inbox.message_len())
                .unwrap(),
            1,
            "DistEvent::Send drained at run_one slot entry must land in mailbox"
        );
        assert_eq!(
            sched
                .kernel
                .test_take_mailbox_message(&pid)
                .unwrap()
                .unwrap()
                .as_portable_small(),
            Some(99)
        );
    }

    // -----------------------------------------------------------------------
    // drain_host_ops tests (ADR 0015 C2)
    // -----------------------------------------------------------------------

    /// Admit the real attached source for selected host-ingress effects.
    fn admit_host_ingress_sender(sched: &mut Scheduler) -> DreamPid {
        struct Sender;
        impl dreamvm_rust_process::RustProcess for Sender {
            fn handle_message_owned(&mut self, _message: dreamvm_term::OwnedTerm) {}
        }
        sched
            .admit_root_rust_host(
                Sender,
                crate::RootRustHostConfig::new(SpawnOpts::default(), "test"),
            )
            .expect("the selected ingress source owns a real host attachment")
    }

    fn attached_bounded_test_send(
        sched: &Scheduler,
        sender: &DreamPid,
        target: &DreamPid,
        value: i64,
    ) -> dreamvm_node_substrate::HostOp {
        let mut op = selected_bounded_test_send(sched, sender, value);
        let dreamvm_node_substrate::HostOp::Resident { op: inner_op, .. } = &mut op else {
            unreachable!("the fixture retains its original selected send envelope");
        };
        let dreamvm_node_substrate::ResidentHostOp::SendSource { dest, .. } = &mut **inner_op else {
            unreachable!("the fixture retains its original selected send envelope");
        };
        *dest = dreamvm_node_substrate::SendDest::LocalPid(target.clone());
        op
    }

    /// A selected reply pushed onto the scheduler's `host_op_sender` delivers
    /// the destination-built `{Tag, Reply}` term into the target's mailbox after
    /// its retained source settles: the local analogue of erly's peer-transport
    /// `gen_server:call` reply.
    ///
    /// The recipient remains a parked resident without a scheduler task. The
    /// source is a real attached Rust host; its selected reply settles across
    /// bounded drain turns. The ordinary BEAM task wakeup contract is covered
    /// separately.
    #[test]
    fn host_op_reply_delivers_into_mailbox() {
        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let pid = spawn_waiting_pid(&mut sched);
        let sender = admit_host_ingress_sender(&mut sched);

        let reply = dreamvm_messaging::ReplyTo::from_selected_parts(
            pid.clone(),
            make_local_ref(&sched, 7),
            dreamvm_term::OwnedTerm::portable_small(7).unwrap(),
            false,
        );
        let (target, source) = reply
            .into_unscoped_node_reply_source(99_i64)
            .unwrap_or_else(|_| panic!("the fixture reply capability is unscoped"));
        let tx = sched.host_op_sender();
        tx.send_selected_reply_source(sender, target, source)
            .unwrap_or_else(|_| panic!("the exact resident generation accepts its reply"));

        assert!(
            !sched.has_runnable_work(),
            "taskless fixture stays parked before drain"
        );

        let result = sched.run_one();
        assert!(
            matches!(result, RunResult::Drained),
            "no runnable task -> Drained; got {result:?}"
        );

        for _ in 0..100 {
            if sched
                .test_with_resident(&pid, |process| process.inbox.message_len())
                .unwrap()
                == 1
            {
                break;
            }
            let _ = sched.run_one();
        }
        assert_eq!(
            sched
                .test_with_resident(&pid, |process| process.inbox.message_len())
                .unwrap(),
            1,
            "HostOp::Reply must enqueue the reply term into the caller's mailbox"
        );
        let reply = sched
            .test_take_mailbox_message(&pid)
            .unwrap()
            .expect("the tagged reply arrives");
        assert_eq!(
            dreamvm_etf::owned_to_etf(reply).unwrap(),
            erly_etf::Term::Tuple(vec![
                erly_etf::Term::SmallInteger(7),
                erly_etf::Term::SmallInteger(99),
            ])
        );
        // `spawn_waiting_pid` creates a taskless resident without a scheduler
        // task. The reply route is under test here; runnable scheduling is not.
        // A real task is woken by `drain_resident_signal_wakeups`, while a taskless
        // resident deliberately remains outside the run queue.
    }

    #[test]
    fn taskless_drain_checks_signal_limits_before_fold_and_message_limits_after() {
        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let sender = sched.test_admit_resident(SpawnOpts::default());
        let sender_pid = resident_pid(&sched, &sender);
        let signal_limited = sched
            .try_test_admit_resident(SpawnOpts {
                pending_work_limits: dreamvm_process::PendingWorkLimits::new()
                    .with_pending_signals(
                        dreamvm_process::PendingWorkLimit::new(1)
                            .expect("valid pending-work limit"),
                    ),
                ..SpawnOpts::default()
            })
            .unwrap();
        let stage_exit = |sched: &mut Scheduler, target: &DreamPid| {
            let recipe = dreamvm_process::ResidentSignalPublicationRecipe::selected_local_exit(
                sender_pid.clone(),
                dreamvm_process::SelectedInboundDistExitReasonKind::Abnormal,
                vec![OwnedTerm::portable_atom(erly_symbols::Atom::known("boom"))],
                None,
                false,
            )
            .unwrap();
            let route = sched
                .kernel
                .state()
                .prepare_resident_delivery_route(target)
                .unwrap()
                .unwrap();
            let delivery = route
                .prepare_signal_recipe(recipe)
                .unwrap_or_else(|_| panic!("the exact target accepts its exit recipe"));
            assert!(
                sched
                    .kernel
                    .with_resident_owner(|owner| {
                        dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
                    })
                    .unwrap()
            );
        };
        // Canonical signal publication borrows the owner-local resident. The
        // direct fixture admissions above leave the scheduler movable until
        // its first operation claims the current home thread.
        sched.claim_test_resident_home();
        stage_exit(&mut sched, &signal_limited);

        sched.drain_taskless_process_work(&signal_limited);
        assert!(!sched.is_alive(&signal_limited));

        let message_limited = sched
            .try_test_admit_resident(SpawnOpts {
                pending_work_limits: dreamvm_process::PendingWorkLimits::new()
                    .with_pending_messages(
                        dreamvm_process::PendingWorkLimit::new(1)
                            .expect("valid pending-work limit"),
                    ),
                ..SpawnOpts::default()
            })
            .unwrap();
        sched
            .test_with_resident_mut_preserving_membership(&message_limited, |process| {
                process.flags.trap_exit = true;
            })
            .unwrap();

        stage_exit(&mut sched, &message_limited);
        assert!(matches!(
            sched
                .kernel
                .drain_selected_resident_staging(&message_limited, None),
            crate::process_kernel::ResidentStagedDrainOutcome::SignalBoundary {
                retirement_incident: false,
            }
        ));
        sched.drain_taskless_process_work(&message_limited);
        assert!(!sched.is_alive(&message_limited));
    }

    /// A selected host send to `LocalPid` lands in the target mailbox after
    /// bounded source settlement, the fire-and-forget local-send mapping.
    #[test]
    fn host_op_send_local_pid_delivers() {
        use dreamvm_node_substrate::{SelectedHostSendSource, SendDest};

        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let pid = spawn_waiting_pid(&mut sched);
        let sender = admit_host_ingress_sender(&mut sched);

        let tx = sched.host_op_sender();
        tx.send_selected_host_source(
            sender,
            SendDest::LocalPid(pid.clone()),
            SelectedHostSendSource::from_typed(42_i64),
        )
        .unwrap_or_else(|_| panic!("the exact resident generation accepts its send"));

        let _ = sched.run_one();

        for _ in 0..100 {
            if sched
                .test_with_resident(&pid, |process| process.inbox.message_len())
                .unwrap()
                == 1
            {
                break;
            }
            let _ = sched.run_one();
        }
        assert_eq!(
            sched
                .test_with_resident(&pid, |process| process.inbox.message_len())
                .unwrap(),
            1,
            "HostOp::Send LocalPid must land in the target mailbox"
        );
        assert_eq!(
            sched
                .test_take_mailbox_message(&pid)
                .unwrap()
                .expect("the host payload arrives")
                .as_portable_small(),
            Some(42)
        );
    }

    #[test]
    fn host_op_send_emits_the_native_senders_trace_event() {
        use dreamvm_node_substrate::{SelectedHostSendSource, SendDest};

        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        struct Sender;
        impl dreamvm_rust_process::RustProcess for Sender {
            fn handle_message_owned(&mut self, _message: dreamvm_term::OwnedTerm) {}
        }
        let sender = sched
            .admit_root_rust_host(
                Sender,
                crate::RootRustHostConfig::new(SpawnOpts::default(), "gen_server"),
            )
            .expect("the native sender is registered");
        let target = sched.test_admit_resident(SpawnOpts::default());
        let tracer = sched.test_admit_resident(SpawnOpts::default());
        {
            let vm = sched.vm_registries();
            let mut sessions = vm.trace_write();
            let reservation = sessions
                .reserve_selected_tracee(dreamvm_trace::registry::SESSION_DEFAULT, 1)
                .expect("the native tracee seat reserves");
            let displaced = sessions
                .publish_selected_tracee(
                    &reservation,
                    sender.clone(),
                    dreamvm_trace::registry::SelectedTraceePublication::Set {
                        flags: dreamvm_trace::flags::TRACE_SEND,
                        association: dreamvm_trace::registry::SelectedTraceeAssociation::Direct(
                            dreamvm_trace::registry::SelectedTraceDestination::Process(
                                tracer.clone(),
                            ),
                        ),
                    },
                )
                .expect("the native trace association publishes");
            drop(sessions);
            drop(displaced);
            drop(reservation);
        }

        sched
            .host_op_sender()
            .send_selected_host_source(
                sender.clone(),
                SendDest::LocalPid(target.clone()),
                SelectedHostSendSource::from_typed(42_i64),
            )
            .unwrap_or_else(|_| panic!("the exact native sender generation accepts its send"));
        // The exact host source retains preflight, construction, detach and
        // publication stages. Observe completion through their ordinary owner.
        for _ in 0..400 {
            let _ = sched.run_one();
        }

        let events: Vec<_> = std::iter::from_fn(|| {
            // Native mailbox detachment retains its candidate on the
            // first turn. Resume that exact observation before export.
            for _ in 0..64 {
                match sched.test_take_mailbox_message(&tracer) {
                    Ok(message) => return message,
                    Err(crate::process_kernel::SelectedFileDeviceMailboxTakeFailure::Source(
                        dreamvm_process::ResidentNativeMailboxTakeFailure::Pending,
                    )) => {}
                    Err(failure) => panic!("trace mailbox observation refused: {failure:?}"),
                }
            }
            panic!("trace mailbox observation did not finish in 64 turns")
        })
        .map(|event| dreamvm_etf::owned_to_etf(event).unwrap())
        .collect();
        assert_eq!(events.len(), 1, "the native effect emits exactly once");
        assert!(
            events.iter().any(|event| {
                matches!(event, erly_etf::Term::Tuple(fields)
                    if fields.len() == 5
                        && fields[1] == erly_etf::Term::Pid(sender.to_erly())
                        && fields[2] == erly_etf::Term::Atom(erly_symbols::Atom::known("send"))
                        && fields[3] == erly_etf::Term::SmallInteger(42)
                        && fields[4] == erly_etf::Term::Pid(target.to_erly()))
            }),
            "the traced native sender must emit the ordinary send event; got {events:?}"
        );
    }

    #[test]
    fn host_op_reply_emits_the_native_senders_trace_event() {
        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        struct Sender;
        impl dreamvm_rust_process::RustProcess for Sender {
            fn handle_message_owned(&mut self, _message: dreamvm_term::OwnedTerm) {}
        }
        let sender = sched
            .admit_root_rust_host(
                Sender,
                crate::RootRustHostConfig::new(SpawnOpts::default(), "gen_server"),
            )
            .expect("the native sender is registered");
        let caller = sched.test_admit_resident(SpawnOpts::default());
        let tracer = sched.test_admit_resident(SpawnOpts::default());
        {
            let vm = sched.vm_registries();
            let mut sessions = vm.trace_write();
            let reservation = sessions
                .reserve_selected_tracee(dreamvm_trace::registry::SESSION_DEFAULT, 1)
                .expect("the native tracee seat reserves");
            let displaced = sessions
                .publish_selected_tracee(
                    &reservation,
                    sender.clone(),
                    dreamvm_trace::registry::SelectedTraceePublication::Set {
                        flags: dreamvm_trace::flags::TRACE_SEND,
                        association: dreamvm_trace::registry::SelectedTraceeAssociation::Direct(
                            dreamvm_trace::registry::SelectedTraceDestination::Process(
                                tracer.clone(),
                            ),
                        ),
                    },
                )
                .expect("the native trace association publishes");
            drop(sessions);
            drop(displaced);
            drop(reservation);
        }

        let capability = dreamvm_messaging::ReplyTo::from_selected_parts(
            caller.clone(),
            make_local_ref(&sched, 7),
            dreamvm_term::OwnedTerm::portable_small(7).unwrap(),
            false,
        );
        let (target, source) = capability
            .into_unscoped_node_reply_source(42_i64)
            .unwrap_or_else(|_| panic!("the fixture reply capability is unscoped"));
        let reply = erly_etf::Term::Tuple(vec![
            erly_etf::Term::SmallInteger(7),
            erly_etf::Term::SmallInteger(42),
        ]);
        sched
            .host_op_sender()
            .send_selected_reply_source(sender.clone(), target, source)
            .unwrap_or_else(|_| panic!("the exact native sender generation accepts its reply"));
        // The exact host source retains preflight, construction, detach and
        // publication stages. Observe completion through their ordinary owner.
        for _ in 0..400 {
            let _ = sched.run_one();
        }

        let events: Vec<_> = std::iter::from_fn(|| {
            // Native mailbox detachment retains its candidate on the
            // first turn. Resume that exact observation before export.
            for _ in 0..64 {
                match sched.test_take_mailbox_message(&tracer) {
                    Ok(message) => return message,
                    Err(crate::process_kernel::SelectedFileDeviceMailboxTakeFailure::Source(
                        dreamvm_process::ResidentNativeMailboxTakeFailure::Pending,
                    )) => {}
                    Err(failure) => panic!("trace mailbox observation refused: {failure:?}"),
                }
            }
            panic!("trace mailbox observation did not finish in 64 turns")
        })
        .map(|event| dreamvm_etf::owned_to_etf(event).unwrap())
        .collect();
        assert_eq!(events.len(), 1, "the native effect emits exactly once");
        assert!(
            events.iter().any(|event| {
                matches!(event, erly_etf::Term::Tuple(fields)
                    if fields.len() == 5
                        && fields[1] == erly_etf::Term::Pid(sender.to_erly())
                        && fields[2] == erly_etf::Term::Atom(erly_symbols::Atom::known("send"))
                        && fields[3] == reply
                        && fields[4] == erly_etf::Term::Pid(caller.to_erly()))
            }),
            "a traced native gen_server reply must emit a send event; got {events:?}"
        );

        // The same admitted Rust host also replies through the canonical
        // [alias | Ref] capability. This reaches the ordinary postloan channel
        // phase, rather than the off-VM sender shortcut.
        let alias = sched
            .eval_handle()
            .mint_alias()
            .expect("original reply alias");
        let outcomes = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let captured = std::sync::Arc::clone(&outcomes);
        assert!(sched.test_insert_channel_alias(
            alias.clone(),
            dreamvm_process::CompletionSender::new_owned(move |value| {
                captured
                    .lock()
                    .expect("original callback results")
                    .push(dreamvm_etf::owned_to_etf(value).expect("the exact reply projects"));
            }),
        ));
        let reference = alias.clone();
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, _| {
            let marker = builder.atom(erly_symbols::Atom::known("alias"))?;
            let reference = builder.reference(reference)?;
            let tag = builder.cons(marker, reference)?;
            builder.select_result(tag)
        })
        .expect("the original alias tag is a qualified graph");
        let (tag, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
            sched.kernel.state().term_domain_lease(),
            plan,
            |atom: erly_symbols::Atom| sched.atom_table().intern(atom.as_str()),
        )
        .expect("the exact reply capability owns its tag");
        assert!(!incident);
        let capability = dreamvm_messaging::ReplyTo::from_selected_parts(
            caller.clone(),
            alias.clone(),
            tag,
            true,
        );
        let (target, source) = capability
            .into_unscoped_node_reply_source(84_i64)
            .unwrap_or_else(|_| panic!("the original alias reply remains unscoped"));
        sched
            .host_op_sender()
            .send_selected_reply_source(sender.clone(), target, source)
            .unwrap_or_else(|_| panic!("the same native sender admits its alias reply"));
        for _ in 0..400 {
            let _ = sched.run_one();
        }
        let channel_reply = erly_etf::Term::Tuple(vec![
            erly_etf::Term::List {
                elements: vec![erly_etf::Term::Atom(erly_symbols::Atom::known("alias"))],
                tail: Box::new(erly_etf::Term::Reference(alias.to_erly())),
            },
            erly_etf::Term::SmallInteger(84),
        ]);
        assert_eq!(
            *outcomes.lock().expect("original callback results"),
            vec![channel_reply.clone()]
        );
        assert!(
            !sched.has_channel_alias(&alias),
            "the original channel completes once"
        );
        assert!(
            !sched.kernel.selected_host_op_cutoff_active(),
            "the original host reply retires its cutoff"
        );
        let mut channel_events = Vec::new();
        for _ in 0..64 {
            match sched.test_take_mailbox_message(&tracer) {
                Ok(Some(message)) => {
                    channel_events.push(dreamvm_etf::owned_to_etf(message).unwrap())
                }
                Ok(None) => break,
                Err(crate::process_kernel::SelectedFileDeviceMailboxTakeFailure::Source(
                    dreamvm_process::ResidentNativeMailboxTakeFailure::Pending,
                )) => {}
                Err(failure) => panic!("original channel trace observation refused: {failure:?}"),
            }
        }
        assert_eq!(
            channel_events,
            vec![erly_etf::Term::Tuple(vec![
                erly_etf::Term::Atom(erly_symbols::Atom::known("trace")),
                erly_etf::Term::Pid(sender.to_erly()),
                erly_etf::Term::Atom(erly_symbols::Atom::known("send")),
                channel_reply,
                erly_etf::Term::Reference(alias.to_erly()),
            ])],
            "the original channel reply emits its exact trace once"
        );
    }

    /// A `HostOp::Register` binds the name in the scheduler's own name table so
    /// `whereis_name` resolves it: a host registering `file_server_2` must be
    /// visible to a DREAM-local `gen_server:call(file_server_2, _)`.
    #[test]
    fn host_op_register_binds_name_in_scheduler_table() {
        use dreamvm_node_substrate::HostOp;
        use dreamvm_process::RegName;

        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let pid = spawn_waiting_pid(&mut sched);
        let name = erly_symbols::Atom::from_utf8(b"file_server_2").expect("valid atom");

        let tx = sched.host_op_sender();
        tx.send(HostOp::Register {
            name: name.clone(),
            pid: pid.clone(),
        })
        .expect("scheduler holds the receiver");

        let _ = sched.run_one();

        let name_idx = sched.atom_table().intern(name.as_str()).unwrap();
        let resolved = sched.test_with_resident_ops(|residents| residents.whereis_name(&name_idx));
        assert_eq!(
            resolved,
            Some(RegName::Pid(pid)),
            "HostOp::Register must bind the name in scheduler resident state"
        );
    }

    /// A selected native termination carrying a `{rust_panic, Msg}` reason
    /// exits the host pid abnormally, so a linked trap_exit peer receives
    /// `{'EXIT', HostPid, {rust_panic, Msg}}` and a monitoring peer receives
    /// `{'DOWN', Ref, process, HostPid, {rust_panic, Msg}}`. This is the
    /// scheduler-side proof that the generic operation propagates its reason to
    /// both link and monitor peers via `exit_process`.
    #[test]
    fn host_op_terminate_with_reason_propagates_rust_panic_to_peers() {
        use dreamvm_node_substrate::SelectedNativeExitSource;

        let mut sched = make_scheduler_with_atom_table(AtomTable::default());

        // The host pid, a linked peer, and a monitoring peer.
        let host = spawn_waiting_pid(&mut sched);
        let linked = spawn_waiting_pid(&mut sched);
        let monitor = spawn_waiting_pid(&mut sched);

        sched
            .test_with_resident_mut_preserving_membership(&linked, |process| {
                dreamvm_process::SignalDispatch::process_flag_trap_exit(process, true);
            })
            .unwrap();
        let mref = make_local_ref(&sched, 4242);
        sched.test_with_resident_ops(|residents| {
            assert!(residents.link(&host, &linked));
            residents
                .monitor(&monitor, &host, mref.clone())
                .expect("monitor established on a live host");
        });

        let tx = sched.host_op_sender();
        tx.send_selected_native_exit_source(
            host.clone(),
            SelectedNativeExitSource::rust_panic("kaboom"),
        )
        .unwrap_or_else(|_| panic!("the exact native generation accepts its panic terminal"));

        // Admission retains the original exit purpose through bounded
        // preparation and physical close; it is not a one-turn operation.
        for _ in 0..64 {
            sched.run_one();
            if !sched.test_contains_resident(&host)
                && !sched
                    .kernel
                    .residents
                    .has_pending(crate::resident_store::PendingResidentKind::Action)
                && !sched
                    .kernel
                    .residents
                    .has_pending(crate::resident_store::PendingResidentKind::Service)
            {
                break;
            }
        }

        assert!(
            !sched.is_alive(&host),
            "the native panic terminal closes its owner"
        );
        let reason = erly_etf::Term::Tuple(vec![
            erly_etf::Term::Atom(erly_symbols::Atom::known("rust_panic")),
            erly_etf::Term::Binary(b"kaboom".to_vec()),
        ]);
        let exit = sched
            .test_take_mailbox_message(&linked)
            .unwrap()
            .expect("the linked peer receives its trapped EXIT");
        assert_eq!(
            dreamvm_etf::owned_to_etf(exit).unwrap(),
            erly_etf::Term::Tuple(vec![
                erly_etf::Term::Atom(erly_symbols::Atom::known("EXIT")),
                erly_etf::Term::Pid(host.to_erly()),
                reason.clone(),
            ])
        );
        assert!(
            sched.test_take_mailbox_message(&linked).unwrap().is_none(),
            "one link emits one EXIT"
        );
        let down = sched
            .test_take_mailbox_message(&monitor)
            .unwrap()
            .expect("the monitoring peer receives its DOWN");
        assert_eq!(
            dreamvm_etf::owned_to_etf(down).unwrap(),
            erly_etf::Term::Tuple(vec![
                erly_etf::Term::Atom(erly_symbols::Atom::known("DOWN")),
                erly_etf::Term::Reference(mref.to_erly()),
                erly_etf::Term::Atom(erly_symbols::Atom::known("process")),
                erly_etf::Term::Pid(host.to_erly()),
                reason,
            ])
        );
        assert!(
            sched.test_take_mailbox_message(&monitor).unwrap().is_none(),
            "one monitor emits one DOWN"
        );
    }

    /// A selected normal native termination exits the pid normally: a
    /// non-trapping linked peer is undisturbed (a `normal` link exit is silently
    /// absorbed). This guards the orderly `terminate_local` teardown against an
    /// accidental abnormal-exit regression.
    #[test]
    fn host_op_terminate_without_reason_is_a_normal_exit() {
        use dreamvm_node_substrate::SelectedNativeExitSource;

        let mut sched = make_scheduler_with_atom_table(AtomTable::default());

        let host = spawn_waiting_pid(&mut sched);
        let linked = spawn_waiting_pid(&mut sched);
        assert!(sched.test_with_resident_ops(|residents| residents.link(&host, &linked)));

        let tx = sched.host_op_sender();
        tx.send_selected_native_exit_source(host.clone(), SelectedNativeExitSource::normal())
            .unwrap_or_else(|_| panic!("the exact native generation accepts its normal terminal"));

        // Admission retains the original exit purpose through bounded
        // preparation and physical close; it is not a one-turn operation.
        for _ in 0..64 {
            sched.run_one();
            if !sched.test_contains_resident(&host)
                && !sched
                    .kernel
                    .residents
                    .has_pending(crate::resident_store::PendingResidentKind::Action)
                && !sched
                    .kernel
                    .residents
                    .has_pending(crate::resident_store::PendingResidentKind::Service)
            {
                break;
            }
        }
        assert!(
            !sched.is_alive(&host),
            "the normal terminal closes its owner"
        );

        // A non-trapping peer consumes a normal linked exit without a message
        // or process death. Assert the public outcome after the scheduler has
        // applied and processed the operation, not the transient signal queue.
        sched
            .test_with_resident(&linked, |process| {
                assert!(!process.has_pending_signals());
                assert_eq!(process.inbox.message_len(), 0);
            })
            .expect("the peer survives a normal-exit link");
    }

    /// An empty `HostOp` channel does not change a fresh scheduler's result.
    #[test]
    fn host_op_drain_empty_channel_is_noop() {
        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let result = sched.run_one();
        assert!(
            matches!(result, RunResult::Drained),
            "empty HostOp channel must not perturb the Drained outcome; got {result:?}"
        );
    }

    // -----------------------------------------------------------------------
    // Bounded external-ingress tests
    // -----------------------------------------------------------------------

    #[test]
    fn dynamic_distribution_scope_lookup_does_not_activate_external_ingress() {
        let sched = make_scheduler_with_atom_table(AtomTable::default());
        assert!(!sched.dynamic_distribution_external_ingress_is_active());

        let first = sched.dynamic_distribution_vm_scope();
        let second = sched.dynamic_distribution_vm_scope();

        assert!(first.same_vm(&second));
        assert!(
            !sched.dynamic_distribution_external_ingress_is_active(),
            "VM-scope validation is not a host capability"
        );
    }

    fn selected_bounded_test_send(
        sched: &Scheduler,
        pid: &DreamPid,
        value: i64,
    ) -> dreamvm_node_substrate::HostOp {
        let generation = sched
            .kernel
            .state()
            .pid_directory_handle()
            .directory_generation(pid)
            .expect("the admitted sender has an exact directory generation");
        dreamvm_node_substrate::HostOp::Resident {
            subject: pid.clone(),
            generation,
            op: Box::new(dreamvm_node_substrate::ResidentHostOp::SendSource {
                dest: dreamvm_node_substrate::SendDest::LocalPid(pid.clone()),
                source: dreamvm_node_substrate::SelectedHostSendSource::from_typed(value),
            }),
        }
    }

    /// Bounded external ingress executes through the ordinary scheduler pass.
    #[test]
    fn external_ingress_lane_drains_and_executes() {
        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let pid = spawn_waiting_pid(&mut sched);
        let sender = admit_host_ingress_sender(&mut sched);

        // `host_op_bounded_sender` latches external ingress on and returns the
        // bounded producer half. `try_send` is under-capacity here, so it never
        // blocks the test thread.
        let tx = sched.host_op_bounded_sender();
        tx.try_send(attached_bounded_test_send(&sched, &sender, &pid, 42))
            .expect("under-capacity send must not block");

        let _ = sched.run_one();

        for _ in 0..100 {
            if sched
                .test_with_resident(&pid, |process| process.inbox.message_len())
                .unwrap()
                == 1
            {
                break;
            }
            let _ = sched.run_one();
        }
        assert_eq!(
            sched
                .test_with_resident(&pid, |process| process.inbox.message_len())
                .unwrap(),
            1,
            "an op on the bounded external-ingress lane must drain + deliver like a first-party op"
        );
        assert_eq!(
            sched
                .test_take_mailbox_message(&pid)
                .unwrap()
                .expect("the bounded payload arrives")
                .as_portable_small(),
            Some(42)
        );
    }

    /// Both `HostOp` lanes complete through their original ordered cutoffs
    /// once external ingress is active. Retained build slices may span turns;
    /// neither the first-party nor the external lane starves the other.
    #[test]
    fn both_host_op_lanes_complete_without_starvation() {
        use dreamvm_node_substrate::{SelectedHostSendSource, SendDest};

        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let pid = spawn_waiting_pid(&mut sched);
        let sender = admit_host_ingress_sender(&mut sched);

        // Activate the bounded lane, then load BOTH lanes before draining.
        let bounded = sched.host_op_bounded_sender();
        let first_party = sched.host_op_sender();

        first_party
            .send_selected_host_source(
                sender.clone(),
                SendDest::LocalPid(pid.clone()),
                SelectedHostSendSource::from_typed(1_i64),
            )
            .unwrap_or_else(|_| {
                panic!("the exact resident generation accepts its first-party send")
            });
        bounded
            .try_send(attached_bounded_test_send(&sched, &sender, &pid, 2))
            .expect("under-capacity send must not block");

        // Both original heads share the ordered cutoff. Finish their
        // retained build slices before observing destination publication.
        for _ in 0..64 {
            sched.run_one();
            if sched.test_with_resident(&pid, |process| process.inbox.message_len()) == Some(2) {
                break;
            }
        }

        assert_eq!(
            sched
                .test_with_resident(&pid, |process| process.inbox.message_len())
                .unwrap(),
            2,
            "bounded drain must service both the first-party and the external lane"
        );
        let mut values = Vec::new();
        while let Some(message) = sched.test_take_mailbox_message(&pid).unwrap() {
            values.push(
                message
                    .as_portable_small()
                    .expect("the payload is an immediate integer"),
            );
        }
        values.sort_unstable();
        assert_eq!(
            values,
            vec![1, 2],
            "each lane delivers its distinct payload exactly once"
        );
    }

    /// The bounded external-ingress lane is capped at `EXTERNAL_INGRESS_BOUND`
    /// ops per drain pass. An untrusted producer whose `send().await` completes
    /// the instant the drain frees a permit could otherwise refill capacity as
    /// fast as we empty it and extend a single slot without bound -- the
    /// slot-time half of backpressure (memory is already bounded by the buffer).
    /// The over-cap remainder stays buffered and drains on the next pass; the
    /// first-party lane keeps its trusted drain-to-empty semantics.
    ///
    /// Asserts on the channel's residual length (not the mailbox), so it is
    /// independent of what running the target process does with its messages.
    #[test]
    fn bounded_lane_is_capped_per_drain_pass() {
        use crate::process_kernel::EXTERNAL_INGRESS_BOUND;

        let mut sched = make_scheduler_with_atom_table(AtomTable::default());

        // A test channel WIDER than the cap so the whole over-cap burst buffers
        // without any single send awaiting; the drain exercised is the real one.
        let tx = sched
            .kernel
            .replace_bounded_ingress_for_test(EXTERNAL_INGRESS_BOUND + 16);

        let pid = spawn_waiting_pid(&mut sched);

        // Stuff cap + overflow ops onto the bounded lane.
        let overflow = 2usize;
        for n in 0..(EXTERNAL_INGRESS_BOUND + overflow) {
            tx.try_send(selected_bounded_test_send(&sched, &pid, n as i64))
                .expect("widened test buffer holds the whole burst");
        }

        // One drain pass takes AT MOST the cap; the remainder is left buffered.
        let _ = sched.run_one();
        assert_eq!(
            sched.kernel.bounded_ingress_len_for_test(),
            overflow,
            "a single drain pass must leave the over-cap remainder buffered"
        );

        // The next pass drains the leftover (a dead target is a benign no-op).
        let _ = sched.run_one();
        assert_eq!(
            sched.kernel.bounded_ingress_len_for_test(),
            0,
            "the over-cap remainder must drain on the following pass"
        );
    }

    /// A producer past the bound AWAITS until the drain frees capacity -- the
    /// backpressure contract of the bounded external-ingress lane. A full
    /// buffer makes `Sender::send().await` park (it never blocks a scheduler
    /// thread, never drops); `run_one`'s drain pulls the buffered op, freeing a
    /// permit, and the parked send then resolves.
    ///
    /// A capacity-1 test channel (overriding the production bound) makes "past
    /// the bound" a single extra op; the drain under test is the real one.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn external_ingress_awaits_until_drained() {
        let mut sched = make_scheduler_with_atom_table(AtomTable::default());

        // Shrink the lane so one extra operation exercises backpressure.
        let tx = sched.kernel.replace_bounded_ingress_for_test(1);

        let pid = spawn_waiting_pid(&mut sched);
        let sender = admit_host_ingress_sender(&mut sched);

        let op = |n: i64| attached_bounded_test_send(&sched, &sender, &pid, n);

        // Fill the single buffer slot.
        tx.send(op(1)).await.expect("first send fits the buffer");

        // The bound now blocks: a non-awaiting attempt reports Full, proving a
        // further producer would have to await rather than grow VM memory.
        assert!(
            tx.try_send(op(2)).is_err_and(|error| error.is_full()),
            "a full bounded lane must reject an over-bound try_send (send() would await)"
        );

        // Spawn the over-bound producer on `send().await`; it must PARK, not
        // resolve, until the drain frees a permit.
        let tx2 = tx.clone();
        let op3 = op(3);
        let producer = tokio::spawn(async move { tx2.send(op3).await });
        tokio::task::yield_now().await;
        assert!(
            !producer.is_finished(),
            "the over-bound producer must await while the buffer is full"
        );

        // Drain: `run_one` pulls the buffered op (freeing a permit).
        let _ = sched.run_one();

        // The parked producer now acquires the freed permit and resolves.
        tokio::time::timeout(std::time::Duration::from_secs(1), producer)
            .await
            .expect("the awaiting producer must resolve within 1 s of the drain")
            .expect("producer task must not panic")
            .expect("send must succeed once a permit is freed");

        // Both accepted ops retain their order across canonical preparation
        // and publication. Op(3) enters after a permit is freed; op(2) remains
        // rejected and cannot reach the recipient.
        let _ = sched.run_one();
        for _ in 0..100 {
            if sched
                .test_with_resident(&pid, |process| process.inbox.message_len())
                .unwrap()
                == 2
            {
                break;
            }
            let _ = sched.run_one();
        }
        assert_eq!(
            sched
                .test_with_resident(&pid, |process| process.inbox.message_len())
                .unwrap(),
            2,
            "both accepted external-ingress ops must be delivered once drained"
        );
        assert_eq!(
            sched
                .test_take_mailbox_message(&pid)
                .unwrap()
                .expect("the first accepted op arrives")
                .as_portable_small(),
            Some(1)
        );
        assert_eq!(
            sched
                .test_take_mailbox_message(&pid)
                .unwrap()
                .expect("the resumed producer's op arrives")
                .as_portable_small(),
            Some(3)
        );
        assert!(
            sched.test_take_mailbox_message(&pid).unwrap().is_none(),
            "the rejected op cannot arrive"
        );
    }

    fn publish_native_test_message(scheduler: &mut Scheduler, target: &DreamPid, value: i64) {
        // Direct mailbox publication opens the same resident lease as a slot.
        // These fixtures have reached their final thread before invoking it.
        scheduler
            .kernel
            .claim_resident_home()
            .expect("native fixture publication uses the original scheduler home");
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.small(value)?;
            builder.select_result(value)
        })
        .expect("the native fixture prepares its immediate message");
        assert!(
            scheduler
                .kernel
                .publish_selected_message_build_plan(target, plan, true)
                .expect("the selected native mailbox publication succeeds")
                .is_some()
        );
    }

    /// An installed supervised host dispatches its resident mailbox messages
    /// through `handle_message_owned` across bounded owner turns.
    ///
    /// This is the generic seam the `file_server_2` boot relies on: without the
    /// per-slot `drive_rust_hosts`, a `'$gen_call'` envelope a caller enqueued
    /// into a host's mailbox would sit there forever. This asserts the
    /// scheduler-level wiring with a minimal recording host.
    #[test]
    fn installed_rust_host_mailbox_is_driven_each_slot() {
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicUsize, Ordering};

        use dreamvm_process::SpawnOpts;
        use dreamvm_rust_process::RustProcess;

        /// Records how many messages it has been handed.
        struct Recorder {
            seen: Arc<AtomicUsize>,
            observed_pid: Arc<Mutex<Option<dreamvm_term::Pid>>>,
        }
        impl RustProcess for Recorder {
            fn handle_message_owned(&mut self, _msg: dreamvm_term::OwnedTerm) {
                self.seen.fetch_add(1, Ordering::SeqCst);
                *self.observed_pid.lock().expect("pid observation lock") =
                    dreamvm_resources::async_bif::current_pid();
            }
        }

        // Keep a `Mutex<()>` only to prove `Box<dyn DriveRustProcess>` is `Send`
        // (the trait bound the scheduler relies on for N>1).
        let _send_marker: Mutex<()> = Mutex::new(());

        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let seen = Arc::new(AtomicUsize::new(0));
        let observed_pid = Arc::new(Mutex::new(None));
        let host_pid = sched
            .admit_root_rust_host(
                Recorder {
                    seen: Arc::clone(&seen),
                    observed_pid: Arc::clone(&observed_pid),
                },
                crate::RootRustHostConfig::new(SpawnOpts::default(), "test"),
            )
            .expect("test process capacity");

        // Enqueue two messages into the host's mailbox (what a caller's send
        // does after resolving the host's registered name).
        publish_native_test_message(&mut sched, &host_pid, 1);
        publish_native_test_message(&mut sched, &host_pid, 2);

        // Detach admission and callback dispatch can occupy separate owner turns.
        for _ in 0..64 {
            if seen.load(Ordering::SeqCst) == 2 {
                break;
            }
            let _ = sched.run_one();
        }

        assert_eq!(
            seen.load(Ordering::SeqCst),
            2,
            "bounded owner turns dispatch every original queued message exactly once"
        );
        assert_eq!(
            observed_pid.lock().expect("pid observation lock").as_ref(),
            Some(&host_pid),
            "native work must carry its own pid through VM-scoped host services"
        );
        assert_eq!(
            dreamvm_resources::async_bif::current_pid(),
            None,
            "the native-host attribution boundary must clear after the drive"
        );
    }

    // -----------------------------------------------------------------------
    // R3 drive ledger: per-type timing + reduction attribution
    // -----------------------------------------------------------------------

    /// A driven native host accumulates nonzero reductions and wall time in the
    /// drive ledger, attributed to its concrete `RustProcess` type. One
    /// reduction is charged per mailbox message dispatched, so N sends means N
    /// reductions under that type's key.
    #[test]
    fn drive_ledger_attributes_reductions_and_time_to_host_type() {
        use dreamvm_process::SpawnOpts;
        use dreamvm_rust_process::RustProcess;

        /// Consumes each message; the reduction cost is one-per-message.
        struct Sink;
        impl RustProcess for Sink {
            fn handle_message_owned(&mut self, _msg: dreamvm_term::OwnedTerm) {}
        }

        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let host_pid = sched
            .admit_root_rust_host(
                Sink,
                crate::RootRustHostConfig::new(SpawnOpts::default(), "test"),
            )
            .expect("test process capacity");

        for n in 0..3 {
            publish_native_test_message(&mut sched, &host_pid, n);
        }

        // Detach admission and callback dispatch can occupy separate owner turns.
        for _ in 0..64 {
            if sched
                .drive_ledger()
                .attribution(std::any::type_name::<Sink>())
                .is_some_and(|entry| entry.reductions >= 3)
            {
                break;
            }
            let _ = sched.run_one();
        }

        let type_name = std::any::type_name::<Sink>();
        let attr = sched
            .drive_ledger()
            .attribution(type_name)
            .expect("the driven Sink host must have a ledger entry keyed by its type");
        assert_eq!(
            attr.reductions, 3,
            "one reduction per dispatched message: 3 sends => 3 reductions"
        );
        assert!(
            attr.drives >= 1,
            "the host was driven at least once this pass"
        );
        assert!(
            attr.wall > std::time::Duration::ZERO,
            "driving three messages must record nonzero wall time"
        );
        assert!(
            sched.drive_ledger().passes() >= 1,
            "a non-empty drive pass must be counted"
        );
        assert!(
            sched.drive_ledger().total_wall() >= attr.wall,
            "per-pass total wall bounds the per-type wall it contains"
        );
    }

    /// Two hosts of DIFFERENT `RustProcess` types accumulate under separate
    /// ledger keys -- the attribution the watchdog needs to name one native
    /// type without conflating it with another driven the same slot.
    #[test]
    fn drive_ledger_separates_two_host_types() {
        use dreamvm_process::SpawnOpts;
        use dreamvm_rust_process::RustProcess;

        struct Alpha;
        impl RustProcess for Alpha {
            fn handle_message_owned(&mut self, _msg: dreamvm_term::OwnedTerm) {}
        }
        struct Beta;
        impl RustProcess for Beta {
            fn handle_message_owned(&mut self, _msg: dreamvm_term::OwnedTerm) {}
        }

        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let alpha_pid = sched
            .admit_root_rust_host(
                Alpha,
                crate::RootRustHostConfig::new(SpawnOpts::default(), "test"),
            )
            .expect("test process capacity");
        let beta_pid = sched
            .admit_root_rust_host(
                Beta,
                crate::RootRustHostConfig::new(SpawnOpts::default(), "test"),
            )
            .expect("test process capacity");

        // Alpha gets one message, Beta gets two.
        publish_native_test_message(&mut sched, &alpha_pid, 1);
        publish_native_test_message(&mut sched, &beta_pid, 1);
        publish_native_test_message(&mut sched, &beta_pid, 2);

        // Detach admission and callback dispatch can occupy separate owner turns.
        for _ in 0..64 {
            let ledger = sched.drive_ledger();
            if ledger
                .attribution(std::any::type_name::<Alpha>())
                .is_some_and(|entry| entry.reductions >= 1)
                && ledger
                    .attribution(std::any::type_name::<Beta>())
                    .is_some_and(|entry| entry.reductions >= 2)
            {
                break;
            }
            let _ = sched.run_one();
        }

        let alpha_reds = sched
            .drive_ledger()
            .attribution(std::any::type_name::<Alpha>())
            .map(|a| a.reductions);
        let beta_reds = sched
            .drive_ledger()
            .attribution(std::any::type_name::<Beta>())
            .map(|a| a.reductions);
        assert_eq!(alpha_reds, Some(1), "Alpha handled exactly one message");
        assert_eq!(beta_reds, Some(2), "Beta handled exactly two messages");
        assert_eq!(
            sched.drive_ledger().by_type().len(),
            2,
            "two distinct native types => two ledger keys"
        );
    }

    /// A scheduler with no installed host never touches the ledger: the
    /// `drive_rust_hosts` early-return leaves it empty, proving the no-host
    /// slot is byte-identical (no pass counted, no keys, no wall).
    #[test]
    fn drive_ledger_empty_when_no_hosts_installed() {
        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let _ = sched.run_one();
        assert_eq!(
            sched.drive_ledger().passes(),
            0,
            "no host installed => no drive pass counted"
        );
        assert!(
            sched.drive_ledger().by_type().is_empty(),
            "no host installed => no per-type attribution"
        );
        assert_eq!(
            sched.drive_ledger().total_wall(),
            std::time::Duration::ZERO,
            "no host installed => no drive-pass wall accrued"
        );
    }

    // -----------------------------------------------------------------------
    // dist_inbox_notify tests (task #5 chunk 5)
    // -----------------------------------------------------------------------

    /// Pushing a dist event and calling `notify_one` wakes a concurrent
    /// `notified()` awaiter within 100 ms. With the notify wired in, the
    /// idle-sleep latency for a dist push is effectively zero rather than the
    /// safety-net timeout.
    ///
    /// The test mirrors the daemon's idle-select arm: `dist_inbox_notify()`
    /// returns an `Arc<tokio::sync::Notify>`; the caller pushes events
    /// onto the inbox sender and signals the notify; the idle waiter
    /// unblocks immediately rather than waiting for the safety-net timeout.
    #[tokio::test]
    async fn dist_inbox_notify_wakes_idle_select_on_push() {
        use std::time::{Duration, Instant};

        let atom_table = AtomTable::default();
        let sched = make_scheduler_with_atom_table(atom_table);

        let notify = sched.dist_inbox_notify();
        let tx = sched.dist_inbox_sender();

        // Arm the notified() future BEFORE the push so we exercise the
        // Notify permit path (push -> notify_one -> notified resolves).
        let notify_clone = Arc::clone(&notify);
        let waiter = tokio::spawn(async move { notify_clone.notified().await });

        // Give the waiter a moment to arm, then push + notify.
        tokio::task::yield_now().await;

        let target = sched
            .vm_identity_domain()
            .mint_pid(1, 0)
            .expect("active scheduler identity domain");
        tx.push(DistEvent::Send {
            to: target,
            message: dreamvm_resources::OwnedMessageEnvelope::new(
                OwnedTerm::portable_small(42).expect("portable wake payload"),
                dreamvm_resources::StagedToken::Reset,
                false,
                dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known(
                    "undefined",
                )),
            ),
        });
        notify.notify_one();

        let deadline = Instant::now() + Duration::from_millis(100);
        tokio::time::timeout(deadline.saturating_duration_since(Instant::now()), waiter)
            .await
            .expect("notified() must resolve within 100 ms after notify_one")
            .expect("waiter task must not panic");
    }

    // -----------------------------------------------------------------------
    // Port idle-poll gap tests (task #73)
    // -----------------------------------------------------------------------

    /// The port table's `data_notify` fires within 50 ms when a port reader
    /// task delivers output.
    ///
    /// This is the core wakeup path for the idle-poll gap fix: the scheduler's
    /// `park_until_next_timer` awaits this notify (via `tokio::select!`) so it
    /// wakes immediately when port data arrives rather than sleeping the full
    /// timer interval.
    ///
    /// The test opens a `/bin/echo hello` port via a fresh `PortTable`, arms a
    /// `notified()` future on `data_notify`, then verifies it resolves within
    /// 50 ms -- well within the window of the reader task delivering its first
    /// `PortMessage::Data`.
    #[tokio::test]
    async fn port_data_notify_fires_when_output_arrives() {
        use dreamvm_port::{PortConfig, PortTable};
        use std::time::{Duration, Instant};

        let domain = dreamvm_term::VmIdentityDomain::new();
        let mut table = PortTable::new(domain.clone());
        let config = PortConfig {
            program: "/bin/echo".to_string(),
            args: vec!["hello".to_string()],
            binary_mode: true,
            ..Default::default()
        };
        let owner = domain.mint_pid(1, 0).expect("test owner PID");
        let handle = tokio::runtime::Handle::current();
        table
            .open_port(&config, owner, &handle)
            .expect("open /bin/echo port must succeed");

        // Arm the notify BEFORE the reader task delivers, to exercise the
        // permit path: reader fires notify_one -> notified resolves.
        let notify = Arc::clone(table.data_notify());
        let deadline = Instant::now() + Duration::from_millis(50);
        tokio::time::timeout(
            deadline.saturating_duration_since(Instant::now()),
            async move { notify.notified().await },
        )
        .await
        .expect("port data_notify must fire within 50 ms of port output");
    }

    /// Verify that port data promptly notifies an idle scheduler waiter.
    ///
    /// This focused timing test opens `/bin/echo`, waits directly on the port
    /// table's notification, and bounds that wait. The scheduler's timer-aware
    /// park composes this same notification with its deadline branch.
    #[tokio::test]
    async fn port_data_notifies_idle_waiter_promptly() {
        use dreamvm_port::PortConfig;
        use std::time::{Duration, Instant};

        let atom_table = AtomTable::default();
        let bif_table = BifTable::new();
        let mut sched = Scheduler::new(atom_table, bif_table).expect("qualified test VM clock");

        let config = PortConfig {
            program: "/bin/echo".to_string(),
            args: vec!["hi".to_string()],
            binary_mode: true,
            ..Default::default()
        };
        let owner = sched
            .vm_identity_domain()
            .mint_pid(1, 0)
            .expect("the synthetic owner fits this scheduler VM");
        let handle = tokio::runtime::Handle::current();
        sched
            .port_table_mut()
            .open_port(&config, owner, &handle)
            .expect("open /bin/echo port must succeed");

        let notify = Arc::clone(sched.port_table_mut().data_notify());
        let start = Instant::now();
        // The echo port will fire the notify within a few ms.
        tokio::time::timeout(Duration::from_millis(500), async move {
            notify.notified().await
        })
        .await
        .expect("port data_notify must fire within 500 ms, proving early wakeup is possible");
        let elapsed = start.elapsed();
        // Echo is local, so the generous bound leaves room for CI jitter.
        assert!(
            elapsed < Duration::from_millis(500),
            "port notify fired after {elapsed:?}; should be < 500ms (early wakeup path)"
        );
    }

    /// `park_for_io` wakes within `max_wait_ms` when port data arrives.
    ///
    /// This is a focused unit test for the no-timer idle-poll path introduced by
    /// the port idle-poll gap fix. `park_for_io(10)` should return in well under
    /// 100 ms when an `/bin/echo` port fires its `data_notify`.
    ///
    /// The invariant: a scheduler idle on port I/O with no pending timer must
    /// not busy-poll at 1 ms intervals. Instead it wakes via notify, which is
    /// what `park_for_io` does.
    ///
    /// OTP reference: `scheduler_wait` (`erl_process.c`) blocks until a pollset
    /// event wakes it when the run queue is empty and no timer is pending. DREAM's
    /// single-thread equivalent is `park_for_io` -- a notify-select bounded by
    /// `max_wait_ms` so the scheduler re-checks Store lanes for liveness.
    #[tokio::test]
    async fn park_for_io_wakes_on_port_data() {
        use dreamvm_port::PortConfig;
        use std::time::{Duration, Instant};

        let atom_table = AtomTable::default();
        let bif_table = BifTable::new();
        let mut sched = Scheduler::new(atom_table, bif_table).expect("qualified test VM clock");

        // Open an /bin/echo port so the port table is non-empty and `data_notify`
        // will fire as soon as the reader task delivers the first byte.
        let config = PortConfig {
            program: "/bin/echo".to_string(),
            args: vec!["idle-poll-test".to_string()],
            binary_mode: true,
            ..Default::default()
        };
        let owner = sched
            .vm_identity_domain()
            .mint_pid(1, 0)
            .expect("the synthetic owner fits this scheduler VM");
        let handle = tokio::runtime::Handle::current();
        sched
            .port_table_mut()
            .open_port(&config, owner, &handle)
            .expect("open /bin/echo port must succeed");

        // park_for_io(10) should return quickly: the echo port delivers its
        // output within a few ms, which fires notify_one and unblocks the select.
        // We give it a generous 200 ms window to account for CI jitter.
        let start = Instant::now();
        tokio::task::spawn_blocking(move || {
            sched.park_for_io(10);
        })
        .await
        .expect("park_for_io task must not panic");
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_millis(200),
            "park_for_io returned after {elapsed:?}; should be < 200 ms (notify-wakeup path)"
        );
    }

    // -----------------------------------------------------------------------
    // Active-mode socket-delivery idle wakeup seam (ssh-kex lane fix)
    // -----------------------------------------------------------------------

    /// The scheduler's construction-time waker registration deterministically
    /// pokes `socket_delivery_notify`, and `park_for_io` selects on it.
    ///
    /// This is the unit proof for the `{active, once}` idle-scheduler stall that
    /// blocked ssh DREAM-client <-> OTP-server handshakes: a buffered socket read
    /// landing on the reactor thread while the scheduler is parked idle
    /// (`park_for_io`) previously had NO deterministic notify, so the delivery
    /// sat until the next bounded re-poll. The fix mirrors the dist-inbox /
    /// port-data wakeup: a reader task fires a type-erased poke registered in the
    /// per-VM socket-delivery registry, which signals the scheduler's
    /// `socket_delivery_notify`; `park_for_io` now selects on it.
    ///
    /// This test exercises the seam itself (registry waker fan-out -> scheduler
    /// notify -> park wake) socket-free, so a failure pinpoints the mechanism
    /// rather than loopback timing; the end-to-end reader-task proof (a real
    /// loopback `{active, once}` delivery driving `spawn_socket_reader`) lives in
    /// `dreamvm-bif-inet`, where the socket internals are reachable.
    ///
    /// Failing-first contract: an armed registration is inserted so `park_for_io`
    /// takes the async notify-select path; the park is given a deliberately LARGE
    /// 2000 ms cap and the registry's `waker()` is then fired (standing in for
    /// the reader task). With the fix the poke wakes the park promptly; before
    /// it, `park_for_io` did not select on the socket notify, so it slept the
    /// full 2000 ms -- the assertion fails. The bound is generous-but-sub-cap, so
    /// any prompt wakeup passes and only a full-cap sleep (the bug) fails -- not a
    /// wall-clock-exact flaky assertion.
    #[tokio::test(flavor = "multi_thread")]
    async fn park_for_io_wakes_when_registry_waker_fires() {
        use dreamvm_resources::socket_delivery::{ActiveMode, SocketKind};
        use std::time::{Duration, Instant};

        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let registry = sched.socket_delivery_registry();
        let owner = sched
            .vm_identity_domain()
            .mint_pid(7, 0)
            .expect("active scheduler identity domain");
        let socket_term = dreamvm_resources::Resource::new_unregistered(()).as_resource_ref();
        let (_tx, rx) = std::sync::mpsc::channel();
        let id = registry
            .register(owner.clone(), socket_term, SocketKind::Tcp)
            .expect("the socket registration fits the VM-local id space");
        registry.arm(id, ActiveMode::Once, owner, Some(rx));

        let waker = registry.waker();
        let runtime = tokio::runtime::Handle::current();
        let start = Instant::now();
        let park = tokio::task::spawn_blocking(move || {
            let _runtime_guard = runtime.enter();
            sched.park_for_io(2000);
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        // Stand in for the reader task: fire the registry's fan-out waker.
        waker.wake();

        park.await.expect("park_for_io task must not panic");
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_millis(1000),
            "park_for_io returned after {elapsed:?}; the registry waker must poke \
             socket_delivery_notify and wake the park, NOT sleep the full cap"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn park_for_io_is_safe_inside_a_multithread_runtime() {
        use dreamvm_resources::socket_delivery::SocketKind;

        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let owner = sched
            .vm_identity_domain()
            .mint_pid(8, 0)
            .expect("active scheduler identity domain");
        let socket_term = dreamvm_resources::Resource::new_unregistered(()).as_resource_ref();
        sched
            .socket_delivery_registry()
            .register(owner, socket_term, SocketKind::Tcp);

        // `Handle::block_on` panics when called directly from an entered Tokio
        // runtime. The scheduler park must yield that worker before awaiting
        // its notify/timer select.
        sched.park_for_io(1);
    }

    /// The TIMER-park path (`park_until_next_timer`) also wakes promptly when a
    /// socket delivery fires, not only when a port fires.
    ///
    /// This is the ssh-handshake-stall fix for the parked-WITH-a-pending-timer
    /// case. OTP's `ssh_connection_handler` is a gen_statem that parks in
    /// `receive ... after StateTimeout` while it waits for the next kex packet:
    /// the run queue is empty AND a receive-timer is pending, so the scheduler
    /// enters `park_until_next_timer`, not `park_for_io`. gen_tcp sockets are
    /// resource-based (`socket_delivery`), not ports, so for a pure-socket
    /// client the port table is empty -- before the fix, `park_until_next_timer`
    /// selected only on the port-data notify under a `!port_table.is_empty()`
    /// gate, so a kex packet landing while parked sat until the (multi-second)
    /// StateTimeout fired -> the handshake stalled / timed out.
    ///
    /// Failing-first contract: a process is given a far-future timer-wheel
    /// deadline so `next_timer_deadline()` returns Some and the
    /// park actually sleeps toward it. An armed socket registration makes
    /// `park_until_next_timer` take the async notify-select path. The registry's
    /// `waker()` is then fired (standing in for the reader task delivering the
    /// kex packet). With the fix the socket notify wakes the park promptly; before
    /// it, the timer-park selected only on port data, so it slept toward the
    /// 5000 ms deadline -- the assertion fails. The 5000 ms timer is well clear of
    /// the 1000 ms bound, so any prompt socket wakeup passes and only a
    /// timer-deadline sleep (the bug) fails: not a wall-clock-exact flaky
    /// assertion, and the timer deadline is never delayed past its own deadline.
    #[tokio::test]
    async fn park_until_next_timer_wakes_when_socket_waker_fires() {
        use dreamvm_process::SpawnOpts;
        use dreamvm_resources::socket_delivery::{ActiveMode, SocketKind};
        use std::time::{Duration, Instant};

        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        // Admit a process and arm a far-future timer-wheel entry for it so
        // `next_timer_deadline()` returns Some and `park_until_next_timer` sleeps
        // toward that deadline rather than returning immediately.
        let pid = sched.test_admit_resident(SpawnOpts::default());
        // Arm a socket registration so `park_until_next_timer` takes the async
        // notify-select path (its gate requires an armed registration for a
        // pure-socket client with an empty port table).
        let registry = sched.socket_delivery_registry();
        let owner = resident_pid(&sched, &pid);
        let socket_term = dreamvm_resources::Resource::new_unregistered(()).as_resource_ref();
        let (_tx, rx) = std::sync::mpsc::channel();
        let id = registry
            .register(owner.clone(), socket_term, SocketKind::Tcp)
            .expect("the socket registration fits the VM-local id space");
        registry.arm(id, ActiveMode::Once, owner, Some(rx));

        let waker = registry.waker();
        let start = Instant::now();
        let park = tokio::task::spawn_blocking(move || {
            let mut sched = sched.drive_context();
            let deadline = dreamvm_timer::now_ms() + 5000;
            start_selected_test_timer(
                &mut sched,
                pid,
                deadline,
                OwnedTerm::portable_nil(),
                dreamvm_timer::DeliveryKind::ReceiveTimeout,
            );
            sched.park_until_next_timer();
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        // Stand in for the reader task delivering the kex packet: fire the
        // registry's fan-out waker, which pokes `socket_delivery_notify`.
        waker.wake();

        park.await
            .expect("park_until_next_timer task must not panic");
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_millis(1000),
            "park_until_next_timer returned after {elapsed:?}; a socket delivery must \
             wake the timer-parked scheduler promptly, NOT sleep toward the 5000 ms timer"
        );
    }

    /// The TIMER-park path (`park_until_next_timer`) wakes promptly on a
    /// CROSS-SCHEDULER inbox poke, not only on a port/socket delivery.
    ///
    /// This is the multi-scheduler wakeup-loss fix. At N>1 a sibling that routes
    /// a `CrossSchedSignal` (a send to a locally resident pid or a
    /// link/monitor/exit signal) onto this
    /// scheduler's inbox pokes its `sched_inbox_notify` so a parked target wakes
    /// "within one loop trip" (`multi-scheduler-runtime.md`). `do_park_for_io`
    /// already selected on that notify, but `do_park_until_next_timer` did not:
    /// the `run()`/`run_entry()` Drained arm prefers `park_until_next_timer`
    /// whenever ANY timer is pending, so a cross-scheduler send aimed at a
    /// scheduler that happened to hold a pending timer was stranded until that
    /// timer's (up to 60 s) deadline fired -- a fresh arrival routed cross-
    /// scheduler could wait out the whole timer interval before being admitted.
    ///
    /// Failing-first contract: a process is given a far-future timer-wheel
    /// deadline so `next_timer_deadline()` returns Some and the park sleeps
    /// toward it. A cross-scheduler outbox is installed (the N>1 marker) so the
    /// park takes the async notify-select path under the fix. The scheduler's
    /// `scheduler_inbox_notify()` is then fired (standing in for a sibling's
    /// route+poke). With the fix the inbox notify wakes the park promptly; before
    /// it, the timer-park ignored the inbox notify and slept toward the 5000 ms
    /// deadline -- the assertion fails. The 5000 ms timer is well clear of the
    /// 1000 ms bound, so any prompt wakeup passes and only a deadline sleep (the
    /// bug) fails: not a wall-clock-exact flaky assertion, and the timer deadline
    /// is never delayed past its own deadline.
    #[tokio::test]
    async fn park_until_next_timer_wakes_on_cross_scheduler_inbox_poke() {
        use dreamvm_process::SpawnOpts;
        use std::time::{Duration, Instant};

        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        // Admit a process and arm a far-future timer-wheel entry for it so
        // `next_timer_deadline()` returns Some and `park_until_next_timer` sleeps
        // toward that deadline rather than returning immediately.
        let pid = sched.test_admit_resident(SpawnOpts::default());
        // Install a minimal cross-scheduler outbox (home 0, a single self-sender,
        // trivial resolver) so `has_cross_sched_outbox()` is true -- the N>1 marker
        // that makes the park take the async notify-select path and listen on the
        // cross-scheduler inbox notify.
        let sender = sched.cross_sched_inbox_sender();
        sched.install_cross_sched_outbox(0, vec![sender], Box::new(|_| 0));

        let inbox_notify = sched.scheduler_inbox_notify();
        let start = Instant::now();
        let park = tokio::task::spawn_blocking(move || {
            let mut sched = sched.drive_context();
            let deadline = dreamvm_timer::now_ms() + 5000;
            start_selected_test_timer(
                &mut sched,
                pid,
                deadline,
                OwnedTerm::portable_nil(),
                dreamvm_timer::DeliveryKind::ReceiveTimeout,
            );
            sched.park_until_next_timer();
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        // Stand in for a sibling routing a CrossSchedSignal and poking our inbox.
        inbox_notify.notify_one();

        park.await
            .expect("park_until_next_timer task must not panic");
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_millis(1000),
            "park_until_next_timer returned after {elapsed:?}; a cross-scheduler inbox \
             poke must wake the timer-parked scheduler promptly, NOT sleep toward the \
             5000 ms timer"
        );
    }

    /// A final owner can disappear on any host thread after the scheduler has
    /// observed an empty finalizer queue. The resulting enqueue must wake a
    /// scheduler that is already parked toward a long timer deadline.
    ///
    /// This test deliberately retains a finalizable allocation while entering
    /// the park with an empty queue. Dropping it only after the park starts
    /// exercises the check-then-sleep race that a momentary
    /// `has_pending_finalizers()` gate cannot close.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn park_until_next_timer_wakes_for_late_resource_finalizer() {
        use dreamvm_process::SpawnOpts;
        use std::time::{Duration, Instant};

        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let pid = sched.test_admit_resident(SpawnOpts::default());
        let domain = sched.native_resource_domain();
        let mut transaction =
            dreamvm_resources::NativeResourceTransaction::new("finalizer_module", "park-test");
        transaction
            .register(
                dreamvm_resources::NativeResourceRegistration::new::<SchedulerFinalizerProbe>()
                    .with_name("scheduler-finalizer-park-probe")
                    .with_destructor(Some(scheduler_finalizer_probe)),
            )
            .unwrap();
        let set = Arc::new(
            transaction
                .finish()
                .bind_to_domain(Arc::clone(&domain), "finalizer_module"),
        );
        set.open_resource_types().unwrap();
        let callbacks = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        let resource = dreamvm_resources::NativeResourceArc::new(
            SchedulerFinalizerProbe {
                callbacks: Arc::clone(&callbacks),
                drops: Arc::clone(&drops),
            },
            set.lease_for::<SchedulerFinalizerProbe>().unwrap(),
            sched
                .vm_identity_domain()
                .mint_ref([2, 0, 0])
                .expect("active scheduler identity domain"),
        )
        .unwrap();

        let start = Instant::now();
        let parked_domain = Arc::clone(&domain);
        let parked_callbacks = Arc::clone(&callbacks);
        let park = tokio::task::spawn_blocking(move || {
            let mut sched = sched.drive_context();
            let deadline = dreamvm_timer::now_ms() + 5000;
            start_selected_test_timer(
                &mut sched,
                pid,
                deadline,
                OwnedTerm::portable_nil(),
                dreamvm_timer::DeliveryKind::ReceiveTimeout,
            );
            sched.park_until_next_timer();
            let pending_before_drain = parked_domain.has_pending_finalizers();
            let callbacks_before_drain =
                parked_callbacks.load(std::sync::atomic::Ordering::Relaxed);
            let drained = matches!(sched.run_one(), RunResult::Drained);
            sched
                .kernel
                .test_shutdown_residents_contained()
                .expect("the claimed blocking thread drains its resident graph");
            (pending_before_drain, callbacks_before_drain, drained)
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        drop(resource);

        let (pending_before_drain, callbacks_before_drain, drained) = park
            .await
            .expect("park_until_next_timer task must not panic");
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_millis(1000),
            "park_until_next_timer returned after {elapsed:?}; a late resource finalizer \
             must wake the timer-parked scheduler promptly"
        );
        assert!(pending_before_drain);
        assert_eq!(callbacks_before_drain, 0);

        assert!(drained);
        assert_eq!(callbacks.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert_eq!(drops.load(std::sync::atomic::Ordering::Relaxed), 1);
    }

    /// Port output drains through `drain_port_messages` after `park_for_io`
    /// yields (idle-poll gap fix, no-timer variant).
    ///
    /// The no-timer idle path uses `park_for_io` (a notify-select, 10 ms cap)
    /// instead of the old `thread::sleep(1 ms)` busy-poll. This test verifies
    /// that after one `park_for_io(10)` call, the port's reader task has had
    /// time to push its data into the channel and `drain_port_messages` returns
    /// non-empty output.
    ///
    /// A parked taskless resident owns the real port and receives its data
    /// through the selected scheduler delivery path after each I/O wake.
    ///
    /// OTP: `erts/emulator/beam/io.c` `deliver_read_message` -- the port driver
    /// delivers output to the owner's mailbox at every scheduler poll, regardless
    /// of whether the run queue is empty.
    #[tokio::test]
    async fn idle_scheduler_drains_port_output_after_park_for_io() {
        use dreamvm_port::PortConfig;

        let atom_table = AtomTable::default();
        let bif_table = BifTable::new();
        let mut sched = Scheduler::new(atom_table, bif_table).expect("qualified test VM clock");

        let owner = sched.test_admit_resident(SpawnOpts::default());

        // Open an /bin/echo port.  The reader task fires notify_one() and
        // sends a Data message into the channel within a few ms.
        let config = PortConfig {
            program: "/bin/echo".to_string(),
            args: vec!["idle-drain-test".to_string()],
            binary_mode: true,
            ..Default::default()
        };
        let handle = tokio::runtime::Handle::current();
        let port = sched
            .port_table_mut()
            .open_port(&config, owner.clone(), &handle)
            .expect("open /bin/echo port must succeed");

        // park_for_io yields to tokio so the reader task can deliver its byte.
        // After it returns, selected delivery must publish the data mailbox.
        let got_data = tokio::task::spawn_blocking(move || {
            sched
                .kernel
                .claim_resident_home()
                .expect("the I/O worker claims the moved scheduler before delivery");
            // Preserve the original bounded I/O parks and source turns.
            for _ in 0..10 {
                sched.park_for_io(10);
                for _ in 0..64 {
                    // Drive the real read episode through its ordinary Home consumer.
                    sched.run_one();
                    // Port output first enters the original staged arrival.
                    // Install that Action before the taskless mailbox fold.
                    if sched.kernel.resident_has_staged_ingress(&owner) {
                        assert!(matches!(
                            sched.kernel.drain_selected_resident_staging(&owner, None),
                            crate::process_kernel::ResidentStagedDrainOutcome::Drained { .. }
                        ));
                    }
                    sched.drain_taskless_process_work(&owner);
                    let message = match sched.test_take_mailbox_message(&owner) {
                        Ok(message) => message,
                        Err(
                            crate::process_kernel::SelectedFileDeviceMailboxTakeFailure::Source(
                                dreamvm_process::ResidentNativeMailboxTakeFailure::Pending,
                            ),
                        ) => continue,
                        Err(failure) => panic!("port mailbox detach failed: {failure:?}"),
                    };
                    if let Some(message) = message {
                        let message = dreamvm_etf::owned_to_etf(message).unwrap();
                        if let erly_etf::Term::Tuple(fields) = &message
                            && fields.len() == 2
                            && fields[0] == erly_etf::Term::Port(port.to_erly())
                            && fields[1]
                                == erly_etf::Term::Tuple(vec![
                                    erly_etf::Term::Atom(erly_symbols::Atom::known("data")),
                                    erly_etf::Term::Binary(b"idle-drain-test\n".to_vec()),
                                ])
                        {
                            return true;
                        }
                    }
                }
            }
            false
        })
        .await
        .expect("task must not panic");

        assert!(
            got_data,
            "selected port delivery must return exact data within 10 I/O parks"
        );
    }

    // -----------------------------------------------------------------------
    // Task #109: Embedded mode gates autoload
    // -----------------------------------------------------------------------

    /// In Embedded mode a `ModuleNotLoaded` miss must skip the disk search and
    /// arm `failed_autoload` directly.  The re-run then raises `undef` via the
    /// standard `autoload_already_failed` path.
    ///
    /// The module under test (`caller`) does a tail-call into `ghost:run/0`,
    /// which is not registered in the scheduler.  Two slots are driven:
    ///
    /// - Slot 1: `ModuleNotLoaded` -- scheduler arms `failed_autoload` and
    ///   re-enqueues -> `RunResult::Yielded`.
    /// - Slot 2: the re-run fires `autoload_already_failed`, the dispatch site
    ///   raises `undef`, the scheduler exits the process -> `RunResult::Exception`.
    ///
    /// OTP reference: `code.erl:ensure_loaded/1` embedded clause.
    #[test]
    fn embedded_mode_module_not_loaded_raises_undef_not_autoload() {
        let atom_table = AtomTable::default();

        // Module `caller`: tail-call into ghost:run/0.
        // Label 1: CallExtOnly ghost:run/0
        let (caller_mod, caller_fn) = make_module_with_atoms(
            &atom_table,
            "caller",
            "start",
            0,
            1,
            ["ghost", "run"],
            |[ghost_mod, run_fn]| {
                vec![
                    Instruction::Label { n: 1 },
                    Instruction::CallExtOnly {
                        arity: 0,
                        dest: ExtFunc {
                            module: ghost_mod,
                            function: run_fn,
                            arity: 0,
                            bif_slot: None,
                            import_index: None,
                        },
                    },
                ]
            },
        );

        let mut sched = make_scheduler_with_atom_table(atom_table);
        // Switch to Embedded mode: autoload must be skipped.
        sched.set_boot_mode(BootMode::Embedded);

        let pid = spawn_portable_test_module(
            &mut sched,
            caller_mod,
            EntryPoint {
                function: caller_fn,
                args: vec![],
            },
            SpawnOpts::default(),
        );

        // Slot 1: interpreter signals ModuleNotLoaded; embedded path arms
        // failed_autoload and re-enqueues the process.
        let slot1 = sched.run_one();
        assert!(
            matches!(slot1, RunResult::Yielded(ref p) if p == &pid),
            "slot 1 in Embedded mode must yield (re-enqueue for undef re-run); got {slot1:?}"
        );

        // Slot 2: failed_autoload is set; dispatch raises undef; process exits.
        let slot2 = sched.run_one();
        assert!(
            matches!(slot2, RunResult::Exception(ref p, _) if p == &pid),
            "slot 2 in Embedded mode must exit the process with undef; got {slot2:?}"
        );

        // Process must be gone from the table after the undef exit.
        assert!(
            !sched.test_contains_resident(&pid),
            "process must be removed from table after undef in Embedded mode"
        );
    }

    // Observe dispatch order separately from postlease return settlement.
    // A new PID outside the current stage fails immediately, even if a later
    // turn would eventually run the expected child. Repeated original owners
    // may settle their retained materialization or return between dispatches.
    fn next_spawn_order_dispatch(
        sched: &mut Scheduler,
        allowed_new: &[DreamPid],
        seen: &mut Vec<DreamPid>,
        completed: &mut Vec<DreamPid>,
    ) -> DreamPid {
        for _ in 0..64 {
            let result = sched.run_one();
            let pid = match result {
                RunResult::Yielded(pid) | RunResult::Waiting(pid) => pid,
                RunResult::Exited(pid, SchedulerExitReason::Normal, _) => {
                    assert!(
                        !completed.contains(&pid),
                        "one original terminal settles once"
                    );
                    completed.push(pid.clone());
                    pid
                }
                RunResult::Drained | RunResult::ResidentActionWait(_) => continue,
                other => panic!("unexpected spawn-order turn: {other:?}"),
            };
            if !seen.contains(&pid) {
                assert!(
                    allowed_new.contains(&pid),
                    "unexpected first dispatch {pid:?}; expected {allowed_new:?}"
                );
                seen.push(pid.clone());
                return pid;
            }
        }
        panic!("the next permitted PID must dispatch within bounded source turns");
    }

    fn finish_spawn_order_terminals(
        sched: &mut Scheduler,
        seen: &[DreamPid],
        completed: &mut Vec<DreamPid>,
    ) {
        for _ in 0..64 * seen.len() {
            if completed.len() == seen.len() {
                break;
            }
            match sched.run_one() {
                RunResult::Exited(pid, SchedulerExitReason::Normal, _) => {
                    assert!(seen.contains(&pid));
                    assert!(!completed.contains(&pid));
                    completed.push(pid);
                }
                RunResult::Yielded(pid) | RunResult::Waiting(pid) => assert!(seen.contains(&pid)),
                RunResult::Drained | RunResult::ResidentActionWait(_) => {}
                other => panic!("unexpected spawn terminal: {other:?}"),
            }
        }
        assert_eq!(
            completed.len(),
            seen.len(),
            "every dispatched fixture retains its normal terminal"
        );
    }

    /// A spawn-intent drain that activates the only resident makes the current
    /// scheduler turn non-empty. The same `run_one` must dispatch that child
    /// instead of returning a stale `Drained` snapshot to its runtime owner.
    #[test]
    fn empty_slot_dispatches_child_activated_by_spawn_intent_drain() {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("factorial"))
            .expect("parse factorial fixture");
        let module = dreamvm_ir::lower(&repr, &BifTable::new()).expect("lower factorial fixture");
        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        sched
            .activate_portable_module(Arc::new(module))
            .expect("activate exact factorial owner");

        let argument = dreamvm_term::OwnedTerm::portable_small(0)
            .expect("the factorial argument is one portable small integer");

        let child = sched
            .test_admit_pending_beam(
                SpawnOpts::default(),
                dreamvm_process::SpawnIntent::Mfa {
                    module: sched
                        .atom_table()
                        .intern("factorial")
                        .expect("intern factorial"),
                    function: sched.atom_table().intern("fact").expect("intern fact"),
                    args: vec![argument],
                },
            )
            .expect("pending BEAM child admission");

        let first = sched.run_one();
        assert!(
            matches!(first, RunResult::Exited(ref pid, SchedulerExitReason::Normal, _) | RunResult::Yielded(ref pid) | RunResult::Waiting(ref pid) if pid == &child),
            "spawn-intent activation must make the empty scheduler turn dispatchable; got {first:?}"
        );
        let mut completed = if matches!(first, RunResult::Exited(..)) {
            vec![child.clone()]
        } else {
            Vec::new()
        };
        finish_spawn_order_terminals(&mut sched, &[child], &mut completed);
    }

    /// A child activated after the first observer's slot dispatches before
    /// the already-runnable second observer. Return-source settlement may
    /// require further turns; those turns cannot conceal a new out-of-order PID.
    #[test]
    fn spawn_intent_child_precedes_existing_runnable_process() {
        let atom_table = AtomTable::default();

        // Build a trivial module that `child` will enter.  Register it so
        // `drain_spawn_intents` can resolve it by name via `module_table`.
        // `trivial_module` hardcodes the function name as "run".
        let child_mod_name = "child_mod";
        let (child_module, child_fn_idx) = trivial_module(&atom_table, child_mod_name, 0);
        let child_mod_name_idx = atom_table.intern(child_mod_name).unwrap();

        // Build a trivial module for the two observers.
        let (observer_module, _obs_fn_idx) = trivial_module(&atom_table, "observer_mod", 1);
        let mut sched = make_scheduler_with_atom_table(atom_table);

        // Publish the child module so drain_spawn_intents can resolve it.
        sched
            .activate_portable_module(Arc::new(child_module))
            .expect("activate pending child module");
        let observer_module = sched
            .activate_portable_module(Arc::new(observer_module))
            .expect("activate observer module");

        // Spawn observer_a and observer_b via the normal path so they are in
        // the run queue immediately.
        let observer_a = sched.spawn_activated_module(
            Arc::clone(&observer_module),
            EntryPoint {
                function: sched.env.atom_table.intern("run").unwrap(),
                args: vec![],
            },
            SpawnOpts::default(),
        );
        let observer_b = sched.spawn_activated_module(
            Arc::clone(&observer_module),
            EntryPoint {
                function: sched.env.atom_table.intern("run").unwrap(),
                args: vec![],
            },
            SpawnOpts::default(),
        );

        // Create `child` as a raw process entry with a spawn_intent -- this
        // models the state after `bif_spawn_link` returns but before the
        // scheduler has drained the intent into a Task.
        let child_pid = sched
            .test_admit_pending_beam(
                SpawnOpts::default(),
                dreamvm_process::SpawnIntent::Mfa {
                    module: child_mod_name_idx.clone(),
                    function: child_fn_idx.clone(),
                    args: vec![],
                },
            )
            .expect("pending BEAM child admission");

        let mut seen = Vec::new();
        let mut completed = Vec::new();
        assert_eq!(
            next_spawn_order_dispatch(
                &mut sched,
                std::slice::from_ref(&observer_a),
                &mut seen,
                &mut completed
            ),
            observer_a
        );
        assert_eq!(
            next_spawn_order_dispatch(
                &mut sched,
                std::slice::from_ref(&child_pid),
                &mut seen,
                &mut completed
            ),
            child_pid
        );
        assert_eq!(
            next_spawn_order_dispatch(
                &mut sched,
                std::slice::from_ref(&observer_b),
                &mut seen,
                &mut completed
            ),
            observer_b
        );
        finish_spawn_order_terminals(&mut sched, &seen, &mut completed);
    }

    #[test]
    fn spawn_intent_does_not_borrow_code_from_an_unrelated_task() {
        let atom_table = AtomTable::default();
        let (resident_module, resident_run) = trivial_module(&atom_table, "resident", 0);
        let missing_module = atom_table.intern("missing_target").unwrap();

        let mut sched = make_scheduler_with_atom_table(atom_table);
        sched.set_boot_mode(BootMode::Embedded);

        // Direct low-level spawns do not register their module in the shared
        // code table. Keep one such task resident so the fallback lookup is
        // exercised when the child names a different, unavailable module.
        let resident = spawn_portable_test_module(
            &mut sched,
            resident_module,
            EntryPoint {
                function: resident_run.clone(),
                args: vec![],
            },
            SpawnOpts::default(),
        );
        let child = sched
            .test_admit_pending_beam(
                SpawnOpts::default(),
                dreamvm_process::SpawnIntent::Mfa {
                    module: missing_module,
                    function: resident_run,
                    args: vec![],
                },
            )
            .expect("pending BEAM child admission");

        let result = sched.run_one();
        assert!(
            matches!(result, RunResult::Exited(ref pid, SchedulerExitReason::Normal, _) | RunResult::Yielded(ref pid) | RunResult::Waiting(ref pid) if pid == &resident),
            "the unrelated resident must dispatch first; got {result:?}"
        );
        let mut resident_completed = matches!(result, RunResult::Exited(..));
        for _ in 0..64 {
            if resident_completed && !sched.test_contains_resident(&child) {
                break;
            }
            match sched.run_one() {
                RunResult::Exited(pid, SchedulerExitReason::Normal, _) => {
                    assert_eq!(
                        pid, resident,
                        "the missing child cannot execute unrelated code"
                    );
                    assert!(!resident_completed);
                    resident_completed = true;
                }
                RunResult::Exception(pid, _) => assert_eq!(pid, child),
                RunResult::Yielded(pid) | RunResult::Waiting(pid) => {
                    assert!(pid == child || pid == resident)
                }
                RunResult::Drained | RunResult::ResidentActionWait(_) => {}
                other => panic!("unexpected unavailable-spawn turn: {other:?}"),
            }
        }
        assert!(
            resident_completed,
            "the original unrelated resident returns normally"
        );
        assert!(
            !sched.test_contains_resident(&child),
            "an unavailable spawn target must exit undef instead of borrowing unrelated code"
        );
    }

    /// Each finite front-inserted batch dispatches all its children before
    /// the previously queued observer. Repeated retained-source turns remain
    /// bounded, and both observers dispatch before the next stage completes.
    #[test]
    fn enqueue_front_batch_does_not_starve_pre_queued_process() {
        let atom_table = AtomTable::default();

        // A module for the "driver" slots -- exits immediately (trivial_module).
        let (driver_module, _) = trivial_module(&atom_table, "driver_mod", 0);
        // A module for B / driver2 -- same shape, distinct name for clarity.
        let (observer_module, _) = trivial_module(&atom_table, "observer_mod", 1);

        // A module for the children.
        let child_mod_name = "child_mod";
        let (child_module, child_fn_idx) = trivial_module(&atom_table, child_mod_name, 2);
        let child_mod_name_idx = atom_table.intern(child_mod_name).unwrap();

        let mut sched = make_scheduler_with_atom_table(atom_table);

        // Publish each execution module through the joined activation owner.
        sched
            .activate_portable_module(Arc::new(child_module))
            .expect("activate pending child module");
        let driver_module = sched
            .activate_portable_module(Arc::new(driver_module))
            .expect("activate driver module");
        let observer_module = sched
            .activate_portable_module(Arc::new(observer_module))
            .expect("activate observer module");

        // Enqueue `driver` and B via the normal path.
        let driver = sched.spawn_activated_module(
            Arc::clone(&driver_module),
            EntryPoint {
                function: sched.env.atom_table.intern("run").unwrap(),
                args: vec![],
            },
            SpawnOpts::default(),
        );
        let b = sched.spawn_activated_module(
            Arc::clone(&observer_module),
            EntryPoint {
                function: sched.env.atom_table.intern("run").unwrap(),
                args: vec![],
            },
            SpawnOpts::default(),
        );

        // Create C1..C10 with spawn_intents (not yet active in Store lanes).
        let mut child_pids: Vec<DreamPid> = Vec::with_capacity(10);
        for _ in 0..10 {
            let pid = sched
                .test_admit_pending_beam(
                    SpawnOpts::default(),
                    dreamvm_process::SpawnIntent::Mfa {
                        module: child_mod_name_idx.clone(),
                        function: child_fn_idx.clone(),
                        args: vec![],
                    },
                )
                .expect("pending BEAM child admission");
            child_pids.push(pid);
        }

        let mut seen = Vec::new();
        let mut completed = Vec::new();
        assert_eq!(
            next_spawn_order_dispatch(
                &mut sched,
                std::slice::from_ref(&driver),
                &mut seen,
                &mut completed
            ),
            driver
        );
        let mut seen_children = std::collections::HashSet::new();
        for _ in 0..child_pids.len() {
            let pid = next_spawn_order_dispatch(&mut sched, &child_pids, &mut seen, &mut completed);
            assert!(seen_children.insert(pid.local_parts(sched.vm_identity_domain()).unwrap()));
        }
        assert_eq!(seen_children.len(), child_pids.len());

        // Pre-load D1..D10 spawn intents BEFORE B's slot.  When B exits,
        // drain fires and these are front-inserted ahead of driver2.
        let d_mod_name = "d_child_mod";
        let (d_child_module, d_fn_idx) =
            trivial_module(&sched.env.atom_table.clone(), d_mod_name, 3);
        let d_mod_name_idx = sched.env.atom_table.intern(d_mod_name).unwrap();
        sched
            .activate_portable_module(Arc::new(d_child_module))
            .expect("activate second pending child module");

        let mut d_child_pids: Vec<DreamPid> = Vec::with_capacity(10);
        for _ in 0..10 {
            let pid = sched
                .test_admit_pending_beam(
                    SpawnOpts::default(),
                    dreamvm_process::SpawnIntent::Mfa {
                        module: d_mod_name_idx.clone(),
                        function: d_fn_idx.clone(),
                        args: vec![],
                    },
                )
                .expect("pending BEAM child admission");
            d_child_pids.push(pid);
        }

        // driver2 is enqueued AFTER B; it will be pushed back by the D batch.
        let driver2 = sched.spawn_activated_module(
            driver_module,
            EntryPoint {
                function: sched.env.atom_table.intern("run").unwrap(),
                args: vec![],
            },
            SpawnOpts::default(),
        );

        assert_eq!(
            next_spawn_order_dispatch(
                &mut sched,
                std::slice::from_ref(&b),
                &mut seen,
                &mut completed
            ),
            b
        );
        let mut seen_d = std::collections::HashSet::new();
        for _ in 0..d_child_pids.len() {
            let pid =
                next_spawn_order_dispatch(&mut sched, &d_child_pids, &mut seen, &mut completed);
            assert!(seen_d.insert(pid.local_parts(sched.vm_identity_domain()).unwrap()));
        }
        assert_eq!(seen_d.len(), d_child_pids.len());
        assert_eq!(
            next_spawn_order_dispatch(
                &mut sched,
                std::slice::from_ref(&driver2),
                &mut seen,
                &mut completed
            ),
            driver2
        );
        finish_spawn_order_terminals(&mut sched, &seen, &mut completed);
    }

    // -----------------------------------------------------------------------
    // gc_x_root_extent: BEAM live-register narrowing for the GC root scan
    //
    // The interpreter records `live` from `gc_bif1/2/3`, `allocate`, and
    // `test_heap` into `ProcessImpl::gc_live_hint`. The slot-boundary GC
    // calls `gc_x_root_extent` to decide how many X-registers to trace.
    // Tracing the full 1024-slot file over-conserves resources (binaries,
    // closures) sitting in dead registers -- a silent BEAM divergence
    // observable via `process_info(Pid, binary)`.
    // -----------------------------------------------------------------------

    #[test]
    fn gc_x_root_extent_narrows_when_hint_is_set() {
        // Live=3: the GC must walk x[0]..x[2] only; x[3..1024] are dead.
        assert_eq!(gc_x_root_extent(Some(3), 1024), 3);
    }

    #[test]
    fn gc_x_root_extent_falls_back_to_full_register_file_when_hint_is_none() {
        // No hint: conservative full scan. Correctness-equivalent to OTP,
        // just less precise -- never drops a live root.
        assert_eq!(gc_x_root_extent(None, 1024), 1024);
    }

    #[test]
    fn gc_x_root_extent_zero_live_means_zero_roots() {
        // Some opcodes legitimately emit live=0 (e.g. an `allocate {N, 0}`
        // at function entry before any arg-register has been read). The
        // GC must not over-walk -- x_regs[..0] is the empty slice.
        assert_eq!(gc_x_root_extent(Some(0), 1024), 0);
    }

    #[test]
    fn gc_x_root_extent_clamps_to_register_file_size() {
        // Defence in depth: even if the interpreter ever recorded a `live`
        // value larger than the register file (which `record_gc_live`
        // already clamps), the scheduler must not slice past the end.
        assert_eq!(gc_x_root_extent(Some(5000), 1024), 1024);
    }
}
