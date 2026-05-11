//! Lifecycle-shape sanity tests: the live wrapper's encode -> send -> decode
//! chain connects end-to-end for the two reply envelopes the BIFs use --
//! `undefined` -> `None` and `{ok, Value}` -> `Some(...)`.
//!
//! Per-decoder edge cases live in `rizer-app-runtime`'s `tests/decoding.rs`;
//! the drive-loop reentrancy and decode-error-recovery guarantees live in
//! `tests/lifecycle.rs`. This file is intentionally short.

use rizer_etf::Term;
use rizer_otp_harness::mock::{
    MockAdapter, atom, atom_term, charlist, mock_peer_info, mock_rpc, ok_reply, proper_list,
};

use rizer_app_runtime_live::AppRuntimeLive;

fn build_live(replies: Vec<Term>) -> AppRuntimeLive<MockAdapter> {
    let (adapter, _sent) = MockAdapter::new(replies);
    AppRuntimeLive::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

/// `undefined` envelope flows through the drive loop and surfaces as `None`.
#[test]
fn get_all_key_undefined_returns_none() {
    let mut live = build_live(vec![atom_term("undefined")]);
    let result = live.get_all_key(atom("no_such_app")).expect("get_all_key");
    assert!(result.is_none());
}

/// `{ok, Value}` envelope flows through the drive loop and surfaces as `Some(_)`.
#[test]
fn get_all_key_ok_returns_some_app_keys() {
    let kv_list = proper_list(vec![
        Term::Tuple(vec![atom_term("vsn"), charlist("1.0.0")]),
        Term::Tuple(vec![atom_term("env"), Term::Nil]),
    ]);
    let reply = ok_reply(kv_list);
    let mut live = build_live(vec![reply]);
    let result = live.get_all_key(atom("myapp")).expect("get_all_key");
    let keys = result.expect("should be Some");
    assert_eq!(keys.vsn.as_deref(), Some("1.0.0"));
}
