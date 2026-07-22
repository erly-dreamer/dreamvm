//! `dreamvm-bif-traits` -- shared native-call traits below the interpreter.
//!
//! Decouples process-aware BIFs, environment shims, and higher-order callbacks
//! from any specific runtime crate. `dreamvm-interp::ProcessImpl<P>` implements
//! these hooks while lower-layer BIF crates remain independent of the
//! interpreter.
//!
//! Scope doc: `docs/crates/dreamvm-bif-traits.md`.

use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use dreamvm_error::{AppEnvLookupError, Exception};
use dreamvm_term::Term;
use erly_symbols::{Atom, NodeName, Pid, Ref};

mod env;
mod env_bif;
mod introspection;
mod kernel;
mod native_spawn;
pub mod pole;
/// Rustler scheduler-context compatibility plumbing.
///
/// This module exists only to implement `rustler::thread::is_scheduler_thread`
/// and is not a general scheduler-thread API. DREAM-native code should use its
/// explicit [`EnvOps`] or process context instead.
#[doc(hidden)]
pub mod scheduler_thread;
pub use env::{BifEnv, Env, Priority, RegisterError};
pub use env_bif::{EnvBifFn, EnvBifRegistration, EnvOps};
pub use introspection::{MemoryStats, ProcessSummary};
pub use kernel::{KernelMask, Sig};
pub use native_spawn::{NativeSpawnError, NativeSpawnReply, NativeSpawner};

/// Opaque identity shared by every process table in one VM for retained
/// Rustler `LocalPid` values.
///
/// Rustler's `LocalPid` is an ERTS-owned handle, so two otherwise-identical
/// local pid values from different in-process VMs cannot alias. DREAM carries
/// this lightweight allocation identity alongside retained local pids to
/// preserve that rule. Holding a clone retains no process table, registry, or
/// other VM state.
///
/// This is a Rustler compatibility seam, not DREAM's canonical pid API.
/// DREAM-native code should carry [`Pid`] values and use [`EnvOps::send`] or a
/// native process handle, rather than construct or compare this token.
#[doc(hidden)]
#[derive(Clone)]
pub struct LocalPidDomain(Arc<()>);

impl LocalPidDomain {
    /// Create the Rustler-local-pid identity for one independently constructed
    /// VM.
    ///
    /// Compatibility-only constructor. DREAM-native code should carry
    /// canonical [`Pid`] values rather than mint this token.
    #[doc(hidden)]
    pub fn new() -> Self {
        Self(Arc::new(()))
    }

    /// Whether two retained Rustler local-pid capabilities belong to the same
    /// VM.
    ///
    /// Compatibility-only query. DREAM-native process routing validates
    /// canonical [`Pid`] values through its owning runtime.
    #[doc(hidden)]
    pub fn same_vm(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    fn identity(&self) -> usize {
        Arc::as_ptr(&self.0) as usize
    }
}

impl PartialEq for LocalPidDomain {
    fn eq(&self, other: &Self) -> bool {
        self.same_vm(other)
    }
}

impl Eq for LocalPidDomain {}

impl PartialOrd for LocalPidDomain {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for LocalPidDomain {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.identity().cmp(&other.identity())
    }
}

impl Hash for LocalPidDomain {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.identity().hash(state);
    }
}

impl fmt::Debug for LocalPidDomain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LocalPidDomain(..)")
    }
}

/// A per-Scheduler view of the loaded-module export table queried by
/// `erlang:function_exported/3`. Implemented by `dreamvm_bif_erlang::
/// ExportRegistry`; threaded through `ProcessTable` as `Arc<dyn
/// ExportLookup>` so the BIF body (which only sees `&mut ProcessTable`
/// via the `wants_process = true` shim) can answer cross-module export
/// queries without consulting a process-wide static.
///
/// Lives in `dreamvm-bif-traits` (layer 5) so `dreamvm-process` (layer 6)
/// can hold the trait object without depending on `dreamvm-bif-erlang`
/// (same layer; same-layer dep would forbid).
pub trait ExportLookup: Send + Sync {
    /// Return `true` when `(module, function, arity)` is exported by some
    /// currently-loaded module on this Scheduler. The keys are `Atom` (already
    /// interned, pointer-hashed) so lookup neither allocates nor walks a
    /// `String` byte-by-byte.
    fn is_exported(&self, module: &Atom, function: &Atom, arity: u32) -> bool;

    /// Return whether the active code index contains an export entry for MFA.
    ///
    /// This is deliberately distinct from [`Self::is_exported`]. An ETF
    /// `EXPORT_EXT` may name an inactive error-handler stub created by a loaded
    /// module's import table or by an earlier trusted decode. Such an entry is
    /// accepted by safe external-term decoding without making
    /// `function_exported/3` true.
    fn is_etf_export_entry_active(&self, _module: &Atom, _function: &Atom, _arity: u32) -> bool {
        false
    }

    /// Add decoded external MFAs to the staging code index.
    ///
    /// Trusted external-term decoding creates error-handler stubs, but the
    /// active index must not observe them until a successful code-index commit.
    fn stage_etf_export_entries(&self, _entries: &[(Atom, Atom, u32)]) {}

    /// Commit the current staging export-entry table, also adding the supplied
    /// module imports/exports to the new active view.
    ///
    /// The table is monotonic: deletion and purge never remove these entries.
    /// Callers invoke this only at successful code-index flip seams.
    fn commit_etf_export_entries(&self, _entries: &[(Atom, Atom, u32)]) {}

    /// Register a newly-loaded module's exports so subsequent
    /// `function_exported?/3` calls in the SAME scheduler slot see them.
    ///
    /// The slot-end path (`Scheduler::register_module`) is the
    /// canonical registration site, but it runs AFTER the current slot
    /// completes. The in-slot autoload path (`splice_and_track_loaded`)
    /// also calls this so an Elixir caller chain that does
    /// `Code.ensure_loaded?(Mod)` immediately followed by
    /// `function_exported?(Mod, :fn, arity)` -- a single-slot pattern
    /// from `Phoenix.Endpoint.Supervisor.apply_or_ignore` -- sees the
    /// freshly-loaded module's exports before the slot ends. Without
    /// this hook, `function_exported?` returned `false` on the
    /// just-loaded module and the Phoenix socket child_spec was
    /// silently dropped from the supervision tree, leaving the WS
    /// channel-join with a nil socket-supervisor lookup.
    fn register_module_exports(&self, module: &Atom, exports: &[(Atom, u32)]);

    /// Register the COMPLETE function set (exported + local) of a loaded
    /// module so `trace_pattern/3` can enumerate it.
    ///
    /// `erlang:trace_pattern({M,'_','_'}, ...)` returns the count of functions
    /// the breakpoint matched. With `[local]` (or a `[call_count]` breakpoint)
    /// the match covers ALL functions in the module; the default `global`
    /// scope covers only the exported subset (which `register_module_exports`
    /// already tracks). The full set is needed for the local/`call_count`
    /// enumeration and for `{M,F,'_'}` arity-wildcard counts over locals.
    ///
    /// Default no-op so the empty / mock registries need not track it.
    fn register_module_functions(&self, _module: &Atom, _functions: &[(Atom, u32)]) {}

    /// Drop a module's exports (and full function set) when `code:delete/1`
    /// removes its current code generation, so `function_exported?/3` returns
    /// `false` for it -- matching OTP, which flips the answer on delete, before
    /// any purge.
    ///
    /// The mirror of [`register_module_exports`](Self::register_module_exports):
    /// called in-slot from the `code:delete` dispatch path
    /// (`desplice_and_track_deleted`) so a same-slot `function_exported?` query
    /// after the delete sees the removal before the slot ends, just as the
    /// register hook makes a freshly-loaded module's exports visible mid-slot.
    /// The slot-end path (`Scheduler::unregister_module`) is the canonical site.
    ///
    /// Default no-op so the empty / mock registries need not track it.
    fn unregister_module(&self, _module: &Atom) {}

    /// Count the functions a `trace_pattern` MFA-spec matches in `module`,
    /// the value `erlang:trace_pattern/3` returns.
    ///
    /// - `function = None` matches every function (`{M,'_','_'}`).
    /// - `function = Some(f), arity = None` matches every arity of `f`
    ///   (`{M,f,'_'}`).
    /// - `function = Some(f), arity = Some(a)` matches the single `{M,f,a}`
    ///   (0 or 1).
    /// - `include_locals = false` (the default `global` scope) counts only
    ///   exported functions; `true` (the `[local]` scope, also what
    ///   `[call_count]`/`[call_time]`/`[call_memory]` breakpoints use) counts
    ///   all functions.
    ///
    /// Returns `0` for a module that is not loaded, matching OTP.
    /// Default `0` so the empty / mock registries report no matches.
    fn count_matching_functions(
        &self,
        _module: &Atom,
        _function: Option<&Atom>,
        _arity: Option<u32>,
        _include_locals: bool,
    ) -> usize {
        0
    }
}

/// Narrow VM-owned decoder used only by Rustler's `Env::binary_to_term`
/// methods.
///
/// The implementation owns atom admission and active-code lookup. It exposes
/// neither a process identity nor the general C NIF environment surface, so
/// the same capability can be passed to a module-load callback without
/// fabricating a caller.
///
/// This is Rustler compatibility plumbing, not a preferred DREAM-native codec
/// API. Native BIFs should accept typed arguments through `dreamvm-nif`.
/// Runtime code that genuinely owns ETF bytes should use the option-aware
/// decoders in `dreamvm-etf`; BEAM code should call
/// `erlang:binary_to_term/1,2`.
#[doc(hidden)]
pub trait NifExternalTermDecoder {
    /// Decode one version-prefixed ETF term and report the exact input prefix
    /// consumed. `safe` selects Rustler/ERTS existing-atom and active-export
    /// checks; implementations return `None` for malformed or unsupported
    /// input.
    fn decode_nif_external_term(&mut self, data: &[u8], safe: bool) -> Option<(Term, usize)>;
}

/// Narrow VM-owned reference allocator used only by Rustler callback
/// environments.
///
/// Reference identity belongs to the VM, not to a calling process. Keeping
/// this capability separate from [`EnvOps`] lets a module-load callback mint a
/// term without fabricating process authority or gaining atom-table access.
///
/// This is Rustler compatibility plumbing, not a preferred DREAM-native API.
/// Native BIFs should mint references through [`EnvOps::make_ref`].
#[doc(hidden)]
pub trait NifReferenceMint {
    /// Mint one reference in the VM's canonical reference space.
    fn make_ref(&mut self) -> Ref;
}

/// Hooks process-aware and higher-order native code invokes on per-process
/// state.
pub trait BifProcess {
    /// The concrete per-call process context an implementor threads into
    /// `apply_fun`. The interpreter sets this to `ProcessBifCtx<'a>` (a
    /// layer-7 type carrying a borrowed lifetime); layer 5 names it only
    /// through this associated type, so it never has to spell the concrete
    /// type or erase it through a raw pointer.
    ///
    /// The lifetime parameter lets the context borrow from the calling
    /// scheduler slot. HO BIF crates forward `Option<&mut Self::Ctx<'_>>`
    /// down to `apply_fun` without naming or inspecting it.
    type Ctx<'a>;

    /// Record the exception raised by the BIF body. The dispatch
    /// loop checks `is_non_value(result)` after each BIF call and
    /// consumes this exception.
    fn set_exception(&mut self, exc: Exception);

    /// Decrement the reduction counter by a caller-supplied cost.
    fn charge_reductions(&mut self, cost: u32);

    /// Invoke a fun term with the given args, returning its result or
    /// the exception it raised.
    ///
    /// Lets higher-order BIFs (`lists:map/2`, `maps:fold/3`, ETS match-spec
    /// body funs) dispatch user-supplied fun values without depending on
    /// the interpreter crate (layer 6 -> layer 7 via this trait).
    ///
    /// `fun_term` must be a fun value -- a `Term` whose `Repr` is one of
    /// the fun-shaped variants (export-fun, lambda, etc.). Calling with a
    /// non-fun value raises `error:badarg` per BEAM `erlang:apply/2`
    /// semantics (OTP source: `erts/emulator/beam/bif.c` `apply_2`).
    ///
    /// `ctx` is the per-call process context threaded down from the calling
    /// HO BIF. When `Some`, the fun body executes via a recursive dispatch
    /// loop entry that carries the same `ProcessBifCtx` -- so funs called
    /// from inside `lists:foreach/2`, `ets:foldl/3`, etc., can reach
    /// `spawn/send/monitor/ets:*/lists:*/maps:*` and other process-aware
    /// BIFs. When `None`, the fun body runs without process-BIF access
    /// (matching the v0.4 pre-fix-pass behaviour); this path is reserved
    /// for unit tests and the rare HO BIF invoked outside a scheduler slot.
    fn apply_fun(
        &mut self,
        fun_term: &Term,
        args: &[Term],
        ctx: Option<&mut Self::Ctx<'_>>,
    ) -> Result<Term, Exception>;

    /// Return true when the last [`Self::apply_fun`] call used this context to
    /// request that the owning process stop at the callback site.
    ///
    /// The default is false for unit-test stubs and non-interpreter hosts.
    /// The interpreter uses this for `erlang:halt` invoked from native
    /// higher-order BIFs: the callback result is only an internal placeholder,
    /// so the native loop must stop before scrutinising it or invoking another
    /// callback.
    fn apply_fun_requested_halt(&self, _ctx: Option<&Self::Ctx<'_>>) -> bool {
        false
    }

    // -- NIF-1 privileged verbs -------------------------------------------
    //
    // The cross-process effects a native BIF reaches through [`Env`]. They are
    // trait methods (not [`Env`] methods) because at layer 5 `Self::Ctx<'_>` is
    // OPAQUE -- only the interpreter, which sets `Ctx = ProcessBifCtx`, can name
    // its `ProcessTable` and drive the verb. `Env` is a thin generic forwarder
    // over `(&mut Proc, &mut Proc::Ctx, caller_pid)`; each verb here takes the
    // `ctx` (the cross-process tier) and uses the implementor's own identity as
    // the caller. Every verb has a default so the ~10 non-interpreter
    // `BifProcess` stubs (test mocks, macro compile-pass fixtures) keep
    // compiling untouched; `ProcessImpl<P>` overrides them with the real
    // `ProcessTable` routing. All are dormant until NIF-2+ consumers arrive.

    /// The executing process's own pid. `Env::self_pid` reads the caller pid it
    /// was constructed with rather than this method; the default here fabricates
    /// nothing and is never reached through `Env`.
    ///
    /// Reserved for a future direct-on-trait call; the default panics because a
    /// stub has no identity to report.
    fn self_pid(&self) -> Pid {
        unimplemented!("BifProcess::self_pid has no identity on a stub process")
    }

    /// The executing process's group leader. A process without an explicitly
    /// assigned leader uses its own pid, matching `erlang:group_leader/0`.
    /// Stub processes inherit that fallback through [`Self::self_pid`].
    fn group_leader(&mut self, _ctx: &mut Self::Ctx<'_>) -> Pid {
        self.self_pid()
    }

    /// Whether the process has exhausted its reduction budget and should yield
    /// after this BIF. `ProcessImpl<P>` answers from its scheduling policy over
    /// the live `fcalls` counter; stubs never yield.
    fn should_yield(&self) -> bool {
        false
    }

    /// Mint a fresh reference in the current VM's reference space.
    ///
    /// The interpreter obtains the canonical VM node from the live process
    /// table and draws from the node-wide counter shared by every DREAM
    /// reference source. The default is deliberately not benign: a stub has no
    /// reference allocator and must not fabricate an identity.
    fn make_ref(&mut self, _ctx: &mut Self::Ctx<'_>) -> Ref {
        unimplemented!("BifProcess::make_ref has no VM reference allocator on a stub process")
    }

    /// Decode one external term through this VM's atom and active-code state.
    ///
    /// Stubs have no VM state and return `None`; the interpreter supplies the
    /// exact Rustler/ERTS NIF decoder for live normal calls.
    ///
    /// Rustler compatibility seam. DREAM-native BIFs should use typed
    /// `dreamvm-nif` arguments. Runtime code that owns ETF bytes should use the
    /// option-aware decoders in `dreamvm-etf`; BEAM code should use
    /// `erlang:binary_to_term/1,2`.
    #[doc(hidden)]
    fn decode_nif_external_term(
        &mut self,
        _ctx: &mut Self::Ctx<'_>,
        _data: &[u8],
        _safe: bool,
    ) -> Option<(Term, usize)> {
        None
    }

    /// Return the opaque identity of the VM that owns local pids in this call.
    ///
    /// A stub cannot fabricate this identity: retained `LocalPid` values use
    /// it to reject cross-VM encoding and delivery.
    ///
    /// Rustler compatibility seam. DREAM-native code should carry canonical
    /// [`Pid`] values and use [`EnvOps::send`] or a native process handle.
    #[doc(hidden)]
    fn local_pid_domain(&mut self, _ctx: &mut Self::Ctx<'_>) -> LocalPidDomain {
        unimplemented!("BifProcess::local_pid_domain has no VM identity on a stub process")
    }

    /// Rustler's normal-call `enif_send(env, pid, NULL, message)` operation.
    ///
    /// Unlike BEAM `!`, this accepts only a concrete local pid and reports
    /// whether delivery actually won the target-exit race. It also rejects an
    /// exiting caller and carries the `am_undefined` sequence token used by
    /// ERTS's null-message-environment branch. Default false for stubs.
    ///
    /// Rustler compatibility seam. DREAM-native BIFs should use [`Env::send`]
    /// for BEAM `!` semantics or an explicit native process handle for host
    /// messaging.
    #[doc(hidden)]
    fn nif_send(&mut self, _ctx: &mut Self::Ctx<'_>, _target: &Pid, _msg: Term) -> bool {
        false
    }

    /// BEAM `!`: deliver `msg` to `to`. A structurally invalid target is
    /// `error:badarg`; sending to a dead pid succeeds silently (BEAM has no
    /// liveness error on send). Default no-op-ok for stubs.
    fn send(&mut self, _ctx: &mut Self::Ctx<'_>, _to: &Term, _msg: Term) -> Result<(), Exception> {
        Ok(())
    }

    /// Link the executing process to `target` (bidirectional). Returns whether a
    /// link was established (`false` if the target is gone). Default `false`.
    fn link(&mut self, _ctx: &mut Self::Ctx<'_>, _target: &Pid) -> bool {
        false
    }

    /// Remove the link to `target`. Returns whether a link existed. Default
    /// `false`.
    fn unlink(&mut self, _ctx: &mut Self::Ctx<'_>, _target: &Pid) -> bool {
        false
    }

    /// Monitor `target`, minting a fresh monitor reference. Returns the minted
    /// `Ref` (`None` if the target cannot be monitored). The two-pid table cliff
    /// stays inside the implementor's `ProcessTable::monitor`; the verb never
    /// exposes a `&mut Process` handle. Default `None`.
    fn monitor(&mut self, _ctx: &mut Self::Ctx<'_>, _target: &Pid) -> Option<Ref> {
        None
    }

    /// Monitor a remote registered name `{Name, Node}` (BEAM `monitor(process,
    /// {Name, Node})` across nodes), minting and returning the correlation
    /// `Ref` (the substrate operation backing [`Env::monitor_name`]). Default:
    /// `error:badarg` (no scheduler context). `ProcessImpl<P>` mints the ref and
    /// routes to the shared `monitor/2` remote-arm setup, so the `{'DOWN', Ref,
    /// process, {Name, Node}, Reason}` folds into this process's mailbox on the
    /// remote target's exit exactly as a BEAM monitor's does. `target` is the
    /// `{Name, Node}` tuple; a non-tuple, or a `{Name, Node}` whose node is the
    /// local node, is `error:badarg` (use [`Self::monitor`] for a local pid).
    fn monitor_name(&mut self, _ctx: &mut Self::Ctx<'_>, _target: &Term) -> Result<Ref, Exception> {
        Err(Exception::badarg_no_interner())
    }

    /// Drop the monitor identified by `mref` on `target`. When `flush` is set,
    /// any already-queued `DOWN` for it is removed from the mailbox. Returns
    /// whether a live monitor was removed. Default `false`.
    fn demonitor(
        &mut self,
        _ctx: &mut Self::Ctx<'_>,
        _target: &Pid,
        _mref: &Ref,
        _flush: bool,
    ) -> bool {
        false
    }

    /// Send an exit signal to `target` with `reason` (BEAM `exit/2`). Default
    /// no-op.
    fn send_exit(&mut self, _ctx: &mut Self::Ctx<'_>, _target: &Pid, _reason: Term) {}

    /// Arm a one-shot timer owned by the executing process, firing `delay_ms`
    /// milliseconds from now and delivering `msg` to `dest` as an ORDINARY
    /// message. `dest` is a local pid or a locally registered name (an atom,
    /// resolved to a live process at FIRE time); a remote pid or any other term
    /// is `error:badarg`. When `wrapped` is `true` the delivered term is
    /// `{timeout, Ref, Msg}` (the `erlang:start_timer/3` shape); when `false` it
    /// is the bare `Msg` (`erlang:send_after/3`). The message is detached
    /// off-heap at arm so it outlives the caller's GC. Returns the freshly-
    /// minted timer `Ref`.
    ///
    /// The substrate op backing [`Env::start_timer`] / [`Env::send_after`]. A
    /// fired timer is an ordinary message -- there is no new delivery path. The
    /// default (`error:badarg`) covers stubs with no timer engine, symmetric
    /// with erly's `NodeSubstrate::start_timer` `Unsupported` default;
    /// `ProcessImpl<P>` overrides it with the real per-scheduler wheel.
    fn arm_timer(
        &mut self,
        _ctx: &mut Self::Ctx<'_>,
        _dest: &Term,
        _delay_ms: u64,
        _msg: Term,
        _wrapped: bool,
    ) -> Result<Ref, Exception> {
        Err(Exception::badarg_no_interner())
    }

    /// Cancel (`cancel = true`) or read (`cancel = false`) the timer
    /// `timer_ref` armed by [`Self::arm_timer`], returning the milliseconds
    /// remaining until it fires, or `None` if it already fired / was cancelled /
    /// is not a live timer of this scheduler. Reading is non-destructive;
    /// cancelling removes it.
    ///
    /// The substrate op backing [`Env::cancel_timer`] / [`Env::read_timer`].
    /// Synchronous and LOCAL to the arming scheduler -- the cross-scheduler async
    /// routing and the wire-round-trip ref normalization stay above this seam on
    /// the BIF path (`erlang:cancel_timer/2`). Default `None` (no timer engine).
    fn access_timer(
        &mut self,
        _ctx: &mut Self::Ctx<'_>,
        _timer_ref: &Ref,
        _cancel: bool,
    ) -> Option<u64> {
        None
    }

    /// Read the node-global `persistent_term` value under `key`, copied into
    /// the caller's arena, or `None` (the substrate op backing
    /// [`Env::persistent_term_get`]). Default `None` -- a stub / off-slot
    /// context has no `PersistentTermTable`; `ProcessImpl<P>` routes to the
    /// per-VM store on the `ProcessBifCtx`, matching the BIF read's copy-out
    /// cost shape.
    fn persistent_term_get(&mut self, _ctx: &mut Self::Ctx<'_>, _key: &Term) -> Option<Term> {
        None
    }

    /// Read one value from OTP's live application environment.
    ///
    /// The application controller stores these values in `ac_tab`. Implementors
    /// must read through on every call so a later `application:set_env/3,4` is
    /// immediately visible. The names are static because native accessors are
    /// declared at compile time; decoded input must not become atoms here.
    fn application_env(
        &mut self,
        _ctx: &mut Self::Ctx<'_>,
        _app: &'static str,
        _key: &'static str,
    ) -> Result<Option<Term>, AppEnvLookupError> {
        Ok(None)
    }

    /// Construct a dynamic atom term through the executing VM's atom policy.
    ///
    /// The default keeps lightweight test processes usable and enforces the
    /// canonical name limit. A real runtime overrides this method with its
    /// VM-owned atom table, including VM and process capacity checks.
    fn intern_atom(&mut self, _ctx: &mut Self::Ctx<'_>, name: &str) -> Result<Term, Exception> {
        name.parse::<Atom>()
            .map(Term::atom)
            .map_err(|_| Exception::system_limit_no_interner())
    }

    /// Intern a Latin-1 atom through the executing VM's atom policy.
    ///
    /// This is the byte-oriented counterpart to [`Self::intern_atom`]. A real
    /// runtime overrides it so the resulting identity is admitted by the
    /// VM-owned atom table. The fallback preserves Latin-1 decoding and the
    /// 255-codepoint atom-name limit for lightweight test processes.
    fn intern_atom_latin1(
        &mut self,
        _ctx: &mut Self::Ctx<'_>,
        bytes: &[u8],
    ) -> Result<Atom, Exception> {
        Atom::from_latin1(bytes).map_err(|_| Exception::system_limit_no_interner())
    }

    /// Look up a Latin-1 atom without inserting it.
    ///
    /// The default has no atom table and therefore reports no existing atom.
    fn existing_atom_latin1(&mut self, _ctx: &mut Self::Ctx<'_>, _bytes: &[u8]) -> Option<Atom> {
        None
    }

    /// Normalize `pid` when it belongs to this VM, or reject a remote pid.
    ///
    /// Local ownership is runtime state: a stub cannot infer it from the pid's
    /// shape and therefore rejects every value by default.
    fn canonical_local_pid(&mut self, _ctx: &mut Self::Ctx<'_>, _pid: &Pid) -> Option<Pid> {
        None
    }

    /// Whether `pid` is a live local process as observed by the caller.
    fn is_process_alive(&mut self, _ctx: &mut Self::Ctx<'_>, _pid: &Pid) -> bool {
        false
    }

    /// Register `name` for `pid` in the node-global name registry (the
    /// substrate op backing [`Env::register`]). Default `Ok(())` for stubs
    /// with no registry; `ProcessImpl<P>` routes to `ProcessTable`, enforcing
    /// the `undefined`-reserved / name-taken / already-named / not-alive guards
    /// OTP's `erts_register_name` applies.
    fn register_name(
        &mut self,
        _ctx: &mut Self::Ctx<'_>,
        _name: &Atom,
        _pid: &Pid,
    ) -> Result<(), crate::RegisterError> {
        Ok(())
    }

    /// Resolve `name` to its registered pid, or `None` (the substrate op
    /// backing [`Env::whereis`]). Default `None`; `ProcessImpl<P>` routes to
    /// `ProcessTable::whereis_name` (a port registration reports `None` -- the
    /// native registry surface addresses processes).
    fn whereis_name(&mut self, _ctx: &mut Self::Ctx<'_>, _name: &Atom) -> Option<Pid> {
        None
    }

    /// Remove `name` from the registry, returning whether it was present (the
    /// substrate op backing [`Env::unregister`]). Default `false`;
    /// `ProcessImpl<P>` routes to `ProcessTable::unregister_name`.
    fn unregister_name(&mut self, _ctx: &mut Self::Ctx<'_>, _name: &Atom) -> bool {
        false
    }

    /// Set the executing process's `trap_exit` flag, returning its previous
    /// value (the substrate op backing [`Env::set_trap_exit`]). Default
    /// `false`; `ProcessImpl<P>` routes to the process's flags via
    /// `SignalDispatch::process_flag_trap_exit`.
    fn set_trap_exit(&mut self, _ctx: &mut Self::Ctx<'_>, _on: bool) -> bool {
        false
    }

    /// Set the executing process's scheduler `priority`, returning its previous
    /// value (the substrate op backing [`Env::set_priority`]). Default
    /// `Normal`; `ProcessImpl<P>` routes to the process's flags via
    /// `SignalDispatch::process_flag_priority`.
    fn set_priority(
        &mut self,
        _ctx: &mut Self::Ctx<'_>,
        _priority: crate::Priority,
    ) -> crate::Priority {
        crate::Priority::Normal
    }

    /// Arm node-topology delivery for the executing process and return the
    /// current connected-node snapshot (the substrate op backing
    /// [`Env::monitor_nodes`], v0.8 C7). Default: empty (no scheduler context).
    /// `ProcessImpl<P>` records the `monitor_nodes` subscription (full-info
    /// form), sets the [`KernelMask::NODES`] bit, then snapshots the connected
    /// nodes -- subscribe-then-snapshot, so a node that comes up in the race
    /// appears in BOTH the snapshot and a delivered `nodeup` (a harmless
    /// duplicate) but never in NEITHER (no gap).
    fn monitor_nodes(&mut self, _ctx: &mut Self::Ctx<'_>) -> Vec<NodeName> {
        Vec::new()
    }

    /// Trap an OS signal for the executing process (the substrate op backing
    /// [`Env::trap_signal`], v0.8 C7). Default: no-op (no scheduler context).
    /// `ProcessImpl<P>` sets the [`KernelMask::SIGNALS`] bit and records the
    /// process as a subscriber of `sig`, requesting the scheduler arm the
    /// signal's watcher (the same `os:set_signal` producer). Delivered signals
    /// then arrive as `{notify, SigAtom}` -> `Delivery::Signal(sig)`.
    fn trap_signal(&mut self, _ctx: &mut Self::Ctx<'_>, _sig: crate::Sig) {}

    // --- typed introspection reads (E3, on-scheduler twin) ----------------
    //
    // Direct reads of the BEAM side from an on-scheduler `Env` -- no eval hop,
    // no round-trip (the executing process IS on the scheduler thread, so it
    // reads the authoritative `ProcessTable`). The off-VM twin of each rides the
    // ADR-0015 `SubstrateQuery` channel instead (a stated round-trip). Defaults
    // are empty (no scheduler context); `ProcessImpl<P>` reads `ProcessTable`.

    /// The node-global registered names (`erlang:registered/0`), backing
    /// [`Env::registered`]. Default empty; `ProcessImpl<P>` reads
    /// `ProcessTable::registered_atoms`.
    fn registered(&mut self, _ctx: &mut Self::Ctx<'_>) -> Vec<Atom> {
        Vec::new()
    }

    /// The installed native child-spawn seam, backing [`Env::native_spawner`].
    ///
    /// `None` when no native host was installed on this node -- which is the
    /// honest answer for a plain BEAM node, and the reason `dreamvm:spawn_native`
    /// raises `notsup` rather than hanging. `ProcessImpl<P>` reads the
    /// `Arc<dyn NativeSpawner>` the daemon installed on `ProcessTable`.
    fn native_spawner(
        &mut self,
        _ctx: &mut Self::Ctx<'_>,
    ) -> Option<std::sync::Arc<dyn crate::NativeSpawner>> {
        None
    }

    /// The currently connected nodes (`erlang:nodes/0`), backing [`Env::nodes`].
    /// Unlike [`Self::monitor_nodes`] this is a PURE read -- it arms no topology
    /// subscription. Default empty; `ProcessImpl<P>` snapshots the node pool.
    fn nodes(&mut self, _ctx: &mut Self::Ctx<'_>) -> Vec<NodeName> {
        Vec::new()
    }

    /// A typed `process_info`-shaped summary of `pid`, or `None` if it is not
    /// live, backing [`Env::process_summary`]. Default `None`; `ProcessImpl<P>`
    /// reads `ProcessTable::process_summary`.
    fn process_summary(
        &mut self,
        _ctx: &mut Self::Ctx<'_>,
        _pid: &Pid,
    ) -> Option<crate::ProcessSummary> {
        None
    }

    /// The node-wide process-tier memory aggregates (`erlang:memory()`-shaped),
    /// backing [`Env::memory`]. Default zeroed; `ProcessImpl<P>` reads
    /// `ProcessTable::memory_stats`.
    fn memory(&mut self, _ctx: &mut Self::Ctx<'_>) -> crate::MemoryStats {
        crate::MemoryStats {
            process_count: 0,
            total_heap_words: 0,
            total_message_queue_len: 0,
        }
    }

    // NOTE: `spawn` is intentionally NOT a verb here. Native-process spawn
    // semantics (MFA vs native closure, the run-queue-fairness question) are
    // owned by the NativeProcess process-tier chunk (substrate change #3 in
    // `docs/perf/experiments/nif-abi.md`), which has no NIF-1 consumer and no
    // settled shape. Adding a spawn verb now would be a costume; it lands with
    // its forcing consumer.

    /// Set up a closure for asynchronous trap+resume dispatch (#54 chunks 4-5).
    ///
    /// Called by higher-order BIF bodies that want to park the current process
    /// and resume after the closure returns (instead of running the closure
    /// synchronously via [`Self::apply_fun`]).
    ///
    /// When `Some(())` is returned, the implementation has:
    /// - Placed `args` in the process X-registers.
    /// - Placed the closure's captured environment in the X-registers following
    ///   the args (matching OTP's `call_fun` env layout).
    /// - Pushed an `APPLY_FUN_RETURN_SENTINEL` frame on the call stack.
    /// - Set `self.ip` to the closure's entry label offset.
    ///
    /// The BIF body then returns `NativeOutcome::ApplyFunCall { cont }` to the
    /// dispatcher; the dispatcher issues `InterpError::ApplyFunRequested`,
    /// and the scheduler parks the process with `pending_apply_fun = Some(cont)`.
    /// The closure runs through the normal preemptible dispatch loop on the
    /// next scheduler slot. On `APPLY_FUN_RETURN_SENTINEL` pop (clean return),
    /// the scheduler calls the HO BIF's resume hook with the closure result.
    ///
    /// Returns `Ok(None)` on stub implementations (unit test stubs) -- the
    /// BIF body falls back to the synchronous [`Self::apply_fun`] path.
    ///
    /// Returns `Err(Exception)` if the fun_term is invalid (badarity, badfun)
    /// or if the closure is an external-fun pointing to a native BIF that cannot
    /// be run asynchronously (the BIF body falls back to [`Self::apply_fun`]
    /// for that variant). Returning `Ok(None)` is always safe as a fallback.
    ///
    /// Only regular closures (fun_label != `u32::MAX`) are set up on the first
    /// call. External-fun references (fun M:F/A) whose target is a native BIF
    /// dispatch synchronously via the BIF table; external-fun references to
    /// user-module functions are deferred to a later chunk.
    fn setup_closure_entry(
        &mut self,
        _fun_term: &Term,
        _args: &[Term],
        _ctx: Option<&mut Self::Ctx<'_>>,
    ) -> Result<Option<()>, Exception> {
        // Default: not a real interpreter; fall back to apply_fun.
        Ok(None)
    }
}

/// Per-pool reduction-scaling knobs shared with `dreamvm-interp`.
pub trait SchedulingPolicy: Send + Sync + 'static {
    /// Cost multiplier numerator (pool-scaled per BIF cost).
    const COST_MULTIPLIER_NUMERATOR: u32;
    /// Cost multiplier denominator. Conventionally greater than zero; runtime
    /// scaling divides with `checked_div(..).unwrap_or(0)`, so a zero denominator
    /// yields cost 0 rather than panicking -- safe but meaningless.
    ///
    /// To express a "free BIF" pool (no reduction charges), set
    /// `COST_MULTIPLIER_NUMERATOR = 0` -- the saturating_mul produces zero
    /// regardless of the denominator, so no division is needed. The previous
    /// sentinel design (DENOMINATOR = 0 → checked_div → None → 0) worked but
    /// conflated "free pool" with the divide guard; NUMERATOR = 0 is the
    /// correct and unambiguous encoding.
    const COST_MULTIPLIER_DENOMINATOR: u32;
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------------
    // MockProcess: minimal BifProcess impl for trait-contract testing.
    //
    // Records the fun_term and args from the last apply_fun call so the
    // test can assert the method was reached with the correct values.
    // -----------------------------------------------------------------------

    struct MockProcess {
        apply_fun_called: bool,
        last_fun_term: Option<Term>,
        last_args: Vec<Term>,
        exception: Option<Exception>,
        application_env: Option<Term>,
    }

    impl MockProcess {
        fn new() -> Self {
            Self {
                apply_fun_called: false,
                last_fun_term: None,
                last_args: Vec::new(),
                exception: None,
                application_env: None,
            }
        }
    }

    impl BifProcess for MockProcess {
        type Ctx<'a> = ();

        fn set_exception(&mut self, exc: Exception) {
            self.exception = Some(exc);
        }

        fn charge_reductions(&mut self, _cost: u32) {}

        fn apply_fun(
            &mut self,
            fun_term: &Term,
            args: &[Term],
            _ctx: Option<&mut ()>,
        ) -> Result<Term, Exception> {
            self.apply_fun_called = true;
            self.last_fun_term = Some(fun_term.clone());
            self.last_args = args.to_vec();
            // Mock returns the first arg as the result, or Nil if empty.
            Ok(args.first().cloned().unwrap_or(Term::nil()))
        }

        fn application_env(
            &mut self,
            _ctx: &mut (),
            _app: &'static str,
            _key: &'static str,
        ) -> Result<Option<Term>, AppEnvLookupError> {
            Ok(self.application_env.clone())
        }
    }

    /// Trait-contract test: verify apply_fun is dispatched through the trait
    /// surface and the mock receives the exact fun_term and args passed in.
    ///
    /// Does not test the interpreter implementation; that lives in
    /// dreamvm-interp. This test confirms the trait surface is callable and
    /// the method receives the arguments intact.
    #[test]
    fn apply_fun_trait_surface_dispatches_to_impl() {
        let mut mock = MockProcess::new();
        let fun_term = Term::int(1);
        let arg = Term::int(2);
        let result = mock.apply_fun(&fun_term, std::slice::from_ref(&arg), None);
        assert!(
            mock.apply_fun_called,
            "apply_fun must be called through the BifProcess trait"
        );
        assert_eq!(
            mock.last_fun_term.as_ref(),
            Some(&fun_term),
            "fun_term must be passed through unchanged"
        );
        assert_eq!(
            mock.last_args,
            vec![arg.clone()],
            "args must be passed through unchanged"
        );
        assert_eq!(
            result.unwrap(),
            arg,
            "mock returns first arg; result must match"
        );
    }

    /// Omitting the internal marker must name the context DREAM actually
    /// constructs, not the reserved suspendable scaffold.
    #[test]
    fn env_defaults_to_the_bif_context() {
        let node = "nonode@nohost".parse::<Atom>().unwrap();
        let mut mock = MockProcess::new();
        let mut ctx = ();
        let env: Env<'_, '_, MockProcess> =
            Env::new_bif(&mut mock, &mut ctx, Pid::new(node, 0, 0, 0));
        let _bif_env: BifEnv<'_, '_, MockProcess> = env;
    }

    /// The `Env` timer verbs (A6) forward to the `BifProcess` substrate ops.
    /// Against a stub with no timer engine they hit the trait defaults: arming
    /// rejects with `badarg` (symmetric with erly's `NodeSubstrate::start_timer`
    /// `Unsupported`) and access reads nothing. This confirms the verb surface
    /// exists and routes through the trait; the real wheel wiring is tested in
    /// `dreamvm-process` (`arm_native_timer` / `access_native_timer`).
    #[test]
    fn env_timer_verbs_forward_to_the_bif_process_ops() {
        let node = "nonode@nohost".parse::<Atom>().unwrap();
        let mut mock = MockProcess::new();
        let mut ctx = ();
        let mut env = Env::new_bif(&mut mock, &mut ctx, Pid::new(node.clone(), 0, 0, 0));

        let dest = Term::int(0);
        assert!(
            env.start_timer(&dest, 100, Term::int(1)).is_err(),
            "the stub default rejects arming (no timer engine)"
        );
        assert!(
            env.send_after(&dest, 100, Term::int(1)).is_err(),
            "send_after routes through the same defaulted arm op"
        );

        let r = Ref::new(node, 0, &[1]).unwrap();
        assert_eq!(
            env.cancel_timer(&r),
            None,
            "the stub default cancels nothing"
        );
        assert_eq!(env.read_timer(&r), None, "the stub default reads nothing");
    }

    /// The C6 coverage-wrap verbs (persistent_term read, name registry, runtime
    /// process flags) forward from `Env` to the `BifProcess` substrate ops.
    /// Against a stub with no store / registry / process state they hit the
    /// trait defaults; this confirms the verb surface exists and routes through
    /// the trait. The real machinery routing is exercised in `dreamvm-interp`
    /// against a live `ProcessTable` (and by the existing `persistent_term:*` /
    /// `register/2` / `process_flag/2` BIF suites).
    #[test]
    fn env_coverage_wrap_verbs_forward_to_the_bif_process_ops() {
        let node = "nonode@nohost".parse::<Atom>().unwrap();
        let mut mock = MockProcess::new();
        let mut ctx = ();
        let mut env = Env::new_bif(&mut mock, &mut ctx, Pid::new(node.clone(), 0, 0, 0));

        // persistent_term read: the stub has no table -> None.
        assert_eq!(
            env.persistent_term_get(&Term::atom(Atom::from_utf8(b"missing").unwrap())),
            None,
            "the stub default reads no persistent_term"
        );

        // Name registry: register defaults Ok, whereis None, unregister false.
        let name = Atom::from_utf8(b"my_server").unwrap();
        let pid = Pid::new(node.clone(), 7, 0, 0);
        assert_eq!(
            env.register(&name, &pid),
            Ok(()),
            "the stub default accepts registration"
        );
        assert_eq!(
            env.whereis(&name),
            None,
            "the stub default resolves nothing"
        );
        assert!(
            !env.unregister(&name),
            "the stub default removes nothing (reports false)"
        );

        // Process flags: both return the stub's prior default.
        assert!(
            !env.set_trap_exit(true),
            "the stub default reports prior trap_exit = false"
        );
        assert_eq!(
            env.set_priority(Priority::High),
            Priority::Normal,
            "the stub default reports prior priority = normal"
        );
    }

    #[test]
    fn env_ops_reads_application_environment_through_the_call_context() {
        let node = "nonode@nohost".parse::<Atom>().unwrap();
        let mut mock = MockProcess::new();
        mock.application_env = Some(Term::int(12));
        let mut ctx = ();
        let mut env = Env::new_bif(&mut mock, &mut ctx, Pid::new(node, 0, 0, 0));
        let ops: &mut dyn EnvOps = &mut env;

        assert!(matches!(
            ops.application_env("sample_app", "pool_size"),
            Ok(Some(value)) if value == Term::int(12)
        ));
    }
}
