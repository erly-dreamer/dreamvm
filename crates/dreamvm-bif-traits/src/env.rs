//! The concrete native-BIF call context.
//!
//! `Env` forwards process effects such as reduction charging, identity,
//! sending, links, monitors, timers, and inline `apply` through [`BifProcess`].
//! A `#[bif(wants_env = true)]` body sees this surface through the object-safe
//! [`crate::EnvOps`] facade because a BIF crate cannot name the interpreter's
//! concrete process and context types.
//!
//! `Env` stores mutable references to the executing process and its opaque
//! per-call context, plus the caller pid. Methods that need both use disjoint
//! borrows of those fields. Pure BIFs do not construct an environment.
//!
//! Term construction remains independent of this handle: `Term` constructors
//! use the active slot arena and do not require a `heap()` method.

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::AppEnvLookupError;
use dreamvm_error::Exception;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::OffHeapTerm;
use dreamvm_term::{Pid, Ref, Term};
use erly_symbols::{Atom, NodeName};

use crate::BifProcess;
use crate::pole::{IsSuspendable, NoSuspend, Pole};
use crate::{MemoryStats, ProcessSummary};

/// Scheduler priority of a process (`erlang:process_flag(priority, _)`).
///
/// The native mirror of the four-level BEAM run-queue priority
/// (`PRIORITY_{MAX,HIGH,NORMAL,LOW}`). The new priority takes effect at the
/// process's next re-enqueue, exactly as the BIF path behaves. This crate
/// wraps the process crate's priority type so the environment surface can name
/// a priority without depending on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Priority {
    /// Maximum priority (`PRIORITY_MAX`).
    Max,
    /// High priority (`PRIORITY_HIGH`).
    High,
    /// Normal priority; the default (`PRIORITY_NORMAL`).
    Normal,
    /// Low priority (`PRIORITY_LOW`).
    Low,
}

/// Why [`Env::register`] rejected a name registration.
///
/// The typed native mirror of the BEAM-observable `register/2` `badarg`
/// causes, plus failure to admit a Rust-supplied atom into this VM. The causes
/// mirror OTP's `erts_register_name` and `register_2`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegisterError {
    /// The VM could not admit a dynamically supplied atom name.
    ///
    /// Fixed protocol names should be constructed with `Atom::known`; names
    /// selected at runtime should normally enter through the VM's `Node`.
    AtomLimit,
    /// The name is already registered by some other process or port
    /// (`cause => none` on the BEAM side).
    NameTaken,
    /// The target process already holds a registered name. A process may hold
    /// at most one (`cause => registered_name`).
    AlreadyRegistered,
    /// The target process is not alive (`cause => notalive`).
    NotAlive,
    /// The name is reserved: the atom `undefined` is the "not registered"
    /// sentinel and cannot be registered (OTP `register_2` rejects it).
    ReservedName,
}

/// The native call context. See the module doc for the design.
///
/// `'e` is the call-duration borrow of the process + context; `'a` is the
/// lifetime parameter of `Proc::Ctx<'a>` (the service handles it borrows),
/// kept distinct from `'e` so the ctx borrow is `&'e mut Ctx<'a>`, never the
/// invariant `&'a mut Ctx<'a>`.
///
/// `S` is an internal suspend-capability marker ([`crate::pole`]). The default
/// is [`NoSuspend`], the only context a runtime constructs today, via [`BifEnv`]
/// and [`Env::new_bif`]. The reserved suspendable marker is runtime scaffolding,
/// not part of `dreamvm-native`'s application facade.
pub struct Env<'e, 'a, Proc: BifProcess, S: Pole = NoSuspend> {
    /// Self-directed tier: reduction charging, exception recording, yield
    /// check, and `apply` re-entry.
    proc: &'e mut Proc,
    /// Cross-process tier: the opaque per-call context (`ProcessBifCtx` in the
    /// interpreter) every privileged verb routes through.
    ctx: &'e mut Proc::Ctx<'a>,
    /// The executing process's pid: the implicit sender, linker, and observer
    /// for the verbs, and the value `self_pid` reports. The dispatch wrapper
    /// already holds this as a borrowed pid, so carrying an owned clone here
    /// costs a cheap interned-handle copy.
    caller: Pid,
    /// The pole's suspension seam: type-level ABSENT (`()`) on `NoSuspend`,
    /// the placeholder carrier on the reserved suspendable marker. Unified
    /// with `'e`, so a future real carrier cannot outlive the activation's
    /// `Env` borrow.
    #[allow(dead_code)]
    carrier: S::Carrier<'e>,
}

/// The `#[bif]` pole's `Env`: the non-suspending call context every BIF body
/// receives. Naming a suspend verb through it is a compile error that
/// explains itself (see [`crate::pole::IsSuspendable`]).
pub type BifEnv<'e, 'a, Proc> = Env<'e, 'a, Proc, NoSuspend>;

impl<'e, 'a, Proc: BifProcess> Env<'e, 'a, Proc, NoSuspend> {
    /// Construct the `#[bif]` pole's `Env` from the exact parts a
    /// `wants_process` wrapper already holds. The `NoSuspend` carrier is
    /// `()`, so this is byte-identical to the pre-typestate constructor.
    #[inline]
    pub fn new_bif(proc: &'e mut Proc, ctx: &'e mut Proc::Ctx<'a>, caller: Pid) -> Self {
        Env {
            proc,
            ctx,
            caller,
            carrier: (),
        }
    }
}

impl<'e, 'a, Proc: BifProcess, S: Pole> Env<'e, 'a, Proc, S> {
    /// TEST/TRIBUNAL SEAM (doc-hidden): the suspend-verb encoding probe.
    ///
    /// This probe pins the intended per-method `where S: IsSuspendable`
    /// encoding and its compiler diagnostic until a real suspend method exists.
    /// It has no runtime behavior and must not be called by application code.
    #[doc(hidden)]
    #[inline]
    pub fn __suspend_probe(&mut self)
    where
        S: IsSuspendable,
    {
    }

    // --- self-directed tier ----------------------------------------------

    /// The executing process's pid.
    #[inline]
    pub fn self_pid(&self) -> Pid {
        self.caller.clone()
    }

    /// Charge `reductions` against the executing process's budget.
    #[inline]
    pub fn charge(&mut self, reductions: u32) {
        self.proc.charge_reductions(reductions);
    }

    /// Record the exception this BIF raises.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[inline]
    pub fn set_exception(&mut self, exc: Exception) {
        self.proc.set_exception(exc);
    }

    /// Whether the process has exhausted its reduction budget and should yield.
    #[inline]
    pub fn should_yield(&self) -> bool {
        self.proc.should_yield()
    }

    /// Mint a fresh reference in the current VM's reference space.
    ///
    /// The runtime owns both the canonical local node and the counter shared
    /// by all reference sources. Native callers receive the resulting
    /// reference without observing or duplicating that allocation policy.
    #[inline]
    pub fn make_ref(&mut self) -> Ref {
        self.proc.make_ref(&mut *self.ctx)
    }

    /// Mint a VM-owned magic-marked reference for an opaque runtime object.
    #[doc(hidden)]
    #[inline]
    pub fn make_magic_ref(&mut self) -> Ref {
        self.proc.make_magic_ref(&mut *self.ctx)
    }

    /// Decode one Rustler/ERTS NIF external term through this VM's atom and
    /// active-code state.
    ///
    /// This is Rustler compatibility plumbing rather than a preferred
    /// DREAM-native codec path: the NIF operation has its own compressed-input
    /// and consumed-prefix contract. Native BIFs should accept typed
    /// `dreamvm-nif` arguments. Runtime code that owns ETF bytes should use the
    /// option-aware decoders in `dreamvm-etf`; BEAM code should use
    /// `erlang:binary_to_term/1,2`.
    #[doc(hidden)]
    #[inline]
    pub fn decode_nif_external_term(&mut self, data: &[u8], safe: bool) -> Option<(Term, usize)> {
        self.proc
            .decode_nif_external_term(&mut *self.ctx, data, safe)
    }

    /// Return the opaque identity used to bind retained Rustler local pids to
    /// this VM.
    ///
    /// This is Rustler compatibility plumbing. DREAM-native code should carry
    /// canonical [`Pid`] values and use [`Self::send`] or a native process
    /// handle.
    #[doc(hidden)]
    #[inline]
    pub fn local_pid_domain(&mut self) -> crate::LocalPidDomain {
        self.proc.local_pid_domain(&mut *self.ctx)
    }

    /// The executing process's group leader, with the BEAM self fallback for
    /// a process that has not been assigned one explicitly.
    #[inline]
    pub fn group_leader(&mut self) -> Pid {
        self.proc.group_leader(&mut *self.ctx)
    }

    /// Apply a user fun handle with `args`, re-entering the dispatch loop, and
    /// return its result.
    ///
    /// `fun_term` is a fun handle, a `Term` whose repr is a fun value (a local
    /// closure or an external `fun M:F/A`). A non-fun raises `error:badfun`;
    /// an arity mismatch raises `error:badarity`, matching `erlang:apply/2`.
    ///
    /// `apply` is always an in-process, non-suspending re-entry: the fun runs
    /// on the calling process and its reduction budget.
    /// Selected execution-word builds do not expose an inline-import host and
    /// this compatibility method fails closed instead of entering BEAM code
    /// through an owning [`Term`] boundary.
    ///
    /// The result is the raw `Term`. The typed `apply` that decodes the result
    /// belongs in a higher layer alongside the codec this crate does not depend
    /// on.
    ///
    /// # Errors
    ///
    /// Returns the exception the fun raised: `error:badfun` for a non-fun
    /// `fun_term`, or `error:badarity` on an arity mismatch.
    #[inline]
    pub fn apply(&mut self, fun_term: &Term, args: &[Term]) -> Result<Term, Exception> {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            self.proc.apply_fun(fun_term, args, Some(&mut *self.ctx))
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            let _ = (fun_term, args);
            Err(Exception::system_limit_no_interner())
        }
    }

    // --- cross-process tier ----------------------------------------------

    /// BEAM `!`: deliver `msg` to `to`. Bad target -> `error:badarg`; a dead pid
    /// succeeds silently.
    ///
    /// # Errors
    ///
    /// Returns `error:badarg` when `to` is an atom or a local `{Name, Node}`
    /// pair naming no registered process, or when the delivery path rejects
    /// the target term's shape outright. A dead pid is not an error: the
    /// message is dropped silently, matching BEAM `!`.
    #[inline]
    pub fn send(&mut self, to: &Term, msg: Term) -> Result<(), Exception> {
        self.proc.send(&mut *self.ctx, to, msg)
    }

    /// Deliver through Rustler's normal-call `enif_send` semantics.
    ///
    /// This deliberately differs from [`Self::send`]: it accepts only a local
    /// pid and returns false when either the caller is exiting or the target
    /// is gone at delivery admission.
    ///
    /// This is Rustler compatibility plumbing. DREAM-native BIFs should use
    /// [`Self::send`] for BEAM `!` semantics or an explicit native process
    /// handle for host messaging.
    #[doc(hidden)]
    #[inline]
    pub fn nif_send(&mut self, target: &Pid, msg: Term) -> bool {
        self.proc.nif_send(&mut *self.ctx, target, msg)
    }

    /// Link the executing process to `target`. Returns whether a link was
    /// established.
    #[inline]
    pub fn link(&mut self, target: &Pid) -> bool {
        self.proc.link(&mut *self.ctx, target)
    }

    /// Remove the link to `target`.
    ///
    /// The operation is idempotent for a live caller, matching `unlink/1`.
    /// The return value reports whether the caller could perform the effect.
    #[inline]
    pub fn unlink(&mut self, target: &Pid) -> bool {
        self.proc.unlink(&mut *self.ctx, target)
    }

    /// Monitor `target`, returning the freshly-minted monitor `Ref` (or `None`
    /// if it cannot be monitored).
    #[inline]
    pub fn monitor(&mut self, target: &Pid) -> Option<Ref> {
        self.proc.monitor(&mut *self.ctx, target)
    }

    /// Monitor a remote registered name `{Name, Node}` (BEAM `monitor(process,
    /// {Name, Node})` across nodes), returning the correlation `Ref`.
    /// The `{'DOWN', Ref, process, {Name, Node}, Reason}` folds into this
    /// process's mailbox on the remote target's exit (or `noconnection`),
    /// exactly as a BEAM monitor's does, so a native process watches a remote
    /// OTP process by name with no extra wiring. A non-tuple target, or a
    /// `{Name, Node}` whose node is the local node, is `error:badarg` (use
    /// [`Self::monitor`] for a local pid). Requires distribution to be started.
    ///
    /// # Errors
    ///
    /// Returns `error:badarg` when `target` is not a 2-element tuple of
    /// atoms, or its node element names the local node (including
    /// `nonode@nohost`). Also propagates whatever exception
    /// `setup_remote_name_monitor` raises while arming the remote-side
    /// monitor.
    #[inline]
    pub fn monitor_name(&mut self, target: &Term) -> Result<Ref, Exception> {
        self.proc.monitor_name(&mut *self.ctx, target)
    }

    /// Drop the monitor `mref` on `target`; `flush` also removes an
    /// already-queued `DOWN`. Returns whether a live monitor was removed.
    #[inline]
    pub fn demonitor(&mut self, target: &Pid, mref: &Ref, flush: bool) -> bool {
        self.proc.demonitor(&mut *self.ctx, target, mref, flush)
    }

    /// Send an exit signal to `target` with `reason` (BEAM `exit/2`).
    #[inline]
    pub fn send_exit(&mut self, target: &Pid, reason: Term) {
        self.proc.send_exit(&mut *self.ctx, target, reason);
    }

    // --- timers (A6) -----------------------------------------------------

    /// Arm a one-shot timer that delivers `{timeout, Ref, msg}` to `dest`
    /// `delay_ms` milliseconds from now, and return its `Ref` (BEAM
    /// `erlang:start_timer/3`). `dest` is a local pid or a locally registered
    /// name (an atom resolved at fire time); a remote pid is `error:badarg`.
    /// The message is detached off-heap at arm. A fired timer arrives as an
    /// ordinary message.
    ///
    /// # Errors
    ///
    /// Returns `error:badarg` when `dest` is a remote pid or otherwise not a
    /// valid local pid / registered-name term for `arm_native_timer` to
    /// accept.
    #[inline]
    pub fn start_timer(&mut self, dest: &Term, delay_ms: u64, msg: Term) -> Result<Ref, Exception> {
        self.proc
            .arm_timer(&mut *self.ctx, dest, delay_ms, msg, true)
    }

    /// Arm a one-shot timer that delivers the bare `msg` to `dest` `delay_ms`
    /// milliseconds from now, and return its `Ref` (BEAM `erlang:send_after/3`).
    /// Like [`Self::start_timer`] but with no `{timeout, Ref, _}` wrapper.
    ///
    /// # Errors
    ///
    /// Returns `error:badarg` when `dest` is a remote pid or otherwise not a
    /// valid local pid / registered-name term for `arm_native_timer` to
    /// accept.
    #[inline]
    pub fn send_after(&mut self, dest: &Term, delay_ms: u64, msg: Term) -> Result<Ref, Exception> {
        self.proc
            .arm_timer(&mut *self.ctx, dest, delay_ms, msg, false)
    }

    /// Cancel the timer `timer_ref`, returning the milliseconds it had left, or
    /// `None` if it already fired / was cancelled (BEAM `erlang:cancel_timer/1`).
    #[inline]
    pub fn cancel_timer(&mut self, timer_ref: &Ref) -> Option<u64> {
        self.proc.access_timer(&mut *self.ctx, timer_ref, true)
    }

    /// Read the milliseconds remaining on `timer_ref` without cancelling it, or
    /// `None` if it already fired (BEAM `erlang:read_timer/1`). Non-destructive.
    #[inline]
    pub fn read_timer(&mut self, timer_ref: &Ref) -> Option<u64> {
        self.proc.access_timer(&mut *self.ctx, timer_ref, false)
    }

    // --- persistent_term read (C6) ---------------------------------------

    /// Read the value stored under `key` in the node-global `persistent_term`
    /// store, or `None` if the key is absent (BEAM `persistent_term:get/1,2`).
    ///
    /// The value is copied into the caller's arena, exactly as the BIF read
    /// does (the reader owns a GC-able copy and never holds a pointer into the
    /// table-owned store), so this verb's cost shape matches
    /// `persistent_term:get`. Read-mostly by design: writes stay on the BEAM
    /// side (a `put` copies the whole key table and can trigger a global GC),
    /// so there is no native write facade here.
    #[inline]
    pub fn persistent_term_get(&mut self, key: &Term) -> Option<Term> {
        self.proc.persistent_term_get(&mut *self.ctx, key)
    }

    /// Read a value from OTP's live application environment.
    ///
    /// `app` and `key` are compile-time atom names emitted by `#[app_env]`.
    /// The lookup is read-through: changes made by `application:set_env/3,4`
    /// are visible to the next call. `Ok(None)` is the ordinary
    /// `application:get_env/2` `undefined` result; a runtime lookup failure is
    /// preserved separately.
    ///
    /// # Errors
    ///
    /// Returns `Err(AppEnvLookupError)`, wrapping the concrete cause via
    /// [`std::error::Error::source`], when: this BIF context has no ETS
    /// registry attached (an off-slot / boot-eval context, where application
    /// environment state is unavailable); interning the `ac_tab`, `env`,
    /// `app`, or `key` atom exhausts the atom table; the `ac_tab` registry
    /// lock is poisoned; or the underlying `ac_tab` lookup fails for a reason
    /// other than a missing key (a missing key is `Ok(None)`, not an error).
    #[inline]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn application_env(
        &mut self,
        app: &'static str,
        key: &'static str,
    ) -> Result<Option<Term>, AppEnvLookupError> {
        self.proc.application_env(&mut *self.ctx, app, key)
    }

    /// Construct an atom term from a name selected at runtime.
    ///
    /// This applies the executing VM's atom quota. Use `Atom::known` with
    /// `Term::atom` for fixed protocol names.
    ///
    /// # Errors
    ///
    /// Returns `system_limit` when the name exceeds BEAM's atom-name limit or
    /// the VM or process atom capacity is exhausted.
    #[inline]
    pub fn intern_atom(&mut self, name: &str) -> Result<Term, Exception> {
        self.proc.intern_atom(&mut *self.ctx, name)
    }

    /// Intern a Latin-1 atom through this VM's atom table.
    ///
    /// The bytes are decoded one-for-one as ISO-8859-1 codepoints. The runtime
    /// applies the same atom-name and capacity limits as BEAM atom creation.
    ///
    /// # Errors
    ///
    /// Returns `error:system_limit` when `bytes` exceeds BEAM's atom-name
    /// limit or the VM or process atom capacity is exhausted.
    #[inline]
    pub fn intern_atom_latin1(&mut self, bytes: &[u8]) -> Result<Atom, Exception> {
        self.proc.intern_atom_latin1(&mut *self.ctx, bytes)
    }

    /// Look up a Latin-1 atom without inserting a new atom-table entry.
    #[inline]
    pub fn existing_atom_latin1(&mut self, bytes: &[u8]) -> Option<Atom> {
        self.proc.existing_atom_latin1(&mut *self.ctx, bytes)
    }

    /// Normalize `pid` when it belongs to this VM, rejecting remote pids.
    #[inline]
    pub fn canonical_local_pid(&mut self, pid: &Pid) -> Option<Pid> {
        self.proc.canonical_local_pid(&mut *self.ctx, pid)
    }

    /// Whether `pid` is a live local process as observed by this call.
    #[inline]
    pub fn is_process_alive(&mut self, pid: &Pid) -> bool {
        self.proc.is_process_alive(&mut *self.ctx, pid)
    }

    // --- local name registry (C6) ----------------------------------------

    /// Register `name` for `pid` in the node-global local name registry
    /// (BEAM `erlang:register/2`), returning `Err` with the typed cause on the
    /// BEAM-observable failure conditions. This surface addresses processes; a
    /// port is registered only from the BEAM side.
    ///
    /// # Errors
    ///
    /// Returns [`RegisterError::ReservedName`] for the `undefined` sentinel
    /// atom; [`RegisterError::AtomLimit`] when interning `name` exhausts the
    /// atom table; [`RegisterError::NotAlive`] when `pid` is not a live local
    /// process (checked both before and, on a race, after the registry
    /// write); [`RegisterError::NameTaken`] when `name` is already registered
    /// to another process; and [`RegisterError::AlreadyRegistered`] when
    /// `pid` already holds a different registered name.
    #[inline]
    pub fn register(&mut self, name: &Atom, pid: &Pid) -> Result<(), RegisterError> {
        self.proc.register_name(&mut *self.ctx, name, pid)
    }

    /// Resolve `name` in the node-global local name registry to its live pid,
    /// or `None` if the name is unregistered. BEAM `erlang:whereis/1` returns
    /// the atom `undefined` in that case. A name bound to a
    /// PORT (only possible via BEAM-side `register/2`) also reports `None`:
    /// this native surface addresses processes.
    #[inline]
    pub fn whereis(&mut self, name: &Atom) -> Option<Pid> {
        self.proc.whereis_name(&mut *self.ctx, name)
    }

    /// Remove the registration for `name`, returning whether one existed.
    ///
    /// BEAM `erlang:unregister/1` raises `badarg` on an absent name; this Rust
    /// API reports that case as `false` instead.
    #[inline]
    pub fn unregister(&mut self, name: &Atom) -> bool {
        self.proc.unregister_name(&mut *self.ctx, name)
    }

    // --- runtime process flags (C6) --------------------------------------

    /// Toggle the executing process's `trap_exit` flag, returning its previous
    /// value (BEAM `erlang:process_flag(trap_exit, _)`). When set, exit signals
    /// from links arrive as `{'EXIT', From, Reason}` messages instead of
    /// propagating.
    #[inline]
    pub fn set_trap_exit(&mut self, on: bool) -> bool {
        self.proc.set_trap_exit(&mut *self.ctx, on)
    }

    /// Set the executing process's scheduler `priority`, returning its previous
    /// value (BEAM `erlang:process_flag(priority, _)`). The new priority takes
    /// effect at the next re-enqueue.
    #[inline]
    pub fn set_priority(&mut self, priority: Priority) -> Priority {
        self.proc.set_priority(&mut *self.ctx, priority)
    }

    // --- kernel-event subscriptions (C7) ---------------------------------

    /// Subscribe the executing process to node topology and return the current
    /// connected-node snapshot (`net_kernel:monitor_nodes/2` with the full-info
    /// options). Node-up and node-down changes are delivered as messages gated
    /// by [`KernelMask::NODES`](crate::KernelMask::NODES).
    ///
    /// Subscribe-then-snapshot: a node that connects during the call may appear
    /// in both the returned snapshot and a delivered `nodeup` (a harmless
    /// duplicate); none is ever missed. Idempotent at the mask level (calling
    /// twice arms the same bit), but each call records a subscription, matching
    /// OTP's per-call `monitor_nodes` semantics.
    #[inline]
    pub fn monitor_nodes(&mut self) -> Vec<NodeName> {
        self.proc.monitor_nodes(&mut *self.ctx)
    }

    /// Trap an OS signal, delivered as a signal message gated by
    /// [`KernelMask::SIGNALS`](crate::KernelMask) (`os:set_signal(Sig, handle)`).
    ///
    /// Like OTP, arming `handle` changes the VM-wide disposition for that signal
    /// (the same producer feeds `erl_signal_server` and every native
    /// subscriber). [`Sig::Stop`](crate::Sig::Stop) and
    /// [`Sig::Info`](crate::Sig::Info) are accepted but never delivered
    /// (uncatchable or non-portable), matching `os:set_signal`.
    #[inline]
    pub fn trap_signal(&mut self, sig: crate::Sig) {
        self.proc.trap_signal(&mut *self.ctx, sig)
    }

    // --- native child spawn (the daemon seam) ----------------------------

    /// Native child types installed for this VM.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[inline]
    pub fn native_types(&mut self) -> Vec<String> {
        self.proc.native_types(&mut *self.ctx)
    }

    /// Issue one native child spawn from this exact executing resident.
    ///
    /// # Errors
    ///
    /// Returns the exact [`crate::NativeSpawnError`] reported before the
    /// cancellation-owning spawn future can be issued.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[inline]
    pub fn request_native_spawn(
        &mut self,
        ty: &str,
        init_args: OffHeapTerm,
        name: Option<Atom>,
    ) -> Result<crate::NativeSpawnFuture, crate::NativeSpawnError> {
        self.proc
            .request_native_spawn(&mut *self.ctx, ty, init_args, name)
    }

    // --- typed introspection reads (E3, the Rust-facing twin) ------------
    //
    // Direct, typed reads of the BEAM side with no eval hop: the executing
    // process is on the scheduler thread, so these read the authoritative
    // `ProcessTable` in place. The off-VM twin of each (for a caller NOT on the
    // scheduler) is a `SubstrateQuery` round-trip -- see
    // `dreamvm_node_substrate::DreamSubstrateTx`.

    /// The node-global registered names (`erlang:registered/0`), as the atoms
    /// themselves rather than terms.
    #[inline]
    pub fn registered(&mut self) -> Vec<Atom> {
        self.proc.registered(&mut *self.ctx)
    }

    /// The currently connected nodes (`erlang:nodes/0`). A PURE read: unlike
    /// [`Self::monitor_nodes`] it arms no topology subscription.
    #[inline]
    pub fn nodes(&mut self) -> Vec<NodeName> {
        self.proc.nodes(&mut *self.ctx)
    }

    /// A typed `process_info`-shaped summary of `pid`, or `None` if it is not
    /// live. On-scheduler this is a direct read; the off-VM twin is a stated
    /// round-trip (a cross-process `process_info` is scheduler-owned state).
    #[inline]
    pub fn process_summary(&mut self, pid: &Pid) -> Option<ProcessSummary> {
        self.proc.process_summary(&mut *self.ctx, pid)
    }

    /// The node-wide process-tier memory aggregates (`erlang:memory()`-shaped).
    #[inline]
    pub fn memory(&mut self) -> MemoryStats {
        self.proc.memory(&mut *self.ctx)
    }
}
