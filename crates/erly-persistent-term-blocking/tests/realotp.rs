//! Real-OTP integration tests for `erly-persistent-term-blocking`.
//!
//! Tests self-skip via `OtpFixture::start` returning `None` when
//! `epmd`/`erl` are absent. Run directly:
//!   cargo test -p erly-persistent-term-blocking --test realotp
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
//! - `get(absent_key)` returns `None` (the absent case).
//! - `put(key, value)` then `get(key)` returns `Some(value)` (the mutation
//!   BIFs let the round-trip present case be exercised end-to-end), and
//!   `erase(key)` returns `true` for the just-put key, `false` for an
//!   already-absent key.

use std::time::Duration;

use erly_etf::Term;
use erly_otp_harness::{OtpFixture, OtpNodeSpec, SentinelStep};
use erly_persistent_term_blocking::{PersistentTermClient, PersistentTermClientError};
use erly_symbols::Atom;

fn connect_to_fixture(fixture: &OtpFixture) -> PersistentTermClient {
    fixture
        .connect_live_with_retry(
            "ptclient",
            Duration::from_secs(10),
            |local, peer, cookie, opts| {
                PersistentTermClient::connect(local, peer, cookie, opts).ok()
            },
            |live| match live.info() {
                Ok(_) => SentinelStep::Ready,
                Err(PersistentTermClientError::NodeDown { .. })
                | Err(PersistentTermClientError::RpcTimeout { .. })
                | Err(PersistentTermClientError::UnexpectedReply { .. }) => SentinelStep::Transient,
                Err(e) => SentinelStep::Fatal(format!("info sentinel: {e:?}")),
            },
        )
        .expect("warmed PersistentTermClient within 10s")
}

/// A key that is guaranteed not to exist on a freshly-started OTP node.
fn absent_key() -> Term {
    Term::Atom(Atom::from_utf8(b"no_such_erly_persistent_term_key_xyz").unwrap())
}

/// A default term to use with `get_with_default`.
fn default_value() -> Term {
    Term::Atom(Atom::from_utf8(b"erly_default").unwrap())
}

/// End-to-end test: all six BIFs (four queries + put/erase) against a real
/// OTP node.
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
fn persistent_term_live_against_real_otp() {
    let spec = OtpNodeSpec::new("pttest");
    let fixture = match OtpFixture::start(&spec) {
        Some(f) => f,
        None => return, // toolchain not available; skip gracefully.
    };

    // `connect_to_fixture` already round-tripped one `info()` call as its
    // sentinel, so the live is known good by the time we exercise it.
    let mut live = connect_to_fixture(&fixture);

    // -- info() -> count >= 0, memory > 0 --
    let info = live.info().expect("info()");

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

    // -- mutation round-trip: put(k, v) -> get(k) == Some(v) --
    let mutate_key = Term::Atom(Atom::from_utf8(b"erly_pt_roundtrip_key").unwrap());
    let mutate_val = Term::SmallInteger(123);
    live.put(mutate_key.clone(), mutate_val.clone())
        .expect("put");
    let present = live.get(mutate_key.clone()).expect("get (present)");
    eprintln!("persistent_term:get/1 (present after put) -> {present:?}");
    assert_eq!(
        present,
        Some(mutate_val),
        "get after put should return the stored value"
    );

    let put_new_key = Term::Atom(Atom::known("erly_pt_put_new_key"));
    let put_new_value = Term::Integer(456);
    live.put_new(put_new_key.clone(), put_new_value.clone())
        .expect("put_new (new key)");
    live.put_new(put_new_key.clone(), put_new_value)
        .expect("put_new (same value)");
    let err = live
        .put_new(put_new_key.clone(), Term::Integer(789))
        .expect_err("put_new (different existing value)");
    assert!(
        matches!(err, PersistentTermClientError::BadRpc { .. }),
        "different existing value should surface badarg as BadRpc"
    );
    assert!(live.erase(put_new_key).expect("erase put_new key"));

    // -- erase(k) -> true (the key we just put), then false (now absent) --
    let removed = live.erase(mutate_key.clone()).expect("erase (present)");
    assert!(removed, "erase of the just-put key should return true");
    let removed_again = live.erase(mutate_key).expect("erase (absent)");
    assert!(
        !removed_again,
        "erase of an already-absent key should return false"
    );

    live.close();
}
