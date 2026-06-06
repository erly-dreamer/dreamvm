//! Code-loading and module-introspection BIF handlers.
//!
//! Covers the `erlang:*` BIFs that interact with the code server and module
//! metadata: `module_loaded`, `check_process_code`, `get_module_info`,
//! `finish_loading`, `finish_after_on_load`, `load_nif`, and `check_old_code`.
//!
//! `module_info_answer` and `extract_prepared_code_bytes` are pure helpers
//! that live here because their sole consumers are in this cluster.

use std::sync::Arc;

use dreamvm_error::Exception;
use dreamvm_ir::DreamModule;
use dreamvm_term::{Repr, Term};

use crate::{AtomTableLowerer, ProcessBifCtx};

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
) -> Option<Result<Term, Exception>> {
    let atom = |s: &str| Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("atom"));

    match (func_name, arity) {
        // erlang:check_process_code/{2,3} -- delegate to
        // erts_internal:check_process_code/3.
        //
        // DREAM has no per-process old-code frame tracking (no process is
        // ever "running in old code"), so the BIF returns false regardless
        // of the options. OTP source:
        // erts/preloaded/src/erlang.erl::check_process_code/2,3.
        ("check_process_code", 2) | ("check_process_code", 3) => {
            // Validate pid + module shape.
            if !matches!(&args[0].0, Repr::Pid(_)) {
                return Some(Err(Exception::badarg_no_interner()));
            }
            if !matches!(&args[1].0, Repr::Atom(_)) {
                return Some(Err(Exception::badarg_no_interner()));
            }
            Some(Ok(atom("false")))
        }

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
            let m_atom = match &args[0].0 {
                Repr::Atom(a) => a.atom().clone(),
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
                .is_some_and(|server| server.is_loaded(&m_atom));
            Some(Ok(if in_module_table || in_code_server {
                atom("true")
            } else {
                atom("false")
            }))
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
            let m_atom = match &args[0].0 {
                Repr::Atom(a) => a.atom().clone(),
                _ => return Some(Err(Exception::badarg_no_interner())),
            };
            // Module lookup mirrors `module_loaded/1`: check the dispatch
            // module_table first (the live cross-module dispatch surface),
            // then fall back to the code_server's current generation. A
            // module visible to `module_loaded` MUST be visible here too;
            // pre-iter-21-followup the two answers could disagree.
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
                        .and_then(|cs| cs.lookup_current(&m_atom))
                });
            let Some(module_arc) = module_arc else {
                return Some(Err(Exception::badarg_no_interner()));
            };

            let answer = module_info_answer(&m_atom, &module_arc, arity, args.get(1));
            Some(answer)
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
                match cur.into_repr() {
                    Repr::Nil => break,
                    Repr::Cons(cell) => {
                        let (head, tail) = *cell;
                        match extract_prepared_code_bytes(&head) {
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
            let mut lowered: Vec<(dreamvm_ir::DreamModule, dreamvm_loader::ModuleRepr)> =
                Vec::with_capacity(prepared.len());
            let mut errors: Vec<Term> = Vec::new();

            for (bytes, mod_atom) in &prepared {
                let repr = match dreamvm_loader::parse_beam(bytes) {
                    Ok(r) => r,
                    Err(_) => {
                        let entry = Term(Repr::Tuple(vec![
                            Term::atom(mod_atom.clone()),
                            atom("badfile"),
                        ]));
                        errors.push(entry);
                        continue;
                    }
                };
                let lower_result =
                    dreamvm_ir::lower(&repr, &AtomTableLowerer(ctx.atom_table), bif_resolver);
                match lower_result {
                    Ok(dm) => lowered.push((dm, repr)),
                    Err(e) => {
                        let reason = atom(&e.to_string());
                        let entry = Term(Repr::Tuple(vec![Term::atom(mod_atom.clone()), reason]));
                        errors.push(entry);
                    }
                }
            }

            if !errors.is_empty() {
                // Build {error, [Error]} and return without committing.
                let mut err_list = Term(Repr::Nil);
                for e in errors.into_iter().rev() {
                    err_list = Term(Repr::Cons(Box::new((e, err_list))));
                }
                return Some(Ok(Term(Repr::Tuple(vec![atom("error"), err_list]))));
            }

            // All modules lowered successfully -- commit to CodeServer.
            let server = ctx.code_server.as_deref_mut().unwrap();
            for (dm, repr) in lowered {
                server.load_module(Arc::new(dm), Arc::new(repr));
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
            let mod_atom = match &args[0].0 {
                Repr::Atom(a) => a.atom().clone(),
                _ => return Some(Err(Exception::badarg_no_interner())),
            };
            let keep = match &args[1].0 {
                Repr::Atom(a) if a.atom().as_str() == "true" => true,
                Repr::Atom(a) if a.atom().as_str() == "false" => false,
                _ => return Some(Err(Exception::badarg_no_interner())),
            };

            // Wire to the real code server when available.
            if let Some(code_server) = ctx.code_server.as_deref_mut() {
                use dreamvm_code_server::purger::{OnLoadResult, PurgerState};
                let result = if keep {
                    OnLoadResult::Ok
                } else {
                    OnLoadResult::Fail("finish_after_on_load(Mod, false)".to_string())
                };
                PurgerState::new().finish_after_on_load(&mod_atom, result, code_server);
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
        // DREAM has no NIF runtime. Returning `{error, {load, not_supported}}`
        // is the correct BEAM signal for a VM that cannot load native code.
        // Callers that only match `ok | {error, {reload, _}}` (e.g. prim_tty)
        // will receive a `case_clause` exception -- but the `standard_error`
        // supervisor_bridge is already intercepted at the `start_link/0` level
        // (`try_intercept_standard_error`) so that cascade never fires during
        // a normal DREAM boot.
        //
        // OTP source: `erts/emulator/beam/erl_nif.c` `load_nif_2`;
        // `lib/kernel/src/prim_tty.erl` `load/0`.
        ("load_nif", 2) => {
            let not_supported =
                Term::atom(erly_symbols::Atom::from_utf8(b"not_supported").expect("atom"));
            let load = Term::atom(erly_symbols::Atom::from_utf8(b"load").expect("atom"));
            let error = Term::atom(erly_symbols::Atom::from_utf8(b"error").expect("atom"));
            let inner = Term(Repr::Tuple(vec![load, not_supported]));
            let _ = ctx;
            Some(Ok(Term(Repr::Tuple(vec![error, inner]))))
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
            let m_atom = match &args[0].0 {
                Repr::Atom(a) => a.atom().clone(),
                _ => return Some(Err(Exception::badarg_no_interner())),
            };
            let has_old = ctx
                .code_server
                .as_deref()
                .and_then(|cs| cs.entry(&m_atom))
                .map(|entry| entry.old.is_some())
                .unwrap_or(false);
            Some(Ok(if has_old { atom("true") } else { atom("false") }))
        }

        _ => None,
    }
}

/// Compute the answer for `erlang:get_module_info/{1,2}` against a loaded
/// module.
///
/// Pure function: takes the requested module atom, the resolved module, the
/// arity (1 = full proplist, 2 = single-key value), and the optional Key
/// argument for /2. Returns the BEAM-faithful answer or a `badarg` exception
/// on invalid Key shape or unknown Key (for /2).
///
/// Data sources:
/// - `module`: the resolved atom (arg 0).
/// - `exports`: `module.metadata.exports` -- the ExpT chunk subset, in
///   chunk order (`{Name, Arity}` tuples).
/// - `functions`: ALL functions from `module.functions` -- distinct from
///   `exports` per OTP `module_info(functions)` semantics; the previous
///   implementation aliased them which silently lost the public/private
///   distinction.
/// - `attributes`: `module.metadata.attributes` -- the lowered Attr-chunk
///   term. `None` (chunk absent / stripped) maps to `[]`, which is the
///   OTP-faithful answer for a stripped module.
/// - `compile`: `module.metadata.compile` -- same shape as `attributes`,
///   from the CInf chunk. Lifted from `ParsedBeam::compile_info()`
///   during Phase 3 once `get_module_info` surfaced as a real consumer.
/// - `md5`: `module.metadata.md5` -- the `beam_lib:md5/1` digest from
///   the loader. 16-zero-byte `[u8; 16]` if the module was hand-
///   synthesised without a loader pass (rare; only test modules).
/// - `native`: always `false` -- DREAM has no native (HiPE / JIT-ahead)
///   modules at v0.5.
/// - `nifs` / `deprecated`: empty list -- no NIFs at v0.5; deprecated
///   attribute decode is a separate concern that runs off `attributes`.
///
/// Unknown Key on /2 raises `badarg` (BEAM-compat: OTP's
/// `module_info(unknown_key)` raises BADARG).
pub(crate) fn module_info_answer(
    module_atom: &erly_symbols::Atom,
    module: &DreamModule,
    arity: u32,
    key_arg: Option<&Term>,
) -> Result<Term, Exception> {
    let atom = |s: &str| Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("atom"));

    // Build the {Name, Arity}-pair list from an iterator of (Term, Arity).
    // Iterates in reverse so the cons-built list ends in source order.
    let pair_list = |pairs: Vec<(Term, u32)>| -> Term {
        let mut acc = Term(Repr::Nil);
        for (name, arity) in pairs.into_iter().rev() {
            let pair = Term(Repr::Tuple(vec![name, Term::from(i64::from(arity))]));
            acc = Term(Repr::Cons(Box::new((pair, acc))));
        }
        acc
    };

    let exports_list = || -> Term {
        pair_list(
            module
                .metadata
                .exports
                .iter()
                .map(|(name, arity)| (Term::atom(name.atom().clone()), *arity))
                .collect(),
        )
    };

    let functions_list = || -> Term {
        pair_list(
            module
                .functions
                .iter()
                .map(|f| (Term::atom(f.name.atom().clone()), f.arity))
                .collect(),
        )
    };

    let answer_for = |key: &str| -> Option<Term> {
        match key {
            "module" => Some(Term::atom(module_atom.clone())),
            "exports" => Some(exports_list()),
            "functions" => Some(functions_list()),
            "attributes" => Some(
                module
                    .metadata
                    .attributes
                    .clone()
                    .unwrap_or_else(|| Term(Repr::Nil)),
            ),
            "compile" => Some(
                module
                    .metadata
                    .compile
                    .clone()
                    .unwrap_or_else(|| Term(Repr::Nil)),
            ),
            "md5" => Some(Term::binary(module.metadata.md5.to_vec())),
            "native" => Some(atom("false")),
            "nifs" | "deprecated" => Some(Term(Repr::Nil)),
            _ => None,
        }
    };

    if arity == 1 {
        // /1 returns the canonical proplist in OTP's order:
        // module, exports, attributes, compile, native, md5.
        let pairs: Vec<(&str, Term)> = vec![
            ("module", answer_for("module").unwrap()),
            ("exports", answer_for("exports").unwrap()),
            ("attributes", answer_for("attributes").unwrap()),
            ("compile", answer_for("compile").unwrap()),
            ("native", answer_for("native").unwrap()),
            ("md5", answer_for("md5").unwrap()),
        ];
        let mut list = Term(Repr::Nil);
        for (k, v) in pairs.into_iter().rev() {
            let pair = Term(Repr::Tuple(vec![atom(k), v]));
            list = Term(Repr::Cons(Box::new((pair, list))));
        }
        Ok(list)
    } else {
        // /2 -- single-key answer.
        let key = match key_arg.map(|t| &t.0) {
            Some(Repr::Atom(a)) => a.atom().as_str().to_string(),
            _ => return Err(Exception::badarg_no_interner()),
        };
        match answer_for(&key) {
            Some(v) => Ok(v),
            None => Err(Exception::badarg_no_interner()),
        }
    }
}

/// Extract the BEAM bytes and module atom from a `{'$dream_prepared_code', Mod,
/// Binary}` handle produced by `erlang:prepare_loading/2`.
///
/// Returns `(bytes, module_atom)` on success. Returns `Err(())` on shape mismatch;
/// the caller maps this to `badarg`.
fn extract_prepared_code_bytes(handle: &Term) -> Result<(Vec<u8>, erly_symbols::Atom), ()> {
    let Repr::Tuple(elems) = &handle.0 else {
        return Err(());
    };
    if elems.len() != 3 {
        return Err(());
    }
    let Repr::Atom(sentinel) = &elems[0].0 else {
        return Err(());
    };
    if sentinel.atom().as_str() != "$dream_prepared_code" {
        return Err(());
    }
    let Repr::Atom(mod_atom_idx) = &elems[1].0 else {
        return Err(());
    };
    let mod_atom = mod_atom_idx.atom().clone();
    match &elems[2].0 {
        Repr::Binary(b) => Ok((b.clone(), mod_atom)),
        _ => Err(()),
    }
}
