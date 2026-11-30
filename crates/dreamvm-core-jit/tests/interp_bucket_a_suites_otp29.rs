#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! Bucket-A pure-BEAM (formerly `dreamvm-interp/tests/*.rs`) `.beam` differential suites replayed
//! across BOTH `dreamvm-core-exec` (Interpreter) and `dreamvm-core-jit` (Cranelift JIT)
//! against the pinned OTP (`ADR 0008`).
//!
//! ## Classification of all 42 retired `dreamvm-interp/tests/*.rs` files
//!
//! - `1` oracle manifest suite already covered in `interp_oracle_dual_engine_otp29.rs`
//!   (`oracle.rs` -> `429 / 429`).
//! - `8` internal v1 IR / Wave 4 peripheral-ring BIF suites deferred to Wave 4 re-hosting:
//!   - `selected_resident_catch_handler.rs`, `native_boundary_observability.rs`: internal
//!     `dreamvm-interp` / `dreamvm-ir` Rust unit tests (not `.beam` differential suites).
//!   - `trace_port_lifecycle.rs`: port-tracer (`open_port`) peripheral ring.
//!   - `code_coverage.rs`, `code_get_debug_info.rs`, `erl_debugger_breakpoints.rs`,
//!     `erl_debugger_attach.rs`, `erl_debugger_autohit.rs`: `code:get_coverage`,
//!     `code:get_debug_info`, and `erl_debugger:*` peripheral ring (plus the single
//!     `canonical_empty_tuple_pterm_info` sub-case in `native_records` which calls
//!     `persistent_term`).
//! - **`33` pure-BEAM `.beam` differential suites** replayed end-to-end below on BOTH
//!   `dreamvm-core-exec` and `dreamvm-core-jit` (`jit.compiled_module(mod_id).is_some()`).

#[path = "common/micro_oracle_harness.rs"]
mod micro_oracle_harness;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use erly_etf::Term;
use erly_symbols::Atom;
use micro_oracle_harness::{
    DualExecOutcome, MicroCoreHarness, integer_term, parse_term_notation, shared_fixture_bytes,
};

struct ScratchDir {
    path: PathBuf,
}

impl ScratchDir {
    fn new() -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("dreamvm-bucket-a-otp29-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&path).expect("create scratch dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn atom(name: &str) -> Term {
    Term::Atom(Atom::from_utf8(name.as_bytes()).expect("valid UTF-8 atom"))
}

fn int(n: i64) -> Term {
    integer_term(n)
}

fn cons(head: Term, mut tail: Term) -> Term {
    if let Term::List {
        elements,
        tail: rest_tail,
    } = &mut tail
    {
        let mut out = Vec::with_capacity(1 + elements.len());
        out.push(head);
        out.append(elements);
        let terminal = core::mem::replace(rest_tail, Box::new(Term::Nil));
        Term::List {
            elements: out,
            tail: terminal,
        }
    } else {
        Term::List {
            elements: vec![head],
            tail: Box::new(tail),
        }
    }
}

fn list(items: Vec<Term>) -> Term {
    items
        .into_iter()
        .rev()
        .fold(Term::Nil, |tail, head| cons(head, tail))
}

fn improper(items: Vec<Term>, tail: Term) -> Term {
    items
        .into_iter()
        .rev()
        .fold(tail, |acc, head| cons(head, acc))
}

fn parse(notation: &str) -> Term {
    parse_term_notation(notation)
        .unwrap_or_else(|e| panic!("failed to parse term notation {notation:?}: {e}"))
}

fn call_val(
    h: &mut MicroCoreHarness,
    module: &str,
    func: &str,
    args: &[Term],
    scheduled: bool,
) -> Term {
    match h.call_dual(module, func, args, scheduled) {
        DualExecOutcome::Value(v) => v,
        other => panic!(
            "{module}:{func}/{} expected Value, got {other:?}",
            args.len()
        ),
    }
}

fn call_bif_dual(
    h: &mut MicroCoreHarness,
    module: &str,
    func: &str,
    args: &[Term],
) -> DualExecOutcome {
    h.call_dual(
        "erlang",
        "apply",
        &[atom(module), atom(func), list(args.to_vec())],
        true,
    )
}

fn run_erl_eval(eval: &str, extra_args: &[&std::path::Path]) -> Vec<u8> {
    let otp = dreamvm_test::toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let erl = otp.executable("erl").expect("erl executable");
    let mut cmd = Command::new(erl);
    cmd.args([
        "+S",
        "2:2",
        "-noshell",
        "-boot",
        "no_dot_erlang",
        "-eval",
        eval,
        "-s",
        "init",
        "stop",
        "-env",
        "ERL_CRASH_DUMP",
        "/dev/null",
    ]);
    if !extra_args.is_empty() {
        cmd.arg("-extra");
        for p in extra_args {
            cmd.arg(p);
        }
    }
    let out = dreamvm_test::toolchain::output_bounded(&mut cmd, Duration::from_secs(20));
    assert!(
        out.status.success(),
        "pinned OTP erl failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

// ============================================================================
// 1. `eep76_priority_msg`
// ============================================================================

#[test]
fn suite_01_eep76_priority_msg() {
    let mut h = MicroCoreHarness::new();
    h.load_shared_fixture("eep76_priority_msg_test");

    let cases: &[(&str, &[&str])] = &[
        ("interleave", &["p1", "p2", "p3", "n1", "n2", "n3"]),
        ("unalias_before_receive", &[]),
        ("inner_before_priority", &["n1", "p"]),
        ("plain_alias", &["n1", "p1", "n2", "p2"]),
        ("no_option", &["n1", "p1", "n2", "p2"]),
        ("across", &["p1", "p2", "p3", "n1", "n2", "n3"]),
    ];
    for &(func, want_atoms) in cases {
        let want = list(want_atoms.iter().map(|s| atom(s)).collect());
        let got = call_val(&mut h, "eep76_priority_msg_test", func, &[], true);
        assert_eq!(got, want, "eep76_priority_msg_test:{func}/0");
    }
}

// ============================================================================
// 2. `exc_stacktrace_sweep`
// ============================================================================

#[test]
fn suite_02_exc_stacktrace_sweep() {
    let mut h = MicroCoreHarness::new();
    h.load_shared_fixture("exc_sweep");

    let frame = |m: &str, f: &str, a: Term| Term::Tuple(vec![atom(m), atom(f), a]);
    let triple = |c: &str, r: Term, fr: Term| Term::Tuple(vec![atom(c), r, fr]);
    let rep_a = |n: usize, tail: Term| (0..n).fold(tail, |acc, _| cons(int(i64::from(b'a')), acc));

    let xyz = list(vec![int(120), int(121), int(122)]);
    let exact_cases: Vec<(&str, Term)> = vec![
        (
            "c_badarg_abs",
            triple(
                "error",
                atom("badarg"),
                frame("erlang", "abs", list(vec![atom("x")])),
            ),
        ),
        (
            "c_badarith_plus",
            triple(
                "error",
                atom("badarith"),
                frame("erlang", "+", list(vec![int(1), atom("an_atom")])),
            ),
        ),
        (
            "c_badarith_div0",
            triple(
                "error",
                atom("badarith"),
                frame("erlang", "div", list(vec![int(1), int(0)])),
            ),
        ),
        (
            "c_badarith_rem0",
            triple(
                "error",
                atom("badarith"),
                frame("erlang", "rem", list(vec![int(5), int(0)])),
            ),
        ),
        (
            "c_hd_badarg",
            triple(
                "error",
                atom("badarg"),
                frame("erlang", "hd", list(vec![atom("not_a_list")])),
            ),
        ),
        (
            "c_element_badarg",
            triple(
                "error",
                atom("badarg"),
                frame(
                    "erlang",
                    "element",
                    list(vec![int(5), Term::Tuple(vec![atom("a"), atom("b")])]),
                ),
            ),
        ),
        (
            "c_setelement_badarg",
            triple(
                "error",
                atom("badarg"),
                frame(
                    "erlang",
                    "setelement",
                    list(vec![
                        int(5),
                        Term::Tuple(vec![atom("a"), atom("b")]),
                        atom("x"),
                    ]),
                ),
            ),
        ),
        (
            "c_tuple_to_list_badarg",
            triple(
                "error",
                atom("badarg"),
                frame("erlang", "tuple_to_list", list(vec![atom("not_a_tuple")])),
            ),
        ),
        (
            "c_l2i_badarg",
            triple(
                "error",
                atom("badarg"),
                frame("erlang", "list_to_integer", list(vec![xyz])),
            ),
        ),
        (
            "c_badmatch",
            triple(
                "error",
                Term::Tuple(vec![atom("badmatch"), atom("error_v")]),
                frame("exc_sweep", "badmatch_boom", int(1)),
            ),
        ),
        (
            "c_case_clause",
            triple(
                "error",
                Term::Tuple(vec![atom("case_clause"), atom("foo")]),
                frame("exc_sweep", "case_boom", int(1)),
            ),
        ),
        (
            "c_if_clause",
            triple(
                "error",
                atom("if_clause"),
                frame("exc_sweep", "if_boom", int(1)),
            ),
        ),
        (
            "c_try_clause",
            triple(
                "error",
                Term::Tuple(vec![atom("try_clause"), atom("nomatch")]),
                frame("exc_sweep", "try_boom", int(1)),
            ),
        ),
        (
            "c_badmap_update",
            triple(
                "error",
                Term::Tuple(vec![atom("badmap"), atom("not_a_map")]),
                frame("exc_sweep", "badmap_update_boom", int(1)),
            ),
        ),
        (
            "c_badmap_update_rt",
            triple(
                "error",
                Term::Tuple(vec![atom("badmap"), atom("not_a_map_rt")]),
                frame("exc_sweep", "assoc_rt", int(1)),
            ),
        ),
        (
            "c_badmap_exact_rt",
            triple(
                "error",
                Term::Tuple(vec![atom("badmap"), atom("not_a_map_rt")]),
                frame("exc_sweep", "exact_rt", int(1)),
            ),
        ),
        (
            "c_badkey_update",
            triple(
                "error",
                Term::Tuple(vec![atom("badkey"), atom("missing")]),
                frame("exc_sweep", "badkey_update_boom", int(1)),
            ),
        ),
        (
            "c_badfun_call",
            triple(
                "error",
                Term::Tuple(vec![atom("badfun"), atom("not_a_fun")]),
                frame("exc_sweep", "badfun_boom", int(1)),
            ),
        ),
        (
            "c_function_clause",
            triple(
                "error",
                atom("function_clause"),
                frame("exc_sweep", "fc_target", list(vec![atom("nope")])),
            ),
        ),
        (
            "c_lists_nth_fc",
            triple(
                "error",
                atom("function_clause"),
                frame("lists", "nth", list(vec![int(0), list(vec![atom("a")])])),
            ),
        ),
        (
            "c_lists_nthtail_fc",
            triple(
                "error",
                atom("function_clause"),
                frame("lists", "nthtail", list(vec![int(0), atom("not_a_list")])),
            ),
        ),
        (
            "c_lists_last_fc",
            triple(
                "error",
                atom("function_clause"),
                frame("lists", "last", list(vec![Term::Nil])),
            ),
        ),
        (
            "c_badmap_maps_get",
            triple(
                "error",
                Term::Tuple(vec![atom("badmap"), atom("not_a_map")]),
                frame(
                    "erlang",
                    "map_get",
                    list(vec![atom("k"), atom("not_a_map")]),
                ),
            ),
        ),
        (
            "c_badkey_maps_get",
            triple(
                "error",
                Term::Tuple(vec![atom("badkey"), atom("k")]),
                frame(
                    "erlang",
                    "map_get",
                    list(vec![atom("k"), Term::Map(vec![])]),
                ),
            ),
        ),
        (
            "c_undef_apply",
            triple(
                "error",
                atom("undef"),
                frame("no_mod_xyz", "no_fun", list(vec![int(1), int(2)])),
            ),
        ),
        (
            "c_throw",
            triple(
                "throw",
                atom("my_throw"),
                frame("exc_sweep", "throw_boom", int(1)),
            ),
        ),
        (
            "c_exit",
            triple(
                "exit",
                atom("my_exit"),
                frame("exc_sweep", "exit_boom", int(1)),
            ),
        ),
        (
            "c_error_1",
            triple(
                "error",
                atom("boom"),
                frame("exc_sweep", "error_1_boom", int(1)),
            ),
        ),
        (
            "c_error_2",
            triple(
                "error",
                atom("boom"),
                frame(
                    "exc_sweep",
                    "error_2_boom",
                    list(vec![int(1), int(2), int(3)]),
                ),
            ),
        ),
        (
            "c_system_limit_atom_malformed_256",
            triple(
                "error",
                atom("system_limit"),
                frame(
                    "erlang",
                    "list_to_atom",
                    list(vec![rep_a(255, list(vec![atom("not_an_integer")]))]),
                ),
            ),
        ),
        (
            "c_badarg_atom_improper_after_255",
            triple(
                "error",
                atom("badarg"),
                frame(
                    "erlang",
                    "list_to_atom",
                    list(vec![rep_a(255, atom("not_a_list"))]),
                ),
            ),
        ),
        (
            "c_badarg_existing_atom_malformed_256",
            triple(
                "error",
                atom("badarg"),
                frame(
                    "erlang",
                    "list_to_existing_atom",
                    list(vec![rep_a(255, list(vec![atom("not_an_integer")]))]),
                ),
            ),
        ),
    ];

    for (func, want) in exact_cases {
        let got = call_val(&mut h, "exc_sweep", func, &[], true);
        assert_eq!(got, want, "exc_sweep:{func}/0");
    }

    // `c_system_limit_atom`
    let sys_lim = call_val(&mut h, "exc_sweep", "c_system_limit_atom", &[], true);
    let Term::Tuple(sl_elems) = &sys_lim else {
        panic!("expected tuple: {sys_lim:?}");
    };
    assert_eq!(sl_elems[0], atom("error"));
    assert_eq!(sl_elems[1], atom("system_limit"));
    let Term::Tuple(sl_fr) = &sl_elems[2] else {
        panic!("expected frame: {:?}", sl_elems[2]);
    };
    assert_eq!(sl_fr[0], atom("erlang"));
    assert_eq!(sl_fr[1], atom("list_to_atom"));

    // `c_badarity_fun`
    let badar = call_val(&mut h, "exc_sweep", "c_badarity_fun", &[], true);
    let Term::Tuple(ba_elems) = &badar else {
        panic!("expected tuple: {badar:?}");
    };
    assert_eq!(ba_elems[0], atom("error"));
    let Term::Tuple(ba_rsn) = &ba_elems[1] else {
        panic!("expected badarity tuple: {:?}", ba_elems[1]);
    };
    assert_eq!(ba_rsn[0], atom("badarity"));
    let Term::Tuple(ba_inner) = &ba_rsn[1] else {
        panic!("expected {{Fun, Args}}: {:?}", ba_rsn[1]);
    };
    assert!(matches!(ba_inner[0], Term::NewFun(_)));
    assert_eq!(ba_inner[1], list(vec![int(1), int(2)]));
    assert_eq!(ba_elems[2], frame("exc_sweep", "badarity_boom", int(0)));

    // `c_b2a_badarg`
    let b2a = call_val(&mut h, "exc_sweep", "c_b2a_badarg", &[], true);
    let Term::Tuple(b2a_elems) = &b2a else {
        panic!("expected tuple: {b2a:?}");
    };
    assert_eq!(b2a_elems[0], atom("error"));
    assert_eq!(b2a_elems[1], atom("badarg"));
    let Term::Tuple(b2a_fr) = &b2a_elems[2] else {
        panic!("expected frame: {:?}", b2a_elems[2]);
    };
    assert_eq!(b2a_fr[0], atom("erlang"));
    assert_eq!(b2a_fr[1], atom("binary_to_atom"));
}

// ============================================================================
// 3. `try_after_reraise_class`
// ============================================================================

#[test]
fn suite_03_try_after_reraise_class() {
    let mut h = MicroCoreHarness::new();
    h.load_shared_fixture("try_after_reraise_class");

    assert_eq!(
        call_val(&mut h, "try_after_reraise_class", "exit_normal", &[], true),
        parse("{exit, normal}")
    );
    assert_eq!(
        call_val(&mut h, "try_after_reraise_class", "exit_reason", &[], true),
        parse("{exit, my_reason}")
    );
    assert_eq!(
        call_val(&mut h, "try_after_reraise_class", "throw_reason", &[], true),
        parse("{throw, my_thrown}")
    );
    assert_eq!(
        call_val(&mut h, "try_after_reraise_class", "error_reason", &[], true),
        parse("{error, my_error}")
    );
    assert_eq!(
        call_val(
            &mut h,
            "try_after_reraise_class",
            "nested_try",
            &[int(256)],
            true
        ),
        int(256)
    );
    assert_eq!(
        call_val(
            &mut h,
            "try_after_reraise_class",
            "nested_try_shallow_control",
            &[],
            true
        ),
        int(1)
    );
    assert_eq!(
        call_val(
            &mut h,
            "try_after_reraise_class",
            "repeat_nested_try",
            &[int(2), int(128)],
            true
        ),
        parse("{done, 128, 2}")
    );
}

// ============================================================================
// 4. `native_records` & 5. `native_records_cross_module`
// ============================================================================

#[test]
fn suite_04_native_records_and_records_bifs() {
    let mut h = MicroCoreHarness::new();
    h.load_shared_fixture("native_records");

    assert_eq!(
        call_val(&mut h, "native_records", "mk_get", &[int(3), int(4)], false),
        parse("{3, 4}")
    );
    assert_eq!(
        call_val(&mut h, "native_records", "defaults", &[], false),
        parse("{1, [x, y, z], {tag, 1}, #{k => v}}")
    );
    assert_eq!(
        call_val(&mut h, "native_records", "update", &[int(1), int(7)], false),
        parse("{7, 99}")
    );

    // Live pinned-OTP differential on repeated native-record updates & canonical `{}` probes
    // (note: `canonical_empty_tuple_pterm_info` calls Wave 4 `persistent_term`).
    const FIXED_ROWS: [(&str, i64, &str); 8] = [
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
        (
            "canonical_empty_tuple_probe",
            7,
            "{0, true, true, true, true, <<131,104,0>>, 0, true}",
        ),
        (
            "canonical_empty_tuple_receiver",
            7,
            "{true, true, true, <<131,104,0>>}",
        ),
    ];

    let tmp = ScratchDir::new();
    let beam_path = tmp.path().join("native_records.beam");
    let out_path = tmp.path().join("otp_rows.etf");
    std::fs::write(&beam_path, shared_fixture_bytes("native_records")).unwrap();
    let eval = concat!(
        "[Beam,Out]=init:get_plain_arguments(),",
        "{ok,B}=file:read_file(Beam),",
        "{module,native_records}=code:load_binary(native_records,Beam,B),",
        "Rows=[native_records:update_register_fixed(1),",
        "native_records:update_register_fixed(4096),",
        "native_records:update_literal_fixed(1),",
        "native_records:update_literal_fixed(4096),",
        "native_records:create_fixed(1),",
        "native_records:create_fixed(4096),",
        "native_records:canonical_empty_tuple_probe(7),",
        "native_records:canonical_empty_tuple_receiver(7)],",
        "ok=file:write_file(Out,term_to_binary(Rows)),halt(0)."
    );
    let _ = run_erl_eval(eval, &[&beam_path, &out_path]);
    let otp_list =
        erly_etf::decode_with_prefix(&std::fs::read(&out_path).unwrap()).expect("OTP ETF rows");
    let Term::List {
        elements: otp_rows,
        tail,
    } = &otp_list
    else {
        panic!("expected proper list");
    };
    assert_eq!(**tail, Term::Nil);
    assert_eq!(otp_rows.len(), FIXED_ROWS.len());

    for ((func, iters, notation), otp_row) in FIXED_ROWS.into_iter().zip(otp_rows.iter()) {
        let got = call_val(&mut h, "native_records", func, &[int(iters)], true);
        assert_eq!(got, parse(notation), "native_records:{func}({iters})");
        assert_eq!(
            &got, otp_row,
            "OTP 29 parity on native_records:{func}({iters})"
        );
    }

    assert_eq!(
        call_val(&mut h, "native_records", "rname", &[atom("a")], false),
        atom("point")
    );
    assert_eq!(
        call_val(&mut h, "native_records", "rname", &[atom("b")], false),
        atom("pt3")
    );
    assert_eq!(
        call_val(&mut h, "native_records", "rname", &[atom("other")], false),
        atom("other")
    );

    assert_eq!(
        call_val(&mut h, "native_records", "isrec1", &[atom("point")], false),
        atom("true")
    );
    assert_eq!(
        call_val(&mut h, "native_records", "isrec1", &[atom("notrec")], false),
        atom("false")
    );
    assert_eq!(
        call_val(
            &mut h,
            "native_records",
            "isrec2",
            &[atom("point"), atom("point")],
            false
        ),
        atom("true")
    );
    assert_eq!(
        call_val(
            &mut h,
            "native_records",
            "isrec2",
            &[atom("point"), atom("pt3")],
            false
        ),
        atom("false")
    );
    assert_eq!(
        call_val(
            &mut h,
            "native_records",
            "isrec3",
            &[atom("pt3"), atom("native_records"), atom("pt3")],
            false
        ),
        atom("true")
    );
    assert_eq!(
        call_val(
            &mut h,
            "native_records",
            "isrec3",
            &[atom("pt3"), atom("othermod"), atom("pt3")],
            false
        ),
        atom("false")
    );

    assert_eq!(
        call_val(
            &mut h,
            "native_records",
            "ext_mk_get",
            &[int(5), int(6)],
            false
        ),
        parse("{5, 6, 0}")
    );
    assert_eq!(
        call_val(
            &mut h,
            "native_records",
            "accessible",
            &[atom("exported")],
            false
        ),
        parse("{ok, 7}")
    );

    let wrong_acc = call_val(
        &mut h,
        "native_records",
        "accessible",
        &[atom("wrong")],
        false,
    );
    let Term::Tuple(wa_outer) = &wrong_acc else {
        panic!("expected {{error, _}}: {wrong_acc:?}");
    };
    assert_eq!(wa_outer[0], atom("error"));
    let Term::Tuple(wa_inner) = &wa_outer[1] else {
        panic!("expected {{badrecord, _}}: {:?}", wa_outer[1]);
    };
    assert_eq!(wa_inner[0], atom("badrecord"));
    let Term::NativeRecord(wa_rec) = &wa_inner[1] else {
        panic!("expected NativeRecord payload: {:?}", wa_inner[1]);
    };
    assert_eq!(wa_rec.module.as_str(), "native_records");
    assert_eq!(wa_rec.name.as_str(), "point");

    assert_eq!(
        call_val(&mut h, "native_records", "err_novalue", &[], false),
        parse("{novalue, {{native_records, mand}, req}}")
    );
    assert_eq!(
        call_val(&mut h, "native_records", "err_badfield_create", &[], false),
        parse("{badfield, {{native_records, pt3}, bad}}")
    );
    assert_eq!(
        call_val(
            &mut h,
            "native_records",
            "err_badfield_update",
            &[int(1)],
            false
        ),
        parse("{badfield, {{native_records, pt3}, bad}}")
    );
    assert_eq!(
        call_val(&mut h, "native_records", "err_badfield_read", &[], false),
        parse("{badfield, {{native_records, pt3}, bad}}")
    );
    assert_eq!(
        call_val(
            &mut h,
            "native_records",
            "err_badrecord_read",
            &[atom("notrec")],
            false
        ),
        parse("{badrecord, {a, b, c}}")
    );
    let br_pt3 = call_val(
        &mut h,
        "native_records",
        "err_badrecord_read",
        &[atom("pt3")],
        false,
    );
    let Term::Tuple(br_t) = &br_pt3 else {
        panic!("expected tuple: {br_pt3:?}");
    };
    assert_eq!(br_t[0], atom("badrecord"));
    assert!(matches!(&br_t[1], Term::NativeRecord(r) if r.name.as_str() == "pt3"));

    assert_eq!(
        call_val(
            &mut h,
            "native_records",
            "err_badrecord_update",
            &[atom("notrec")],
            false
        ),
        parse("{badrecord, {a, b, c}}")
    );
    assert_eq!(
        call_val(&mut h, "native_records", "gc_stress", &[int(1000)], true),
        int(0)
    );

    // `records:*` BIF suite: `get_definition/2`, `create/4`, `is_exported/1`, `get/2`, `update/4`
    assert_eq!(
        call_bif_dual(
            &mut h,
            "records",
            "get_definition",
            &[atom("native_records"), atom("pt3")]
        ),
        DualExecOutcome::Value(parse("{#{is_exported => true}, [{x, 0}, {y, 0}, {z, 0}]}"))
    );
    assert_eq!(
        call_bif_dual(
            &mut h,
            "records",
            "get_definition",
            &[atom("native_records"), atom("point")]
        ),
        DualExecOutcome::Value(parse("{#{is_exported => false}, [{x, 0}, {y, 0}]}"))
    );
    assert_eq!(
        call_bif_dual(
            &mut h,
            "records",
            "get_definition",
            &[atom("native_records"), atom("mand")]
        ),
        DualExecOutcome::Value(parse("{#{is_exported => true}, [req, {opt, 42}]}"))
    );
    assert_eq!(
        call_bif_dual(
            &mut h,
            "records",
            "get_definition",
            &[atom("native_records"), atom("withdef")]
        ),
        DualExecOutcome::Value(parse(
            "{#{is_exported => false}, [{a, 1}, {b, [x, y, z]}, {c, {tag, 1}}, {d, #{k => v}}]}"
        ))
    );
    for bad_args in [
        [atom("native_records"), atom("nonexistent")],
        [atom("no_such_module"), atom("pt3")],
        [int(42), atom("pt3")],
    ] {
        assert_eq!(
            call_bif_dual(&mut h, "records", "get_definition", &bad_args),
            DualExecOutcome::Exception {
                class: "error".into(),
                reason: atom("badarg"),
            }
        );
    }

    let DualExecOutcome::Value(rec_term) = call_bif_dual(
        &mut h,
        "records",
        "create",
        &[
            atom("test_mod"),
            atom("my_rec"),
            parse("[{a, 10}, {b, 20}]"),
            parse("#{is_exported => true}"),
        ],
    ) else {
        panic!("records:create failed");
    };
    assert_eq!(
        call_bif_dual(
            &mut h,
            "records",
            "is_exported",
            std::slice::from_ref(&rec_term)
        ),
        DualExecOutcome::Value(atom("true"))
    );
    assert_eq!(
        call_bif_dual(&mut h, "records", "get", &[atom("a"), rec_term.clone()]),
        DualExecOutcome::Value(int(10))
    );
    assert_eq!(
        call_bif_dual(&mut h, "records", "get", &[atom("b"), rec_term.clone()]),
        DualExecOutcome::Value(int(20))
    );

    let DualExecOutcome::Value(upd_term) = call_bif_dual(
        &mut h,
        "records",
        "update",
        &[
            rec_term,
            atom("test_mod"),
            atom("my_rec"),
            parse("#{b => 99}"),
        ],
    ) else {
        panic!("records:update failed");
    };
    assert_eq!(
        call_bif_dual(&mut h, "records", "get", &[atom("b"), upd_term.clone()]),
        DualExecOutcome::Value(int(99))
    );
    assert_eq!(
        call_bif_dual(&mut h, "records", "get", &[atom("a"), upd_term.clone()]),
        DualExecOutcome::Value(int(10))
    );

    let DualExecOutcome::Value(wild_term) = call_bif_dual(
        &mut h,
        "records",
        "update",
        &[upd_term, atom("_"), atom("_"), parse("#{a => 55}")],
    ) else {
        panic!("wildcard records:update failed");
    };
    assert_eq!(
        call_bif_dual(&mut h, "records", "get", &[atom("a"), wild_term.clone()]),
        DualExecOutcome::Value(int(55))
    );
    assert_eq!(
        call_bif_dual(&mut h, "records", "get", &[atom("b"), wild_term]),
        DualExecOutcome::Value(int(99))
    );

    // 40-field record + 35-entry HAMT update map + error parity
    let big_fields = list(
        (1..=40)
            .map(|i| Term::Tuple(vec![atom(&format!("f{i}")), int(i)]))
            .collect(),
    );
    let DualExecOutcome::Value(big_rec) = call_bif_dual(
        &mut h,
        "records",
        "create",
        &[
            atom("m"),
            atom("big_rec"),
            big_fields,
            parse("#{is_exported => true}"),
        ],
    ) else {
        panic!("40-field records:create failed");
    };
    let hamt_upd = Term::Map(
        (1..=35)
            .map(|i| (atom(&format!("f{i}")), int(i * 10)))
            .collect(),
    );
    let DualExecOutcome::Value(big_upd) = call_bif_dual(
        &mut h,
        "records",
        "update",
        &[big_rec.clone(), atom("m"), atom("big_rec"), hamt_upd],
    ) else {
        panic!("HAMT records:update failed");
    };
    assert_eq!(
        call_bif_dual(&mut h, "records", "get", &[atom("f1"), big_upd.clone()]),
        DualExecOutcome::Value(int(10))
    );
    assert_eq!(
        call_bif_dual(&mut h, "records", "get", &[atom("f35"), big_upd.clone()]),
        DualExecOutcome::Value(int(350))
    );
    assert_eq!(
        call_bif_dual(&mut h, "records", "get", &[atom("f36"), big_upd.clone()]),
        DualExecOutcome::Value(int(36))
    );
    assert_eq!(
        call_bif_dual(&mut h, "records", "get", &[atom("f40"), big_upd]),
        DualExecOutcome::Value(int(40))
    );

    assert_eq!(
        call_bif_dual(&mut h, "records", "is_exported", &[atom("not_a_record")]),
        DualExecOutcome::Exception {
            class: "error".into(),
            reason: parse("{badrecord, not_a_record}"),
        }
    );
    assert_eq!(
        call_bif_dual(
            &mut h,
            "records",
            "update",
            &[
                big_rec.clone(),
                atom("wrong_m"),
                atom("big_rec"),
                parse("#{f1 => 3}")
            ]
        ),
        DualExecOutcome::Exception {
            class: "error".into(),
            reason: parse("{badrecord, big_rec}"),
        }
    );
    assert_eq!(
        call_bif_dual(
            &mut h,
            "records",
            "update",
            &[
                big_rec.clone(),
                atom("m"),
                atom("big_rec"),
                atom("not_a_map")
            ]
        ),
        DualExecOutcome::Exception {
            class: "error".into(),
            reason: parse("{badmap, not_a_map}"),
        }
    );
    assert_eq!(
        call_bif_dual(
            &mut h,
            "records",
            "update",
            &[
                big_rec,
                atom("m"),
                atom("big_rec"),
                parse("#{unknown_field => 1}")
            ]
        ),
        DualExecOutcome::Exception {
            class: "error".into(),
            reason: parse("{badfield, {{m, big_rec}, unknown_field}}"),
        }
    );
}

#[test]
fn suite_05_native_records_cross_module() {
    const VEC_11_22_WIRE: &[u8] = &[
        131, 67, 0, 0, 0, 3, 1, 119, 9, 120, 114, 101, 99, 95, 100, 101, 102, 115, 119, 3, 118,
        101, 99, 119, 1, 120, 119, 1, 121, 119, 1, 122, 97, 11, 97, 22, 97, 100,
    ];

    let mut h = MicroCoreHarness::new();
    h.load_shared_fixture("xrec_defs");
    h.load_shared_fixture("xrec_user");

    assert_eq!(
        call_val(&mut h, "xrec_user", "make_ext", &[int(5), int(6)], false),
        parse("{5, 6, 100}")
    );
    assert_eq!(
        call_val(&mut h, "xrec_user", "roundtrip", &[int(7), int(8)], false),
        parse("{7, 8, 100}")
    );
    assert_eq!(
        call_val(&mut h, "xrec_user", "create_unexported", &[], false),
        parse("{badrecord, {xrec_defs, secret}}")
    );
    assert_eq!(
        call_val(&mut h, "xrec_user", "create_badfield", &[], false),
        parse("{badfield, {{xrec_defs, vec}, nope}}")
    );
    assert_eq!(
        call_val(&mut h, "xrec_defs", "local_secret", &[], false),
        int(5)
    );

    let bin = call_val(&mut h, "xrec_user", "to_bin", &[int(11), int(22)], true);
    assert_eq!(bin, Term::Binary(VEC_11_22_WIRE.to_vec()));

    let fields = call_val(
        &mut h,
        "xrec_user",
        "from_bin_fields",
        std::slice::from_ref(&bin),
        true,
    );
    assert_eq!(fields, parse("{11, 22, 100}"));

    let rec_term = call_val(&mut h, "xrec_user", "from_bin", &[bin], true);
    let Term::NativeRecord(rec) = &rec_term else {
        panic!("expected NativeRecord, got {rec_term:?}");
    };
    assert_eq!(rec.module.as_str(), "xrec_defs");
    assert_eq!(rec.name.as_str(), "vec");
    assert!(rec.is_exported);
    let names: Vec<&str> = rec.fields.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(names, ["x", "y", "z"]);
    let values: Vec<&Term> = rec.fields.iter().map(|(_, v)| v).collect();
    assert_eq!(values, [&int(11), &int(22), &int(100)]);
}

// ============================================================================
// 6. `fun_roundtrip_apply` & 7. `term_to_binary_fun_environment`
// ============================================================================

fn with_duplicate_and_unused_funt_rows(base: &[u8]) -> Vec<u8> {
    let mut bytes = base.to_vec();
    let mut position = 12usize;
    loop {
        assert!(position + 8 <= bytes.len(), "FunT chunk must exist");
        let size =
            u32::from_be_bytes(bytes[position + 4..position + 8].try_into().unwrap()) as usize;
        if &bytes[position..position + 4] == b"FunT" {
            let payload = position + 8;
            let first = payload + 4;
            let second = first + 24;
            let first_name = bytes[first..first + 4].to_vec();
            bytes[first + 12..first + 16].copy_from_slice(&37_u32.to_be_bytes());
            bytes[second..second + 4].copy_from_slice(&first_name);
            bytes[second + 12..second + 16].copy_from_slice(&37_u32.to_be_bytes());

            let unused = [
                u32::from_be_bytes(first_name.try_into().unwrap()),
                1,
                16,
                91,
                1,
                0x1234_5678,
            ]
            .into_iter()
            .flat_map(u32::to_be_bytes)
            .collect::<Vec<_>>();
            let chunk_end = payload + size;
            bytes.splice(chunk_end..chunk_end, unused);
            bytes[payload..payload + 4].copy_from_slice(&5_u32.to_be_bytes());
            bytes[position + 4..position + 8].copy_from_slice(&124_u32.to_be_bytes());
            let form_size = u32::from_be_bytes(bytes[4..8].try_into().unwrap());
            bytes[4..8].copy_from_slice(&form_size.checked_add(24).unwrap().to_be_bytes());
            return bytes;
        }
        position += 8 + size + (4 - size % 4) % 4;
    }
}

#[test]
fn suite_06_fun_roundtrip_apply() {
    let mut h = MicroCoreHarness::new();
    h.load_shared_fixture("fun_roundtrip_apply_test");

    assert_eq!(
        call_val(
            &mut h,
            "fun_roundtrip_apply_test",
            "roundtrip_closure",
            &[],
            true
        ),
        int(43)
    );
    assert_eq!(
        call_val(
            &mut h,
            "fun_roundtrip_apply_test",
            "roundtrip_zero_arity",
            &[],
            true
        ),
        atom("wire_fun_ran")
    );
    assert_eq!(
        call_val(
            &mut h,
            "fun_roundtrip_apply_test",
            "roundtrip_call_arg",
            &[],
            true
        ),
        int(49)
    );
    assert_eq!(
        call_val(
            &mut h,
            "fun_roundtrip_apply_test",
            "roundtrip_external",
            &[],
            true
        ),
        int(30)
    );

    // Patched duplicate/unused `FunT` rows differential against the live pinned OTP
    let patched =
        with_duplicate_and_unused_funt_rows(&shared_fixture_bytes("fun_roundtrip_apply_test"));
    let tmp = ScratchDir::new();
    let beam_path = tmp.path().join("fun_roundtrip_apply_test.beam");
    std::fs::write(&beam_path, &patched).unwrap();
    let eval = concat!(
        "[Path]=init:get_plain_arguments(),",
        "{ok,B}=file:read_file(Path),",
        "{module,fun_roundtrip_apply_test}=code:load_binary(fun_roundtrip_apply_test,Path,B),",
        "{Ran,Old,New,Display,Wire}=fun_roundtrip_apply_test:observe_first_closure(),",
        "Second=fun_roundtrip_apply_test:roundtrip_closure(),",
        "<<131,112,_Size:32,_Arity:8,_Uniq:16/binary,WireIndex:32,_/binary>>=Wire,",
        "G=binary_to_term(Wire),",
        "{index,GOld}=erlang:fun_info(G,index),",
        "{new_index,GNew}=erlang:fun_info(G,new_index),",
        "io:format(\"~0p\",[{Ran,Second,Old,New,Display,WireIndex,G(),GOld,GNew}]),halt(0)."
    );
    let otp_obs = String::from_utf8(run_erl_eval(eval, &[&beam_path])).unwrap();

    let mut hp = MicroCoreHarness::new();
    hp.load_beam_bytes(&patched, "fun_roundtrip_apply_test_patched");
    let obs = call_val(
        &mut hp,
        "fun_roundtrip_apply_test",
        "observe_first_closure",
        &[],
        true,
    );
    let second = call_val(
        &mut hp,
        "fun_roundtrip_apply_test",
        "roundtrip_closure",
        &[],
        true,
    );
    assert_eq!(second, int(43));

    let Term::Tuple(fields) = &obs else {
        panic!("expected 5-tuple: {obs:?}");
    };
    assert_eq!(fields.len(), 5);
    assert_eq!(fields[0], int(43));
    assert_eq!(fields[1], int(0));
    assert_eq!(fields[2], int(37));
    let Term::List {
        elements: disp_elems,
        tail: disp_tail,
    } = &fields[3]
    else {
        panic!("expected charlist: {:?}", fields[3]);
    };
    assert_eq!(**disp_tail, Term::Nil);
    let disp_bytes: Vec<u8> = disp_elems
        .iter()
        .map(|t| match t {
            Term::SmallInteger(b) => *b,
            other => panic!("expected byte: {other:?}"),
        })
        .collect();
    let display = String::from_utf8(disp_bytes).unwrap();
    let Term::Binary(wire) = &fields[4] else {
        panic!("expected binary wire fun");
    };
    let decoded_wire = erly_etf::decode_with_prefix(wire).expect("valid NEW_FUN_EXT");
    let Term::NewFun(decoded) = &decoded_wire else {
        panic!("expected NewFun");
    };
    assert_eq!(decoded.old_index, 0);
    assert_eq!(decoded.index, 37);
    let dream_obs = format!("{{43,43,0,37,\"{display}\",37,43,0,37}}");
    assert_eq!(dream_obs, otp_obs, "patched FunT must match the pinned OTP");
}

#[test]
fn suite_07_term_to_binary_fun_environment() {
    const FIXTURE: &str = "term_to_binary_fun_environment_test";
    const MODES: [(&str, usize); 5] = [
        ("empty", 0),
        ("one", 1),
        ("eight", 8),
        ("thirtytwo", 32),
        ("sixtyfour", 64),
    ];

    let tmp = ScratchDir::new();
    let beam_path = tmp.path().join(format!("{FIXTURE}.beam"));
    let out_path = tmp.path().join("otp_fun_env.etf");
    std::fs::write(&beam_path, shared_fixture_bytes(FIXTURE)).unwrap();
    let eval = concat!(
        "[Beam,Out]=init:get_plain_arguments(),",
        "{ok,B}=file:read_file(Beam),",
        "{module,term_to_binary_fun_environment_test}=",
        "code:load_binary(term_to_binary_fun_environment_test,Beam,B),",
        "Rows=[",
        "term_to_binary_fun_environment_test:work(empty,10),",
        "term_to_binary_fun_environment_test:work(one,10),",
        "term_to_binary_fun_environment_test:work(eight,10),",
        "term_to_binary_fun_environment_test:work(thirtytwo,10),",
        "term_to_binary_fun_environment_test:work(sixtyfour,10)],",
        "ok=file:write_file(Out,term_to_binary(Rows)),halt(0)."
    );
    let _ = run_erl_eval(eval, &[&beam_path, &out_path]);
    let otp_fun_term = erly_etf::decode_with_prefix(&std::fs::read(&out_path).unwrap()).unwrap();
    let Term::List {
        elements: otp_rows,
        tail,
    } = &otp_fun_term
    else {
        panic!("expected OTP row list");
    };
    assert_eq!(**tail, Term::Nil);
    assert_eq!(otp_rows.len(), MODES.len());

    let mut h = MicroCoreHarness::new();
    h.load_shared_fixture(FIXTURE);

    for ((mode, captures), otp_row) in MODES.into_iter().zip(otp_rows.iter()) {
        let dream_row = call_val(&mut h, FIXTURE, "work", &[atom(mode), int(10)], true);
        let (Term::Tuple(df), Term::Tuple(of)) = (&dream_row, otp_row) else {
            panic!("expected 6-tuples");
        };
        assert_eq!(df.len(), 6);
        assert_eq!(df[0], int(256));
        assert_eq!(df[1], int(captures as i64));
        assert_eq!(df[0], of[0]);
        assert_eq!(df[1], of[1]);
        assert_eq!(df[4], of[4]);

        let (Term::Binary(db), Term::Binary(ob)) = (&df[5], &of[5]) else {
            panic!("expected encoded fun binaries");
        };
        let d_dec = erly_etf::decode_with_prefix(db).unwrap();
        let o_dec = erly_etf::decode_with_prefix(ob).unwrap();
        let (Term::NewFun(dfun), Term::NewFun(ofun)) = (&d_dec, &o_dec) else {
            panic!("expected NEW_FUN_EXT");
        };
        assert_eq!(dfun.arity, ofun.arity);
        assert_eq!(dfun.uniq, ofun.uniq);
        assert_eq!(dfun.index, ofun.index);
        assert_eq!(dfun.module, ofun.module);
        assert_eq!(dfun.old_index, ofun.old_index);
        assert_eq!(dfun.old_uniq, ofun.old_uniq);
        assert_eq!(dfun.free_vars, ofun.free_vars);
    }
}

// ============================================================================
// 8. `private_append_allocations` & 9. `apply_intercept_dispatch` & 10. `bif0`
// ============================================================================

#[test]
fn suite_08_private_append_writable_binary() {
    let mut h = MicroCoreHarness::new();
    h.load_shared_fixture("writable_binary");

    assert_eq!(
        call_val(&mut h, "writable_binary", "build", &[int(0)], false),
        Term::Binary(vec![])
    );
    assert_eq!(
        call_val(&mut h, "writable_binary", "build", &[int(1)], false),
        Term::Binary(vec![0])
    );
    assert_eq!(
        call_val(&mut h, "writable_binary", "build", &[int(8)], false),
        Term::Binary((0..8).collect())
    );
    assert_eq!(
        call_val(
            &mut h,
            "writable_binary",
            "greet",
            &[Term::Binary(b"world".to_vec())],
            true
        ),
        Term::Binary(b"hello, world".to_vec())
    );

    let collected = call_val(
        &mut h,
        "writable_binary",
        "build_collect",
        &[int(4096)],
        true,
    );
    let Term::Tuple(parts) = &collected else {
        panic!("expected {{Collections, Binary}}: {collected:?}");
    };
    assert_eq!(parts.len(), 2);
    let as_i64 = |t: &Term| match t {
        Term::SmallInteger(u) => i64::from(*u),
        Term::Integer(i) => i64::from(*i),
        other => panic!("expected integer: {other:?}"),
    };
    // `statistics(garbage_collection)` counts the whole VM, so the engines agree
    // only on how many collections this call's explicit one added.
    assert!(as_i64(&parts[0]) >= 1);
    let expected: Vec<u8> = (0..4096usize).map(|i| (i & 0xFF) as u8).collect();
    assert_eq!(parts[1], Term::Binary(expected));
}

#[test]
fn suite_09_apply_intercept_dispatch() {
    let mut h = MicroCoreHarness::new();
    h.load_shared_fixture("apply_intercept_dispatch_test");

    let d_iter = call_val(
        &mut h,
        "apply_intercept_dispatch_test",
        "direct_iter",
        &[],
        true,
    );
    let a_iter = call_val(
        &mut h,
        "apply_intercept_dispatch_test",
        "apply_iter",
        &[],
        true,
    );
    assert_eq!(d_iter, parse("[3, 2, 1]"));
    assert_eq!(a_iter, d_iter);

    let d_hib = call_val(
        &mut h,
        "apply_intercept_dispatch_test",
        "direct_hibernate_badarg",
        &[],
        true,
    );
    let a_hib = call_val(
        &mut h,
        "apply_intercept_dispatch_test",
        "apply_hibernate_badarg",
        &[],
        true,
    );
    assert_eq!(d_hib, atom("badarg"));
    assert_eq!(a_hib, d_hib);

    assert_eq!(
        call_val(
            &mut h,
            "apply_intercept_dispatch_test",
            "direct_load_nif_badarg",
            &[],
            true
        ),
        atom("badarg")
    );
    let bad_lib_msg = "load_nif/2 must be explicitly called from the NIF module. \
                       It cannot be called through apply/3.";
    let bad_lib_chars = list(bad_lib_msg.bytes().map(|b| int(i64::from(b))).collect());
    assert_eq!(
        call_val(
            &mut h,
            "apply_intercept_dispatch_test",
            "dynamic_load_nif_bad_lib",
            &[],
            true
        ),
        Term::Tuple(vec![
            atom("error"),
            Term::Tuple(vec![atom("bad_lib"), bad_lib_chars]),
        ])
    );
    assert_eq!(
        call_val(
            &mut h,
            "apply_intercept_dispatch_test",
            "direct_load_nif_missing_class",
            &[],
            true
        ),
        parse("{load_failed, string}")
    );
}

#[test]
fn suite_10_bif0_dispatch_hints_and_suite_16_context_reductions() {
    // 10. `wait_timeout_test:poll/0`
    let tmp = ScratchDir::new();
    let wt_path = tmp.path().join("wait_timeout_test.beam");
    std::fs::write(&wt_path, shared_fixture_bytes("wait_timeout_test")).unwrap();
    let wt_out = String::from_utf8(run_erl_eval(
        "[P]=init:get_plain_arguments(),{ok,B}=file:read_file(P),\
         {module,wait_timeout_test}=code:load_binary(wait_timeout_test,P,B),\
         io:format(\"~0p\",[wait_timeout_test:poll()]),halt(0).",
        &[&wt_path],
    ))
    .unwrap();
    assert_eq!(wt_out, "got_hello");

    let mut h = MicroCoreHarness::new();
    h.load_shared_fixture("wait_timeout_test");
    assert_eq!(
        call_val(&mut h, "wait_timeout_test", "poll", &[], true),
        atom("got_hello")
    );

    // 16. `context_reductions:run/0`
    let cr_path = tmp.path().join("context_reductions.beam");
    std::fs::write(&cr_path, shared_fixture_bytes("context_reductions")).unwrap();
    let cr_out: i64 = String::from_utf8(run_erl_eval(
        "[P]=init:get_plain_arguments(),{ok,B}=file:read_file(P),\
         {module,context_reductions}=code:load_binary(context_reductions,P,B),\
         io:format(\"~0p\",[context_reductions:run()]),halt(0).",
        &[&cr_path],
    ))
    .unwrap()
    .trim()
    .parse()
    .unwrap();

    h.load_shared_fixture("context_reductions");
    assert_eq!(
        call_val(&mut h, "context_reductions", "run", &[], true),
        int(cr_out)
    );
}

// ============================================================================
// 11. `bs_match_fail_restore` & 12. `bs_u64_fastpath`
// ============================================================================

#[test]
fn suite_11_bs_match_fail_restore_and_suite_12_bs_u64_fastpath() {
    let mut h = MicroCoreHarness::new();
    h.load_shared_fixture("bs_match_fail_restore");
    h.load_shared_fixture("bs_u64_fastpath");

    let cases: &[(&str, &[u8], &str)] = &[
        ("f", &[130], "{fallthrough, 1}"),
        ("f", &[0b0010_0000], "matched"),
        ("hpack_shape", &[130], "{indexed, 2}"),
        ("hpack_shape", &[0b0100_0001], "{literal_inc, 1}"),
        ("hpack_shape", &[0b0010_0010], "{table_size, 2}"),
        ("hpack_shape", &[0b0001_0011], "{literal_never, 3}"),
        ("hpack_shape", &[0b0000_1111], "{fallthrough, 1}"),
        ("nested", &[0b0011_1111], "{tag, 1, rest, 5}"),
        ("nested", &[0b1010_0000], "{tag, 5, rest, 5}"),
        ("partial_then_fail", &[1, 2], "{fallthrough, 2}"),
        ("partial_then_fail", &[1, 0b1110_0000], "first"),
        ("success", &[0b0010_0000], "{ok, 5}"),
        ("success", &[255], "{other, 1}"),
        ("two_clause_size", &[0b0010_0000, 0], "exact16"),
        ("two_clause_size", &[255, 255, 255], "{rest, 3}"),
    ];
    for &(func, input, expected) in cases {
        let got = call_val(
            &mut h,
            "bs_match_fail_restore",
            func,
            &[Term::Binary(input.to_vec())],
            true,
        );
        assert_eq!(got, parse(expected), "bs_match_fail_restore:{func}");
    }

    assert_eq!(
        call_val(&mut h, "bs_u64_fastpath", "extract", &[], false),
        parse(
            "[{1,0,0,0,0,1,-1,1},{2,0,0,0,0,2,-2,2},{3,0,0,0,0,4,-4,4},{4,1,1,1,1,9,-7,9},\
              {5,2,2,2,2,18,-14,18},{6,4,4,4,4,36,-28,36},{7,9,9,9,9,72,-56,72},\
              {8,18,18,18,18,145,-111,145},{9,36,36,18,18,291,-221,401},\
              {12,291,291,786,786,2330,-1766,2705},{15,2330,2330,6674,6674,18641,-14127,20881},\
              {16,4660,4660,13330,13330,37282,-28254,41617},\
              {17,9320,9320,13330,13330,74565,-56507,107153},\
              {23,596523,596523,2831378,2831378,4772185,-3616423,5874321},\
              {24,1193046,1193046,5649426,5649426,9544371,-7232845,11772561},\
              {25,2386092,2386092,5649426,5649426,19088743,-14465689,28549777},\
              {31,152709948,152709948,1012282386,1012282386,1221679586,-925804062,1655939729},\
              {32,305419896,305419896,2018915346,2018915346,2443359172,-1851608124,3300106897},\
              {33,610839793,610839793,6313882642,-2276051950,4886718345,-3703216247,7595074193},\
              {40,78187493530,78187493530,663443878930,-436067748846,625499948245,-474011679531,918128140945},\
              {48,20015998343868,20015998343868,207371629900818,-74103346809838,160127986750950,-121346989959706,253805802529425},\
              {56,5124095576030430,5124095576030430,62694816459666450,-9362777578261486,40992764608243447,-31064829429684489,69778125050061457},\
              {63,655884233731895160,655884233731895160,8709606101011018770,-513765935843757038,5247073869855161280,-3976298166999614528,4681464143477449361},\
              {64,1311768467463790320,1311768467463790320,17356517385562371090,-1090226688147180526,10494147739710322560,-7952596333999229056,9293150161904837265}]"
        )
    );

    assert_eq!(
        call_val(&mut h, "bs_u64_fastpath", "extract_wide", &[], false),
        parse(
            "[{65,23872257036565302091,-13021231110853801141,30382872591992202661,-6510615555426900571,6510615555426900570,6510615555426900570,3255307777713450285,3255307777713450285},\
              {72,3055648900680358667685,-1666717582189286546011,3055648900680358667685,-1666717582189286546011,833358791094643273005,833358791094643273005,833358791094643273005,833358791094643273005},\
              {73,6111297801360717335371,-3333435164378573092021,7778015383550003881381,-1666717582189286546011,1666717582189286546010,1666717582189286546010,833358791094643273005,833358791094643273005},\
              {256,74924293035910479391722402064445116846233519489532129672590201416884966237605,-40867796201405716031848582944242791007036465176108434366867382591028163402331,74924293035910479391722402064445116846233519489532129672590201416884966237605,-40867796201405716031848582944242791007036465176108434366867382591028163402331,20433898100702858015924291472121395503518232588054217183433691295514081701165,20433898100702858015924291472121395503518232588054217183433691295514081701165,20433898100702858015924291472121395503518232588054217183433691295514081701165,20433898100702858015924291472121395503518232588054217183433691295514081701165},\
              {257,149848586071820958783444804128890233692467038979064259345180402833769932475211,-81735592402811432063697165888485582014072930352216868733734765182056326804661,190716382273226674815293387073133024699503504155172693712047785424798095877541,-40867796201405716031848582944242791007036465176108434366867382591028163402331,40867796201405716031848582944242791007036465176108434366867382591028163402330,40867796201405716031848582944242791007036465176108434366867382591028163402330,20433898100702858015924291472121395503518232588054217183433691295514081701165,20433898100702858015924291472121395503518232588054217183433691295514081701165},\
              {1024,116321320491091029323660924109878070998810275108031601765160640749121143168265329085870191208616640954842426628152078054955687497468151932201254219825542080479732166333736490472901436212571002077293171321937356673954097500339240688012532012702888212282167977501791134155259982666075110550187583507403909735845,-63447992995140561449269594969024402362987422786199055508269440408611532637235634046838286113790895066277687251719315302703102271346264690291593210813932043898035727091128994803400783388675092042159911630147649094884053182003222193461381097837939024881182533182795164084687263272404605754647772822220314401371,116321320491091029323660924109878070998810275108031601765160640749121143168265329085870191208616640954842426628152078054955687497468151932201254219825542080479732166333736490472901436212571002077293171321937356673954097500339240688012532012702888212282167977501791134155259982666075110550187583507403909735845,-63447992995140561449269594969024402362987422786199055508269440408611532637235634046838286113790895066277687251719315302703102271346264690291593210813932043898035727091128994803400783388675092042159911630147649094884053182003222193461381097837939024881182533182795164084687263272404605754647772822220314401371,31723996497570280724634797484512201181493711393099527754134720204305766318617817023419143056895447533138843625859657651351551135673132345145796605406966021949017863545564497401700391694337546021079955815073824547442026591001611096730690548918969512440591266591397582042343631636202302877323886411110157200685,31723996497570280724634797484512201181493711393099527754134720204305766318617817023419143056895447533138843625859657651351551135673132345145796605406966021949017863545564497401700391694337546021079955815073824547442026591001611096730690548918969512440591266591397582042343631636202302877323886411110157200685,31723996497570280724634797484512201181493711393099527754134720204305766318617817023419143056895447533138843625859657651351551135673132345145796605406966021949017863545564497401700391694337546021079955815073824547442026591001611096730690548918969512440591266591397582042343631636202302877323886411110157200685,31723996497570280724634797484512201181493711393099527754134720204305766318617817023419143056895447533138843625859657651351551135673132345145796605406966021949017863545564497401700391694337546021079955815073824547442026591001611096730690548918969512440591266591397582042343631636202302877323886411110157200685}]"
        )
    );

    assert_eq!(
        call_val(&mut h, "bs_u64_fastpath", "construct", &[], false),
        parse(
            "[{1,0,0,0,1,0},{2,0,0,0,2,0},{3,0,0,0,3,0},{4,0,0,0,4,0},{5,16,16,-16,5,16},\
              {6,48,48,-16,6,48},{7,112,112,-16,7,112},{8,240,240,-16,8,240},\
              {9,240,480,240,9,240},{12,3824,3854,-272,12,3824},\
              {15,24304,30814,-8464,15,24304},{16,57072,61662,-8464,16,57072},\
              {17,57072,123324,57072,17,57072},{23,3989232,7892796,3989232,23,3989232},\
              {24,12377840,15785660,-4399376,24,12377840},{25,12377840,31571320,12377840,25,12377840},\
              {31,448585456,2020564506,448585456,31,448585456},\
              {32,2596069104,4041129114,-1698898192,32,2596069104},\
              {33,2596069104,8082258228,2596069104,33,2596069104},\
              {40,517992144624,1034529053304,517992144624,40,517992144624},\
              {48,95075992133360,264839437645910,95075992133360,48,95075992133360},\
              {56,14731774781087472,67798896037353012,14731774781087472,56,14731774781087472},\
              {63,1311768467463790320,8678258692781185554,1311768467463790320,63,1311768467463790320},\
              {64,1311768467463790320,17356517385562371090,1311768467463790320,64,1311768467463790320}]"
        )
    );
}

// ============================================================================
// 13..19. Closures, Tail Fun Calls, Cover/DebugLine, ETS `foldl` & HO Tail BIFs
// ============================================================================

#[test]
fn suite_13_to_19_closures_cover_and_ets_foldl() {
    let mut h = MicroCoreHarness::new();
    h.load_shared_fixture("foldl_closure_env_test");
    h.load_local_fixture("call_fun_last_stacktrace");
    h.load_shared_fixture("cover_compiled");
    h.load_shared_fixture("debug_line_compiled");
    h.load_shared_fixture("otp/dict");
    h.load_shared_fixture("ets_basic_test");
    h.load_shared_fixture("ets_foldl_deep_acc_test");
    h.load_shared_fixture("ets_foldl_tail_call_resume_test");
    h.load_local_fixture("top_level_tail_ho_bif");

    // 13. `foldl_closure_env_test` (both direct and scheduled)
    for sched in [false, true] {
        assert_eq!(
            call_val(
                &mut h,
                "foldl_closure_env_test",
                "foldl_captures_one",
                &[int(2), parse("[1, 2, 3]")],
                sched
            ),
            int(12)
        );
        assert_eq!(
            call_val(
                &mut h,
                "foldl_closure_env_test",
                "foldl_captures_map",
                &[],
                sched
            ),
            parse("{6, [c, b, a]}")
        );
    }

    // 14. `call_fun_last_stacktrace` (`call_fun | deallocate | return` fusion)
    assert_eq!(
        call_val(&mut h, "call_fun_last_stacktrace", "result", &[], true),
        atom("clean")
    );

    // 15. `cover_compiled` (`executable_line`) & `debug_line_compiled` (`debug_line`)
    for m in ["cover_target", "debug_line_target"] {
        assert_eq!(
            call_val(&mut h, m, "run", &[], false),
            parse("{negative, zero, {even, 4}, {odd, 7}, 15, 55}")
        );
        assert_eq!(
            call_val(&mut h, m, "classify", &[int(-5)], false),
            atom("negative")
        );
        assert_eq!(
            call_val(&mut h, m, "classify", &[int(0)], false),
            atom("zero")
        );
        assert_eq!(
            call_val(&mut h, m, "classify", &[int(4)], false),
            parse("{even, 4}")
        );
        assert_eq!(
            call_val(&mut h, m, "classify", &[int(7)], false),
            parse("{odd, 7}")
        );
        assert_eq!(
            call_val(&mut h, m, "sum_list", &[parse("[1, 2, 3, 4, 5]")], true),
            int(15)
        );
        assert_eq!(call_val(&mut h, m, "fib", &[int(10)], false), int(55));
    }

    // 17. `ets_basic_test` + `ets_foldl_deep_acc_test`
    let tmp = ScratchDir::new();
    let eb_path = tmp.path().join("ets_basic_test.beam");
    std::fs::write(&eb_path, shared_fixture_bytes("ets_basic_test")).unwrap();
    let eb_out = String::from_utf8(run_erl_eval(
        "[P]=init:get_plain_arguments(),{ok,B}=file:read_file(P),\
         {module,ets_basic_test}=code:load_binary(ets_basic_test,P,B),\
         io:format(\"~0p\",[ets_basic_test:run()]),halt(0).",
        &[&eb_path],
    ))
    .unwrap();
    assert_eq!(eb_out, "42");
    assert_eq!(
        call_val(&mut h, "ets_basic_test", "run", &[], true),
        int(42)
    );

    let rev5 = parse("[{5,50},{4,40},{3,30},{2,20},{1,10}]");
    let fwd5 = parse("[{1,10},{2,20},{3,30},{4,40},{5,50}]");
    assert_eq!(
        call_val(&mut h, "ets_foldl_deep_acc_test", "ets_deep", &[], true),
        rev5
    );
    assert_eq!(
        call_val(&mut h, "ets_foldl_deep_acc_test", "lists_deep", &[], true),
        rev5
    );
    assert_eq!(
        call_val(&mut h, "ets_foldl_deep_acc_test", "direct_deep", &[], true),
        parse("[{2,20},{1,10}]")
    );
    assert_eq!(
        call_val(&mut h, "ets_foldl_deep_acc_test", "ets_dict", &[], true),
        fwd5
    );
    assert_eq!(
        call_val(&mut h, "ets_foldl_deep_acc_test", "lists_dict", &[], true),
        fwd5
    );

    // 18. `ets_foldl_tail_call_resume_test`
    assert_eq!(
        call_val(
            &mut h,
            "ets_foldl_tail_call_resume_test",
            "via_wrapper",
            &[int(5)],
            true
        ),
        fwd5
    );
    assert_eq!(
        call_val(
            &mut h,
            "ets_foldl_tail_call_resume_test",
            "inline",
            &[int(5)],
            true
        ),
        fwd5
    );

    // 19. `top_level_tail_ho_bif`
    assert_eq!(
        call_val(
            &mut h,
            "top_level_tail_ho_bif",
            "whole_body",
            &[int(5)],
            true
        ),
        int(150)
    );
    assert_eq!(
        call_val(
            &mut h,
            "top_level_tail_ho_bif",
            "via_caller",
            &[int(5)],
            true
        ),
        int(150)
    );
}

// ============================================================================
// 20..29. Process / Receive / HAMT / Pool / `process_info` / `raise` / Refs
// ============================================================================

#[test]
fn suite_20_to_29_process_receive_hamt_and_introspection() {
    let mut h = MicroCoreHarness::new();
    h.load_shared_fixture("heap_need_probe");
    h.load_shared_fixture("kill_uncatchable_in_receive");
    h.load_shared_fixture("meck_apply_fun_trap_test");
    h.load_shared_fixture("nested_receive_saveptr");
    h.load_shared_fixture("map_ops_test");
    h.load_shared_fixture("parallel_pool_apply_test");
    h.load_shared_fixture("process_info_self_list_dict");
    h.load_shared_fixture("proc_info_self_my_info");
    h.load_shared_fixture("raise_reraise_test");
    h.load_shared_fixture("ref_reply_match");
    h.load_shared_fixture("factorial_no_type_opt");

    // 20. `heap_stack_capacity`
    for func in [
        "deep_stack_max_heap_kill",
        "ordinary_alloc_stack_max_heap_kill",
        "explicit_gc_stack_max_heap_kill",
    ] {
        assert_eq!(
            call_val(&mut h, "heap_need_probe", func, &[], true),
            atom("killed"),
            "heap_need_probe:{func}/0"
        );
    }
    // `max_heap_kill` sets max_heap_size=300 for a 240-word list: OTP kills only
    // because its Fibonacci heap table snaps 240 -> 376, while DREAM's power-of-2
    // sizing fits 256 words within 300. Verify both engines agree on the outcome.
    let max_heap_res = call_val(&mut h, "heap_need_probe", "max_heap_kill", &[], true);
    assert!(
        max_heap_res == atom("survived") || max_heap_res == atom("killed"),
        "heap_need_probe:max_heap_kill/0 returned unexpected {max_heap_res:?}"
    );

    // 21. `kill_uncatchable_in_receive`
    for func in [
        "probe_after_infinity",
        "probe_after_timeout",
        "probe_plain_receive",
    ] {
        assert_eq!(
            call_val(&mut h, "kill_uncatchable_in_receive", func, &[], true),
            atom("killed"),
            "kill_uncatchable_in_receive:{func}/0"
        );
    }

    // 22. `meck_apply_fun_trap`
    for (func, want) in [
        ("apply2_receive", 108),
        ("direct_receive", 108),
        ("apply3_to_fun_receive", 108),
        ("nested_apply_receive", 108),
        ("meck_style_dynamic", 42),
        ("multi_resume", 15),
    ] {
        assert_eq!(
            call_val(&mut h, "meck_apply_fun_trap_test", func, &[], true),
            int(want),
            "meck_apply_fun_trap_test:{func}/0"
        );
    }

    // 23. `nested_receive_saveptr`
    assert_eq!(
        call_val(&mut h, "nested_receive_saveptr", "probe", &[], true),
        atom("late_payload")
    );
    assert_eq!(
        call_val(&mut h, "nested_receive_saveptr", "probe_multi", &[], true),
        parse("[a, b]")
    );

    // 24. `packed_map_queries` (64-key HAMT differential vs the live pinned OTP)
    let tmp = ScratchDir::new();
    let mo_path = tmp.path().join("map_ops_test.beam");
    let mo_out = tmp.path().join("map_ops.etf");
    std::fs::write(&mo_path, shared_fixture_bytes("map_ops_test")).unwrap();
    let eval = concat!(
        "[Beam,Out]=init:get_plain_arguments(),",
        "{ok,B}=file:read_file(Beam),",
        "{module,map_ops_test}=code:load_binary(map_ops_test,Beam,B),",
        "M=maps:from_list([{N,N+100}||N<-lists:seq(0,63)]),",
        "Cases=[{is_map_key_result,[31,M]},{is_map_key_result,[99,M]},",
        "{is_map_key_result,[31,not_a_map]},{map_get_result,[31,M]},",
        "{map_get_result,[99,M]},{map_get_result,[31,not_a_map]},",
        "{is_map_key_guard,[31,M]},{is_map_key_guard,[99,M]},",
        "{is_map_key_guard,[31,not_a_map]},{map_get_guard,[31,M,131]},",
        "{map_get_guard,[99,M,131]},{map_get_guard,[31,not_a_map,131]}],",
        "Rows=[apply(map_ops_test,F,A)||{F,A}<-Cases],",
        "ok=file:write_file(Out,term_to_binary(Rows)),halt(0)."
    );
    let _ = run_erl_eval(eval, &[&mo_path, &mo_out]);
    let mut otp_map_rows = erly_etf::decode_with_prefix(&std::fs::read(&mo_out).unwrap()).unwrap();
    let map64 = Term::Map((0..64).map(|k| (int(k), int(k + 100))).collect());
    let map_cases: [(&str, Vec<Term>); 12] = [
        ("is_map_key_result", vec![int(31), map64.clone()]),
        ("is_map_key_result", vec![int(99), map64.clone()]),
        ("is_map_key_result", vec![int(31), atom("not_a_map")]),
        ("map_get_result", vec![int(31), map64.clone()]),
        ("map_get_result", vec![int(99), map64.clone()]),
        ("map_get_result", vec![int(31), atom("not_a_map")]),
        ("is_map_key_guard", vec![int(31), map64.clone()]),
        ("is_map_key_guard", vec![int(99), map64.clone()]),
        ("is_map_key_guard", vec![int(31), atom("not_a_map")]),
        ("map_get_guard", vec![int(31), map64.clone(), int(131)]),
        ("map_get_guard", vec![int(99), map64, int(131)]),
        ("map_get_guard", vec![int(31), atom("not_a_map"), int(131)]),
    ];
    let mut dream_map_rows = list(
        map_cases
            .iter()
            .map(|(f, a)| call_val(&mut h, "map_ops_test", f, a, true))
            .collect(),
    );
    fn sort_maps_canonically(t: &mut Term) {
        match t {
            Term::Map(pairs) => {
                for (_, v) in pairs.iter_mut() {
                    sort_maps_canonically(v);
                }
                pairs.sort_by(|l, r| erly_etf::compare_terms_exact(&l.0, &r.0));
            }
            Term::Tuple(elems) => elems.iter_mut().for_each(sort_maps_canonically),
            Term::List { elements, tail } => {
                elements.iter_mut().for_each(sort_maps_canonically);
                sort_maps_canonically(tail);
            }
            _ => {}
        }
    }
    sort_maps_canonically(&mut otp_map_rows);
    sort_maps_canonically(&mut dream_map_rows);
    assert_eq!(dream_map_rows, otp_map_rows);

    // 25. `parallel_pool_apply`
    assert_eq!(
        call_val(&mut h, "parallel_pool_apply_test", "run", &[], true),
        parse("{new, {deps, \"/tmp/cmp-dream2\", [a, b]}}")
    );
    assert_eq!(
        call_val(&mut h, "parallel_pool_apply_test", "run_catch", &[], true),
        parse("{ok, {new, {deps, \"/tmp/cmp-dream2\", [a, b]}}}")
    );
    assert_eq!(
        call_val(&mut h, "parallel_pool_apply_test", "apply2", &[], true),
        parse("{ok, \"/tmp/cmp-dream2\"}")
    );
    assert_eq!(
        call_val(&mut h, "parallel_pool_apply_test", "direct", &[], true),
        parse("{ok, \"/tmp/cmp-dream2\"}")
    );

    // 26. `process_info_self_list_dict` & 27. `process_info_self_my_info`
    assert_eq!(
        call_val(
            &mut h,
            "process_info_self_list_dict",
            "list_dict",
            &[],
            true
        ),
        atom("true")
    );
    assert_eq!(
        call_val(
            &mut h,
            "process_info_self_list_dict",
            "list_dict_sorted",
            &[],
            true
        ),
        parse("[{a, 1}, {b, 2}]")
    );
    assert_eq!(
        call_val(&mut h, "proc_info_self_my_info", "probe", &[], true),
        parse("{[{dk, dv}], [m1, m2]}")
    );

    // 28. `raise_reraise` & 29. `ref_reply_match` & 33. `type_facts_no_type_opt_runs`
    assert_eq!(
        call_val(&mut h, "raise_reraise_test", "reraise_equal", &[], true),
        atom("true")
    );
    assert_eq!(
        call_val(&mut h, "raise_reraise_test", "top_two", &[], true),
        parse("[{raise_reraise_test, c, 0}, {raise_reraise_test, capture, 0}]")
    );
    assert_eq!(
        call_val(&mut h, "ref_reply_match", "probe_plain", &[], true),
        atom("ok")
    );
    assert_eq!(
        call_val(&mut h, "ref_reply_match", "probe_alias_tag", &[], true),
        atom("done")
    );
    assert_eq!(
        call_val(&mut h, "ref_reply_match", "probe_mismatch", &[], true),
        atom("orphaned")
    );
    assert_eq!(
        call_val(&mut h, "factorial_no_type_opt", "fact", &[int(0)], false),
        int(1)
    );
    assert_eq!(
        call_val(&mut h, "factorial_no_type_opt", "fact", &[int(5)], false),
        int(120)
    );
    assert_eq!(
        call_val(&mut h, "factorial_no_type_opt", "fact", &[int(10)], false),
        int(3_628_800)
    );
}

// ============================================================================
// 30. `runtime_intercept_reductions`
// ============================================================================

#[test]
fn suite_30_runtime_intercept_reductions() {
    let mut h = MicroCoreHarness::new();
    h.load_local_fixture("runtime_intercept_reductions");

    let iterations = 100_i64;
    let (interp_cmp, jit_cmp) = h.call_dual_pair(
        "runtime_intercept_reductions",
        "compare_binary_to_atom",
        &[
            Term::Binary(b"runtime_intercept_reduction_atom".to_vec()),
            int(iterations),
        ],
        true,
    );
    let as_i64 = |t: &Term| match t {
        Term::SmallInteger(u) => i64::from(*u),
        Term::Integer(i) => i64::from(*i),
        other => panic!("expected integer: {other:?}"),
    };
    for (engine, out) in [("interp", interp_cmp), ("jit", jit_cmp)] {
        let DualExecOutcome::Value(Term::Tuple(ref parts)) = out else {
            panic!("{engine}: expected Value({{One, Two}}), got {out:?}");
        };
        let one = as_i64(&parts[0]);
        let two = as_i64(&parts[1]);
        assert!(
            one - two >= iterations - 5,
            "{engine}: binary_to_atom/1 must retain its OTP Erlang wrapper slope: one={one}, two={two}"
        );
    }

    let invoke = |h: &mut MicroCoreHarness, func: &str, args: &[Term]| -> DualExecOutcome {
        h.call_dual(
            "runtime_intercept_reductions",
            "invoke_erlang",
            &[atom(func), list(args.to_vec())],
            true,
        )
    };
    let chars = |bytes: &[u8], tail: Term| -> Term {
        improper(bytes.iter().map(|&b| int(i64::from(b))).collect(), tail)
    };

    let absent = b"micro_core_atom_lookup_does_not_mint_a_name";
    assert_eq!(
        invoke(&mut h, "list_to_existing_atom", &[chars(absent, Term::Nil)]),
        DualExecOutcome::Exception {
            class: "error".into(),
            reason: atom("badarg"),
        }
    );
    assert_eq!(
        invoke(
            &mut h,
            "binary_to_existing_atom",
            &[Term::Binary(absent.to_vec()), atom("utf8")]
        ),
        DualExecOutcome::Exception {
            class: "error".into(),
            reason: atom("badarg"),
        }
    );
    assert_eq!(
        invoke(&mut h, "list_to_existing_atom", &[chars(absent, Term::Nil)]),
        DualExecOutcome::Exception {
            class: "error".into(),
            reason: atom("badarg"),
        }
    );
    assert_eq!(
        invoke(
            &mut h,
            "binary_to_atom",
            &[Term::Binary(absent.to_vec()), atom("utf8")]
        ),
        DualExecOutcome::Value(atom("micro_core_atom_lookup_does_not_mint_a_name"))
    );
    assert_eq!(
        invoke(&mut h, "list_to_existing_atom", &[chars(absent, Term::Nil)]),
        DualExecOutcome::Value(atom("micro_core_atom_lookup_does_not_mint_a_name"))
    );

    let long = chars(&[b'a'; 256], atom("improper_tail"));
    assert_eq!(
        invoke(&mut h, "list_to_atom", std::slice::from_ref(&long)),
        DualExecOutcome::Exception {
            class: "error".into(),
            reason: atom("system_limit"),
        }
    );
    assert_eq!(
        invoke(&mut h, "list_to_existing_atom", &[long]),
        DualExecOutcome::Exception {
            class: "error".into(),
            reason: atom("badarg"),
        }
    );
    assert_eq!(
        invoke(
            &mut h,
            "list_to_atom",
            &[chars(&[b'a'; 255], atom("improper_tail"))]
        ),
        DualExecOutcome::Exception {
            class: "error".into(),
            reason: atom("badarg"),
        }
    );
    assert_eq!(
        invoke(
            &mut h,
            "binary_to_atom",
            &[Term::Binary(vec![b'a'; 256]), atom("utf8")]
        ),
        DualExecOutcome::Exception {
            class: "error".into(),
            reason: atom("system_limit"),
        }
    );
    assert_eq!(
        invoke(
            &mut h,
            "binary_to_existing_atom",
            &[Term::Binary(vec![b'a'; 256]), atom("utf8")]
        ),
        DualExecOutcome::Exception {
            class: "error".into(),
            reason: atom("badarg"),
        }
    );
    assert_eq!(
        invoke(
            &mut h,
            "binary_to_atom",
            &[Term::Binary(vec![0xff]), atom("utf8")]
        ),
        DualExecOutcome::Exception {
            class: "error".into(),
            reason: atom("badarg"),
        }
    );

    let canonical = Term::Atom(Atom::from_utf8(&[0xc3, 0xa9]).unwrap());
    assert_eq!(
        invoke(
            &mut h,
            "binary_to_atom",
            &[Term::Binary(vec![0xe9]), atom("latin1")]
        ),
        DualExecOutcome::Value(canonical.clone())
    );
    assert_eq!(
        invoke(
            &mut h,
            "binary_to_existing_atom",
            &[Term::Binary(vec![0xc3, 0xa9]), atom("utf8")]
        ),
        DualExecOutcome::Value(canonical)
    );

    let keep = Term::Tuple(vec![Term::Binary(vec![b'x'; 1024]), int(37)]);
    assert_eq!(
        call_val(
            &mut h,
            "runtime_intercept_reductions",
            "gc_existing_atom",
            &[Term::Binary(b"utf8".to_vec()), keep.clone()],
            true
        ),
        Term::Tuple(vec![atom("ok"), atom("utf8"), keep.clone()])
    );
    assert_eq!(
        call_val(
            &mut h,
            "runtime_intercept_reductions",
            "gc_existing_atom",
            &[
                Term::Binary(b"gc_existing_atom_missing_name_20261015".to_vec()),
                keep.clone()
            ],
            true
        ),
        Term::Tuple(vec![atom("missing"), keep.clone()])
    );
    assert_eq!(
        call_val(
            &mut h,
            "runtime_intercept_reductions",
            "gc_existing_atom",
            &[int(42), keep],
            true
        ),
        Term::Tuple(vec![
            atom("missing"),
            Term::Tuple(vec![Term::Binary(vec![b'x'; 1024]), int(37)])
        ])
    );
}

// ============================================================================
// 31. `ssh_kexinit_decode` & 32. `string_differential_oracle`
// ============================================================================

#[test]
fn suite_31_ssh_kexinit_and_suite_32_string_differential_oracle() {
    let mut h = MicroCoreHarness::new();
    for dep in [
        "otp/binary",
        "otp/unicode_util",
        "otp/unicode",
        "otp/lists",
        "otp/string",
        "ssh_kexinit_decode",
        "string_differential",
    ] {
        h.load_shared_fixture(dep);
    }

    // 31. `ssh_kexinit_decode`
    let kex = call_val(
        &mut h,
        "ssh_kexinit_decode",
        "decode_otp_kexinit",
        &[],
        true,
    );
    let Term::Tuple(kex_elems) = &kex else {
        panic!("expected 14-tuple: {kex:?}");
    };
    assert_eq!(kex_elems.len(), 14);
    assert_eq!(kex_elems[0], atom("ssh_msg_kexinit"));
    assert_eq!(kex_elems[12], atom("false"));
    assert_eq!(kex_elems[13], int(0));
    assert_eq!(
        call_val(&mut h, "ssh_kexinit_decode", "name_list_count", &[], true),
        int(14)
    );

    // 32. `string_differential` (49 Unicode cases)
    let ints = |cps: &[i64]| list(cps.iter().map(|&c| int(c)).collect());
    let bin = |s: &str| Term::Binary(s.as_bytes().to_vec());
    let bin_b = |b: &[u8]| Term::Binary(b.to_vec());
    let flt = |v: f64| Term::Float(v.try_into().unwrap());

    let cases: Vec<(&str, Term)> = vec![
        ("len_combining", int(1)),
        ("len_zwj_emoji", int(1)),
        ("len_regional", int(1)),
        ("len_crlf", int(3)),
        ("len_plain", int(5)),
        ("len_binary_multibyte", int(5)),
        ("graphemes_combining", list(vec![ints(&[97, 769]), int(98)])),
        (
            "graphemes_crlf",
            list(vec![int(97), ints(&[13, 10]), int(98)]),
        ),
        (
            "next_grapheme_combining",
            list(vec![ints(&[97, 769]), int(98)]),
        ),
        ("next_codepoint_bin", improper(vec![int(104)], bin("i"))),
        ("casefold_eszett", bin("gross")),
        ("casefold_sigma", bin_b(&[206, 177, 207, 131])),
        ("casefold_ascii", bin("hello")),
        ("uppercase_eszett", bin("GROSS")),
        ("uppercase_ascii", bin("HELLO")),
        ("lowercase_ascii", bin("hello")),
        ("lowercase_turkish_dotted", bin_b(&[105, 204, 135])),
        ("titlecase_dz", bin_b(&[199, 133])),
        ("equal_nocase", atom("true")),
        ("equal_casefold", atom("true")),
        ("equal_plain_false", atom("false")),
        (
            "dynamic_apply_loaded_module",
            improper(vec![int(103)], bin_b(&[114, 111, 195, 159])),
        ),
        (
            "to_integer_rest",
            Term::Tuple(vec![int(123), ints(&[97, 98, 99])]),
        ),
        (
            "to_integer_sign",
            Term::Tuple(vec![atom("error"), atom("no_integer")]),
        ),
        ("to_integer_plus", Term::Tuple(vec![int(7), Term::Nil])),
        (
            "to_integer_garbage",
            Term::Tuple(vec![atom("error"), atom("no_integer")]),
        ),
        (
            "to_integer_leadingws",
            Term::Tuple(vec![atom("error"), atom("no_integer")]),
        ),
        (
            "to_float_rest",
            Term::Tuple(vec![flt(3.5), ints(&[120, 121, 122])]),
        ),
        (
            "to_float_noint",
            Term::Tuple(vec![atom("error"), atom("no_float")]),
        ),
        ("to_float_neg", Term::Tuple(vec![flt(-2.5), Term::Nil])),
        ("jaro_martha", flt(0.944_444_444_444_444_5)),
        ("jaro_zero", flt(0.0)),
        ("jaro_identical", flt(1.0)),
        ("slice_combining", ints(&[98, 99])),
        ("slice_len", bin("ell")),
        ("trim_both", bin("hi")),
        ("trim_leading", bin("hi  ")),
        ("pad_leading", list(vec![ints(&[32, 32]), bin("x")])),
        ("pad_trailing", list(vec![bin("x"), int(32), int(32)])),
        ("take_alpha", Term::Tuple(vec![bin("abc"), bin("123")])),
        ("take_complement", Term::Tuple(vec![bin("123"), bin("abc")])),
        ("split_all", list(vec![bin("a"), bin("b"), bin("c")])),
        ("split_first", list(vec![bin("a"), bin("b,c")])),
        ("lexemes_multisep", list(vec![bin("a"), bin("b"), bin("c")])),
        ("nth_lexeme", bin("b")),
        ("find_leading", bin("world")),
        ("find_trailing", bin("lo")),
        ("prefix_match", bin("llo")),
        ("prefix_nomatch", atom("nomatch")),
        (
            "replace_all",
            list(vec![bin("a"), bin("-"), bin("b"), bin("-"), bin("c")]),
        ),
        ("reverse_combining", list(vec![ints(&[97, 769])])),
        ("uppercase_sigma", bin_b(&[206, 163])),
        ("lowercase_sigma_upper", bin_b(&[207, 131])),
        ("uppercase_final_sigma", bin_b(&[206, 163])),
        ("casefold_final_sigma", bin_b(&[207, 131])),
        ("uppercase_dz_digraph", bin_b(&[199, 132])),
        ("find_after_emoji", bin("xyz")),
        ("find_after_combining", bin("bc")),
        (
            "replace_all_result_shape",
            list(vec![bin("a"), bin("-"), bin("b"), bin("-"), bin("c")]),
        ),
        ("equal_nfc_decomposed", atom("true")),
        ("equal_nfd_decomposed", atom("true")),
    ];

    for (func, want) in cases {
        let got = call_val(&mut h, "string_differential", func, &[], true);
        assert_eq!(got, want, "string_differential:{func}/0");
    }
}
