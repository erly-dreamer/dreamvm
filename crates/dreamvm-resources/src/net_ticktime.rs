//! Per-VM coordination between `net_kernel` callers and the distribution owner.

use std::sync::Mutex;

/// Maximum number of pending live ticktime mutations for one VM.
const NET_TICKTIME_REQUEST_CAPACITY: usize = 1_024;

/// Result of asking the distribution owner to change its live net tick time.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NetTicktimeReply {
    /// Requested effective value already applies.
    Unchanged,
    /// A transition was started.
    ChangeInitiated,
    /// Another transition is already targeting these milliseconds.
    OngoingChangeTo(u64),
    /// The runtime owner has not drained its bounded request queue.
    SystemLimit,
}

/// Snapshot returned by `net_kernel:get_net_ticktime/0` plumbing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NetTicktimeSnapshot {
    /// Stable ticktime in milliseconds.
    Stable(u64),
    /// Transition target in milliseconds.
    ChangingTo(u64),
}

/// One mutation request for the runtime owner.
pub struct NetTicktimeReq {
    /// Requested ticktime, in milliseconds.
    pub milliseconds: u64,
    /// Requested transition period, in milliseconds.
    pub transition_period_ms: u64,
    /// Completion channel for OTP's result atom or tuple.
    pub reply: tokio::sync::oneshot::Sender<NetTicktimeReply>,
}

/// Per-VM net-ticktime query state and runtime-owner request queue.
pub struct NetTicktimeState {
    snapshot: Mutex<NetTicktimeSnapshot>,
    requests: Mutex<Vec<NetTicktimeReq>>,
}

impl NetTicktimeState {
    /// Create stable state at `milliseconds`.
    #[must_use]
    pub fn new(milliseconds: u64) -> Self {
        Self {
            snapshot: Mutex::new(NetTicktimeSnapshot::Stable(milliseconds)),
            requests: Mutex::new(Vec::new()),
        }
    }

    /// Read the current stable value or transition target.
    #[must_use]
    pub fn snapshot(&self) -> NetTicktimeSnapshot {
        *self
            .snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Publish a stable value from the distribution owner.
    pub fn publish_stable(&self, milliseconds: u64) {
        *self
            .snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            NetTicktimeSnapshot::Stable(milliseconds);
    }

    /// Publish an in-progress transition target.
    pub fn publish_changing(&self, milliseconds: u64) {
        *self
            .snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            NetTicktimeSnapshot::ChangingTo(milliseconds);
    }

    /// Queue one mutation and return its completion receiver.
    pub fn request(
        &self,
        milliseconds: u64,
        transition_period_ms: u64,
    ) -> tokio::sync::oneshot::Receiver<NetTicktimeReply> {
        let (reply, receiver) = tokio::sync::oneshot::channel();
        let mut requests = self
            .requests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if requests.len() >= NET_TICKTIME_REQUEST_CAPACITY {
            let _ = reply.send(NetTicktimeReply::SystemLimit);
        } else {
            requests.push(NetTicktimeReq {
                milliseconds,
                transition_period_ms,
                reply,
            });
        }
        receiver
    }

    /// Drain requests for the runtime owner.
    pub fn drain(&self) -> Vec<NetTicktimeReq> {
        std::mem::take(
            &mut *self
                .requests
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn mutation_queue_is_bounded_and_reports_system_limit() {
        let state = NetTicktimeState::new(60_000);
        let mut admitted = Vec::with_capacity(NET_TICKTIME_REQUEST_CAPACITY);
        for _ in 0..NET_TICKTIME_REQUEST_CAPACITY {
            admitted.push(state.request(20_000, 0));
        }

        let overload = state.request(20_000, 0);
        assert_eq!(overload.await, Ok(NetTicktimeReply::SystemLimit));
        assert_eq!(state.drain().len(), NET_TICKTIME_REQUEST_CAPACITY);

        drop(admitted);
    }
}
