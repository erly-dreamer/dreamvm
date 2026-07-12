//! On-demand module loading: `ensure_module_loaded` and `run_on_load_for_module`.
//!
//! Moved from `lib.rs` as part of Phase 5 of the `dreamvm-sched` god-object
//! decomposition. See `docs/design/sched-decomposition.md` Phase 5.

use std::sync::Arc;

use dreamvm_interp::InterpError;
use dreamvm_process::{ExitReason, SpawnOpts};
use dreamvm_term::{AtomIndex, ReprView};

use super::helpers::SchedAtomLowerer;
use crate::{EntryPoint, OnLoadOutcome, RunResult, Scheduler};

impl Scheduler {
    /// On-demand code loading (D1b): resolve `module` on the code path, read +
    /// parse + lower its `.beam`, and register it in both the cross-module
    /// dispatch table AND the code-server registry.
    ///
    /// This is the scheduler's half of DREAM's `error_handler:
    /// undefined_function/3` -> `code:ensure_loaded/1` auto-load hook. It is
    /// invoked when a process's cross-module dispatch returns
    /// [`InterpError::ModuleNotLoaded`], and is also the engine behind the
    /// `code:ensure_loaded/1` / `code:load_file/1` BIFs.
    ///
    /// Returns:
    /// - `Ok(true)` -- the module is now loaded (freshly loaded, or it was
    ///   already in the dispatch table).
    /// - `Ok(false)` -- `<module>.beam` could not be found on the code path
    ///   (OTP `{error, nofile}`); the caller raises `undef`.
    /// - `Err(reason)` -- the `.beam` was found but failed to read/parse/lower;
    ///   the string is a diagnostic (the caller surfaces it as a load error).
    ///
    /// Lowering needs the VM's atom table + BIF resolver, both of which the
    /// scheduler already owns, so it threads them into the code server's
    /// `ensure_loaded` lowering closure directly.
    pub fn ensure_module_loaded(&mut self, module: &AtomIndex) -> Result<bool, String> {
        // Authoritative check: the dispatch table. A module registered via
        // `register_module` (boot preloads) is dispatchable even if it never
        // went through the code server, so short-circuit on it.
        // Read lock: held only for the boolean check, released immediately.
        if self.env.modules.read().unwrap().contains(module) {
            return Ok(true);
        }

        let erl_atom = module.atom().clone();
        let atom_table = Arc::clone(&self.env.atom_table);
        let bif_table: &dreamvm_bif_erlang::BifTable = &self.env.bifs.bif_table;
        let lower = |repr: &dreamvm_loader::ModuleRepr| {
            dreamvm_ir::lower(repr, &SchedAtomLowerer(&atom_table), bif_table)
        };

        let load_result = {
            let path_guard = self.env.code_path.read().unwrap();
            let mut server_guard = self.env.code_server.lock().unwrap();
            server_guard.ensure_loaded(&erl_atom, &path_guard, lower)
        };

        match load_result {
            Ok(dreamvm_code_server::EnsureLoaded::AlreadyLoaded) => {
                // Already in the code server. Ensure it's also in the dispatch
                // table (it should be from a prior load, but mirror defensively).
                let already_dm = self
                    .env
                    .code_server
                    .lock()
                    .unwrap()
                    .lookup_current(&erl_atom);
                // Read lock: held only for the boolean check, released before
                // `register_module` acquires the write lock.
                let not_in_dispatch = !self.env.modules.read().unwrap().contains(module);
                if let Some(dm) = already_dm
                    && not_in_dispatch
                {
                    self.register_import_validated_module(&erl_atom, dm)?;
                }
                Ok(true)
            }
            Ok(dreamvm_code_server::EnsureLoaded::Loaded) => {
                // Freshly loaded from disk. Check for an on_load function before
                // making the module visible in the dispatch table.
                //
                // OTP semantics (code_server.erl:schedule_on_load,
                // beam_bif_load.c:finish_after_on_load_2): a module with an
                // on_load attribute is staged in the code server but is NOT
                // visible to other processes until the on_load function runs and
                // returns `ok`. Only after a successful on_load does the module
                // become callable.
                let repr = self
                    .env
                    .code_server
                    .lock()
                    .unwrap()
                    .entry(&erl_atom)
                    .and_then(|e| e.repr.clone());
                let on_load_fn = repr
                    .as_deref()
                    .and_then(dreamvm_code_server::CodeServer::on_load_function);

                if let Some(fn_name) = on_load_fn {
                    // Module has an on_load function. Run it before making the
                    // module visible.
                    match self.run_on_load_for_module(&erl_atom, &fn_name) {
                        OnLoadOutcome::Ok => {
                            // on_load returned `ok`: commit the load.
                            // The module is already in code_server.curr; now
                            // add it to the interpreter dispatch table.
                            let ok_dm = self
                                .env
                                .code_server
                                .lock()
                                .unwrap()
                                .lookup_current(&erl_atom);
                            if let Some(dm) = ok_dm {
                                self.register_import_validated_module(&erl_atom, dm)?;
                            }
                            Ok(true)
                        }
                        OnLoadOutcome::Fail(reason) => {
                            // on_load returned non-ok: rollback the staged load.
                            // PurgerState::finish_after_on_load restores the
                            // old generation (or removes the module entirely on
                            // a fresh load). The module stays out of the dispatch
                            // table and is not visible to callers.
                            use dreamvm_code_server::purger::{OnLoadResult, PurgerState};
                            PurgerState::new().finish_after_on_load(
                                &erl_atom,
                                OnLoadResult::Fail(reason.clone()),
                                &mut self.env.code_server.lock().unwrap(),
                            );
                            Err(format!(
                                "on_load for module {} failed: {}",
                                erl_atom.as_str(),
                                reason
                            ))
                        }
                        OnLoadOutcome::Crashed(reason) => {
                            // on_load process crashed. Treat as a failed load.
                            use dreamvm_code_server::purger::{OnLoadResult, PurgerState};
                            PurgerState::new().finish_after_on_load(
                                &erl_atom,
                                OnLoadResult::Fail(reason.clone()),
                                &mut self.env.code_server.lock().unwrap(),
                            );
                            Err(format!(
                                "on_load for module {} crashed: {}",
                                erl_atom.as_str(),
                                reason
                            ))
                        }
                    }
                } else {
                    // No on_load function: make the module visible immediately.
                    let noload_dm = self
                        .env
                        .code_server
                        .lock()
                        .unwrap()
                        .lookup_current(&erl_atom);
                    if let Some(dm) = noload_dm {
                        self.register_import_validated_module(&erl_atom, dm)?;
                    }
                    Ok(true)
                }
            }
            Err(dreamvm_code_server::CodeServerError::NoFile(_)) => Ok(false),
            Err(other) => Err(other.to_string()),
        }
    }

    fn register_import_validated_module(
        &mut self,
        module_name: &erly_symbols::Atom,
        module: Arc<dreamvm_ir::DreamModule>,
    ) -> Result<(), String> {
        match self.try_register_module(module) {
            Ok(()) => Ok(()),
            Err(error) => {
                use dreamvm_code_server::purger::{OnLoadResult, PurgerState};
                PurgerState::new().finish_after_on_load(
                    module_name,
                    OnLoadResult::Fail(error.to_string()),
                    &mut self.env.code_server.lock().unwrap(),
                );
                Err(error.to_string())
            }
        }
    }

    /// Run the on_load function for a freshly-staged module and return whether
    /// the load should be committed or rolled back.
    ///
    /// OTP semantics (code_server.erl:schedule_on_load): a separate process is
    /// spawned that calls the on_load function. The on_load function must return
    /// `ok` for the module to become visible; any other return value (including
    /// a crash) rolls back the load.
    ///
    /// DREAM implements this synchronously: the on_load process runs to
    /// completion before `ensure_module_loaded` returns, interleaving with other
    /// runnable processes via the standard scheduler loop. This matches the
    /// externally-observable contract (the module is not visible until on_load
    /// finishes) while keeping the implementation straightforward for the
    /// single-scheduler v0.6 target.
    ///
    /// **Native-NIF short-circuit.** Modules whose entire NIF surface is
    /// provided natively by DREAM's BIF table (e.g. `prim_file`, `prim_buffer`)
    /// have their on_load short-circuited to `OnLoadOutcome::Ok` before the
    /// runner process is spawned. Their on_load bodies would call
    /// `erlang:load_nif/2` -- which DREAM does not support -- so running the
    /// body would only crash the runner and roll back the module. See
    /// `NATIVE_NIF_MODULES` inside the function body.
    ///
    /// The `module_name` atom must already be in `code_server.curr` (staged by
    /// `ensure_loaded`). `on_load_fn` is the Erlang function name (atom) of the
    /// on_load function, detected from the Code-chunk `on_load` instruction.
    fn run_on_load_for_module(
        &mut self,
        module_name: &erly_symbols::Atom,
        on_load_fn: &erly_symbols::Atom,
    ) -> OnLoadOutcome {
        // Short-circuit for modules whose entire NIF surface is provided
        // natively by DREAM's BIF table. These modules' on_load bodies call
        // `erlang:load_nif/2` to install C NIFs; DREAM does not support
        // loading external NIFs and `load_nif/2` returns
        // `{error, {load, not_supported}}`. If the on_load body does a bare
        // `ok = erlang:load_nif(...)`, the badmatch crashes the on_load
        // process, `run_on_load_for_module` returns `Crashed`, and the
        // module is rolled back -- becoming `undef` even though DREAM's BIF
        // table already serves every function the module exports.
        //
        // The correct answer: for these modules, the on_load body is
        // redundant. DREAM's native BIFs supersede the NIF surface; there is
        // nothing to install. Short-circuit to `Ok` so the module is
        // committed and callers can dispatch through the BIF table.
        //
        // Scope: only modules whose on_load would call `load_nif` AND whose
        // full exported surface is covered by DREAM's BIF table. Do NOT add
        // modules here that have on_load side effects beyond NIF registration
        // (e.g. writing to persistent_term, spawning long-lived processes)
        // because skipping the body would drop those side effects.
        //
        // OTP 29 status: OTP 29's prim_file.beam and prim_buffer.beam use
        // the `-nifs([...])` attribute (which generates `nif_start` markers
        // inside individual function bodies) but do NOT declare `-on_load`.
        // The `on_load_function` detector therefore returns `None` for these
        // modules, so `run_on_load_for_module` is never called -- this guard
        // is a no-op in practice for OTP 29. It is retained because:
        // (a) older OTP versions (<=28) or downstream BEAM compilers may
        //     compile these modules with an explicit `-on_load(on_load).`
        //     directive, and (b) it documents the invariant that these
        //     modules are fully native in DREAM.
        //
        // The list is driven by which modules have both:
        //   1. An on_load body that calls `erlang:load_nif/2`, AND
        //   2. Full BIF coverage in DREAM (dreamvm-bif-file / dreamvm-bif-erlang).
        const NATIVE_NIF_MODULES: &[&str] = &["prim_file", "prim_buffer", "prim_tty"];
        if NATIVE_NIF_MODULES.contains(&module_name.as_str()) {
            tracing::debug!(
                module = module_name.as_str(),
                on_load_fn = on_load_fn.as_str(),
                "on_load short-circuited: module's NIF surface is natively provided by DREAM"
            );
            return OnLoadOutcome::Ok;
        }

        // Resolve the staged module from the code server. It must be present
        // (we were just called from ensure_module_loaded after a successful
        // ensure_loaded, so code_server.curr is set). If lookup fails, it is a
        // logic error -- fail fast.
        let dm = match self
            .env
            .code_server
            .lock()
            .unwrap()
            .lookup_current(module_name)
        {
            Some(dm) => dm,
            None => {
                return OnLoadOutcome::Crashed(format!(
                    "on_load: module {} not in code server after successful load",
                    module_name.as_str()
                ));
            }
        };

        // Intern the on_load function name into this scheduler's atom table.
        let fn_atom_idx = match self.env.atom_table.intern(on_load_fn.as_str()) {
            Ok(idx) => idx,
            Err(_) => {
                return OnLoadOutcome::Crashed("on_load: atom table capacity exceeded".to_string());
            }
        };

        // Spawn the on_load runner process: Module:on_load_fn() with no args.
        // The process runs the on_load function and the scheduler drives it
        // to completion below. No args -- on_load functions are always arity 0.
        let runner_pid = self.spawn(
            (*dm).clone(),
            EntryPoint {
                function: fn_atom_idx,
                args: vec![],
            },
            SpawnOpts::default(),
        );

        // Drive the scheduler until the on_load runner exits. Other runnable
        // processes interleave normally (this mirrors OTP: the on_load process
        // is a real concurrent process).
        //
        // Slot budget: on_load functions are expected to be short (registry
        // init, a few BIF calls). 100_000 slots is generous for the expected
        // workload and acts as a wedge-detector rather than a real constraint.
        // OTP has no slot budget for on_load; a hung on_load hangs the caller
        // indefinitely in OTP as well. The cap surfaces as a diagnostic error
        // rather than a hard kill so regressions are visible.
        const ON_LOAD_SLOT_BUDGET: usize = 100_000;
        for _ in 0..ON_LOAD_SLOT_BUDGET {
            match self.run_one() {
                RunResult::Exited(pid, ExitReason::Normal, value) if pid == runner_pid => {
                    // on_load runner exited normally. The return value (X[0])
                    // must be the atom `ok` for the load to succeed.
                    // OTP: code_server.erl:1361 -- `Keep = OnLoadRes =:= ok`.
                    let is_ok =
                        matches!(value.view(), ReprView::Atom(a) if a.atom().as_str() == "ok");
                    if is_ok {
                        return OnLoadOutcome::Ok;
                    } else {
                        return OnLoadOutcome::Fail(format!("{:?}", value));
                    }
                }
                RunResult::Exited(pid, ExitReason::Abnormal(reason), _) if pid == runner_pid => {
                    // on_load runner called exit(Reason) with a non-normal
                    // reason. OTP treats this as a failed on_load.
                    return OnLoadOutcome::Fail(format!("{:?}", reason));
                }
                RunResult::Exited(pid, ExitReason::Kill, _) if pid == runner_pid => {
                    return OnLoadOutcome::Crashed("on_load process was killed".to_string());
                }
                RunResult::Exception(pid, InterpError::Exception(exc)) if pid == runner_pid => {
                    // Uncaught exception in on_load body. OTP: the spawned
                    // process gets an `exit({error, Reason})` style abnormal
                    // exit from the uncaught exception; treat as failure.
                    return OnLoadOutcome::Fail(format!("exception: {:?}", exc.value));
                }
                RunResult::Exception(pid, err) if pid == runner_pid => {
                    return OnLoadOutcome::Crashed(format!("on_load interp error: {err:?}"));
                }
                RunResult::NodeTerminated(reason) => {
                    // The scheduler is going down. Propagate upward; the load
                    // will be rolled back by the caller.
                    return OnLoadOutcome::Crashed(format!(
                        "node terminated during on_load: {reason:?}"
                    ));
                }
                RunResult::HaltRequested(code) => {
                    return OnLoadOutcome::Crashed(format!(
                        "halt requested (code={code}) during on_load"
                    ));
                }
                RunResult::Drained => {
                    // Run queue drained with the on_load runner still alive.
                    // This is a deadlock (the runner is parked on receive with
                    // no sender). Surface as a crash with a diagnostic.
                    return OnLoadOutcome::Crashed(format!(
                        "on_load for {} wedged: run queue drained while runner alive",
                        module_name.as_str()
                    ));
                }
                // Other processes ran; keep driving.
                _ => {}
            }
        }
        OnLoadOutcome::Crashed(format!(
            "on_load for {} exceeded slot budget ({} slots)",
            module_name.as_str(),
            ON_LOAD_SLOT_BUDGET
        ))
    }
}
