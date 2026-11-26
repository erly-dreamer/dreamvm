use std::time::Duration;

use dreamvm_test_support::otp_harness::mock_async::{MockAsyncAdapter, mock_rpc};
use erly_inspect::fprof::tokio::_internals::bootstrap_gleader_on_rpc;
use erly_inspect::fprof::tokio::FprofTokioClientError;

#[tokio::test]
async fn bootstrap_times_out_when_peer_never_replies() {
    // Adapter that records the whereis send but never produces a reply: the
    // drive loop's `rpc.poll` stays `Pending` on every iteration.
    let (mut adapter, _sent) = MockAsyncAdapter::new(vec![]);
    let mut rpc = mock_rpc();

    let budget = Duration::from_millis(50);
    let start = std::time::Instant::now();

    // Wrap the whole bootstrap in an outer guard far larger than the inner
    // bound so a regression (lost bound -> infinite loop) fails the test
    // instead of hanging the suite.
    let outer = tokio::time::timeout(
        Duration::from_secs(5),
        bootstrap_gleader_on_rpc(&mut adapter, &mut rpc, budget),
    )
    .await
    .expect("bootstrap must observe its own bound and return, not hang");
    let elapsed = start.elapsed();

    match outer {
        Err(FprofTokioClientError::RpcTimeout { call }) => {
            assert!(
                call.contains("whereis"),
                "timeout should name the bootstrap call, got {call:?}"
            );
        }
        other => panic!("expected RpcTimeout from bounded bootstrap, got {other:?}"),
    }
    assert!(
        elapsed >= Duration::from_millis(40) && elapsed < Duration::from_secs(4),
        "expected configured 50ms budget to govern bootstrap timeout (got {elapsed:?})"
    );
}
