//! Differential test against the Gleam compiler itself.
//!
//! `erly-gleam-cache` hand-mirrors `gleam_core::type_::ModuleInterface` so
//! it can decode a `.cache` file without depending on the compiler. The
//! mirror is only correct if it agrees with the compiler field for field, and
//! `bincode`'s `legacy()` configuration is positional -- a swapped field or
//! a widened integer produces plausible-looking garbage rather than an
//! error. Committed fixtures alone cannot catch that: they pin what Gleam
//! emitted at one moment, and only the person who regenerates them finds
//! out when it changes.
//!
//! So this suite runs `gleam-core` as a **dev-dependency oracle**. It is
//! never a runtime dependency -- `gleam-core` is the whole compiler plus its
//! docs generator, its `ModuleInterface` is compiler-internal with no
//! semver contract, and depending on it would pin erly to exactly one Gleam
//! version. As a dev-dependency it does the one job it is uniquely good at:
//! answering "do we still agree with the current compiler?" the moment the
//! pin moves.
//!
//! ## The comparison is by name, not by bytes
//!
//! The obvious differential -- decode with erly, re-encode with erly, decode
//! *that* with `gleam-core`, assert the two compiler-side values are equal --
//! is much weaker than it looks, and this suite used to be exactly that.
//! Under a positional encoding, a decode/re-encode round trip is the identity
//! on the bug class it is meant to catch. If erly's mirror declares two
//! same-typed fields in the opposite order to Gleam's, erly reads Gleam's
//! `start` into its `end` slot and Gleam's `end` into its `start` slot, then
//! writes them back out in its own slot order, reproducing the original bytes
//! exactly. The compiler decodes them to the value it started with and the
//! assertion passes. Any permutation of enum variants with identical payloads
//! behaves the same way: wire index *i* in, erly's *i*-th variant, wire index
//! *i* out. What such a round trip actually proves is that erly's total byte
//! layout matches Gleam's -- which `tests/fixtures.rs` already asserts, by
//! comparing re-encoded length against the committed fixture.
//!
//! What breaks the symmetry is the one thing the wire does not carry: the
//! names. `serde`'s data model *does* carry them, so this suite records both
//! implementations' values into `common::shape::Shape` -- a value tree that
//! keeps struct field names in declaration order, enum variant names, and
//! integer widths -- and compares those. A transposition shows up as two
//! field-name lists in different orders; a variant permutation shows up as
//! two different variant names for the same wire index.
//!
//! Two suites use that comparison:
//!
//! - [`erly_and_gleam_agree_on_every_fixture`] runs it over the committed
//!   corpus, in both directions (erly's decode against the compiler's decode
//!   of the same bytes, and the compiler's decode of erly's re-encoding
//!   against erly's own value). That covers every type the corpus reaches.
//! - `tests/constructed.rs` runs it over hand-built values, which is the only
//!   way to reach the variants no Gleam program in the corpus produces.
//!
//! `bincode::serde::decode_from_slice` is called directly rather than
//! `gleam_core::metadata::decode`, because the latter post-processes with
//! `remap_type_variable_ids`, which rewrites type-variable ids through a
//! fresh `UniqueIdGenerator`. That pass runs *after* decoding and is not
//! part of the wire format, so including it would make two decodes of the
//! same bytes differ for reasons that have nothing to do with the format.

use bincode::config::Configuration;
use bincode::config::Fixint;
use bincode::config::LittleEndian;
use gleam_core::type_::ModuleInterface as GleamModuleInterface;

mod common;

use common::shape::assert_same_shape;

/// The configuration Gleam encodes and decodes caches with
/// (`compiler-core/src/metadata.rs`).
fn config() -> Configuration<LittleEndian, Fixint> {
    bincode::config::legacy()
}

/// Decode with the Gleam compiler's own types, skipping the post-decode
/// type-variable renumbering (see the module docs).
fn gleam_decode(bytes: &[u8]) -> GleamModuleInterface {
    let (module, consumed): (GleamModuleInterface, usize) =
        bincode::serde::decode_from_slice(bytes, config()).expect("gleam-core decodes the fixture");
    assert_eq!(
        consumed,
        bytes.len(),
        "gleam-core left {} trailing bytes",
        bytes.len() - consumed
    );
    module
}

/// The main check: erly's decode of each fixture has the same *named* shape
/// as `gleam-core`'s decode of the same bytes, and erly's re-encoding decodes
/// back to that same shape through the compiler.
#[test]
fn erly_and_gleam_agree_on_every_fixture() {
    for (name, bytes) in common::fixtures() {
        let gleam = gleam_decode(&bytes);
        let erly = erly_gleam_cache::parse(&bytes)
            .unwrap_or_else(|e| panic!("{name}: erly failed to decode: {e}"));

        assert_same_shape(&format!("{name}: decoding the fixture"), &erly, &gleam);

        // The second leg is weaker than the first but not redundant: it is
        // what proves erly's *encoder* writes the fields the decoder read,
        // and it is the only leg that exercises `encode`.
        let reencoded = erly_gleam_cache::encode(&erly)
            .unwrap_or_else(|e| panic!("{name}: erly failed to encode: {e}"));
        let (gleam_after, consumed): (GleamModuleInterface, usize) =
            bincode::serde::decode_from_slice(&reencoded, config()).unwrap_or_else(|e| {
                panic!("{name}: gleam-core could not decode erly's re-encoding: {e}")
            });
        assert_eq!(
            consumed,
            reencoded.len(),
            "{name}: gleam-core left trailing bytes in erly's re-encoding"
        );
        assert_same_shape(
            &format!("{name}: gleam-core decoding erly's re-encoding"),
            &erly,
            &gleam_after,
        );
    }
}

/// The scalar fields, checked directly rather than through the shape walk, so
/// the most common failure names the field in the assertion itself.
#[test]
fn erly_and_gleam_agree_field_by_field() {
    for (name, bytes) in common::fixtures() {
        let gleam = gleam_decode(&bytes);
        let erly = erly_gleam_cache::parse(&bytes)
            .unwrap_or_else(|e| panic!("{name}: erly failed to decode: {e}"));

        assert_eq!(erly.name, gleam.name.as_str(), "{name}: name");
        assert_eq!(erly.package, gleam.package.as_str(), "{name}: package");
        assert_eq!(erly.src_path, gleam.src_path.as_str(), "{name}: src_path");
        assert_eq!(erly.is_internal, gleam.is_internal, "{name}: is_internal");
        assert_eq!(
            erly.contains_echo, gleam.contains_echo,
            "{name}: contains_echo"
        );
        assert_eq!(
            erly.minimum_required_version.to_string(),
            gleam.minimum_required_version.to_string(),
            "{name}: minimum_required_version"
        );
        assert_eq!(
            erly.documentation,
            gleam
                .documentation
                .iter()
                .map(std::string::ToString::to_string)
                .collect::<Vec<_>>(),
            "{name}: documentation"
        );

        // Collection sizes. Equality of contents is what the shape walk
        // covers; these make a shape mismatch point at a field.
        assert_eq!(erly.types.len(), gleam.types.len(), "{name}: types");
        assert_eq!(
            erly.types_value_constructors.len(),
            gleam.types_value_constructors.len(),
            "{name}: types_value_constructors"
        );
        assert_eq!(erly.values.len(), gleam.values.len(), "{name}: values");
        assert_eq!(
            erly.accessors.len(),
            gleam.accessors.len(),
            "{name}: accessors"
        );
        assert_eq!(
            erly.type_aliases.len(),
            gleam.type_aliases.len(),
            "{name}: type_aliases"
        );
        assert_eq!(
            erly.warnings.len(),
            gleam.warnings.len(),
            "{name}: warnings"
        );
        assert_eq!(
            erly.inline_functions.len(),
            gleam.inline_functions.len(),
            "{name}: inline_functions"
        );
        assert_eq!(
            erly.line_numbers.line_starts, gleam.line_numbers.line_starts,
            "{name}: line_numbers.line_starts"
        );
        assert_eq!(
            erly.line_numbers.length, gleam.line_numbers.length,
            "{name}: line_numbers.length"
        );
        assert_eq!(
            erly.references.imported_modules.len(),
            gleam.references.imported_modules.len(),
            "{name}: references.imported_modules"
        );
    }
}

/// The shape comparison has to be able to fail. A transposition of two
/// same-typed fields is invisible to a byte round trip, so this pins that it
/// is *not* invisible to the shape walk -- otherwise a silently-broken
/// comparison would report success for every fixture forever.
#[test]
fn the_shape_comparison_catches_a_transposition() {
    use common::shape::{diff, shape_of};

    #[derive(serde::Serialize)]
    struct Correct {
        start: u32,
        end: u32,
    }

    #[derive(serde::Serialize)]
    struct Transposed {
        end: u32,
        start: u32,
    }

    // A positional encoder writes both of these as the same four bytes then
    // four bytes, so no byte-level check can tell them apart.
    let correct = shape_of(&Correct { start: 1, end: 2 });
    let transposed = shape_of(&Transposed { end: 1, start: 2 });
    assert!(
        diff(&correct, &transposed).is_some(),
        "the shape walk must reject a field transposition"
    );

    #[derive(serde::Serialize)]
    #[allow(dead_code)]
    enum First {
        A,
        B,
    }

    #[derive(serde::Serialize)]
    #[allow(dead_code)]
    enum Permuted {
        B,
        A,
    }

    // Both of these encode as variant index 0.
    assert!(
        diff(&shape_of(&First::A), &shape_of(&Permuted::B)).is_some(),
        "the shape walk must reject a variant permutation"
    );
}

/// The fixture corpus has to keep reaching the parts of the format that are
/// easiest to get wrong: a module with replayed warnings, and one with
/// inlinable function bodies (which carry the compiled-case decision tree).
/// Without these, `Warning` and most of `inline.rs` and
/// `exhaustiveness.rs` would be dead weight that no test exercises.
#[test]
fn corpus_reaches_warnings_and_inline_functions() {
    let warnings = common::fixture("gleam_warnings");
    let warnings = gleam_decode(&warnings);
    assert!(
        !warnings.warnings.is_empty(),
        "the gleam_warnings fixture no longer carries warnings"
    );

    let inline = common::fixture("gleam_inline_result");
    let inline = gleam_decode(&inline);
    assert!(
        !inline.inline_functions.is_empty(),
        "the gleam_inline_result fixture no longer carries inline functions"
    );
}
