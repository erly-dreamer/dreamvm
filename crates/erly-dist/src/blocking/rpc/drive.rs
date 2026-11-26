//! The blocking RPC drive loop.

use std::time::{Duration, Instant};

use crate::Adapter;
use crate::blocking::internal::deadline_after;
use crate::rpc::{PendingId, Rpc, Status};
use erly_etf::Term;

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
/// Runs the loop common to every blocking RPC client: poll the adapter for
/// inbound events (bounded by the remaining budget and an internal slice),
/// feed them to the [`Rpc`], drain and send whatever the `Rpc` queued in
/// response, then check the pending slot. Returns the reply [`Term`] on
/// [`Status::Ready`], [`DriveError::NodeDown`] on [`Status::Unknown`], and
/// [`DriveError::Timeout`] once `timeout` is spent. Adapter `send` / `poll`
/// failures surface as [`DriveError::Adapter`] with the typed error intact.
///
/// `timeout` is the reply-wait budget: the drive checks the remaining time
/// between driver steps, so waiting for the reply cannot outlive it.
/// Individual `adapter.send` calls are not deadline-capped by it -- neither
/// the automatic-reply sends inside the loop nor the final post-drive drain;
/// a blocking send past the deadline is bounded only by the adapter. The
/// budget starts when this function is called and does not cover the
/// caller's request construction or the initial send that precedes it.
/// `pending_id` is the slot returned when the
/// envelope was enqueued on the `Rpc` (e.g. by `Rpc::call`). Callers wrap
/// this to attach a call label and map [`DriveError`] into their own error
/// type.
///
/// On any return the loop retires the state the call owned: automatic
/// responses queued by the final event batch are sent best-effort, and an
/// error return cancels the pending slot so the client cannot retain a
/// correlation for a call it will never poll again.
pub fn drive<A: Adapter>(
    adapter: &mut A,
    rpc: &mut Rpc,
    pending_id: PendingId,
    timeout: Duration,
) -> Result<Term, DriveError<A::Error>> {
    // Saturating deadline: `Instant::now() + timeout` panics on overflow for
    // caller-supplied durations beyond `Instant`'s representable range, and
    // the panic would fire after the request already crossed the adapter.
    // `deadline_after` caps at the same ten-year horizon the acceptors use.
    let deadline = deadline_after(timeout);
    let result = drive_inner(adapter, rpc, pending_id, deadline);
    // Terminal exit: automatic responses the final batch queued (a `noproc`
    // monitor answer, typically) still belong on the wire. Best-effort: the
    // outcome being returned is already determined, and a drain failure means
    // the connection is dying anyway.
    while let Some(out) = rpc.take_outbound() {
        let _ = adapter.send(out);
    }
    if result.is_err() {
        // Retire the selected correlation on every terminal client return:
        // the caller treats the call as finished, so no late reply may
        // resolve it afterwards. Cancel removes the pending entry and its
        // index entries, so the late reply finds nothing to match and is
        // dropped.
        rpc.cancel(pending_id);
    }
    result
}

fn drive_inner<A: Adapter>(
    adapter: &mut A,
    rpc: &mut Rpc,
    pending_id: PendingId,
    deadline: Instant,
) -> Result<Term, DriveError<A::Error>> {
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            // A reply may have landed in the adapter's inbound buffer
            // during the previous iteration's send drain; drain it once
            // more before declaring Timeout. Mirrors gen.erl do_call,
            // which selects the reply arm in the same receive that
            // observes the timeout.
            return finalize_on_deadline(adapter, rpc, pending_id);
        }
        let events = adapter
            .poll(remaining.min(POLL_SLICE))
            .map_err(DriveError::Adapter)?;
        for ev in events {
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
            // Same race as the top-of-loop branch: the peer's reply may
            // have arrived in the OS receive buffer while the auto-reply
            // drain was running. Drain it before declaring Timeout, the
            // same way gen.erl do_call selects the reply arm in the same
            // receive that observes the timeout.
            return finalize_on_deadline(adapter, rpc, pending_id);
        }
    }
}

/// Final non-blocking receive before declaring [`DriveError::Timeout`].
///
/// A reply the peer already sent may be sitting in the OS receive buffer when
/// the deadline fires: between the previous `poll` and the deadline check, the
/// peer's reply can land while the loop is inside `take_outbound` /
/// `adapter.send`. OTP's `gen:call` (gen.erl `do_call/4`) avoids this race by
/// selecting the reply arm in the same `receive` that observes the timeout, so
/// a reply the remote already computed is never lost to a coincident deadline.
///
/// One non-blocking `poll(ZERO)` performs a single non-blocking transport
/// read, feeds whatever it and the adapter's decoded-event queue held to the
/// `Rpc`, then re-checks the pending slot. The `Ready` and `Unknown` arms take
/// precedence over `Timeout` for exactly the same reason as the in-loop
/// match: a reply we already received is observable data, not the race the
/// deadline check is for.
fn finalize_on_deadline<A: Adapter>(
    adapter: &mut A,
    rpc: &mut Rpc,
    pending_id: PendingId,
) -> Result<Term, DriveError<A::Error>> {
    let events = adapter.poll(Duration::ZERO).map_err(DriveError::Adapter)?;
    for ev in events {
        rpc.on_event(ev);
    }
    match rpc.poll(pending_id) {
        Status::Ready(reply) => Ok(reply),
        Status::Unknown => Err(DriveError::NodeDown),
        Status::Pending => {
            rpc.cancel(pending_id);
            Err(DriveError::Timeout)
        }
    }
}
