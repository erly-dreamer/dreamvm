//! VM-wide coordination for scheduler-triggered module loads.
//!
//! The coordinator owns only transaction identity and parked callers. It is
//! never held while reading code, parsing or lowering a module, running an
//! `on_load` hook, or taking the code-server and dispatch locks.

use std::collections::HashMap;
use std::sync::Arc;

use dreamvm_code_server::{LoadedFilename, StagedModuleToken};
use dreamvm_ir::DreamModule;
use dreamvm_loader::LoadedModuleInfo;
use dreamvm_term::{AtomIndex, Pid as DreamPid, VmIdentityDomain};

type LocalPidKey = (u32, u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FlightId(u64);

#[derive(Debug)]
pub(crate) enum BeginFlight {
    Leader(FlightId),
    Waiting,
    Deadlock,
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

#[derive(Debug)]
enum FlightPhase {
    Loading,
    Hook {
        token: StagedModuleToken,
        candidate: Arc<DreamModule>,
    },
    Finalizing,
}

#[derive(Debug)]
struct Flight {
    id: FlightId,
    waiters: HashMap<LocalPidKey, DreamPid>,
    hook_runner: Option<DreamPid>,
    phase: FlightPhase,
}

pub(crate) struct HookFinalization {
    pub(crate) module: AtomIndex,
    pub(crate) flight: FlightId,
    pub(crate) token: StagedModuleToken,
    pub(crate) candidate: Arc<DreamModule>,
}

/// One single-flight table for every scheduler belonging to a VM.
pub(crate) struct AutoloadCoordinator {
    identity_domain: VmIdentityDomain,
    next_flight: u64,
    flights: HashMap<AtomIndex, Flight>,
    waiter_flights: HashMap<LocalPidKey, AtomIndex>,
    runners: HashMap<LocalPidKey, (AtomIndex, FlightId)>,
    completions: HashMap<LocalPidKey, (AtomIndex, AutoloadCompletion)>,
}

impl AutoloadCoordinator {
    pub(crate) fn new(identity_domain: VmIdentityDomain) -> Self {
        Self {
            identity_domain,
            next_flight: 1,
            flights: HashMap::new(),
            waiter_flights: HashMap::new(),
            runners: HashMap::new(),
            completions: HashMap::new(),
        }
    }

    fn pid_key(&self, pid: &DreamPid) -> LocalPidKey {
        pid.local_parts(&self.identity_domain)
            .expect("an autoload participant belongs to this VM")
    }

    /// Start a load, join the existing load, or reject a hook waiting on itself.
    pub(crate) fn begin(&mut self, module: &AtomIndex, caller: &DreamPid) -> BeginFlight {
        let caller_key = self.pid_key(caller);
        if let Some(flight) = self.flights.get_mut(module) {
            if flight.hook_runner.as_ref() == Some(caller) {
                return BeginFlight::Deadlock;
            }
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
                hook_runner: None,
                phase: FlightPhase::Loading,
            },
        );
        self.waiter_flights.insert(caller_key, module.clone());
        BeginFlight::Leader(id)
    }

    /// Transfer the staged-candidate capability to an ordinary scheduled hook.
    pub(crate) fn install_hook(
        &mut self,
        module: &AtomIndex,
        flight_id: FlightId,
        runner: DreamPid,
        token: StagedModuleToken,
        candidate: Arc<DreamModule>,
    ) -> Result<(), (StagedModuleToken, Arc<DreamModule>)> {
        let runner_key = self.pid_key(&runner);
        let Some(flight) = self.flights.get_mut(module) else {
            return Err((token, candidate));
        };
        if flight.id != flight_id || !matches!(flight.phase, FlightPhase::Loading) {
            return Err((token, candidate));
        }
        self.runners.insert(runner_key, (module.clone(), flight_id));
        flight.hook_runner = Some(runner);
        flight.phase = FlightPhase::Hook { token, candidate };
        Ok(())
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

    /// Claim a hook's exact flight and staged token for finalization.
    pub(crate) fn begin_hook_finalization(
        &mut self,
        runner: &DreamPid,
    ) -> Option<HookFinalization> {
        let runner_key = self.pid_key(runner);
        let (module, flight_id) = self.runners.remove(&runner_key)?;
        let flight = self.flights.get_mut(&module)?;
        if flight.id != flight_id {
            return None;
        }
        let expected = flight.hook_runner.take()?;
        if expected != *runner {
            return None;
        }
        let phase = std::mem::replace(&mut flight.phase, FlightPhase::Finalizing);
        let FlightPhase::Hook { token, candidate } = phase else {
            return None;
        };
        Some(HookFinalization {
            module,
            flight: flight_id,
            token,
            candidate,
        })
    }

    /// Finish the exact flight and make its result available before waking callers.
    pub(crate) fn complete(
        &mut self,
        module: &AtomIndex,
        flight_id: FlightId,
        result: AutoloadCompletion,
    ) -> Vec<DreamPid> {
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
    ) -> Vec<DreamPid> {
        let Some(flight) = self.flights.get(module) else {
            return Vec::new();
        };
        if flight.id != flight_id {
            return Vec::new();
        }
        let flight = self
            .flights
            .remove(module)
            .expect("flight was just matched");
        let mut wake = Vec::with_capacity(flight.waiters.len());
        for (waiter_key, waiter) in flight.waiters {
            let indexed_module = self.waiter_flights.remove(&waiter_key);
            assert_eq!(indexed_module.as_ref(), Some(module));
            if excluded == Some(&waiter) {
                continue;
            }
            self.completions
                .insert(waiter_key, (module.clone(), result.clone()));
            wake.push(waiter);
        }
        wake
    }

    pub(crate) fn take_completion(
        &mut self,
        pid: &DreamPid,
    ) -> Option<(AtomIndex, AutoloadCompletion)> {
        let key = self.pid_key(pid);
        self.completions.remove(&key)
    }

    /// Remove a process that exited while waiting. Hook runners remain mapped
    /// until their terminal `RunResult` finalizes the candidate.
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
        assert_eq!(waiters.len(), 19);
        assert!(coordinator.waiter_flights.is_empty());
        for waiter in waiters {
            assert!(matches!(
                coordinator.take_completion(&waiter),
                Some((_, AutoloadCompletion::Loaded))
            ));
        }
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
                .is_empty()
        );
        assert!(matches!(
            coordinator.begin(&module, &pid(3)),
            BeginFlight::Waiting
        ));
        assert_eq!(
            coordinator
                .complete(&module, second, AutoloadCompletion::Loaded)
                .len(),
            2
        );
    }

    #[test]
    fn hook_cannot_join_the_load_it_is_responsible_for_finishing() {
        let mut coordinator = coordinator();
        let module = module("self_load");
        let runner = pid(1);
        assert!(matches!(
            coordinator.begin(&module, &pid(2)),
            BeginFlight::Leader(_)
        ));
        coordinator
            .flights
            .get_mut(&module)
            .expect("flight exists")
            .hook_runner = Some(runner.clone());
        assert!(matches!(
            coordinator.begin(&module, &runner),
            BeginFlight::Deadlock
        ));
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

        assert_eq!(wake, vec![sibling.clone()]);
        assert!(coordinator.take_completion(&leader).is_none());
        assert!(matches!(
            coordinator.take_completion(&sibling),
            Some((_, AutoloadCompletion::Failed(detail)))
                if detail == "thread submission failed"
        ));
        assert!(coordinator.waiter_flights.is_empty());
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
                .len(),
            1
        );
        assert_eq!(
            coordinator
                .complete(&second_module, second_flight, AutoloadCompletion::Loaded)
                .len(),
            1
        );
        assert!(coordinator.waiter_flights.is_empty());
    }
}
