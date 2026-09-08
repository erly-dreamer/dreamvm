//! Code-loading and module-introspection BIF handlers.
//!
//! Covers the `erlang:*` BIFs that interact with the code server and module
//! metadata: `module_loaded`, `check_process_code`, `get_module_info`,
//! `finish_loading`, `finish_after_on_load`, `load_nif`, and `check_old_code`.
//!
//! `module_info_answer` lives in `dispatch::runtime_module_info`.

use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_error::Exception;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Ref;
use dreamvm_term::{Pid, ReprView, Term};

use crate::{ModuleActivationRetryOperation, ProcessBifCtx, RuntimeBifResult};

#[cfg(not(feature = "term-heap-kernel-migration"))]
use super::runtime_module_info::module_info_answer;

/// The real `load_nif/2` caller projected to Rustler's narrow load-callback
/// process capability.
///
/// OTP initializes the load callback's `ErlNifEnv` with the calling `Process`
/// through `erts_pre_nif`. DREAM keeps the equivalent authority call-bounded:
/// this adapter owns no registry and exposes neither `ProcessBifCtx` nor the
/// general `EnvOps` surface.
#[cfg(not(feature = "term-heap-kernel-migration"))]
struct RuntimeNifLoadProcess<'env, 'ctx> {
    caller: Pid,
    ctx: &'env mut ProcessBifCtx<'ctx>,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl dreamvm_bif_traits::NifReferenceMint for RuntimeNifLoadProcess<'_, '_> {
    fn make_ref(&mut self) -> Ref {
        self.ctx.services.mint_ref()
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl dreamvm_bif_traits::NifExternalTermDecoder for RuntimeNifLoadProcess<'_, '_> {
    fn decode_nif_external_term(&mut self, data: &[u8], safe: bool) -> Option<(Term, usize)> {
        dreamvm_bif_traits::NifExternalTermDecoder::decode_nif_external_term(self.ctx, data, safe)
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl dreamvm_bif_traits::NifLoadProcessEnv for RuntimeNifLoadProcess<'_, '_> {
    fn self_pid(&self) -> Pid {
        self.caller.clone()
    }

    fn local_pid_domain(&mut self) -> dreamvm_bif_traits::LocalPidDomain {
        self.ctx.services.local_pid_domain()
    }

    fn intern_atom(&mut self, name: &str) -> Result<Term, Exception> {
        self.ctx
            .atom_table
            .intern(name)
            .map(Term::atom_indexed)
            .map_err(|_| Exception::system_limit_no_interner())
    }

    fn intern_atom_latin1(&mut self, bytes: &[u8]) -> Result<erly_symbols::Atom, Exception> {
        self.ctx
            .atom_table
            .intern_latin1(bytes)
            .map(|atom| atom.atom().clone())
            .map_err(|_| Exception::system_limit_no_interner())
    }

    fn existing_atom_latin1(&mut self, bytes: &[u8]) -> Option<erly_symbols::Atom> {
        self.ctx
            .atom_table
            .existing_latin1(bytes)
            .map(|atom| atom.atom().clone())
    }

    fn canonical_local_pid(&mut self, pid: &Pid) -> Option<Pid> {
        self.ctx.services.canonical_local_pid(pid)
    }

    fn is_process_alive(&mut self, pid: &Pid) -> bool {
        self.ctx.resident_ops.is_alive_observed(pid)
    }

    fn whereis(&mut self, name: &erly_symbols::Atom) -> Option<Pid> {
        let name = self.ctx.atom_table.existing(name.as_str())?;
        registered_nif_load_pid(&self.ctx.services, &name)
    }

    fn nif_send(&mut self, target: &Pid, msg: Term) -> bool {
        if target
            .local_parts(self.ctx.services.identity_domain())
            .is_none()
        {
            return false;
        }
        dreamvm_bif_erlang::trace::execute_nif_send(
            &mut self.ctx.resident_ops,
            &self.caller,
            target,
            msg,
        )
    }
}

/// Resolve one registered process for a Rustler initialization environment.
///
/// The name registry is shared by every scheduler in the VM and stores an
/// already-validated, provenance-bearing pid. Requiring that pid to be
/// resident in the *calling scheduler's* table would make `whereis_pid`
/// spuriously fail whenever the registered process is homed on a sibling.
fn registered_nif_load_pid(
    services: &dreamvm_process::ProcessServices,
    name: &dreamvm_term::AtomIndex,
) -> Option<Pid> {
    match services.whereis_name(name) {
        Some(dreamvm_process::RegName::Pid(pid)) => services.canonical_local_pid(&pid),
        Some(dreamvm_process::RegName::Port(_)) | None => None,
    }
}

/// Caller state needed by code-loading BIFs.
///
/// Keep the exact process and code-generation identity together with the
/// optional load-callback budget. These values describe one direct call and
/// must not be reconstructed from ambient VM state.
pub(crate) struct CodeLoadingCaller<'a> {
    pub(crate) pid: &'a Pid,
    pub(crate) direct_module: Option<&'a ActivatedExecutionModule>,
    pub(crate) timeslice: Option<&'a mut dyn dreamvm_resources::NativeLoadTimeslice>,
}

/// Dispatch the code-loading and module-introspection arms of `erlang:*`.
///
/// Handles: `check_process_code`, `module_loaded`, `get_module_info`,
/// `finish_loading`, `finish_after_on_load`, `load_nif`, `check_old_code`.
///
/// Returns `Some(result)` when the call is handled, `None` to fall through
/// to the next dispatcher (statistics, system_info, or bif_table).
pub(crate) fn dispatch_code_loading_bif(
    func_name: &str,
    arity: u32,
    args: &[Term],
    ctx: &mut ProcessBifCtx<'_>,
    _bif_resolver: &impl dreamvm_ir::BifResolver,
    caller: CodeLoadingCaller<'_>,
) -> Option<RuntimeBifResult> {
    let mut activation_retry = None;
    let mut module_load = None;
    let result = dispatch_code_loading_bif_complete(
        func_name,
        arity,
        args,
        ctx,
        caller,
        &mut activation_retry,
        &mut module_load,
    );
    match activation_retry {
        Some((retry, module)) => Some(RuntimeBifResult::ActivationReserved {
            retry,
            operation: ModuleActivationRetryOperation::LoadNif,
            module,
        }),
        None => match module_load {
            Some(module) => Some(RuntimeBifResult::ModuleNotLoaded { module }),
            None => result.map(RuntimeBifResult::complete),
        },
    }
}

fn dispatch_code_loading_bif_complete(
    func_name: &str,
    arity: u32,
    args: &[Term],
    ctx: &mut ProcessBifCtx<'_>,
    caller: CodeLoadingCaller<'_>,
    activation_retry: &mut Option<(
        dreamvm_code_server::ModuleActivationRetry,
        erly_symbols::Atom,
    )>,
    module_load: &mut Option<dreamvm_term::AtomIndex>,
) -> Option<Result<Term, Exception>> {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let mut caller = caller;
    let atom = |s: &str| Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("atom"));

    match (func_name, arity) {
        // erlang:check_process_code/{2,3} is NOT handled here. It is intercepted
        // BEFORE this dispatcher by `try_intercept_check_process_code`,
        // which runs the real per-process live old-frame scan
        // (`scan_process_code`) -- self served in-hand, a non-self
        // live local pid trapped until it self-reports. The old arm here
        // returned `false` unconditionally before old-code tracking existed;
        // with the two-version model in place that would be a silent
        // BEAM-compat divergence.

        // erlang:module_loaded(Module) -> boolean()
        //
        // OTP: `lib/kernel/src/code.erl::module_loaded/1` -> `erlang:module_loaded/1`
        // -> `erts_module_loaded/2` (C: erts/emulator/beam/erl_bif_info.c). True
        // when the module has a *current* generation in the code index; false
        // otherwise. The init primLoad loop reads this after every batch to
        // decide whether to skip already-loaded modules.
        //
        // DREAM mirrors via `CodeServer::is_loaded(atom)` -- the same registry
        // the auto-load hook uses, so a module reachable via auto-load is
        // visible here too. Without an OTP-style "what's been preloaded vs.
        // freshly loaded" distinction, we collapse both to `true`.
        ("module_loaded", 1) => {
            // A module is "loaded" iff it is callable. DREAM's authoritative
            // callable-set is the interpreter's `module_table` (the flat
            // dispatch view), which is a strict superset of the code-server
            // registry's current generation: a module registered directly
            // (e.g. preloaded `erlang.beam`) lands only in `module_table`,
            // while a module reached via the auto-load hook lands in both.
            // Check `module_table` if present, else fall back to the code
            // server.
            let m_atom = match args[0].view() {
                ReprView::Atom(a) => a.atom().clone(),
                _ => return Some(Err(Exception::badarg_no_interner())),
            };
            let in_module_table = ctx.module_table.as_ref().is_some_and(|mt| {
                ctx.atom_table
                    .intern(m_atom.as_str())
                    .is_ok_and(|idx| mt.contains_key(&idx))
            });
            let in_code_server = ctx
                .code_server
                .as_deref()
                .map(|mu| mu.lock().unwrap())
                .as_deref()
                .is_some_and(|server| server.is_loaded(&m_atom));
            Some(Ok(if in_module_table || in_code_server {
                atom("true")
            } else {
                atom("false")
            }))
        }

        // erlang:loaded() -> [module()]
        //
        // The list of every currently-loaded module. OTP:
        // `erts/emulator/beam/beam_bif_load.c::erts_bif_loaded` walks the code
        // index and returns one atom per module with a current generation.
        // `code:all_loaded/0` is the kernel-side `[{Module, Loaded}]` wrapper;
        // `erlang:loaded/0` is the bare atom list.
        //
        // Consumers: `IEx.Autocomplete.match_modules/2` calls `:erlang.loaded()`
        // to enumerate Erlang modules for TAB completion. Without it the BIF
        // raised `nif_error(undefined)`, crashing the iex group's expand_fun.
        //
        // DREAM mirrors `module_loaded/1`'s union: the dispatch `module_table`
        // (the callable set, a strict superset of the code-server registry --
        // it carries preloaded modules that never reach the code server) plus
        // the code server's current generation (modules reachable via the
        // auto-load hook). Ordering is unspecified in OTP (code-index hash
        // order); we de-duplicate and emit a stable list.
        ("loaded", 0) => {
            use std::collections::BTreeSet;
            // Atom equality is content-based across the indexed dispatch table
            // and code-server registry, so the union can retain the existing
            // cheap Arc-backed identities directly.
            let mut names: BTreeSet<erly_symbols::Atom> = BTreeSet::new();
            // Preloaded modules are dispatched natively via the BIF surface and
            // never land in `module_table` / the code server, yet OTP reports
            // them in `erlang:loaded/0`. Mirror `erlang:pre_loaded/0`.
            for pre in ["erl_prim_loader", "init", "erts_internal", "erlang"] {
                names.insert(erly_symbols::Atom::known(pre));
            }
            if let Some(mt) = ctx.module_table.as_ref() {
                for key in mt.keys() {
                    names.insert(key.atom().clone());
                }
            }
            if let Some(server) = ctx.code_server.as_deref().map(|mu| mu.lock().unwrap()) {
                for (name, _) in server.iter() {
                    if server.current_module(name).is_some() {
                        names.insert(name.clone());
                    }
                }
            }
            let mut acc = Term::nil();
            // BTreeSet iterates ascending; reverse-cons yields ascending order.
            for name in names.into_iter().rev() {
                acc = Term::cons(Term::atom(name), acc);
            }
            Some(Ok(acc))
        }

        // erlang:get_module_info(Module) -> [Info]
        // erlang:get_module_info(Module, Key) -> Value
        //
        // OTP: `erts/emulator/beam/erl_module.c::get_module_info_2` (and /1
        // via beam_bif_load). The auto-generated `Mod:module_info/{0,1}`
        // bodies that the compiler bakes into every BEAM module call
        // `erlang:get_module_info(?MODULE, Key)`; the BIF reads the
        // module's static metadata from the code-index entry.
        //
        // DREAM at v0.5 carries less metadata in `DreamModule` than C
        // BEAM keeps in its module entry -- no attributes, no compile
        // info, no md5 yet -- so we answer with what we have (module +
        // exports from the loaded `DreamModule`) and return placeholders
        // for the rest (`md5` -> 16 zero bytes; `attributes` / `compile`
        // / `nifs` -> empty list; `native` -> `false`). Plumbing the
        // attributes through the loader is a follow-up iter that lands
        // when a real boot consumer reads them (e.g. behaviour
        // resolution); the placeholder shape is enough to unblock
        // `beam_lib:module_info/1`, which calls in here during the
        // kernel boot's code_server start sequence.
        //
        // Unknown Key in /2 raises `badarg` (BEAM-compat). Unloaded
        // module in /1 or /2 raises `badarg` (same).
        ("get_module_info", 1) | ("get_module_info", 2) => {
            let m_atom = match args[0].view() {
                ReprView::Atom(a) => a.atom().clone(),
                _ => return Some(Err(Exception::badarg_no_interner())),
            };
            // An ERTS preloaded module (`erlang`, `init`, `prim_file`, ...) is
            // loaded in OTP from a STRIPPED image baked into the emulator at
            // build time: `get_module_info(Mod, attributes)` and
            // `(Mod, compile)` are `[]`, but `exports` / `module` are real
            // (verified OTP 29.0.5). DREAM either dispatches these natively with
            // no `DreamModule` at all (`erlang`) or has a real `DreamModule` in
            // the dispatch table (`init`, loaded from disk during boot) whose
            // on-disk `.beam` still carries the attribute / compile chunks.
            // Either way OTP's contract is the stripped shape, so handle the
            // preloaded case uniformly: resolve an activated module from the
            // dispatch table or current generation and blank attributes plus
            // compile before answering. A missing owner returns to the
            // scheduler autoload lane.
            //
            // This is also why the gap matters: a consumer that branches on
            // `module_loaded/1` (now `true` for preloaded modules, matching OTP)
            // and then calls `get_module_info` must not get `badarg`. `xref`
            // with `{builtins, true}` does exactly this -- `xref:get_module_attrs`
            // reads the `ignore_xref` attribute of `erlang` -- and a `badarg`
            // crashes the xref gen_server mid-query.
            let is_preloaded = ctx
                .code_server
                .as_deref()
                .map(|mu| mu.lock().unwrap())
                .as_deref()
                .is_some_and(|cs| cs.is_preloaded(&m_atom));

            // Resolve an activated execution owner: dispatch table first, then
            // the code-server current generation. A native preloaded module
            // without either owner must enter the scheduler autoload lane; a
            // transient raw DreamModule cannot satisfy execution ownership.
            let module_arc = ctx
                .module_table
                .as_ref()
                .and_then(|mt| {
                    ctx.atom_table
                        .intern(m_atom.as_str())
                        .ok()
                        .and_then(|idx| mt.get(&idx).cloned())
                })
                .or_else(|| {
                    ctx.code_server
                        .as_deref()
                        .map(|mu| mu.lock().unwrap())
                        .as_deref()
                        .and_then(|cs| cs.acquire_current_for_dispatch(&m_atom))
                });

            if let Some(module_arc) = module_arc {
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                return Some(module_info_answer(
                    &m_atom,
                    module_arc.as_ref(),
                    is_preloaded,
                    arity,
                    args.get(1),
                ));
                #[cfg(feature = "term-heap-kernel-migration")]
                {
                    let _ = module_arc;
                    unreachable!(
                        "selected module-info dispatch is intercepted before the Term-only adapter"
                    );
                }
            }

            if is_preloaded && let Ok(module) = ctx.atom_table.intern(m_atom.as_str()) {
                *module_load = Some(module);
            }

            Some(Err(Exception::badarg_no_interner()))
        }

        // Raw finish_loading and successful finish_after_on_load are trapped
        // through the scheduler-owned CodeService by the CallExt/apply funnel.
        // This Term-only dispatcher handles invalid finish_loading arguments
        // and the synchronous failed-on-load arm without recreating either
        // publication authority.
        ("finish_loading", 1) => Some(Err(Exception::badarg_no_interner())),

        ("finish_after_on_load", 2) => {
            let mod_atom = match args[0].view() {
                ReprView::Atom(a) => a.atom().clone(),
                _ => return Some(Err(Exception::badarg_no_interner())),
            };
            let keep = match args[1].view() {
                ReprView::Atom(a) if a.atom().as_str() == "true" => true,
                ReprView::Atom(a) if a.atom().as_str() == "false" => false,
                _ => return Some(Err(Exception::badarg_no_interner())),
            };
            if keep {
                return Some(Err(Exception::badarg_no_interner()));
            }
            let marked = ctx.code_server.as_deref().is_some_and(|server| {
                server
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .mark_pending_on_load_failed(&mod_atom)
                    .is_ok()
            });
            Some(if marked {
                Ok(atom("true"))
            } else {
                Err(Exception::badarg_no_interner())
            })
        }

        // erlang:load_nif/2 -- (Path :: string(), LoadInfo :: term())
        //
        // OTP: `erts/emulator/beam/erl_nif.c::load_nif_2` loads a shared
        // object named `Path ++ ".so"` (on Unix) or `Path ++ ".dll"` (on
        // Windows) and invokes the NIF's `nif_init` entry point. Used by
        // any OTP module that implements its bodies as C NIFs; the canonical
        // call site is a generated `load()` function like the one in
        // `prim_tty.erl`:
        //
        //   load() ->
        //       case erlang:load_nif(atom_to_list(?MODULE), #{}) of
        //           ok -> ok;
        //           {error,{reload,_}} -> ok
        //       end.
        //
        // DREAM has no C NIF loader. A missing library still preserves OTP's
        // `{error, {load_failed, String}}` result family; linked native
        // registrations below supply the source-compatible callback path.
        //
        // Special case for `prim_tty`: its `load/0` only matches `ok` and
        // `{error, {reload, _}}`. Returning `{error, {load, not_supported}}`
        // therefore raises a `case_clause` deep inside `user_drv:init/1`,
        // which aborts the interactive-shell boot before `user_drv` can fall
        // through to OTP's dumb-terminal path. Since DREAM ships native
        // `prim_tty:*` BIFs (`crates/dreamvm-bif-erlang/src/prim_tty.rs`)
        // rather than loading `prim_tty_nif.so`, the *semantic* outcome of
        // `prim_tty:load/0` is "already loaded": exactly the shape
        // `{error, {reload, _}}` is reserved for. Returning that lets
        // `prim_tty:load/0` collapse to `ok` and the shell boot continues.
        //
        // Detection: the first arg is the NIF library path as a charlist; for
        // `prim_tty` it is the literal `"prim_tty"` (per its `load/0` body
        // calling `erlang:load_nif(atom_to_list(?MODULE), #{})`).
        //
        // OTP source: `erts/emulator/beam/erl_nif.c` `load_nif_2`;
        // `lib/kernel/src/prim_tty.erl` `load/0`.
        ("load_nif", 2) => {
            // OTP implements the direct form as an instruction so the caller's
            // exact code generation is available. The ordinary BIF stub exists
            // only to reject `apply(erlang, load_nif, ...)`.
            let Some(direct_module) = caller.direct_module else {
                return Some(Ok(load_nif_error(
                    "bad_lib",
                    "load_nif/2 must be explicitly called from the NIF module. It cannot be called through apply/3.",
                )));
            };
            let path = match charlist_to_string(&args[0]) {
                Some(path) => path,
                None => return Some(Err(Exception::badarg_no_interner())),
            };
            // The load response is REGISTRY DATA: the Tier-0 NIF-package
            // interception registry (`dreamvm_code_server::nif_interception`,
            // v0.8 E2). A `.so` basename DREAM ships native kernels for is faked
            // -- `ok` ("already loaded") or the module's own `{error, {reload,
            // Module}}` clause -- so the wrapper module's `-on_load` commits with
            // DREAM's kernels live at MFA dispatch instead of rolling the module
            // back. An un-intercepted basename gets OTP's missing-library
            // `{error, {load_failed, String}}` family. The registry
            // holds the per-package rationale (crypto's ssh-kex rollback, the
            // password libs' raising `-on_load`, zstd's bang-match, prim_tty's
            // reload arm) and the `verified_against` provenance.
            use dreamvm_code_server::ModuleNifLoadResult;
            use dreamvm_code_server::nif_interception;
            let response = if let Some(entry) = nif_interception::by_basename(nif_basename(&path)) {
                match entry.fake_load {
                    nif_interception::FakeLoad::AlreadyLoaded => atom("ok"),
                    nif_interception::FakeLoad::Reload => {
                        // {error, {reload, Module}}
                        let inner = Term::tuple(vec![atom("reload"), atom(entry.modules[0])]);
                        Term::tuple(vec![atom("error"), inner])
                    }
                }
            } else {
                // MODULE-KEYED fallback (the `rustler` drop-in shim). Static
                // inventory declares the linked implementation; the per-VM
                // code server owns whether this exact pending/current/old
                // generation loaded it.
                let lifecycle = match ctx.code_server.as_deref() {
                    Some(server) => server.lock().unwrap().begin_module_nif_load(direct_module),
                    None => {
                        if nif_interception::module_interception(
                            direct_module.module().module_name().as_str(),
                        )
                        .is_some()
                        {
                            ModuleNifLoadResult::UnknownGeneration
                        } else {
                            ModuleNifLoadResult::NotIntercepted
                        }
                    }
                };
                match lifecycle {
                    ModuleNifLoadResult::ActivationReserved(retry) => {
                        *activation_retry =
                            Some((retry, direct_module.module().module_name().clone()));
                        return Some(Ok(atom("ok")));
                    }
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    ModuleNifLoadResult::Started(attempt) => {
                        let mut transaction = dreamvm_resources::NativeResourceTransaction::new(
                            attempt.module(),
                            attempt.native_impl(),
                        );
                        let resource_domain = ctx
                            .code_server
                            .as_ref()
                            .expect("a started module NIF load has a code server")
                            .lock()
                            .unwrap()
                            .native_resource_domain();
                        let initialized =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                if transaction.register_collected().is_err() {
                                    return false;
                                }
                                match attempt.load_callback() {
                                    Some(callback) => match caller.timeslice.as_deref_mut() {
                                        Some(timeslice) => {
                                            if caller
                                                .pid
                                                .local_parts(ctx.services.identity_domain())
                                                .is_none()
                                            {
                                                return false;
                                            }
                                            let mut process = RuntimeNifLoadProcess {
                                                caller: caller.pid.clone(),
                                                ctx,
                                            };
                                            callback(
                                                &mut transaction,
                                                &resource_domain,
                                                timeslice,
                                                &mut process,
                                                args[1].clone(),
                                            )
                                        }
                                        None => false,
                                    },
                                    None => true,
                                }
                            }))
                            .unwrap_or(false);
                        let resources = initialized.then(|| transaction.finish());
                        let finalized = ctx.code_server.as_deref().is_some_and(|server| {
                            server
                                .lock()
                                .unwrap()
                                .finalize_module_nif_load(attempt, resources)
                                .is_ok()
                        });
                        if !finalized {
                            load_nif_error(
                                "bad_lib",
                                "The NIF load attempt no longer owns the calling module generation.",
                            )
                        } else if initialized {
                            atom("ok")
                        } else {
                            load_nif_error("load", "Library load-call unsuccessful (1).")
                        }
                    }
                    #[cfg(feature = "term-heap-kernel-migration")]
                    ModuleNifLoadResult::Started(_) => unreachable!(
                        "selected runtime BIF dispatch cannot enter the Term-only NIF callback"
                    ),
                    other => module_nif_load_response(
                        other,
                        direct_module.module().module_name().as_str(),
                    ),
                }
            };
            Some(Ok(response))
        }

        // erlang:check_old_code(Module) -> boolean()
        //
        // OTP: returns `true` if `Module` has an old-generation code entry
        // awaiting purge; `false` otherwise.
        //
        // Called by `release_handler_1` during release upgrade pre-flight:
        // it scans the module list and refuses to proceed if any module still
        // has old code hanging around.
        //
        // OTP source: `erts/emulator/beam/beam_bif_load.c:check_old_code_1`.
        // The C implementation reads `modp->old.code_hdr` from the code index.
        // DREAM queries the code server's logical old-generation projection.
        // An abandoned claimed hard purge is terminal even when its physical
        // slot awaits mutable reconciliation.
        //
        // Raises `badarg` if `Module` is not an atom (matching OTP's
        // `BIF_ERROR(BIF_P, BADARG)` on a non-atom input).
        ("check_old_code", 1) => {
            let m_atom = match args[0].view() {
                ReprView::Atom(a) => a.atom().clone(),
                _ => return Some(Err(Exception::badarg_no_interner())),
            };
            let has_old = ctx
                .code_server
                .as_deref()
                .is_some_and(|mu| mu.lock().unwrap().has_old_code(&m_atom));
            Some(Ok(if has_old { atom("true") } else { atom("false") }))
        }

        // erlang:delete_module(Module) -> true | undefined
        //
        // The raw BIF that `code_server`'s `{delete, Mod}` handler and
        // `init` call (the public `code:delete/1` wrapper is intercepted
        // separately in `dispatch_code_bif`). OTP makes Module's *current*
        // code "old" -- the curr -> old promotion -- without killing any
        // process:
        //   - argument not an atom        -> badarg
        //   - module not loaded (no curr) -> undefined
        //   - an old generation exists    -> badarg ("must be purged first")
        //   - curr present, old free      -> promote curr -> old; true
        //
        // CRITICAL (the DREAM dispatch-invalidation hazard): like
        // `code:delete/1`, deleting the current code MUST make the scheduler
        // publish a dispatch snapshot without the module, so the next external
        // call misses and auto-loads fresh `.beam` bytes rather than serving
        // the stale pre-delete copy. Without this DREAM would keep dispatching
        // deleted code where OTP re-loads on next call.
        //
        // OTP source: `erts/emulator/beam/beam_bif_load.c:679`
        //   (`delete_module_1`).
        ("delete_module", 1) => {
            if !matches!(args[0].view(), ReprView::Atom(_)) {
                return Some(Err(Exception::badarg_no_interner()));
            }
            None
        }

        // Execution is handled by the dispatcher and dynamic-apply entry
        // seams, which retain the exact PendingOnLoadExecutionLease as the
        // active module owner. This Term-only boundary cannot root it.
        _ => None,
    }
}

// module_info_answer lives in dispatch::runtime_module_info (imported above).

/// Decode a flat charlist `Term` into a Rust `String`.
///
/// Returns `None` if the term is not a proper list of small integers in
/// `0..=0x10FFFF`. Used by the `load_nif/2` intercept to recognise which
/// NIF library is being requested -- the first arg is a charlist holding
/// the library basename (e.g. `"prim_tty"`).
/// The final path component of a NIF library path (`load_nif`'s first arg).
/// `:code.priv_dir(App)` produces an absolute path; the basename names the
/// library (`".../priv/bcrypt_nif"` -> `"bcrypt_nif"`). Splits on both `/`
/// and `\` to be robust to the platform separator the loader composed.
pub(crate) fn nif_basename(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

fn charlist_from_str(value: &str) -> Term {
    value.chars().rev().fold(Term::nil(), |tail, ch| {
        Term::cons(Term::int(i64::from(u32::from(ch))), tail)
    })
}

fn load_nif_error(reason: &str, text: &str) -> Term {
    let atom = |value: &str| {
        Term::atom(erly_symbols::Atom::from_utf8(value.as_bytes()).expect("static atom"))
    };
    Term::tuple(vec![
        atom("error"),
        Term::tuple(vec![atom(reason), charlist_from_str(text)]),
    ])
}

fn module_nif_load_response(
    result: dreamvm_code_server::ModuleNifLoadResult,
    module: &str,
) -> Term {
    use dreamvm_code_server::ModuleNifLoadResult;

    match result {
        ModuleNifLoadResult::Started(_) => load_nif_error(
            "bad_lib",
            "The NIF load attempt was not finalized by the runtime.",
        ),
        ModuleNifLoadResult::ActivationReserved(_) => load_nif_error(
            "bad_lib",
            "The NIF load attempt is waiting for module activation.",
        ),
        ModuleNifLoadResult::Reload => load_nif_error(
            "reload",
            "NIF library already loaded (reload disallowed since OTP 20).",
        ),
        ModuleNifLoadResult::Upgrade => {
            load_nif_error("upgrade", "Upgrade not supported by this NIF library.")
        }
        ModuleNifLoadResult::OldCode => load_nif_error(
            "old_code",
            &format!("Calling load_nif from old module '{module}' not allowed"),
        ),
        ModuleNifLoadResult::UnknownGeneration => load_nif_error(
            "bad_lib",
            "The calling module generation is not registered in this DREAM VM.",
        ),
        ModuleNifLoadResult::NotIntercepted => load_nif_error(
            "load_failed",
            "Failed to load NIF library: no linked implementation is registered.",
        ),
        ModuleNifLoadResult::UnsupportedEmptyRegistration => {
            let atom = |value: &str| {
                Term::atom(erly_symbols::Atom::from_utf8(value.as_bytes()).expect("static atom"))
            };
            Term::tuple(vec![
                atom("error"),
                Term::tuple(vec![atom("load"), atom("not_supported")]),
            ])
        }
    }
}

fn charlist_to_string(term: &Term) -> Option<String> {
    let mut out = String::new();
    let mut cur = term;
    loop {
        match cur.view() {
            ReprView::Nil => return Some(out),
            ReprView::Cons(pair_h, pair_t) => {
                let (head, tail) = (pair_h, pair_t);
                match head.view() {
                    ReprView::Int(n) => {
                        let cp = u32::try_from(n).ok()?;
                        let ch = char::from_u32(cp)?;
                        out.push(ch);
                    }
                    _ => return None,
                }
                cur = tail;
            }
            _ => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        charlist_to_string, load_nif_error, module_nif_load_response, nif_basename,
        registered_nif_load_pid,
    };
    use dreamvm_code_server::ModuleNifLoadResult;
    use dreamvm_code_server::nif_interception::{FakeLoad, by_basename};
    use dreamvm_term::{ReprView, Term};

    fn assert_load_error(term: &Term, expected_reason: &str, expected_text: &str) {
        let ReprView::Tuple(outer) = term.view() else {
            panic!("load_nif response is not a tuple: {term:?}");
        };
        assert_eq!(outer.len(), 2);
        assert!(matches!(outer[0].view(), ReprView::Atom(atom) if atom.atom().as_str() == "error"));
        let ReprView::Tuple(inner) = outer[1].view() else {
            panic!("load_nif reason is not a tuple: {:?}", outer[1]);
        };
        assert_eq!(inner.len(), 2);
        assert!(
            matches!(inner[0].view(), ReprView::Atom(atom) if atom.atom().as_str() == expected_reason)
        );
        assert_eq!(
            charlist_to_string(&inner[1]).as_deref(),
            Some(expected_text)
        );
    }

    /// `crypto:on_load/0` loads its NIF by the path
    /// `filename:join([code:priv_dir(crypto), "lib", "crypto"])`, then RETURNS
    /// the load result. If `load_nif/2` answers `{error, {load, not_supported}}`
    /// the on_load returns non-`ok`, DREAM rolls the `crypto` module back, and
    /// the module flips in/out of a loaded state -- which intermittently broke
    /// `ssh` kex (the OTP peer reported a strict-kex `send_sequence=1
    /// recv_sequence=2` violation / "Bad packet: Couldn't decrypt"). DREAM ships
    /// native `crypto` BIFs, so the NIF "load" must report `ok` ("already
    /// loaded"). This asserts the `load_nif/2` intercept resolves crypto's real
    /// load path to the registry's `AlreadyLoaded` interception.
    #[test]
    fn crypto_nif_load_path_is_classified_already_loaded() {
        // The exact basename `crypto:on_load/0` passes (priv_dir/lib/crypto).
        let crypto_path = "/opt/erlang/29.0.5/lib/crypto-5.6/priv/lib/crypto";
        assert_eq!(nif_basename(crypto_path), "crypto");
        assert_eq!(
            by_basename(nif_basename(crypto_path)).map(|e| e.fake_load),
            Some(FakeLoad::AlreadyLoaded),
            "crypto NIF load must report `ok` so crypto:on_load/0 commits the \
             module (DREAM ships native crypto BIFs); a non-ok return rolls the \
             module back and breaks ssh kex"
        );
        // The password NIFs share the same already-loaded contract.
        assert_eq!(
            by_basename("bcrypt_nif").map(|e| e.fake_load),
            Some(FakeLoad::AlreadyLoaded)
        );
        assert_eq!(
            by_basename("argon2_nif").map(|e| e.fake_load),
            Some(FakeLoad::AlreadyLoaded)
        );
        // `prim_tty` is intercepted but with the reload arm, NOT already-loaded:
        // its `load/0` wants `{error, {reload, _}}`, not `ok`.
        assert_eq!(
            by_basename("prim_tty").map(|e| e.fake_load),
            Some(FakeLoad::Reload)
        );
        // An arbitrary third-party NIF is not intercepted at all. Its direct
        // load preserves OTP's missing-library `load_failed` result family.
        assert!(by_basename("some_random_nif").is_none());
    }

    #[test]
    fn nif_basename_extracts_priv_dir_library_name() {
        // The shape `:code.priv_dir(:bcrypt_elixir)` ++ "/bcrypt_nif" produces.
        assert_eq!(
            nif_basename("/app/_build/dev/lib/bcrypt_elixir/priv/bcrypt_nif"),
            "bcrypt_nif"
        );
        assert_eq!(
            nif_basename("/app/lib/argon2_elixir/priv/argon2_nif"),
            "argon2_nif"
        );
    }

    #[test]
    fn nif_basename_bare_name_and_windows_separator() {
        assert_eq!(nif_basename("prim_tty"), "prim_tty");
        assert_eq!(nif_basename(r"C:\app\priv\bcrypt_nif"), "bcrypt_nif");
    }

    #[test]
    fn module_nif_lifecycle_results_use_otp_reason_and_string_shapes() {
        assert_load_error(
            &module_nif_load_response(ModuleNifLoadResult::NotIntercepted, "sample"),
            "load_failed",
            "Failed to load NIF library: no linked implementation is registered.",
        );
        assert_load_error(
            &module_nif_load_response(ModuleNifLoadResult::Reload, "sample"),
            "reload",
            "NIF library already loaded (reload disallowed since OTP 20).",
        );
        assert_load_error(
            &module_nif_load_response(ModuleNifLoadResult::Upgrade, "sample"),
            "upgrade",
            "Upgrade not supported by this NIF library.",
        );
        assert_load_error(
            &module_nif_load_response(ModuleNifLoadResult::OldCode, "sample"),
            "old_code",
            "Calling load_nif from old module 'sample' not allowed",
        );
        assert_load_error(
            &load_nif_error(
                "bad_lib",
                "load_nif/2 must be explicitly called from the NIF module. It cannot be called through apply/3.",
            ),
            "bad_lib",
            "load_nif/2 must be explicitly called from the NIF module. It cannot be called through apply/3.",
        );
    }

    #[test]
    fn nif_path_decoder_rejects_non_strings_and_improper_lists() {
        let improper = Term::cons(
            Term::int(i64::from(u32::from('a'))),
            Term::atom(erly_symbols::Atom::from_utf8(b"tail").expect("atom")),
        );
        let non_character = Term::cons(
            Term::atom(erly_symbols::Atom::from_utf8(b"a").expect("atom")),
            Term::nil(),
        );
        let invalid_scalar = Term::cons(Term::int(0x11_0000), Term::nil());

        assert_eq!(charlist_to_string(&improper), None);
        assert_eq!(charlist_to_string(&non_character), None);
        assert_eq!(charlist_to_string(&invalid_scalar), None);
    }

    #[test]
    fn initialization_reference_mint_retains_vm_authority() {
        let table = dreamvm_process::ProcessTable::new(std::sync::Arc::new(
            dreamvm_atom_table::AtomTable::default(),
        ));
        let services = table.process_services();
        let first = services.mint_ref();
        let second = services.mint_ref();

        assert!(first.local_parts(services.identity_domain()).is_some());
        assert_eq!(first.ids().len(), 3);
        assert_ne!(first, second);
    }

    #[test]
    fn initialization_whereis_resolves_a_sibling_owned_registered_process() {
        let atoms = std::sync::Arc::new(dreamvm_atom_table::AtomTable::default());
        let mut owner = dreamvm_process::ProcessTable::new(std::sync::Arc::clone(&atoms));
        let mut caller = dreamvm_process::ProcessTable::with_pid_directory_in_domain(
            owner.pid_directory_handle(),
            std::sync::Arc::clone(&atoms),
            owner.identity_domain().clone(),
        );
        caller.set_name_registry(owner.name_registry_handle());

        let registered = owner.spawn(dreamvm_process::SpawnOpts::default());
        let name = atoms
            .intern("rustler_init_registered_sibling")
            .expect("fixture atom");
        owner
            .register_name(name.clone(), registered.clone())
            .expect("fixture name registration");

        assert!(
            caller.resident_pid(&registered).is_none(),
            "the registered process is intentionally absent from the load caller's scheduler"
        );
        let services = caller.process_services();
        assert_eq!(
            registered_nif_load_pid(&services, &name),
            Some(registered),
            "initialization whereis must read the VM-wide registry rather than one scheduler table"
        );
    }
}
