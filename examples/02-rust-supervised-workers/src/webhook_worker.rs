//! A webhook delivery worker, written as a typed DREAM service.
//!
//! The worker posts each event to the customer's endpoint and parses the
//! answer. When the answer is garbage, the worker does not try to repair its
//! own state. It stops with an error reason, and its supervisor starts a fresh
//! worker in its place.

use dreamvm::prelude::*;

use crate::protocol::{DeliverWebhook, DeliveryReceipt, SimulatedUpstream, UpstreamFailure};

pub struct WebhookWorker {
    /// 1 for the first instance; each restart builds a new worker with the
    /// next number.
    generation: u64,
}

impl WebhookWorker {
    pub fn new(generation: u64) -> Self {
        Self { generation }
    }
}

impl TypedGenServer for WebhookWorker {
    type Calls = DeliverWebhook;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<DeliverWebhook> for WebhookWorker {
    fn handle_call(
        &mut self,
        request: DeliverWebhook,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<DeliveryReceipt, Self> {
        match post_to_endpoint(&request) {
            Ok(status) => TypedCallReply::Reply(DeliveryReceipt {
                event_id: request.event_id,
                status,
                worker_generation: self.generation,
            }),
            // Stop without replying. The caller's call fails with this reason,
            // and the supervisor decides whether to restart the worker.
            Err(failure) => TypedCallReply::stop_noreply(failure.exit_reason()),
        }
    }
}

/// Stands in for an HTTP POST: returns the status code from a parsed response.
fn post_to_endpoint(request: &DeliverWebhook) -> Result<u16, UpstreamFailure> {
    let raw_response: &[u8] = match request.upstream {
        SimulatedUpstream::Healthy => b"HTTP/1.1 202 Accepted",
        SimulatedUpstream::CorruptResponse => b"\x00\x13garbled",
    };
    parse_status(raw_response).ok_or(UpstreamFailure::CorruptResponse)
}

/// Reads the status code from `HTTP/1.1 <code> <reason>`.
fn parse_status(raw_response: &[u8]) -> Option<u16> {
    let text = std::str::from_utf8(raw_response).ok()?;
    let code = text.strip_prefix("HTTP/1.1 ")?.split(' ').next()?;
    code.parse().ok()
}
