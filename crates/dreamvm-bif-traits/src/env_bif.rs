//! Non-suspending VM effects for `#[bif(wants_env = true)]` functions.
//!
//! A BIF body receives `&mut dyn `[`EnvOps`] when it requests an environment.
//! The runtime supplies the implementation; application code does not construct
//! one. Suspension methods are deliberately absent. Use a dirty BIF for long
//! blocking work and a native process home for work which needs to wait and
//! resume.

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::AppEnvLookupError;
use dreamvm_error::{Exception, NativeOutcome};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::OffHeapTerm;
use dreamvm_term::{Pid, Ref, Term};
use erly_symbols::{Atom, NodeName};

use crate::pole::Pole;
use crate::{
    BifProcess, Env, LocalPidDomain, MemoryStats, NifExternalTermDecoder, Priority, ProcessSummary,
    RegisterError, Sig,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::{NativeSpawnError, NativeSpawnFuture};

/// Non-suspending VM operations available to a native BIF body.
///
/// Request this context with `#[bif(..., wants_env = true)]` and accept
/// `&mut dyn EnvOps` as the function's first argument. The methods expose the
/// executing process's identity, messaging and relationship effects, timers,
/// application environment, atom interning, and point-in-time introspection.
/// Consult the linked [`Env`] methods for each operation's BEAM semantics.
///
/// The [`NifExternalTermDecoder`] supertrait and the doc-hidden
/// `local_pid_domain`/`nif_send` methods are Rustler compatibility seams.
/// DREAM-native BIF bodies should use the ordinary methods on this trait; they
/// should not call those adapter hooks directly.
pub trait EnvOps: NifExternalTermDecoder {
    // --- self-directed tier ----------------------------------------------

    /// See [`Env::self_pid`].
    fn self_pid(&self) -> Pid;
    /// See [`Env::charge`].
    fn charge(&mut self, reductions: u32);
    /// See [`Env::set_exception`].
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn set_exception(&mut self, exc: Exception);
    /// See [`Env::should_yield`].
    fn should_yield(&self) -> bool;
    /// See [`Env::make_ref`].
    fn make_ref(&mut self) -> Ref;
    /// VM-internal opaque-object reference minting seam.
    #[doc(hidden)]
    fn make_magic_ref(&mut self) -> Ref;
    /// Rustler compatibility seam; see [`Env::local_pid_domain`]. Native code
    /// should carry canonical pids and use [`Self::send`].
    #[doc(hidden)]
    fn local_pid_domain(&mut self) -> LocalPidDomain;
    /// See [`Env::group_leader`].
    fn group_leader(&mut self) -> Pid;
    /// See [`Env::apply`].
    ///
    /// # Errors
    ///
    /// Returns `error:badfun` when `fun_term` is not a fun value, or
    /// `error:badarity` when the fun's arity does not match `args`.
    fn apply(&mut self, fun_term: &Term, args: &[Term]) -> Result<Term, Exception>;

    // --- cross-process tier ----------------------------------------------

    /// See [`Env::send`].
    ///
    /// # Errors
    ///
    /// Returns `error:badarg` when `to` is an atom or a local `{Name,
    /// Node}` pair naming no registered process, or the target term's shape
    /// is otherwise rejected. A dead pid is not an error.
    fn send(&mut self, to: &Term, msg: Term) -> Result<(), Exception>;
    /// Rustler compatibility seam; see [`Env::nif_send`]. Native code should
    /// use [`Self::send`] or an explicit native process handle.
    #[doc(hidden)]
    fn nif_send(&mut self, target: &Pid, msg: Term) -> bool;
    /// See [`Env::link`].
    fn link(&mut self, target: &Pid) -> bool;
    /// See [`Env::unlink`].
    fn unlink(&mut self, target: &Pid) -> bool;
    /// See [`Env::monitor`].
    fn monitor(&mut self, target: &Pid) -> Option<Ref>;
    /// See [`Env::monitor_name`].
    ///
    /// # Errors
    ///
    /// Returns `error:badarg` when `target` is not a 2-element tuple of
    /// atoms, or its node element names the local node.
    fn monitor_name(&mut self, target: &Term) -> Result<Ref, Exception>;
    /// See [`Env::demonitor`].
    fn demonitor(&mut self, target: &Pid, mref: &Ref, flush: bool) -> bool;
    /// See [`Env::send_exit`].
    fn send_exit(&mut self, target: &Pid, reason: Term);

    // --- timers ------------------------------------------------------------

    /// See [`Env::start_timer`].
    ///
    /// # Errors
    ///
    /// Returns `error:badarg` when `dest` is a remote pid or otherwise not a
    /// valid local pid / registered-name term.
    fn start_timer(&mut self, dest: &Term, delay_ms: u64, msg: Term) -> Result<Ref, Exception>;
    /// See [`Env::send_after`].
    ///
    /// # Errors
    ///
    /// Returns `error:badarg` when `dest` is a remote pid or otherwise not a
    /// valid local pid / registered-name term.
    fn send_after(&mut self, dest: &Term, delay_ms: u64, msg: Term) -> Result<Ref, Exception>;
    /// See [`Env::cancel_timer`].
    fn cancel_timer(&mut self, timer_ref: &Ref) -> Option<u64>;
    /// See [`Env::read_timer`].
    fn read_timer(&mut self, timer_ref: &Ref) -> Option<u64>;

    // --- node-global state -------------------------------------------------

    /// See [`Env::persistent_term_get`].
    fn persistent_term_get(&mut self, key: &Term) -> Option<Term>;
    /// See [`Env::application_env`].
    ///
    /// # Errors
    ///
    /// Returns `Err(AppEnvLookupError)`, wrapping the concrete cause, when
    /// this BIF context has no ETS registry attached, interning the lookup
    /// atoms exhausts the atom table, the `ac_tab` registry lock is
    /// poisoned, or the underlying `ac_tab` lookup fails for a reason other
    /// than a missing key.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn application_env(
        &mut self,
        app: &'static str,
        key: &'static str,
    ) -> Result<Option<Term>, AppEnvLookupError>;
    /// See [`Env::intern_atom`].
    ///
    /// # Errors
    ///
    /// Returns `error:system_limit` when `name` exceeds BEAM's atom-name
    /// limit or the VM or process atom capacity is exhausted.
    fn intern_atom(&mut self, name: &str) -> Result<Term, Exception>;
    /// See [`Env::intern_atom_latin1`].
    ///
    /// # Errors
    ///
    /// Returns `error:system_limit` when `bytes` exceeds BEAM's atom-name
    /// limit or the VM or process atom capacity is exhausted.
    fn intern_atom_latin1(&mut self, bytes: &[u8]) -> Result<Atom, Exception>;
    /// See [`Env::existing_atom_latin1`].
    fn existing_atom_latin1(&mut self, bytes: &[u8]) -> Option<Atom>;
    /// See [`Env::canonical_local_pid`].
    fn canonical_local_pid(&mut self, pid: &Pid) -> Option<Pid>;
    /// See [`Env::is_process_alive`].
    fn is_process_alive(&mut self, pid: &Pid) -> bool;
    /// See [`Env::register`].
    ///
    /// # Errors
    ///
    /// Returns [`RegisterError::ReservedName`] for the `undefined` sentinel
    /// atom; [`RegisterError::AtomLimit`] when interning `name` exhausts the
    /// atom table; [`RegisterError::NotAlive`] when `pid` is not a live
    /// local process; [`RegisterError::NameTaken`] when `name` is already
    /// registered to another process; and
    /// [`RegisterError::AlreadyRegistered`] when `pid` already holds a
    /// different registered name.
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

    /// See [`Env::native_types`].
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn native_types(&mut self) -> Vec<String>;
    /// See [`Env::request_native_spawn`].
    ///
    /// # Errors
    ///
    /// Returns the exact [`NativeSpawnError`] reported before the
    /// cancellation-owning spawn future can be issued.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn request_native_spawn(
        &mut self,
        ty: &str,
        init_args: OffHeapTerm,
        name: Option<Atom>,
    ) -> Result<NativeSpawnFuture, NativeSpawnError>;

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

impl<Proc: BifProcess, S: Pole> NifExternalTermDecoder for Env<'_, '_, Proc, S> {
    #[inline]
    fn decode_nif_external_term(&mut self, data: &[u8], safe: bool) -> Option<(Term, usize)> {
        Env::decode_nif_external_term(self, data, safe)
    }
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
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn set_exception(&mut self, exc: Exception) {
        Env::set_exception(self, exc);
    }
    #[inline]
    fn should_yield(&self) -> bool {
        Env::should_yield(self)
    }
    #[inline]
    fn make_ref(&mut self) -> Ref {
        Env::make_ref(self)
    }
    #[inline]
    fn make_magic_ref(&mut self) -> Ref {
        Env::make_magic_ref(self)
    }
    #[inline]
    fn local_pid_domain(&mut self) -> LocalPidDomain {
        Env::local_pid_domain(self)
    }
    #[inline]
    fn group_leader(&mut self) -> Pid {
        Env::group_leader(self)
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
    fn nif_send(&mut self, target: &Pid, msg: Term) -> bool {
        Env::nif_send(self, target, msg)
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
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn application_env(
        &mut self,
        app: &'static str,
        key: &'static str,
    ) -> Result<Option<Term>, AppEnvLookupError> {
        Env::application_env(self, app, key)
    }
    #[inline]
    fn intern_atom(&mut self, name: &str) -> Result<Term, Exception> {
        Env::intern_atom(self, name)
    }
    #[inline]
    fn intern_atom_latin1(&mut self, bytes: &[u8]) -> Result<Atom, Exception> {
        Env::intern_atom_latin1(self, bytes)
    }
    #[inline]
    fn existing_atom_latin1(&mut self, bytes: &[u8]) -> Option<Atom> {
        Env::existing_atom_latin1(self, bytes)
    }
    #[inline]
    fn canonical_local_pid(&mut self, pid: &Pid) -> Option<Pid> {
        Env::canonical_local_pid(self, pid)
    }
    #[inline]
    fn is_process_alive(&mut self, pid: &Pid) -> bool {
        Env::is_process_alive(self, pid)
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
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[inline]
    fn native_types(&mut self) -> Vec<String> {
        Env::native_types(self)
    }
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[inline]
    fn request_native_spawn(
        &mut self,
        ty: &str,
        init_args: OffHeapTerm,
        name: Option<Atom>,
    ) -> Result<NativeSpawnFuture, NativeSpawnError> {
        Env::request_native_spawn(self, ty, init_args, name)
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
/// different signatures) but folded into the same `ProcessBifTable` index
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
    /// Executable reduction-cost model charged to the calling process.
    pub cost_model: dreamvm_error::BifCostModel,
    /// Cold authoring metadata for cost audit and calibration tooling.
    pub cost_metadata: dreamvm_error::BifCostMetadata,
    /// The body, via the shim `#[bif]` generates.
    pub func: EnvBifFn,
    /// `module_path!()` at the submission site, naming both sides of a
    /// duplicate-MFA collision.
    pub origin: &'static str,
    /// Cargo package that emitted this registration.
    pub native_impl: &'static str,
}

inventory::collect!(EnvBifRegistration);
