//! Real-OTP integration tests for `rizer-persistent-term-live`.
//!
//! Tests self-skip via `OtpFixture::start` returning `None` when
//! `epmd`/`erl` are absent. Run directly:
//!   cargo test -p rizer-persistent-term-live --test realotp
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain). If either binary is absent the harness skips the test
//! gracefully.
//!
//! Per the scope doc Definition of done:
//! - `info()` returns a `PersistentTermInfo` with `count >= 0` and `memory > 0`.
//! - `get_all()` returns a `Vec<(Term, Term)>` (may be empty on a fresh peer;
//!   that is fine).
//! - `get_with_default(absent_key, default_term)` returns the default term,
//!   since the key does not exist on a freshly-started peer.
//! - `get(absent_key)` returns `None` (the absent case; no mutating BIF is
//!   available to populate a key for a round-trip present test).

use std::time::Duration;

use rizer_etf::Term;
use rizer_otp_harness::{OtpFixture, OtpNodeSpec, PollStep, poll_until};
use rizer_persistent_term_live::{PersistentTermLive, PersistentTermLiveError};
use rizer_symbols::Atom;

fn connect_to_fixture(fixture: &OtpFixture) -> PersistentTermLive {
    let local = fixture.local_identity("ptclient");
    let peer = fixture.peer_node_name();
    let opts = fixture.connect_options();
    PersistentTermLive::connect(&local, &peer, fixture.cookie(), &opts)
        .expect("PersistentTermLive::connect")
}

/// A key that is guaranteed not to exist on a freshly-started OTP node.
fn absent_key() -> Term {
    Term::Atom(Atom::from_utf8(b"no_such_rizer_persistent_term_key_xyz").unwrap())
}

/// A default term to use with `get_with_default`.
fn default_value() -> Term {
    Term::Atom(Atom::from_utf8(b"rizer_default").unwrap())
}

/// End-to-end test: all four read-only BIFs against a real OTP node.
///
/// Uses a freshly-started ephemeral `erl` node with no pre-populated
/// persistent terms. Assertions:
///
/// - `info()` -- `count >= 0`, `memory > 0` (OTP always allocates at least
///   a small amount of memory for the persistent_term hashtable, even when
///   empty).
/// - `get_all()` -- returns a Vec (may be empty; exact count is not asserted
///   since OTP internals may store their own persistent terms at startup).
/// - `get_with_default(absent_key, default_value)` -- returns `default_value`
///   since the key does not exist.
/// - `get(absent_key)` -- returns `None` (key absent -> badarg EXIT -> None).
#[test]
#[ignore = "intermittent fresh-connection NodeDown under workspace-parallel load; needs OtpFixture-side fresh-connection retry-through-NodeDown."]
fn persistent_term_live_against_real_otp() {
    let spec = OtpNodeSpec::new("pttest");
    let fixture = match OtpFixture::start(&spec) {
        Some(f) => f,
        None => return, // toolchain not available; skip gracefully.
    };

    let mut live = connect_to_fixture(&fixture);

    // -- info() -> count >= 0, memory > 0 --
    //
    // Poll to handle transient dist-is-up-but-node-not-fully-booted window.
    let info = poll_until(
        || match live.info() {
            Ok(i) => PollStep::Found(i),
            Err(PersistentTermLiveError::UnexpectedReply { .. })
            | Err(PersistentTermLiveError::NodeDown { .. })
            | Err(PersistentTermLiveError::RpcTimeout { .. }) => PollStep::NotYet,
            Err(e) => PollStep::Fatal(format!("info error: {e:?}")),
        },
        Duration::from_secs(5),
    )
    .unwrap_or_else(|msg| panic!("persistent_term:info: {msg}"));

    eprintln!(
        "persistent_term:info -> count={} memory={}",
        info.count, info.memory
    );
    assert!(
        info.memory > 0,
        "info().memory should be > 0 even on a fresh node; got {}",
        info.memory
    );

    // -- get_all() -> Vec (may be empty) --
    let all = live.get_all().expect("get_all");
    eprintln!("persistent_term:get/0 -> {} entries", all.len());
    // No assertion on exact count; OTP may or may not store internal terms.

    // -- get_with_default(absent_key, default_value) -> default_value --
    let result = live
        .get_with_default(absent_key(), default_value())
        .expect("get_with_default");
    eprintln!("persistent_term:get/2 (absent key) -> {result:?}");
    assert_eq!(
        result,
        default_value(),
        "get_with_default for absent key should return the default"
    );

    // -- get(absent_key) -> None --
    let absent = live.get(absent_key()).expect("get (absent)");
    eprintln!("persistent_term:get/1 (absent key) -> {absent:?}");
    assert!(
        absent.is_none(),
        "get for absent key should return None; got {absent:?}"
    );

    live.close();
}
