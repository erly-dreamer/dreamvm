// Property tests for ModuleRef conversions and round-trips.
//
// Three cross-language dimensions:
//   - Erlang: atom -> ModuleRef::Erlang -> atom (identity)
//   - Elixir: parts -> encode -> decode -> parts (with normalisation)
//   - Gleam: multi-segment parts -> encode -> decode -> Some(parts)
//            single-segment parts -> encode -> decode -> None
//
// Unicode in module names is outside the typical Elixir/Erlang/Gleam
// identifier space (all three compilers emit ASCII module atoms in
// practice). Property tests here use ASCII letters/digits/underscores
// as the representative input space. Unicode module names would be a
// separate, narrower concern worth a dedicated pinned test if it ever
// matters.
//
// The double-prefix Elixir case and single-segment Gleam case are
// covered by both pinned unit tests and the proptest generators.

use proptest::prelude::*;
use rizer_symbols::{
    Atom, ModuleRef, elixir_module_to_erlang_atom, erlang_atom_to_elixir_module,
    erlang_atom_to_gleam_module, gleam_module_to_erlang_atom,
};

// ---------------------------------------------------------------------------
// Generators
// ---------------------------------------------------------------------------

/// A module-name segment: ASCII letters, digits, underscores; must start
/// with a letter (Erlang/Elixir/Gleam module naming conventions).
fn module_segment() -> impl Strategy<Value = String> {
    // First char: ASCII letter; rest: letter / digit / underscore.
    (
        prop::char::range('a', 'z').prop_union(prop::char::range('A', 'Z')),
        prop::string::string_regex("[a-zA-Z0-9_]{0,20}").unwrap(),
    )
        .prop_map(|(first, rest)| format!("{first}{rest}"))
}

/// A non-empty list of module-name segments, 1..=4 entries.
fn segments(n: impl Into<proptest::sample::SizeRange>) -> impl Strategy<Value = Vec<String>> {
    proptest::collection::vec(module_segment(), n)
}

// ---------------------------------------------------------------------------
// Erlang round-trip
// ---------------------------------------------------------------------------

proptest! {
    #[test]
    fn erlang_roundtrip(seg in module_segment()) {
        let atom: Atom = seg.parse().expect("module segment must be a valid atom");
        let module_ref = ModuleRef::Erlang(atom.clone());
        let recovered = match module_ref {
            ModuleRef::Erlang(a) => a,
            _ => panic!("expected Erlang variant"),
        };
        prop_assert_eq!(recovered, atom);
    }
}

// ---------------------------------------------------------------------------
// Elixir round-trip (without "Elixir" prefix on input)
// ---------------------------------------------------------------------------

proptest! {
    // Bare-alias input: ["Foo", "Bar"] -> encode -> decode -> ["Elixir", "Foo", "Bar"]
    #[test]
    fn elixir_bare_alias_roundtrip(segs in segments(1..=4usize)) {
        let parts: Vec<&str> = segs.iter().map(String::as_str).collect();
        let atom = elixir_module_to_erlang_atom(&parts)
            .expect("valid segments must encode without error");
        let decoded = erlang_atom_to_elixir_module(&atom)
            .expect("Elixir.X atom must decode back to Some");
        // Decoded always starts with "Elixir".
        prop_assert_eq!(decoded[0].as_str(), "Elixir");
        // Remaining parts equal the original segments.
        let tail: Vec<&str> = decoded[1..].iter().map(String::as_str).collect();
        prop_assert_eq!(tail, parts);
    }
}

proptest! {
    // Prefixed input: ["Elixir", "Foo", "Bar"] -> encode -> decode -> same
    #[test]
    fn elixir_prefixed_roundtrip(segs in segments(1..=4usize)) {
        let mut prefixed: Vec<String> = vec!["Elixir".to_string()];
        prefixed.extend_from_slice(&segs);
        let parts: Vec<&str> = prefixed.iter().map(String::as_str).collect();

        let atom = elixir_module_to_erlang_atom(&parts)
            .expect("prefixed segments must encode without error");
        let decoded = erlang_atom_to_elixir_module(&atom)
            .expect("Elixir.X atom must decode back to Some");
        prop_assert_eq!(decoded, prefixed);
    }
}

// ---------------------------------------------------------------------------
// Elixir: bare and prefixed normalise to the same atom
// ---------------------------------------------------------------------------

proptest! {
    #[test]
    fn elixir_bare_and_prefixed_are_same_atom(segs in segments(1..=4usize)) {
        let bare: Vec<&str> = segs.iter().map(String::as_str).collect();
        let mut prefixed_owned: Vec<String> = vec!["Elixir".to_string()];
        prefixed_owned.extend_from_slice(&segs);
        let prefixed: Vec<&str> = prefixed_owned.iter().map(String::as_str).collect();

        let atom_bare = elixir_module_to_erlang_atom(&bare)
            .expect("bare input must encode");
        let atom_prefixed = elixir_module_to_erlang_atom(&prefixed)
            .expect("prefixed input must encode");
        prop_assert_eq!(atom_bare, atom_prefixed);
    }
}

// ---------------------------------------------------------------------------
// Gleam multi-segment round-trip
// ---------------------------------------------------------------------------

proptest! {
    #[test]
    fn gleam_multi_segment_roundtrip(segs in segments(2..=4usize)) {
        let parts: Vec<&str> = segs.iter().map(String::as_str).collect();
        let atom = gleam_module_to_erlang_atom(&parts)
            .expect("valid Gleam segments must encode without error");
        let decoded = erlang_atom_to_gleam_module(&atom)
            .expect("multi-segment Gleam atom must decode to Some");
        prop_assert_eq!(decoded, segs);
    }
}

// ---------------------------------------------------------------------------
// Gleam single-segment: encode succeeds, decode returns None
// ---------------------------------------------------------------------------

proptest! {
    #[test]
    fn gleam_single_segment_decode_is_none(seg in module_segment()) {
        let parts = [seg.as_str()];
        let atom = gleam_module_to_erlang_atom(&parts)
            .expect("single-segment Gleam must encode");
        // Single-segment has no @, so decode returns None.
        let decoded = erlang_atom_to_gleam_module(&atom);
        prop_assert_eq!(decoded, None);
    }
}

// ---------------------------------------------------------------------------
// Cross-language classification
// ---------------------------------------------------------------------------

proptest! {
    // An atom with "Elixir." prefix decodes to Elixir and NOT to Gleam.
    #[test]
    fn elixir_atom_does_not_decode_as_gleam(segs in segments(1..=4usize)) {
        let bare: Vec<&str> = segs.iter().map(String::as_str).collect();
        let atom = elixir_module_to_erlang_atom(&bare)
            .expect("Elixir atom must encode");
        // Must decode as Elixir.
        prop_assert!(erlang_atom_to_elixir_module(&atom).is_some());
        // Must NOT decode as Gleam (no @ in Elixir atoms).
        prop_assert_eq!(erlang_atom_to_gleam_module(&atom), None);
    }
}

proptest! {
    // An atom with @ decodes to Gleam and NOT to Elixir.
    #[test]
    fn gleam_atom_does_not_decode_as_elixir(segs in segments(2..=4usize)) {
        let parts: Vec<&str> = segs.iter().map(String::as_str).collect();
        let atom = gleam_module_to_erlang_atom(&parts)
            .expect("Gleam atom must encode");
        // Must decode as Gleam.
        prop_assert!(erlang_atom_to_gleam_module(&atom).is_some());
        // Must NOT decode as Elixir (no "Elixir." prefix in Gleam atoms).
        prop_assert_eq!(erlang_atom_to_elixir_module(&atom), None);
    }
}

proptest! {
    // A bare lowercase atom decodes to neither Elixir nor Gleam.
    #[test]
    fn bare_lowercase_atom_is_erlang(seg in "[a-z][a-z0-9_]{0,30}") {
        let atom: Atom = seg.parse().expect("lowercase segment must be a valid atom");
        prop_assert_eq!(erlang_atom_to_elixir_module(&atom), None);
        prop_assert_eq!(erlang_atom_to_gleam_module(&atom), None);
    }
}

// ---------------------------------------------------------------------------
// Pinned edge cases (not generated -- these are the load-bearing cases
// named in the scope doc)
// ---------------------------------------------------------------------------

#[test]
fn elixir_bare_alias_normalisation() {
    // ["Foo", "Bar"] and ["Elixir", "Foo", "Bar"] both produce Elixir.Foo.Bar
    let from_bare = elixir_module_to_erlang_atom(&["Foo", "Bar"]).unwrap();
    let from_prefixed = elixir_module_to_erlang_atom(&["Elixir", "Foo", "Bar"]).unwrap();
    assert_eq!(from_bare.as_str(), "Elixir.Foo.Bar");
    assert_eq!(from_prefixed.as_str(), "Elixir.Foo.Bar");
    assert_eq!(from_bare, from_prefixed);
}

#[test]
fn elixir_double_prefix_is_valid_unusual_module() {
    // ["Elixir", "Elixir", "Foo"] is treated as the module Elixir.Elixir.Foo.
    // No stripping; the caller supplied two "Elixir" tokens deliberately.
    let atom = elixir_module_to_erlang_atom(&["Elixir", "Elixir", "Foo"]).unwrap();
    assert_eq!(atom.as_str(), "Elixir.Elixir.Foo");
    let decoded = erlang_atom_to_elixir_module(&atom).unwrap();
    assert_eq!(decoded, vec!["Elixir", "Elixir", "Foo"]);
}

#[test]
fn gleam_single_segment_roundtrip_one_way() {
    // gleam_stdlib encodes fine but decodes to None.
    let atom = gleam_module_to_erlang_atom(&["gleam_stdlib"]).unwrap();
    assert_eq!(atom.as_str(), "gleam_stdlib");
    assert_eq!(erlang_atom_to_gleam_module(&atom), None);
}

#[test]
fn gleam_multi_segment_encodes_with_at() {
    let atom = gleam_module_to_erlang_atom(&["mod", "sub"]).unwrap();
    assert_eq!(atom.as_str(), "mod@sub");
    let decoded = erlang_atom_to_gleam_module(&atom).unwrap();
    assert_eq!(decoded, vec!["mod", "sub"]);
}

#[test]
fn bare_erlang_atom_classifies_to_neither() {
    // "foo" has no Elixir. prefix and no @ -> classified as Erlang.
    let atom: Atom = "foo".parse().unwrap();
    assert_eq!(erlang_atom_to_elixir_module(&atom), None);
    assert_eq!(erlang_atom_to_gleam_module(&atom), None);
}

#[test]
fn elixir_bare_atom_decodes_to_single_part() {
    // The bare atom "Elixir" (no trailing dot) is the empty-parts Elixir module --
    // it is what ModuleRef::elixir(&[]).to_atom() produces. The decoder returns
    // Some(["Elixir"]) to close the round-trip.
    let atom: Atom = "Elixir".parse().unwrap();
    assert_eq!(
        erlang_atom_to_elixir_module(&atom),
        Some(vec!["Elixir".to_string()])
    );
}

#[test]
fn module_ref_elixir_constructor_normalises() {
    let bare = ModuleRef::elixir(&["Foo", "Bar"]);
    let prefixed = ModuleRef::elixir(&["Elixir", "Foo", "Bar"]);
    assert_eq!(bare, prefixed);
    let parts = bare.parts().expect("Elixir variant must have parts");
    assert_eq!(parts[0].as_ref(), "Elixir");
}

#[test]
fn module_ref_to_atom_roundtrip() {
    let mr = ModuleRef::elixir(&["Foo", "Bar"]);
    let atom = mr.to_atom().unwrap();
    assert_eq!(atom.as_str(), "Elixir.Foo.Bar");
}

#[test]
fn module_ref_gleam_to_atom_roundtrip() {
    let mr = ModuleRef::gleam(&["mod", "sub"]);
    let atom = mr.to_atom().unwrap();
    assert_eq!(atom.as_str(), "mod@sub");
}

// ---------------------------------------------------------------------------
// TooLong error path (F-0007)
// ---------------------------------------------------------------------------

#[test]
fn module_ref_to_atom_too_long_elixir() {
    use rizer_symbols::AtomError;
    // Each segment is 50 chars. With 5 segments + "Elixir" prefix + dots, the
    // joined atom is: "Elixir" (6) + "." + 50 + "." + 50 + "." + 50 + "." + 50
    // + "." + 50 = 6 + 5 + 250 = 261 chars > 255.
    let seg: String = "A".repeat(50);
    let parts: Vec<&str> = vec![seg.as_str(); 5];
    let mr = ModuleRef::elixir(&parts);
    let result = mr.to_atom();
    assert_eq!(result, Err(AtomError::TooLong));
}

#[test]
fn module_ref_to_atom_too_long_gleam() {
    use rizer_symbols::AtomError;
    // Two segments of 128 chars each joined by "@" = 128 + 1 + 128 = 257 > 255.
    let seg: String = "x".repeat(128);
    let parts: Vec<&str> = vec![seg.as_str(); 2];
    let mr = ModuleRef::gleam(&parts);
    let result = mr.to_atom();
    assert_eq!(result, Err(AtomError::TooLong));
}
