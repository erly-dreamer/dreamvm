//! `#[derive(Inspect)]` + the `'$redacted'` / `'$opaque'` sentinels (v0.8 E3).
//!
//! Inspect renders a struct's state as a map-shaped term for
//! `dreamvm_native:get_state/1` / the crash dump; a `#[inspect(redact)]` field
//! renders `'$redacted'`. The `'$opaque'` fallback for a non-Inspect state is
//! the `inspect_state` render-hook default, tested at the gen_server host tier.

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
