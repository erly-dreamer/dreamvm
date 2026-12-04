// Round-trip-through-OTP property test for erly-erl-ast's pretty-printer.
//
// For each committed .beam fixture: parse the Dbgi chunk via erly-beam-format,
// parse to Module via erly_syntax::erl_ast::parse_forms, pretty-print via
// erly_syntax::erl_ast::print_module, then feed the printed source through the
// round_trip_probe.erl escript.  The probe compiles the source, extracts
// abstract_code from the resulting BEAM, and returns it as ETF hex.
//
// The test then decodes the ETF hex, parses the form list into a Module,
// and compares it to the original Module under the equivalence relation
// defined in `erly-syntax` and print.rs:1-9:
//
//   Anno-erased AST + Char-as-Integer + parenthesisation-ignored.
//
// Specifically:
//   - Every Anno is replaced with Anno::default() before comparison.
//     The pretty-printer emits no line numbers; OTP assigns its own on
//     recompile, so the line values will differ.
//   - Expr::Char is normalised to Expr::Integer; the printer writes a
//     character as its integer value.
//   - Form::File paths are normalised to basename only.  The probe's
//     normalise_file_attrs does this on the ETF before sending it back;
//     we do the same to the original Module so both sides carry just the
//     filename without its directory prefix.
//
// Availability-gated (NOT `#[ignore]`): each test self-skips via
// `escript_available()` when the BEAM toolchain is absent, and runs by default
// otherwise -- per `CONTRIBUTING.md` test discipline ("Live tests run by
// default"). `print_module` is load-bearing for the erly-cover-blocking form-patch
// path (which recompiles its output on real peers), so its OTP-compile fidelity
// must be checked in the standard gate, not left ignored.
//
// The probe lives at:
//   crates/xtask/oracles/erl-ast/round_trip_probe.erl

use std::io::Write;
use std::path::PathBuf;
use std::process::Stdio;
use std::str::FromStr;

use super::common;

use erly_beam::{DebugInfo, ParsedBeam};
use erly_etf::decode_with_prefix;
use erly_syntax::erl_ast::{Form, Module, for_equivalence, parse_forms, print_module};

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

// From erly-symbols (used by the existing realfixture.rs tests).
static TEST_SIMPLE_BEAM: &[u8] =
    include_bytes!("../../../erly-symbols/tests/fixtures/test_simple.beam");
static GLEAM_BEAM: &[u8] =
    include_bytes!("../../../erly-symbols/tests/fixtures/cross_lang_calls_gleam.beam");

// From erly-erl-rewrite -- these exercise case and if clause separators and
// guards.
static BOOL_OPS_BEAM: &[u8] = include_bytes!("../fixtures/bool_ops.beam");
static CASE_IF_BEAM: &[u8] = include_bytes!("../fixtures/case_if.beam");
static GUARDS_BEAM: &[u8] = include_bytes!("../fixtures/guards.beam");
static COMPREHENSIONS_BEAM: &[u8] = include_bytes!("../fixtures/comprehensions.beam");
static NESTED_BEAM: &[u8] = include_bytes!("../fixtures/nested.beam");
// Record wildcard field initialiser plus a multi-clause spec: the printer
// must render the wildcard as `_` (not the quoted atom `'_'`, which names
// an undeclared field) and emit the spec's named target once, with bare
// signatures after each `;`.
static RECORDS_AND_SPECS_BEAM: &[u8] = include_bytes!("../fixtures/records_and_specs.beam");
// Constructs whose printed text must keep its grammatical role: receive
// with and without `after`, a named fun's variable binder, qualified and
// unqualified catch patterns, compound binary segment values and sizes,
// escaped and non-ASCII strings in lists and binary segments, bitstring
// attribute values, and folded type constants.
static PRINTER_SYNTAX_BEAM: &[u8] = include_bytes!("../fixtures/printer_syntax.beam");
// A 1,200-element list literal: longer than the nesting bound, which list
// length does not count against.
static LONG_LIST_BEAM: &[u8] = include_bytes!("../fixtures/long_list.beam");

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn test_simple_round_trips() {
    assert_round_trips(TEST_SIMPLE_BEAM, "test_simple");
}

#[test]
fn gleam_compiled_round_trips() {
    assert_round_trips(GLEAM_BEAM, "cross_lang_calls_gleam");
}

#[test]
fn bool_ops_round_trips() {
    assert_round_trips(BOOL_OPS_BEAM, "bool_ops");
}

#[test]
fn case_if_round_trips() {
    assert_round_trips(CASE_IF_BEAM, "case_if");
}

#[test]
fn guards_round_trips() {
    assert_round_trips(GUARDS_BEAM, "guards");
}

#[test]
fn comprehensions_round_trips() {
    assert_round_trips(COMPREHENSIONS_BEAM, "comprehensions");
}

#[test]
fn nested_round_trips() {
    assert_round_trips(NESTED_BEAM, "nested");
}

#[test]
fn records_and_specs_round_trips() {
    assert_round_trips(RECORDS_AND_SPECS_BEAM, "records_and_specs");
}

#[test]
fn printer_syntax_round_trips() {
    assert_round_trips(PRINTER_SYNTAX_BEAM, "printer_syntax");
}

#[test]
fn long_list_round_trips() {
    // Comparing two 1,200-element lists recurses per element, so run on the
    // stack the readers document rather than the test harness default.
    std::thread::Builder::new()
        .stack_size(erly_syntax::READER_STACK_SIZE)
        .spawn(|| assert_round_trips(LONG_LIST_BEAM, "long_list"))
        .expect("spawn round-trip thread")
        .join()
        .expect("long_list round trip");
}

/// An annotated member inside a union must keep its own grouping in the
/// printed text: `|` outranks `::` on re-parse, so the flat
/// `1 | V :: 2 | 3` re-parses as two members with `2 | 3` inside the
/// annotation, while the grouped `1 | (V :: 2) | 3` re-parses as the
/// three members the AST carried.
#[test]
fn union_annotated_member_round_trips_as_its_own_member() {
    use erly_symbols::Atom;
    use erly_syntax::erl_ast::{Anno, TypeExpr, TypeKind};

    if !escript_available() {
        return;
    }

    let mod_name: Atom = "union_ann_round_trip".parse().expect("valid atom");
    let annotated = TypeExpr::Annotated {
        name: Atom::from_str("V").expect("valid atom"),
        body: Box::new(TypeExpr::Integer {
            value: 2,
            anno: Anno::default(),
        }),
        anno: Anno::default(),
    };
    let module = Module {
        name: mod_name.clone(),
        forms: vec![
            Form::Module {
                name: mod_name,
                anno: Anno::default(),
            },
            Form::Type {
                kind: TypeKind::Type,
                name: Atom::from_str("u").expect("valid atom"),
                params: vec![],
                body: TypeExpr::Union {
                    variants: vec![
                        TypeExpr::Integer {
                            value: 1,
                            anno: Anno::default(),
                        },
                        annotated,
                        TypeExpr::Integer {
                            value: 3,
                            anno: Anno::default(),
                        },
                    ],
                    anno: Anno::default(),
                },
                anno: Anno::default(),
            },
        ],
    };

    let source = print_module(&module);
    assert!(
        source.contains("1 | (V :: 2) | 3"),
        "annotated union member must be grouped; printed:\n{source}"
    );

    let (status, etf_hex) = probe_round_trip(&source, "union_ann_round_trip");
    assert_eq!(
        status, "ok",
        "round-trip compilation failed:\n{status}\n\nPrinted source:\n{source}"
    );

    let forms_term =
        decode_with_prefix(&hex_decode(&etf_hex)).expect("probe ETF decodes as a term");
    let recompiled = parse_forms(forms_term).expect("recompiled abstract_code parses");

    let recompiled_body = recompiled
        .forms
        .iter()
        .find_map(|form| match form {
            Form::Type { name, body, .. } if name.as_str() == "u" => Some(body),
            _ => None,
        })
        .unwrap_or_else(|| panic!("-type u absent from recompiled module:\n{source}"));

    let TypeExpr::Union { variants, .. } = recompiled_body else {
        panic!("expected a union body after the round trip, got {recompiled_body:?}");
    };
    assert_eq!(
        variants.len(),
        3,
        "the three union members must survive the round trip; got {variants:?}"
    );
    assert!(
        matches!(&variants[0], TypeExpr::Integer { value: 1, .. }),
        "first member must stay the bare integer 1; got {:?}",
        variants[0]
    );
    assert!(
        matches!(
            &variants[1],
            TypeExpr::Annotated { body, .. }
                if matches!(body.as_ref(), TypeExpr::Integer { value: 2, .. })
        ),
        "second member must stay the annotation `V :: 2`, not a union; got {:?}",
        variants[1]
    );
    assert!(
        matches!(&variants[2], TypeExpr::Integer { value: 3, .. }),
        "third member must stay the bare integer 3; got {:?}",
        variants[2]
    );
}

/// Float literals the printer has to render so `erl_scan` reads them
/// back as floats.
///
/// Rust's `Display` for `f64` drops the fractional part of an
/// integer-valued float, so `1.0` renders as `1` and `1e16` as
/// `10000000000000000` -- both of which `erl_scan` tokenises as
/// integers, silently turning `Expr::Float` into `Expr::Integer` across
/// the round trip. `Debug` is not a fix either: it keeps the `.0` but
/// switches to exponent notation at the extremes, and
/// `erl_scan:string("1e16.")` is `{error, {_, erl_scan,
/// {illegal, integer}}}`.
///
/// `proptest_round_trip.rs` still defers float generation (see its
/// "Skipped variants" note); this curated set is the dedicated study
/// that note asks for.
const ROUND_TRIP_FLOATS: &[(&str, f64)] = &[
    // Integer-valued: Display renders "1" / "-2".
    ("one", 1.0),
    ("neg_two", -2.0),
    ("zero", 0.0),
    // Negative zero: the one value where the unary-minus fold has to
    // preserve a sign bit rather than a magnitude. Erlang has no negative
    // literals, so `-0.0` scans as `'-'` applied to `{float, _, 0.0}`;
    // both `erl_eval` and this test's fold have to give back `-0.0`, not
    // `0.0`.
    ("neg_zero", -0.0),
    // Exponent range: Debug would render "1e16" / "1e-10" / "5e-324".
    ("big", 1e16),
    ("small", 1e-10),
    ("denormal_min", 5e-324),
    ("f64_max", f64::MAX),
    ("f64_min", f64::MIN),
    // Ordinary, already carrying a decimal point in every rendering.
    ("plain", 3.5),
    ("many_digits", 0.1 + 0.2),
];

#[test]
fn float_literals_round_trip() {
    use erly_etf::EtfFloat;
    use erly_symbols::Atom;
    use erly_syntax::erl_ast::{Anno, Clause, Expr, Form, UnaryOpKind};

    if !escript_available() {
        return;
    }

    let mod_name: Atom = "float_round_trip".parse().expect("valid atom");
    let mut forms = vec![Form::Module {
        name: mod_name.clone(),
        anno: Anno::default(),
    }];
    for (name, value) in ROUND_TRIP_FLOATS {
        forms.push(Form::Function {
            name: name.parse().expect("valid atom"),
            arity: 0,
            clauses: vec![Clause {
                patterns: vec![],
                guards: vec![],
                body: vec![Expr::Float {
                    value: EtfFloat::try_from(*value).expect("finite float"),
                    anno: Anno::default(),
                }],
                anno: Anno::default(),
            }],
            anno: Anno::default(),
        });
    }
    let module = Module {
        name: mod_name,
        forms,
    };

    let source = print_module(&module);
    let (status, etf_hex) = probe_round_trip(&source, "float_round_trip");
    assert_eq!(
        status, "ok",
        "round-trip compilation failed:\n{status}\n\nPrinted source:\n{source}"
    );

    let forms_term =
        decode_with_prefix(&hex_decode(&etf_hex)).expect("probe ETF decodes as a term");
    let recompiled = parse_forms(forms_term).expect("recompiled abstract_code parses");

    // Per-value assertion so a failure names the float, and on the raw
    // AST rather than the normalised form: `for_equivalence` must not be
    // able to paper over an Integer that should have stayed a Float.
    for (name, value) in ROUND_TRIP_FLOATS {
        let body = recompiled
            .forms
            .iter()
            .find_map(|form| match form {
                Form::Function {
                    name: fname,
                    clauses,
                    ..
                } if fname.as_str() == *name => Some(&clauses[0].body),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{name}/0 absent from recompiled module:\n{source}"));
        // Erlang has no negative literals: the scanner reads `-2.0` as
        // unary minus applied to the positive literal `2.0`, so the
        // recompiled AST carries `UnaryOp { Minus, Float(2.0) }`.
        let got = match body.as_slice() {
            [Expr::Float { value: got, .. }] => got.value(),
            [
                Expr::UnaryOp {
                    op: UnaryOpKind::Minus,
                    operand,
                    ..
                },
            ] => match operand.as_ref() {
                Expr::Float { value: got, .. } => -got.value(),
                other => panic!(
                    "{name}: expected a negated Expr::Float, got {other:?}\n\
                     Printed source:\n{source}"
                ),
            },
            other => panic!(
                "{name}: expected a single Expr::Float after the round trip, got {other:?}\n\
                 Printed source:\n{source}"
            ),
        };
        assert_eq!(
            got.to_bits(),
            value.to_bits(),
            "{name}: float value changed across the round trip \
             (ours {value:?}, recompiled {got:?})"
        );
    }

    // No whole-module `for_equivalence` assertion here. The relation is
    // built for round-tripping ASTs that came out of a real Dbgi chunk;
    // a hand-built Module differs from a recompiled one in two ways that
    // have nothing to do with float rendering: OTP appends a `Form::Eof`
    // the hand-built module has no reason to carry, and it represents
    // `-2.0` as unary minus over a positive literal, which the relation
    // does not fold. The per-value assertions above are the substance.
}

// ---------------------------------------------------------------------------
// Core helpers
// ---------------------------------------------------------------------------

/// Self-skip guard: `escript` (the BEAM toolchain) must be on PATH. Returns
/// `false` when the binary is absent so the test returns early instead of
/// failing in a toolchain-less environment.
fn escript_available() -> bool {
    let available = common::otp_command("escript")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok();
    if !available && common::matrix_row_required() {
        panic!("escript unavailable for selected OTP row");
    }
    available
}

fn assert_round_trips(beam: &[u8], desc: &str) {
    if !escript_available() {
        return;
    }
    let (original_module, source) = parse_and_print(beam, desc);

    let (status, etf_hex) = probe_round_trip(&source, desc);
    assert_eq!(
        status, "ok",
        "round-trip compilation failed for fixture `{desc}`: {status}\n\nPrinted source:\n{source}"
    );

    let etf_bytes = hex_decode(&etf_hex);
    let forms_term = decode_with_prefix(&etf_bytes)
        .unwrap_or_else(|e| panic!("ETF decode failed for `{desc}`: {e}\netf_hex: {etf_hex}"));
    let recompiled_module = parse_forms(forms_term).unwrap_or_else(|e| {
        panic!("parse_forms on recompiled abstract_code failed for `{desc}`: {e}")
    });

    let orig_norm = for_equivalence(original_module);
    let recompiled_norm = for_equivalence(recompiled_module);

    assert_eq!(
        orig_norm, recompiled_norm,
        "structural equivalence check failed for fixture `{desc}`.\n\
         Original (normalised):\n{orig_norm:#?}\n\n\
         Recompiled (normalised):\n{recompiled_norm:#?}\n\nPrinted source:\n{source}"
    );
}

fn parse_and_print(beam: &[u8], desc: &str) -> (Module, String) {
    let parsed = ParsedBeam::parse(beam)
        .unwrap_or_else(|e| panic!("ParsedBeam::parse failed for `{desc}`: {e}"));
    let dbgi = parsed
        .dbgi()
        .unwrap_or_else(|| panic!("Dbgi chunk missing for `{desc}`"))
        .unwrap_or_else(|e| panic!("Dbgi chunk decode failed for `{desc}`: {e}"));
    let abstract_code = match dbgi {
        DebugInfo::Erlang { abstract_code, .. } => abstract_code,
        other => panic!(
            "expected DebugInfo::Erlang for `{desc}`, got {other:?}. \
             Was the fixture compiled without +debug_info?"
        ),
    };
    let module = parse_forms(abstract_code)
        .unwrap_or_else(|e| panic!("parse_forms failed for `{desc}`: {e}"));
    let source = print_module(&module);
    (module, source)
}

fn probe_path() -> PathBuf {
    // CARGO_MANIFEST_DIR is set by cargo to the crate directory
    // (crates/erly-erl-ast).  Walk up two levels to reach the workspace root.
    let ws_root = std::env::var("CARGO_MANIFEST_DIR")
        .map(|p| {
            PathBuf::from(p)
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .to_path_buf()
        })
        .unwrap_or_else(|_| PathBuf::from("."));
    ws_root.join("crates/xtask/oracles/erl-ast/round_trip_probe.erl")
}

/// Feed `source` through the round-trip probe and return `(status, etf_hex)`.
///
/// On success, status is `"ok"` and etf_hex is the hex-encoded ETF of the
/// recompiled abstract_code (with -file paths normalised to basenames).
/// On failure, status is `"error:<reason>"` and etf_hex is empty.
fn probe_round_trip(source: &str, desc: &str) -> (String, String) {
    let probe = probe_path();
    let mut child = common::otp_command("escript")
        .arg(&probe)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn escript (is it on PATH?)");

    let stdin = child.stdin.as_mut().expect("failed to open probe stdin");
    // Block format:
    //   <description>
    //   <source lines...>
    //   ===END===
    write!(stdin, "{desc}\n{source}\n===END===\n").expect("failed to write to probe stdin");
    drop(child.stdin.take());

    let output = child.wait_with_output().expect("probe did not finish");
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        panic!("probe exited non-zero for `{desc}`: {stderr}");
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines() {
        if let Some(rest) = line.strip_prefix(desc)
            && let Some(tab_rest) = rest.strip_prefix('\t')
        {
            // tab_rest is one of:
            //   "ok\t<etf_hex>"
            //   "error:<reason>"
            if let Some(etf_hex) = tab_rest.strip_prefix("ok\t") {
                return ("ok".to_owned(), etf_hex.to_owned());
            } else {
                return (tab_rest.to_owned(), String::new());
            }
        }
    }
    panic!("probe output did not contain expected description `{desc}`:\n{stdout}");
}

/// Decode a hex string into raw bytes.
fn hex_decode(s: &str) -> Vec<u8> {
    assert!(
        s.len().is_multiple_of(2),
        "odd hex string length in probe output"
    );
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex digit in probe output"))
        .collect()
}

/// A stream that ends inside a block must fail loudly, never read as a pass,
/// and the probe removes its scratch directory on every exit path.
#[test]
fn probe_rejects_truncated_blocks_and_cleans_up() {
    if !escript_available() {
        return;
    }
    for (label, input, ok) in [
        ("no end marker", "d\n-module(m).\n", false),
        ("header only", "d\n", false),
        ("empty stream", "", true),
    ] {
        let tmp = std::env::temp_dir().join(format!("erly-ast-probe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("create scratch dir");
        let mut child = common::otp_command("escript")
            .arg(probe_path())
            .env("TMPDIR", &tmp)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("failed to spawn escript");
        child
            .stdin
            .take()
            .expect("probe stdin")
            .write_all(input.as_bytes())
            .expect("write probe stdin");
        let output = child.wait_with_output().expect("probe did not finish");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.success(), ok, "{label}: {stderr}");
        if !ok {
            assert!(stderr.contains("probe framing error"), "{label}: {stderr}");
        }
        let left: Vec<_> = std::fs::read_dir(&tmp).expect("read scratch").collect();
        assert!(left.is_empty(), "{label}: probe left scratch behind");
        let _ = std::fs::remove_dir(&tmp);
    }
}
