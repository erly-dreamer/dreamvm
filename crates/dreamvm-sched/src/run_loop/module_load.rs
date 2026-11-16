//! Scheduler-owned module loading and `on_load` execution.
//!
//! Interpreter module misses, host applies, and pending spawns use one VM-wide
//! transaction and the same ordinary hook coordinator.

use std::sync::Arc;
use std::task::Context;

use dreamvm_code_server::{CodePath, LoadedFilename};
#[cfg(test)]
use dreamvm_process::SpawnOpts;

#[cfg(test)]
use dreamvm_term::OwnedTerm;
use dreamvm_term::{AtomIndex, Pid as DreamPid};

use crate::Scheduler;
use crate::autoload::{
    AutoloadCompletion, AutoloadPrepared, BeginFlight, FlightId, ModuleLoadIntentId, PreparedModule,
};
use crate::code_service::AutoloadActivationAttempt;
use crate::io::{PendingHostApply, PendingModuleLoadOperation};

pub(super) enum AutoloadRequest {
    Ready,
    Parked,

    Failed(AutoloadFailure),
}

pub(super) enum SpawnIntentAutoload {
    Ready,
    Parked,
    Failed,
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

fn prepare_autoload_module(
    module: &AtomIndex,
    path: CodePath,
    _atom_table: Arc<dreamvm_atom_table::AtomTable>,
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
    let prepared =
        dreamvm_code_server::prepare_resolved_module(erl_atom, &resolved, bif_table.as_ref())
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

fn prepare_autoload_with_cache(
    module: &AtomIndex,
    path: CodePath,
    atom_table: Arc<dreamvm_atom_table::AtomTable>,
    bif_table: Arc<dreamvm_bif_erlang::BifTable>,
    cache: &Arc<crate::code_service::PreparedModuleCache>,
) -> Result<PreparedModule, AutoloadCompletion> {
    cache.maybe_prewarm_for_trigger(&path, module.atom(), &bif_table);
    let slot = cache.lookup_slot(&path, module.atom());
    if let Some(ready) = slot.as_ref().and_then(|slot| slot.ready()) {
        return Ok(ready.into_autoload());
    }
    let result = prepare_autoload_module(module, path, atom_table, bif_table);
    if let (Some(slot), Ok(prepared)) = (slot, &result)
        && let Some(candidate) =
            crate::code_service::PreparedCandidate::from_autoload(module.atom().clone(), prepared)
    {
        slot.retain_embedded(candidate);
    }
    result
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
        !self.io.module_load_intents.is_empty()
            || self
                .env
                .active_autoload_flights
                .load(std::sync::atomic::Ordering::Acquire)
                != 0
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
        if self.env.modules.contains(module) {
            return AutoloadRequest::Ready;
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
        };

        match self.submit_autoload_preparation(module.clone(), flight) {
            Ok(()) => AutoloadRequest::Parked,
            Err(failure) => {
                self.finish_autoload_flight_except(module, flight, failure.clone().into(), caller);
                AutoloadRequest::Failed(failure)
            }
        }
    }

    fn next_module_load_intent_id(&mut self) -> ModuleLoadIntentId {
        let sequence = self.io.next_module_load_intent;
        self.io.next_module_load_intent = sequence
            .checked_add(1)
            .expect("scheduler module-load intent identity space exhausted");
        ModuleLoadIntentId::new(self.id, sequence)
    }

    /// Park a non-process operation on the shared module flight while keeping
    /// its complete continuation in this scheduler's private slab.
    fn request_module_autoload_intent(
        &mut self,
        module: &AtomIndex,
        intent: ModuleLoadIntentId,
    ) -> AutoloadRequest {
        if self.env.modules.contains(module) {
            return AutoloadRequest::Ready;
        }

        let flight = match self
            .env
            .autoload
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .begin_intent(module, intent, &self.runtime_helper_pid)
        {
            BeginFlight::Leader(flight) => flight,
            BeginFlight::Waiting => return AutoloadRequest::Parked,
        };

        match self.submit_autoload_preparation(module.clone(), flight) {
            Ok(()) => AutoloadRequest::Parked,
            Err(failure) => {
                self.finish_autoload_flight(module, flight, failure.into());
                AutoloadRequest::Parked
            }
        }
    }

    /// Retain one host apply until its defining module reaches a load terminal.
    /// A returned operation won a publication race and can continue now.
    pub(super) fn park_host_apply_for_autoload(
        &mut self,
        module: &AtomIndex,
        operation: PendingHostApply,
    ) -> Option<PendingHostApply> {
        let intent = self.next_module_load_intent_id();
        assert!(
            self.io
                .module_load_intents
                .insert(intent, PendingModuleLoadOperation::HostApply(operation))
                .is_none(),
            "module-load intent identity is unique"
        );
        if matches!(
            self.request_module_autoload_intent(module, intent),
            AutoloadRequest::Ready
        ) {
            let operation = self
                .io
                .module_load_intents
                .remove(&intent)
                .expect("ready host apply remains in its scheduler slab");
            let PendingModuleLoadOperation::HostApply(operation) = operation else {
                unreachable!("host apply intent retains its typed operation")
            };
            return Some(operation);
        }
        None
    }

    pub(super) fn cancel_pending_eval_autoload(&mut self, alias: &dreamvm_term::Ref) {
        let intent = self.io.module_load_intents.iter().find_map(|(intent, operation)| {
            let PendingModuleLoadOperation::HostApply(operation) = operation else {
                return None;
            };
            let route = match operation {
                PendingHostApply::Mfa { route, .. } | PendingHostApply::Fun { route, .. } => route,
            };
            matches!(route, crate::io::ApplyResultRoute::EvalAlias { alias: pending } if pending == alias)
                .then_some(*intent)
        });
        let Some(intent) = intent else {
            return;
        };
        self.io.module_load_intents.remove(&intent);
        self.env
            .autoload
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .discard_intent(intent);
    }

    /// Join a Store-owned pending spawn to the shared load flight. The SpawnIntent
    /// itself never leaves ProcessKernel; this slab retains only its pid, module,
    /// and typed terminal classification.
    pub(super) fn poll_spawn_intent_autoload(
        &mut self,
        pid: &DreamPid,
        module: &AtomIndex,
    ) -> SpawnIntentAutoload {
        let key = pid
            .local_parts(self.kernel.state().identity_domain())
            .expect("a pending spawn intent belongs to this VM");
        if let Some(intent) = self.io.spawn_module_load_intents.get(&key).copied() {
            let Some(operation) = self.io.module_load_intents.get(&intent) else {
                panic!("spawn module-load index retains its operation");
            };
            let PendingModuleLoadOperation::SpawnIntent {
                pid: retained_pid,
                module: retained_module,
                completion,
            } = operation
            else {
                panic!("spawn module-load index names a spawn operation");
            };
            assert_eq!(retained_pid, pid);
            assert_eq!(retained_module, module);
            let Some(completion) = completion.as_ref() else {
                return SpawnIntentAutoload::Parked;
            };
            let outcome = match completion {
                AutoloadCompletion::Loaded => SpawnIntentAutoload::Ready,
                AutoloadCompletion::NoFile | AutoloadCompletion::Failed(_) => {
                    SpawnIntentAutoload::Failed
                }
            };
            self.io.spawn_module_load_intents.remove(&key);
            self.io.module_load_intents.remove(&intent);
            return outcome;
        }

        let intent = self.next_module_load_intent_id();
        assert!(
            self.io
                .module_load_intents
                .insert(
                    intent,
                    PendingModuleLoadOperation::SpawnIntent {
                        pid: pid.clone(),
                        module: module.clone(),
                        completion: None,
                    },
                )
                .is_none(),
            "module-load intent identity is unique"
        );
        assert!(
            self.io
                .spawn_module_load_intents
                .insert(key, intent)
                .is_none(),
            "one pending spawn owns one module-load intent"
        );
        if matches!(
            self.request_module_autoload_intent(module, intent),
            AutoloadRequest::Ready
        ) {
            self.io.spawn_module_load_intents.remove(&key);
            self.io.module_load_intents.remove(&intent);
            SpawnIntentAutoload::Ready
        } else {
            SpawnIntentAutoload::Parked
        }
    }

    fn drain_module_load_intent_completions(&mut self) {
        let intents = self
            .io
            .module_load_intents
            .keys()
            .copied()
            .filter(|intent| intent.owner() == self.id)
            .collect::<Vec<_>>();
        let mut host_applies = Vec::new();
        let mut dead_spawns = Vec::new();
        let mut ready_spawns = Vec::new();
        for intent in intents {
            let completion = self
                .env
                .autoload
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take_intent_completion(intent);
            let Some(completion) = completion else {
                continue;
            };
            let is_host_apply = matches!(
                self.io.module_load_intents.get(&intent),
                Some(PendingModuleLoadOperation::HostApply(_))
            );
            if is_host_apply {
                let operation = self
                    .io
                    .module_load_intents
                    .remove(&intent)
                    .expect("completed host apply remains indexed");
                let PendingModuleLoadOperation::HostApply(operation) = operation else {
                    unreachable!("matched host apply remains a host apply")
                };
                host_applies.push((operation, completion));
            } else {
                let operation = self
                    .io
                    .module_load_intents
                    .get_mut(&intent)
                    .expect("autoload completion retains its scheduler operation");
                match operation {
                    PendingModuleLoadOperation::HostApply(_) => unreachable!(),
                    PendingModuleLoadOperation::SpawnIntent {
                        pid,
                        completion: stored,
                        ..
                    } => {
                        assert!(stored.replace(completion).is_none());
                        if !self.kernel.resident_is_alive(pid) {
                            let key = pid
                                .local_parts(self.kernel.state().identity_domain())
                                .expect("a retained spawn intent belongs to this VM");
                            dead_spawns.push((intent, key));
                        } else {
                            ready_spawns.push(pid.clone());
                        }
                    }
                }
            }
        }
        for (intent, key) in dead_spawns {
            self.io.spawn_module_load_intents.remove(&key);
            self.io.module_load_intents.remove(&intent);
        }
        for pid in ready_spawns {
            self.kernel.publish_spawn_intent(&pid);
        }
        for (operation, completion) in host_applies {
            self.resume_host_apply_after_autoload(operation, completion);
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
        let cache = Arc::clone(
            &self
                .env
                .code_operations
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .prepared,
        );
        let accounting = Arc::clone(&self.env.vm_registries.blocking_pool);
        if let Some(ready) = accounting.run_tracked(|| cache.ready_embedded(&path, module.atom())) {
            self.io.autoload_tx.send(AutoloadPrepared {
                module,
                flight,
                result: Ok(ready.into_autoload()),
            });
            self.io.sched_inbox_notify.notify_one();
            return Ok(());
        }
        let atom_table = Arc::clone(&self.env.atom_table);
        let bif_table = Arc::clone(&self.env.bifs.bif_table);
        let tx = self.io.autoload_tx.clone();
        let notify = Arc::clone(&self.io.sched_inbox_notify);
        let allocation = self
            .env
            .vm_registries
            .memory_accounting
            .context(dreamvm_alloc::AllocationCategory::Code);
        let thread_module = module.clone();
        let work = move || {
            let _allocation = allocation.enter();
            let result = contain_preparation_panic(&thread_module, || {
                accounting.run_tracked(|| {
                    prepare_autoload_with_cache(&thread_module, path, atom_table, bif_table, &cache)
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
    #[inline]
    pub(super) fn drain_autoload_preparations(&mut self) {
        if self.io.autoload_rx.is_empty()
            && self.io.module_load_intents.is_empty()
            && self
                .env
                .active_autoload_flights
                .load(std::sync::atomic::Ordering::Acquire)
                == 0
        {
            return;
        }
        self.drain_autoload_preparations_slow();
    }

    #[cold]
    #[inline(never)]
    fn drain_autoload_preparations_slow(&mut self) {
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
        self.advance_autoload_activation_retries();
        self.advance_autoload_coordinator_admission();
        self.drain_module_load_intent_completions();
    }

    fn advance_autoload_activation_retries(&mut self) {
        let mut coordinator = self
            .env
            .autoload
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !coordinator.has_active_flights() {
            // The outer caller still drains admissions and completed intents.
            return;
        }
        let ready = {
            let mut context = Context::from_waker(&self.io.autoload_retry_waker);
            coordinator.poll_activation_retries(&mut context)
        };
        drop(coordinator);
        for (module, flight, prepared) in ready {
            self.install_prepared_autoload(module, flight, prepared);
        }
        let mut context = Context::from_waker(&self.io.autoload_retry_waker);
        let publications = self
            .env
            .autoload
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .poll_publication_retries(&mut context);
        for (module, flight) in publications {
            self.finish_autoload_coordinator(
                module.atom().clone(),
                flight,
                dreamvm_interp::OnLoadCoordinatorPhase::PublishReady,
            );
        }
    }

    fn advance_autoload_coordinator_admission(&mut self) {
        loop {
            let next = self
                .env
                .autoload
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .claim_coordinator_admission();
            let Some((module, flight)) = next else {
                return;
            };
            let destination = crate::task::OnLoadCoordinatorDestination::Autoload {
                module: module.atom().clone(),
                intent: flight,
            };
            if self
                .try_spawn_on_load_coordinator(module.atom().clone(), destination)
                .is_err()
            {
                self.env
                    .autoload
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .restore_coordinator_admission(&module, flight);
                return;
            }
        }
    }

    fn install_prepared_autoload(
        &mut self,
        module: AtomIndex,
        flight: FlightId,
        prepared: PreparedModule,
    ) {
        // Another scheduler may have completed the exact registry transaction
        // while this worker was lowering the same source. Execution readiness
        // is decided only by the postcommit ModuleRegistry snapshot, never by
        // CodeServer's source-generation state.
        if self.env.modules.contains(&module) {
            self.finish_autoload_flight(&module, flight, AutoloadCompletion::Loaded);
            return;
        }
        let admission = self
            .env
            .code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .try_code_permission(dreamvm_code_server::CodePermissionPurpose::Mutation);
        let permission = match admission {
            dreamvm_code_server::CodePermissionAdmission::Acquired(permission) => permission,
            dreamvm_code_server::CodePermissionAdmission::Busy(retry) => {
                let installed = self
                    .env
                    .autoload
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .install_activation_retry(&module, flight, Box::pin(retry.wait()), prepared);
                assert!(
                    installed,
                    "code permission retry retains its exact autoload source"
                );
                return;
            }
            dreamvm_code_server::CodePermissionAdmission::Closed => {
                self.finish_autoload_flight(
                    &module,
                    flight,
                    AutoloadCompletion::Failed("code server closed".to_owned()),
                );
                return;
            }
        };
        let PreparedModule {
            candidate,
            info,
            source,
        } = prepared;
        let staged = match self.activate_autoload_candidate(
            Arc::clone(&candidate),
            info.clone(),
            source.clone(),
        ) {
            AutoloadActivationAttempt::Staged(staged) => staged,
            AutoloadActivationAttempt::Retry(retry) => {
                let installed = self
                    .env
                    .autoload
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .install_activation_retry(
                        &module,
                        flight,
                        retry,
                        PreparedModule {
                            candidate,
                            info,
                            source,
                        },
                    );
                assert!(
                    installed,
                    "autoload activation retry retains its exact flight"
                );
                return;
            }
            AutoloadActivationAttempt::Rejected(error) => {
                self.finish_autoload_flight(&module, flight, AutoloadCompletion::Failed(error));
                return;
            }
        };
        if !staged.has_on_load {
            let completion = match self.commit_autoload_staged_candidate(&permission, staged) {
                Ok(()) => AutoloadCompletion::Loaded,
                Err(error) => AutoloadCompletion::Failed(error),
            };
            self.finish_autoload_flight(&module, flight, completion);
            return;
        }
        let token = staged.token;
        drop(permission);
        let installed = self
            .env
            .autoload
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .install_coordinator(&module, flight, token);
        assert!(
            installed,
            "autoload on-load staging retains its exact flight"
        );
        self.advance_autoload_coordinator_admission();
    }

    fn finish_autoload_flight(
        &mut self,
        module: &AtomIndex,
        flight: FlightId,
        completion: AutoloadCompletion,
    ) {
        let wakes = self
            .env
            .autoload
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .complete(module, flight, completion);
        for waiter in wakes.processes {
            self.wake_autoload_waiter(waiter);
        }
        for owner in wakes.intent_owners {
            self.wake_autoload_waiter(owner);
        }
    }

    fn finish_autoload_flight_except(
        &mut self,
        module: &AtomIndex,
        flight: FlightId,
        completion: AutoloadCompletion,
        excluded: &DreamPid,
    ) {
        let wakes = self
            .env
            .autoload
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .complete_except(module, flight, completion, Some(excluded));
        for waiter in wakes.processes {
            self.wake_autoload_waiter(waiter);
        }
        for owner in wakes.intent_owners {
            self.wake_autoload_waiter(owner);
        }
    }

    fn wake_autoload_waiter(&mut self, waiter: DreamPid) {
        {
            let _ = self.kernel.publish_selected_autoload_ready(&waiter);
        }
    }

    pub(crate) fn finish_autoload_coordinator(
        &mut self,
        module: erly_symbols::Atom,
        flight: FlightId,
        phase: dreamvm_interp::OnLoadCoordinatorPhase,
    ) {
        let module_index = self
            .env
            .atom_table
            .existing(module.as_str())
            .expect("an autoload coordinator module belongs to the VM atom table");
        if !self
            .env
            .autoload
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .accepts_coordinator_terminal(&module_index, flight)
        {
            return;
        }
        let completion = match phase {
            dreamvm_interp::OnLoadCoordinatorPhase::PublishReady => {
                let admission = self
                    .env
                    .code_server
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .try_code_permission(dreamvm_code_server::CodePermissionPurpose::Mutation);
                let permission = match admission {
                    dreamvm_code_server::CodePermissionAdmission::Acquired(permission) => {
                        permission
                    }
                    dreamvm_code_server::CodePermissionAdmission::Busy(retry) => {
                        self.env
                            .autoload
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .install_publication_retry(
                                &module_index,
                                flight,
                                Box::pin(retry.wait()),
                            );
                        return;
                    }
                    dreamvm_code_server::CodePermissionAdmission::Closed => {
                        self.finish_autoload_flight(
                            &module_index,
                            flight,
                            AutoloadCompletion::Failed("code server closed".to_owned()),
                        );
                        return;
                    }
                };
                let token = self
                    .env
                    .autoload
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take_coordinator_candidate(&module_index, flight);
                let Some(token) = token else {
                    if let Err(incident) = permission.release() {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    return;
                };
                let publication =
                    self.publish_on_load_candidate(&permission, module.clone(), Some(token));
                if let Err(incident) = permission.release() {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                match publication {
                    Ok(result) if crate::code_service::code_value_is_true(&result) => {
                        AutoloadCompletion::Loaded
                    }
                    Ok(result) => AutoloadCompletion::Failed(format!(
                        "on_load publication returned {result:?}"
                    )),
                    Err(error) => {
                        AutoloadCompletion::Failed(format!("on_load publication failed: {error:?}"))
                    }
                }
            }
            dreamvm_interp::OnLoadCoordinatorPhase::PurgingFailed
            | dreamvm_interp::OnLoadCoordinatorPhase::FailedTerminal => {
                AutoloadCompletion::Failed("on_load failed".to_owned())
            }
            dreamvm_interp::OnLoadCoordinatorPhase::CallingHook => {
                AutoloadCompletion::Failed("on_load coordinator stopped".to_owned())
            }
        };
        self.finish_autoload_flight(&module_index, flight, completion);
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
            verified_against: dreamvm_code_server::nif_interception::VerifiedAgainst {
                provenance: "scheduler uncommitted wrapper test",
                version: "0.0.0",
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
        .expect("qualified test VM clock")
    }

    pub(super) fn prepared_fixture(scheduler: &Scheduler, name: &str) -> PreparedModule {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
            .expect("parse fixture");
        let info = repr.loaded_info();
        let candidate = dreamvm_ir::lower(&repr, scheduler.env.bifs.bif_table.as_ref())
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
        table.extend_entries(dreamvm_persistent_term::BIF_REGISTRY.iter().copied());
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
        md5_byte: u8,
    ) -> (
        Arc<dreamvm_ir::DreamModule>,
        dreamvm_loader::LoadedModuleInfo,
    ) {
        let mut module = crate::portable_return_test_module(INTERCEPTED_WRAPPER);
        module.metadata.md5 = [md5_byte; 16];
        let module = Arc::new(module);
        let info = dreamvm_loader::LoadedModuleInfo {
            name: erly_symbols::Atom::from_utf8(INTERCEPTED_WRAPPER.as_bytes()).unwrap(),
            md5: [md5_byte; 16],
            on_load: None,
        };
        (module, info)
    }

    #[test]
    fn prewarm_sibling_autoload_reuses_ir_and_defers_live_atom_admission() {
        use std::io::Write;
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for name in ["factorial", "compressed_loader"] {
            writer
                .start_file(
                    format!("lib/demo/ebin/{name}.beam"),
                    zip::write::FileOptions::default(),
                )
                .unwrap();
            writer
                .write_all(dreamvm_test_fixtures::fixture_bytes(name))
                .unwrap();
        }
        let root = "/__dream_autoload_warm__";
        let archive = dreamvm_code_server::EmbeddedArchive::from_zip_bytes(
            writer.finish().unwrap().into_inner(),
            root,
        );
        let mut path = CodePath::from_dirs([std::path::Path::new(root).join("lib/demo/ebin")]);
        path.add_embedded_archive(archive);
        let cache = Arc::new(crate::code_service::PreparedModuleCache::default());
        let atoms = Arc::new(dreamvm_atom_table::AtomTable::default());
        let demand = atoms.intern("factorial").unwrap();
        let sibling = atoms.intern("compressed_loader").unwrap();
        let before = atoms.len();
        let bifs = Arc::new(dreamvm_bif_erlang::BifTable::new());
        prepare_autoload_with_cache(
            &demand,
            path.clone(),
            Arc::clone(&atoms),
            Arc::clone(&bifs),
            &cache,
        )
        .unwrap_or_else(|_| panic!("real demand fixture prepares"));
        cache.assert_no_prewarm_for_test();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let ready = loop {
            // Reoffer if another VM temporarily owns the global worker cap.
            cache.prewarm_modules(&path, &["compressed_loader"], &bifs);
            if let Some(ready) = cache.ready_embedded(&path, sibling.atom()) {
                break ready;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "sibling preparation completes"
            );
            std::thread::yield_now();
        }
        .into_autoload();
        let loaded = prepare_autoload_with_cache(&sibling, path, Arc::clone(&atoms), bifs, &cache)
            .unwrap_or_else(|_| panic!("warmed real fixture prepares"));
        assert!(Arc::ptr_eq(&ready.candidate, &loaded.candidate));
        assert_eq!(atoms.len(), before);
        let server =
            dreamvm_code_server::CodeServer::new(dreamvm_term::VmIdentityDomain::new(), atoms);
        assert!(!server.is_loaded(demand.atom()));
        assert!(!server.is_loaded(sibling.atom()));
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
    fn preparation_joins_a_generation_committed_while_worker_was_running() {
        let mut scheduler = Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        )
        .expect("qualified test VM clock");
        let module = scheduler.env.atom_table.intern("factorial").unwrap();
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
        let prepared = prepared_fixture(&scheduler, "factorial");
        let published = scheduler
            .activate_portable_module(Arc::clone(&prepared.candidate))
            .expect("the competing loader publishes one exact dispatch owner");

        scheduler.install_prepared_autoload(module.clone(), flight, prepared);

        let observed = scheduler
            .env
            .modules
            .acquire_current_dispatch(&module)
            .expect("late preparation joins the published dispatch owner");
        assert!(Arc::ptr_eq(&observed, &published));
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
        )
        .expect("qualified test VM clock");
        let module = scheduler
            .activate_portable_module(prepared_fixture(&scheduler, "factorial").candidate)
            .expect("the fixture publishes one exact dispatch owner");
        let function = scheduler.env.atom_table.intern("fact").unwrap();
        let spawn = |scheduler: &mut Scheduler| {
            scheduler.spawn_activated_module(
                Arc::clone(&module),
                crate::EntryPoint {
                    function: function.clone(),
                    args: vec![OwnedTerm::portable_small(1).expect("portable fixture argument")],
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
        assert_eq!(wake.processes, vec![target.clone()]);
        assert!(wake.intent_owners.is_empty());

        let query_environment = Arc::clone(&scheduler.env);
        let (kernel, mut slot) = scheduler.split_beam_slot_driver();
        let driven = kernel
            .drive_next_beam(
                query_environment
                    .vm_registries
                    .online_schedulers
                    .load(std::sync::atomic::Ordering::Relaxed)
                    .max(1),
                &query_environment.dist_buf_busy_limit,
                |scope| {
                    let (task, _heap_scope, active, _) = scope.into_parts();
                    assert_eq!(active.process().pid, target);
                    slot.apply_autoload_completion(&active, task, &target);
                    assert!(task.interp.failed_autoload.is_none());
                },
            )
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
    fn batch_and_atomic_publication_commit_one_aggregate_etf_flip() {
        let scheduler = Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        )
        .expect("qualified test VM clock");
        let first = prepared_fixture(&scheduler, "factorial").candidate;
        let second = prepared_fixture(&scheduler, "on_load_fail").candidate;
        let registry = scheduler.env.modules.export_lookup();
        let staged_module = erly_symbols::Atom::from_utf8(b"aggregate_staged_module").unwrap();
        let staged_function = erly_symbols::Atom::from_utf8(b"aggregate_staged_function").unwrap();
        registry.stage_etf_export_entries(&[(staged_module.clone(), staged_function.clone(), 0)]);

        let mut entries = Vec::new();
        for module in [first.as_ref(), second.as_ref()] {
            let module_name = module.module_name().clone();
            entries.extend(module.metadata.exports.iter().map(|(function, arity)| {
                (
                    module_name.clone(),
                    module
                        .atom(*function)
                        .expect("an export belongs to its module atom image")
                        .clone(),
                    *arity,
                )
            }));
            entries.extend(
                module
                    .imports
                    .iter()
                    .map(|(import_module, function, arity)| {
                        (
                            module
                                .atom(*import_module)
                                .expect("an import module belongs to its module atom image")
                                .clone(),
                            module
                                .atom(*function)
                                .expect("an import function belongs to its module atom image")
                                .clone(),
                            *arity,
                        )
                    }),
            );
        }
        registry.commit_etf_export_entries(&entries);

        assert!(registry.is_etf_export_entry_active(&staged_module, &staged_function, 0));
        for module in [first, second] {
            for (function, arity) in &module.metadata.exports {
                assert!(
                    registry.is_etf_export_entry_active(
                        module.module_name(),
                        module
                            .atom(*function)
                            .expect("an export belongs to its module atom image"),
                        *arity,
                    )
                );
            }
            for (import_module, function, arity) in &module.imports {
                assert!(
                    registry.is_etf_export_entry_active(
                        module
                            .atom(*import_module)
                            .expect("an import module belongs to its module atom image"),
                        module
                            .atom(*function)
                            .expect("an import function belongs to its module atom image"),
                        *arity,
                    )
                );
            }
        }
    }

    #[test]
    fn failed_on_load_leaves_callback_stub_staged_until_the_next_flip() {
        let mut scheduler = native_scheduler(dreamvm_bif_erlang::BifTable::new());
        let prepared = prepared_fixture(&scheduler, "on_load_fail");
        let module_name = scheduler
            .env
            .atom_table
            .intern(prepared.info.name.as_str())
            .expect("fixture module atom belongs to the scheduler VM");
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

        let registry = scheduler.env.modules.export_lookup();
        let staged_module = erly_symbols::Atom::from_utf8(b"failed_hook_module").unwrap();
        let staged_function = erly_symbols::Atom::from_utf8(b"failed_hook_function").unwrap();
        registry.stage_etf_export_entries(&[(staged_module.clone(), staged_function.clone(), 0)]);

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
        assert!(!registry.is_etf_export_entry_active(&staged_module, &staged_function, 0));

        let unrelated = prepared_fixture(&scheduler, "factorial").candidate;
        let unrelated = match Arc::try_unwrap(unrelated) {
            Ok(unrelated) => unrelated,
            Err(_) => panic!("the unrelated fixture has one portable owner"),
        };
        scheduler
            .activate_portable_module(Arc::new(unrelated))
            .expect("the unrelated fixture publishes atomically");
        assert!(registry.is_etf_export_entry_active(&staged_module, &staged_function, 0));
    }

    #[test]
    fn successful_on_load_promotes_callback_stub_in_its_commit() {
        let mut scheduler = native_scheduler(bif_table_with_persistent_term());
        let prepared = prepared_fixture(&scheduler, "on_load_ok");
        let module_name = scheduler
            .env
            .atom_table
            .intern(prepared.info.name.as_str())
            .expect("fixture module atom belongs to the scheduler VM");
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

        let registry = scheduler.env.modules.export_lookup();
        let staged_module = erly_symbols::Atom::from_utf8(b"successful_hook_module").unwrap();
        let staged_function = erly_symbols::Atom::from_utf8(b"successful_hook_function").unwrap();
        registry.stage_etf_export_entries(&[(staged_module.clone(), staged_function.clone(), 0)]);

        assert!(matches!(
            drive_autoload_completion(&mut scheduler, &waiter),
            AutoloadCompletion::Loaded
        ));
        assert!(registry.is_etf_export_entry_active(&staged_module, &staged_function, 0));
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
        )
        .expect("qualified test VM clock");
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
        let AutoloadActivationAttempt::Staged(_pending) = scheduler.activate_autoload_candidate(
            Arc::clone(&prepared.candidate),
            prepared.info.clone(),
            None,
        ) else {
            panic!("the exact pending fixture activation must stage");
        };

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
    fn loaded_wrapper_dispatch_does_not_activate_its_native_binding() {
        let mut scheduler = Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        )
        .expect("qualified test VM clock");
        let (wrapper, _) = intercepted_wrapper_fixture(1);
        let module = scheduler
            .env
            .atom_table
            .intern(wrapper.module_name().as_str())
            .expect("wrapper module atom belongs to the scheduler VM");
        let wrapper = match Arc::try_unwrap(wrapper) {
            Ok(wrapper) => wrapper,
            Err(_) => panic!("the wrapper fixture has one portable owner"),
        };
        let wrapper = scheduler.activate_test_module_unpublished(wrapper);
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
            AutoloadRequest::Ready
        ));
    }

    #[test]
    fn current_wrapper_without_a_native_binding_is_published_as_bytecode() {
        let mut scheduler = Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        )
        .expect("qualified test VM clock");
        let (current, info) = intercepted_wrapper_fixture(1);
        let module = scheduler
            .env
            .atom_table
            .intern(info.name.as_str())
            .expect("wrapper module atom belongs to the scheduler VM");
        let AutoloadActivationAttempt::Staged(staged) =
            scheduler.activate_autoload_candidate(Arc::clone(&current), info, None)
        else {
            panic!("the exact wrapper activation must stage");
        };
        let mut current_token = Some(staged.token);
        let permission = match scheduler
            .env
            .code_server
            .lock()
            .unwrap()
            .try_code_permission(dreamvm_code_server::CodePermissionPurpose::Mutation)
        {
            dreamvm_code_server::CodePermissionAdmission::Acquired(permission) => permission,
            _ => panic!("fixture mutation permission is available"),
        };
        assert_eq!(
            scheduler
                .env
                .code_server
                .lock()
                .unwrap()
                .commit_staged_module(&permission, &mut current_token)
                .expect("wrapper generation publishes"),
            dreamvm_code_server::LoadResult::Loaded
        );

        permission
            .release()
            .expect("fixture permission releases outside the registry guard");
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
        let (_, prepared_info) = intercepted_wrapper_fixture(2);
        scheduler.install_prepared_autoload(
            module.clone(),
            flight,
            PreparedModule {
                candidate: current,
                info: prepared_info,
                source: None,
            },
        );

        assert!(scheduler.env.modules.contains(&module));
        assert!(matches!(
            scheduler
                .env
                .autoload
                .lock()
                .unwrap()
                .take_completion(&waiter),
            Some((_, AutoloadCompletion::Loaded))
        ));
        assert!(scheduler.env.modules.contains(&module));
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
            scheduler.request_module_autoload(&module, &waiter),
            AutoloadRequest::Ready
        ));
    }
}

#[cfg(all(test, target_os = "linux", not(loom)))]
#[path = "autoload_retry_perf.rs"]
mod retry_perf;
