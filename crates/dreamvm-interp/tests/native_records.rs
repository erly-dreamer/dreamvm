//! Native records (OTP 29 typed records) -- interpreter-path differential test.
//!
//! Exercises DREAM's native-record opcode implementation (put_record,
//! get_record_field, get_record_elements, is_any_native_record,
//! is_native_record, is_record_accessible) plus the `erlang:is_record/1,2,3`
//! BIFs against the mise-pinned OTP 29 oracle. Every expected value below is
//! byte-for-byte what OTP 29.0.5 returns for the same call (captured directly
//! from `escript`; see the oracle block at the bottom of this file).
//!
//! The fixture (`native_records.beam`, compiled from
//! `sources/native_records.erl` against the OTP 29.0.5 toolchain pinned in
//! `mise.toml`) is a real `.beam` per ADR 0008; it DEFINES native records
//! (`-record #point{...}` / `-export_record([...])`) and exercises them.
//!
//! The record opcodes are interpreter-only (the JIT deopts a record-bearing
//! function, per the v0.7 native-record scope), so this validates the interp
//! path with the production heap and root inventory. The `gc_stress`
//! case constructs 1000 records and forces a collection to prove the moving
//! collector traces record field values (arc-A discipline). The bounded
//! repeated-update case also runs its real fixture calls against pinned OTP.

#[path = "support/portable_terms.rs"]
mod portable_terms;
use portable_terms::*;

use std::fs;
use std::process::Command;

use dreamvm::Vm;
use dreamvm_test_fixtures::fixture_bytes;
use dreamvm_test_harness::Harness;
use dreamvm_test_toolchain::OtpInstallation;
use erly_etf::Term;

fn harness() -> Harness {
    let mut h = Harness::new();
    h.load_fixture("native_records")
        .expect("native_records.beam must load");
    h
}

fn atom(name: &str) -> Term {
    dreamvm_test_harness::parse_term_notation(name).expect("atom parse")
}

/// Call and assert the returned term equals the OTP notation `expected`.
fn assert_returns(h: &Harness, func: &str, args: &[Term], expected: &str) {
    let result = h.call("native_records", func, args);
    let got = match result.result.map(portable) {
        Ok(t) => t,
        Err(e) => panic!("{func} returned an error, expected {expected:?}: {e}"),
    };
    let want = dreamvm_test_harness::parse_term_notation(expected)
        .unwrap_or_else(|e| panic!("expected term {expected:?} failed to parse: {e}"));
    assert_eq!(
        got, want,
        "{func}{args:?}: DREAM returned {got:?}, OTP 29.0.5 returns {want:?}"
    );
}

fn call_ok(h: &Harness, func: &str, args: &[Term]) -> Term {
    h.call("native_records", func, args)
        .result
        .map(portable)
        .unwrap_or_else(|e| panic!("{func} errored: {e}"))
}

// ---------------------------------------------------------------------------
// Create + read
// ---------------------------------------------------------------------------

#[test]
fn create_local_and_read_fields() {
    let h = harness();
    // OTP: native_records:mk_get(3, 4) => {3, 4}
    assert_returns(&h, "mk_get", &[integer(3), integer(4)], "{3, 4}");
}

#[test]
fn create_with_defaults() {
    let h = harness();
    // OTP: native_records:defaults() => {1, [x,y,z], {tag,1}, #{k => v}}
    let got = call_ok(&h, "defaults", &[]);
    let Term::Tuple(elems) = &got else {
        panic!("defaults did not return a tuple: {got:?}");
    };
    assert_eq!(elems.len(), 4);
    assert_eq!(elems[0], integer(1));
    assert_eq!(
        elems[1],
        dreamvm_test_harness::parse_term_notation("[x, y, z]").unwrap()
    );
    assert_eq!(
        elems[2],
        dreamvm_test_harness::parse_term_notation("{tag, 1}").unwrap()
    );
    // 4th field default is a map #{k => v}.
    let want_map = Term::Map(vec![(atom("k"), atom("v"))]);
    assert_eq!(elems[3], want_map, "map default field must survive create");
}

// ---------------------------------------------------------------------------
// Update-copy
// ---------------------------------------------------------------------------

#[test]
fn update_preserves_unchanged_fields() {
    let h = harness();
    // OTP: native_records:update(1, 7) => {7, 99}
    // (P0 = #point{x=1, y=99}; P1 = P0#point{x=7}; {P1.x, P1.y})
    assert_returns(&h, "update", &[integer(1), integer(7)], "{7, 99}");
}

#[test]
fn repeated_native_record_updates_match_pinned_otp() {
    const ROWS: [(&str, i64, &str); 6] = [
        ("update_register_fixed", 1, "{0, 1, 1, 99}"),
        ("update_register_fixed", 4096, "{0, 8390656, 1, 99}"),
        (
            "update_literal_fixed",
            1,
            "{0, 1, {f17_literal, [17, {nested, 29}]}, 99}",
        ),
        (
            "update_literal_fixed",
            4096,
            "{0, 4096, {f17_literal, [17, {nested, 29}]}, 99}",
        ),
        ("create_fixed", 1, "{0, 1}"),
        ("create_fixed", 4096, "{0, 8390656}"),
    ];

    let otp = OtpInstallation::discover().expect("pinned OTP must be installed");
    otp.require_pinned_version()
        .expect("OTP version must match the workspace pin");
    otp.require_canonical_beam().expect("oracle must be C BEAM");

    let directory = tempfile::tempdir().expect("temporary OTP oracle directory");
    let beam_path = directory.path().join("native_records.beam");
    let output_path = directory.path().join("native-record-results.etf");
    fs::write(&beam_path, fixture_bytes("native_records"))
        .expect("write the exact committed native_records fixture");
    let eval = concat!(
        "[Beam,Output]=init:get_plain_arguments(),",
        "{ok,Bytes}=file:read_file(Beam),",
        "{module,native_records}=code:load_binary(native_records,Beam,Bytes),",
        "Rows=[native_records:update_register_fixed(1),",
        "native_records:update_register_fixed(4096),",
        "native_records:update_literal_fixed(1),",
        "native_records:update_literal_fixed(4096),",
        "native_records:create_fixed(1),",
        "native_records:create_fixed(4096)],",
        "ok=file:write_file(Output,term_to_binary(Rows)),halt(0)."
    );
    let erl = otp.executable("erl").expect("pinned erl executable");
    #[cfg(unix)]
    let mut command = {
        let mut command = Command::new("timeout");
        command.args(["--kill-after=5s", "20s"]).arg(erl);
        command
    };
    #[cfg(not(unix))]
    let mut command = Command::new(erl);
    let path = std::env::var_os("PATH").expect("PATH is required to start OTP tools");
    let oracle = command
        .env_clear()
        .env("PATH", path)
        .env("HOME", directory.path())
        .env("TMPDIR", directory.path())
        .env("LANG", "C")
        .env("LC_ALL", "C")
        .args([
            "+S",
            "1:1",
            "-noshell",
            "-boot",
            "no_dot_erlang",
            "-eval",
            eval,
            "-extra",
        ])
        .arg(&beam_path)
        .arg(&output_path)
        .current_dir(directory.path())
        .output()
        .expect("run pinned OTP native-record oracle");
    assert!(
        oracle.status.success(),
        "pinned OTP rejected the committed fixture: {}",
        String::from_utf8_lossy(&oracle.stderr)
    );
    let otp_rows = erly_etf::decode_with_prefix(
        &fs::read(&output_path).expect("OTP must write every fixed-work result"),
    )
    .expect("OTP output must be one ETF term");
    let Term::List {
        elements: otp_rows,
        tail,
    } = &otp_rows
    else {
        panic!("OTP results must be a proper list");
    };
    assert_eq!(tail.as_ref(), &Term::Nil);
    assert_eq!(otp_rows.len(), ROWS.len());

    let mut vm = Vm::new();
    vm.load_bytes(fixture_bytes("native_records"))
        .expect("committed native_records fixture must load");
    for ((function, iterations, notation), otp_row) in ROWS.into_iter().zip(otp_rows.iter()) {
        let args = [integer(iterations)];
        let actual = vm
            .run_scheduled_etf("native_records", function, &args)
            .map(dreamvm_etf::owned_to_etf)
            .unwrap_or_else(|error| panic!("DREAM {function}/{iterations} failed: {error}"))
            .expect("fixed-work record result must project to ETF");
        let expected = dreamvm_test_harness::parse_term_notation(notation)
            .expect("fixed OTP result notation must parse");
        assert_eq!(actual, expected, "DREAM {function}/{iterations}");
        assert_eq!(&actual, otp_row, "DREAM and OTP {function}/{iterations}");
    }
}

#[test]
fn native_record_consumer_fixture_lowers_to_put_record_update_and_create() {
    use dreamvm_ir::{Instruction, ModuleValue, Operand};

    fn body<'a>(
        module: &'a dreamvm_ir::DreamModule,
        name: &str,
        arity: u32,
    ) -> (&'a dreamvm_ir::FunctionIr, &'a [Instruction]) {
        let range = module
            .function_instruction_ranges()
            .find(|range| {
                range.function.arity == arity
                    && module
                        .atom(range.function.name)
                        .is_some_and(|atom| atom.as_str() == name)
            })
            .unwrap_or_else(|| panic!("native_records.beam must contain {name}/{arity}"));
        (range.function, &module.instructions[range.instructions])
    }

    let parsed = dreamvm_loader::parse_beam(fixture_bytes("native_records"))
        .expect("the committed native_records.beam must parse");
    let module = dreamvm_ir::lower(&parsed, &dreamvm_bif_erlang::BifTable::new())
        .expect("the committed native_records.beam must lower");

    for (wrapper_name, loop_name, literal_update) in [
        ("update_register_fixed", "update_register_fixed", false),
        ("update_literal_fixed", "update_literal_fixed", true),
    ] {
        let (_, wrapper) = body(&module, wrapper_name, 1);
        let (loop_function, loop_body) = body(&module, loop_name, 3);
        assert!(
            wrapper.iter().any(|instruction| matches!(
                instruction,
                Instruction::Call { arity: 3, label }
                    | Instruction::CallOnly { arity: 3, label }
                    if *label == loop_function.entry
            )),
            "{wrapper_name}/1 must enter its repeated /3 loop"
        );
        let record_updates: Vec<_> = loop_body
            .iter()
            .filter_map(|instruction| match instruction {
                Instruction::PutRecord {
                    src: Operand::Register(_),
                    updates,
                    ..
                } => Some(updates),
                _ => None,
            })
            .collect();
        assert_eq!(
            record_updates.len(),
            1,
            "{loop_name}/3 must execute one native-record PutRecord update"
        );
        assert_eq!(record_updates[0].len(), 1);
        if literal_update {
            assert!(matches!(
                &record_updates[0][0].1,
                Operand::Literal(value) if matches!(value.as_ref(), ModuleValue::Image(_))
            ));
        } else {
            assert!(matches!(
                &record_updates[0][0].1,
                Operand::Register(_)
            ));
        }
    }

    let (_, create_wrapper) = body(&module, "create_fixed", 1);
    let (create_function, create_loop) = body(&module, "create_fixed", 2);
    assert!(
        create_wrapper.iter().any(|instruction| matches!(
            instruction,
            Instruction::Call { arity: 2, label }
                | Instruction::CallOnly { arity: 2, label }
                if *label == create_function.entry
        )),
        "create_fixed/1 must enter its repeated /2 control loop"
    );
    let fresh_records: Vec<_> = create_loop
        .iter()
        .filter_map(|instruction| match instruction {
            Instruction::PutRecord {
                src: Operand::Literal(value),
                updates,
                ..
            } if matches!(value.as_ref(), ModuleValue::Nil) => Some(updates.len()),
            _ => None,
        })
        .collect();
    assert_eq!(
        fresh_records,
        [2],
        "create_fixed/2 must retain its adjacent fresh-record PutRecord control"
    );
}

// ---------------------------------------------------------------------------
// Pattern match on record name (is_any_native_record + is_native_record)
// ---------------------------------------------------------------------------

#[test]
fn pattern_match_record_name() {
    let h = harness();
    assert_returns(&h, "rname", &[atom("a")], "point");
    assert_returns(&h, "rname", &[atom("b")], "pt3");
    assert_returns(&h, "rname", &[atom("other")], "other");
}

// ---------------------------------------------------------------------------
// erlang:is_record/1,2,3 BIFs (dynamic)
// ---------------------------------------------------------------------------

#[test]
fn is_record_bifs() {
    let h = harness();
    // is_record/1
    assert_returns(&h, "isrec1", &[atom("point")], "true");
    assert_returns(&h, "isrec1", &[atom("notrec")], "false");
    // is_record/2 (Term, Name)
    assert_returns(&h, "isrec2", &[atom("point"), atom("point")], "true");
    assert_returns(&h, "isrec2", &[atom("point"), atom("pt3")], "false");
    // is_record/3 (Term, Module, Name)
    assert_returns(
        &h,
        "isrec3",
        &[atom("pt3"), atom("native_records"), atom("pt3")],
        "true",
    );
    assert_returns(
        &h,
        "isrec3",
        &[atom("pt3"), atom("othermod"), atom("pt3")],
        "false",
    );
}

// ---------------------------------------------------------------------------
// External (exported) record create + read; accessibility
// ---------------------------------------------------------------------------

#[test]
fn external_record_create_and_read() {
    let h = harness();
    // OTP: native_records:ext_mk_get(5, 6) => {5, 6, 0}
    assert_returns(&h, "ext_mk_get", &[integer(5), integer(6)], "{5, 6, 0}");
}

#[test]
fn accessible_exported_record() {
    let h = harness();
    // OTP: native_records:accessible(exported) => {ok, 7}
    assert_returns(&h, "accessible", &[atom("exported")], "{ok, 7}");
}

#[test]
fn accessible_wrong_record_is_badrecord() {
    let h = harness();
    // OTP: accessible(wrong) => {error, {badrecord, #native_records:point{...}}}
    // The badrecord payload is the offending record itself; verify structurally.
    let got = call_ok(&h, "accessible", &[atom("wrong")]);
    let Term::Tuple(outer) = &got else {
        panic!("expected {{error, _}} tuple: {got:?}");
    };
    assert_eq!(outer.len(), 2);
    assert_eq!(outer[0], atom("error"));
    let Term::Tuple(inner) = &outer[1] else {
        panic!("expected {{badrecord, _}} tuple: {got:?}");
    };
    assert_eq!(inner[0], atom("badrecord"));
    let Term::NativeRecord(rec) = &inner[1] else {
        panic!("badrecord payload must be the offending native record");
    };
    assert_eq!(rec.name.as_str(), "point");
    assert_eq!(rec.module.as_str(), "native_records");
}

// ---------------------------------------------------------------------------
// Error semantics: novalue / badfield / badrecord
// ---------------------------------------------------------------------------

#[test]
fn error_novalue_on_missing_mandatory_field() {
    let h = harness();
    // OTP: err_novalue() => {novalue, {{native_records, mand}, req}}
    assert_returns(
        &h,
        "err_novalue",
        &[],
        "{novalue, {{native_records, mand}, req}}",
    );
}

#[test]
fn error_badfield_on_unknown_field_create() {
    let h = harness();
    // OTP: err_badfield_create() => {badfield, {{native_records, pt3}, bad}}
    assert_returns(
        &h,
        "err_badfield_create",
        &[],
        "{badfield, {{native_records, pt3}, bad}}",
    );
}

#[test]
fn error_badfield_on_unknown_field_update() {
    let h = harness();
    // OTP: err_badfield_update(1) => {badfield, {{native_records, pt3}, bad}}
    assert_returns(
        &h,
        "err_badfield_update",
        &[integer(1)],
        "{badfield, {{native_records, pt3}, bad}}",
    );
}

#[test]
fn error_badfield_on_unknown_field_read() {
    let h = harness();
    // OTP: err_badfield_read() => {badfield, {{native_records, pt3}, bad}}
    assert_returns(
        &h,
        "err_badfield_read",
        &[],
        "{badfield, {{native_records, pt3}, bad}}",
    );
}

#[test]
fn error_badrecord_on_wrong_type_read() {
    let h = harness();
    // OTP: err_badrecord_read(notrec) => {badrecord, {a, b, c}}
    assert_returns(
        &h,
        "err_badrecord_read",
        &[atom("notrec")],
        "{badrecord, {a, b, c}}",
    );
    // OTP: err_badrecord_read(pt3) => {badrecord, #native_records:pt3{...}}
    // (reading #point.x from a #pt3 record). Verify structurally.
    let got = call_ok(&h, "err_badrecord_read", &[atom("pt3")]);
    let Term::Tuple(t) = &got else {
        panic!("expected {{badrecord, _}}: {got:?}");
    };
    assert_eq!(t[0], atom("badrecord"));
    let Term::NativeRecord(rec) = &t[1] else {
        panic!("badrecord payload is a record");
    };
    assert_eq!(rec.name.as_str(), "pt3");
}

#[test]
fn error_badrecord_on_wrong_type_update() {
    let h = harness();
    // OTP: err_badrecord_update(notrec) => {badrecord, {a, b, c}}
    assert_returns(
        &h,
        "err_badrecord_update",
        &[atom("notrec")],
        "{badrecord, {a, b, c}}",
    );
}

// ---------------------------------------------------------------------------
// GC: records must survive a collection with their field values intact
// ---------------------------------------------------------------------------

#[test]
fn records_survive_garbage_collection() {
    let h = harness();
    // gc_stress(1000) builds 1000 #point{x=I, y=I*I} records, forces a
    // garbage_collect/0, then re-reads every field. It returns the count of
    // records whose fields did NOT survive intact -- 0 means the moving
    // collector traced every record field value correctly. OTP: 0.
    assert_returns(&h, "gc_stress", &[integer(1000)], "0");
}
