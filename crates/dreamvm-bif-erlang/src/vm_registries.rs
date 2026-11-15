//! Per-VM mutable state used by synchronous BIFs and runtime observers.
//!
//! ## Cross-VM isolation contract
//!
//! Each VM owns one [`VmRegistries`] inside an `Arc`, shared by its scheduler
//! threads. A scheduler installs that Arc into the private `CURRENT_VM`
//! thread-local at slot entry and clears it at slot exit. Synchronous BIFs resolve the VM through that context. Async and
//! off-slot runtime work must capture the owning `Arc` explicitly.
//!
//! ## Installed context
//!
//! Selected process callbacks borrow explicit VM capabilities through their
//! process context. Synchronous observers that require the dispatch window
//! borrow the scheduler's installed registry. Missing context is an invariant
//! failure; no process-wide registry is created. Async and off-slot work
//! retain an explicit handle to the same owner.
//!
//! ## Off-slot access
//!
//! The daemon's `seed_default_cookie`, `seed_node_alive`, and
//! `seed_live_node` calls take an explicit `&Arc<VmRegistries>`: the daemon
//! gets it from `Scheduler::vm_registries()`. This means pre-slot seeds write
//! into the scheduler's actual Arc. Daemon queues and snapshots likewise use
//! APIs that accept an explicit VM handle.
//!
//! ## What is NOT in here
//!
//! The per-VM socket-delivery registry (`SocketDeliveryRegistry`) and the
//! per-VM async-BIF attribution state (`AsyncBifVmState`) live in
//! `dreamvm-resources`, not on this struct. Those modules already live there,
//! and the `Scheduler` owns one `Arc` of each alongside the `Arc<VmRegistries>`
//! here, installing all three into thread-locals at slot start.

pub use dreamvm_timer::{ClockError, TimeWarpMode, VmClock};

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};

use dreamvm_process::SpawnDefaultsStore;
use dreamvm_trace::registry::SessionMap;

#[derive(Default)]
struct SelectedProfileDeliveryOrder {
    next: u64,
    canceled: std::collections::BTreeSet<u64>,
}

/// Local destination of OTP system-profile events.

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SelectedSystemProfileTarget {
    /// A live local BEAM process.
    Process(dreamvm_term::Pid),
    /// A live local port, delivered through the port trace route.
    Port(dreamvm_term::Port),
}

/// OTP's three timestamp forms for a profile event.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectedSystemProfileTimestamp {
    /// Wall-clock `{MegaSeconds, Seconds, Microseconds}`.
    Now,
    /// Monotonic native-unit integer.
    Monotonic,
    /// Monotonic integer and unique sequence pair.
    StrictMonotonic,
}

/// Heap-independent, VM-wide system-profile setting.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectedSystemProfileConfig {
    /// Exact local destination identity.
    pub target: SelectedSystemProfileTarget,
    /// Emit runnable-process transitions.
    pub runnable_procs: bool,
    /// Emit runnable-port transitions.
    pub runnable_ports: bool,
    /// Emit exclusive port transitions.
    pub exclusive: bool,
    /// Emit scheduler busy and idle transitions.
    pub scheduler: bool,
    /// Timestamp form, which is not echoed by `system_profile/0`.
    pub timestamp: SelectedSystemProfileTimestamp,
}

#[derive(Default)]
struct SelectedTraceSessionRetirements {
    pending: Vec<u64>,
    reserved: usize,
}

/// One allocation-free finalizer slot reserved before a selected trace
/// session becomes visible. Dropping an unpublished handle releases the slot;
/// dropping an armed handle enqueues its ID for scheduler-owned retirement.
pub struct SelectedTraceSessionRetirementReservation {
    vm: std::sync::Weak<VmRegistries>,
    queued: AtomicBool,
}

impl SelectedTraceSessionRetirementReservation {
    /// Enqueue one final-handle retirement without acquiring the trace lock.
    ///
    /// # Panics
    ///
    /// Panics if the reserved finalizer slot is absent or its queue is full.
    pub fn enqueue(&self, id: u64) {
        let Some(vm) = self.vm.upgrade() else {
            return;
        };
        let mut retirements = vm
            .selected_trace_session_retirements
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(retirements.reserved > 0);
        assert!(retirements.pending.len() < retirements.pending.capacity());
        retirements.pending.push(id);
        // Published before the wakers run: a scheduler that read zero without
        // the lock is woken below and reads the new count on its next pass.
        vm.pending_selected_trace_session_retirements
            .fetch_add(1, Ordering::Release);
        retirements.reserved -= 1;
        self.queued.store(true, Ordering::Release);
        drop(retirements);
        let wakers = vm
            .selected_trace_session_retirement_wakers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for wake in wakers.iter() {
            wake();
        }
    }
}

impl Drop for SelectedTraceSessionRetirementReservation {
    fn drop(&mut self) {
        if self.queued.load(Ordering::Acquire) {
            return;
        }
        if let Some(vm) = self.vm.upgrade() {
            let mut retirements = vm
                .selected_trace_session_retirements
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            retirements.reserved -= 1;
        }
    }
}

/// The scalar destination accepted by OTP for emulator error reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SystemLoggerDestination {
    /// Resolve the registered `logger` process when delivering a report.
    Registered,
    /// Discard emulator reports.
    Disabled,
    /// Deliver to one exact local process identity.
    Pid(dreamvm_term::Pid),
}

/// Outcome of attempting to commit a system logger destination update.
#[derive(Debug, PartialEq, Eq)]
pub enum CommitSystemLoggerError<E> {
    /// The user render closure failed with an error.
    Render(E),
    /// Another thread changed the system logger destination while the render was running.
    Interrupted {
        /// The destination observed when the commit check failed.
        current: SystemLoggerDestination,
    },
}

impl<E> From<E> for CommitSystemLoggerError<E> {
    fn from(error: E) -> Self {
        Self::Render(error)
    }
}

/// Mutable `erlang:system_flag/2` values that belong to one VM.
///
/// The system logger retains only a rootless scalar or PID identity. The
/// CPU-topology value retains one canonical owned term until replacement.
pub struct SystemFlagState {
    system_logger: std::sync::Mutex<SystemLoggerDestination>,
    identity_domain: dreamvm_term::VmIdentityDomain,
    selected_setter: std::sync::Mutex<u64>,
    trace_control_word: std::sync::Mutex<u32>,

    cpu_topology: std::sync::Mutex<dreamvm_term::OwnedTerm>,

    cpu_topology_generation: AtomicU64,

    outstanding_system_requests_limit: AtomicUsize,
}

impl SystemFlagState {
    fn new(identity_domain: dreamvm_term::VmIdentityDomain) -> Self {
        Self {
            // `logger`, not `undefined`: the emulator boots with the kernel
            // `logger` process as its system logger and only ever leaves that
            // atom when `logger_proxy` claims the role.
            // OTP: `erl_trace.c::erts_init_trace` --
            // `erts_atomic_init_nob(&system_logger, am_logger)`.
            system_logger: std::sync::Mutex::new(SystemLoggerDestination::Registered),
            identity_domain,
            selected_setter: std::sync::Mutex::new(0),
            trace_control_word: std::sync::Mutex::new(0),

            cpu_topology: std::sync::Mutex::new(dreamvm_term::OwnedTerm::portable_atom(
                erly_symbols::Atom::known("undefined"),
            )),

            cpu_topology_generation: AtomicU64::new(0),

            outstanding_system_requests_limit: AtomicUsize::new(64),
        }
    }

    /// Whether one PID belongs to this VM's local identity domain.
    #[must_use]
    pub fn accepts_system_logger_pid(&self, pid: &dreamvm_term::Pid) -> bool {
        pid.local_parts(&self.identity_domain).is_some()
    }

    /// Render and install the prior value before publishing `next`.
    /// The render callback executes outside the system logger lock.
    /// If an intervening writer changed the destination while rendering,
    /// returns [`CommitSystemLoggerError::Interrupted`] without changing
    /// the destination.
    ///
    /// # Errors
    ///
    /// Returns [`CommitSystemLoggerError::Render`] on callback error, or
    /// [`CommitSystemLoggerError::Interrupted`] if the destination changed
    /// concurrently.
    pub fn commit_system_logger_after<R, E>(
        &self,
        next: SystemLoggerDestination,
        render: impl FnOnce(SystemLoggerDestination) -> Result<R, E>,
    ) -> Result<R, CommitSystemLoggerError<E>> {
        let previous = self.lock_system_logger().clone();
        let result = render(previous.clone())?;
        let mut current = self.lock_system_logger();
        if *current == previous {
            *current = next;
            Ok(result)
        } else {
            Err(CommitSystemLoggerError::Interrupted {
                current: current.clone(),
            })
        }
    }

    /// Atomically replace the destination for the emulator's dead-PID reset.
    ///
    pub fn swap_system_logger_destination(
        &self,
        next: SystemLoggerDestination,
    ) -> SystemLoggerDestination {
        std::mem::replace(&mut *self.lock_system_logger(), next)
    }

    /// Capture the exact rootless destination selected for a report or BIF.
    ///
    #[must_use]
    pub fn system_logger_destination(&self) -> SystemLoggerDestination {
        self.lock_system_logger().clone()
    }

    /// The destination is a plain value replaced only after its result is
    /// rendered, so a panic under the guard cannot leave it half-written.
    /// Recover a poisoned lock instead of spreading one contained panic to
    /// every scheduler that reports an uncaught exception.
    fn lock_system_logger(&self) -> std::sync::MutexGuard<'_, SystemLoggerDestination> {
        self.system_logger
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Borrow the revision of this VM's scalar flag publication order.
    ///
    /// Snapshot under this guard, prepare heap results after releasing it,
    /// then recheck the revision before terminal installation and mutation.
    /// Successful scalar writers advance the revision while holding the guard.
    ///
    /// # Panics
    ///
    /// Panics if the system-flag setter lock is poisoned.
    pub fn lock_selected_setter(&self) -> std::sync::MutexGuard<'_, u64> {
        self.selected_setter
            .lock()
            .expect("system flag setter lock poisoned")
    }

    /// Retain the canonical topology for processing outside its owner lock.
    ///
    /// # Panics
    ///
    /// Panics if the CPU-topology lock is poisoned.
    pub fn cpu_topology_snapshot(&self) -> dreamvm_term::OwnedTerm {
        self.cpu_topology
            .lock()
            .expect("CPU topology lock poisoned")
            .clone()
    }

    /// Prepare the prior topology outside its lock, then install and replace.
    ///
    /// Preparation may allocate, reenter the setter, or retire resources. An
    /// intervening setter retries preparation against the new generation.
    /// Installation must only publish its prepared terminal, without resource
    /// callbacks. Refusal returns the incoming owner for retirement outside
    /// every owner lock; success likewise returns the displaced owner.
    ///
    /// # Errors
    ///
    /// Returns the preparation or installation error with the unchanged incoming owner.
    ///
    /// # Panics
    ///
    /// Panics if the CPU-topology lock is poisoned.
    pub fn commit_cpu_topology_after<C, R, E>(
        &self,
        next: dreamvm_term::OwnedTerm,
        mut prepare: impl FnMut(&dreamvm_term::OwnedTerm) -> Result<C, E>,
        install: impl FnOnce(C) -> Result<R, E>,
    ) -> Result<(R, dreamvm_term::OwnedTerm), (E, dreamvm_term::OwnedTerm)> {
        loop {
            let (prior, generation) = {
                let current = self
                    .cpu_topology
                    .lock()
                    .expect("CPU topology lock poisoned");
                (
                    current.clone(),
                    self.cpu_topology_generation.load(Ordering::Relaxed),
                )
            };
            let prepared = match prepare(&prior) {
                Ok(prepared) => prepared,
                Err(error) => return Err((error, next)),
            };
            drop(prior);
            let mut current = self
                .cpu_topology
                .lock()
                .expect("CPU topology lock poisoned");
            if self.cpu_topology_generation.load(Ordering::Relaxed) != generation {
                drop(current);
                drop(prepared);
                continue;
            }
            let result = match install(prepared) {
                Ok(result) => result,
                Err(error) => return Err((error, next)),
            };
            let displaced = std::mem::replace(&mut *current, next);
            self.cpu_topology_generation.fetch_add(1, Ordering::Relaxed);
            return Ok((result, displaced));
        }
    }
    /// Read this VM's trace control word (`db_get_trace_control_word` in OTP).
    ///
    /// # Panics
    ///
    /// Panics if the trace-control-word lock is poisoned.
    #[must_use]
    pub fn trace_control_word(&self) -> u32 {
        *self
            .trace_control_word
            .lock()
            .expect("trace control word lock poisoned")
    }

    /// Prepare a prior result outside the owner lock, then publish and replace.
    ///
    /// Preparation may allocate or retire resources and can be repeated after
    /// an intervening setter. Installation must only publish the prepared
    /// result; it must not allocate, run callbacks, or reenter this owner.
    /// A refusal preserves the word. Both system flags and match-spec setters
    /// use this same VM-local transaction, as OTP's `db_set_trace_control_word`.
    ///
    /// # Errors
    ///
    /// Returns the preparation or installation error without changing the word.
    ///
    /// # Panics
    ///
    /// Panics if the trace-control-word lock is poisoned.
    pub fn commit_trace_control_word_after<C, R, E>(
        &self,
        value: u32,
        mut prepare: impl FnMut(u32) -> Result<C, E>,
        install: impl FnOnce(C) -> Result<R, E>,
    ) -> Result<R, E> {
        loop {
            let prior = self.trace_control_word();
            let prepared = prepare(prior)?;
            let mut current = self
                .trace_control_word
                .lock()
                .expect("trace control word lock poisoned");
            if *current != prior {
                drop(current);
                drop(prepared);
                continue;
            }
            let result = install(prepared)?;
            *current = value;
            return Ok(result);
        }
    }

    /// Read the current outstanding-system-request limit.
    #[must_use]
    pub fn outstanding_system_requests_limit(&self) -> usize {
        self.outstanding_system_requests_limit
            .load(Ordering::Acquire)
    }

    /// Replace the outstanding-system-request limit and return its prior value.
    pub fn swap_outstanding_system_requests_limit(&self, value: usize) -> usize {
        self.outstanding_system_requests_limit
            .swap(value, Ordering::AcqRel)
    }
}

/// Original lifecycle authority for the canonical cookie data.
#[derive(Default, PartialEq, Eq)]
pub enum CookieOwner {
    /// Native-only runtimes use their original explicit seed directly.
    #[default]
    Native,
    /// The supervised auth owner has retired and cannot serve cookie calls.
    Absent,
}

/// Immutable original input for each loaded auth process birth.
///
/// This seed is not consulted by cookie queries or handshake selection.
#[derive(Clone)]
pub enum AuthLaunchInitialization {
    /// Run the loaded OTP initializer with its original file and init inputs.
    Otp,
    /// Initialize the real auth state from the host-selected atom seed.
    Configured {
        /// Original default cookie, including the explicit empty atom.
        cookie: erly_symbols::Atom,
        /// Original per-node atom overrides, independent of later mutations.
        peers: std::sync::Arc<[(erly_symbols::Atom, erly_symbols::Atom)]>,
    },
}

/// Original unmanaged cookie capability and immutable auth launch input.
///
/// Managed values live only in the loaded auth process and its actual ETS table.
/// Native-only hosts retain their original selected term store and atom boundary.
pub struct CookieStore {
    /// Original launch input captured once before any managed child runs.
    pub auth_launch: OnceLock<Result<AuthLaunchInitialization, CookieProjectionError>>,
    /// Whether an unmanaged host may consult the original native values.
    pub owner: CookieOwner,
    /// An absent launch seed differs from the explicitly empty cookie atom.
    pub default_cookie: Option<dreamvm_term::OwnedTerm>,
    /// Original unmanaged per-node cookie overrides.
    pub per_node: dreamvm_term::PersistentMapStore,
}

/// A cookie cannot be supplied to the text-based distribution protocol.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CookieProjectionError {
    /// The selected cookie is not an atom.
    InvalidCookie,
    /// Original cookie storage or lookup is unavailable.
    Unavailable,
}

impl std::fmt::Display for CookieProjectionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidCookie => "the selected distribution cookie is not an atom",
            Self::Unavailable => "the original cookie store is unavailable",
        })
    }
}

impl std::error::Error for CookieProjectionError {}

impl CookieStore {
    fn new(identity: dreamvm_term::VmIdentityDomain) -> Self {
        Self {
            owner: CookieOwner::Native,
            auth_launch: OnceLock::new(),
            default_cookie: None,
            per_node: dreamvm_term::PersistentMapStore::new_dynamic(identity),
        }
    }

    /// Project an optional original cookie without substituting for invalid data.
    ///
    /// # Errors
    ///
    /// Returns `InvalidCookie` for a present non-atom value.
    pub fn project(
        value: Option<&dreamvm_term::OwnedTerm>,
    ) -> Result<Option<String>, CookieProjectionError> {
        value
            .map(|value| {
                value
                    .as_portable_atom()
                    .map(|atom| atom.as_str().to_owned())
                    .ok_or(CookieProjectionError::InvalidCookie)
            })
            .transpose()
    }

    /// Read one exact peer override or the original default.
    ///
    /// # Errors
    ///
    /// Returns `Unavailable` if the original exact-key lookup cannot complete.
    pub fn cookie_for(
        &self,
        key: erly_symbols::Atom,
    ) -> Result<Option<dreamvm_term::OwnedTerm>, CookieProjectionError> {
        let key = dreamvm_term::PersistentRoot::inline(dreamvm_term::PortableImmediate::atom(key));
        match self
            .per_node
            .lookup_root(&key)
            .ok_or(CookieProjectionError::Unavailable)?
        {
            Some(value) => {
                let atom = value
                    .as_inline()
                    .and_then(dreamvm_term::PortableImmediate::as_atom)
                    .ok_or(CookieProjectionError::InvalidCookie)?;
                Ok(Some(dreamvm_term::OwnedTerm::portable_atom(atom.clone())))
            }
            None => Ok(self.default_cookie.clone()),
        }
    }
}

/// The per-VM states migrated from `lifecycle.rs` + `trace.rs` statics
/// to per-Scheduler ownership.
pub struct VmRegistries {
    /// Original allocation accounting owner, shared by every sibling scheduler.
    /// Complete context and used-block qualification precede query support.
    pub memory_accounting: dreamvm_alloc::VmAccounting,
    /// The sole paired clock shared by this VM and all sibling schedulers.
    pub clock: Arc<dreamvm_timer::VmClock>,
    /// Exact VM clock-monitor locator cohort shared with the process owner.
    pub clock_monitors: Arc<dreamvm_process::clock_monitor::ClockMonitorRegistry>,
    /// Per-VM source for `erlang:unique_integer/{0,1}`.
    pub(crate) unique_integer_counter: AtomicU64,
    /// Canonical VM identity domain for references minted by selected BIFs.
    identity_domain: dreamvm_term::VmIdentityDomain,
    /// Weak same-VM recovery authority for canonical atomics references.
    pub(crate) atomics_magic_references: Arc<crate::erts_internal::AtomicsMagicReferenceDomain>,
    /// Weak same-VM recovery authority for canonical counters references.
    pub(crate) counters_magic_references: Arc<crate::counters::CountersMagicReferenceDomain>,
    /// DREAM offloads submitted by this VM and the ceiling declared by its
    /// runtime composition.
    pub blocking_pool: Arc<dreamvm_resources::blocking_pool::BlockingPoolAccounting>,
    /// Validated module images awaiting `finish_loading/1`. Sibling schedulers
    /// share this owner; independent and recreated VMs do not.
    pub prepared_code: Arc<crate::prepared_code::PreparedCodeRegistry>,
    /// Weak same-VM recovery of compiled regex programs. Typed payloads retain
    /// programs; serialized identities and this registry do not.
    pub(crate) regex_programs: Arc<crate::regex_registry::RegexRegistry>,
    /// Completed collection count and reclaimed-cell words for this VM.
    /// Sibling schedulers share the owner; independent VMs do not.
    pub gc_accounting: Arc<dreamvm_gc::GcAccounting>,
    /// VM-lifetime totals, epochs, and destructive last-call baselines used by
    /// `erlang:statistics(wall_clock | runtime | reductions |
    /// exact_reductions)`. Shared by sibling schedulers, never between VMs.
    pub runtime_metrics: Arc<dreamvm_resources::runtime_metrics::RuntimeMetrics>,
    /// Mutable `system_flag/2` values and heap-independent logger destinations.
    pub system_flags: Arc<SystemFlagState>,
    /// Sole scheduler binding policy and realized assignments for this VM.
    pub scheduler_bindings: dreamvm_process::SchedulerBindings,
    /// Defaults applied to processes spawned by this VM and the stacktrace
    /// depth consulted while its scheduler slot is active.
    pub spawn_defaults: Arc<SpawnDefaultsStore>,
    /// Cookie store consulted by `erlang:get_cookie/{0,1}` and written by
    /// `erlang:set_cookie/{1,2}`.
    pub cookies: Arc<RwLock<CookieStore>>,
    /// `true` once the host distribution owner has activated ingress. This
    /// gates disconnect and connection requests; OTP's BEAM `is_alive/0`
    /// derives its answer from `node/0` and the persistent-term dynamic key.
    pub is_alive: std::sync::atomic::AtomicBool,
    /// Whether this VM enabled OTP's process debugger at boot with `+D`.
    /// Independent VMs retain independent debugger capability state.
    debugger_enabled: AtomicBool,
    /// Whether debugger line breakpoints are enabled (defaults to true,
    /// matching OTP's ERTS_DEBUGGER_LINE_BREAKPOINTS flag `+Dibpl true|false`).
    debugger_line_breakpoints: AtomicBool,
    /// Current VM-wide code coverage mode (`none | function | function_counters | line | line_counters`).
    /// Defaults to `CoverageMode::None` (0).
    coverage_mode: AtomicU8,
    /// This VM's virtual clock (testing-experience pillar 3). Disabled by
    /// default, so time reads fall through to the real OS clock. A
    /// test-capability VM freezes/advances it; the scheduler installs it into
    /// the `dreamvm-timer` thread-local each slot so `erlang:monotonic_time`,
    /// the wall-clock BIFs, and timer firing all observe virtual time.
    pub virtual_clock: std::sync::Arc<dreamvm_timer::VirtualClock>,
    /// Whether this VM was constructed with the virtual-clock test capability.
    /// Set once at construction; when false (every production VM) the scheduler
    /// installs no virtual clock, so the time-read fast path is unchanged and the
    /// surface is absent. Gating the install here keeps `now_ns()` free of an
    /// enabled-check on production threads.
    pub virtual_clock_capable: std::sync::atomic::AtomicBool,
    /// The construction-time test capability tags enabled for this VM (ADR
    /// 0036), e.g. `["clock"]`. Empty on every production VM. This is the
    /// runtime record of the same set that built the BIF table, so introspection
    /// (`function_exported/3`, `is_builtin/3`) can report a capability-gated BIF
    /// as present only on a VM that enabled its tag -- keeping "absent means
    /// absent" coherent across dispatch and introspection. Set once at
    /// construction; read on the (cold) introspection paths only.
    pub test_capabilities: RwLock<Vec<&'static str>>,
    /// The live node atom assigned by `seed_live_node` at daemon boot.
    /// `None` for non-distributed VMs (`nonode@nohost` semantics). Read
    /// by `term_to_binary/{1,2}`, `make_ref/0`, `trace_delivered/1` and
    /// the local-node helpers in `lifecycle.rs`.
    pub live_node: RwLock<Option<erly_symbols::Atom>>,
    /// The name domain distribution is actually running under, as a tri-state:
    /// `0` unset (not distributed), `1` shortnames, `2` longnames.
    ///
    /// OTP keeps the same fact in the `net_kernel` process dictionary
    /// (`put(longnames, ...)` in `net_kernel:init/1`) and answers
    /// `net_kernel:longnames/0` from it, so the answer follows the distribution
    /// that is RUNNING rather than the boot command line. DREAM previously read
    /// only the `-name`/`-sname` init flags, which made a node brought up by
    /// `net_kernel:start/1,2` report `ignored` while `erlang:is_alive/0` was
    /// already `true`.
    ///
    /// Seeded by `seed_node_name_domain` on every distribution bring-up and
    /// cleared on `net_kernel:stop/0`.
    pub node_name_domain: std::sync::atomic::AtomicU8,
    /// Per-session trace registries.
    ///
    /// `SessionMap` is a `HashMap<u64, TraceRegistry>`.  Session 0
    /// (`SESSION_DEFAULT`) is the legacy path for `erlang:trace/3` and
    /// `erlang:trace_pattern/3`; IDs >= 1 are allocated by
    /// `erts_internal:trace_session_create/3` and freed by
    /// `erts_internal:trace_session_destroy/1`.
    pub trace: RwLock<SessionMap>,
    /// Final strong trace-session handles enqueue IDs here without taking the
    /// trace registry lock from a term destructor. Admission reserves one
    /// queue cell per armed handle before publishing the session.
    selected_trace_session_retirements: std::sync::Mutex<SelectedTraceSessionRetirements>,

    selected_trace_session_retirement_wakers: std::sync::Mutex<Vec<Arc<dyn Fn() + Send + Sync>>>,
    /// Length of the pending retirement queue, kept beside it so the per-slot
    /// drain skips the queue lock while nothing is waiting.
    pending_selected_trace_session_retirements: std::sync::atomic::AtomicUsize,
    /// The EPMD-assigned node creation counter.
    ///
    /// `0` for non-distributed nodes (`nonode@nohost`). Set to the EPMD-assigned
    /// value after `DreamNode::listen()` via `seed_node_creation`. Read by
    /// `erlang:system_info(creation)` and `erts_internal:get_creation/0`.
    ///
    /// OTP source: `erts_this_node->creation` in `erl_node_tables.c`;
    /// initialised to `0` for `nonode@nohost`, set to the EPMD-assigned
    /// value by `setnode/2` (`dist.c:5036`).
    pub node_creation: std::sync::atomic::AtomicU32,

    /// Mirror of the `hidden` / `listen` distribution node flags set by
    /// `erlang:set_node_flag/2` and read by `erlang:get_node_flag/1`. OTP
    /// analogue: `net_kernel`'s `hidden` /
    /// `dist_listen` state (a DREAM extension; `set_node_flag/2` is not in
    /// OTP 29).
    pub(crate) node_flags: RwLock<crate::lifecycle::NodeFlags>,

    /// Pending node-flag changes queued by `set_node_flag/2` for the daemon's
    /// event loop to drain through
    /// [`crate::lifecycle::drain_node_flag_changes_on`].
    pub(crate) node_flag_queue: std::sync::Mutex<Vec<crate::lifecycle::NodeFlagChange>>,

    /// Pending disconnect requests queued by `erlang:disconnect_node/1` for the
    /// daemon's event loop to drain through
    /// [`crate::lifecycle::drain_disconnect_requests_on`].
    pub(crate) disconnect_queue: std::sync::Mutex<Vec<String>>,

    /// On-demand `net_kernel:start/1,2` requests for this VM's distribution
    /// drive loop. The request and its oneshot reply never enter another VM's
    /// queue, even when local pid spaces overlap.
    pub net_kernel_start_queue: Arc<crate::lifecycle::NetKernelStartQueue>,

    /// On-demand `net_kernel:stop/0` requests for this VM's distribution
    /// owner. Statically named nodes never enable the matching owner gate.
    pub net_kernel_stop_queue: Arc<crate::lifecycle::NetKernelStopQueue>,

    /// Live net-ticktime query state and mutation requests for this VM.
    pub net_ticktime_state: Arc<crate::lifecycle::NetTicktimeState>,

    /// Whether this VM's current distribution incarnation is owned by the
    /// restartable on-demand path. This is separate from dynamic node naming:
    /// a statically named node is alive but must report `not_allowed`.
    pub dynamic_distribution_stop_allowed: std::sync::atomic::AtomicBool,

    /// Per-VM outbound distribution connect queue, pending-node set, and
    /// overload counter. Producers and the distribution driver share this
    /// explicit handle so another VM in the same process cannot consume or
    /// resolve its requests.
    pub connect_state: Arc<dreamvm_resources::connect_queue::ConnectState>,

    /// Environment table sampled from the host when this VM is constructed.
    /// OS BIF mutations and child-process inheritance stay scoped to this
    /// handle and never mutate the process C environment.
    pub environment: Arc<dreamvm_resources::env_store::EnvStore>,

    /// BEAM-visible scalar policies fixed at boot or refreshed from application
    /// environment. Synchronous BIFs reach this handle through the current-VM
    /// installation; off-slot boot code receives an explicit clone.
    pub settings: Arc<dreamvm_resources::vm_settings::VmSettings>,
    /// OS-monitor settings, sampling generation, and off-interpreter fallback
    /// state owned by this VM. Runtime CPU samples live on their calling
    /// interpreter processes.
    pub os_monitor: Arc<dreamvm_resources::os_monitor::OsMonitorState>,
    /// Socket-wire byte totals owned by this VM.
    pub io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
    /// OS-signal subscriptions and pending delivery owned by this VM. The host
    /// signal source fans one occurrence into each subscribed VM inbox.
    pub os_signal_inbox: Arc<dreamvm_resources::os_signal_inbox::OsSignalInbox>,
    /// Tokio watcher tasks armed by this VM. Watcher lifetime follows VM
    /// lifetime even when the host lends its Tokio runtime.
    pub(crate) os_signal_watchers: Arc<crate::stdlib::OsSignalWatchers>,

    /// The logging bridge attached by the scheduler composition root. Kept
    /// beside scalar settings so one current-VM installation moves both.
    pub services: Arc<dreamvm_resources::vm_services::VmServices>,

    /// The `erts_debug:breakpoint/2` reroute set: modules whose calls reroute
    /// to `error_handler:breakpoint/3`. OTP source:
    /// `beam_debug.c::erts_debug_breakpoint_2`.
    pub(crate) breakpoints: RwLock<HashSet<erly_symbols::Atom>>,

    /// Count of modules currently marked interpreted (the fast-path gate read
    /// on every call in `dispatch_resolved_mfa`). Kept in lockstep with
    /// [`Self::breakpoints`] by `set_interpreted` / `clear_interpreted`.
    pub(crate) interpreted_count: AtomicUsize,

    /// The registered `erl_debugger` process and its session token, or `None`.
    /// OTP source: `erl_debugger.c` `debugger_pid` / `debugger_ref`.
    pub(crate) debugger: RwLock<Option<(dreamvm_term::Pid, u32)>>,

    /// Fast "is a debugger attached?" gate (the per-call hit-path load).
    pub(crate) debugger_attached: AtomicBool,

    /// Session-token counter for `erl_debugger:register/1`.
    pub(crate) debugger_session_seq: AtomicUsize,

    /// Installed line breakpoints, keyed by `(module, line)`.
    pub(crate) line_breakpoints: RwLock<HashSet<(erly_symbols::Atom, u32)>>,

    /// Count of installed line breakpoints (the `line`-marker hot-path gate).
    pub(crate) line_bp_count: AtomicUsize,

    // -----------------------------------------------------------------------
    // Scheduler wall-time control. Normal-home active spans are retained in
    // the same live phase records as microstate accounting. The epoch and
    // flag are changed under that owner lock; no dispatch-only mirror remains.
    /// Whether actual normal-home wall spans accumulate in the shared phase owner.
    pub wall_time_enabled: AtomicBool,

    /// The `Instant` at which `scheduler_wall_time` was enabled, or `None` when
    /// it has never been enabled.
    ///
    /// `TotalTime` (the wall clock every scheduler shares) is `elapsed()` on
    /// this epoch at gather time. `None` is the never-enabled sentinel that
    /// makes `statistics(scheduler_wall_time)` return `undefined` (OTP's
    /// disabled default). Re-stamped on each enabling transition.
    pub sched_wall_enabled_at: std::sync::Mutex<Option<std::time::Instant>>,

    /// The number of online normal schedulers (`+S N:M`), `1` by default.
    ///
    /// Set at scheduler-pool startup, then adjusted when
    /// `erlang:system_flag(schedulers_online, N)` writes and
    /// `erlang:system_info(schedulers_online)` reads back (bounded by
    /// [`Self::total_schedulers`]). At boot online == total (OTP's default:
    /// `schedulers_online` normally starts equal to `schedulers`; `+S N:M` may
    /// initialize it lower. Under pinned residency this is reporting and
    /// configuration state only: every physical owner continues its complete
    /// event loop and admits local descendants.
    pub online_schedulers: AtomicUsize,

    /// The total number of normal schedulers (`+S`, `system_info(schedulers)`),
    /// `1` by default. Fixed at pool startup by
    /// `Scheduler::set_scheduler_counts`; never changes at runtime (OTP: the
    /// online count is adjustable, the total is not).
    ///
    /// `statistics(scheduler_wall_time | microstate_accounting)` enumerates
    /// this fixed total rather than [`Self::online_schedulers`]. OTP gathers a
    /// record from every normal scheduler, including schedulers whose id is
    /// above the reported online count.
    ///
    /// The validation upper bound for `erlang:system_flag(schedulers_online, N)`:
    /// OTP's `erts_set_schedulers_online` rejects `N < 1` and
    /// `N > erts_no_schedulers` with `ERTS_SCHDLR_SSPND_EINVAL` (-> badarg).
    /// Kept alongside [`Self::online_schedulers`] on the per-VM registries so
    /// the BIF (which only reaches `VmRegistries`, never the scheduler
    /// `Environment`) can validate `1 <= N <= total` after the online count has
    /// already been reduced below the total.
    pub total_schedulers: AtomicUsize,

    /// Compatibility count reported by `system_info(dirty_cpu_schedulers)`.
    ///
    /// DREAM does not own a distinct dirty-CPU worker pool. Until it does, the
    /// scheduler composition initializes this fixed per-VM count from the
    /// configured normal-scheduler total, matching OTP's default dirty count
    /// without claiming those execution threads exist. It is the upper bound
    /// for [`Self::dirty_cpu_schedulers_online`].
    pub dirty_cpu_schedulers: AtomicUsize,

    /// Mutable compatibility readback for
    /// `system_info(dirty_cpu_schedulers_online)`.
    ///
    /// Initialized from the configured initially-online scheduler count and
    /// changed by `system_flag(dirty_cpu_schedulers_online, N)`. Sibling
    /// schedulers share the cell; independent VMs do not. This state models
    /// OTP's BIF contract only and does not gate DREAM execution topology.
    pub dirty_cpu_schedulers_online: AtomicUsize,

    /// Whether dirty CPU schedulers were explicitly configured via `+SDcpu`/`+SDPcpu`.
    pub dirty_cpu_configured: AtomicBool,

    /// Number of dirty I/O schedulers (`+SDio`, `system_info(dirty_io_schedulers)`).
    ///
    /// OTP defaults to 10 (`ERTS_DIRTY_IO_SCHEDULERS`). Range: 1..=1024.
    pub dirty_io_schedulers: AtomicUsize,

    // -----------------------------------------------------------------------
    // Trace fast-path counters
    // -----------------------------------------------------------------------
    //
    // Previously process-wide static `AtomicU64`s in `trace.rs`.  Moved to
    // per-VM so that unit tests using different `VmRegistries` instances never
    // contaminate each other's fast-path state.
    //
    // OTP analog: OTP's fast-path uses per-session breakpoint bits on the
    // code pointer (`ERTS_PAT_META_FLAGS` in `beam_bp.h`); DREAM uses VM-
    // level counters because DREAM does not embed breakpoint bits in the code
    // layout.
    /// Number of sessions that currently have at least one call trace pattern.
    ///
    /// Read by `call_trace_active` with `Ordering::Relaxed` to skip the full
    /// registry scan in the common case where no pattern has been set.
    pub sessions_with_patterns: AtomicU64,
    /// Number of sessions that currently have at least one active meta trace pattern.
    ///
    /// Meta patterns trigger call tracing regardless of whether the calling process
    /// has `call` or `silent` trace flags.
    pub sessions_with_meta_patterns: AtomicU64,
    /// Number of sessions with at least one active call-count pattern.
    ///
    /// Read by selected call admission with `Ordering::Relaxed` to skip
    /// the write-lock acquisition when no session has call_count tracking.
    pub sessions_with_call_count: AtomicU64,
    /// Number of sessions with an installed active or paused call-time pattern.
    ///
    /// Selected admission and slot accounting use this relaxed fast gate.
    /// Paused patterns retain open return cursors, so their schedule-in/out
    /// adjustments remain enabled even though new calls do not increment them.
    pub sessions_with_call_time: AtomicU64,
    /// Number of sessions with at least one active call-memory pattern.
    ///
    /// Read by the interpreter's call-enter hook (via `any_call_memory_active`)
    /// with `Ordering::Relaxed` to skip the write-lock acquisition when no
    /// session has call_memory tracking. The `call_memory` analogue of
    /// `sessions_with_call_time` (the OTP 27+ `tprof` `call_memory` substrate).
    pub sessions_with_call_memory: AtomicU64,
    /// Number of sessions with a `trace_pattern(on_load, ...)` pattern
    /// installed.
    ///
    /// Read at the module-registration seam (`forget_module_breakpoints`) with
    /// `Ordering::Relaxed` so a VM that traces nothing pays one more relaxed
    /// load per module load and nothing else. An on-load pattern installs no
    /// breakpoint until a module becomes current, so it registers in none of
    /// the four counters above and needs its own.
    pub sessions_with_on_load: AtomicU64,

    /// Generation of the selected trace-pattern authority.
    ///
    /// A selected compiler snapshots this before detaching its source and
    /// publishes only if the same generation is still current. A yielded
    /// compiler therefore cannot overwrite a newer pattern.
    pub selected_trace_pattern_generation: AtomicU64,

    /// Generation whose call-pattern tables were checked empty under `trace`.
    ///
    /// This negative observation is reusable only when it equals the current
    /// selected trace-pattern generation. Pattern and module publishers already
    /// advance that authority; routing flags alone cannot emit a call event.
    /// Zero means no qualified observation. This retains no route or program.
    /// Negative observation cache bit, invalidated by pattern/module publication.
    #[doc(hidden)]
    pub selected_empty_call_patterns_generation: AtomicU64,

    /// Count of sessions in `trace` that can yield a route in `selected_message_routes`.
    pub active_message_trace_sessions: AtomicUsize,
    /// Count of sessions in `trace` that can yield a route in `selected_proc_routes`.
    pub active_proc_trace_sessions: AtomicUsize,
    /// Count of sessions in `trace` that can match `has_selected_port_control_trace`.
    pub active_port_trace_sessions: AtomicUsize,
    /// Count of sessions in `trace` with `system_monitor.long_msgq_on > 0`.
    pub active_sysmon_msgq_sessions: AtomicUsize,
    /// Count of sessions in `trace` with active spawn, new-process, or inheritance tracing.
    pub active_spawn_trace_sessions: AtomicUsize,

    /// The node-global sequential-trace system tracer.
    ///
    /// Set by `seq_trace:set_system_tracer/1` (which routes through
    /// `erlang:system_flag(sequential_tracer, Pid)`) and read by
    /// `seq_trace:get_system_tracer/0` (`erlang:system_info(sequential_tracer)`).
    /// `None` when no system tracer is active (OTP reports `false` then).
    ///
    /// Every `seq_trace` SEND / RECEIVE / PRINT event is delivered to this
    /// pid (when set and the matching token flag is enabled), mirroring OTP's
    /// `erts_get_system_seq_tracer()` -- a single VM-global tracer, distinct
    /// from the per-session `trace` tracers above.
    ///
    /// OTP analog: `static ErtsTracer system_seq_tracer` in `erl_trace.c:72`,
    /// set by `erts_set_system_seq_tracer` and read by
    /// `erts_get_system_seq_tracer`.
    pub system_seq_tracer: RwLock<Option<dreamvm_term::Pid>>,

    /// Parsed feature bits for the active system monitor options.
    ///
    /// Scheduler hook sites read this relaxed atomic before taking the
    /// trace session lock. The disabled default and monitors with no option
    /// relevant to a hook stay on one cheap load; the full snapshot remains the
    /// authority when a bit is set. Written only while changing
    /// each session's `TraceRegistry::system_monitor`.
    pub system_monitor_features: AtomicUsize,

    /// VM-bound liveness query used only while settling a selected legacy
    /// system-monitor receiver under the trace owner lock. The scheduler binds
    /// the same LiveSet that invokes receiver-close cleanup.
    system_monitor_receiver_liveness: OnceLock<SystemMonitorReceiverLiveness>,

    /// The sole PortTable owner's read-only live-port observation.
    system_profile_port_liveness: OnceLock<SystemProfilePortLiveness>,

    /// The selected profile settings contain canonical identities and flags
    /// only. No process-owned term or heap coordinate crosses scheduler slots.
    pub system_profile: RwLock<Option<SelectedSystemProfileConfig>>,

    /// Serializes timestamp sampling with ordinal assignment, like OTP's
    /// system-message queue lock around `write_ts` and enqueue. The protected
    /// scalar is the next ordinal; only captured profile events advance it.
    system_profile_capture_lock: std::sync::Mutex<u64>,
    /// Global publication cursor. A canceled source leaves a tombstone so a
    /// surviving sibling scheduler never waits behind a dropped ordinal.
    system_profile_delivery: std::sync::Mutex<SelectedProfileDeliveryOrder>,

    /// Cheap "is any system_profile target registered" gate mirroring the
    /// `Option` in [`Self::system_profile`]. The scheduler consults
    /// `runnable_procs_active` / `emit_scheduler` on EVERY schedule event;
    /// a relaxed `AtomicBool` load short-circuits the common no-profiler case
    /// to a single load instead of an `RwLock` read + clone. Written only under
    /// the `system_profile` write lock (rare: `erlang:system_profile/2`), so it
    /// never races the `Option` it mirrors.
    pub system_profile_active: AtomicBool,

    // -----------------------------------------------------------------------
    // Microstate accounting (msacc) -- per-scheduler thread-state timing
    // -----------------------------------------------------------------------
    //
    // OTP's `erl_msacc.c` accumulates per-thread time in the state the thread
    // is currently running (`emulator`, `gc`, `sleep`, ...), gated on the
    // VM-global `microstate_accounting` flag. `erlang:statistics(microstate_
    // accounting)` gathers each thread's counters into the result list; the
    // flag is toggled by `erlang:system_flag(microstate_accounting, true |
    // false | reset)`.
    //
    // DREAM mirrors this with a VM-global enable flag plus a per-scheduler-id
    // counter map containing each normal home's current phase and counters.
    // Phase boundaries and transitions share the same immutable clock and lock.
    /// Whether microstate spans accumulate into the normal-home counters.
    /// Disabled homes still publish their actual phase so a sibling enable
    /// starts at its transition boundary. Gather remains available while off.
    pub msacc_enabled: AtomicBool,
    /// Whether any phase accounting (microstate or wall time) is on. While it
    /// is off a phase transition touches only its lock-free cell in
    /// [`Self::msacc_phases`]; turning it on seeds the counters from the cells.
    pub msacc_active: AtomicBool,
    /// The actual phase of each normal home below
    /// [`crate::msacc::MAX_PHASE_HOMES`]: `0` for none, else the state's
    /// index plus one. The sole phase authority while accounting is off.
    pub msacc_phases: Box<[crate::msacc::CacheAlignedPhaseCell]>,
    /// Per-scheduler-id microstate counters, keyed by `SchedulerId` (`1..=N`).
    /// Phase boundaries settle current spans while `msacc_enabled` is set.
    /// Read by `statistics(microstate_accounting)` to
    /// build the `[#{type=>scheduler, id=>Id, counters=>#{State=>Ns}}]` list,
    /// and cleared on `system_flag(microstate_accounting, reset)`.
    pub msacc_counters: std::sync::Mutex<HashMap<u32, crate::msacc::MsaccCounters>>,

    // -----------------------------------------------------------------------
    /// Set by the CLI when an interactive VM starts with `/dev/null` as stdin.
    /// Epoll cannot register that file, so `prim_tty` cannot observe its EOF in
    /// the ordinary reader path. Pipe and terminal EOF stay ordered through
    /// `user_drv`; publishing them here would race ahead of buffered input.
    pub console_input_eof: AtomicBool,

    // -----------------------------------------------------------------------
    // Live per-scheduler run-queue observation
    // -----------------------------------------------------------------------
    //
    // OTP's `statistics(run_queue_lengths | active_tasks | total_*)`
    // walk every run queue reading its atomic length + the executing flag
    // (`erl_process.c::erts_run_queues_len`). DREAM's per-scheduler run queues
    // live in `dreamvm-sched` (each scheduler owns an owner-only queue plus its
    // `AsyncBifVmState` "currently-running pid" cell). The
    // scheduler pool installs a type-erased observer here at startup so the
    // `statistics/1` reader in `dreamvm-interp` -- which reaches only
    // `VmRegistries`, never the scheduler `Environment` -- can take a live
    // snapshot without a layer inversion.
    //
    /// Live per-normal-scheduler run-queue observer, installed once by the
    /// scheduler pool (`SchedulerSet::build` / `build_siblings_for`). Returns,
    /// in scheduler-id order (`1..=N`), each normal scheduler's current
    /// run-queue length (processes waiting, excluding the one executing) and
    /// whether it is executing a process this instant (the OTP `ERTS_RUNQ_FLG_EXEC`
    /// analogue). `None` before the pool installs it -- the synchronous
    /// no-runtime boot (escript / `dream_erl` / epp) and unit tests -- where
    /// selected statistics refuse a missing observer rather than inventing queues.
    ///
    /// Read behind a `Mutex` (installed once, read per `statistics/1` call which
    /// is not on any hot path); the closure itself reads the opaque live queue
    /// observer and `AsyncBifVmState::current_pid()` atomics.
    pub run_queue_observer: std::sync::Mutex<Option<RunQueueObserver>>,
}

/// A type-erased live snapshot source for the per-normal-scheduler run queues.
///
/// Each call returns one `(run_queue_len, executing)` per normal scheduler in
/// scheduler-id order. Installed by `dreamvm-sched` over the per-scheduler
/// read-only run-queue observers plus `AsyncBifVmState` cells; see
/// [`VmRegistries::run_queue_observer`].
pub type RunQueueObserver = Arc<dyn Fn() -> Vec<(u64, bool)> + Send + Sync>;

type SystemMonitorReceiverLiveness = Arc<dyn Fn(&dreamvm_term::Pid) -> bool + Send + Sync>;
type SystemProfilePortLiveness = Arc<dyn Fn(&dreamvm_term::Port) -> bool + Send + Sync>;

/// Exclusive write guard over `VmRegistries::trace` that recomputes the
/// lock-free idle fast-out session counters when dropped.
pub struct TraceSessionWriteGuard<'a> {
    vm: &'a VmRegistries,
    guard: std::sync::RwLockWriteGuard<'a, SessionMap>,
}

impl std::ops::Deref for TraceSessionWriteGuard<'_> {
    type Target = SessionMap;

    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl std::ops::DerefMut for TraceSessionWriteGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.guard
    }
}

impl Drop for TraceSessionWriteGuard<'_> {
    fn drop(&mut self) {
        self.vm.refresh_active_trace_counters(&self.guard);
    }
}

impl VmRegistries {
    /// Capture the complete memory record after allocating-context qualification.
    ///
    /// Process blocks have no separately reserved fixed-process pool. Atom
    /// table blocks and exact shared name allocations have no text arena slack.
    /// Their live requested block extents therefore serve both allocated and
    /// used values, as OTP's eheap and atom-table accounting does. Scheduler
    /// seat capacity belongs to System, not an estimated used-process deduction.
    pub(crate) fn selected_memory_snapshot(&self) -> Option<dreamvm_error::YieldingMemoryRecord> {
        let snapshot = self.memory_accounting.snapshot().ok()?;
        let processes = u64::try_from(snapshot.processes).ok()?;
        let atom = u64::try_from(snapshot.atom).ok()?;
        Some(dreamvm_error::YieldingMemoryRecord {
            total: u64::try_from(snapshot.total).ok()?,
            processes,
            processes_used: processes,
            system: u64::try_from(snapshot.system).ok()?,
            atom,
            atom_used: atom,
            binary: u64::try_from(snapshot.binary).ok()?,
            code: u64::try_from(snapshot.code).ok()?,
            ets: u64::try_from(snapshot.ets).ok()?,
        })
    }

    /// Assign one global order after a selected profile event is captured.
    ///
    /// # Panics
    ///
    /// Panics if the capture sequence exhausts `u64`.
    pub fn capture_selected_system_profile_stamp(
        &self,
        timestamp_flag: u32,
    ) -> (u64, dreamvm_trace::message::TraceTimestampSnapshot) {
        let mut guard = self
            .system_profile_capture_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let timestamp = dreamvm_trace::message::snapshot_timestamp(timestamp_flag);
        let sequence = *guard;
        *guard = sequence
            .checked_add(1)
            .expect("a VM cannot capture u64::MAX system-profile events");
        (sequence, timestamp)
    }

    /// Whether this source is the next OTP system-message publication.
    pub fn selected_system_profile_may_deliver(&self, sequence: u64) -> bool {
        let guard = self
            .system_profile_delivery
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        sequence == guard.next
    }

    /// Commit the exact publication or dispatcher-side self-drop.
    ///
    /// # Panics
    ///
    /// Panics if publication is out of order or the delivery sequence exhausts `u64`.
    pub fn commit_selected_system_profile_delivery(&self, sequence: u64) {
        let mut guard = self
            .system_profile_delivery
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(
            sequence, guard.next,
            "system-profile delivery stays ordered"
        );
        guard.next = guard
            .next
            .checked_add(1)
            .expect("profile sequence exhausted");
        while {
            let next = guard.next;
            guard.canceled.remove(&next)
        } {
            guard.next = guard
                .next
                .checked_add(1)
                .expect("profile sequence exhausted");
        }
    }

    /// Retire a captured event whose sole source owner is being destroyed.
    ///
    /// # Panics
    ///
    /// Panics if advancing the delivery sequence exhausts `u64`.
    pub fn cancel_selected_system_profile_delivery(&self, sequence: u64) {
        let mut guard = self
            .system_profile_delivery
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if sequence < guard.next {
            return;
        }
        if sequence == guard.next {
            guard.next = guard
                .next
                .checked_add(1)
                .expect("profile sequence exhausted");
            while {
                let next = guard.next;
                guard.canceled.remove(&next)
            } {
                guard.next = guard
                    .next
                    .checked_add(1)
                    .expect("profile sequence exhausted");
            }
        } else {
            guard.canceled.insert(sequence);
        }
    }

    /// Mint the next VM-local unique integer without wrapping or reuse.
    pub(crate) fn next_unique_integer(&self) -> Option<i64> {
        self.unique_integer_counter
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |next| {
                (next <= i64::MAX as u64).then(|| next + 1)
            })
            .ok()
            .and_then(|value| i64::try_from(value).ok())
    }

    /// Whether these registries belong to the supplied original VM domain.
    #[doc(hidden)]
    #[must_use]
    pub fn belongs_to_vm(&self, domain: &dreamvm_term::VmIdentityDomain) -> bool {
        self.identity_domain.same_vm(domain)
    }

    /// Whether a tracer identity is an internal process of this VM.
    pub fn accepts_selected_trace_pid(&self, pid: &dreamvm_term::Pid) -> bool {
        pid.local_parts(&self.identity_domain).is_some()
    }

    /// Whether a tracer identity is an internal port of this VM.
    pub fn accepts_selected_trace_port(&self, port: &dreamvm_term::Port) -> bool {
        port.local_parts(&self.identity_domain).is_some()
    }

    /// Reserve the finalizer's queue cell before a session handle is built.
    /// This reserve includes every other live handle whose last drop may race
    /// this admission, so the finalizer itself never allocates.
    ///
    /// # Errors
    ///
    /// Returns `Err(())` if queue geometry overflows or storage cannot be reserved.
    #[allow(
        clippy::result_unit_err,
        reason = "the existing admission contract exposes only capacity refusal"
    )]
    pub fn reserve_selected_trace_session_retirement(
        self: &Arc<Self>,
    ) -> Result<SelectedTraceSessionRetirementReservation, ()> {
        let mut retirements = self
            .selected_trace_session_retirements
            .lock()
            .map_err(|_| ())?;
        let needed = retirements
            .pending
            .len()
            .checked_add(retirements.reserved)
            .and_then(|needed| needed.checked_add(1))
            .ok_or(())?;
        if retirements.pending.capacity() < needed {
            let additional = needed - retirements.pending.len();
            retirements
                .pending
                .try_reserve(additional)
                .map_err(|_| ())?;
        }
        retirements.reserved += 1;
        Ok(SelectedTraceSessionRetirementReservation {
            vm: Arc::downgrade(self),
            queued: AtomicBool::new(false),
        })
    }

    /// Pop one final-handle retirement. The caller drops this queue lock
    /// before acquiring the trace registry write lock.
    pub fn pop_selected_trace_session_retirement(&self) -> Option<u64> {
        if self
            .pending_selected_trace_session_retirements
            .load(Ordering::Acquire)
            == 0
        {
            return None;
        }
        let mut retirements = self
            .selected_trace_session_retirements
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let id = retirements.pending.pop();
        if id.is_some() {
            self.pending_selected_trace_session_retirements
                .fetch_sub(1, Ordering::Release);
        }
        id
    }

    /// Whether a later bounded scheduler pass still owes finalizer cleanup.
    pub fn has_pending_selected_trace_session_retirement(&self) -> bool {
        self.pending_selected_trace_session_retirements
            .load(Ordering::Acquire)
            != 0
    }

    /// Wake each scheduler sibling after a final-handle callback enqueues
    /// cleanup. Registration happens at VM startup, outside a destructor.
    ///
    /// # Errors
    ///
    /// Returns `Err(())` if the waker lock is poisoned or storage cannot be reserved.
    #[allow(
        clippy::result_unit_err,
        reason = "the existing startup contract exposes only registration refusal"
    )]
    pub fn register_selected_trace_session_retirement_waker(
        &self,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<(), ()> {
        let mut wakers = self
            .selected_trace_session_retirement_wakers
            .lock()
            .map_err(|_| ())?;
        wakers.try_reserve(1).map_err(|_| ())?;
        wakers.push(wake);
        Ok(())
    }

    /// Read current metadata for one canonical connected node entry.
    #[doc(hidden)]
    pub fn connected_node_entry(
        &self,
        node: &erly_symbols::Atom,
    ) -> Option<dreamvm_term::VmNodeConnectedEntrySnapshot> {
        self.identity_domain.connected_node_entry(node)
    }

    /// Copy a charged coherent node-entry snapshot for selected enumeration.
    #[doc(hidden)]
    pub fn snapshot_node_entries(
        &self,
        charge: impl FnOnce(usize),
    ) -> Result<Vec<dreamvm_term::VmNodeEntrySnapshot>, dreamvm_term::IdentityClassificationError>
    {
        self.identity_domain.snapshot_node_entries(charge)
    }

    /// Visit connected metadata using the native caller's collection contract.
    #[doc(hidden)]
    pub fn visit_connected_node_entries(
        &self,
        charge: impl FnOnce(usize),
        visit: impl FnMut(&erly_symbols::Atom, dreamvm_term::VmNodeConnectedEntrySnapshot),
    ) {
        self.identity_domain
            .visit_connected_node_entries(charge, visit);
    }

    /// Apply the validated startup node-entry retirement delay.
    #[doc(hidden)]
    pub fn set_node_table_gc_delay(&self, seconds: Option<u32>) {
        self.identity_domain.set_node_table_gc_delay(seconds);
    }

    /// Read the VM's configured node-entry retirement delay.
    #[doc(hidden)]
    pub fn node_table_gc_delay(&self) -> Option<u32> {
        self.identity_domain.node_table_gc_delay()
    }

    /// Mint one magic reference in this VM's canonical identity domain.
    /// The shared reference counter keeps it distinct from monitor and timer
    /// references minted elsewhere in the runtime.
    ///
    /// # Panics
    ///
    /// Panics if fresh reference words violate the identity-domain invariant.
    #[must_use]
    pub fn mint_magic_ref(&self) -> dreamvm_term::Ref {
        self.identity_domain
            .mint_magic_ref(dreamvm_term::magic_ref_counter_words(
                dreamvm_term::next_ref_counter(),
            ))
            .expect("fresh magic-reference words are valid")
    }

    /// Create an empty per-VM registry set.
    ///
    /// # Errors
    ///
    /// Returns host clock qualification failure before publishing the registries.
    pub fn new() -> Result<Self, dreamvm_timer::ClockError> {
        Self::with_spawn_defaults(Arc::new(SpawnDefaultsStore::new()))
    }

    /// Bind the scheduler's exact LiveSet before selected BEAM dispatch starts.
    /// The close observer uses that same publication owner.
    ///
    /// # Panics
    ///
    /// Panics if this VM already has a system-monitor liveness binding.
    pub fn bind_system_monitor_receiver_liveness(
        &self,
        check: Arc<dyn Fn(&dreamvm_term::Pid) -> bool + Send + Sync>,
    ) {
        assert!(
            self.system_monitor_receiver_liveness.set(check).is_ok(),
            "one VM binds its system-monitor liveness owner once"
        );
    }

    /// Query receiver liveness without exposing process or LiveSet authority.
    /// `None` means VM activation omitted the required scheduler binding.
    #[must_use]
    pub fn system_monitor_receiver_is_alive(&self, pid: &dreamvm_term::Pid) -> Option<bool> {
        self.system_monitor_receiver_liveness
            .get()
            .map(|check| check(pid))
    }

    /// Bind the sole PortTable owner's exact local-port liveness view before
    /// selected BEAM dispatch starts.
    ///
    /// # Panics
    ///
    /// Panics if this VM already has a system-profile port-liveness binding.
    pub fn bind_system_profile_port_liveness(
        &self,
        check: Arc<dyn Fn(&dreamvm_term::Port) -> bool + Send + Sync>,
    ) {
        assert!(
            self.system_profile_port_liveness.set(check).is_ok(),
            "one VM binds its system-profile port owner once"
        );
    }

    /// Observe a local port through the bound PortTable authority.
    #[must_use]
    pub fn system_profile_port_is_alive(&self, port: &dreamvm_term::Port) -> Option<bool> {
        self.system_profile_port_liveness
            .get()
            .map(|check| check(port))
    }

    /// Record the construction-time test capability tags for this VM.
    /// Called once during scheduler construction with the same set that built
    /// the BIF table. Idempotent per tag.
    ///
    /// # Panics
    ///
    /// Panics if the `test_capabilities` `RwLock` is poisoned, i.e. a prior
    /// holder of the lock panicked while holding it.
    pub fn set_test_capabilities(&self, tags: &[&'static str]) {
        let mut caps = self.test_capabilities.write().expect("test_capabilities");
        for &tag in tags {
            if !caps.contains(&tag) {
                caps.push(tag);
            }
        }
    }

    /// Whether test capability `tag` is enabled on this VM. Used by the
    /// introspection paths so a capability-gated BIF reports as present only
    /// on a VM that enabled its tag.
    ///
    /// # Panics
    ///
    /// Panics if the `test_capabilities` `RwLock` is poisoned, i.e. a prior
    /// holder of the lock panicked while holding it.
    #[must_use]
    pub fn has_test_capability(&self, tag: &str) -> bool {
        self.test_capabilities
            .read()
            .expect("test_capabilities")
            .contains(&tag)
    }

    /// Acquire the trace registry read lock, recovering from poison if another
    /// scheduler thread panicked while holding it.
    pub fn trace_read(&self) -> std::sync::RwLockReadGuard<'_, SessionMap> {
        self.trace
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Acquire the trace registry write lock, recovering from poison if another
    /// scheduler thread panicked while holding it, and refresh the lock-free
    /// idle fast-out session counters when the write guard drops.
    pub fn trace_write(&self) -> TraceSessionWriteGuard<'_> {
        let guard = self
            .trace
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        TraceSessionWriteGuard { vm: self, guard }
    }

    /// Recompute and publish the lock-free idle fast-out session counters from
    /// an authoritative `SessionMap` lock holder.
    pub fn refresh_active_trace_counters(&self, sessions: &SessionMap) {
        let (message, proc_trace, port_control, sysmon_msgq) =
            sessions.active_fast_out_session_counts();
        let spawn = crate::trace::count_active_spawn_trace_sessions(sessions);
        self.active_message_trace_sessions
            .store(message, Ordering::Release);
        self.active_proc_trace_sessions
            .store(proc_trace, Ordering::Release);
        self.active_port_trace_sessions
            .store(port_control, Ordering::Release);
        self.active_sysmon_msgq_sessions
            .store(sysmon_msgq, Ordering::Release);
        self.active_spawn_trace_sessions
            .store(spawn, Ordering::Release);
    }

    /// True when any active session traces message sends or receives.
    #[inline]
    pub fn has_active_message_trace_sessions(&self) -> bool {
        self.active_message_trace_sessions.load(Ordering::Acquire) > 0
    }

    /// True when any active session traces spawns, new-process defaults, or link/spawn inheritance.
    #[inline]
    pub fn has_active_spawn_trace_sessions(&self) -> bool {
        self.active_spawn_trace_sessions.load(Ordering::Acquire) > 0
    }

    /// Observe the registered live PID under the sole registry read lock.
    #[doc(hidden)]
    pub fn selected_debugger_whereis<T, E>(
        &self,
        alive: impl FnOnce(&dreamvm_term::Pid) -> bool,
        terminal: impl FnOnce(Option<&dreamvm_term::Pid>) -> Result<T, E>,
    ) -> Result<T, E> {
        let current = self
            .debugger
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let pid = current
            .as_ref()
            .map(|(pid, _)| pid)
            .filter(|pid| alive(pid));
        terminal(pid)
    }

    /// Adjudicate registration under the sole debugger lock. The callback
    /// admits and publishes the return before any registry mutation.
    #[doc(hidden)]
    pub fn selected_debugger_register<T, E>(
        &self,
        pid: dreamvm_term::Pid,
        alive: impl FnOnce(&dreamvm_term::Pid) -> bool,
        terminal: impl FnOnce(Option<u32>) -> Result<T, E>,
    ) -> Result<T, E> {
        let mut current = self
            .debugger
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if current.as_ref().is_some_and(|(pid, _)| alive(pid)) {
            return terminal(None);
        }
        let session = self.debugger_session_seq.load(Ordering::Relaxed) as u32;
        let result = terminal(Some(session))?;
        self.debugger_session_seq.fetch_add(1, Ordering::Relaxed);
        *current = Some((pid, session));
        self.debugger_attached.store(true, Ordering::Relaxed);
        Ok(result)
    }

    /// Qualify unregister and publish its terminal before removing state.
    /// A different PID succeeds; the matching PID with a wrong session fails.
    #[doc(hidden)]
    pub fn selected_debugger_unregister<T, E>(
        &self,
        pid: &dreamvm_term::Pid,
        session: i64,
        terminal: impl FnOnce(bool) -> Result<T, E>,
    ) -> Result<T, E> {
        let mut current = self
            .debugger
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let matches = current
            .as_ref()
            .is_some_and(|(registered, _)| registered == pid);
        let valid = !matches
            || current
                .as_ref()
                .is_some_and(|(_, actual)| i64::from(*actual) == session);
        let result = terminal(valid)?;
        if matches && valid {
            current.take();
            self.debugger_attached.store(false, Ordering::Relaxed);
        }
        Ok(result)
    }

    /// Set the debugger mode before the first BEAM dispatch slot starts.
    pub fn set_debugger_enabled(&self, enabled: bool) {
        self.debugger_enabled.store(enabled, Ordering::Release);
    }

    /// Report OTP's `ERTS_DEBUGGER_ENABLED` VM capability bit.
    #[must_use]
    pub fn debugger_enabled(&self) -> bool {
        self.debugger_enabled.load(Ordering::Acquire)
    }

    /// Report whether a debugger is attached to this VM.
    #[doc(hidden)]
    #[inline]
    pub fn debugger_attachment_active(&self) -> bool {
        self.debugger_attached.load(Ordering::Acquire)
    }

    /// Return the read-only address used by a synchronous generated observer.
    #[doc(hidden)]
    pub fn debugger_attachment_gate_ptr(&self) -> *const AtomicBool {
        &self.debugger_attached
    }

    /// Set whether debugger line breakpoints are enabled (`+Dibpl true|false`).
    pub fn set_debugger_line_breakpoints(&self, enabled: bool) {
        self.debugger_line_breakpoints
            .store(enabled, Ordering::Release);
    }

    /// Report whether debugger line breakpoints are configured on.
    #[must_use]
    pub fn debugger_line_breakpoints(&self) -> bool {
        self.debugger_line_breakpoints.load(Ordering::Acquire)
    }

    /// Report whether debugger line breakpoints are actively enabled
    /// (both debugger support and line breakpoints must be enabled).
    #[must_use]
    pub fn debugger_line_breakpoints_enabled(&self) -> bool {
        self.debugger_enabled() && self.debugger_line_breakpoints()
    }

    /// Report the configured number of dirty I/O schedulers.
    #[must_use]
    pub fn dirty_io_schedulers(&self) -> usize {
        self.dirty_io_schedulers.load(Ordering::Relaxed)
    }

    /// Set the number of dirty I/O schedulers.
    pub fn set_dirty_io_schedulers(&self, count: usize) {
        self.dirty_io_schedulers.store(count, Ordering::Relaxed);
    }

    /// Set the total and initially-online dirty CPU scheduler counts.
    pub fn set_dirty_cpu_scheduler_counts(&self, total: usize, online: usize) {
        self.dirty_cpu_schedulers.store(total, Ordering::Relaxed);
        self.dirty_cpu_schedulers_online
            .store(online, Ordering::Relaxed);
        self.dirty_cpu_configured.store(true, Ordering::Relaxed);
    }

    /// Report current VM-wide code coverage mode.
    #[must_use]
    pub fn coverage_mode(&self) -> dreamvm_term::CoverageMode {
        dreamvm_term::CoverageMode::from_u8(self.coverage_mode.load(Ordering::Acquire))
            .unwrap_or(dreamvm_term::CoverageMode::None)
    }

    /// Set current VM-wide code coverage mode, returning the previous mode.
    pub fn set_coverage_mode(
        &self,
        mode: dreamvm_term::CoverageMode,
    ) -> dreamvm_term::CoverageMode {
        let old = self.coverage_mode.swap(mode as u8, Ordering::AcqRel);
        dreamvm_term::CoverageMode::from_u8(old).unwrap_or(dreamvm_term::CoverageMode::None)
    }

    /// Create registries around an explicitly owned spawn-default store.
    ///
    /// # Errors
    ///
    /// Returns host clock qualification failure before publishing the registries.
    pub fn with_spawn_defaults(
        spawn_defaults: Arc<SpawnDefaultsStore>,
    ) -> Result<Self, dreamvm_timer::ClockError> {
        Self::with_spawn_defaults_and_environment(
            spawn_defaults,
            Arc::new(dreamvm_resources::env_store::EnvStore::from_host()),
        )
    }

    /// Create registries with an explicitly supplied VM environment.
    ///
    /// # Errors
    ///
    /// Returns host clock qualification failure before publishing the registries.
    pub fn with_spawn_defaults_and_environment(
        spawn_defaults: Arc<SpawnDefaultsStore>,
        environment: Arc<dreamvm_resources::env_store::EnvStore>,
    ) -> Result<Self, dreamvm_timer::ClockError> {
        Self::with_spawn_defaults_environment_and_identity(
            spawn_defaults,
            environment,
            dreamvm_term::VmIdentityDomain::new(),
        )
    }

    /// Create registries bound to the scheduler's VM identity domain.
    ///
    /// Runtime composition uses this seam so authority-bearing registries
    /// reject wrappers from independent VM instances. Standalone tests may use
    /// [`Self::with_spawn_defaults_and_environment`], which creates a fresh
    /// private domain.
    ///
    /// # Errors
    ///
    /// Returns host clock qualification failure before publishing the registries.
    #[doc(hidden)]
    pub fn with_spawn_defaults_environment_and_identity(
        spawn_defaults: Arc<SpawnDefaultsStore>,
        environment: Arc<dreamvm_resources::env_store::EnvStore>,
        identity_domain: dreamvm_term::VmIdentityDomain,
    ) -> Result<Self, dreamvm_timer::ClockError> {
        let clock = Arc::new(dreamvm_timer::VmClock::new(
            dreamvm_timer::TimeWarpMode::Multi,
        )?);
        Ok(Self::with_spawn_defaults_environment_identity_and_clock(
            spawn_defaults,
            environment,
            identity_domain,
            clock,
            Arc::new(dreamvm_process::clock_monitor::ClockMonitorRegistry::default()),
        ))
    }

    /// Construct registries using an already qualified original VM clock.
    #[doc(hidden)]
    pub fn with_spawn_defaults_environment_identity_and_clock(
        spawn_defaults: Arc<SpawnDefaultsStore>,
        environment: Arc<dreamvm_resources::env_store::EnvStore>,
        identity_domain: dreamvm_term::VmIdentityDomain,
        clock: Arc<dreamvm_timer::VmClock>,
        clock_monitors: Arc<dreamvm_process::clock_monitor::ClockMonitorRegistry>,
    ) -> Self {
        Self::with_spawn_defaults_environment_identity_clock_and_accounting(
            spawn_defaults,
            environment,
            identity_domain,
            clock,
            clock_monitors,
            dreamvm_alloc::VmAccounting::new(),
        )
    }

    /// Construct registries in the original boot-admitted accounting owner.
    ///
    /// Supplying this owner does not certify context coverage or used blocks.
    #[doc(hidden)]
    pub fn with_spawn_defaults_environment_identity_clock_and_accounting(
        spawn_defaults: Arc<SpawnDefaultsStore>,
        environment: Arc<dreamvm_resources::env_store::EnvStore>,
        identity_domain: dreamvm_term::VmIdentityDomain,
        clock: Arc<dreamvm_timer::VmClock>,
        clock_monitors: Arc<dreamvm_process::clock_monitor::ClockMonitorRegistry>,
        memory_accounting: dreamvm_alloc::VmAccounting,
    ) -> Self {
        memory_accounting
            .context(dreamvm_alloc::AllocationCategory::Other)
            .with_scope(|| {
                let atomics_magic_references =
                    crate::erts_internal::AtomicsMagicReferenceDomain::new(identity_domain.clone());
                let counters_magic_references =
                    crate::counters::CountersMagicReferenceDomain::new(identity_domain.clone());
                Self {
                    memory_accounting: memory_accounting.clone(),
                    clock_monitors,
                    unique_integer_counter: AtomicU64::new(1),
                    identity_domain: identity_domain.clone(),
                    counters_magic_references,
                    atomics_magic_references,
                    blocking_pool: Arc::new(
                        dreamvm_resources::blocking_pool::BlockingPoolAccounting::default(),
                    ),
                    prepared_code: crate::prepared_code::PreparedCodeRegistry::with_identity(
                        &identity_domain,
                    ),
                    regex_programs: crate::regex_registry::RegexRegistry::with_identity(
                        &identity_domain,
                    ),
                    gc_accounting: Arc::new(dreamvm_gc::GcAccounting::new()),
                    runtime_metrics: Arc::new(
                        dreamvm_resources::runtime_metrics::RuntimeMetrics::new(),
                    ),
                    scheduler_bindings: dreamvm_process::SchedulerBindings::default(),
                    system_flags: Arc::new(SystemFlagState::new(identity_domain.clone())),
                    spawn_defaults,
                    cookies: Arc::new(RwLock::new(CookieStore::new(identity_domain.clone()))),
                    is_alive: std::sync::atomic::AtomicBool::new(false),
                    debugger_enabled: AtomicBool::new(false),
                    debugger_line_breakpoints: AtomicBool::new(true),
                    coverage_mode: AtomicU8::new(dreamvm_term::CoverageMode::None as u8),
                    virtual_clock: Arc::new(dreamvm_timer::VirtualClock::for_vm_clock(Arc::clone(
                        &clock,
                    ))),
                    clock,
                    virtual_clock_capable: std::sync::atomic::AtomicBool::new(false),
                    test_capabilities: RwLock::new(Vec::new()),
                    live_node: RwLock::new(None),
                    node_name_domain: std::sync::atomic::AtomicU8::new(0),
                    trace: RwLock::new(SessionMap::default()),

                    selected_trace_session_retirements: std::sync::Mutex::new(
                        SelectedTraceSessionRetirements::default(),
                    ),

                    selected_trace_session_retirement_wakers: std::sync::Mutex::new(Vec::new()),
                    pending_selected_trace_session_retirements: std::sync::atomic::AtomicUsize::new(
                        0,
                    ),
                    node_creation: std::sync::atomic::AtomicU32::new(0),
                    node_flags: RwLock::new(crate::lifecycle::NodeFlags::default()),
                    node_flag_queue: std::sync::Mutex::new(Vec::new()),
                    disconnect_queue: std::sync::Mutex::new(Vec::new()),
                    net_kernel_start_queue: Arc::new(crate::lifecycle::NetKernelStartQueue::new()),
                    net_kernel_stop_queue: Arc::new(crate::lifecycle::NetKernelStopQueue::new()),
                    net_ticktime_state: Arc::new(crate::lifecycle::NetTicktimeState::new(60_000)),
                    dynamic_distribution_stop_allowed: std::sync::atomic::AtomicBool::new(false),
                    connect_state: Arc::new(
                        dreamvm_resources::connect_queue::ConnectState::with_identity(
                            identity_domain.clone(),
                        ),
                    ),
                    environment,
                    settings: Arc::new(dreamvm_resources::vm_settings::VmSettings::new()),
                    os_monitor: Arc::new(dreamvm_resources::os_monitor::OsMonitorState::default()),
                    io_accounting: Arc::new(
                        dreamvm_resources::io_accounting::IoAccounting::default(),
                    ),
                    os_signal_inbox: Arc::new(
                        dreamvm_resources::os_signal_inbox::OsSignalInbox::new(identity_domain),
                    ),
                    os_signal_watchers: Arc::new(crate::stdlib::OsSignalWatchers::new()),
                    services: Arc::new(dreamvm_resources::vm_services::VmServices::new()),
                    breakpoints: RwLock::new(HashSet::new()),
                    interpreted_count: AtomicUsize::new(0),
                    debugger: RwLock::new(None),
                    debugger_attached: AtomicBool::new(false),
                    debugger_session_seq: AtomicUsize::new(1),
                    line_breakpoints: RwLock::new(HashSet::new()),
                    line_bp_count: AtomicUsize::new(0),
                    wall_time_enabled: AtomicBool::new(false),
                    sched_wall_enabled_at: std::sync::Mutex::new(None),
                    online_schedulers: AtomicUsize::new(1),
                    total_schedulers: AtomicUsize::new(1),
                    dirty_cpu_schedulers: AtomicUsize::new(1),
                    dirty_cpu_schedulers_online: AtomicUsize::new(1),
                    dirty_cpu_configured: AtomicBool::new(false),
                    dirty_io_schedulers: AtomicUsize::new(
                        dreamvm_resources::runtime_metrics::DIRTY_IO_SCHEDULERS,
                    ),
                    sessions_with_patterns: AtomicU64::new(0),
                    sessions_with_meta_patterns: AtomicU64::new(0),
                    sessions_with_call_count: AtomicU64::new(0),
                    sessions_with_call_time: AtomicU64::new(0),
                    sessions_with_call_memory: AtomicU64::new(0),
                    sessions_with_on_load: AtomicU64::new(0),
                    selected_trace_pattern_generation: AtomicU64::new(1),
                    selected_empty_call_patterns_generation: AtomicU64::new(1),
                    active_message_trace_sessions: AtomicUsize::new(0),
                    active_proc_trace_sessions: AtomicUsize::new(0),
                    active_port_trace_sessions: AtomicUsize::new(0),
                    active_sysmon_msgq_sessions: AtomicUsize::new(0),
                    active_spawn_trace_sessions: AtomicUsize::new(0),
                    system_seq_tracer: RwLock::new(None),
                    system_monitor_features: AtomicUsize::new(0),

                    system_monitor_receiver_liveness: OnceLock::new(),

                    system_profile_port_liveness: OnceLock::new(),
                    system_profile: RwLock::new(None),

                    system_profile_capture_lock: std::sync::Mutex::new(0),

                    system_profile_delivery: std::sync::Mutex::new(
                        SelectedProfileDeliveryOrder::default(),
                    ),
                    system_profile_active: AtomicBool::new(false),
                    msacc_enabled: AtomicBool::new(false),
                    msacc_active: AtomicBool::new(false),
                    msacc_phases: (0..crate::msacc::MAX_PHASE_HOMES)
                        .map(|_| crate::msacc::CacheAlignedPhaseCell::new(0))
                        .collect(),
                    msacc_counters: std::sync::Mutex::new(HashMap::new()),

                    console_input_eof: AtomicBool::new(false),
                    run_queue_observer: std::sync::Mutex::new(None),
                }
            })
    }

    /// Install the live per-normal-scheduler run-queue observer.
    ///
    /// Called once by the scheduler pool at startup with a closure that reads
    /// the per-scheduler read-only run-queue observers plus `AsyncBifVmState`
    /// cells. Last
    /// writer wins (a re-install replaces the prior observer -- the daemon builds
    /// the pool exactly once, so this is a single write in practice). See
    /// [`Self::run_queue_observer`].
    pub fn install_run_queue_observer(&self, observer: RunQueueObserver) {
        if let Ok(mut slot) = self.run_queue_observer.lock() {
            *slot = Some(observer);
        }
    }

    /// Take a live per-normal-scheduler run-queue snapshot: `(run_queue_len,
    /// executing)` in scheduler-id order, or `None` when no pool observer is
    /// installed. Selected readers report the missing authority rather than
    /// inventing a quiescent fallback. Read by
    /// `statistics(run_queue_lengths | active_tasks | total_*)`.
    pub fn run_queue_snapshot(&self) -> Option<Vec<(u64, bool)>> {
        let observer = self.run_queue_observer.lock().ok()?.clone()?;
        Some(observer())
    }
}

#[cfg(test)]
mod selected_profile_order_tests {
    use super::VmRegistries;

    #[test]
    fn canceled_sibling_source_does_not_block_later_profile_event() {
        let vm = VmRegistries::new().expect("qualified test VM clock");
        let first = vm.capture_selected_system_profile_stamp(0).0;
        let canceled = vm.capture_selected_system_profile_stamp(0).0;
        let last = vm.capture_selected_system_profile_stamp(0).0;
        assert_eq!((first, canceled, last), (0, 1, 2));
        vm.cancel_selected_system_profile_delivery(canceled);
        assert!(!vm.selected_system_profile_may_deliver(last));
        assert!(vm.selected_system_profile_may_deliver(first));
        vm.commit_selected_system_profile_delivery(first);
        assert!(vm.selected_system_profile_may_deliver(last));
        vm.commit_selected_system_profile_delivery(last);
    }
}

thread_local! {
    /// The per-VM registries installed by the Scheduler driving the current
    /// slot. `None` outside a slot; off-slot observers retain an explicit VM.
    static CURRENT_VM: RefCell<Option<Arc<VmRegistries>>> = const { RefCell::new(None) };
}

/// Install `vm` as the per-VM state for the running scheduler slot.
///
/// Called by `Scheduler::run_one` right before the dispatch slot starts;
/// paired with [`clear_current_vm`] at slot end. Sibling schedulers install
/// clones of the same VM-owned `Arc`.
pub fn set_current_vm(vm: Arc<VmRegistries>) {
    dreamvm_resources::vm_settings::set_current(
        Arc::clone(&vm.settings),
        Arc::clone(&vm.services),
        Arc::clone(&vm.os_monitor),
        Arc::clone(&vm.io_accounting),
    );
    CURRENT_VM.with(|c| *c.borrow_mut() = Some(vm));
}

/// Remove the per-VM state from the slot-scoped thread-local.
///
/// Called by `Scheduler::run_one` right after the dispatch slot ends;
/// paired with [`set_current_vm`] at slot start.
pub fn clear_current_vm() {
    CURRENT_VM.with(|c| *c.borrow_mut() = None);
    dreamvm_resources::vm_settings::clear_current();
}

/// Snapshot whatever is installed right now, for a caller that is about to
/// install a VM temporarily and must put the previous state back.
///
/// [`clear_current_vm`] restores the *off-slot* state, not the *previous*
/// state. A scheduler epilogue that installs its VM for one operation and then
/// clears it is correct only while nothing outer was installed. Inside
/// `Scheduler::run_entry`, something outer always is, so an unconditional clear
/// silently removes its exact authority for the rest of the entry run.
/// Pair this with [`restore_current_vm`] instead.
#[doc(hidden)]
pub fn snapshot_current_vm() -> Option<Arc<VmRegistries>> {
    current_vm()
}

/// Put back a snapshot taken by [`snapshot_current_vm`].
#[doc(hidden)]
pub fn restore_current_vm(previous: Option<Arc<VmRegistries>>) {
    match previous {
        Some(vm) => set_current_vm(vm),
        None => clear_current_vm(),
    }
}

/// The slot-scoped per-VM registries, if a scheduler slot is currently
/// active on this thread.
///
/// Returns `None` for off-slot callers. Runtime callers outside a dispatch
/// slot must retain an explicit VM handle.
pub fn current_vm() -> Option<Arc<VmRegistries>> {
    CURRENT_VM.with(|c| c.borrow().clone())
}

/// Resolve the exact VM installed for the running scheduler slot.
///
/// Off-slot work must retain an explicit VM handle. This accessor never
/// creates a registry or selects process-wide compatibility state.
///
/// # Panics
///
/// Panics when called without the required installed scheduler context.
pub fn current_or_fallback() -> Arc<VmRegistries> {
    current_vm().expect("VM registry access requires an installed scheduler context")
}

/// Borrow the installed VM for the duration of one synchronous read if a
/// scheduler slot is currently active on this thread.
pub fn try_with_current<R>(f: impl FnOnce(&VmRegistries) -> R) -> Option<R> {
    CURRENT_VM.with(|current| current.borrow().as_ref().map(|vm| f(vm)))
}

/// Borrow the exact installed VM for the duration of one synchronous read.
///
/// The borrow cannot escape the thread-local callback. No owner is cloned and
/// no alternate registry is constructed.
///
/// # Panics
///
/// Panics when called without the required installed scheduler context.
pub fn with_current_or_fallback<R>(f: impl FnOnce(&VmRegistries) -> R) -> R {
    try_with_current(f).expect("VM registry access requires an installed scheduler context")
}

/// Snapshot the current VM's process spawn defaults.
///
/// Requires the exact VM installed for the current scheduler slot. Off-slot
/// observers use their retained VM's spawn-default owner directly.
pub fn spawn_defaults_snapshot() -> dreamvm_process::SpawnDefaults {
    with_current_or_fallback(|vm| vm.spawn_defaults.get())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A drain that skips the queue lock while it reads zero must still see
    /// every retirement: the count is published before the waker runs, so a
    /// consumer that read zero is woken again and reads the new count.
    #[test]
    fn lock_free_retirement_probe_never_loses_an_enqueued_id() {
        const IDS: u64 = 2_000;
        let vm = Arc::new(VmRegistries::new().expect("qualified test VM clock"));
        let (wake_tx, wake_rx) = std::sync::mpsc::channel::<()>();
        let wake_tx = std::sync::Mutex::new(wake_tx);
        vm.register_selected_trace_session_retirement_waker(Arc::new(move || {
            let _ = wake_tx.lock().unwrap().send(());
        }))
        .unwrap();
        let reservations = (1..=IDS)
            .map(|id| (id, vm.reserve_selected_trace_session_retirement().unwrap()))
            .collect::<Vec<_>>();
        let producer = std::thread::spawn(move || {
            for (id, reservation) in reservations {
                reservation.enqueue(id);
            }
        });
        let mut seen = std::collections::BTreeSet::new();
        while seen.len() < IDS as usize {
            while let Some(id) = vm.pop_selected_trace_session_retirement() {
                assert!(seen.insert(id), "retirement {id} delivered twice");
            }
            if seen.len() < IDS as usize {
                // Park exactly as a scheduler does: only a wake ends the wait.
                wake_rx
                    .recv_timeout(std::time::Duration::from_secs(10))
                    .expect("an enqueue always wakes the consumer");
            }
        }
        producer.join().unwrap();
        assert!(!vm.has_pending_selected_trace_session_retirement());
    }

    #[test]
    fn trace_retirement_reservations_preserve_wakes_and_bounded_drain() {
        let vm = Arc::new(VmRegistries::new().expect("qualified test VM clock"));
        let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed = Arc::clone(&wakes);
        vm.register_selected_trace_session_retirement_waker(Arc::new(move || {
            observed.fetch_add(1, Ordering::Release);
        }))
        .unwrap();
        drop(vm.reserve_selected_trace_session_retirement().unwrap());
        assert!(!vm.has_pending_selected_trace_session_retirement());
        assert_eq!(
            vm.selected_trace_session_retirements
                .lock()
                .unwrap()
                .reserved,
            0
        );

        let reservations = (1..=65)
            .map(|id| (id, vm.reserve_selected_trace_session_retirement().unwrap()))
            .collect::<Vec<_>>();
        let capacity = vm
            .selected_trace_session_retirements
            .lock()
            .unwrap()
            .pending
            .capacity();
        for (id, reservation) in reservations {
            reservation.enqueue(id);
        }
        assert_eq!(wakes.load(Ordering::Acquire), 65);
        assert_eq!(
            vm.selected_trace_session_retirements
                .lock()
                .unwrap()
                .pending
                .capacity(),
            capacity
        );
        assert_eq!(
            crate::trace::drain_selected_trace_session_retirements_on(&vm, 64),
            64
        );
        assert!(vm.has_pending_selected_trace_session_retirement());
        assert_eq!(
            crate::trace::drain_selected_trace_session_retirements_on(&vm, 64),
            1
        );
        assert!(!vm.has_pending_selected_trace_session_retirement());
        assert_eq!(vm.pop_selected_trace_session_retirement(), None);
        assert_eq!(
            vm.selected_trace_session_retirements
                .lock()
                .unwrap()
                .reserved,
            0
        );
    }

    #[test]
    fn trace_retirement_racing_producers_and_consumers_preserve_each_id() {
        let vm = Arc::new(VmRegistries::new().expect("qualified test VM clock"));
        let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed = Arc::clone(&wakes);
        vm.register_selected_trace_session_retirement_waker(Arc::new(move || {
            observed.fetch_add(1, Ordering::Release);
        }))
        .unwrap();
        let producers = (0..2)
            .map(|producer| {
                (1..=48)
                    .map(|id| {
                        (
                            producer * 48 + id,
                            vm.reserve_selected_trace_session_retirement().unwrap(),
                        )
                    })
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        let done = AtomicBool::new(false);
        let mut retired = std::thread::scope(|scope| {
            let consumers = (0..2)
                .map(|_| {
                    scope.spawn(|| {
                        let deadline =
                            std::time::Instant::now() + std::time::Duration::from_secs(2);
                        let mut retired = Vec::new();
                        loop {
                            if let Some(id) = vm.pop_selected_trace_session_retirement() {
                                retired.push(id);
                            } else if done.load(Ordering::Acquire)
                                && !vm.has_pending_selected_trace_session_retirement()
                            {
                                return retired;
                            } else {
                                assert!(
                                    std::time::Instant::now() < deadline,
                                    "published finalizer lost progress"
                                );
                                std::thread::yield_now();
                            }
                        }
                    })
                })
                .collect::<Vec<_>>();
            let producers = producers
                .into_iter()
                .map(|reservations| {
                    scope.spawn(move || {
                        for (id, reservation) in reservations {
                            reservation.enqueue(id);
                            std::thread::yield_now();
                        }
                    })
                })
                .collect::<Vec<_>>();
            for producer in producers {
                producer.join().unwrap();
            }
            done.store(true, Ordering::Release);
            consumers
                .into_iter()
                .flat_map(|consumer| consumer.join().unwrap())
                .collect::<Vec<_>>()
        });
        retired.sort_unstable();
        assert_eq!(retired, (1..=96).collect::<Vec<_>>());
        assert_eq!(wakes.load(Ordering::Acquire), 96);
        assert!(!vm.has_pending_selected_trace_session_retirement());
        assert_eq!(
            vm.selected_trace_session_retirements
                .lock()
                .unwrap()
                .reserved,
            0
        );
    }

    #[test]
    fn unique_integer_source_is_per_vm_and_never_wraps() {
        let a = VmRegistries::new().expect("qualified test VM clock");
        let b = VmRegistries::new().expect("qualified test VM clock");
        assert_eq!(a.next_unique_integer(), Some(1));
        assert_eq!(a.next_unique_integer(), Some(2));
        assert_eq!(b.next_unique_integer(), Some(1));
        a.unique_integer_counter
            .store(i64::MAX as u64, Ordering::SeqCst);
        assert_eq!(a.next_unique_integer(), Some(i64::MAX));
        assert_eq!(a.next_unique_integer(), None);
    }

    #[test]
    fn debugger_boot_mode_is_isolated_per_vm() {
        let enabled = VmRegistries::new().expect("qualified test VM clock");
        let default = VmRegistries::new().expect("qualified test VM clock");
        assert!(!enabled.debugger_enabled());
        assert!(!default.debugger_enabled());
        enabled.set_debugger_enabled(true);
        assert!(enabled.debugger_enabled());
        assert!(!default.debugger_enabled());
    }

    #[test]
    fn debugger_line_breakpoints_defaults_and_toggle() {
        let vm = VmRegistries::new().expect("qualified test VM clock");
        assert!(vm.debugger_line_breakpoints());
        assert!(!vm.debugger_enabled());
        assert!(!vm.debugger_line_breakpoints_enabled());

        vm.set_debugger_enabled(true);
        assert!(vm.debugger_line_breakpoints_enabled());

        vm.set_debugger_line_breakpoints(false);
        assert!(!vm.debugger_line_breakpoints());
        assert!(!vm.debugger_line_breakpoints_enabled());
    }

    #[test]
    fn registry_and_vm_context_slots_move_together() {
        let a = Arc::new(VmRegistries::new().expect("qualified test VM clock"));
        let b = Arc::new(VmRegistries::new().expect("qualified test VM clock"));

        set_current_vm(Arc::clone(&a));
        assert!(Arc::ptr_eq(&current_vm().expect("current VM A"), &a));
        assert!(Arc::ptr_eq(
            &dreamvm_resources::vm_settings::current().expect("current settings A"),
            &a.settings
        ));
        assert!(Arc::ptr_eq(
            &dreamvm_resources::vm_settings::current_services().expect("current services A"),
            &a.services
        ));

        set_current_vm(Arc::clone(&b));
        assert!(Arc::ptr_eq(&current_vm().expect("current VM B"), &b));
        assert!(Arc::ptr_eq(
            &dreamvm_resources::vm_settings::current().expect("current settings B"),
            &b.settings
        ));
        assert!(Arc::ptr_eq(
            &dreamvm_resources::vm_settings::current_services().expect("current services B"),
            &b.services
        ));

        clear_current_vm();
        assert!(current_vm().is_none());
        assert!(dreamvm_resources::vm_settings::current().is_none());
        assert!(dreamvm_resources::vm_settings::current_services().is_none());
    }
}

#[cfg(test)]
mod selected_system_flag_tests {
    use super::SystemFlagState;
    use super::SystemLoggerDestination;
    use dreamvm_term::{OwnedTerm, VmIdentityDomain};

    #[test]
    fn a_panic_during_the_system_logger_swap_does_not_poison_later_readers() {
        let flags = SystemFlagState::new(VmIdentityDomain::new());
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = flags.commit_system_logger_after(
                SystemLoggerDestination::Disabled,
                |_| -> Result<(), ()> { panic!("result build failed under the guard") },
            );
        }));
        assert!(panicked.is_err());
        assert_eq!(
            flags.system_logger_destination(),
            SystemLoggerDestination::Registered
        );
        let previous = flags.swap_system_logger_destination(SystemLoggerDestination::Disabled);
        assert_eq!(previous, SystemLoggerDestination::Registered);
    }

    #[test]
    fn concurrent_system_logger_swap_detects_interruption() {
        let domain = VmIdentityDomain::new();
        let pid = domain.mint_pid(1, 0).unwrap();
        let flags = SystemFlagState::new(domain);
        let result = flags.commit_system_logger_after(SystemLoggerDestination::Disabled, |_| {
            flags.swap_system_logger_destination(SystemLoggerDestination::Pid(pid.clone()));
            Ok::<_, ()>(())
        });
        assert!(matches!(
            result,
            Err(super::CommitSystemLoggerError::Interrupted {
                current: SystemLoggerDestination::Pid(_)
            })
        ));
        assert_eq!(
            flags.system_logger_destination(),
            SystemLoggerDestination::Pid(pid)
        );
    }

    #[test]
    fn trace_control_word_preparation_reenters_and_refusal_preserves_each_vm() {
        let a = SystemFlagState::new(VmIdentityDomain::new());
        let b = SystemFlagState::new(VmIdentityDomain::new());
        let refused = a.commit_trace_control_word_after(
            7,
            |prior| {
                assert_eq!(prior, 0);
                assert_eq!(a.trace_control_word(), 0);
                Err::<u32, _>("result preparation refused")
            },
            Ok,
        );
        assert_eq!(refused, Err("result preparation refused"));
        let mut first = true;
        let prior = a
            .commit_trace_control_word_after(
                9,
                |prior| {
                    if first {
                        first = false;
                        a.commit_trace_control_word_after(5, Ok::<_, ()>, Ok)?;
                    }
                    Ok::<_, ()>(prior)
                },
                Ok,
            )
            .unwrap();
        assert_eq!(prior, 5);
        assert_eq!(a.trace_control_word(), 9);
        assert_eq!(b.trace_control_word(), 0);
        let refused = a.commit_trace_control_word_after(11, Ok::<_, &str>, |_| {
            Err::<(), _>("terminal publication refused")
        });
        assert_eq!(refused, Err("terminal publication refused"));
        assert_eq!(a.trace_control_word(), 9);
    }

    #[test]
    fn topology_preparation_reentry_retries_the_exact_prior_generation() {
        let flags = SystemFlagState::new(VmIdentityDomain::new());
        let mut first = true;
        let (prior, displaced) = flags
            .commit_cpu_topology_after(
                OwnedTerm::portable_nil(),
                |prior| {
                    if first {
                        first = false;
                        let (_, displaced) = flags
                            .commit_cpu_topology_after(
                                OwnedTerm::portable_atom(erly_symbols::Atom::known("replacement")),
                                |_| Ok::<_, ()>(()),
                                Ok,
                            )
                            .map_err(|(error, _)| error)?;
                        assert_eq!(displaced.as_portable_atom().unwrap().as_str(), "undefined");
                    }
                    Ok::<_, ()>(prior.as_portable_atom().expect("prior atom").clone())
                },
                Ok,
            )
            .expect("reentrant preparation completes");
        assert_eq!(prior.as_str(), "replacement");
        assert_eq!(
            displaced.as_portable_atom().unwrap().as_str(),
            "replacement"
        );
        let refused = flags.commit_cpu_topology_after(
            OwnedTerm::portable_atom(erly_symbols::Atom::known("refused")),
            |_| Ok::<_, &str>(()),
            |_| Err::<(), _>("publication refusal"),
        );
        assert!(matches!(refused, Err(("publication refusal", _))));
        assert!(flags.cpu_topology_snapshot().as_portable_atom().is_none());
    }

    #[test]
    fn topology_result_refusal_preserves_the_retained_prior_owner() {
        let flags = SystemFlagState::new(VmIdentityDomain::new());
        let refused = flags.commit_cpu_topology_after(
            OwnedTerm::portable_nil(),
            |prior| {
                assert_eq!(
                    prior
                        .as_portable_atom()
                        .expect("default topology atom")
                        .as_str(),
                    "undefined"
                );
                Err::<(), _>("terminal refusal")
            },
            Ok,
        );
        assert!(matches!(refused, Err(("terminal refusal", _))));
        let (prior_name, displaced) = flags
            .commit_cpu_topology_after(
                OwnedTerm::portable_nil(),
                |prior| {
                    Ok::<_, core::convert::Infallible>(
                        prior
                            .as_portable_atom()
                            .expect("retained topology atom")
                            .as_str()
                            .to_owned(),
                    )
                },
                Ok,
            )
            .expect("accepted prior topology");
        assert_eq!(prior_name, "undefined");
        assert_eq!(
            displaced
                .as_portable_atom()
                .expect("displaced topology atom")
                .as_str(),
            "undefined"
        );
    }
}
