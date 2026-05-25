//! Reply-shape unwrapping tests for the async instrument client.
//!
//! Mirrors `rizer-instrument-blocking/tests/reply_unwrapping.rs` with async
//! shapes. Uses `MockAsyncAdapter` to exercise the encode -> AsyncClient ->
//! decode path end-to-end. Per-decoder edge cases live in `rizer-instrument`'s
//! own tests.
//!
//! What stays here:
//! - `allocations()` `{ok, _}` reply -> decoded `Allocations`.
//! - `allocations()` `{error, not_enabled}` -> `NotEnabled`.
//! - `allocations()` unexpected shape -> `UnexpectedReply`.
//! - `allocations()` `{badrpc, _}` -> `BadRpc`.
//! - `carriers()` `{ok, _}` reply -> decoded `Carriers`.
//! - `carriers()` `{error, not_enabled}` -> `NotEnabled`.
//! - `carriers()` `{badrpc, _}` -> `BadRpc`.
//! - `NodeDown` (adapter send error in async tier drains wakers).

use rizer_etf::Term;
use rizer_instrument_tokio::{
    AllocationsOptions, CarriersOptions, InstrumentTokioClient, InstrumentTokioClientError,
};
use rizer_otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info, mock_rpc};
use rizer_symbols::Atom;

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

fn atom_term(s: &str) -> Term {
    Term::Atom(atom(s))
}

fn badrpc(reason: Term) -> Term {
    Term::Tuple(vec![atom_term("badrpc"), reason])
}

fn build_live(replies: Vec<Term>) -> InstrumentTokioClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::new(replies);
    InstrumentTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn build_failing_live() -> InstrumentTokioClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::failing();
    InstrumentTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

/// Build a minimal valid `allocations` reply: `{ok, {HistStart, UnscannedSize, #{}}}`.
fn valid_allocations_reply() -> Term {
    Term::Tuple(vec![
        atom_term("ok"),
        Term::Tuple(vec![
            Term::SmallInteger(128), // histogram_start
            Term::SmallInteger(0),   // unscanned_size
            Term::Map(vec![]),       // empty origins map
        ]),
    ])
}

/// Build a minimal valid `carriers` reply: `{ok, {HistStart, []}}`.
fn valid_carriers_reply() -> Term {
    Term::Tuple(vec![
        atom_term("ok"),
        Term::Tuple(vec![
            Term::SmallInteger(128), // histogram_start
            Term::Nil,               // empty carriers list
        ]),
    ])
}

// ---------------------------------------------------------------------------
// allocations() reply paths
// ---------------------------------------------------------------------------

#[tokio::test]
async fn allocations_ok_reply_decodes() {
    let live = build_live(vec![valid_allocations_reply()]);
    let result = live.allocations(&AllocationsOptions::default()).await;
    assert!(result.is_ok(), "expected Ok, got {result:?}");
}

#[tokio::test]
async fn allocations_not_enabled_surfaces_not_enabled() {
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("not_enabled")]);
    let live = build_live(vec![reply]);
    let err = live
        .allocations(&AllocationsOptions::default())
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            InstrumentTokioClientError::NotEnabled {
                call: "instrument:allocations"
            }
        ),
        "expected NotEnabled, got {err:?}"
    );
}

#[tokio::test]
async fn allocations_bare_atom_is_unexpected() {
    let live = build_live(vec![atom_term("yolo")]);
    let err = live
        .allocations(&AllocationsOptions::default())
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            InstrumentTokioClientError::UnexpectedReply {
                call: "instrument:allocations",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[tokio::test]
async fn allocations_badrpc_surfaces_badrpc() {
    let reply = badrpc(atom_term("nodedown"));
    let live = build_live(vec![reply]);
    let err = live
        .allocations(&AllocationsOptions::default())
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            InstrumentTokioClientError::BadRpc {
                call: "instrument:allocations",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[tokio::test]
async fn allocations_unexpected_error_reason_surfaces_unexpected() {
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("some_other_reason")]);
    let live = build_live(vec![reply]);
    let err = live
        .allocations(&AllocationsOptions::default())
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            InstrumentTokioClientError::UnexpectedReply {
                call: "instrument:allocations",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// carriers() reply paths
// ---------------------------------------------------------------------------

#[tokio::test]
async fn carriers_ok_reply_decodes() {
    let live = build_live(vec![valid_carriers_reply()]);
    let result = live.carriers(&CarriersOptions::default()).await;
    assert!(result.is_ok(), "expected Ok, got {result:?}");
}

#[tokio::test]
async fn carriers_not_enabled_surfaces_not_enabled() {
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("not_enabled")]);
    let live = build_live(vec![reply]);
    let err = live
        .carriers(&CarriersOptions::default())
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            InstrumentTokioClientError::NotEnabled {
                call: "instrument:carriers"
            }
        ),
        "expected NotEnabled, got {err:?}"
    );
}

#[tokio::test]
async fn carriers_badrpc_surfaces_badrpc() {
    let reply = badrpc(atom_term("nodedown"));
    let live = build_live(vec![reply]);
    let err = live
        .carriers(&CarriersOptions::default())
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            InstrumentTokioClientError::BadRpc {
                call: "instrument:carriers",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[tokio::test]
async fn carriers_bare_atom_is_unexpected() {
    let live = build_live(vec![atom_term("nope")]);
    let err = live
        .carriers(&CarriersOptions::default())
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            InstrumentTokioClientError::UnexpectedReply {
                call: "instrument:carriers",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// NodeDown -- adapter send error drains wakers
// ---------------------------------------------------------------------------

#[tokio::test]
async fn node_down_surfaces_node_down() {
    let live = build_failing_live();
    let err = live
        .allocations(&AllocationsOptions::default())
        .await
        .unwrap_err();
    // Adapter send error: the driver drains wakers with Status::Unknown
    // before exiting, so this surfaces as NodeDown rather than Adapter.
    assert!(
        matches!(err, InstrumentTokioClientError::NodeDown { .. }),
        "expected NodeDown on adapter send failure, got {err:?}"
    );
}
