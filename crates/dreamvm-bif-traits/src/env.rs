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
use erly_symbols::{Pid, Ref};

use crate::BifProcess;
use crate::pole::{CanSuspend, IsSuspendable, NoSuspend, Pole};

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

    /// Re-enter the dispatch loop to apply a user fun with `args`. The
    /// `proc`/`ctx` disjoint split borrow is what makes this type-check.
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
}
