//! Live-only failure-path coverage and a small lifecycle-wrapper sanity test.
//!
//! Per-decoder edge cases live in `erly-system-info`'s `tests/decoding.rs`;
//! drive-loop reentrancy and decode-error recovery live in
//! `tests/lifecycle.rs`. What stays here:
//!
//! - The three live-only error variants the codec cannot exercise:
//!   `Adapter`, `RpcTimeout`, and `NodeDown`.
//! - `schedulers_online_returns_u32`: a thin convenience wrapper around
//!   `system_info(SchedulersOnline)` -- the cast / convenience path is a
//!   live-wrapper concern, not a codec one.
//! - `unexpected_reply_memory_non_list`: the codec covers the non-list
//!   shape directly in `erly-system-info/tests/decoding.rs`; the live
//!   test stays as the one site exercising `From<SystemInfoError>` for
//!   the `UnexpectedReply` arm end-to-end through the drive loop.

use erly_etf::{BigInt, Sign, Term};
use erly_otp_harness::mock::{MockAdapter, atom_term, mock_peer_info, mock_rpc, proper_list};
use erly_system_info_blocking::{SystemInfoClient, SystemInfoClientError, SystemInfoKey};

fn build_live(replies: Vec<Term>) -> SystemInfoClient<MockAdapter> {
    let (adapter, _sent) = MockAdapter::new(replies);
    SystemInfoClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn build_failing_live() -> SystemInfoClient<MockAdapter> {
    let (adapter, _sent) = MockAdapter::failing();
    SystemInfoClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn uint(n: i32) -> Term {
    Term::Integer(n)
}

// ---------------------------------------------------------------------------
// Live-only failure paths
// ---------------------------------------------------------------------------

/// `NodeDown` fires in practice when the dist channel closes mid-call.
/// Construct the variant directly to assert its `Display` carries the call name.
#[test]
fn node_down_error_displays_call_name() {
    let err = SystemInfoClientError::NodeDown {
        call: "erlang:system_info",
    };
    let msg = err.to_string();
    assert!(
        msg.contains("erlang:system_info"),
        "NodeDown should display the call name: {msg}"
    );
}

/// `RpcTimeout` surfaces when no reply arrives. A short per-call timeout
/// (via `set_rpc_timeout`) keeps this fast so it runs by default rather
/// than waiting the 5s production default.
#[test]
fn rpc_timeout_surfaces_on_no_reply() {
    let mut live = build_live(vec![]); // No replies -- poll always returns empty.
    live.set_rpc_timeout(std::time::Duration::from_millis(50));
    let err = live.system_info(SystemInfoKey::OtpRelease).unwrap_err();
    assert!(
        matches!(err, SystemInfoClientError::RpcTimeout { .. }),
        "expected RpcTimeout, got {err:?}"
    );
}

/// `Adapter` `send` failure surfaces as `SystemInfoClientError::Adapter`.
#[test]
fn adapter_send_error_surfaces_as_adapter_variant() {
    let mut live = build_failing_live();
    let err = live.system_info(SystemInfoKey::OtpRelease).unwrap_err();
    assert!(
        matches!(err, SystemInfoClientError::Adapter(_)),
        "expected Adapter error, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Live-wrapper sanity
// ---------------------------------------------------------------------------

/// The codec covers the non-list shape directly
/// (`memory_non_list_is_unexpected` in `erly-system-info`). This test
/// stays as the one site exercising `From<SystemInfoError>` for the
/// `UnexpectedReply` arm end-to-end through the drive loop -- i.e. that
/// `call` survives the conversion and surfaces as
/// `SystemInfoClientError::UnexpectedReply`.
#[test]
fn unexpected_reply_memory_non_list() {
    let mut live = build_live(vec![atom_term("garbage")]);
    let err = live.memory().unwrap_err();
    assert!(
        matches!(
            err,
            SystemInfoClientError::UnexpectedReply {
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

/// `system_info_many` retains the ETS settings, SNIF list, and sequential
/// tracer in the aggregate result.
#[test]
fn system_info_many_retains_extended_runtime_keys() {
    let snifs = proper_list(vec![Term::Tuple(vec![
        atom_term("erlang"),
        atom_term("length"),
        uint(1),
    ])]);
    let tracer = Term::Tuple(vec![atom_term("sequential_tracer"), atom_term("false")]);
    let mut live = build_live(vec![atom_term("true"), atom_term("false"), snifs, tracer]);
    let info = live
        .system_info_many(&[
            SystemInfoKey::EtsReallocMoves,
            SystemInfoKey::EtsAlwaysCompress,
            SystemInfoKey::Snifs,
            SystemInfoKey::SequentialTracer,
        ])
        .expect("system_info_many");
    assert_eq!(info.ets_realloc_moves, Some(true));
    assert_eq!(info.ets_always_compress, Some(false));
    assert_eq!(info.snifs.expect("snifs").len(), 1);
    assert!(info.sequential_tracer.is_some());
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
        matches!(err, SystemInfoClientError::DecodeKey { .. }),
        "expected DecodeKey for out-of-range scheduler count, got {err:?}"
    );
}
