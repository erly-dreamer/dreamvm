//! Real-fixture diff tests.
//!
//! Two BEAM pairs committed under `tests/fixtures/`:
//!   - `diff_alpha_v1.beam` / `diff_alpha_v1_again.beam` -- the no-change
//!     pair (two consecutive `erlc +debug_info` compiles of the same
//!     source; `erlc` output is deterministic, so both compiles produced
//!     byte-identical `.beam` files and the pair exercises a
//!     same-content decode and diff rather than an encoding variation).
//!     The diff must be empty.
//!   - `diff_alpha_v1.beam` / `diff_alpha_v2.beam` -- the
//!     intentional-surface-deltas pair (export added, behaviour added,
//!     callback added, record fields reordered, `-vsn` value bumped).
//!
//! See `tests/fixtures/beam_diff_README.md` for the source recipe used to
//! regenerate these fixtures. The OTP-version-bump pair the scope doc
//! calls for is deferred to v0.2 (single OTP toolchain pinned in
//! `mise.toml` today).

use erly_beam::{DebugInfo, ParsedBeam};
use erly_symbols::Atom;
use erly_syntax::beam_diff::{ModuleNameDiff, diff_modules, from_parsed_beam};

const DIFF_ALPHA_V1: &[u8] = include_bytes!("../fixtures/diff_alpha_v1.beam");
const DIFF_ALPHA_V1_AGAIN: &[u8] = include_bytes!("../fixtures/diff_alpha_v1_again.beam");
const DIFF_ALPHA_V2: &[u8] = include_bytes!("../fixtures/diff_alpha_v2.beam");

/// Elixir-compiled BEAM with a `DebugInfo::Elixir` Dbgi chunk; lives in
/// `erly-beam/tests/fixtures` and is referenced by relative path
/// to avoid duplicating committed bytes.
const ELIXIR_SIMPLE: &[u8] = include_bytes!("../../../erly-beam/tests/fixtures/elixir_simple.beam");

#[test]
fn no_change_pair_diffs_to_empty() {
    let p1 = ParsedBeam::parse(DIFF_ALPHA_V1).expect("v1 parses");
    let p1b = ParsedBeam::parse(DIFF_ALPHA_V1_AGAIN).expect("v1_again parses");
    let cm1 = from_parsed_beam(&p1).expect("v1 builds");
    let cm1b = from_parsed_beam(&p1b).expect("v1_again builds");
    let d = diff_modules(&cm1, &cm1b);
    assert!(
        d.is_empty(),
        "no-change pair should diff to empty; got {:#?}",
        d
    );
}

#[test]
fn self_diff_is_empty() {
    let p = ParsedBeam::parse(DIFF_ALPHA_V1).expect("v1 parses");
    let cm = from_parsed_beam(&p).expect("v1 builds");
    let d = diff_modules(&cm, &cm);
    assert!(d.is_empty(), "self diff should be empty; got {:#?}", d);
}

#[test]
fn intentional_surface_deltas_exports_behaviour_attribute_and_absform() {
    let p1 = ParsedBeam::parse(DIFF_ALPHA_V1).expect("v1 parses");
    let p2 = ParsedBeam::parse(DIFF_ALPHA_V2).expect("v2 parses");
    let cm1 = from_parsed_beam(&p1).expect("v1 builds");
    let cm2 = from_parsed_beam(&p2).expect("v2 builds");
    let d = diff_modules(&cm1, &cm2);

    // Same module name on both sides.
    assert!(
        matches!(d.module_name, ModuleNameDiff::Same(_)),
        "module name should match between v1 and v2"
    );

    // Export added: insert/2.
    let insert_added = d
        .exports
        .added
        .iter()
        .any(|f| f.name().as_str() == "insert" && f.arity() == 2);
    assert!(insert_added, "expected insert/2 in exports.added");
    assert!(
        d.exports.removed.is_empty(),
        "no exports should disappear in v2"
    );

    // Behaviour added: supervisor.
    let supervisor: Atom = "supervisor".parse().unwrap();
    assert!(
        d.behaviours.added.contains(&supervisor),
        "expected supervisor in behaviours.added; got {:?}",
        d.behaviours
    );

    // -vsn value changed (present on both sides with different values,
    // per the fixture recipe -- not added on one side only).
    let vsn: Atom = "vsn".parse().unwrap();
    let vsn_diff = d
        .attributes
        .changed
        .get(&vsn)
        .expect("expected -vsn in attributes.changed; attributes={:?}");
    assert_ne!(
        vsn_diff.left, vsn_diff.right,
        "the bumped -vsn values must differ; got {:?}",
        vsn_diff
    );

    // Absform-side: callback teardown/0 added, record `point` fields
    // reordered.
    let abs = d
        .absform
        .as_ref()
        .expect("both sides have Dbgi -> absform diff present");
    let teardown_added = abs
        .callbacks_present
        .added
        .iter()
        .any(|f| f.name().as_str() == "teardown" && f.arity() == 0);
    assert!(
        teardown_added,
        "expected teardown/0 in callbacks_present.added; got {:?}",
        abs.callbacks_present
    );
    let point: Atom = "point".parse().unwrap();
    let point_diff = abs
        .records
        .changed
        .get(&point)
        .expect("expected `point` record diff");
    assert!(
        point_diff.reordered,
        "expected point record fields to be reordered; got {:?}",
        point_diff
    );
}

/// `DebugInfo::Elixir` (and the other non-Erlang variants) degrade to
/// `abstract_form: None` -- the diff has no absform side to compare for
/// non-Erlang backends. The elixir_simple.beam fixture carries a Dbgi
/// chunk with the Elixir variant; verify the build path surfaces None.
#[test]
fn non_erlang_dbgi_degrades_abstract_form_to_none() {
    let p = ParsedBeam::parse(ELIXIR_SIMPLE).expect("elixir_simple parses");
    // Attribute the absence: the fixture's Dbgi chunk must decode as the
    // Elixir backend before asserting the degraded projection.
    assert!(
        matches!(p.dbgi(), Some(Ok(DebugInfo::Elixir { .. }))),
        "elixir_simple must carry an Elixir-variant Dbgi chunk"
    );
    let cm = from_parsed_beam(&p).expect("elixir_simple builds");
    assert!(
        cm.abstract_form.is_none(),
        "DebugInfo::Elixir must degrade to abstract_form=None"
    );
}
