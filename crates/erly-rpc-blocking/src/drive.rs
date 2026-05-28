//! The blocking RPC drive loop.

use std::time::{Duration, Instant};

use erly_erldist::Adapter;
use erly_etf::Term;
use erly_rpc::{PendingId, Rpc, Status};

/// Largest single `poll` slice the loop waits, so it re-checks the deadline
/// and re-drains the `Rpc`'s outbound queue at least this often even when the
/// remaining budget is large.
const POLL_SLICE: Duration = Duration::from_millis(200);

/// Why a [`drive`] call did not return a reply.
///
/// Generic over the adapter's error type so the typed adapter error is
/// preserved (not stringified) for the caller to map into its own error.
#[derive(Debug, thiserror::Error)]
pub enum DriveError<E>
where
    E: std::error::Error + 'static,
{
    /// The per-call timeout elapsed before the reply arrived.
    #[error("RPC timed out before a reply arrived")]
    Timeout,
    /// The peer node went down -- the pending slot became
    /// [`Status::Unknown`] (e.g. after a `DistEvent::Closed`) before the
    /// reply arrived.
    #[error("peer node went down before the RPC completed")]
    NodeDown,
    /// The adapter's `send` or `poll` returned an error. The typed adapter
    /// error is carried as the chained source.
    #[error("adapter error: {0}")]
    Adapter(#[source] E),
}

/// Drive a single pending RPC to completion over a blocking [`Adapter`].
///
/// Repeats the loop every blocking RPC client needs: poll the adapter for
/// inbound events (bounded by the remaining budget and an internal slice),
/// feed them to the [`Rpc`], drain and send whatever the `Rpc` queued in
/// response, then check the pending slot. Returns the reply [`Term`] on
/// [`Status::Ready`], [`DriveError::NodeDown`] on [`Status::Unknown`], and
/// [`DriveError::Timeout`] once `timeout` is spent. Adapter `send` / `poll`
/// failures surface as [`DriveError::Adapter`] with the typed error intact.
///
/// `timeout` bounds the whole call. `pending_id` is the slot returned when the
/// envelope was enqueued on the `Rpc` (e.g. by `Rpc::call`). Consumers wrap
/// this to attach a call label and map [`DriveError`] into their own error
/// type.
pub fn drive<A: Adapter>(
    adapter: &mut A,
    rpc: &mut Rpc,
    pending_id: PendingId,
    timeout: Duration,
) -> Result<Term, DriveError<A::Error>> {
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            rpc.cancel(pending_id);
            return Err(DriveError::Timeout);
        }
        let events = adapter
            .poll(remaining.min(POLL_SLICE))
            .map_err(DriveError::Adapter)?;
        for ev in &events {
            rpc.on_event(ev);
        }
        // A reply that arrived wins over a connection close in the same event
        // batch. OTP's `gen:call` selects the reply arm before the
        // `noconnection` DOWN and `demonitor(flush)` purges the DOWN
        // (`gen.erl` do_call), so a reply the remote computed and sent is
        // delivered even when the link drops simultaneously. `on_disconnect`
        // preserves `Ready` entries for exactly this reason, so poll our
        // pending id BEFORE the close short-circuit below.
        match rpc.poll(pending_id) {
            Status::Ready(reply) => return Ok(reply),
            // Drained by `on_event(Closed) -> on_disconnect`: no reply arrived.
            Status::Unknown => return Err(DriveError::NodeDown),
            Status::Pending => {}
        }
        // Short-circuit if the channel closed: the adapter's `send` will
        // reject any queued auto-reply with its own closed error type,
        // which would surface as `Adapter(_)` instead of `NodeDown`,
        // breaking the consistent post-close shape the cluster/-live
        // wrappers rely on.
        if rpc.close_reason().is_some() {
            return Err(DriveError::NodeDown);
        }
        while let Some(out) = rpc.take_outbound() {
            adapter.send(out).map_err(DriveError::Adapter)?;
        }
        if Instant::now() >= deadline {
            rpc.cancel(pending_id);
            return Err(DriveError::Timeout);
        }
    }
}
