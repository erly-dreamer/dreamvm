//! Default-backend legacy conversion coverage.
#![cfg(all(
    feature = "legacy-term-tests",
    not(feature = "term-heap-kernel-migration")
))]

//! `#[derive(Inspect)]` and the `'$redacted'` / `'$opaque'` sentinels.
//!
//! Inspect renders a struct's state as a map-shaped term for
//! `sys:get_state/1`; a `#[inspect(redact)]` field renders `'$redacted'`. The
//! `'$opaque'` fallback for a non-Inspect state is the `inspect_state`
//! render-hook default, tested at the gen_server host tier.

use dreamvm_nif::{Encode, Inspect};
use dreamvm_term::{ReprView, Term};

/// A service state: `count` renders, `token` is redacted (a secret an
/// introspection tool must never surface).
#[derive(Encode, Inspect)]
struct SessionState {
    count: u32,
    name: String,
    #[inspect(redact)]
    token: String,
}

#[allow(non_snake_case)]
#[derive(Inspect)]
struct HTTP2State {
    r#type: u8,
    TCPCount: u32,
    version2ID: u64,
    already_snake: bool,
    #[term(rename = "Exact.InspectKey")]
    explicit_name: String,
}

struct SecretWithoutCodec;

#[derive(Inspect)]
struct GenericRedactedState<T> {
    visible: u32,
    #[inspect(redact)]
    secret: T,
}

fn atom(s: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).unwrap())
}

fn map_get(map: &Term, key: &str) -> Term {
    let wanted = atom(key);
    match map.view() {
        ReprView::Map(sm) => sm
            .as_slice()
            .iter()
            .find(|(k, _)| *k == wanted)
            .map(|(_, v)| v.clone())
            .unwrap_or_else(|| panic!("key {key:?} not in map")),
        other => panic!("expected a map, got {other:?}"),
    }
}

#[test]
fn inspect_renders_fields_and_redacts_marked_ones() {
    let state = SessionState {
        count: 7,
        name: "alice".to_string(),
        token: "hunter2".to_string(),
    };
    let rendered = state.inspect();

    assert_eq!(map_get(&rendered, "count"), Term::int(7));
    assert_eq!(
        map_get(&rendered, "name"),
        Term::binary(b"alice".to_vec()),
        "a String field encodes as a binary"
    );
    assert_eq!(
        map_get(&rendered, "token"),
        atom("$redacted"),
        "a #[inspect(redact)] field never surfaces its value"
    );
}

#[test]
fn redacted_and_opaque_sentinels_are_the_documented_atoms() {
    assert_eq!(dreamvm_nif::__private::redacted(), atom("$redacted"));
    assert_eq!(dreamvm_nif::__private::opaque(), atom("$opaque"));
}

#[test]
fn inspect_uses_the_same_canonical_wire_names_as_the_codec() {
    let rendered = HTTP2State {
        r#type: 1,
        TCPCount: 2,
        version2ID: 3,
        already_snake: true,
        explicit_name: "kept".to_owned(),
    }
    .inspect();

    assert_eq!(map_get(&rendered, "type"), Term::int(1));
    assert_eq!(map_get(&rendered, "tcp_count"), Term::int(2));
    assert_eq!(map_get(&rendered, "version2_id"), Term::int(3));
    assert_eq!(map_get(&rendered, "already_snake"), atom("true"));
    assert_eq!(
        map_get(&rendered, "Exact.InspectKey"),
        Term::binary(b"kept".to_vec())
    );
}

#[test]
fn inspect_does_not_require_redacted_fields_to_implement_encode() {
    let state = GenericRedactedState {
        visible: 7,
        secret: SecretWithoutCodec,
    };
    let _secret_exists = &state.secret;
    let rendered = state.inspect();

    assert_eq!(map_get(&rendered, "visible"), Term::int(7));
    assert_eq!(map_get(&rendered, "secret"), atom("$redacted"));
}
