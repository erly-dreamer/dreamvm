//! Connect-time gleader bootstrap timeout.
//!
//! `FprofTokioClient::connect` issues a synchronous `whereis(user)` RPC
//! against the raw async adapter before the `AsyncClient` driver task (and
//! its per-call deadline) exists. A slow or overloaded peer that never
//! answers must not hang `connect` forever -- the bootstrap is bounded by
//! fprof's round-trip budget.
//!
//! `MockAsyncAdapter::new(vec![])` never delivers a reply, so the bootstrap
//! drive loop would spin indefinitely without the bound. The test asserts
//! the bootstrap returns `RpcTimeout` within a short override window.

use std::time::Duration;

use erly_fprof_tokio::_internals::bootstrap_gleader_on_rpc;
use erly_fprof_tokio::FprofTokioClientError;
use erly_otp_harness::mock_async::{MockAsyncAdapter, mock_rpc};

#[tokio::test]
async fn bootstrap_times_out_when_peer_never_replies() {
    // Adapter that records the whereis send but never produces a reply: the
    // drive loop's `rpc.poll` stays `Pending` on every iteration.
    let (mut adapter, _sent) = MockAsyncAdapter::new(vec![]);
    let mut rpc = mock_rpc();

    // Wrap the whole bootstrap in an outer guard far larger than the inner
    // bound so a regression (lost bound -> infinite loop) fails the test
    // instead of hanging the suite.
    let outer = tokio::time::timeout(
        Duration::from_secs(5),
        bootstrap_gleader_on_rpc(&mut adapter, &mut rpc, Duration::from_millis(50)),
    )
    .await
    .expect("bootstrap must observe its own bound and return, not hang");

    match outer {
        Err(FprofTokioClientError::RpcTimeout { call }) => {
            assert!(
                call.contains("whereis"),
                "timeout should name the bootstrap call, got {call:?}"
            );
        }
        other => panic!("expected RpcTimeout from bounded bootstrap, got {other:?}"),
    }
}
