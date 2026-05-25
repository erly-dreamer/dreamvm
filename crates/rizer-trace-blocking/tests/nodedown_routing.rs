//! `Status::Unknown` -> `TraceClientError::NodeDown` routing test.
//!
//! rizer-trace-blocking is lifecycle-oriented rather than BIF-query-oriented
//! (ADR 0017 carve-out), so its mock-driven tests use a local
//! fire-and-forget adapter in `cleanup.rs`. The harness's
//! `MockAdapter::dropping_after_send` plugs in via the same
//! `Adapter` trait and exercises the `drive_pending` routing path
//! through `TraceClient::trace`'s first setup RPC (`dbg:trace_port`).

use rizer_otp_harness::mock::{MockAdapter, mock_peer_info, mock_rpc};
use rizer_trace_blocking::{
    Limits, ProcessFlags, ProcessSelector, Recipe, TraceClient, TraceClientError,
};

/// `Status::Unknown` -> `TraceClientError::NodeDown` routing path.
/// `MockAdapter::dropping_after_send` records the outgoing call
/// envelope, then on the next `poll` emits `DistEvent::Closed`.
/// `Rpc::on_event` handles `Closed` by calling `on_disconnect()`
/// internally, draining pending state; `rpc.poll(pending_id)` then
/// returns `Status::Unknown`, which `drive_pending` surfaces as
/// `NodeDown { call }`.
#[test]
fn channel_close_after_send_surfaces_as_nodedown() {
    let (adapter, _sent) = MockAdapter::dropping_after_send();
    let mut live = TraceClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let recipe = Recipe {
        patterns: vec![],
        processes: ProcessSelector::All,
        flags: ProcessFlags::default(),
        limits: Limits::default(),
    };
    let err = live
        .trace(&recipe)
        .err()
        .expect("trace() must fail after channel closure");
    assert!(
        matches!(err, TraceClientError::NodeDown { .. }),
        "expected NodeDown after channel closure, got {err:?}"
    );
}
