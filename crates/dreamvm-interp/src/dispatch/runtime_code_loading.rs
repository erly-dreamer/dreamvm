//! Code-loading and module-introspection BIF handlers.
//!
//! Covers the `erlang:*` BIFs that interact with the code server and module
//! metadata: `module_loaded`, `check_process_code`, `get_module_info`,
//! `finish_loading`, `finish_after_on_load`, `load_nif`, and `check_old_code`.
//!
//! `module_info_answer` and `extract_prepared_code_bytes` live in
//! `dispatch::runtime_module_info` (pulled out for size).

use std::sync::Arc;

use dreamvm_error::Exception;
use dreamvm_ir::DreamModule;
use dreamvm_term::{Pid, Ref, ReprOwned, ReprView, Term};

use crate::{AtomTableLowerer, ProcessBifCtx};

use super::runtime_module_info::{extract_prepared_code_bytes, module_info_answer};

/// The real `load_nif/2` caller projected to Rustler's narrow load-callback
/// process capability.
///
/// OTP initializes the load callback's `ErlNifEnv` with the calling `Process`
/// through `erts_pre_nif`. DREAM keeps the equivalent authority call-bounded:
/// this adapter owns no registry and exposes neither `ProcessBifCtx` nor the
/// general `EnvOps` surface.
struct RuntimeNifLoadProcess<'env, 'ctx> {
    caller: Pid,
    ctx: &'env mut ProcessBifCtx<'ctx>,
}

impl dreamvm_bif_traits::NifReferenceMint for RuntimeNifLoadProcess<'_, '_> {
    fn make_ref(&mut self) -> Ref {
        self.ctx.table.mint_ref()
    }
}

impl dreamvm_bif_traits::NifExternalTermDecoder for RuntimeNifLoadProcess<'_, '_> {
    fn decode_nif_external_term(&mut self, data: &[u8], safe: bool) -> Option<(Term, usize)> {
        dreamvm_bif_traits::NifExternalTermDecoder::decode_nif_external_term(self.ctx, data, safe)
    }
}

impl dreamvm_bif_traits::NifLoadProcessEnv for RuntimeNifLoadProcess<'_, '_> {
    fn self_pid(&self) -> Pid {
        self.caller.clone()
    }

    fn local_pid_domain(&mut self) -> dreamvm_bif_traits::LocalPidDomain {
        self.ctx.table.local_pid_domain()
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
        self.ctx.table.canonical_local_pid(pid)
    }

    fn is_process_alive(&mut self, pid: &Pid) -> bool {
        self.ctx.table.is_alive_observed(pid)
    }

    fn whereis(&mut self, name: &erly_symbols::Atom) -> Option<Pid> {
        let name = self.ctx.atom_table.existing(name.as_str())?;
        registered_nif_load_pid(self.ctx.table, &name)
    }

    fn nif_send(&mut self, target: &Pid, msg: Term) -> bool {
        if target
            .local_parts(self.ctx.table.identity_domain())
            .is_none()
        {
            return false;
        }
        dreamvm_bif_erlang::trace::execute_nif_send(self.ctx.table, &self.caller, target, msg)
    }
}

/// Resolve one registered process for a Rustler initialization environment.
///
/// The name registry is shared by every scheduler in the VM and stores an
/// already-validated, provenance-bearing pid. Requiring that pid to be
/// resident in the *calling scheduler's* table would make `whereis_pid`
/// spuriously fail whenever the registered process is homed on a sibling.
fn registered_nif_load_pid(
    table: &dreamvm_process::ProcessTable,
    name: &dreamvm_term::AtomIndex,
) -> Option<Pid> {
    match table.whereis_name(name) {
        Some(dreamvm_process::RegName::Pid(pid)) => table.canonical_local_pid(&pid),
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
    pub(crate) direct_module: Option<&'a DreamModule>,
    pub(crate) timeslice: Option<&'a mut dyn dreamvm_resources::NativeLoadTimeslice>,
}

pub(crate) fn declared_etf_entries(
    module: &DreamModule,
) -> Vec<(erly_symbols::Atom, erly_symbols::Atom, u32)> {
    let mut entries = Vec::with_capacity(module.metadata.exports.len() + module.imports.len());
    entries.extend(
        module
            .metadata
            .exports
            .iter()
            .map(|(function, arity)| (module.name.atom().clone(), function.atom().clone(), *arity)),
    );
    entries.extend(
        module.imports.iter().map(|(module, function, arity)| {
            (module.atom().clone(), function.atom().clone(), *arity)
        }),
    );
    entries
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
    bif_resolver: &impl dreamvm_ir::BifResolver,
    mut caller: CodeLoadingCaller<'_>,
) -> Option<Result<Term, Exception>> {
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
            // Collect module name strings so the union de-duplicates across the
            // sources regardless of AtomIndex vs Atom identity.
            let mut names: BTreeSet<String> = BTreeSet::new();
            // Preloaded modules are dispatched natively via the BIF surface and
            // never land in `module_table` / the code server, yet OTP reports
            // them in `erlang:loaded/0`. Mirror `erlang:pre_loaded/0`.
            for pre in ["erl_prim_loader", "init", "erts_internal", "erlang"] {
                names.insert(pre.to_string());
            }
            if let Some(mt) = ctx.module_table.as_ref() {
                for key in mt.keys() {
                    names.insert(key.atom().as_str().to_string());
                }
            }
            if let Some(server) = ctx.code_server.as_deref().map(|mu| mu.lock().unwrap()) {
                for (name, entry) in server.iter() {
                    if entry.curr.is_some() {
                        names.insert(name.as_str().to_string());
                    }
                }
            }
            let mut acc = Term::nil();
            // BTreeSet iterates ascending; reverse-cons yields ascending order.
            for name in names.into_iter().rev() {
                let m = Term::atom(
                    erly_symbols::Atom::from_utf8(name.as_bytes()).expect("module atom"),
                );
                acc = Term::cons(m, acc);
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
            // (verified OTP 29.0.1). DREAM either dispatches these natively with
            // no `DreamModule` at all (`erlang`) or has a real `DreamModule` in
            // the dispatch table (`init`, loaded from disk during boot) whose
            // on-disk `.beam` still carries the attribute / compile chunks.
            // Either way OTP's contract is the stripped shape, so handle the
            // preloaded case uniformly: resolve a `DreamModule` (module table ->
            // curr slot -> transient disk load) and blank attributes + compile
            // before answering.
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

            // Resolve a `DreamModule`: dispatch table first (live cross-module
            // surface), then the code-server `curr` generation. A module visible
            // to `module_loaded` MUST be visible here too.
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
                        .and_then(|cs| cs.lookup_current(&m_atom))
                })
                // Preloaded-but-native (e.g. `erlang`): no `DreamModule`
                // anywhere, so read its `.beam` off the code path transiently.
                .or_else(|| {
                    is_preloaded
                        .then(|| load_preloaded_module_transient(&m_atom, ctx, bif_resolver))
                        .flatten()
                });

            if let Some(module_arc) = module_arc {
                if is_preloaded {
                    // Reproduce OTP's stripped preloaded image: blank attributes
                    // + compile, keep the real module / exports / md5.
                    let mut stripped = (*module_arc).clone();
                    stripped.metadata.attributes = None;
                    stripped.metadata.compile = None;
                    return Some(module_info_answer(&m_atom, &stripped, arity, args.get(1)));
                }
                return Some(module_info_answer(&m_atom, &module_arc, arity, args.get(1)));
            }

            Some(Err(Exception::badarg_no_interner()))
        }

        // erlang:finish_loading([PreparedCode]) -> ok | {error, [{Mod, Reason}]}
        //
        // OTP: `erts/emulator/beam/erl_bif_code.c:finish_loading_1` (also
        // `beam_load.c`). Takes a list of prepared-code handles from
        // `erlang:prepare_loading/2`, validates all of them, and atomically
        // commits them (all-or-nothing). Used by `erl_prim_loader` after every
        // batch of `init:primLoad` modules.
        //
        // DREAM: the "atomicity" is advisory at v0.5 (single-scheduler; no
        // concurrent loads). We parse + lower each handle in order; if ALL
        // succeed, commit them to the `CodeServer` in one pass. If any fails,
        // return `{error, [{Module, badfile}]}` for the failing entries and
        // commit nothing. Loaded modules are visible to `erlang:module_loaded/1`
        // via `CodeServer::is_loaded` immediately after return.
        //
        // Module-table mirror: `module_table` in `ProcessBifCtx` is an
        // `Arc<HashMap<...>>` snapshot -- we cannot mutate it in place from
        // inside the dispatcher. The freshly-loaded modules land in
        // `CodeServer` here; the auto-load hook in `Scheduler::ensure_module_loaded`
        // will mirror them into the dispatch table on the next cross-module
        // call that names one of them (see `crates/dreamvm-sched/src/lib.rs::
        // ensure_module_loaded`). An explicit `code:ensure_loaded/1` call will
        // also pick them up. TODO(Phase 3): if the Phase 3 boot loop shows that
        // modules committed via `finish_loading` need to be callable *before*
        // the auto-load hook fires, wire `ctx.module_table` update through the
        // scheduler's `register_module` seam.
        ("finish_loading", 1) => {
            // Both code_server and atom_table must be present; without them we
            // cannot lower or register modules.
            if ctx.code_server.is_none() {
                return Some(Ok(atom("ok")));
            }

            // Walk the list, collecting (bytes, module_atom) for each handle.
            // Fail fast on shape errors.
            let mut prepared: Vec<(Vec<u8>, erly_symbols::Atom)> = Vec::new();
            let mut cur = args[0].clone();
            loop {
                match cur.into_repr_owned() {
                    ReprOwned::Nil => break,
                    ReprOwned::Cons(cell_h, cell_t) => {
                        let (head, tail) = (cell_h, cell_t);
                        match extract_prepared_code_bytes(&ctx.prepared_code, &head) {
                            Ok((bytes, mod_atom)) => {
                                prepared.push((bytes, mod_atom));
                            }
                            Err(_) => {
                                return Some(Err(Exception::badarg_no_interner()));
                            }
                        }
                        cur = tail;
                    }
                    _ => return Some(Err(Exception::badarg_no_interner())),
                }
            }

            // Lower all modules. Accumulate failures; if any fail, return
            // {error, [{Mod, badfile}]} and commit nothing.
            let mut lowered: Vec<(dreamvm_ir::DreamModule, dreamvm_loader::LoadedModuleInfo)> =
                Vec::with_capacity(prepared.len());
            let mut errors: Vec<Term> = Vec::new();

            for (bytes, mod_atom) in &prepared {
                let repr = match dreamvm_loader::parse_beam(bytes) {
                    Ok(r) => r,
                    Err(_) => {
                        let entry =
                            Term::tuple(vec![Term::atom(mod_atom.clone()), atom("badfile")]);
                        errors.push(entry);
                        continue;
                    }
                };
                let lower_result =
                    dreamvm_ir::lower(&repr, &AtomTableLowerer(ctx.atom_table), bif_resolver);
                match lower_result {
                    Ok(dm) => lowered.push((dm, repr.loaded_info())),
                    Err(e) => {
                        let reason = atom(&e.to_string());
                        let entry = Term::tuple(vec![Term::atom(mod_atom.clone()), reason]);
                        errors.push(entry);
                    }
                }
            }

            if !errors.is_empty() {
                // Build {error, [Error]} and return without committing.
                let mut err_list = Term::nil();
                for e in errors.into_iter().rev() {
                    err_list = Term::cons(e, err_list);
                }
                return Some(Ok(Term::tuple(vec![atom("error"), err_list])));
            }

            let mut server_guard = ctx.code_server.as_deref().map(|mu| mu.lock().unwrap());
            let server = server_guard.as_deref_mut().unwrap();

            // BEAM-compat: `erlang:finish_loading/1` is all-or-nothing. A module
            // whose `old` generation is still occupied cannot load until it is
            // purged; OTP returns `{not_purged, [Mod, ...]}` and commits NONE
            // (`erts/emulator/beam/beam_load.c`; the shape is documented in
            // `erts/preloaded/src/erlang.erl` finish_loading/1's spec). Returning
            // `ok` here (the prior behaviour) silently dropped the new code while
            // telling `code_server` the load succeeded -- so `do_purge` never
            // fired and every SECOND in-place reload served stale code. Probe all
            // modules first; if any would be `NotPurged`, abort with the BEAM
            // shape before mutating the registry.
            let not_purged: Vec<erly_symbols::Atom> = lowered
                .iter()
                .filter(|(_, info)| !server.can_load(&info.name))
                .map(|(_, info)| info.name.clone())
                .collect();
            if !not_purged.is_empty() {
                let mut mod_list = Term::nil();
                for name in not_purged.into_iter().rev() {
                    mod_list = Term::cons(Term::atom(name), mod_list);
                }
                return Some(Ok(Term::tuple(vec![atom("not_purged"), mod_list])));
            }

            // Validate the complete batch before the code-server commit. Strict
            // rejection is atomic and reports every broken MFA for the rejected
            // module; ordinary loader errors retain their OTP precedence.
            let mut import_diagnostics = Vec::new();
            if let Some(state) = ctx.native_imports.as_deref() {
                for (dm, _) in &lowered {
                    match crate::check_native_imports_for_module(state, dm) {
                        Ok(missing) => {
                            import_diagnostics.push((dm.name.atom().as_str().to_owned(), missing));
                        }
                        Err(error) => {
                            let entry = Term::tuple(vec![
                                Term::atom(dm.name.atom().clone()),
                                crate::native_import_violation_reason(&error),
                            ]);
                            return Some(Ok(Term::tuple(vec![
                                atom("error"),
                                Term::cons(entry, Term::nil()),
                            ])));
                        }
                    }
                }
            }

            let etf_entries = lowered
                .iter()
                .flat_map(|(module, _)| declared_etf_entries(module))
                .collect::<Vec<_>>();

            // All modules can load -- commit to CodeServer atomically.
            for (dm, info) in lowered {
                server.load_module(Arc::new(dm), info);
            }
            if let Some(lookup) = ctx.table.export_lookup() {
                // Includes the empty-list flip, which promotes trusted-decode
                // stubs already waiting in the staging table.
                lookup.commit_etf_export_entries(&etf_entries);
            }
            if let Some(state) = ctx.native_imports.as_deref() {
                for (module, missing) in import_diagnostics {
                    crate::record_native_import_reload(state, &module, &missing);
                }
            }

            Some(Ok(atom("ok")))
        }

        // erlang:finish_after_on_load(Module, Keep) -> ok
        //
        // OTP: `erts/emulator/beam/erl_bif_info.c:finish_after_on_load_2`
        // (also `erl_bif_code.c`). Called by `erts_code_purger` after an
        // `on_load` function has been executed: Keep=true commits the new code
        // (module becomes callable), Keep=false rolls back to the old generation
        // (or removes the module if there was no prior generation).
        //
        // DREAM architecture: `Scheduler::run_on_load_for_module` handles the
        // on_load spawning and outcome entirely at the Rust level (before the
        // module becomes visible in the dispatch table). It calls
        // `PurgerState::finish_after_on_load` directly when the runner fails.
        // When it succeeds, the module is already committed.
        //
        // This BIF is called by OTP's `erts_code_purger.erl` in response to
        // the on_load process exiting. In DREAM's execution path the module
        // state has already been resolved (committed or rolled back) by the
        // Rust-level logic, so calling this BIF from interpreted code is a
        // no-op in the common case. We wire it to the code server here for
        // correctness on the failure path: if for any reason interpreted code
        // calls `finish_after_on_load(Mod, false)`, we roll back the load.
        ("finish_after_on_load", 2) => {
            // Validate Module is an atom and Keep is true|false; badarg otherwise.
            let mod_atom = match args[0].view() {
                ReprView::Atom(a) => a.atom().clone(),
                _ => return Some(Err(Exception::badarg_no_interner())),
            };
            let keep = match args[1].view() {
                ReprView::Atom(a) if a.atom().as_str() == "true" => true,
                ReprView::Atom(a) if a.atom().as_str() == "false" => false,
                _ => return Some(Err(Exception::badarg_no_interner())),
            };

            // Wire to the real code server when available.
            if let Some(mu) = ctx.code_server.as_deref() {
                let mut server_guard = mu.lock().unwrap();
                use dreamvm_code_server::purger::{OnLoadResult, PurgerState};
                let result = if keep {
                    OnLoadResult::Ok
                } else {
                    OnLoadResult::Fail("finish_after_on_load(Mod, false)".to_string())
                };
                PurgerState::new().finish_after_on_load(&mod_atom, result, &mut server_guard);
                if let Some(state) = ctx.native_imports.as_deref() {
                    if let Some(dm) = server_guard.lookup_current(&mod_atom) {
                        state.revalidate_module(mod_atom.as_str(), |_, function, arity| {
                            crate::native_import_status(&dm, function, arity)
                        });
                    } else {
                        state.revalidate_module(mod_atom.as_str(), |_, _, _| {
                            dreamvm_nif::imports::ImportTargetStatus::ModuleNotLoaded
                        });
                    }
                }
            }
            Some(Ok(atom("ok")))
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
        // DREAM has no NIF runtime. The default response is the BEAM-faithful
        // "cannot load native code" signal `{error, {load, not_supported}}`,
        // which any caller doing `ok = erlang:load_nif(...)` rejects loudly.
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
            // back. An un-intercepted basename gets the honest `{error, {load,
            // not_supported}}` ("this VM cannot load native code"). The registry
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
                        if nif_interception::module_interception(direct_module.name.atom().as_str())
                            .is_some()
                        {
                            ModuleNifLoadResult::UnknownGeneration
                        } else {
                            ModuleNifLoadResult::NotIntercepted
                        }
                    }
                };
                match lifecycle {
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
                                                .local_parts(ctx.table.identity_domain())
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
                    other => module_nif_load_response(other, direct_module.name.atom().as_str()),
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
        // DREAM queries the `CodeServer::entry/1` for the module and checks
        // whether the `old` slot is occupied.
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
                .map(|mu| mu.lock().unwrap())
                .as_deref()
                .and_then(|cs| cs.entry(&m_atom))
                .map(|entry| entry.old.is_some())
                .unwrap_or(false);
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
        // `code:delete/1`, deleting the current code MUST drop the module
        // from the interp dispatch table (`desplice_and_track_deleted`), so
        // the next external call misses and auto-loads fresh `.beam` bytes
        // rather than serving the stale pre-delete copy. Without this DREAM
        // would keep dispatching deleted code where OTP re-loads on next call.
        //
        // OTP source: `erts/emulator/beam/beam_bif_load.c:679`
        //   (`delete_module_1`).
        ("delete_module", 1) => {
            let m_atom = match args[0].view() {
                ReprView::Atom(a) => a.atom().clone(),
                _ => return Some(Err(Exception::badarg_no_interner())),
            };

            // Clone the Arc so the guard does not borrow `ctx` (we need `ctx`
            // mutably again for the dispatch desplice). Mirrors `code:delete`.
            use dreamvm_code_server::DeleteResult;
            let server_arc = ctx.code_server.clone();
            let mut server_guard = server_arc.as_deref().map(|mu| mu.lock().unwrap());
            let outcome = match server_guard.as_deref_mut() {
                // No code server -> nothing is loaded.
                None => DeleteResult::NotLoaded,
                Some(server) => server.delete_current(&m_atom),
            };
            if matches!(outcome, DeleteResult::Deleted)
                && let Some(lookup) = ctx.table.export_lookup()
            {
                lookup.commit_etf_export_entries(&[]);
            }
            drop(server_guard);

            match outcome {
                DeleteResult::NotLoaded => Some(Ok(atom("undefined"))),
                DeleteResult::OldOccupied | DeleteResult::NifLoadInFlight => {
                    Some(Err(Exception::badarg_no_interner()))
                }
                DeleteResult::Deleted => {
                    // Invalidate the interp dispatch table for the deleted
                    // module (the OTP delete-then-reload-on-next-call contract).
                    if let Ok(idx) = ctx.atom_table.intern(m_atom.as_str()) {
                        crate::desplice_and_track_deleted(ctx, idx);
                    }
                    Some(Ok(atom("true")))
                }
            }
        }

        // erlang:call_on_load_function(Module) -> term()
        //
        // Invoked by `code_server:schedule_on_load/4` and `init`'s
        // `run_on_load_handler/2`, each in a spawned process whose exit value
        // is the result; the caller then drives `finish_after_on_load/2`. In
        // OTP this runs the module's `-on_load` function and returns its value
        // (`ok` on success), raising `badarg` if the module is not loaded or
        // has no on_load function (`beam_bif_load.c:793`).
        //
        // DREAM does not execute user on_load bodies: the on_load side effects
        // OTP modules rely on are NIF loads that DREAM supplies via native
        // BIFs instead (crypto, prim_*, asn1rt_nif, ...), so running them would
        // fail `load_nif` and unload modules DREAM serves correctly. DREAM's
        // code-loading intercepts never enter `code_server:schedule_on_load/4`,
        // so this BIF is never reached on the live load path; it exists so a
        // `code_server` / `init` body that *does* reach it gets the
        // load-context answer it expects (run on_load, use the result to decide
        // keep vs unload) rather than an `undef` crash. The faithful behaviour
        // for DREAM's model is to report on_load as succeeded for a loaded
        // module that has one (so the caller's `finish_after_on_load(M, true)`
        // keeps it), and to raise `badarg` otherwise -- matching OTP's badarg
        // for an absent module / absent on_load.
        //
        // Known divergence: OTP's on_load slot is one-shot (cleared once the
        // load finalises), so a *post-load* manual `call_on_load_function(M)`
        // raises `badarg` in OTP whereas DREAM returns `ok`. No real program
        // calls this BIF after a load completes -- only code_server/init call
        // it, inside the load window -- so this does not affect any live path.
        //
        // OTP source: `erts/emulator/beam/beam_bif_load.c:793`
        //   (`call_on_load_function_1`); `lib/kernel/src/code_server.erl:1392`,
        //   `erts/preloaded/src/init.erl:1907` (callers).
        ("call_on_load_function", 1) => {
            let m_atom = match args[0].view() {
                ReprView::Atom(a) => a.atom().clone(),
                _ => return Some(Err(Exception::badarg_no_interner())),
            };
            // The module must be loaded and carry an on_load directive.
            let has_on_load = ctx
                .code_server
                .as_deref()
                .map(|mu| mu.lock().unwrap())
                .as_deref()
                .and_then(|cs| cs.entry(&m_atom))
                .and_then(|entry| entry.info.as_ref())
                .map(|info| info.on_load.is_some())
                .unwrap_or(false);
            if has_on_load {
                // DREAM treats the on_load as succeeded (native BIFs supply the
                // side effects); the caller's finish_after_on_load(M, true)
                // keeps the module.
                Some(Ok(atom("ok")))
            } else {
                Some(Err(Exception::badarg_no_interner()))
            }
        }

        _ => None,
    }
}

// module_info_answer and extract_prepared_code_bytes live in
// dispatch::runtime_module_info (imported above).

/// Read, parse, and lower a preloaded module's `.beam` off the code path into a
/// transient [`DreamModule`] -- WITHOUT registering it in the code server.
///
/// ERTS preloaded modules dispatched natively by DREAM (`erlang`,
/// `erts_internal`, ...) never build a `DreamModule`, so `get_module_info` has
/// nothing to answer from. OTP has these resident in its code index and answers
/// `get_module_info(erlang, exports)` etc. with real data. To match OTP without
/// polluting the code server (which would flip `code:which(erlang)` from
/// `preloaded` to a path), this loads the `.beam` transiently: parse + lower,
/// return the `Arc<DreamModule>`, discard.
///
/// The caller blanks `attributes` + `compile` to reproduce OTP's stripped
/// preloaded image (see the `get_module_info` arm); this helper returns the
/// freshly-lowered module verbatim.
///
/// Returns `None` if the module is not resolvable on the code path or fails to
/// parse/lower -- the caller maps that to `badarg`, the same as an unloaded
/// module.
fn load_preloaded_module_transient(
    module: &erly_symbols::Atom,
    ctx: &ProcessBifCtx<'_>,
    bif_resolver: &impl dreamvm_ir::BifResolver,
) -> Option<Arc<dreamvm_ir::DreamModule>> {
    let path_arc = ctx.code_path.clone()?;
    let path_guard = path_arc.read().unwrap();
    let resolved = path_guard.resolve_module(module).ok().flatten()?;
    let prepared = dreamvm_code_server::prepare_resolved_module(
        module,
        &resolved,
        &AtomTableLowerer(ctx.atom_table),
        bif_resolver,
    )
    .ok()?;
    Some(Arc::new(prepared.module))
}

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
fn nif_basename(path: &str) -> &str {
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
        ModuleNifLoadResult::NotIntercepted | ModuleNifLoadResult::UnsupportedEmptyRegistration => {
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
        let crypto_path = "/opt/erlang/29.0.1/lib/crypto-5.6/priv/lib/crypto";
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
        // An arbitrary third-party NIF is not intercepted at all -- the load_nif
        // arm gives it the "cannot load native code" signal (`{load,
        // not_supported}`).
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
        let first = table.mint_ref();
        let second = table.mint_ref();

        assert!(first.local_parts(table.identity_domain()).is_some());
        assert_eq!(first.ids().len(), 3);
        assert_ne!(first, second);
    }

    #[test]
    fn initialization_whereis_resolves_a_sibling_owned_registered_process() {
        let atoms = std::sync::Arc::new(dreamvm_atom_table::AtomTable::default());
        let mut owner = dreamvm_process::ProcessTable::new(std::sync::Arc::clone(&atoms));
        let mut caller = dreamvm_process::ProcessTable::new_in_domain(
            std::sync::Arc::clone(&atoms),
            owner.identity_domain().clone(),
        );
        caller.share_process_admission_with(&owner);
        caller.set_live_set(owner.live_set_handle());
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
        assert_eq!(
            registered_nif_load_pid(&caller, &name),
            Some(registered),
            "initialization whereis must read the VM-wide registry rather than one scheduler table"
        );
    }
}
