//! Turn admission gate for `None | CallChain | Interleave` reentrancy and `state_rev` safety.

use std::collections::VecDeque;

use super::types::{ChainId, GrainError, ReentrancyPolicy};

#[derive(Clone, Debug)]
struct QueuedEnvelope<E> {
    chain_id: Option<ChainId>,
    envelope: E,
}

/// Admission controller enforcing [`ReentrancyPolicy`] and tracking `state_rev`
/// to prevent lost updates across reentrant `CallChain` / `Interleave` turns.
#[derive(Debug)]
pub struct ReentrancyGate<E> {
    policy: ReentrancyPolicy,
    active_turns: usize,
    suspended_turns: usize,
    active_chains: Vec<ChainId>,
    queue: VecDeque<QueuedEnvelope<E>>,
    state_rev: u64,
}

impl<E> ReentrancyGate<E> {
    /// Construct a new gate for `policy`.
    #[must_use]
    pub fn new(policy: ReentrancyPolicy) -> Self {
        Self {
            policy,
            active_turns: 0,
            suspended_turns: 0,
            active_chains: Vec::new(),
            queue: VecDeque::new(),
            state_rev: 0,
        }
    }

    /// Configured reentrancy policy.
    #[must_use]
    pub const fn policy(&self) -> ReentrancyPolicy {
        self.policy
    }

    /// Total number of currently active (running or suspended) turns.
    #[must_use]
    pub const fn active_turns(&self) -> usize {
        self.active_turns
    }

    /// Number of active turns currently suspended on outbound work.
    #[must_use]
    pub const fn suspended_turns(&self) -> usize {
        self.suspended_turns
    }

    /// Number of queued envelopes waiting for admission.
    #[must_use]
    pub fn queued_len(&self) -> usize {
        self.queue.len()
    }

    /// Monotonic state revision counter incremented on every state mutation.
    #[must_use]
    pub const fn state_rev(&self) -> u64 {
        self.state_rev
    }

    /// Increment and return the updated `state_rev`.
    pub fn bump_state_rev(&mut self) -> u64 {
        self.state_rev = self.state_rev.saturating_add(1);
        self.state_rev
    }

    /// Verify that `state_rev` did not advance unexpectedly during an outbound yield.
    pub fn check_reentrant_conflict(&self, start_rev: u64) -> Result<(), GrainError> {
        if self.state_rev != start_rev {
            return Err(GrainError::ReentrantStateConflict {
                start_rev,
                current_rev: self.state_rev,
            });
        }
        Ok(())
    }

    /// Attempt to admit an inbound `envelope` carrying optional `chain_id`.
    ///
    /// Returns `Some(envelope)` if admitted immediately, or `None` if queued FIFO.
    pub fn try_admit(&mut self, chain_id: Option<ChainId>, envelope: E) -> Option<E> {
        if self.active_turns == 0 {
            self.active_turns = 1;
            return Some(envelope);
        }

        let running_unsuspended = self.active_turns > self.suspended_turns;
        if running_unsuspended {
            self.queue.push_back(QueuedEnvelope { chain_id, envelope });
            return None;
        }

        match self.policy {
            ReentrancyPolicy::None => {
                self.queue.push_back(QueuedEnvelope { chain_id, envelope });
                None
            }
            ReentrancyPolicy::CallChain => {
                if let Some(cid) = chain_id
                    && self.active_chains.contains(&cid)
                {
                    self.active_turns += 1;
                    Some(envelope)
                } else {
                    self.queue.push_back(QueuedEnvelope { chain_id, envelope });
                    None
                }
            }
            ReentrancyPolicy::Interleave => {
                self.active_turns += 1;
                Some(envelope)
            }
        }
    }

    /// Mark the currently running turn as suspended (awaiting outbound `call_grain` or effect).
    ///
    /// Returns the next queued envelope eligible to run while suspended, if any.
    pub fn begin_suspend(&mut self, chain_id: Option<ChainId>) -> Option<E> {
        self.suspended_turns = self.suspended_turns.saturating_add(1);
        if let Some(cid) = chain_id {
            self.active_chains.push(cid);
        }
        self.pop_next_eligible()
    }

    /// Resume a suspended turn once its outbound call/future finishes.
    pub fn end_suspend(&mut self, chain_id: Option<ChainId>) {
        self.suspended_turns = self.suspended_turns.saturating_sub(1);
        if let Some(cid) = chain_id
            && let Some(pos) = self.active_chains.iter().rposition(|&c| c == cid)
        {
            self.active_chains.remove(pos);
        }
    }

    /// Mark one running turn complete and pop the next eligible queued envelope.
    pub fn complete_turn(&mut self) -> Option<E> {
        self.active_turns = self.active_turns.saturating_sub(1);
        self.pop_next_eligible()
    }

    fn pop_next_eligible(&mut self) -> Option<E> {
        if self.active_turns > self.suspended_turns {
            return None;
        }
        if self.active_turns == 0 {
            let next = self.queue.pop_front()?;
            self.active_turns = 1;
            return Some(next.envelope);
        }

        match self.policy {
            ReentrancyPolicy::None => None,
            ReentrancyPolicy::CallChain => {
                let pos = self.queue.iter().position(|item| {
                    item.chain_id
                        .is_some_and(|cid| self.active_chains.contains(&cid))
                })?;
                let next = self.queue.remove(pos)?;
                self.active_turns += 1;
                Some(next.envelope)
            }
            ReentrancyPolicy::Interleave => {
                let next = self.queue.pop_front()?;
                self.active_turns += 1;
                Some(next.envelope)
            }
        }
    }
}
