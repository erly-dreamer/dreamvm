//! Cross-module native records (OTP 29) + RECORD_EXT serialisation --
//! interpreter-path differential test over TWO real `.beam` fixtures.
//!
//! `xrec_defs` DEFINES and exports a `#vec{x, y, z=100}` record (and an
//! unexported `#secret{}`); `xrec_user` constructs, reads, and serialises
//! `#xrec_defs:vec{}` via the external `#Module:Name{}` form. This exercises:
//!
//!   1. **Cross-module create** -- an external `{xrec_defs, vec}` id resolved
//!      against the FOREIGN module's `RecordDef` (loaded-module-table lookup),
//!      filling the `z=100` default from `xrec_defs`'s definition. This is the
//!      residual DREAM closes: pre-fix a foreign-module external create raised
//!      `badrecord`; now it works like OTP.
//!   2. **Cross-module instance flow** -- B creates the record, A reads it.
//!   3. **term_to_binary / binary_to_term** (RECORD_EXT, tag 67) -- byte-for-byte
//!      against the OTP 29.0.5 wire form, plus a round-trip.
//!   4. **Error shapes** -- unexported foreign create -> `{badrecord, {M, N}}`;
//!      unknown foreign field -> `{badfield, {{M, N}, F}}`.
//!
//! Every expected value is what OTP 29.0.5 returns for the same call, captured
//! from `escript` against the same `.beam` fixtures (compiled with the
//! `mise.toml`-pinned OTP 29 erlc, `+deterministic`). The fixtures are real
//! `.beam` per ADR 0008.

#[path = "support/portable_terms.rs"]
mod portable_terms;
use portable_terms::*;

use dreamvm_test_harness::Harness;
use erly_etf::Term;

fn harness() -> Harness {
    let mut h = Harness::new();
    // Both modules must be loaded: xrec_user resolves xrec_defs's record
    // definition through the module table on an external create.
    h.load_fixture("xrec_defs")
        .expect("xrec_defs.beam must load");
    h.load_fixture("xrec_user")
        .expect("xrec_user.beam must load");
    h
}

fn parse(notation: &str) -> Term {
    dreamvm_test_harness::parse_term_notation(notation).expect("term notation parses")
}

fn call_ok(h: &Harness, module: &str, func: &str, args: &[Term]) -> Term {
    h.call(module, func, args)
        .result
        .map(portable)
        .unwrap_or_else(|e| panic!("{module}:{func} errored: {e}"))
}

/// Run via the multi-process scheduler. `binary_to_term/1` is a process BIF
/// (`wants_process = true`, in `PROCESS_BIF_REGISTRY`), so it needs the live
/// resident callback context the scheduler path wires. The single-process
/// `Vm::call` path does not provide it.
fn run_ok(h: &Harness, module: &str, func: &str, args: &[Term]) -> Term {
    h.run_scheduled_etf(module, func, args)
        .result
        .map(portable)
        .unwrap_or_else(|e| panic!("{module}:{func} (scheduled) errored: {e}"))
}

fn assert_returns(h: &Harness, func: &str, args: &[Term], expected: &str) {
    let got = call_ok(h, "xrec_user", func, args);
    let want = parse(expected);
    assert_eq!(
        got, want,
        "xrec_user:{func}{args:?}: DREAM returned {got:?}, OTP 29.0.5 returns {want:?}"
    );
}

// ---------------------------------------------------------------------------
// 1 + 2: cross-module external create + instance flow
// ---------------------------------------------------------------------------

#[test]
fn cross_module_external_create_fills_foreign_default() {
    let h = harness();
    // #xrec_defs:vec{x=5, y=6} -- z is unset, filled from xrec_defs's z=100
    // default (the FOREIGN definition), proving cross-module def resolution.
    // OTP: xrec_user:make_ext(5, 6) => {5, 6, 100}.
    assert_returns(&h, "make_ext", &[integer(5), integer(6)], "{5, 6, 100}");
}

#[test]
fn cross_module_instance_flows_to_defining_module() {
    let h = harness();
    // B creates #xrec_defs:vec{x=7, y=8}; A (xrec_defs) reads each field.
    // OTP: xrec_user:roundtrip(7, 8) => {7, 8, 100}.
    assert_returns(&h, "roundtrip", &[integer(7), integer(8)], "{7, 8, 100}");
}

// ---------------------------------------------------------------------------
// 4: cross-module error shapes
// ---------------------------------------------------------------------------

#[test]
fn external_create_of_unexported_foreign_record_is_badrecord() {
    let h = harness();
    // #xrec_defs:secret{a=9}: secret exists in xrec_defs but is NOT exported.
    // OTP `erl_create_native_record`: entry found, is_exported == false ->
    // badrecord with the {Module, Name} id.
    // OTP: xrec_user:create_unexported() => {badrecord, {xrec_defs, secret}}.
    assert_returns(
        &h,
        "create_unexported",
        &[],
        "{badrecord, {xrec_defs, secret}}",
    );
}

#[test]
fn external_create_with_unknown_foreign_field_is_badfield() {
    let h = harness();
    // #xrec_defs:vec{nope=1}: vec is exported but has no `nope` field. The
    // foreign definition is resolved, then the badfield check fires against it.
    // OTP: xrec_user:create_badfield() => {badfield, {{xrec_defs, vec}, nope}}.
    assert_returns(
        &h,
        "create_badfield",
        &[],
        "{badfield, {{xrec_defs, vec}, nope}}",
    );
}

#[test]
fn local_unexported_record_access_still_works() {
    let h = harness();
    // Same-module (local) access to the unexported #secret{} is unaffected.
    // OTP: xrec_defs:local_secret() => 5.
    let got = call_ok(&h, "xrec_defs", "local_secret", &[]);
    assert_eq!(got, integer(5));
}

// ---------------------------------------------------------------------------
// 3: RECORD_EXT (term_to_binary / binary_to_term)
// ---------------------------------------------------------------------------

/// The exact bytes OTP 29.0.5 emits for `term_to_binary(#xrec_defs:vec{x=11,
/// y=22})` (captured from the same `.beam`):
///
/// ```text
/// 131                        version magic
/// 67                         RECORD_EXT ('C')
/// 0 0 0 3                    field_count = 3 (big-endian u32)
/// 1                          is_exported = true
/// 119 9 "xrec_defs"          module atom (SMALL_ATOM_UTF8_EXT)
/// 119 3 "vec"                name atom
/// 119 1 "x" / "y" / "z"      field-name atoms, definition order
/// 97 11 / 97 22 / 97 100     field values (SMALL_INTEGER_EXT), definition order
/// ```
const VEC_11_22_WIRE: &[u8] = &[
    131, 67, 0, 0, 0, 3, 1, 119, 9, 120, 114, 101, 99, 95, 100, 101, 102, 115, 119, 3, 118, 101,
    99, 119, 1, 120, 119, 1, 121, 119, 1, 122, 97, 11, 97, 22, 97, 100,
];

#[test]
fn term_to_binary_native_record_matches_otp_wire() {
    let h = harness();
    let got = call_ok(&h, "xrec_user", "to_bin", &[integer(11), integer(22)]);
    let Term::Binary(bytes) = &got else {
        panic!("to_bin did not return a binary: {got:?}");
    };
    assert_eq!(
        bytes, VEC_11_22_WIRE,
        "term_to_binary(#xrec_defs:vec{{x=11,y=22}}) must byte-match OTP 29.0.5 RECORD_EXT"
    );
}

#[test]
fn binary_to_term_reconstructs_native_record() {
    let h = harness();
    // to_bin(11, 22) -> RECORD_EXT bytes; from_bin_fields decodes them back
    // into a record and reads its fields. The decoded record is self-describing,
    // so reading it needs no reference to xrec_defs's loaded definition.
    // OTP: from_bin_fields(to_bin(11, 22)) => {11, 22, 100}.
    let bin = run_ok(&h, "xrec_user", "to_bin", &[integer(11), integer(22)]);
    let got = run_ok(&h, "xrec_user", "from_bin_fields", &[bin]);
    assert_eq!(got, parse("{11, 22, 100}"));
}

#[test]
fn binary_to_term_yields_a_native_record_term() {
    let h = harness();
    // Decode straight to the record term and inspect it structurally: it is a
    // native record whose module/name/export flag and field values survived the
    // RECORD_EXT round-trip.
    let bin = run_ok(&h, "xrec_user", "to_bin", &[integer(11), integer(22)]);
    let rec_term = run_ok(&h, "xrec_user", "from_bin", &[bin]);
    let Term::NativeRecord(rec) = &rec_term else {
        panic!("binary_to_term of RECORD_EXT yields a native record");
    };
    assert_eq!(rec.module.as_str(), "xrec_defs");
    assert_eq!(rec.name.as_str(), "vec");
    assert!(rec.is_exported, "vec is exported");
    // Fields preserved in definition order x, y, z with the round-tripped values.
    let names: Vec<&str> = rec.fields.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(names, ["x", "y", "z"]);
    let values: Vec<&Term> = rec.fields.iter().map(|(_, v)| v).collect();
    assert_eq!(values, [&integer(11), &integer(22), &integer(100)]);
}
