//! Race-free passivation freeze buffers and zero-drop `HandoffFlushed` live-handoff barriers.

use std::collections::VecDeque;
use std::time::Duration;

use dreamvm_core_word::RawWord;

use super::types::{GrainEpoch, GrainKey};

/// Reply hint emitted by a forwarding stub to invalidate stale peer directory caches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ForwarderReply {
    GrainPassivated {
        key: GrainKey,
        epoch: GrainEpoch,
    },
    GrainMoved {
        key: GrainKey,
        to_node_slot: u32,
        new_pid: RawWord,
        new_epoch: GrainEpoch,
    },
}

/// Outcome of completing the fenced snapshot write during passivation freeze.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PassivationOutcome<E> {
    /// New messages arrived during `put_snapshot`; reactivate locally at `Epoch N+1` and drain.
    ReactivateLocal { drained: Vec<E> },
    /// No messages arrived; grain entered a brief `PassivatedStub` window.
    Passivated {
        key: GrainKey,
        epoch: GrainEpoch,
        expires_at_ms: u64,
    },
}

#[derive(Clone, Debug)]
enum ForwarderState<E> {
    Active,
    Freezing {
        buffered: VecDeque<E>,
    },
    PassivatedStub {
        key: GrainKey,
        epoch: GrainEpoch,
        expires_at_ms: u64,
        late_envelopes: VecDeque<E>,
    },
    LiveHandoffStub {
        key: GrainKey,
        to_node_slot: u32,
        new_pid: RawWord,
        new_epoch: GrainEpoch,
        outgoing_fifo: VecDeque<E>,
    },
}

/// Source-side freeze buffer + short-lived stub for race-free passivation and live handoff.
#[derive(Clone, Debug)]
pub struct ForwardingBuffer<E> {
    state: ForwarderState<E>,
}

impl<E> Default for ForwardingBuffer<E> {
    fn default() -> Self {
        Self::new()
    }
}

impl<E> ForwardingBuffer<E> {
    /// Construct an active (non-forwarding) buffer.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: ForwarderState::Active,
        }
    }

    /// Returns `true` when the grain is currently in `Active` direct-delivery mode.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        matches!(self.state, ForwarderState::Active)
    }

    /// Switch to `Freezing` mode before starting `put_snapshot` I/O.
    pub fn begin_freeze(&mut self) {
        if matches!(self.state, ForwarderState::Active) {
            self.state = ForwarderState::Freezing {
                buffered: VecDeque::new(),
            };
        }
    }

    /// Route an incoming envelope: returns `Err(envelope)` for immediate local execution
    /// when `Active`, or buffers/forwards it returning `Ok(())`.
    pub fn route_incoming(&mut self, envelope: E) -> Result<(), E> {
        match &mut self.state {
            ForwarderState::Active => Err(envelope),
            ForwarderState::Freezing { buffered } => {
                buffered.push_back(envelope);
                Ok(())
            }
            ForwarderState::PassivatedStub { late_envelopes, .. } => {
                late_envelopes.push_back(envelope);
                Ok(())
            }
            ForwarderState::LiveHandoffStub { outgoing_fifo, .. } => {
                outgoing_fifo.push_back(envelope);
                Ok(())
            }
        }
    }

    /// Complete idle passivation after `put_snapshot(epoch)` succeeds.
    ///
    /// The caller must have started a freeze and must complete it once.
    ///
    /// If any envelopes arrived during `Freezing`, switches back to `Active` and returns
    /// [`PassivationOutcome::ReactivateLocal`] so the caller bumps to `Epoch N+1` and drains them.
    pub fn finish_passivation_snapshot(
        &mut self,
        key: GrainKey,
        epoch: GrainEpoch,
        now_ms: u64,
        drain_window: Duration,
    ) -> PassivationOutcome<E> {
        let mut buffered = match core::mem::replace(&mut self.state, ForwarderState::Active) {
            ForwarderState::Freezing { buffered } => buffered,
            other => {
                self.state = other;
                return PassivationOutcome::ReactivateLocal {
                    drained: Vec::new(),
                };
            }
        };

        if !buffered.is_empty() {
            let drained: Vec<E> = buffered.drain(..).collect();
            self.state = ForwarderState::Active;
            return PassivationOutcome::ReactivateLocal { drained };
        }

        let window_ms = u64::try_from(drain_window.as_millis()).unwrap_or(u64::MAX);
        let expires_at_ms = now_ms.saturating_add(window_ms);
        self.state = ForwarderState::PassivatedStub {
            key: key.clone(),
            epoch,
            expires_at_ms,
            late_envelopes: VecDeque::new(),
        };
        PassivationOutcome::Passivated {
            key,
            epoch,
            expires_at_ms,
        }
    }

    /// Complete a passivation whose activation stops even when mail arrived during the
    /// freeze, after `put_snapshot(epoch)` succeeds: enter the `PassivatedStub` window, so
    /// nothing reaches this activation again, and return the envelopes buffered during the
    /// freeze, in arrival order, for the next activation, with the window's expiry.
    pub fn finish_passivation_handing_on(
        &mut self,
        key: GrainKey,
        epoch: GrainEpoch,
        now_ms: u64,
        drain_window: Duration,
    ) -> (Vec<E>, u64) {
        let window_ms = u64::try_from(drain_window.as_millis()).unwrap_or(u64::MAX);
        let expires_at_ms = now_ms.saturating_add(window_ms);
        let stub = ForwarderState::PassivatedStub {
            key,
            epoch,
            expires_at_ms,
            late_envelopes: VecDeque::new(),
        };
        let buffered = match core::mem::replace(&mut self.state, stub) {
            ForwarderState::Freezing { buffered } => buffered.into(),
            _ => Vec::new(),
        };
        (buffered, expires_at_ms)
    }

    /// Cancel a passivation freeze whose snapshot write failed: switch back to `Active` and
    /// return the envelopes buffered during the freeze, in arrival order, for local delivery.
    /// Outside `Freezing`, leaves the buffer unchanged and returns an empty batch.
    pub fn abort_freeze(&mut self) -> Vec<E> {
        let ForwarderState::Freezing { buffered } = &mut self.state else {
            return Vec::new();
        };
        let drained = core::mem::take(buffered).into();
        self.state = ForwarderState::Active;
        drained
    }

    /// Complete planned live handoff snapshot write, transitioning to `LiveHandoffStub`
    /// and returning pre-handoff FIFO envelopes to stream prior to `HandoffFlushed`.
    /// Outside `Freezing`, leaves the buffer unchanged and returns an empty batch.
    pub fn finish_live_handoff_snapshot(
        &mut self,
        key: GrainKey,
        to_node_slot: u32,
        new_pid: RawWord,
        new_epoch: GrainEpoch,
    ) -> Vec<E> {
        let ForwarderState::Freezing { buffered } = &mut self.state else {
            return Vec::new();
        };
        let drained = core::mem::take(buffered).into();
        self.state = ForwarderState::LiveHandoffStub {
            key,
            to_node_slot,
            new_pid,
            new_epoch,
            outgoing_fifo: VecDeque::new(),
        };
        drained
    }

    /// Drain any envelopes captured after transitioning to a stub.
    pub fn drain_stub_queue(&mut self) -> Vec<E> {
        match &mut self.state {
            ForwarderState::Freezing { buffered } => buffered.drain(..).collect(),
            ForwarderState::PassivatedStub { late_envelopes, .. } => {
                late_envelopes.drain(..).collect()
            }
            ForwarderState::LiveHandoffStub { outgoing_fifo, .. } => {
                outgoing_fifo.drain(..).collect()
            }
            ForwarderState::Active => Vec::new(),
        }
    }

    /// Cache-invalidation hint emitted to peers hitting a stub.
    #[must_use]
    pub fn stub_reply(&self) -> Option<ForwarderReply> {
        match &self.state {
            ForwarderState::PassivatedStub { key, epoch, .. } => {
                Some(ForwarderReply::GrainPassivated {
                    key: key.clone(),
                    epoch: *epoch,
                })
            }
            ForwarderState::LiveHandoffStub {
                key,
                to_node_slot,
                new_pid,
                new_epoch,
                ..
            } => Some(ForwarderReply::GrainMoved {
                key: key.clone(),
                to_node_slot: *to_node_slot,
                new_pid: *new_pid,
                new_epoch: *new_epoch,
            }),
            ForwarderState::Active | ForwarderState::Freezing { .. } => None,
        }
    }

    /// Returns `true` when this stub is a `PassivatedStub` past its `drain_window`.
    #[must_use]
    pub const fn is_expired_stub(&self, now_ms: u64) -> bool {
        match self.state {
            ForwarderState::PassivatedStub { expires_at_ms, .. } => now_ms >= expires_at_ms,
            _ => false,
        }
    }
}

/// Destination-node `Epoch N+1` mailbox barrier holding direct external deliveries until
/// `HandoffFlushed` confirms all pre-handoff FIFO envelopes from `Epoch N` have arrived.
#[derive(Clone, Debug)]
pub struct HandoffTargetBuffer<E> {
    flushed: bool,
    pre_handoff: VecDeque<E>,
    post_handoff_held: VecDeque<E>,
}

impl<E> Default for HandoffTargetBuffer<E> {
    fn default() -> Self {
        Self::new()
    }
}

impl<E> HandoffTargetBuffer<E> {
    /// Construct a new barrier awaiting `HandoffFlushed`.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            flushed: false,
            pre_handoff: VecDeque::new(),
            post_handoff_held: VecDeque::new(),
        }
    }

    /// Returns `true` once `HandoffFlushed` has been processed.
    #[must_use]
    pub const fn is_flushed(&self) -> bool {
        self.flushed
    }

    /// Number of held `Epoch N+1` direct envelopes waiting behind the barrier.
    #[must_use]
    pub fn held_count(&self) -> usize {
        self.post_handoff_held.len()
    }

    /// Accept a streamed pre-handoff envelope from the source stub (`Epoch N`).
    /// The session owner must finish this stream before calling [`Self::mark_handoff_flushed`].
    pub fn receive_pre_handoff(&mut self, envelope: E) {
        self.pre_handoff.push_back(envelope);
    }

    /// Accept a direct external `Epoch N+1` envelope: returns `Some(envelope)` immediately
    /// after `HandoffFlushed`, or holds it behind the barrier returning `None`.
    pub fn receive_direct_epoch_next(&mut self, envelope: E) -> Option<E> {
        if self.flushed {
            Some(envelope)
        } else {
            self.post_handoff_held.push_back(envelope);
            None
        }
    }

    /// Process `HandoffFlushed`: opens the barrier and returns all queued envelopes in exact
    /// causal FIFO order (`pre_handoff` first, followed by `post_handoff_held`).
    /// The session owner must validate stream completion and call this once.
    pub fn mark_handoff_flushed(&mut self) -> Vec<E> {
        self.flushed = true;
        let mut ordered = Vec::with_capacity(self.pre_handoff.len() + self.post_handoff_held.len());
        ordered.extend(self.pre_handoff.drain(..));
        ordered.extend(self.post_handoff_held.drain(..));
        ordered
    }
}
