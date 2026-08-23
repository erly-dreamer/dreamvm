//! Scheduler-owned module loading and `on_load` execution.
//!
//! Interpreter module misses use a VM-wide transaction and an ordinary hook
//! process. `ensure_module_loaded` remains as a synchronous compatibility path
//! for loader authorities that have not moved to the transaction.

use std::sync::Arc;

use dreamvm_code_server::{CodePath, LoadedFilename, StagedModuleToken};
use dreamvm_interp::InterpError;
use dreamvm_process::{ExitReason, SpawnOpts};
use dreamvm_term::{AtomIndex, Pid as DreamPid, ReprView, Term};

use super::helpers::SchedAtomLowerer;
use crate::autoload::{
    AutoloadCompletion, AutoloadPrepared, BeginFlight, FlightId, PreparedModule,
};
use crate::{EntryPoint, OnLoadOutcome, RunResult, Scheduler};

pub(super) enum AutoloadRequest {
    Ready,
    Parked,
    Failed(AutoloadFailure),
}

#[derive(Clone)]
pub(super) enum AutoloadFailure {
    Failed(String),
}

impl From<AutoloadFailure> for AutoloadCompletion {
    fn from(failure: AutoloadFailure) -> Self {
        let AutoloadFailure::Failed(detail) = failure;
        Self::Failed(detail)
    }
}

const NATIVE_NIF_MODULES: &[&str] = &["prim_file", "prim_buffer", "prim_tty"];

fn prepare_autoload_module(
    module: &AtomIndex,
    path: CodePath,
    atom_table: Arc<dreamvm_atom_table::AtomTable>,
    bif_table: Arc<dreamvm_bif_erlang::BifTable>,
) -> Result<PreparedModule, AutoloadCompletion> {
    let erl_atom = module.atom();
    let resolved = path.resolve_module(erl_atom).map_err(|error| {
        AutoloadCompletion::Failed(format!(
            "source read error for module {}: {error}",
            erl_atom.as_str()
        ))
    })?;
    let Some(resolved) = resolved else {
        return Err(AutoloadCompletion::NoFile);
    };
    let source = Some(LoadedFilename::Path(resolved.filename.clone()));
    let prepared = dreamvm_code_server::prepare_resolved_module(
        erl_atom,
        &resolved,
        &SchedAtomLowerer(&atom_table),
        bif_table.as_ref(),
    )
    .map_err(|error| {
        AutoloadCompletion::Failed(format!(
            "module preparation error for {}: {error}",
            erl_atom.as_str()
        ))
    })?;
    Ok(PreparedModule {
        candidate: Arc::new(prepared.module),
        info: prepared.info,
        source,
    })
}

fn contain_preparation_panic(
    module: &AtomIndex,
    work: impl FnOnce() -> Result<PreparedModule, AutoloadCompletion>,
) -> Result<PreparedModule, AutoloadCompletion> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).unwrap_or_else(|_| {
        Err(AutoloadCompletion::Failed(format!(
            "module preparation panicked for {}",
            module.atom().as_str()
        )))
    })
}

impl Scheduler {
    pub(crate) fn has_active_autoload(&self) -> bool {
        self.env
            .autoload
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .has_active_flights()
    }

    /// Join or lead the VM-wide load transaction for one module.
    ///
    /// The load flight is shared by all sibling schedulers. The coordinator
    /// lock is released before every expensive or re-entrant operation.
    pub(super) fn request_module_autoload(
        &mut self,
        module: &AtomIndex,
        caller: &DreamPid,
    ) -> AutoloadRequest {
        let in_dispatch = self
            .env
            .modules
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(module);
        let erl_atom = module.atom().clone();
        let (current_loaded, interception_ready) = {
            let code_server = self
                .env
                .code_server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                code_server.lookup_current(&erl_atom).is_some(),
                code_server.module_nif_interception_ready(&erl_atom),
            )
        };
        // Ordinary dispatch presence remains authoritative. A module-keyed
        // NIF wrapper is ready only after its exact current `load_nif` binding
        // commits; boot assembly may have made its bytecode visible earlier.
        if in_dispatch && interception_ready != Some(false) {
            return AutoloadRequest::Ready;
        }

        // A transitional immediate loader may already have installed current
        // code without publishing scheduler dispatch. Publish that current
        // generation, never a pending candidate.
        if current_loaded && interception_ready != Some(false) {
            return match self.publish_current_code_server_module(&erl_atom) {
                Ok(()) => AutoloadRequest::Ready,
                Err(error) => AutoloadRequest::Failed(AutoloadFailure::Failed(error)),
            };
        }

        let flight = match self
            .env
            .autoload
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .begin(module, caller)
        {
            BeginFlight::Leader(flight) => flight,
            BeginFlight::Waiting => return AutoloadRequest::Parked,
            BeginFlight::Deadlock => {
                return AutoloadRequest::Failed(AutoloadFailure::Failed(format!(
                    "on_load for {} tried to load its own pending module (deadlock)",
                    module.atom().as_str()
                )));
            }
        };

        match self.submit_autoload_preparation(module.clone(), flight) {
            Ok(()) => AutoloadRequest::Parked,
            Err(failure) => {
                self.finish_autoload_flight_except(module, flight, failure.clone().into(), caller);
                AutoloadRequest::Failed(failure)
            }
        }
    }

    /// Submit code-path I/O, BEAM parsing, and IR lowering away from the
    /// scheduler thread. The typed result is consumed by
    /// [`Self::drain_autoload_preparations`] at a later slot boundary.
    fn submit_autoload_preparation(
        &self,
        module: AtomIndex,
        flight: FlightId,
    ) -> Result<(), AutoloadFailure> {
        let path = self
            .env
            .code_path
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let atom_table = Arc::clone(&self.env.atom_table);
        let bif_table = Arc::clone(&self.env.bifs.bif_table);
        let tx = self.io.autoload_tx.clone();
        let notify = Arc::clone(&self.io.sched_inbox_notify);
        let accounting = Arc::clone(&self.env.vm_registries.blocking_pool);
        let thread_module = module.clone();
        let work = move || {
            let result = contain_preparation_panic(&thread_module, || {
                accounting.run_tracked(|| {
                    prepare_autoload_module(&thread_module, path, atom_table, bif_table)
                })
            });
            tx.send(AutoloadPrepared {
                module: thread_module,
                flight,
                result,
            });
            notify.notify_one();
        };

        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn_blocking(work);
            Ok(())
        } else {
            std::thread::Builder::new()
                .name("dreamvm-module-load".to_string())
                .spawn(work)
                .map(|_| ())
                .map_err(|error| {
                    AutoloadFailure::Failed(format!(
                        "could not start module preparation for {}: {error}",
                        module.atom().as_str()
                    ))
                })
        }
    }

    /// Apply off-thread preparation results under scheduler ownership.
    pub(super) fn drain_autoload_preparations(&mut self) {
        for prepared in self.io.autoload_rx.drain() {
            let current = self
                .env
                .autoload
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .accepts_preparation(&prepared.module, prepared.flight);
            if !current {
                continue;
            }
            match prepared.result {
                Ok(candidate) => {
                    self.install_prepared_autoload(prepared.module, prepared.flight, candidate)
                }
                Err(completion) => {
                    self.finish_autoload_flight(&prepared.module, prepared.flight, completion)
                }
            }
        }
    }

    fn install_prepared_autoload(
        &mut self,
        module: AtomIndex,
        flight: FlightId,
        prepared: PreparedModule,
    ) {
        let PreparedModule {
            candidate,
            info,
            source,
        } = prepared;
        let on_load = info.on_load.as_ref().map(|mfa| mfa.function.clone());
        // Reject a candidate that strict native-import policy already makes
        // unpublishable before its hook can perform side effects. This check
        // does not update diagnostics; commit revalidates and records because
        // policy or registrations may change while the hook is running.
        let import_precheck = self.check_autoload_candidate(&candidate);
        let mut code_server = self
            .env
            .code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(current) = code_server.lookup_current(module.atom()) {
            let completion =
                if code_server.module_nif_interception_ready(module.atom()) == Some(false) {
                    AutoloadCompletion::Failed(format!(
                        "module {} has current wrapper code without a committed native binding",
                        module.atom().as_str()
                    ))
                } else {
                    match self.validate_autoload_candidate(&current) {
                        Ok(()) => {
                            let mut modules = self
                                .env
                                .modules
                                .write()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            modules.register(current);
                            self.env
                                .module_generation
                                .fetch_add(1, std::sync::atomic::Ordering::Release);
                            self.env.code_load_epoch.bump();
                            AutoloadCompletion::Loaded
                        }
                        Err(error) => AutoloadCompletion::Failed(error),
                    }
                };
            // Keep the code-server guard through dispatch publication so no
            // observer can see the generation without its callable module.
            drop(code_server);
            self.finish_autoload_flight(&module, flight, completion);
            return;
        }
        if let Err(error) = import_precheck {
            drop(code_server);
            self.finish_autoload_flight(&module, flight, AutoloadCompletion::Failed(error));
            return;
        }
        // A pending transitional candidate without a current generation is an
        // authority conflict. `stage_module` rejects it and we fail loud rather
        // than guessing which hook transaction owns publication.
        let staged = code_server.stage_module(Arc::clone(&candidate), info, source);
        if staged.is_ok() && on_load.is_some() {
            // The initial staging flip publishes complete imports/exports in
            // the same producer critical section, before the callback starts.
            self.env
                .modules
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .commit_etf_entries_for(&candidate);
        }
        drop(code_server);
        let token = match staged {
            Ok(token) => token,
            Err(error) => {
                self.finish_autoload_flight(
                    &module,
                    flight,
                    AutoloadCompletion::Failed(error.to_string()),
                );
                return;
            }
        };

        let Some(on_load_fn) = on_load else {
            let completion = match self.commit_autoload_candidate(token, candidate) {
                Ok(()) => AutoloadCompletion::Loaded,
                Err(error) => AutoloadCompletion::Failed(error),
            };
            self.finish_autoload_flight(&module, flight, completion);
            return;
        };

        if NATIVE_NIF_MODULES.contains(&module.atom().as_str()) {
            let completion = match self.commit_autoload_candidate(token, candidate) {
                Ok(()) => AutoloadCompletion::Loaded,
                Err(error) => AutoloadCompletion::Failed(error),
            };
            self.finish_autoload_flight(&module, flight, completion);
            return;
        }

        let function = match self.env.atom_table.intern(on_load_fn.as_str()) {
            Ok(function) => function,
            Err(_) => {
                let error = "atom table capacity exceeded while preparing on_load".to_string();
                let _ = self
                    .env
                    .code_server
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .abort_staged_module(token);
                self.finish_autoload_flight(&module, flight, AutoloadCompletion::Failed(error));
                return;
            }
        };
        let runner = self.spawn_module_arc(
            Arc::clone(&candidate),
            EntryPoint {
                function,
                args: Vec::new(),
            },
            SpawnOpts::default(),
        );
        if !self.has_task(&runner) {
            let _ = self
                .env
                .code_server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .abort_staged_module(token);
            let error = format!(
                "on_load function {}:{}/0 is not executable",
                module.atom().as_str(),
                on_load_fn.as_str()
            );
            self.finish_autoload_flight(&module, flight, AutoloadCompletion::Failed(error));
            return;
        }
        runner
            .local_parts(self.kernel.state().identity_domain())
            .expect("on-load runner must belong to this VM");
        let installed = self
            .env
            .autoload
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .install_hook(&module, flight, runner.clone(), token, candidate);
        if let Err((token, _candidate)) = installed {
            let _ = self
                .env
                .code_server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .abort_staged_module(token);
            self.terminate_process_immediately(
                &runner,
                ExitReason::Abnormal(Term::atom_indexed(
                    self.env
                        .atom_table
                        .intern("killed")
                        .expect("atom table cap"),
                )),
            );
            self.finish_autoload_flight(
                &module,
                flight,
                AutoloadCompletion::Failed(
                    "autoload flight changed before its on_load hook was installed".to_string(),
                ),
            );
        }
    }

    fn validate_autoload_candidate(
        &self,
        module: &Arc<dreamvm_ir::DreamModule>,
    ) -> Result<(), String> {
        let module_name = module.name.atom().as_str();
        let missing = self
            .env
            .native_imports
            .validate_module_reload(module_name, |_, function, arity| {
                if module
                    .metadata
                    .exports
                    .iter()
                    .any(|(export, export_arity)| {
                        export.atom().as_str() == function && *export_arity == arity
                    })
                {
                    dreamvm_nif::imports::ImportTargetStatus::Ok
                } else {
                    dreamvm_nif::imports::ImportTargetStatus::MissingExport
                }
            })
            .map_err(|error| error.to_string())?;
        if !missing.is_empty() {
            let targets = missing
                .iter()
                .map(|registration| {
                    format!(
                        "{}:{}/{}",
                        registration.module, registration.function, registration.arity
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            tracing::warn!(
                module = module_name,
                targets,
                "loaded module breaks native imports"
            );
        }
        Ok(())
    }

    fn check_autoload_candidate(
        &self,
        module: &Arc<dreamvm_ir::DreamModule>,
    ) -> Result<(), String> {
        self.env
            .native_imports
            .check_module_reload(module.name.atom().as_str(), |_, function, arity| {
                if module
                    .metadata
                    .exports
                    .iter()
                    .any(|(export, export_arity)| {
                        export.atom().as_str() == function && *export_arity == arity
                    })
                {
                    dreamvm_nif::imports::ImportTargetStatus::Ok
                } else {
                    dreamvm_nif::imports::ImportTargetStatus::MissingExport
                }
            })
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    /// Commit the code-server generation and scheduler dispatch while holding
    /// the documented `code_server -> modules` publication seam.
    pub(crate) fn commit_autoload_candidate(
        &self,
        token: StagedModuleToken,
        candidate: Arc<dreamvm_ir::DreamModule>,
    ) -> Result<(), String> {
        if let Err(error) = self.validate_autoload_candidate(&candidate) {
            let _ = self
                .env
                .code_server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .abort_staged_module(token);
            return Err(error);
        }
        let mut code_server = self
            .env
            .code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_, generation_receipt) = code_server
            .commit_staged_modules_for_publication(vec![token])
            .map_err(|error| error.to_string())?;
        // The staged publication commit performs NIF-interception bookkeeping
        // and returns the sole postcommit receipt. Keep the code-server guard,
        // but acquire the dispatch lock only after that work returns so
        // interception never runs while both locks are held.
        let mut modules = self
            .env
            .modules
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        modules.commit_etf_entries_for(&candidate);
        modules.register(candidate);
        self.env
            .module_generation
            .fetch_add(1, std::sync::atomic::Ordering::Release);
        self.env.code_load_epoch.bump();
        if let Err(error) = code_server.finish_generation_publication(generation_receipt) {
            tracing::error!(
                error = %error,
                "complete module publication could not retain its native generation seal"
            );
        }
        Ok(())
    }

    fn publish_current_code_server_module(
        &self,
        module: &erly_symbols::Atom,
    ) -> Result<(), String> {
        let code_server = self
            .env
            .code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if code_server.module_nif_interception_ready(module) == Some(false) {
            return Err(format!(
                "module {} has current wrapper code without a committed native binding",
                module.as_str()
            ));
        }
        let candidate = code_server
            .lookup_current(module)
            .ok_or_else(|| format!("module {} stopped being current", module.as_str()))?;
        self.validate_autoload_candidate(&candidate)?;
        let mut modules = self
            .env
            .modules
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        modules.register(candidate);
        self.env
            .module_generation
            .fetch_add(1, std::sync::atomic::Ordering::Release);
        self.env.code_load_epoch.bump();
        // Keep the guard until dispatch publication is complete.
        drop(modules);
        drop(code_server);
        Ok(())
    }

    fn finish_autoload_flight(
        &mut self,
        module: &AtomIndex,
        flight: FlightId,
        completion: AutoloadCompletion,
    ) {
        let waiters = self
            .env
            .autoload
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .complete(module, flight, completion);
        for waiter in waiters {
            self.wake_autoload_waiter(waiter);
        }
    }

    fn finish_autoload_flight_except(
        &mut self,
        module: &AtomIndex,
        flight: FlightId,
        completion: AutoloadCompletion,
        excluded: &DreamPid,
    ) {
        let waiters = self
            .env
            .autoload
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .complete_except(module, flight, completion, Some(excluded));
        for waiter in waiters {
            self.wake_autoload_waiter(waiter);
        }
    }

    fn wake_autoload_waiter(&mut self, waiter: DreamPid) {
        let wake = crate::CrossSchedSignal::Wake {
            target: waiter.clone(),
        };
        if !self.kernel.try_route_cross_sched(wake) {
            self.kernel.queue_wakeup(waiter);
        }
    }

    /// Finalize an ordinary `on_load` process after its terminal scheduler slot.
    pub(super) fn finish_autoload_hook(&mut self, result: &RunResult) {
        let (runner, hook_ok, detail) = match result {
            RunResult::Exited(pid, ExitReason::Normal, value) => {
                let ok =
                    matches!(value.view(), ReprView::Atom(atom) if atom.atom().as_str() == "ok");
                (pid, ok, format!("returned {value:?}"))
            }
            RunResult::Exited(pid, reason, _) => (pid, false, format!("exited: {reason:?}")),
            RunResult::Exception(pid, error) => (pid, false, format!("raised: {error:?}")),
            _ => return,
        };
        let finalization = self
            .env
            .autoload
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .begin_hook_finalization(runner);
        let Some(finalization) = finalization else {
            return;
        };
        let completion = if hook_ok {
            match self.commit_autoload_candidate(finalization.token, finalization.candidate) {
                Ok(()) => AutoloadCompletion::Loaded,
                Err(error) => AutoloadCompletion::Failed(error),
            }
        } else {
            let abort = self
                .env
                .code_server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .abort_staged_module(finalization.token);
            match abort {
                Ok(()) => AutoloadCompletion::Failed(format!("on_load {detail}")),
                Err(error) => AutoloadCompletion::Failed(format!(
                    "on_load {detail}; candidate abort failed: {error}"
                )),
            }
        };
        self.finish_autoload_flight(&finalization.module, finalization.flight, completion);
    }

    /// Synchronous compatibility loader for authorities not yet migrated to the
    /// transactional module-miss path.
    ///
    /// It resolves `module` on the code path, parses and lowers the `.beam`, and
    /// registers it in the code server and scheduler dispatch. Interpreter
    /// [`InterpError::ModuleNotLoaded`] results no longer use this function;
    /// they join the VM-wide flight above. External-fun decoding, host apply,
    /// spawn intents, and explicit code operations retain this entry point
    /// until their typed retry contracts move with them.
    ///
    /// Returns:
    /// - `Ok(true)` -- the module is now loaded (freshly loaded, or it was
    ///   already in the dispatch table).
    /// - `Ok(false)` -- `<module>.beam` could not be found on the code path
    ///   (OTP `{error, nofile}`); the caller raises `undef`.
    /// - `Err(reason)` -- the `.beam` was found but failed to read/parse/lower;
    ///   the string is a diagnostic (the caller surfaces it as a load error).
    ///
    /// # Errors
    ///
    /// The `Err(String)` variant above is one of, all rendered as a diagnostic
    /// string rather than a typed enum:
    /// - The module's `on_load` function returned a non-`ok` value or its
    ///   process crashed; the staged load is rolled back to the prior
    ///   generation (or removed on a fresh load) before this returns.
    /// - A module already in the code server has current wrapper code with
    ///   no committed native binding (`module_nif_interception_ready ==
    ///   Some(false)`).
    /// - `Self::register_import_validated_module` fails because
    ///   `Self::try_register_dispatch_only_module` rejects the module under
    ///   strict native-import validation
    ///   ([`dreamvm_nif::imports::StrictImportViolation`], stringified); the
    ///   staged load is rolled back the same way as an `on_load` failure.
    /// - [`dreamvm_code_server::CodeServerError`] from the underlying
    ///   `ensure_loaded` for any reason other than
    ///   [`dreamvm_code_server::CodeServerError::NoFile`] (which maps to
    ///   `Ok(false)` instead) -- a read/parse/lowering failure, rendered via
    ///   its `Display`.
    ///
    /// Lowering needs the VM's atom table + BIF resolver, both of which the
    /// scheduler already owns, so it threads them into the code server's
    /// `ensure_loaded` lowering closure directly.
    pub fn ensure_module_loaded(&mut self, module: &AtomIndex) -> Result<bool, String> {
        // Authoritative execution check: the dispatch table. Joined public
        // registration and completed transactional loads publish both it and
        // the code-server record, so a visible compatible generation needs no
        // autoload work. Read lock: held only for the boolean check, released
        // immediately.
        let in_dispatch = self
            .env
            .modules
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(module);
        let interception_ready = self
            .env
            .code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .module_nif_interception_ready(module.atom());
        if in_dispatch && interception_ready != Some(false) {
            return Ok(true);
        }

        let erl_atom = module.atom().clone();
        let atom_table = Arc::clone(&self.env.atom_table);
        let bif_table: &dreamvm_bif_erlang::BifTable = &self.env.bifs.bif_table;
        let load_result = {
            // Preserve the environment-wide order: code_server -> code_path
            // -> modules. Sibling schedulers may load or inspect code
            // concurrently, so reversing the first two can deadlock.
            let mut server_guard = self
                .env
                .code_server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let path_guard = self
                .env
                .code_path
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let result = server_guard.ensure_loaded(
                &erl_atom,
                &path_guard,
                &SchedAtomLowerer(&atom_table),
                bif_table,
            );
            if matches!(result, Ok(dreamvm_code_server::EnsureLoaded::Loaded))
                && let Some(candidate) = server_guard.lookup_current(&erl_atom)
            {
                self.env
                    .modules
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .commit_etf_entries_for(&candidate);
            }
            result
        };

        match load_result {
            Ok(dreamvm_code_server::EnsureLoaded::AlreadyLoaded) => {
                // Already in the code server. Ensure it's also in the dispatch
                // table (it should be from a prior load, but mirror defensively).
                let already_dm = {
                    let code_server = self
                        .env
                        .code_server
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if code_server.module_nif_interception_ready(&erl_atom) == Some(false) {
                        return Err(format!(
                            "module {} has current wrapper code without a committed native binding",
                            erl_atom.as_str()
                        ));
                    }
                    code_server.lookup_current(&erl_atom)
                };
                // Read lock: held only for the boolean check, released before
                // `register_module` acquires the write lock.
                let not_in_dispatch = !self
                    .env
                    .modules
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .contains(module);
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
                let on_load_fn = self
                    .env
                    .code_server
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .entry(&erl_atom)
                    .and_then(|entry| entry.info.as_ref())
                    .and_then(|info| info.on_load.as_ref())
                    .map(|mfa| mfa.function.clone());

                if let Some(fn_name) = on_load_fn {
                    // Module has an on_load function. Run it before making the
                    // module visible.
                    match self.run_on_load_for_module(&erl_atom, &fn_name) {
                        OnLoadOutcome::Ok => {
                            // on_load returned `ok`: commit the load.
                            // The module is already in code_server.curr; now
                            // add it to the interpreter dispatch table.
                            let ok_dm = {
                                let code_server = self
                                    .env
                                    .code_server
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                let module = code_server.lookup_current(&erl_atom);
                                if let Some(module) = module.as_ref() {
                                    // The successful callback flip promotes
                                    // stubs created during on_load.
                                    self.env
                                        .modules
                                        .read()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                                        .commit_etf_entries_for(module);
                                }
                                module
                            };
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
                                &mut self
                                    .env
                                    .code_server
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner),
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
                                &mut self
                                    .env
                                    .code_server
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner),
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
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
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
        match self.try_register_dispatch_only_module(module) {
            Ok(()) => Ok(()),
            Err(error) => {
                use dreamvm_code_server::purger::{OnLoadResult, PurgerState};
                PurgerState::new().finish_after_on_load(
                    module_name,
                    OnLoadResult::Fail(error.to_string()),
                    &mut self
                        .env
                        .code_server
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner),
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
    /// This is the legacy synchronous runner used by compatibility loaders that
    /// have not moved to the transactional module-miss path. Interpreter module
    /// misses do not use it: their hook is an ordinary process and their caller
    /// parks.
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
        // The loaded metadata therefore carries no on_load MFA for these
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
            .unwrap_or_else(std::sync::PoisonError::into_inner)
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
        let runner_pid = self.spawn_module_arc(
            dm,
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

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::*;
    use crate::autoload::BeginFlight;

    const INTERCEPTED_WRAPPER: &str = "dreamvm_sched_uncommitted_nif_wrapper_test";

    struct InterceptedWrapperResource;

    struct NoopNativeCodeFactory;

    struct NoopNativeCodeLifecycle;

    impl dreamvm_native_code::NativeCodeServiceBackendFactory for NoopNativeCodeFactory {
        fn build(
            &self,
            _plan: Arc<dreamvm_native_code::VmNativeTextPlan>,
            _witness: dreamvm_native_code::NativeCodeBackendWitness,
        ) -> Box<dyn dreamvm_native_code::NativeCodeServiceLifecycle> {
            Box::new(NoopNativeCodeLifecycle)
        }
    }

    impl dreamvm_native_code::NativeCodeServiceLifecycle for NoopNativeCodeLifecycle {
        fn begin_close(&self) {}
    }

    dreamvm_code_server::inventory::submit! {
        dreamvm_code_server::nif_interception::ModuleNifInterception {
            module: INTERCEPTED_WRAPPER,
            native_impl: env!("CARGO_PKG_NAME"),
            load: None,
            verified_against: dreamvm_code_server::nif_interception::VerifiedAgainst {
                provenance: "scheduler uncommitted wrapper test",
                min: "0.0.0",
                max: "0.0.0",
            },
        }
    }

    dreamvm_resources::inventory::submit! {
        dreamvm_resources::NativeResourceDeclaration {
            module: INTERCEPTED_WRAPPER,
            native_impl: env!("CARGO_PKG_NAME"),
            registration: dreamvm_resources::NativeResourceRegistration::new::<
                InterceptedWrapperResource,
            >()
            .with_name("scheduler-uncommitted-wrapper"),
        }
    }

    fn caller(scheduler: &Scheduler, id: u32) -> DreamPid {
        scheduler
            .kernel
            .state()
            .identity_domain()
            .mint_pid(id, 0)
            .expect("test pid belongs to scheduler VM")
    }

    fn native_text_plan() -> dreamvm_native_code::VmNativeTextPlan {
        let runtime = dreamvm_native_code::RuntimeIdentity {
            otp_release: "28".to_owned(),
            runtime_profile: "scheduler-generation-seal-test".to_owned(),
            runtime_archives: BTreeMap::new(),
            features: BTreeSet::new(),
            capabilities: BTreeSet::new(),
            helper_abi: dreamvm_native_code::Fingerprint::new([1; 32]),
            bif_abi: dreamvm_native_code::Fingerprint::new([2; 32]),
        };
        dreamvm_native_code::VmNativeTextPlanExpectation::new(runtime.clone(), BTreeSet::new())
            .bind_runtime("28", "scheduler-generation-seal-test", BTreeMap::new())
            .finalize(BTreeSet::new(), runtime.helper_abi, runtime.bif_abi)
            .expect("exact test runtime produces a native-text plan")
    }

    fn native_scheduler(bif_table: dreamvm_bif_erlang::BifTable) -> Scheduler {
        let owner = dreamvm_native_code::NativeCodeServiceFactory::new(NoopNativeCodeFactory)
            .build(native_text_plan());
        Scheduler::with_environment_and_native_code_service(
            dreamvm_atom_table::AtomTable::default(),
            bif_table,
            Arc::new(dreamvm_resources::env_store::EnvStore::default()),
            owner,
        )
    }

    fn prepared_fixture(scheduler: &Scheduler, name: &str) -> PreparedModule {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
            .expect("parse fixture");
        let info = repr.loaded_info();
        let candidate = dreamvm_ir::lower(
            &repr,
            &SchedAtomLowerer(&scheduler.env.atom_table),
            scheduler.env.bifs.bif_table.as_ref(),
        )
        .map(Arc::new)
        .expect("lower fixture");
        PreparedModule {
            candidate,
            info,
            source: None,
        }
    }

    fn bif_table_with_persistent_term() -> dreamvm_bif_erlang::BifTable {
        let mut table = dreamvm_bif_erlang::BifTable::new();
        table.extend_entries(dreamvm_persistent_term::BIF_REGISTRY.iter().map(|entry| {
            dreamvm_error::BifRegistration::manual(
                entry.module,
                entry.function,
                entry.arity,
                entry.cost,
                entry.func,
                entry.cost_metadata,
                "dreamvm-persistent-term",
                "dreamvm_persistent_term::dispatch::BIF_REGISTRY",
            )
        }));
        table
    }

    fn drive_autoload_completion(
        scheduler: &mut Scheduler,
        waiter: &DreamPid,
    ) -> AutoloadCompletion {
        for _ in 0..100 {
            let _ = scheduler.run_one();
            if let Some((_, completion)) = scheduler
                .env
                .autoload
                .lock()
                .unwrap()
                .take_completion(waiter)
            {
                return completion;
            }
        }
        panic!("on_load hook did not complete within 100 slots")
    }

    fn intercepted_wrapper_fixture(
        scheduler: &Scheduler,
        md5_byte: u8,
    ) -> (
        Arc<dreamvm_ir::DreamModule>,
        dreamvm_loader::LoadedModuleInfo,
    ) {
        let name = scheduler
            .env
            .atom_table
            .intern(INTERCEPTED_WRAPPER)
            .unwrap();
        let module = Arc::new(dreamvm_ir::DreamModule::with_defaults(
            name,
            Vec::new(),
            Vec::new(),
            dreamvm_ir::LabelOffsets::new(),
        ));
        let info = dreamvm_loader::LoadedModuleInfo {
            name: erly_symbols::Atom::from_utf8(INTERCEPTED_WRAPPER.as_bytes()).unwrap(),
            md5: [md5_byte; 16],
            on_load: None,
        };
        (module, info)
    }

    #[test]
    fn preparation_panic_becomes_a_typed_failure() {
        let module = AtomIndex::pack(
            erly_symbols::Atom::from_utf8(b"panicking_loader").expect("test atom"),
            1,
            0,
        );
        let result = contain_preparation_panic(&module, || panic!("simulated decoder panic"));
        assert!(matches!(
            result,
            Err(AutoloadCompletion::Failed(detail))
                if detail == "module preparation panicked for panicking_loader"
        ));
    }

    #[test]
    fn preparation_distinguishes_clean_miss_from_source_failure() {
        let atom_table = Arc::new(dreamvm_atom_table::AtomTable::default());
        let module = atom_table.intern("missing_autoload").unwrap();
        let bif_table = Arc::new(dreamvm_bif_erlang::BifTable::new());

        assert!(matches!(
            prepare_autoload_module(
                &module,
                CodePath::new(),
                Arc::clone(&atom_table),
                Arc::clone(&bif_table),
            ),
            Err(AutoloadCompletion::NoFile)
        ));

        let root = "/__dream_scheduler_broken_archive__";
        let mut path = CodePath::from_dirs([std::path::Path::new(root).join("app/ebin")]);
        path.add_embedded_archive(dreamvm_code_server::EmbeddedArchive::from_zip_bytes(
            b"not a zip".to_vec(),
            root,
        ));
        assert!(matches!(
            prepare_autoload_module(
                &module,
                path,
                atom_table,
                bif_table,
            ),
            Err(AutoloadCompletion::Failed(detail))
                if detail.contains("source read error")
                    && detail.contains("embedded archive")
                    && detail.contains(root)
        ));
    }

    #[test]
    fn complete_scheduler_publication_seals_after_dispatch_and_epoch() {
        let scheduler = native_scheduler(dreamvm_bif_erlang::BifTable::new());
        let prepared = prepared_fixture(&scheduler, "factorial");
        let name = prepared.info.name.clone();
        let token = scheduler
            .env
            .code_server
            .lock()
            .unwrap()
            .stage_module(
                Arc::clone(&prepared.candidate),
                prepared.info,
                prepared.source,
            )
            .expect("candidate stages before complete publication");
        let module_generation = scheduler
            .env
            .module_generation
            .load(std::sync::atomic::Ordering::Acquire);
        let code_load_epoch = scheduler.env.code_load_epoch.load();
        assert!(
            !scheduler
                .env
                .modules
                .read()
                .unwrap()
                .contains(&prepared.candidate.name)
        );
        assert_eq!(
            scheduler
                .env
                .code_server
                .lock()
                .unwrap()
                .committed_generation_snapshot(
                    &name,
                    dreamvm_code_server::ModuleGeneration::Current,
                ),
            None,
        );

        scheduler
            .commit_autoload_candidate(token, Arc::clone(&prepared.candidate))
            .expect("complete publication succeeds");

        assert!(
            scheduler
                .env
                .modules
                .read()
                .unwrap()
                .contains(&prepared.candidate.name)
        );
        assert_eq!(
            scheduler
                .env
                .module_generation
                .load(std::sync::atomic::Ordering::Acquire),
            module_generation + 1,
        );
        assert_eq!(scheduler.env.code_load_epoch.load(), code_load_epoch + 1);
        assert_eq!(
            scheduler
                .env
                .code_server
                .lock()
                .unwrap()
                .committed_generation_snapshot(
                    &name,
                    dreamvm_code_server::ModuleGeneration::Current,
                )
                .map(|snapshot| snapshot.state),
            Some(Some(
                dreamvm_code_server::CommittedGenerationLifecycle::Current,
            )),
        );
    }

    #[test]
    fn existing_current_publication_cannot_remint_a_raw_generation_receipt() {
        let scheduler = native_scheduler(dreamvm_bif_erlang::BifTable::new());
        let prepared = prepared_fixture(&scheduler, "factorial");
        let name = prepared.info.name.clone();
        assert_eq!(
            scheduler
                .env
                .code_server
                .lock()
                .unwrap()
                .load_module(Arc::clone(&prepared.candidate), prepared.info),
            dreamvm_code_server::LoadResult::Loaded,
        );
        let module_generation = scheduler
            .env
            .module_generation
            .load(std::sync::atomic::Ordering::Acquire);
        let code_load_epoch = scheduler.env.code_load_epoch.load();

        scheduler
            .publish_current_code_server_module(&name)
            .expect("raw current code can still publish bytecode dispatch");

        assert!(
            scheduler
                .env
                .modules
                .read()
                .unwrap()
                .contains(&prepared.candidate.name)
        );
        assert_eq!(
            scheduler
                .env
                .module_generation
                .load(std::sync::atomic::Ordering::Acquire),
            module_generation + 1,
        );
        assert_eq!(scheduler.env.code_load_epoch.load(), code_load_epoch + 1);
        assert_eq!(
            scheduler
                .env
                .code_server
                .lock()
                .unwrap()
                .committed_generation_snapshot(
                    &name,
                    dreamvm_code_server::ModuleGeneration::Current,
                ),
            None,
            "current lookup and dispatch mirroring cannot reconstruct the dropped receipt",
        );
    }

    #[test]
    fn preparation_joins_a_generation_committed_while_worker_was_running() {
        let mut scheduler = Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        );
        let module = scheduler.env.atom_table.intern("on_load_ok").unwrap();
        let waiter = caller(&scheduler, 1);
        let flight = match scheduler
            .env
            .autoload
            .lock()
            .unwrap()
            .begin(&module, &waiter)
        {
            BeginFlight::Leader(flight) => flight,
            other => panic!("unexpected flight result: {other:?}"),
        };
        let prepared = prepared_fixture(&scheduler, "on_load_ok");
        let token = scheduler
            .env
            .code_server
            .lock()
            .unwrap()
            .stage_module(Arc::clone(&prepared.candidate), prepared.info.clone(), None)
            .unwrap();
        scheduler
            .env
            .code_server
            .lock()
            .unwrap()
            .commit_staged_module(token)
            .unwrap();

        scheduler.install_prepared_autoload(module.clone(), flight, prepared);

        assert!(scheduler.env.modules.read().unwrap().contains(&module));
        assert!(matches!(
            scheduler
                .env
                .autoload
                .lock()
                .unwrap()
                .take_completion(&waiter),
            Some((_, AutoloadCompletion::Loaded))
        ));
    }

    #[test]
    fn slot_applies_autoload_completion_only_to_its_exact_leased_task() {
        let mut scheduler = Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        );
        let module = prepared_fixture(&scheduler, "factorial").candidate;
        let function = scheduler.env.atom_table.intern("fact").unwrap();
        let spawn = |scheduler: &mut Scheduler| {
            scheduler.spawn_module_arc(
                Arc::clone(&module),
                crate::EntryPoint {
                    function: function.clone(),
                    args: vec![Term::from(1_i64)],
                },
                SpawnOpts::default(),
            )
        };
        let target = spawn(&mut scheduler);
        let peer = spawn(&mut scheduler);
        scheduler
            .kernel
            .claim_resident_home()
            .expect("the stopped fixture claims its Store home before leasing");
        let target_marker = scheduler.env.atom_table.intern("target_marker").unwrap();
        let peer_marker = scheduler.env.atom_table.intern("peer_marker").unwrap();
        scheduler
            .kernel
            .with_beam_task_mut(&target, |task| {
                task.interp.failed_autoload = Some(target_marker)
            })
            .expect("target task is resident");
        scheduler
            .kernel
            .with_beam_task_mut(&peer, |task| {
                task.interp.failed_autoload = Some(peer_marker.clone())
            })
            .expect("peer task is resident");

        let requested = scheduler.env.atom_table.intern("completed_module").unwrap();
        let flight = match scheduler
            .env
            .autoload
            .lock()
            .unwrap()
            .begin(&requested, &target)
        {
            BeginFlight::Leader(flight) => flight,
            other => panic!("unexpected flight result: {other:?}"),
        };
        let wake = scheduler.env.autoload.lock().unwrap().complete(
            &requested,
            flight,
            AutoloadCompletion::Loaded,
        );
        assert_eq!(wake, vec![target.clone()]);

        let (kernel, mut slot) = scheduler.split_beam_slot_driver();
        let driven = kernel
            .drive_next_beam(|scope| {
                let (task, active) = scope.into_parts();
                assert_eq!(active.process().pid, target);
                slot.apply_autoload_completion(&active, task, &target);
                assert!(task.interp.failed_autoload.is_none());
            })
            .expect("the Store remains coherent");
        assert!(driven.is_some());
        assert_eq!(
            scheduler
                .kernel
                .with_beam_task(&peer, |task| task.interp.failed_autoload.clone()),
            Some(Some(peer_marker)),
            "a completion keyed to the leased target cannot mutate a peer task"
        );
        assert!(
            scheduler
                .env
                .autoload
                .lock()
                .unwrap()
                .take_completion(&target)
                .is_none(),
            "the exact slot consumes its completion once"
        );
    }

    #[test]
    fn slot_end_registry_mirror_does_not_publish_a_later_staged_stub() {
        let mut scheduler = Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        );
        let candidate = prepared_fixture(&scheduler, "factorial").candidate;
        scheduler.register_module(Arc::clone(&candidate));

        let registry = scheduler.env.modules.read().unwrap().export_registry();
        let module = erly_symbols::Atom::from_utf8(b"mirror_staged_module").unwrap();
        let function = erly_symbols::Atom::from_utf8(b"mirror_staged_function").unwrap();
        registry.stage_etf_entries(&[(module.clone(), function.clone(), 7)]);

        scheduler.register_module_mirror(candidate);
        assert!(!registry.is_etf_entry_active(&module, &function, 7));

        let unrelated = prepared_fixture(&scheduler, "on_load_fail").candidate;
        scheduler.register_module(unrelated);
        assert!(registry.is_etf_entry_active(&module, &function, 7));
    }

    #[test]
    fn batch_and_atomic_publication_commit_one_aggregate_etf_flip() {
        let scheduler = Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        );
        let first = prepared_fixture(&scheduler, "factorial").candidate;
        let second = prepared_fixture(&scheduler, "on_load_fail").candidate;
        let modules = scheduler.env.modules.read().unwrap();
        let registry = modules.export_registry();
        let staged_module = erly_symbols::Atom::from_utf8(b"aggregate_staged_module").unwrap();
        let staged_function = erly_symbols::Atom::from_utf8(b"aggregate_staged_function").unwrap();
        registry.stage_etf_entries(&[(staged_module.clone(), staged_function.clone(), 0)]);

        modules.commit_etf_entries_for_modules([first.as_ref(), second.as_ref()]);

        assert!(registry.is_etf_entry_active(&staged_module, &staged_function, 0));
        for module in [first, second] {
            for (function, arity) in &module.metadata.exports {
                assert!(registry.is_etf_entry_active(module.name.atom(), function.atom(), *arity,));
            }
            for (import_module, function, arity) in &module.imports {
                assert!(registry.is_etf_entry_active(
                    import_module.atom(),
                    function.atom(),
                    *arity,
                ));
            }
        }
    }

    #[test]
    fn failed_on_load_leaves_callback_stub_staged_until_the_next_flip() {
        let mut scheduler = native_scheduler(dreamvm_bif_erlang::BifTable::new());
        let prepared = prepared_fixture(&scheduler, "on_load_fail");
        let module_name = prepared.candidate.name.clone();
        let module_atom = prepared.info.name.clone();
        let waiter = caller(&scheduler, 20);
        let flight = match scheduler
            .env
            .autoload
            .lock()
            .unwrap()
            .begin(&module_name, &waiter)
        {
            BeginFlight::Leader(flight) => flight,
            other => panic!("unexpected flight result: {other:?}"),
        };
        scheduler.install_prepared_autoload(module_name, flight, prepared);

        let registry = scheduler.env.modules.read().unwrap().export_registry();
        let staged_module = erly_symbols::Atom::from_utf8(b"failed_hook_module").unwrap();
        let staged_function = erly_symbols::Atom::from_utf8(b"failed_hook_function").unwrap();
        registry.stage_etf_entries(&[(staged_module.clone(), staged_function.clone(), 0)]);

        assert!(matches!(
            drive_autoload_completion(&mut scheduler, &waiter),
            AutoloadCompletion::Failed(_)
        ));
        assert_eq!(
            scheduler
                .env
                .code_server
                .lock()
                .unwrap()
                .committed_generation_snapshot(
                    &module_atom,
                    dreamvm_code_server::ModuleGeneration::Current,
                ),
            None,
            "a failed on_load transaction cannot mint a native generation seal",
        );
        assert!(!registry.is_etf_entry_active(&staged_module, &staged_function, 0));

        let unrelated = prepared_fixture(&scheduler, "factorial").candidate;
        scheduler.register_module(unrelated);
        assert!(registry.is_etf_entry_active(&staged_module, &staged_function, 0));
    }

    #[test]
    fn successful_on_load_promotes_callback_stub_in_its_commit() {
        let mut scheduler = native_scheduler(bif_table_with_persistent_term());
        let prepared = prepared_fixture(&scheduler, "on_load_ok");
        let module_name = prepared.candidate.name.clone();
        let module_atom = prepared.info.name.clone();
        let waiter = caller(&scheduler, 21);
        let flight = match scheduler
            .env
            .autoload
            .lock()
            .unwrap()
            .begin(&module_name, &waiter)
        {
            BeginFlight::Leader(flight) => flight,
            other => panic!("unexpected flight result: {other:?}"),
        };
        scheduler.install_prepared_autoload(module_name, flight, prepared);

        let registry = scheduler.env.modules.read().unwrap().export_registry();
        let staged_module = erly_symbols::Atom::from_utf8(b"successful_hook_module").unwrap();
        let staged_function = erly_symbols::Atom::from_utf8(b"successful_hook_function").unwrap();
        registry.stage_etf_entries(&[(staged_module.clone(), staged_function.clone(), 0)]);

        assert!(matches!(
            drive_autoload_completion(&mut scheduler, &waiter),
            AutoloadCompletion::Loaded
        ));
        assert!(registry.is_etf_entry_active(&staged_module, &staged_function, 0));
        assert_eq!(
            scheduler
                .env
                .code_server
                .lock()
                .unwrap()
                .committed_generation_snapshot(
                    &module_atom,
                    dreamvm_code_server::ModuleGeneration::Current,
                )
                .map(|snapshot| snapshot.state),
            Some(Some(
                dreamvm_code_server::CommittedGenerationLifecycle::Current,
            )),
            "the seal appears only after the successful hook publication",
        );
    }

    #[test]
    fn transitional_pending_candidate_is_a_loud_authority_conflict() {
        let mut scheduler = Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        );
        let module = scheduler.env.atom_table.intern("on_load_ok").unwrap();
        let waiter = caller(&scheduler, 2);
        let flight = match scheduler
            .env
            .autoload
            .lock()
            .unwrap()
            .begin(&module, &waiter)
        {
            BeginFlight::Leader(flight) => flight,
            other => panic!("unexpected flight result: {other:?}"),
        };
        let prepared = prepared_fixture(&scheduler, "on_load_ok");
        let _pending_token = scheduler
            .env
            .code_server
            .lock()
            .unwrap()
            .stage_module(Arc::clone(&prepared.candidate), prepared.info.clone(), None)
            .unwrap();

        scheduler.install_prepared_autoload(module, flight, prepared);

        assert!(matches!(
            scheduler
                .env
                .autoload
                .lock()
                .unwrap()
                .take_completion(&waiter),
            Some((_, AutoloadCompletion::Failed(detail)))
                if detail.contains("pending") || detail.contains("on_load")
        ));
    }

    #[test]
    fn dispatch_presence_does_not_bypass_an_uncommitted_module_nif_wrapper() {
        let mut scheduler = Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        );
        let (wrapper, _) = intercepted_wrapper_fixture(&scheduler, 1);
        let module = wrapper.name.clone();
        scheduler.register_module(wrapper);

        assert_eq!(
            scheduler
                .env
                .code_server
                .lock()
                .unwrap()
                .module_nif_interception_ready(module.atom()),
            Some(false)
        );
        assert!(matches!(
            scheduler.request_module_autoload(&module, &caller(&scheduler, 3)),
            AutoloadRequest::Parked
        ));
    }

    #[test]
    fn current_wrapper_without_a_native_binding_is_never_published_ready() {
        let mut scheduler = Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        );
        let (current, info) = intercepted_wrapper_fixture(&scheduler, 1);
        let module = current.name.clone();
        assert_eq!(
            scheduler
                .env
                .code_server
                .lock()
                .unwrap()
                .load_module(Arc::clone(&current), info),
            dreamvm_code_server::LoadResult::Loaded
        );

        let waiter = caller(&scheduler, 4);
        let flight = match scheduler
            .env
            .autoload
            .lock()
            .unwrap()
            .begin(&module, &waiter)
        {
            BeginFlight::Leader(flight) => flight,
            other => panic!("unexpected flight result: {other:?}"),
        };
        let (_, prepared_info) = intercepted_wrapper_fixture(&scheduler, 2);
        scheduler.install_prepared_autoload(
            module.clone(),
            flight,
            PreparedModule {
                candidate: current,
                info: prepared_info,
                source: None,
            },
        );

        assert!(!scheduler.env.modules.read().unwrap().contains(&module));
        assert!(matches!(
            scheduler
                .env
                .autoload
                .lock()
                .unwrap()
                .take_completion(&waiter),
            Some((_, AutoloadCompletion::Failed(detail)))
                if detail.contains("without a committed native binding")
        ));
        assert!(matches!(
            scheduler.ensure_module_loaded(&module),
            Err(detail) if detail.contains("without a committed native binding")
        ));
        assert!(!scheduler.env.modules.read().unwrap().contains(&module));
    }
}
