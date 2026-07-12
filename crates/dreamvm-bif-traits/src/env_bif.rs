//! `EnvOps` -- the object-safe `Env` facade a `#[bif(wants_env = true)]` body
//! holds, plus the registration type its dispatch table is built from.
//!
//! ## Why an object-safe facade exists at all
//!
//! [`Env`](crate::Env) is `Env<'e, 'a, Proc: BifProcess, S: Pole>`. Its `Proc`
//! is the INTERPRETER's `ProcessImpl<P>` and its `Proc::Ctx<'a>` is the
//! interpreter's `ProcessBifCtx<'a>` -- both layer-7 types. A BIF crate
//! (`dreamvm-bif-erlang`, layer 6) therefore cannot NAME a concrete `Env`, and
//! `inventory` can only collect a value of a CONCRETE type: a generic
//! `fn(&mut Env<'_, '_, P, NoSuspend>, ..)` is not a function pointer, so it
//! cannot be registered. The two constraints together mean the BIF body must
//! hold the `Env` through an erasure that layer 5 owns.
//!
//! `EnvOps` is that erasure. It carries the whole `NoSuspend` verb set (the
//! `Env` surface minus the suspend verbs), is implemented for `Env` at every
//! pole, and is object-safe -- so `EnvBifFn` is a plain function pointer and
//! [`EnvBifRegistration`] collects like every other BIF registration.
//!
//! ## The pole law is preserved, structurally
//!
//! The suspend verbs (`call` / `eval` / `offload` / `sleep` / `checkpoint`,
//! `03-env-and-suspend.md`) are NOT on this trait and never will be: they need
//! the `CanSuspend` carrier, which a `#[bif]` activation does not have. A BIF
//! body holding `&mut dyn EnvOps` therefore cannot even NAME a suspend verb --
//! B3's law ("a `#[bif]` may not suspend") enforced by absence rather than by
//! an unsatisfiable bound. The concrete `Env`'s per-method `where S:
//! IsSuspendable` bound (and its rendered diagnostic) still governs the
//! CanSuspend contexts that hold a concrete `Env`; the two mechanisms agree.
//!
//! ## Cost
//!
//! One vtable indirection per verb, on a path that already went through a
//! table lookup and a function-pointer call. The verbs themselves are
//! `ProcessTable` mutations; the indirection is not the cost that matters here.

use std::sync::Arc;

use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::Term;
use erly_symbols::{Atom, NodeName, Pid, Ref};

use crate::pole::Pole;
use crate::{
    BifProcess, Env, MemoryStats, NativeSpawner, Priority, ProcessSummary, RegisterError, Sig,
};

/// The object-safe `Env` surface: every non-suspending VM effect, reachable
/// from a BIF body that holds `&mut dyn EnvOps`.
///
/// Implemented once, for [`Env`] at every pole (see the module doc). Each
/// method is the exact `Env` inherent method of the same name -- consult
/// [`Env`] for the per-verb semantics; this trait adds no behaviour of its own.
///
/// The messaging vocabulary (`gen_call_send`, `ReplyTo::reply`,
/// `Dest::resolve`) is generic over `E: EnvOps + ?Sized`, so it is callable
/// from a BIF body (`dyn EnvOps`) and from a native process home (a concrete
/// `Env`) with one spelling.
pub trait EnvOps {
    // --- self-directed tier ----------------------------------------------

    /// See [`Env::self_pid`].
    fn self_pid(&self) -> Pid;
    /// See [`Env::charge`].
    fn charge(&mut self, reductions: u32);
    /// See [`Env::set_exception`].
    fn set_exception(&mut self, exc: Exception);
    /// See [`Env::should_yield`].
    fn should_yield(&self) -> bool;
    /// See [`Env::apply`].
    fn apply(&mut self, fun_term: &Term, args: &[Term]) -> Result<Term, Exception>;

    // --- cross-process tier ----------------------------------------------

    /// See [`Env::send`].
    fn send(&mut self, to: &Term, msg: Term) -> Result<(), Exception>;
    /// See [`Env::link`].
    fn link(&mut self, target: &Pid) -> bool;
    /// See [`Env::unlink`].
    fn unlink(&mut self, target: &Pid) -> bool;
    /// See [`Env::monitor`].
    fn monitor(&mut self, target: &Pid) -> Option<Ref>;
    /// See [`Env::monitor_name`].
    fn monitor_name(&mut self, target: &Term) -> Result<Ref, Exception>;
    /// See [`Env::demonitor`].
    fn demonitor(&mut self, target: &Pid, mref: &Ref, flush: bool) -> bool;
    /// See [`Env::send_exit`].
    fn send_exit(&mut self, target: &Pid, reason: Term);

    // --- timers ------------------------------------------------------------

    /// See [`Env::start_timer`].
    fn start_timer(&mut self, dest: &Term, delay_ms: u64, msg: Term) -> Result<Ref, Exception>;
    /// See [`Env::send_after`].
    fn send_after(&mut self, dest: &Term, delay_ms: u64, msg: Term) -> Result<Ref, Exception>;
    /// See [`Env::cancel_timer`].
    fn cancel_timer(&mut self, timer_ref: &Ref) -> Option<u64>;
    /// See [`Env::read_timer`].
    fn read_timer(&mut self, timer_ref: &Ref) -> Option<u64>;

    // --- node-global state -------------------------------------------------

    /// See [`Env::persistent_term_get`].
    fn persistent_term_get(&mut self, key: &Term) -> Option<Term>;
    /// See [`Env::register`].
    fn register(&mut self, name: &Atom, pid: &Pid) -> Result<(), RegisterError>;
    /// See [`Env::whereis`].
    fn whereis(&mut self, name: &Atom) -> Option<Pid>;
    /// See [`Env::unregister`].
    fn unregister(&mut self, name: &Atom) -> bool;

    // --- runtime process flags ---------------------------------------------

    /// See [`Env::set_trap_exit`].
    fn set_trap_exit(&mut self, on: bool) -> bool;
    /// See [`Env::set_priority`].
    fn set_priority(&mut self, priority: Priority) -> Priority;

    // --- kernel-event subscriptions ----------------------------------------

    /// See [`Env::monitor_nodes`].
    fn monitor_nodes(&mut self) -> Vec<NodeName>;
    /// See [`Env::trap_signal`].
    fn trap_signal(&mut self, sig: Sig);

    // --- native child spawn --------------------------------------------------

    /// See [`Env::native_spawner`].
    fn native_spawner(&mut self) -> Option<Arc<dyn NativeSpawner>>;

    // --- typed introspection reads -----------------------------------------

    /// See [`Env::registered`].
    fn registered(&mut self) -> Vec<Atom>;
    /// See [`Env::nodes`].
    fn nodes(&mut self) -> Vec<NodeName>;
    /// See [`Env::process_summary`].
    fn process_summary(&mut self, pid: &Pid) -> Option<ProcessSummary>;
    /// See [`Env::memory`].
    fn memory(&mut self) -> MemoryStats;
}

impl<Proc: BifProcess, S: Pole> EnvOps for Env<'_, '_, Proc, S> {
    #[inline]
    fn self_pid(&self) -> Pid {
        Env::self_pid(self)
    }
    #[inline]
    fn charge(&mut self, reductions: u32) {
        Env::charge(self, reductions);
    }
    #[inline]
    fn set_exception(&mut self, exc: Exception) {
        Env::set_exception(self, exc);
    }
    #[inline]
    fn should_yield(&self) -> bool {
        Env::should_yield(self)
    }
    #[inline]
    fn apply(&mut self, fun_term: &Term, args: &[Term]) -> Result<Term, Exception> {
        Env::apply(self, fun_term, args)
    }
    #[inline]
    fn send(&mut self, to: &Term, msg: Term) -> Result<(), Exception> {
        Env::send(self, to, msg)
    }
    #[inline]
    fn link(&mut self, target: &Pid) -> bool {
        Env::link(self, target)
    }
    #[inline]
    fn unlink(&mut self, target: &Pid) -> bool {
        Env::unlink(self, target)
    }
    #[inline]
    fn monitor(&mut self, target: &Pid) -> Option<Ref> {
        Env::monitor(self, target)
    }
    #[inline]
    fn monitor_name(&mut self, target: &Term) -> Result<Ref, Exception> {
        Env::monitor_name(self, target)
    }
    #[inline]
    fn demonitor(&mut self, target: &Pid, mref: &Ref, flush: bool) -> bool {
        Env::demonitor(self, target, mref, flush)
    }
    #[inline]
    fn send_exit(&mut self, target: &Pid, reason: Term) {
        Env::send_exit(self, target, reason);
    }
    #[inline]
    fn start_timer(&mut self, dest: &Term, delay_ms: u64, msg: Term) -> Result<Ref, Exception> {
        Env::start_timer(self, dest, delay_ms, msg)
    }
    #[inline]
    fn send_after(&mut self, dest: &Term, delay_ms: u64, msg: Term) -> Result<Ref, Exception> {
        Env::send_after(self, dest, delay_ms, msg)
    }
    #[inline]
    fn cancel_timer(&mut self, timer_ref: &Ref) -> Option<u64> {
        Env::cancel_timer(self, timer_ref)
    }
    #[inline]
    fn read_timer(&mut self, timer_ref: &Ref) -> Option<u64> {
        Env::read_timer(self, timer_ref)
    }
    #[inline]
    fn persistent_term_get(&mut self, key: &Term) -> Option<Term> {
        Env::persistent_term_get(self, key)
    }
    #[inline]
    fn register(&mut self, name: &Atom, pid: &Pid) -> Result<(), RegisterError> {
        Env::register(self, name, pid)
    }
    #[inline]
    fn whereis(&mut self, name: &Atom) -> Option<Pid> {
        Env::whereis(self, name)
    }
    #[inline]
    fn unregister(&mut self, name: &Atom) -> bool {
        Env::unregister(self, name)
    }
    #[inline]
    fn set_trap_exit(&mut self, on: bool) -> bool {
        Env::set_trap_exit(self, on)
    }
    #[inline]
    fn set_priority(&mut self, priority: Priority) -> Priority {
        Env::set_priority(self, priority)
    }
    #[inline]
    fn monitor_nodes(&mut self) -> Vec<NodeName> {
        Env::monitor_nodes(self)
    }
    #[inline]
    fn trap_signal(&mut self, sig: Sig) {
        Env::trap_signal(self, sig);
    }
    #[inline]
    fn native_spawner(&mut self) -> Option<Arc<dyn NativeSpawner>> {
        Env::native_spawner(self)
    }
    #[inline]
    fn registered(&mut self) -> Vec<Atom> {
        Env::registered(self)
    }
    #[inline]
    fn nodes(&mut self) -> Vec<NodeName> {
        Env::nodes(self)
    }
    #[inline]
    fn process_summary(&mut self, pid: &Pid) -> Option<ProcessSummary> {
        Env::process_summary(self, pid)
    }
    #[inline]
    fn memory(&mut self) -> MemoryStats {
        Env::memory(self)
    }
}

/// The Env-holding BIF body: an erased `Env` plus the Erlang argument slice.
///
/// The mirror of `dreamvm_process::ProcessBifFn` for the `wants_env` pole. The
/// args arrive as an owned slice rather than borrowed out of the caller's
/// x-registers because the `Env` holds `&mut` of the executing process, which
/// the register file lives inside.
pub type EnvBifFn = fn(env: &mut dyn EnvOps, args: &[Term]) -> NativeOutcome;

/// An Env-holding BIF registration, submitted by `#[bif(wants_env = true)]`.
///
/// Collected separately from `ProcessBifRegistration` (the two bodies have
/// different signatures) but folded into the SAME `ProcessBifTable` index
/// space, so a `wants_env` BIF is looked up, cost-charged, and IR-hinted
/// exactly like a `wants_process` one.
#[derive(Clone, Copy)]
pub struct EnvBifRegistration {
    /// The Erlang module name, e.g. `"dreamvm"`.
    pub module: &'static str,
    /// The Erlang function name.
    pub function: &'static str,
    /// The Erlang arity (the argument count the body sees, excluding `env`).
    pub arity: u32,
    /// Static reduction cost charged to the calling process.
    pub cost: u32,
    /// The body, via the shim `#[bif]` generates.
    pub func: EnvBifFn,
    /// `module_path!()` at the submission site -- names both sides of a
    /// duplicate-MFA collision.
    pub origin: &'static str,
}

inventory::collect!(EnvBifRegistration);
