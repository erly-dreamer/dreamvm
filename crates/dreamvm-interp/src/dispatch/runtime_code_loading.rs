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
use dreamvm_term::{ReprOwned, ReprView, Term};

use crate::{AtomTableLowerer, ProcessBifCtx};

use super::runtime_module_info::{extract_prepared_code_bytes, module_info_answer};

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
        // erlang:check_process_code/{2,3} is NOT handled here. It is intercepted
        // BEFORE this dispatcher by `try_intercept_check_process_code` (R1),
        // which runs the real per-process live old-frame scan
        // (`process_has_live_frame_in_old`) -- self served in-hand, a non-self
        // live local pid trapped until it self-reports. The old arm here
        // returned `false` unconditionally (a stale pre-O4d stub from when there
        // was no old-code tracking); with the two-version model in place that
        // was a silent BEAM-compat divergence.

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
                        let entry =
                            Term::tuple(vec![Term::atom(mod_atom.clone()), atom("badfile")]);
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
                .filter(|(_, repr)| !server.can_load(&repr.name))
                .map(|(_, repr)| repr.name.clone())
                .collect();
            if !not_purged.is_empty() {
                let mut mod_list = Term::nil();
                for name in not_purged.into_iter().rev() {
                    mod_list = Term::cons(Term::atom(name), mod_list);
                }
                return Some(Ok(Term::tuple(vec![atom("not_purged"), mod_list])));
            }

            // All modules can load -- commit to CodeServer atomically.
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
            let _ = ctx;
            let error = Term::atom(erly_symbols::Atom::from_utf8(b"error").expect("atom"));
            let path = charlist_to_string(&args[0]);
            // The password-hashing community libs (`:bcrypt_elixir`,
            // `:argon2_elixir`) load their NIF by the basename of a path built
            // from `:code.priv_dir(App)` -- e.g. ".../priv/bcrypt_nif",
            // ".../priv/argon2_nif". Their wrappers' `@on_load init/0` RAISES
            // on any non-`:ok` return (unlike `prim_tty:load/0`, they have no
            // `{error, {reload, _}}` arm), so the wrapper module would FAIL to
            // load and DREAM's NIF-stub-MFA intercept would never get a chance.
            // DREAM ships native kernels for these (dreamvm-bif-password,
            // dispatched via `try_intercept_password_nif`), so the semantic
            // outcome is "already loaded": return `ok`. The wrapper module then
            // loads cleanly; its stub bodies stay in place and are replaced at
            // the MFA dispatch level. See `docs/crates/dreamvm-bif-password.md`.
            //
            // `crypto` is the same shape. OTP `crypto:on_load/0`
            // (`lib/crypto/src/crypto.erl`) calls
            // `erlang:load_nif(filename:join([PrivDir,"lib","crypto"]), _)`
            // and then RETURNS the load result -- so a non-`ok` value (DREAM's
            // historical `{error,{load,not_supported}}`) makes `on_load` return
            // non-`ok`, which DREAM's loader treats as `OnLoadOutcome::Fail` and
            // ROLLS BACK the `crypto` module (matching OTP's `Keep=false`). The
            // `crypto` module then flips in and out of a loaded state: native
            // `crypto:*` BIFs still answer at the dispatch level, but any path
            // through the rolled-back Erlang module body (or a call racing the
            // rollback) fails intermittently. Concretely this surfaced as an
            // `ssh` handshake desync: a kex computation that briefly saw the
            // unloaded `crypto` produced wrong MAC/cipher bytes, and the OTP peer
            // reported it as a strict-kex sequence violation
            // (`send_sequence=1 recv_sequence=2` / "Bad packet: Couldn't
            // decrypt"). DREAM ships native `crypto` BIFs (dreamvm-bif-crypto),
            // so the NIF "load" semantically IS "already loaded": return `ok` so
            // `crypto:on_load/0` returns `ok`, the module commits, and stays
            // deterministically callable. See `docs/crates/dreamvm-bif-crypto.md`.
            let nif_base = path.as_deref().map(nif_basename);
            if nif_base.is_some_and(nif_load_is_already_loaded) {
                return Some(Ok(Term::atom(
                    erly_symbols::Atom::from_utf8(b"ok").expect("atom"),
                )));
            }
            let inner = if path.as_deref() == Some("prim_tty") {
                // {error, {reload, prim_tty}} -- prim_tty:load/0's second arm
                // matches and returns ok, leaving DREAM's native prim_tty
                // BIFs as the live implementation.
                let reload = Term::atom(erly_symbols::Atom::from_utf8(b"reload").expect("atom"));
                let prim_tty =
                    Term::atom(erly_symbols::Atom::from_utf8(b"prim_tty").expect("atom"));
                Term::tuple(vec![reload, prim_tty])
            } else {
                // {error, {load, not_supported}} -- callers that hard-match
                // on `ok` reject this loudly, which is the right BEAM signal
                // for "this VM cannot load native code".
                let not_supported =
                    Term::atom(erly_symbols::Atom::from_utf8(b"not_supported").expect("atom"));
                let load = Term::atom(erly_symbols::Atom::from_utf8(b"load").expect("atom"));
                Term::tuple(vec![load, not_supported])
            };
            Some(Ok(Term::tuple(vec![error, inner])))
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

            // What `delete_module/1` resolves to against the two-version
            // registry, decided while the code-server lock is held and acted
            // on after it is released.
            enum Outcome {
                /// Module had no current version -> `undefined`.
                NotLoaded,
                /// An old generation is occupied -> `badarg` (purge first).
                OldOccupied,
                /// Promoted curr -> old; drop from dispatch and return `true`.
                Deleted,
            }

            // Clone the Arc so the guard does not borrow `ctx` (we need `ctx`
            // mutably again for the dispatch desplice). Mirrors `code:delete`.
            let server_arc = ctx.code_server.clone();
            let mut server_guard = server_arc.as_deref().map(|mu| mu.lock().unwrap());
            let outcome = match server_guard.as_deref_mut() {
                // No code server -> nothing is loaded.
                None => Outcome::NotLoaded,
                Some(server) => match server.entry_mut(&m_atom) {
                    None => Outcome::NotLoaded,
                    Some(entry) => match (&entry.curr, &entry.old) {
                        (None, None) => Outcome::NotLoaded,
                        // An old generation already exists: must purge first.
                        (_, Some(_)) => Outcome::OldOccupied,
                        // Current present, old free: promote curr -> old.
                        (Some(_), None) => {
                            entry.old = entry.curr.take();
                            entry.repr_old = entry.repr.take();
                            Outcome::Deleted
                        }
                    },
                },
            };
            drop(server_guard);

            match outcome {
                Outcome::NotLoaded => Some(Ok(atom("undefined"))),
                Outcome::OldOccupied => Some(Err(Exception::badarg_no_interner())),
                Outcome::Deleted => {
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
                .and_then(|entry| entry.repr.as_deref())
                .map(|repr| dreamvm_code_server::CodeServer::on_load_function(repr).is_some())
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
    let bytes = path_guard.read_module_bytes(module)?;
    let repr = dreamvm_loader::parse_beam(&bytes).ok()?;
    let dm = dreamvm_ir::lower(&repr, &AtomTableLowerer(ctx.atom_table), bif_resolver).ok()?;
    Some(Arc::new(dm))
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

/// Whether `erlang:load_nif/2` for the NIF library named `basename` should
/// report `ok` ("already loaded") rather than `{error, {load, not_supported}}`.
///
/// DREAM ships native Rust kernels for these libraries, so the NIF "load" is
/// semantically a no-op success: returning `ok` lets the wrapping module's
/// `-on_load` hook return `ok`, commit, and stay callable, with DREAM's native
/// BIFs serving the bodies at the MFA dispatch level. Returning a non-`ok`
/// value here would make the module's `on_load` return non-`ok`, which DREAM's
/// loader treats as `OnLoadOutcome::Fail` and rolls the module back (OTP
/// `Keep = false`) -- intermittently unloading a module whose native BIFs are
/// otherwise live.
///
/// - `bcrypt_nif` / `argon2_nif`: `dreamvm-bif-password`.
/// - `crypto`: `dreamvm-bif-crypto`. Without this, `crypto:on_load/0`'s
///   rollback intermittently broke `ssh` kex (strict-kex sequence violation /
///   "Bad packet: Couldn't decrypt") -- see the call site for the full trace.
/// - `zstd`: `dreamvm-bif-zstd` (NIF-5). OTP's `zstd:on_load/0` is
///   `ok = erlang:load_nif("zstd", zstd)`, so a non-`ok` return is a `badmatch`
///   that fails the module load; faking `ok` lets `zstd.beam` commit while
///   DREAM's native `zstd:compress`/`decompress` answer at MFA dispatch.
///
/// `prim_tty` is handled separately (its `load/0` wants `{error, {reload, _}}`,
/// not `ok`), so it is deliberately NOT in this set.
fn nif_load_is_already_loaded(basename: &str) -> bool {
    matches!(basename, "bcrypt_nif" | "argon2_nif" | "crypto" | "zstd")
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
    use super::{nif_basename, nif_load_is_already_loaded};

    /// `crypto:on_load/0` loads its NIF by the path
    /// `filename:join([code:priv_dir(crypto), "lib", "crypto"])`, then RETURNS
    /// the load result. If `load_nif/2` answers `{error, {load, not_supported}}`
    /// the on_load returns non-`ok`, DREAM rolls the `crypto` module back, and
    /// the module flips in/out of a loaded state -- which intermittently broke
    /// `ssh` kex (the OTP peer reported a strict-kex `send_sequence=1
    /// recv_sequence=2` violation / "Bad packet: Couldn't decrypt"). DREAM ships
    /// native `crypto` BIFs, so the NIF "load" must report `ok` ("already
    /// loaded"). This asserts the classifier the `load_nif/2` intercept consults
    /// recognises crypto's real load path as already-loaded.
    ///
    /// Failing-first: before `"crypto"` was added to
    /// [`super::nif_load_is_already_loaded`], this returned `false` for the
    /// crypto path (the intercept fell through to `{load, not_supported}`).
    #[test]
    fn crypto_nif_load_path_is_classified_already_loaded() {
        // The exact basename `crypto:on_load/0` passes (priv_dir/lib/crypto).
        let crypto_path = "/opt/erlang/29.0.1/lib/crypto-5.6/priv/lib/crypto";
        assert_eq!(nif_basename(crypto_path), "crypto");
        assert!(
            nif_load_is_already_loaded(nif_basename(crypto_path)),
            "crypto NIF load must report `ok` so crypto:on_load/0 commits the \
             module (DREAM ships native crypto BIFs); a non-ok return rolls the \
             module back and breaks ssh kex"
        );
        // The password NIFs share the same already-loaded contract.
        assert!(nif_load_is_already_loaded("bcrypt_nif"));
        assert!(nif_load_is_already_loaded("argon2_nif"));
        // `prim_tty` is deliberately NOT already-loaded here: its `load/0` wants
        // `{error, {reload, _}}`, not `ok` (handled on a separate arm).
        assert!(!nif_load_is_already_loaded("prim_tty"));
        // An arbitrary third-party NIF still gets the "cannot load native code"
        // signal (`{load, not_supported}`).
        assert!(!nif_load_is_already_loaded("some_random_nif"));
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
}
