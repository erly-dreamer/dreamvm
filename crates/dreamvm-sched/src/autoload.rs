//! VM-wide coordination for scheduler-triggered module loads.
//!
//! The coordinator owns only transaction identity and parked callers. It is
//! never held while reading code, parsing or lowering a module, running an
//! `on_load` hook, or taking the code-server and dispatch locks.

use std::collections::{HashMap, HashSet};
use std::collections::hash_map::Entry;
use std::sync::Arc;

use dreamvm_code_server::{LoadedFilename, StagedModuleToken};
use dreamvm_ir::DreamModule;
use dreamvm_loader::ModuleRepr;
use dreamvm_term::AtomIndex;
use erly_symbols::Pid as ErlPid;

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
    /// No bytes were returned by the current `CodePath` API. This includes a
    /// missing module and an unreadable resolved file until that API returns a
    /// typed read error.
    NoFile,
    Failed(String),
}

/// Code-path and lowering work returned to the owning scheduler thread.
pub(crate) struct PreparedModule {
    pub(crate) candidate: Arc<DreamModule>,
    pub(crate) repr: Arc<ModuleRepr>,
    pub(crate) source: Option<LoadedFilename>,
    pub(crate) on_load: Option<erly_symbols::Atom>,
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
    waiters: HashSet<ErlPid>,
    hook_runner: Option<ErlPid>,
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
    next_flight: u64,
    flights: HashMap<AtomIndex, Flight>,
    waiter_flights: HashMap<ErlPid, AtomIndex>,
    runners: HashMap<ErlPid, (AtomIndex, FlightId)>,
    completions: HashMap<ErlPid, (AtomIndex, AutoloadCompletion)>,
}

impl AutoloadCoordinator {
    pub(crate) fn new() -> Self {
        Self {
            next_flight: 1,
            flights: HashMap::new(),
            waiter_flights: HashMap::new(),
            runners: HashMap::new(),
            completions: HashMap::new(),
        }
    }

    /// Start a load, join the existing load, or reject a hook waiting on itself.
    pub(crate) fn begin(&mut self, module: &AtomIndex, caller: &ErlPid) -> BeginFlight {
        if let Some(flight) = self.flights.get_mut(module) {
            if flight.hook_runner.as_ref() == Some(caller) {
                return BeginFlight::Deadlock;
            }
            let inserted = flight.waiters.insert(caller.clone());
            match self.waiter_flights.entry(caller.clone()) {
                Entry::Occupied(existing) => {
                    assert_eq!(
                        existing.get(),
                        module,
                        "an autoload waiter cannot await two module flights"
                    );
                    assert!(!inserted, "autoload waiter index out of sync");
                }
                Entry::Vacant(entry) => {
                    assert!(inserted, "autoload waiter index out of sync");
                    entry.insert(module.clone());
                }
            }
            return BeginFlight::Waiting;
        }

        assert!(
            !self.waiter_flights.contains_key(caller),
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
                waiters: HashSet::from([caller.clone()]),
                hook_runner: None,
                phase: FlightPhase::Loading,
            },
        );
        self.waiter_flights.insert(caller.clone(), module.clone());
        BeginFlight::Leader(id)
    }

    /// Transfer the staged-candidate capability to an ordinary scheduled hook.
    pub(crate) fn install_hook(
        &mut self,
        module: &AtomIndex,
        flight_id: FlightId,
        runner: ErlPid,
        token: StagedModuleToken,
        candidate: Arc<DreamModule>,
    ) -> Result<(), (StagedModuleToken, Arc<DreamModule>)> {
        let Some(flight) = self.flights.get_mut(module) else {
            return Err((token, candidate));
        };
        if flight.id != flight_id || !matches!(flight.phase, FlightPhase::Loading) {
            return Err((token, candidate));
        }
        self.runners
            .insert(runner.clone(), (module.clone(), flight_id));
        flight.hook_runner = Some(runner);
        flight.phase = FlightPhase::Hook {
            token,
            candidate,
        };
        Ok(())
    }

    /// Whether an off-thread preparation still belongs to the active flight.
    pub(crate) fn accepts_preparation(
        &self,
        module: &AtomIndex,
        flight_id: FlightId,
    ) -> bool {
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
        runner: &ErlPid,
    ) -> Option<HookFinalization> {
        let (module, flight_id) = self.runners.remove(runner)?;
        let flight = self.flights.get_mut(&module)?;
        if flight.id != flight_id {
            return None;
        }
        let expected = flight.hook_runner.take()?;
        if expected != *runner {
            return None;
        }
        let phase = std::mem::replace(&mut flight.phase, FlightPhase::Finalizing);
        let FlightPhase::Hook { token, candidate } = phase
        else {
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
    ) -> Vec<ErlPid> {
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
        excluded: Option<&ErlPid>,
    ) -> Vec<ErlPid> {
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
        for waiter in flight.waiters {
            let indexed_module = self.waiter_flights.remove(&waiter);
            assert_eq!(indexed_module.as_ref(), Some(module));
            if excluded == Some(&waiter) {
                continue;
            }
            self.completions
                .insert(waiter.clone(), (module.clone(), result.clone()));
            wake.push(waiter);
        }
        wake
    }

    pub(crate) fn take_completion(
        &mut self,
        pid: &ErlPid,
    ) -> Option<(AtomIndex, AutoloadCompletion)> {
        self.completions.remove(pid)
    }

    /// Remove a process that exited while waiting. Hook runners remain mapped
    /// until their terminal `RunResult` finalizes the candidate.
    pub(crate) fn discard_waiter(&mut self, pid: &ErlPid) {
        self.completions.remove(pid);
        if let Some(module) = self.waiter_flights.remove(pid) {
            let flight = self
                .flights
                .get_mut(&module)
                .expect("indexed autoload flight must exist");
            assert!(
                flight.waiters.remove(pid),
                "autoload waiter index out of sync"
            );
        }
    }
}

impl Default for AutoloadCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use erly_symbols::Atom;

    fn module(name: &str) -> AtomIndex {
        AtomIndex::pack(
            Atom::from_utf8(name.as_bytes()).expect("test atom"),
            1,
            0,
        )
    }

    fn pid(id: u32) -> ErlPid {
        ErlPid::new(
            Atom::from_utf8(b"nonode@nohost").expect("test node"),
            id,
            0,
            0,
        )
    }

    #[test]
    fn one_leader_and_many_waiters_share_a_flight() {
        let mut coordinator = AutoloadCoordinator::new();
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
        let mut coordinator = AutoloadCoordinator::new();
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
        assert!(coordinator
            .complete(&module, first, AutoloadCompletion::Loaded)
            .is_empty());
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
        let mut coordinator = AutoloadCoordinator::new();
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
        let mut coordinator = AutoloadCoordinator::new();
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
        let mut coordinator = AutoloadCoordinator::new();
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

        assert!(!coordinator.waiter_flights.contains_key(&first));
        assert_eq!(coordinator.waiter_flights.get(&first_peer), Some(&first_module));
        assert_eq!(coordinator.waiter_flights.get(&second), Some(&second_module));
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
