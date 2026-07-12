//! `Env` -- the native-BIF call context (NIF-1, ADR 0025).
//!
//! `Env` is the single handle a native BIF body reaches every privileged VM
//! effect through: reduction charging, exception recording, self-identity, the
//! yield check, the cross-process verbs (send / link / monitor / demonitor /
//! exit), and `apply` (re-entering the dispatch loop for a user fun).
//!
//! ## Shape: a zero-cost two-tier forwarder
//!
//! `Env` is a plain struct of two references plus a `Pid` over the exact parts
//! the `#[bif(wants_process = true)]` wrapper already holds -- the executing
//! `proc: &mut Proc` (the self-directed tier: charge / set_exception /
//! should_yield / apply) and `ctx: &mut Proc::Ctx<'_>` (the cross-process tier:
//! the `ProcessTable` the verbs drive). Construction is a field move the
//! optimizer erases; every method is an `#[inline]` forward to the exact call
//! the hand-written body already makes, so there is no added indirection,
//! bounds check, or allocation. A pure BIF that never asks for `Env` gets none
//! constructed -- the macro selects the fast entry statically.
//!
//! ## Why the verbs live on `BifProcess`, not here
//!
//! At layer 5 `Proc::Ctx<'a>` is an OPAQUE associated type -- `Env` cannot name
//! its `ProcessTable` or call `.deliver_send`. Only the interpreter (which sets
//! `Ctx = ProcessBifCtx`) can drive a verb, so each verb is a defaulted
//! [`BifProcess`] method that takes the `ctx`; `Env` is a thin generic
//! forwarder that pairs `self.proc` with `self.ctx` in a disjoint split borrow.
//! `apply` uses the same split (`self.proc.apply_fun(.., Some(&mut *self.ctx))`)
//! under the two-lifetime signature `Env<'e, 'a>` that dodges the invariant
//! `&'a mut Ctx<'a>` lifetime trap. This is the shape the `perf/nif1-env-*`
//! prototype compile-proved; see `docs/perf/experiments/nif-1-env-prototype-
//! findings.md`.
//!
//! ## Ambient term construction (no `heap()` method)
//!
//! `Env` deliberately has no `heap()` / builder handle. Term construction is
//! ambient -- `Term::tuple/cons/binary/reference` take no heap argument (the
//! per-slot thread-local arena) -- so a body freely interleaves self-directed
//! charges, cross-process verbs, and term building with no borrow held across
//! the boundary.

use dreamvm_error::Exception;
use dreamvm_term::Term;
use erly_symbols::{Atom, NodeName, Pid, Ref};

use crate::BifProcess;
use crate::pole::{CanSuspend, IsSuspendable, NoSuspend, Pole};
use crate::{MemoryStats, ProcessSummary};

/// Scheduler priority of a process (`erlang:process_flag(priority, _)`).
///
/// The native mirror of the four-level BEAM run-queue priority
/// (`dreamvm_process::ProcessPriority`, wrapped here so the layer-5 `Env`
/// surface names a priority without depending on the process crate). The new
/// priority takes effect at the process's next re-enqueue, exactly as the BIF
/// path behaves. OTP source: `erl_process.h` `PRIORITY_{MAX,HIGH,NORMAL,LOW}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Priority {
    /// Maximum priority (`PRIORITY_MAX`).
    Max,
    /// High priority (`PRIORITY_HIGH`).
    High,
    /// Normal priority -- the default (`PRIORITY_NORMAL`).
    Normal,
    /// Low priority (`PRIORITY_LOW`).
    Low,
}

/// Why [`Env::register`] rejected a name registration.
///
/// The typed native mirror of the BEAM-observable `register/2` badarg causes
/// (`dreamvm_process::NameRegError` plus the BIF-layer `undefined` guard).
/// OTP source: `erts/emulator/beam/register.c::erts_register_name` (the
/// `fvalue` causes) + `bif.c::register_2` (the `name == am_undefined` reject).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegisterError {
    /// The name is already registered by some other process or port
    /// (`cause => none` on the BEAM side).
    NameTaken,
    /// The target process already holds a registered name -- a process may
    /// hold at most one (`cause => registered_name`).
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
/// `S` is the suspend-capability typestate (v0.8 B3,
/// [`crate::pole`]): [`CanSuspend`] (the default -- fiber tier /
/// in-scheduler receive, phases C/D construct it) or [`NoSuspend`] (the
/// `#[bif]` pole, via the [`BifEnv`] alias and [`Env::new_bif`]). The
/// suspend verbs carry per-METHOD `where S: IsSuspendable` bounds -- the
/// spike-verified encoding that keeps misuse an E0277 with a rendered
/// diagnostic, never a terse E0599.
pub struct Env<'e, 'a, Proc: BifProcess, S: Pole = CanSuspend> {
    /// Self-directed tier: reduction charging, exception recording, yield
    /// check, and `apply` re-entry.
    proc: &'e mut Proc,
    /// Cross-process tier: the opaque per-call context (`ProcessBifCtx` in the
    /// interpreter) every privileged verb routes through.
    ctx: &'e mut Proc::Ctx<'a>,
    /// The executing process's pid -- the implicit sender / linker / observer
    /// for the verbs, and the value `self_pid` reports. The
    /// `wants_process = true` wrapper already holds this as `caller: &Pid`, so
    /// carrying an owned clone here costs a cheap interned-handle copy.
    caller: Pid,
    /// The pole's suspension seam: type-level ABSENT (`()`) on `NoSuspend`,
    /// the yield handle on `CanSuspend` (inhabited by phases C/D). Unified
    /// with `'e` -- the carrier lives exactly as long as the activation's
    /// `Env` borrow (the carrier-lifetime stress test proved the borrow law
    /// identical under this encoding).
    #[allow(dead_code)] // read by the suspend verbs (phase C/D); shape lands at B3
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
    /// The real suspend verbs (`call`/`eval`/`offload`/`sleep`/`checkpoint`,
    /// `03-env-and-suspend.md`) land with their substrate in phases C/D.
    /// This probe pins their LOAD-BEARING ENCODING now -- a per-METHOD
    /// `where S: IsSuspendable` bound on the generic impl -- so the promoted
    /// tribunal case (a `#[bif]` body naming a suspend verb fails as E0277
    /// with the `IsSuspendable` diagnostic rendered) guards the typestate
    /// from B3 onward. Replaced by the first real verb; do not call.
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
    #[inline]
    pub fn set_exception(&mut self, exc: Exception) {
        self.proc.set_exception(exc);
    }

    /// Whether the process has exhausted its reduction budget and should yield.
    #[inline]
    pub fn should_yield(&self) -> bool {
        self.proc.should_yield()
    }

    /// Apply a user fun handle with `args`, re-entering the dispatch loop, and
    /// return its result (`03-env-and-suspend.md` "the `apply` contract").
    ///
    /// `fun_term` is a fun handle -- a `Term` whose repr is a fun value
    /// (a local closure or an external `fun M:F/A`). A non-fun raises
    /// `error:badfun`, an arity mismatch `error:badarity`, matching
    /// `erlang:apply/2`.
    ///
    /// **Non-suspending, on both poles.** `apply` is available on `BifEnv`
    /// (`NoSuspend`) and the suspendable `Env` alike, and on both it is the
    /// in-process, non-suspending re-entry: the fun runs on YOUR process, YOUR
    /// reductions, YOUR fate -- the capability does not change with the caller's
    /// tier. A callee that tries to suspend raises the catchable
    /// `error:{inline_apply_suspended, MFA}` (substrate delta R6, wired with the
    /// first `#[import(inline)]` consumer in C5); until then a suspend attempt
    /// from an applied fun cannot arise, because no suspend verb is reachable
    /// without a `CanSuspend` carrier the callee does not hold.
    ///
    /// The result is the raw `Term`. The typed `apply<T: Decode>` spelling that
    /// decodes the result (like `eval`) rides the public typed-`Env`
    /// consolidation over the `dreamvm-nif` codec; it is not a layer-5 wrap
    /// (the codec lives in a crate this one does not depend on).
    ///
    /// The `proc`/`ctx` disjoint split borrow is what makes this type-check.
    #[inline]
    pub fn apply(&mut self, fun_term: &Term, args: &[Term]) -> Result<Term, Exception> {
        self.proc.apply_fun(fun_term, args, Some(&mut *self.ctx))
    }

    // --- cross-process tier ----------------------------------------------

    /// BEAM `!`: deliver `msg` to `to`. Bad target -> `error:badarg`; a dead pid
    /// succeeds silently.
    #[inline]
    pub fn send(&mut self, to: &Term, msg: Term) -> Result<(), Exception> {
        self.proc.send(&mut *self.ctx, to, msg)
    }

    /// Link the executing process to `target`. Returns whether a link was
    /// established.
    #[inline]
    pub fn link(&mut self, target: &Pid) -> bool {
        self.proc.link(&mut *self.ctx, target)
    }

    /// Remove the link to `target`. Returns whether one existed.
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
    /// {Name, Node})` across nodes), returning the correlation `Ref` (v0.8 C6).
    /// The `{'DOWN', Ref, process, {Name, Node}, Reason}` folds into this
    /// process's mailbox on the remote target's exit (or `noconnection`),
    /// exactly as a BEAM monitor's does -- so a native process watches a remote
    /// OTP process by name with no extra wiring. A non-tuple target, or a
    /// `{Name, Node}` whose node is the local node, is `error:badarg` (use
    /// [`Self::monitor`] for a local pid). Requires distribution to be started.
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
    #[inline]
    pub fn start_timer(&mut self, dest: &Term, delay_ms: u64, msg: Term) -> Result<Ref, Exception> {
        self.proc
            .arm_timer(&mut *self.ctx, dest, delay_ms, msg, true)
    }

    /// Arm a one-shot timer that delivers the bare `msg` to `dest` `delay_ms`
    /// milliseconds from now, and return its `Ref` (BEAM `erlang:send_after/3`).
    /// Like [`Self::start_timer`] but with no `{timeout, Ref, _}` wrapper.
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
    /// table-owned store) -- so this verb's cost shape matches
    /// `persistent_term:get`, no cheaper and no more expensive. Read-mostly by
    /// design: writes stay on the BEAM side (a `put` copies the whole key table
    /// and can trigger a global GC), so there is no native write facade here.
    #[inline]
    pub fn persistent_term_get(&mut self, key: &Term) -> Option<Term> {
        self.proc.persistent_term_get(&mut *self.ctx, key)
    }

    // --- local name registry (C6) ----------------------------------------

    /// Register `name` for `pid` in the node-global local name registry
    /// (BEAM `erlang:register/2`), returning `Err` with the typed cause on the
    /// BEAM-observable failure conditions. This surface addresses processes; a
    /// port is registered only from the BEAM side.
    #[inline]
    pub fn register(&mut self, name: &Atom, pid: &Pid) -> Result<(), RegisterError> {
        self.proc.register_name(&mut *self.ctx, name, pid)
    }

    /// Resolve `name` in the node-global local name registry to its live pid,
    /// or `None` if the name is unregistered (BEAM `erlang:whereis/1` --
    /// which returns the atom `undefined` in that case). A name bound to a
    /// PORT (only possible via BEAM-side `register/2`) also reports `None`:
    /// this native surface addresses processes.
    #[inline]
    pub fn whereis(&mut self, name: &Atom) -> Option<Pid> {
        self.proc.whereis_name(&mut *self.ctx, name)
    }

    /// Remove the registration for `name`, returning whether one existed
    /// (BEAM `erlang:unregister/1`, which raises `badarg` on an absent name --
    /// this verb reports it as `false` instead of raising, the honest native
    /// spelling).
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

    /// Subscribe the executing process to node topology, delivered as
    /// [`KernelMask::NODES`]-gated `Delivery::NodeUp` / `NodeDown` messages, and
    /// return the current connected-node snapshot (`net_kernel:monitor_nodes/2`
    /// with the full-info options).
    ///
    /// Subscribe-then-snapshot: a node that connects during the call may appear
    /// in both the returned snapshot and a delivered `nodeup` (a harmless
    /// duplicate); none is ever missed. Idempotent at the mask level -- calling
    /// twice arms the same bit -- but each call records a subscription, matching
    /// OTP's per-call `monitor_nodes` semantics.
    #[inline]
    pub fn monitor_nodes(&mut self) -> Vec<NodeName> {
        self.proc.monitor_nodes(&mut *self.ctx)
    }

    /// Trap an OS signal, delivered as a [`KernelMask::SIGNALS`](crate::KernelMask)-gated
    /// `Delivery::Signal(sig)` message (`os:set_signal(Sig, handle)`).
    ///
    /// Like OTP, arming `handle` changes the VM-wide disposition for that signal
    /// (the same producer feeds `erl_signal_server` AND every native
    /// subscriber). `Sig::Stop` / `Sig::Info` are accepted but never delivered
    /// (uncatchable / non-portable), matching `os:set_signal`.
    #[inline]
    pub fn trap_signal(&mut self, sig: crate::Sig) {
        self.proc.trap_signal(&mut *self.ctx, sig)
    }

    // --- native child spawn (the daemon seam) ----------------------------

    /// The installed native child-spawn seam, or `None` on a node that hosts no
    /// native processes.
    ///
    /// The handle `dreamvm:spawn_native/2,3` issues its request through. Handed
    /// out rather than wrapped in a `spawn` verb because the request's reply is
    /// a CHANNEL the caller traps over (a `#[bif]` cannot park, and the factory
    /// only runs at the next scheduler slot boundary) -- so the awaiting half
    /// belongs to the BIF, not to `Env`. See
    /// [`NativeSpawner`](crate::NativeSpawner).
    #[inline]
    pub fn native_spawner(&mut self) -> Option<std::sync::Arc<dyn crate::NativeSpawner>> {
        self.proc.native_spawner(&mut *self.ctx)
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
