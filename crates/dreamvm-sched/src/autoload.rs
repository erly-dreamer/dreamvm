//! VM-wide coordination for scheduler-triggered module loads.
//!
//! The coordinator owns only transaction identity and parked callers. It is
//! never held while reading code, parsing or lowering a module, running an
//! `on_load` hook, or taking the code-server and dispatch locks.

use std::collections::HashMap;
use std::sync::Arc;

use dreamvm_code_server::LoadedFilename;
use dreamvm_ir::DreamModule;
use dreamvm_loader::LoadedModuleInfo;
use dreamvm_term::{AtomIndex, Pid as DreamPid, VmIdentityDomain};

use crate::SchedulerId;

type LocalPidKey = (u32, u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FlightId(u64);

/// Opaque identity for one scheduler-owned operation waiting on a module
/// flight. The operation itself remains in that scheduler's private slab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ModuleLoadIntentId {
    owner: SchedulerId,
    sequence: u64,
}

impl ModuleLoadIntentId {
    pub(crate) fn new(owner: SchedulerId, sequence: u64) -> Self {
        Self { owner, sequence }
    }

    pub(crate) fn owner(self) -> SchedulerId {
        self.owner
    }
}

#[derive(Debug)]
pub(crate) enum BeginFlight {
    Leader(FlightId),
    Waiting,
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    CompletionPending,
}

#[derive(Debug, Clone)]
pub(crate) enum AutoloadCompletion {
    Loaded,
    /// Every code-path source was read successfully and the module was absent.
    NoFile,
    Failed(String),
}

/// Code-path and lowering work returned to the owning scheduler thread.
pub(crate) struct PreparedModule {
    pub(crate) candidate: Arc<DreamModule>,
    pub(crate) info: LoadedModuleInfo,
    pub(crate) source: Option<LoadedFilename>,
}

/// Typed completion from an off-scheduler module-preparation worker.
pub(crate) struct AutoloadPrepared {
    pub(crate) module: AtomIndex,
    pub(crate) flight: FlightId,
    pub(crate) result: Result<PreparedModule, AutoloadCompletion>,
}

enum FlightPhase {
    Loading,
    ActivationRetry {
        retry: crate::code_service::ModuleActivationRetryFuture,
        prepared: PreparedModule,
    },
    CoordinatorAdmission,
    CoordinatorRunning,
}

struct Flight {
    id: FlightId,
    waiters: HashMap<LocalPidKey, DreamPid>,
    intent_waiters: HashMap<ModuleLoadIntentId, DreamPid>,
    phase: FlightPhase,
}

pub(crate) struct AutoloadWakeBatch {
    pub(crate) processes: Vec<DreamPid>,
    pub(crate) intent_owners: Vec<DreamPid>,
}

/// One single-flight table for every scheduler belonging to a VM.
pub(crate) struct AutoloadCoordinator {
    identity_domain: VmIdentityDomain,
    next_flight: u64,
    flights: HashMap<AtomIndex, Flight>,
    waiter_flights: HashMap<LocalPidKey, AtomIndex>,
    completions: HashMap<LocalPidKey, (AtomIndex, AutoloadCompletion)>,
    intent_flights: HashMap<ModuleLoadIntentId, AtomIndex>,
    intent_completions: HashMap<ModuleLoadIntentId, AutoloadCompletion>,
}

impl AutoloadCoordinator {
    pub(crate) fn new(identity_domain: VmIdentityDomain) -> Self {
        Self {
            identity_domain,
            next_flight: 1,
            flights: HashMap::new(),
            waiter_flights: HashMap::new(),
            completions: HashMap::new(),
            intent_flights: HashMap::new(),
            intent_completions: HashMap::new(),
        }
    }

    fn pid_key(&self, pid: &DreamPid) -> LocalPidKey {
        pid.local_parts(&self.identity_domain)
            .expect("an autoload participant belongs to this VM")
    }

    /// Start a load, join the existing load, or observe a retained completion.
    ///
    /// The default higher-order retry may re-enter after a generic wake raced
    /// its completion. `CompletionPending` never consumes that terminal; slot
    /// entry remains its sole consumer and cannot start a duplicate flight.
    pub(crate) fn begin(&mut self, module: &AtomIndex, caller: &DreamPid) -> BeginFlight {
        let caller_key = self.pid_key(caller);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        if let Some((completed_module, _)) = self.completions.get(&caller_key) {
            assert_eq!(
                completed_module, module,
                "an autoload completion belongs to the caller's exact module"
            );
            return BeginFlight::CompletionPending;
        }
        if let Some(flight) = self.flights.get_mut(module) {
            let inserted = flight.waiters.insert(caller_key, caller.clone()).is_none();
            if let Some(existing) = self.waiter_flights.insert(caller_key, module.clone()) {
                assert_eq!(
                    existing, *module,
                    "an autoload waiter cannot await two module flights"
                );
                assert!(!inserted, "autoload waiter index out of sync");
            } else {
                assert!(inserted, "autoload waiter index out of sync");
            }
            return BeginFlight::Waiting;
        }

        assert!(
            !self.waiter_flights.contains_key(&caller_key),
            "an autoload waiter cannot await two module flights"
        );

        let id = FlightId(self.next_flight);
        self.next_flight = self
            .next_flight
            .checked_add(1)
            .expect("autoload flight identity space exhausted");
        self.flights.insert(
            module.clone(),
            Flight {
                id,
                waiters: HashMap::from([(caller_key, caller.clone())]),
                intent_waiters: HashMap::new(),
                phase: FlightPhase::Loading,
            },
        );
        self.waiter_flights.insert(caller_key, module.clone());
        BeginFlight::Leader(id)
    }

    /// Join a scheduler-owned operation to the exact module flight without
    /// moving its payload or reply route into VM-wide coordination.
    pub(crate) fn begin_intent(
        &mut self,
        module: &AtomIndex,
        intent: ModuleLoadIntentId,
        owner_wake: &DreamPid,
    ) -> BeginFlight {
        assert!(
            !self.intent_flights.contains_key(&intent),
            "a scheduler module-load intent cannot await two flights"
        );
        if let Some(flight) = self.flights.get_mut(module) {
            assert!(
                flight
                    .intent_waiters
                    .insert(intent, owner_wake.clone())
                    .is_none(),
                "module-load intent identity is unique"
            );
            self.intent_flights.insert(intent, module.clone());
            return BeginFlight::Waiting;
        }

        let id = FlightId(self.next_flight);
        self.next_flight = self
            .next_flight
            .checked_add(1)
            .expect("autoload flight identity space exhausted");
        self.flights.insert(
            module.clone(),
            Flight {
                id,
                waiters: HashMap::new(),
                intent_waiters: HashMap::from([(intent, owner_wake.clone())]),
                phase: FlightPhase::Loading,
            },
        );
        self.intent_flights.insert(intent, module.clone());
        BeginFlight::Leader(id)
    }

    /// Mark an exact flight as owned by its typed ordinary-process coordinator.
    pub(crate) fn install_coordinator(&mut self, module: &AtomIndex, flight_id: FlightId) -> bool {
        let Some(flight) = self.flights.get_mut(module) else {
            return false;
        };
        if flight.id != flight_id || !matches!(flight.phase, FlightPhase::Loading) {
            return false;
        }
        flight.phase = FlightPhase::CoordinatorAdmission;
        true
    }

    pub(crate) fn claim_coordinator_admission(&mut self) -> Option<(AtomIndex, FlightId)> {
        let (module, flight) = self
            .flights
            .iter_mut()
            .find(|(_, flight)| matches!(flight.phase, FlightPhase::CoordinatorAdmission))?;
        flight.phase = FlightPhase::CoordinatorRunning;
        Some((module.clone(), flight.id))
    }

    pub(crate) fn restore_coordinator_admission(
        &mut self,
        module: &AtomIndex,
        flight_id: FlightId,
    ) {
        let Some(flight) = self.flights.get_mut(module) else {
            return;
        };
        if flight.id == flight_id && matches!(flight.phase, FlightPhase::CoordinatorRunning) {
            flight.phase = FlightPhase::CoordinatorAdmission;
        }
    }

    pub(crate) fn install_activation_retry(
        &mut self,
        module: &AtomIndex,
        flight_id: FlightId,
        retry: crate::code_service::ModuleActivationRetryFuture,
        prepared: PreparedModule,
    ) -> bool {
        let Some(flight) = self.flights.get_mut(module) else {
            return false;
        };
        if flight.id != flight_id || !matches!(flight.phase, FlightPhase::Loading) {
            return false;
        }
        flight.phase = FlightPhase::ActivationRetry { retry, prepared };
        true
    }

    pub(crate) fn poll_activation_retries(
        &mut self,
        context: &mut std::task::Context<'_>,
    ) -> Vec<(AtomIndex, FlightId, PreparedModule)> {
        let ready = self
            .flights
            .iter_mut()
            .filter_map(|(module, flight)| match &mut flight.phase {
                FlightPhase::ActivationRetry { retry, .. } => retry
                    .as_mut()
                    .poll(context)
                    .is_ready()
                    .then(|| module.clone()),
                FlightPhase::Loading
                | FlightPhase::CoordinatorAdmission
                | FlightPhase::CoordinatorRunning => None,
            })
            .collect::<Vec<_>>();
        let mut prepared = Vec::with_capacity(ready.len());
        for module in ready {
            let flight = self
                .flights
                .get_mut(&module)
                .expect("ready autoload retry flight remains indexed");
            let phase = std::mem::replace(&mut flight.phase, FlightPhase::Loading);
            let FlightPhase::ActivationRetry {
                prepared: candidate,
                ..
            } = phase
            else {
                unreachable!("ready activation retry retains its prepared candidate")
            };
            prepared.push((module, flight.id, candidate));
        }
        prepared
    }

    /// Whether an off-thread preparation still belongs to the active flight.
    pub(crate) fn accepts_preparation(&self, module: &AtomIndex, flight_id: FlightId) -> bool {
        matches!(
            self.flights.get(module),
            Some(Flight {
                id,
                phase: FlightPhase::Loading,
                ..
            }) if *id == flight_id
        )
    }

    pub(crate) fn has_active_flights(&self) -> bool {
        !self.flights.is_empty()
    }

    /// Finish the exact flight and make its result available before waking callers.
    pub(crate) fn complete(
        &mut self,
        module: &AtomIndex,
        flight_id: FlightId,
        result: AutoloadCompletion,
    ) -> AutoloadWakeBatch {
        self.complete_except(module, flight_id, result, None)
    }

    /// Finish a flight without delivering twice to a caller that handles the
    /// failure synchronously. Other schedulers may already have joined, so
    /// their completions and wakes are still produced.
    pub(crate) fn complete_except(
        &mut self,
        module: &AtomIndex,
        flight_id: FlightId,
        result: AutoloadCompletion,
        excluded: Option<&DreamPid>,
    ) -> AutoloadWakeBatch {
        let Some(flight) = self.flights.get(module) else {
            return AutoloadWakeBatch {
                processes: Vec::new(),
                intent_owners: Vec::new(),
            };
        };
        if flight.id != flight_id {
            return AutoloadWakeBatch {
                processes: Vec::new(),
                intent_owners: Vec::new(),
            };
        }
        let flight = self
            .flights
            .remove(module)
            .expect("flight was just matched");
        let mut process_wakes = Vec::with_capacity(flight.waiters.len());
        for (waiter_key, waiter) in flight.waiters {
            let indexed_module = self.waiter_flights.remove(&waiter_key);
            assert_eq!(indexed_module.as_ref(), Some(module));
            if excluded == Some(&waiter) {
                continue;
            }
            self.completions
                .insert(waiter_key, (module.clone(), result.clone()));
            process_wakes.push(waiter);
        }
        let mut intent_wakes = Vec::with_capacity(flight.intent_waiters.len());
        for (intent, owner_wake) in flight.intent_waiters {
            let indexed_module = self.intent_flights.remove(&intent);
            assert_eq!(indexed_module.as_ref(), Some(module));
            self.intent_completions.insert(intent, result.clone());
            intent_wakes.push(owner_wake);
        }
        AutoloadWakeBatch {
            processes: process_wakes,
            intent_owners: intent_wakes,
        }
    }

    pub(crate) fn take_completion(
        &mut self,
        pid: &DreamPid,
    ) -> Option<(AtomIndex, AutoloadCompletion)> {
        let key = self.pid_key(pid);
        self.completions.remove(&key)
    }

    pub(crate) fn take_intent_completion(
        &mut self,
        intent: ModuleLoadIntentId,
    ) -> Option<AutoloadCompletion> {
        self.intent_completions.remove(&intent)
    }

    /// Remove one abandoned scheduler operation while leaving the module
    /// transaction itself responsible for reaching its publication or purge
    /// terminal.
    pub(crate) fn discard_intent(&mut self, intent: ModuleLoadIntentId) {
        self.intent_completions.remove(&intent);
        if let Some(module) = self.intent_flights.remove(&intent) {
            let flight = self
                .flights
                .get_mut(&module)
                .expect("indexed autoload intent flight must exist");
            assert!(
                flight.intent_waiters.remove(&intent).is_some(),
                "autoload intent waiter index out of sync"
            );
        }
    }

    /// Remove a process that exited while waiting.
    pub(crate) fn discard_waiter(&mut self, pid: &DreamPid) {
        let key = self.pid_key(pid);
        self.completions.remove(&key);
        if let Some(module) = self.waiter_flights.remove(&key) {
            let flight = self
                .flights
                .get_mut(&module)
                .expect("indexed autoload flight must exist");
            assert!(
                flight.waiters.remove(&key).is_some(),
                "autoload waiter index out of sync"
            );
        }
    }

    /// Retire only one exact process/module waiter relationship.
    ///
    /// A higher-order callback can resolve because another owner published the
    /// module before its own flight completed. The callback must yield and
    /// remove that old membership before it may request another module. A
    /// mismatched module is an ownership invariant violation, not permission
    /// to discard an unrelated flight.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn discard_waiter_exact(&mut self, pid: &DreamPid, module: &AtomIndex) {
        let key = self.pid_key(pid);
        if let Some((completed_module, _)) = self.completions.remove(&key) {
            assert_eq!(
                completed_module, *module,
                "an autoload completion belongs to the caller's exact module"
            );
        }
        if let Some(indexed_module) = self.waiter_flights.remove(&key) {
            assert_eq!(
                indexed_module, *module,
                "an autoload waiter belongs to the caller's exact module"
            );
            let flight = self
                .flights
                .get_mut(module)
                .expect("indexed autoload waiter flight must exist");
            assert!(
                flight.waiters.remove(&key).is_some(),
                "autoload waiter index out of sync"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use erly_symbols::Atom;

    fn module(name: &str) -> AtomIndex {
        AtomIndex::pack(Atom::from_utf8(name.as_bytes()).expect("test atom"), 1, 0)
    }

    fn domain() -> &'static dreamvm_term::VmIdentityDomain {
        static DOMAIN: std::sync::OnceLock<dreamvm_term::VmIdentityDomain> =
            std::sync::OnceLock::new();
        DOMAIN.get_or_init(dreamvm_term::VmIdentityDomain::new)
    }

    fn pid(id: u32) -> DreamPid {
        domain().mint_pid(id, 0).expect("test pid")
    }

    fn coordinator() -> AutoloadCoordinator {
        AutoloadCoordinator::new(domain().clone())
    }

    #[test]
    fn one_leader_and_many_waiters_share_a_flight() {
        let mut coordinator = coordinator();
        let module = module("shared");
        let leader = pid(1);
        let flight = match coordinator.begin(&module, &leader) {
            BeginFlight::Leader(flight) => flight,
            other => panic!("unexpected first result: {other:?}"),
        };
        for id in 2..20 {
            assert!(matches!(
                coordinator.begin(&module, &pid(id)),
                BeginFlight::Waiting
            ));
        }
        let waiters = coordinator.complete(&module, flight, AutoloadCompletion::Loaded);
        assert_eq!(waiters.processes.len(), 19);
        assert!(waiters.intent_owners.is_empty());
        assert!(coordinator.waiter_flights.is_empty());
        for waiter in waiters.processes {
            assert!(matches!(
                coordinator.take_completion(&waiter),
                Some((_, AutoloadCompletion::Loaded))
            ));
        }
    }

    #[test]
    fn same_waiter_rejoins_its_live_module_flight_without_duplication() {
        let mut coordinator = coordinator();
        let module = module("same_live_rejoin");
        let waiter = pid(1);
        let flight = match coordinator.begin(&module, &waiter) {
            BeginFlight::Leader(flight) => flight,
            other => panic!("unexpected first result: {other:?}"),
        };

        assert!(matches!(
            coordinator.begin(&module, &waiter),
            BeginFlight::Waiting
        ));
        let wake = coordinator.complete(&module, flight, AutoloadCompletion::Loaded);
        assert_eq!(wake.processes, [waiter]);
        assert!(coordinator.waiter_flights.is_empty());
    }

    #[test]
    fn scheduler_intent_joins_flight_without_moving_its_operation() {
        let mut coordinator = coordinator();
        let module = module("intent_shared");
        let process = pid(1);
        let owner_wake = pid(2);
        let flight = match coordinator.begin(&module, &process) {
            BeginFlight::Leader(flight) => flight,
            other => panic!("unexpected first result: {other:?}"),
        };
        let intent = ModuleLoadIntentId::new(SchedulerId(2), 7);
        assert!(matches!(
            coordinator.begin_intent(&module, intent, &owner_wake),
            BeginFlight::Waiting
        ));

        let wakes = coordinator.complete(&module, flight, AutoloadCompletion::Loaded);

        assert_eq!(wakes.processes, vec![process]);
        assert_eq!(wakes.intent_owners, vec![owner_wake]);
        assert!(matches!(
            coordinator.take_intent_completion(intent),
            Some(AutoloadCompletion::Loaded)
        ));
    }

    #[test]
    fn late_completion_cannot_finish_a_newer_flight() {
        let mut coordinator = coordinator();
        let module = module("aba");
        let first = match coordinator.begin(&module, &pid(1)) {
            BeginFlight::Leader(flight) => flight,
            other => panic!("unexpected first result: {other:?}"),
        };
        coordinator.complete(&module, first, AutoloadCompletion::NoFile);
        let second = match coordinator.begin(&module, &pid(2)) {
            BeginFlight::Leader(flight) => flight,
            other => panic!("unexpected second result: {other:?}"),
        };
        assert!(
            coordinator
                .complete(&module, first, AutoloadCompletion::Loaded)
                .processes
                .is_empty()
        );
        assert!(matches!(
            coordinator.begin(&module, &pid(3)),
            BeginFlight::Waiting
        ));
        assert_eq!(
            coordinator
                .complete(&module, second, AutoloadCompletion::Loaded)
                .processes
                .len(),
            2
        );
    }

    #[test]
    fn synchronous_leader_failure_still_delivers_once_to_joined_waiters() {
        let mut coordinator = coordinator();
        let module = module("submission_failure");
        let leader = pid(1);
        let sibling = pid(2);
        let flight = match coordinator.begin(&module, &leader) {
            BeginFlight::Leader(flight) => flight,
            other => panic!("unexpected first result: {other:?}"),
        };
        assert!(matches!(
            coordinator.begin(&module, &sibling),
            BeginFlight::Waiting
        ));

        let wake = coordinator.complete_except(
            &module,
            flight,
            AutoloadCompletion::Failed("thread submission failed".to_string()),
            Some(&leader),
        );

        assert_eq!(wake.processes, vec![sibling.clone()]);
        assert!(wake.intent_owners.is_empty());
        assert!(coordinator.take_completion(&leader).is_none());
        assert!(matches!(
            coordinator.take_completion(&sibling),
            Some((_, AutoloadCompletion::Failed(detail)))
                if detail == "thread submission failed"
        ));
        assert!(coordinator.waiter_flights.is_empty());
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn same_waiter_observes_pending_terminal_without_starting_a_second_flight() {
        let mut coordinator = coordinator();
        let module = module("completed_rejoin");
        let waiter = pid(1);
        let flight = match coordinator.begin(&module, &waiter) {
            BeginFlight::Leader(flight) => flight,
            other => panic!("unexpected first result: {other:?}"),
        };
        let completion = coordinator.complete(&module, flight, AutoloadCompletion::NoFile);
        assert_eq!(completion.processes, std::slice::from_ref(&waiter));

        assert!(matches!(
            coordinator.begin(&module, &waiter),
            BeginFlight::CompletionPending
        ));
        assert!(!coordinator.has_active_flights());
        assert!(matches!(
            coordinator.take_completion(&waiter),
            Some((completed_module, AutoloadCompletion::NoFile))
                if completed_module == module
        ));
        assert!(coordinator.take_completion(&waiter).is_none());
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn exact_waiter_settlement_allows_a_later_module_without_overtaking() {
        let mut coordinator = coordinator();
        let first_module = module("settled_first");
        let second_module = module("later_second");
        let waiter = pid(1);
        assert!(matches!(
            coordinator.begin(&first_module, &waiter),
            BeginFlight::Leader(_)
        ));

        coordinator.discard_waiter_exact(&waiter, &first_module);

        assert!(matches!(
            coordinator.begin(&second_module, &waiter),
            BeginFlight::Leader(_)
        ));
        assert_eq!(
            coordinator.waiter_flights.get(&(1, 0)),
            Some(&second_module)
        );
        assert!(
            coordinator
                .flights
                .get(&first_module)
                .is_some_and(|flight| flight.waiters.is_empty())
        );
    }

    #[test]
    fn early_waiter_exit_removes_only_its_indexed_flight_membership() {
        let mut coordinator = coordinator();
        let first_module = module("first");
        let second_module = module("second");
        let first = pid(1);
        let first_peer = pid(2);
        let second = pid(3);
        let first_flight = match coordinator.begin(&first_module, &first) {
            BeginFlight::Leader(flight) => flight,
            other => panic!("unexpected first result: {other:?}"),
        };
        assert!(matches!(
            coordinator.begin(&first_module, &first_peer),
            BeginFlight::Waiting
        ));
        let second_flight = match coordinator.begin(&second_module, &second) {
            BeginFlight::Leader(flight) => flight,
            other => panic!("unexpected second result: {other:?}"),
        };

        coordinator.discard_waiter(&first);

        assert!(
            !coordinator
                .waiter_flights
                .contains_key(&coordinator.pid_key(&first))
        );
        assert_eq!(
            coordinator
                .waiter_flights
                .get(&coordinator.pid_key(&first_peer)),
            Some(&first_module)
        );
        assert_eq!(
            coordinator
                .waiter_flights
                .get(&coordinator.pid_key(&second)),
            Some(&second_module)
        );
        assert_eq!(
            coordinator
                .complete(&first_module, first_flight, AutoloadCompletion::Loaded)
                .processes
                .len(),
            1
        );
        assert_eq!(
            coordinator
                .complete(&second_module, second_flight, AutoloadCompletion::Loaded)
                .processes
                .len(),
            1
        );
        assert!(coordinator.waiter_flights.is_empty());
    }
}
