//! Turn admission of a synchronous grain activation, whose turns run on their callers'
//! threads: one at a time, a bounded number of callers waiting, and control first.

use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

use dreamvm_core_actor::grain::GrainError;

#[derive(Default)]
struct GateState {
    running: bool,
    /// Callers of requests that wait or run.
    requests: usize,
    controls_waiting: usize,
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
        let next = if state.controls_waiting > 0 {
            &self.gate.control_ready
        } else if state.requests > 0 {
            &self.gate.request_ready
        } else {
            return;
        };
        drop(state);
        next.notify_one();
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

    /// Wait for a request's turn, or refuse it while as many as allowed wait or run.
    pub(crate) fn enter_request(&self) -> Result<TurnGuard<'_>, GrainError> {
        let mut state = self.lock();
        if state.requests >= self.max_requests {
            return Err(GrainError::ActivationQueueFull);
        }
        state.requests += 1;
        while state.running || state.controls_waiting > 0 {
            state = self
                .request_ready
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        state.running = true;
        Ok(TurnGuard {
            gate: self,
            is_request: true,
        })
    }

    /// Wait for the running turn to finish, ahead of every waiting request.
    pub(crate) fn enter_control(&self) -> TurnGuard<'_> {
        let mut state = self.lock();
        state.controls_waiting += 1;
        while state.running {
            state = self
                .control_ready
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        state.controls_waiting -= 1;
        state.running = true;
        TurnGuard {
            gate: self,
            is_request: false,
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
}
