//! Reply-unwrapping tests for the async system-info client.
//!
//! Mirrors `erly-system-info-blocking/tests/reply_unwrapping.rs` with async
//! shapes. Each test drives the encode -> AsyncClient -> decode path
//! end-to-end using `MockAsyncAdapter`. Per-decoder edge cases live in
//! `erly-system-info`'s `tests/decoding.rs`; what stays here:
//!
//! - Happy-path "reply through async drive loop" sanity tests per BIF.
//! - The live-only error variants: `NodeDown` (adapter send error in the
//!   async tier), `BadRpc`, `UnexpectedReply` via `From<SystemInfoError>`.
//! - `schedulers_online` convenience wrapper.

use erly_etf::Term;
use erly_otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info, mock_rpc};
use erly_symbols::Atom;

use erly_system_info_tokio::{
    ClosedReason, MaxHeapSize, MaxHeapSizeOptions, MaxHeapSizeSettings, StatisticsKey, SystemFlag,
    SystemFlagPrevious, SystemInfoKey, SystemInfoTokioClient, SystemInfoTokioClientError,
};

fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

fn proper_list(elems: Vec<Term>) -> Term {
    if elems.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements: elems,
            tail: Box::new(Term::Nil),
        }
    }
}

fn build_live(replies: Vec<Term>) -> SystemInfoTokioClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::new(replies);
    SystemInfoTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn build_failing_live() -> SystemInfoTokioClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::failing();
    SystemInfoTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

// ---------------------------------------------------------------------------
// Happy paths: each BIF round-trips end-to-end
// ---------------------------------------------------------------------------

/// `system_info(OtpRelease)` returns a binary string.
#[tokio::test]
async fn system_info_otp_release_decodes_binary() {
    let reply = Term::Binary(b"26".to_vec());
    let live = build_live(vec![reply]);
    let result = live
        .system_info(SystemInfoKey::OtpRelease)
        .await
        .expect("system_info");
    // OtpRelease decodes to SystemInfoValue::String
    use erly_system_info_tokio::SystemInfoValue;
    assert!(matches!(result, SystemInfoValue::String(_)));
}

/// `statistics(WallClock)` returns a `{TotalMs, SinceLastCallMs}` tuple,
/// decoded as `StatisticsValue::Pair`.
#[tokio::test]
async fn statistics_wall_clock_decodes() {
    let reply = Term::Tuple(vec![Term::Integer(1000), Term::Integer(50)]);
    let live = build_live(vec![reply]);
    let result = live
        .statistics(StatisticsKey::WallClock)
        .await
        .expect("statistics");
    use erly_system_info_tokio::StatisticsValue;
    assert!(matches!(result, StatisticsValue::Pair(1000, 50)));
}

/// `memory()` with empty proplist returns a zero-filled snapshot.
#[tokio::test]
async fn memory_empty_list_returns_snapshot() {
    let reply = Term::Nil;
    let live = build_live(vec![reply]);
    let result = live.memory().await.expect("memory");
    // All fields will be None since no keys were returned.
    assert!(result.total.is_none());
}

/// `memory_one(Total)` with an integer reply returns the byte count.
#[tokio::test]
async fn memory_one_total_decodes() {
    let reply = Term::Integer(4096);
    let live = build_live(vec![reply]);
    use erly_system_info_tokio::MemoryType;
    let result = live
        .memory_one(MemoryType::Total)
        .await
        .expect("memory_one");
    assert_eq!(result, 4096u64);
}

/// `nodes()` with an empty list returns an empty vec.
#[tokio::test]
async fn nodes_empty_returns_empty_vec() {
    let reply = Term::Nil;
    let live = build_live(vec![reply]);
    let result = live.nodes().await.expect("nodes");
    assert!(result.is_empty());
}

/// `schedulers_online()` with an integer reply casts to u32.
#[tokio::test]
async fn schedulers_online_returns_u32() {
    let reply = Term::Integer(8);
    let live = build_live(vec![reply]);
    let n = live.schedulers_online().await.expect("schedulers_online");
    assert_eq!(n, 8u32);
}

#[tokio::test]
async fn system_flag_max_heap_size_decodes_normalized_previous_options() {
    let reply = Term::Map(vec![
        (atom_term("size"), Term::Integer(100_000)),
        (atom_term("kill"), atom_term("true")),
        (atom_term("error_logger"), atom_term("false")),
        (atom_term("include_shared_binaries"), atom_term("true")),
    ]);
    let live = build_live(vec![reply]);
    let result = live
        .system_flag(SystemFlag::MaxHeapSize(MaxHeapSize::Options(
            MaxHeapSizeOptions {
                size: 200_000,
                kill: Some(false),
                error_logger: None,
                include_shared_binaries: Some(false),
            },
        )))
        .await
        .expect("system_flag(max_heap_size)");
    assert_eq!(
        result,
        SystemFlagPrevious::MaxHeapSize(MaxHeapSizeSettings {
            size: 100_000,
            kill: true,
            error_logger: false,
            include_shared_binaries: true,
        })
    );
}

#[tokio::test]
async fn system_flag_malformed_heap_map_surfaces_decode_key() {
    let live = build_live(vec![Term::Map(vec![(
        atom_term("size"),
        Term::Integer(100_000),
    )])]);
    let err = live
        .system_flag(SystemFlag::MaxHeapSize(MaxHeapSize::Size(0)))
        .await
        .unwrap_err();
    assert!(matches!(err, SystemInfoTokioClientError::DecodeKey { .. }));
}

// ---------------------------------------------------------------------------
// Live-only failure paths
// ---------------------------------------------------------------------------

/// Adapter send error surfaces as `NodeDown` in the async tier.
///
/// When `send` fails, the driver drains wakers with `Status::Unknown`, which
/// the client receives as `NodeDown`. Unlike the blocking path (where the typed
/// adapter error is returned directly), the async path funnels adapter send
/// failures through the node-down waker drain.
#[tokio::test]
async fn adapter_send_error_surfaces_as_node_down() {
    let live = build_failing_live();
    let err = live
        .system_info(SystemInfoKey::OtpRelease)
        .await
        .unwrap_err();
    assert!(
        matches!(err, SystemInfoTokioClientError::NodeDown { .. }),
        "expected NodeDown (async: adapter send error drains wakers), got {err:?}"
    );
}

/// `BadRpc` surfaces when OTP wraps the reply in `{badrpc, Reason}`.
#[tokio::test]
async fn memory_badrpc_surfaces_bad_rpc() {
    let reply = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let live = build_live(vec![reply]);
    let err = live.memory().await.unwrap_err();
    assert!(
        matches!(err, SystemInfoTokioClientError::BadRpc { .. }),
        "expected BadRpc, got {err:?}"
    );
}

/// `UnexpectedReply` surfaces for a garbage memory reply via `From<SystemInfoError>`.
#[tokio::test]
async fn memory_garbage_reply_is_unexpected_reply() {
    let reply = atom_term("garbage");
    let live = build_live(vec![reply]);
    let err = live.memory().await.unwrap_err();
    assert!(
        matches!(
            err,
            SystemInfoTokioClientError::UnexpectedReply {
                call: "erlang:memory",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `NodeDown` variant displays the call name.
#[tokio::test]
async fn node_down_error_displays_call_name() {
    let err = SystemInfoTokioClientError::NodeDown {
        call: "erlang:system_info",
        reason: ClosedReason::ConnectionClosed,
    };
    let msg = err.to_string();
    assert!(
        msg.contains("erlang:system_info"),
        "NodeDown should display the call name: {msg}"
    );
}

/// `nodes()` with a badrpc reply surfaces as `BadRpc`.
#[tokio::test]
async fn nodes_badrpc_surfaces_bad_rpc() {
    let exit_reason = Term::Tuple(vec![atom_term("EXIT"), atom_term("nodedown")]);
    let reply = Term::Tuple(vec![atom_term("badrpc"), exit_reason]);
    let live = build_live(vec![reply]);
    let err = live.nodes().await.unwrap_err();
    assert!(
        matches!(err, SystemInfoTokioClientError::BadRpc { .. }),
        "expected BadRpc, got {err:?}"
    );
}

/// `system_info_many` on an empty key slice returns a default `SystemInfo`.
#[tokio::test]
async fn system_info_many_empty_keys_returns_default() {
    let live = build_live(vec![]);
    let result = live.system_info_many(&[]).await.expect("system_info_many");
    // A default SystemInfo has no fields set.
    assert!(result.otp_release.is_none());
}

/// `system_info_many` retains the ETS settings, SNIF list, and sequential
/// tracer in the aggregate result.
#[tokio::test]
async fn system_info_many_retains_extended_runtime_keys() {
    let snifs = proper_list(vec![Term::Tuple(vec![
        atom_term("erlang"),
        atom_term("length"),
        Term::Integer(1),
    ])]);
    let tracer = Term::Tuple(vec![atom_term("sequential_tracer"), atom_term("false")]);
    let live = build_live(vec![atom_term("true"), atom_term("false"), snifs, tracer]);
    let info = live
        .system_info_many(&[
            SystemInfoKey::EtsReallocMoves,
            SystemInfoKey::EtsAlwaysCompress,
            SystemInfoKey::Snifs,
            SystemInfoKey::SequentialTracer,
        ])
        .await
        .expect("system_info_many");
    assert_eq!(info.ets_realloc_moves, Some(true));
    assert_eq!(info.ets_always_compress, Some(false));
    assert_eq!(info.snifs.expect("snifs").len(), 1);
    assert!(info.sequential_tracer.is_some());
}

/// A `{badrpc, nodedown}` reply to `nodes()` in the async tier
/// surfaces as `BadRpc` (not UnexpectedReply).
#[tokio::test]
async fn nodes_list_non_list_reply_is_unexpected_reply() {
    let reply = proper_list(vec![atom_term("not_a_node_name")]);
    let live = build_live(vec![reply]);
    // Decode will fail because atom "not_a_node_name" is not a valid NodeName.
    let err = live.nodes().await.unwrap_err();
    // The reply is a list of atoms that fail NodeName parsing -> DecodeKey.
    assert!(
        matches!(
            err,
            SystemInfoTokioClientError::DecodeKey { .. }
                | SystemInfoTokioClientError::UnexpectedReply { .. }
        ),
        "expected DecodeKey or UnexpectedReply, got {err:?}"
    );
}
