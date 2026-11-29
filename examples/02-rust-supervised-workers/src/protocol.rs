//! Messages exchanged with webhook workers.

use dreamvm::prelude::*;

/// Asks a worker to deliver one webhook event to a customer endpoint. This is a
/// call: the caller waits for a `DeliveryReceipt`.
#[derive(Clone, Debug, Encode, Decode, Request)]
#[term(tuple)]
#[reply(DeliveryReceipt)]
pub struct DeliverWebhook {
    pub event_id: u64,
    pub body: String,
    /// How the simulated customer endpoint answers this delivery.
    pub upstream: SimulatedUpstream,
}

/// Stands in for the customer's HTTP endpoint so the example runs offline.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Encode, Decode)]
pub enum SimulatedUpstream {
    /// Answers `202 Accepted`.
    Healthy,
    /// Answers with bytes the worker cannot parse.
    CorruptResponse,
}

/// The worker's reply after a successful delivery.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
#[term(tuple)]
pub struct DeliveryReceipt {
    pub event_id: u64,
    pub status: u16,
    /// Which worker instance delivered it: 1 for the first, 2 after one
    /// restart, and so on.
    pub worker_generation: u64,
}

/// Why a delivery failed in a way the worker cannot recover from in place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpstreamFailure {
    CorruptResponse,
}

impl UpstreamFailure {
    /// The exit reason the worker stops with, as callers and supervisors see it.
    pub const fn exit_reason(self) -> &'static str {
        match self {
            Self::CorruptResponse => "corrupt_upstream_response",
        }
    }
}
