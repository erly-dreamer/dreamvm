//! Reply-unwrapping tests and blocking-only failure-path coverage.
//!
//! The blocking wrapper's encode -> send -> decode chain connects end-to-end for
//! the three reply shapes: port list, port_info proplist, port_info single
//! item. Per-decoder edge cases live in `erly-port-info`'s
//! `tests/decoding.rs`; the drive-loop reentrancy and decode-error-recovery
//! guarantees live in `tests/lifecycle.rs`. What stays here:
//!
//! - Happy-path "reply through drive loop" sanity tests for each BIF.
//! - Blocking-only error variants the codec cannot exercise.

use erly_etf::Term;
use erly_otp_harness::mock::{MockAdapter, atom, atom_term, mock_peer_info, mock_rpc, proper_list};
use erly_symbols::{Pid, Port};

use erly_port_info_blocking::{Item, Locking, PortInfoClient, PortInfoClientError, PortInfoItem};

fn make_port() -> Port {
    Port::new(atom("nonode@nohost"), 1, 1)
}

fn make_pid() -> Pid {
    Pid::new(atom("nonode@nohost"), 0, 0, 1)
}

fn build_live(replies: Vec<Term>) -> PortInfoClient<MockAdapter> {
    let (adapter, _sent) = MockAdapter::new(replies);
    PortInfoClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn build_failing_live() -> PortInfoClient<MockAdapter> {
    let (adapter, _sent) = MockAdapter::failing();
    PortInfoClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn tuple2(a: Term, b: Term) -> Term {
    Term::Tuple(vec![a, b])
}

fn charlist(s: &str) -> Term {
    let elems: Vec<Term> = s
        .chars()
        .map(|c| {
            let n = c as u32;
            if n <= u8::MAX as u32 {
                Term::SmallInteger(n as u8)
            } else {
                Term::Integer(n as i32)
            }
        })
        .collect();
    if elems.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements: elems,
            tail: Box::new(Term::Nil),
        }
    }
}

// ---------------------------------------------------------------------------
// Happy paths: ports/0
// ---------------------------------------------------------------------------

/// `ports` with an empty reply returns an empty Vec.
#[test]
fn ports_empty_reply_returns_empty_vec() {
    let mut live = build_live(vec![Term::Nil]);
    let ports = live.ports().expect("ports");
    assert!(ports.is_empty());
}

/// `ports` with a port in the list returns it.
#[test]
fn ports_non_empty_reply_returns_ports() {
    let port = make_port();
    let reply = proper_list(vec![Term::Port(port.clone())]);
    let mut live = build_live(vec![reply]);
    let ports = live.ports().expect("ports");
    assert_eq!(ports.len(), 1);
    assert_eq!(ports[0], port);
}

// ---------------------------------------------------------------------------
// Happy paths: port_info/1
// ---------------------------------------------------------------------------

/// `info` with a minimal proplist returns populated `PortInfo`.
#[test]
fn info_minimal_proplist_decodes() {
    let port = make_port();
    let pid = make_pid();
    let reply = proper_list(vec![
        tuple2(atom_term("id"), Term::SmallInteger(1)),
        tuple2(atom_term("connected"), Term::Pid(pid.clone())),
        tuple2(atom_term("links"), Term::Nil),
        tuple2(atom_term("name"), charlist("my_port")),
        tuple2(atom_term("input"), Term::SmallInteger(0)),
        tuple2(atom_term("output"), Term::SmallInteger(0)),
    ]);
    let mut live = build_live(vec![reply]);
    let info = live.info(port).expect("info");
    assert_eq!(info.id, Some(1));
    assert_eq!(info.connected, Some(pid));
    assert_eq!(info.name, Some("my_port".to_owned()));
}

/// `info` returns `PortDead` when the port is not open.
#[test]
fn info_undefined_reply_returns_port_dead() {
    let port = make_port();
    let mut live = build_live(vec![atom_term("undefined")]);
    let err = live.info(port.clone()).unwrap_err();
    assert!(
        matches!(err, PortInfoClientError::PortDead { port: ref p } if *p == port),
        "expected PortDead, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Happy paths: port_info/2
// ---------------------------------------------------------------------------

/// `info_item(Id)` returns the id value.
#[test]
fn info_item_id_returns_some_id() {
    let port = make_port();
    let reply = tuple2(atom_term("id"), Term::SmallInteger(3));
    let mut live = build_live(vec![reply]);
    let result = live.info_item(port, Item::Id).expect("info_item");
    assert_eq!(result, Some(PortInfoItem::Id(3)));
}

/// `info_item` with undefined returns None.
#[test]
fn info_item_undefined_reply_returns_none() {
    let port = make_port();
    let mut live = build_live(vec![atom_term("undefined")]);
    let result = live.info_item(port, Item::Id).expect("info_item");
    assert!(result.is_none());
}

/// `info_item(RegisteredName)` with `[]` reply returns `Some(RegisteredName(None))`.
#[test]
fn info_item_registered_name_nil_returns_some_none() {
    let port = make_port();
    let mut live = build_live(vec![Term::Nil]);
    let result = live
        .info_item(port, Item::RegisteredName)
        .expect("info_item");
    assert_eq!(result, Some(PortInfoItem::RegisteredName(None)));
}

/// `info_item(Locking)` decodes correctly.
#[test]
fn info_item_locking_port_level() {
    let port = make_port();
    let reply = tuple2(atom_term("locking"), atom_term("port_level"));
    let mut live = build_live(vec![reply]);
    let result = live.info_item(port, Item::Locking).expect("info_item");
    assert_eq!(result, Some(PortInfoItem::Locking(Locking::PortLevel)));
}

// ---------------------------------------------------------------------------
// Malformed reply paths
// ---------------------------------------------------------------------------

/// `ports` with a `{badrpc, Reason}` reply surfaces as top-level `BadRpc`.
#[test]
fn ports_badrpc_reply_surfaces_as_top_level_bad_rpc() {
    let reply = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let mut live = build_live(vec![reply]);
    let err = live.ports().unwrap_err();
    assert!(
        matches!(
            err,
            PortInfoClientError::BadRpc {
                call: "erlang:ports",
                ..
            }
        ),
        "expected top-level BadRpc, got {err:?}"
    );
    assert!(
        err.to_string().contains("badrpc"),
        "error message should mention badrpc, got {err}"
    );
}

/// `ports` with a non-list, non-badrpc reply surfaces as `Codec(UnexpectedReply)`.
#[test]
fn ports_non_list_reply_is_codec_error() {
    // Use a bare atom that isn't `badrpc` so the codec's is_badrpc check
    // passes through to the success-shape match (which then surfaces
    // UnexpectedReply for the wrong shape).
    let reply = atom_term("not_a_list");
    let mut live = build_live(vec![reply]);
    let err = live.ports().unwrap_err();
    assert!(
        matches!(err, PortInfoClientError::Codec(_)),
        "expected Codec error, got {err:?}"
    );
}

/// `info` with a non-list / non-undefined reply surfaces as `Codec`.
#[test]
fn info_non_list_reply_is_codec_error() {
    let port = make_port();
    let reply = atom_term("not_a_list");
    let mut live = build_live(vec![reply]);
    let err = live.info(port).unwrap_err();
    assert!(
        matches!(err, PortInfoClientError::Codec(_)),
        "expected Codec error, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Blocking-only failure paths
// ---------------------------------------------------------------------------

/// Adapter `send` failure surfaces as `Adapter`.
#[test]
fn adapter_send_error_surfaces_as_adapter_variant() {
    let mut live = build_failing_live();
    let err = live.ports().unwrap_err();
    assert!(
        matches!(err, PortInfoClientError::Adapter(_)),
        "expected Adapter error, got {err:?}"
    );
}

/// `RpcTimeout` surfaces when no reply arrives. A short per-call timeout
/// (via `set_rpc_timeout`) keeps this fast so it runs by default rather
/// than waiting the 5s production default.
#[test]
fn rpc_timeout_surfaces_on_no_reply() {
    let mut live = build_live(vec![]); // No replies queued.
    live.set_rpc_timeout(std::time::Duration::from_millis(50));
    let err = live.ports().unwrap_err();
    assert!(
        matches!(err, PortInfoClientError::RpcTimeout { .. }),
        "expected RpcTimeout, got {err:?}"
    );
}

/// `NodeDown` variant displays the call name.
#[test]
fn node_down_error_displays_call_name() {
    let err = PortInfoClientError::NodeDown {
        call: "erlang:ports",
    };
    let msg = err.to_string();
    assert!(
        msg.contains("erlang:ports"),
        "NodeDown should display the call name: {msg}"
    );
}
