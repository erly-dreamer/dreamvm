//! Turn admission of a synchronous grain activation, whose turns run on their callers'
//! threads: one at a time, a bounded number of callers waiting, and control first.

use std::any::Any;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use dreamvm_core_actor::grain::GrainError;
use dreamvm_core_actor::instant_after;

#[derive(Default)]
struct GateState {
    running: bool,
    /// Callers of requests that wait or run.
    requests: usize,
    controls_waiting: usize,
    /// Reservations installed while a turn is running; released atomically
    /// when that turn ends so no turn interleaving can drop one early.
    hold_until_idle: Vec<Box<dyn Any + Send>>,
}

/// Runs one turn at a time. Passivations, evictions and merges go ahead of waiting requests
/// and are never refused.
pub(crate) struct TurnGate {
    state: Mutex<GateState>,
    request_ready: Condvar,
    control_ready: Condvar,
    max_requests: usize,
}

/// The running turn; dropping it admits the next one.
pub(crate) struct TurnGuard<'a> {
    gate: &'a TurnGate,
    is_request: bool,
}

impl Drop for TurnGuard<'_> {
    fn drop(&mut self) {
        let mut state = self.gate.lock();
        state.running = false;
        state.requests -= usize::from(self.is_request);
        let released = core::mem::take(&mut state.hold_until_idle);
        let next = if state.controls_waiting > 0 {
            Some(&self.gate.control_ready)
        } else if state.requests > 0 {
            Some(&self.gate.request_ready)
        } else {
            None
        };
        drop(state);
        drop(released);
        if let Some(next) = next {
            next.notify_one();
        }
    }
}

impl TurnGate {
    pub(crate) fn new(max_requests: usize) -> Self {
        Self {
            state: Mutex::default(),
            request_ready: Condvar::new(),
            control_ready: Condvar::new(),
            max_requests: max_requests.max(1),
        }
    }

    fn lock(&self) -> MutexGuard<'_, GateState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn is_idle(&self) -> bool {
        let state = self.lock();
        !state.running && state.requests == 0
    }

    /// Wait for a request's turn, or refuse it while as many as allowed wait or run.
    pub(crate) fn enter_request(&self) -> Result<TurnGuard<'_>, GrainError> {
        self.enter_request_by(None)
    }

    pub(crate) fn enter_request_by(
        &self,
        deadline: Option<Instant>,
    ) -> Result<TurnGuard<'_>, GrainError> {
        let mut state = self.lock();
        if state.requests >= self.max_requests {
            return Err(GrainError::ActivationQueueFull);
        }
        state.requests += 1;
        loop {
            let waiting = state.running || state.controls_waiting > 0;
            match deadline {
                Some(deadline) => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        state.requests -= 1;
                        if !waiting && state.requests > 0 {
                            self.request_ready.notify_one();
                        }
                        return Err(GrainError::CallTimedOut);
                    }
                    if !waiting {
                        break;
                    }
                    (state, _) = super::storage_exec::blocking(|| {
                        self.request_ready
                            .wait_timeout(state, left)
                            .unwrap_or_else(PoisonError::into_inner)
                    });
                }
                None if waiting => {
                    state = self
                        .request_ready
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                }
                None => break,
            }
        }
        state.running = true;
        Ok(TurnGuard {
            gate: self,
            is_request: true,
        })
    }

    /// Wait for the running turn to finish, ahead of every waiting request.
    pub(crate) fn enter_control(&self) -> TurnGuard<'_> {
        loop {
            if let Some(turn) = self.enter_control_by(instant_after(Duration::MAX)) {
                return turn;
            }
        }
    }

    /// [`Self::enter_control`], or `None` if the turn still runs at `deadline`.
    pub(crate) fn enter_control_by(&self, deadline: Instant) -> Option<TurnGuard<'_>> {
        let mut state = self.lock();
        state.controls_waiting += 1;
        while state.running {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            (state, _) = super::storage_exec::blocking(|| {
                self.control_ready
                    .wait_timeout(state, left)
                    .unwrap_or_else(PoisonError::into_inner)
            });
        }
        state.controls_waiting -= 1;
        if state.running {
            // Requests wait for controls too, and the running turn wakes them as it ends.
            return None;
        }
        state.running = true;
        Some(TurnGuard {
            gate: self,
            is_request: false,
        })
    }

    /// Keep `token` alive until the currently running turn (if any) ends.
    /// If no turn is running, `token` is dropped immediately outside the lock.
    pub(crate) fn hold_until_idle(&self, token: impl Any + Send + 'static) {
        let mut state = self.lock();
        if state.running {
            state.hold_until_idle.push(Box::new(token));
        } else {
            drop(state);
            drop(token);
        }
    }

    /// Requests waiting or running.
    #[cfg(test)]
    pub(crate) fn requests(&self) -> usize {
        self.lock().requests
    }

    /// Controls waiting for the running turn.
    #[cfg(test)]
    pub(crate) fn controls_waiting(&self) -> usize {
        self.lock().controls_waiting
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use dreamvm_core_actor::grain::GrainError;

    use super::TurnGate;

    /// With every request place taken, another request is refused, while a control is still
    /// admitted and runs ahead of the waiting request.
    #[test]
    fn a_full_gate_admits_control_first() {
        let gate = TurnGate::new(2);
        let order = Mutex::new(Vec::new());
        let running = gate.enter_request().expect("first request");
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let _turn = gate.enter_request().expect("second request");
                order.lock().expect("order").push("request");
            });
            while gate.requests() < 2 {
                std::thread::yield_now();
            }
            assert!(matches!(
                gate.enter_request(),
                Err(GrainError::ActivationQueueFull)
            ));
            scope.spawn(|| {
                let _turn = gate.enter_control();
                order.lock().expect("order").push("control");
            });
            while gate.controls_waiting() < 1 {
                std::thread::yield_now();
            }
            drop(running);
        });
        assert_eq!(order.into_inner().expect("order"), ["control", "request"]);
        assert_eq!(gate.requests(), 0);
    }

    /// A control gives up at its deadline, and the next request then gets its turn.
    #[test]
    fn a_control_waits_only_until_its_deadline() {
        let gate = TurnGate::new(2);
        let running = gate.enter_request().expect("first request");
        assert!(gate.enter_control_by(Instant::now()).is_none());
        let soon = Instant::now() + Duration::from_millis(10);
        assert!(gate.enter_control_by(soon).is_none());
        assert!(Instant::now() >= soon);
        std::thread::scope(|scope| {
            scope.spawn(|| drop(gate.enter_request().expect("second request")));
            while gate.requests() < 2 {
                std::thread::yield_now();
            }
            drop(running);
        });
        assert!(gate.enter_control_by(Instant::now()).is_some());
    }

    /// `hold_until_idle` drops immediately when idle, and when installed during
    /// a running turn (including a second turn after an earlier turn released
    /// the gate) stays alive until that active turn ends.
    #[test]
    fn hold_until_idle_releases_atomically_when_the_active_turn_ends() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        struct MarkOnDrop(Arc<AtomicBool>);
        impl Drop for MarkOnDrop {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }

        let gate = TurnGate::new(2);
        // Idle: dropped immediately.
        let idle_dropped = Arc::new(AtomicBool::new(false));
        gate.hold_until_idle(MarkOnDrop(Arc::clone(&idle_dropped)));
        assert!(idle_dropped.load(Ordering::Acquire));

        // Turn A ends, Turn B enters, reservation installed during Turn B:
        // stays alive until Turn B drops.
        let turn_a = gate.enter_request().expect("turn A");
        drop(turn_a);
        let turn_b = gate.enter_request().expect("turn B");
        let turn_b_dropped = Arc::new(AtomicBool::new(false));
        gate.hold_until_idle(MarkOnDrop(Arc::clone(&turn_b_dropped)));
        assert!(!turn_b_dropped.load(Ordering::Acquire));
        drop(turn_b);
        assert!(turn_b_dropped.load(Ordering::Acquire));
    }
}
