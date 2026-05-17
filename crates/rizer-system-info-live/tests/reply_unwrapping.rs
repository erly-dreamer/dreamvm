//! Live-only failure-path coverage and a small lifecycle-wrapper sanity test.
//!
//! Per-decoder edge cases live in `rizer-system-info`'s `tests/decoding.rs`;
//! drive-loop reentrancy and decode-error recovery live in
//! `tests/lifecycle.rs`. What stays here:
//!
//! - The four live-only error variants the codec cannot exercise:
//!   `Adapter`, `RpcTimeout`, `NodeDown`, and `RpcEncode` (the
//!   `From<RpcEncodeError>` conversion).
//! - `schedulers_online_returns_u32`: a thin convenience wrapper around
//!   `system_info(SchedulersOnline)` -- the cast / convenience path is a
//!   live-wrapper concern, not a codec one.
//! - `unexpected_reply_memory_non_list`: the codec covers the non-list
//!   shape directly in `rizer-system-info/tests/decoding.rs`; the live
//!   test stays as the one site exercising `From<SystemInfoError>` for
//!   the `UnexpectedReply` arm end-to-end through the drive loop.

use rizer_etf::{BigInt, Sign, Term};
use rizer_otp_harness::mock::{MockAdapter, atom_term, mock_peer_info, mock_rpc};
use rizer_rpc::{LocalCaller, Rpc};
use rizer_symbols::NodeName;

use rizer_system_info_live::{SystemInfoKey, SystemInfoLive, SystemInfoLiveError};

fn build_live(replies: Vec<Term>) -> SystemInfoLive<MockAdapter> {
    let (adapter, _sent) = MockAdapter::new(replies);
    SystemInfoLive::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn build_failing_live() -> SystemInfoLive<MockAdapter> {
    let (adapter, _sent) = MockAdapter::failing();
    SystemInfoLive::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn uint(n: i32) -> Term {
    Term::Integer(n)
}

// ---------------------------------------------------------------------------
// Live-only failure paths
// ---------------------------------------------------------------------------

/// `RpcEncode`: `LocalCaller { creation: 0 }` makes `Rpc::new` return
/// `RpcEncodeError::InvalidLocalCreation`. The `From` impl wraps it into
/// `SystemInfoLiveError::RpcEncode`.
#[test]
fn rpc_encode_fires_for_creation_zero() {
    let local_node = NodeName::parse("rizer@127.0.0.1").unwrap();
    let local_caller = LocalCaller {
        node: local_node,
        creation: 0,
    };
    let result = Rpc::new(local_caller, false);
    let rpc_err = result.unwrap_err();
    let wrapped: SystemInfoLiveError = rpc_err.into();
    assert!(
        matches!(wrapped, SystemInfoLiveError::RpcEncode(_)),
        "expected RpcEncode, got {wrapped:?}"
    );
}

/// `NodeDown` fires in practice when the dist channel closes mid-call.
/// Construct the variant directly to assert its `Display` carries the call name.
#[test]
fn node_down_error_displays_call_name() {
    let err = SystemInfoLiveError::NodeDown {
        call: "erlang:system_info",
    };
    let msg = err.to_string();
    assert!(
        msg.contains("erlang:system_info"),
        "NodeDown should display the call name: {msg}"
    );
}

/// `RpcTimeout`: the adapter never returns events so the poll loop times out.
#[test]
#[ignore = "slow: waits for the 5-second RPC timeout to elapse"]
fn rpc_timeout_surfaces_on_no_reply() {
    let mut live = build_live(vec![]); // No replies -- poll always returns empty.
    let err = live.system_info(SystemInfoKey::OtpRelease).unwrap_err();
    assert!(
        matches!(err, SystemInfoLiveError::RpcTimeout { .. }),
        "expected RpcTimeout, got {err:?}"
    );
}

/// `Adapter` `send` failure surfaces as `SystemInfoLiveError::Adapter`.
#[test]
fn adapter_send_error_surfaces_as_adapter_variant() {
    let mut live = build_failing_live();
    let err = live.system_info(SystemInfoKey::OtpRelease).unwrap_err();
    assert!(
        matches!(err, SystemInfoLiveError::Adapter(_)),
        "expected Adapter error, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Live-wrapper sanity
// ---------------------------------------------------------------------------

/// The codec covers the non-list shape directly
/// (`memory_non_list_is_unexpected` in `rizer-system-info`). This test
/// stays as the one site exercising `From<SystemInfoError>` for the
/// `UnexpectedReply` arm end-to-end through the drive loop -- i.e. that
/// `call` survives the conversion and surfaces as
/// `SystemInfoLiveError::UnexpectedReply`.
#[test]
fn unexpected_reply_memory_non_list() {
    let mut live = build_live(vec![atom_term("garbage")]);
    let err = live.memory().unwrap_err();
    assert!(
        matches!(
            err,
            SystemInfoLiveError::UnexpectedReply {
                call: "erlang:memory",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `schedulers_online()` is a thin convenience wrapper that casts the
/// `system_info(SchedulersOnline)` result to `u32`. The cast is a live-wrapper
/// concern, not a codec one.
#[test]
fn schedulers_online_returns_u32() {
    let mut live = build_live(vec![uint(8)]);
    let n = live.schedulers_online().unwrap();
    assert_eq!(n, 8u32);
}

/// `schedulers_online()` rejects a reply that is a valid `u64` but exceeds
/// `u32::MAX`. The BEAM encodes large integers as `BigInt` on the wire; the
/// codec propagates the value as `SystemInfoValue::UnsignedInteger(u64)`, so
/// the live wrapper must check the range before casting.
///
/// Value encoded: `u32::MAX as u64 + 1 = 4_294_967_296` (little-endian BigInt,
/// 5 bytes: `[0x00, 0x00, 0x00, 0x00, 0x01]`).
#[test]
fn schedulers_online_rejects_value_exceeding_u32_max() {
    // 4_294_967_296 = 0x1_0000_0000 little-endian: [0x00, 0x00, 0x00, 0x00, 0x01]
    let large_bigint = Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits: vec![0x00, 0x00, 0x00, 0x00, 0x01],
    });
    let mut live = build_live(vec![large_bigint]);
    let err = live.schedulers_online().unwrap_err();
    assert!(
        matches!(err, SystemInfoLiveError::DecodeKey { .. }),
        "expected DecodeKey for out-of-range scheduler count, got {err:?}"
    );
}
