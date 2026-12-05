// Round-trip-through-OTP tests for erly-syntax's core_erlang pretty-printer.
//
// `render` claims to emit Core Erlang. The only authority on whether it
// does is OTP's own front end, so both tests here push rendered text
// through `core_scan:string/1`, `core_parse:parse/1` and
// `compile:forms(_, [from_core, binary])` via the probe at
// `crates/xtask/oracles/core-erlang/round_trip_probe.erl`.
//
//   - `rendered_oracle_modules_compile_via_from_core` renders every
//     committed oracle fixture and requires OTP to accept the result.
//     This is the whole-renderer guard: it caught unquoted atoms (Core
//     Erlang atoms are always quoted, so `core_parse` rejected the
//     module at its first function name) and it fails on any future
//     construct that renders to something OTP will not read back.
//   - `float_literals_round_trip_through_otp` is the float-specific
//     study, asserting two properties per curated value: the value
//     survives the round trip bit-exactly, and the rendered text equals
//     `float_to_list/1` of it. That BIF is what `core_pp.erl` uses for
//     float literals (`format_1/2`, `is_float(F)` clause), so the second
//     assertion is byte-for-byte parity with OTP's own Core Erlang
//     pretty-printer, re-derived from the live node rather than from a
//     hardcoded table.
//
// The scanner is more permissive than that parity: `core_scan.erl`'s
// `scan_exponent/5` makes the exponent sign optional and imposes no
// digit count, so the pre-parity `{:.17e}` rendering (`1.2345...e2`)
// parsed too. Matching `float_to_list/1` is what makes `render` output
// diffable against `erlc +to_core` output.
//
// Availability-gated (NOT `#[ignore]`): the tests self-skip via
// `escript_available()` when the BEAM toolchain is absent and run by
// default otherwise, per `CONTRIBUTING.md` test discipline.

use std::collections::BTreeSet;
use std::io::Write;
use std::path::PathBuf;
use std::process::Stdio;

use super::core_erlang_common as common;

use erly_etf::{EtfFloat, Term, decode_with_prefix};
use erly_symbols::Atom;
use erly_syntax::core_erlang::{
    CFun, CLiteral, CTuple, CVar, Cerl, FunctionName, Module, VarName, from_term, render,
};

/// Path to oracle outputs, relative to workspace root.
const ORACLE_OUTPUTS: &str = "crates/xtask/oracles/core-erlang/outputs";

/// The committed oracle corpus, as listed in `tests/oracle.rs`.
static FIXTURE_NAMES: &[&str] = &[
    "arith",
    "case_expr",
    "funs",
    "try_catch",
    "binary",
    "map",
    "receive_block",
    "records",
    "apply_refs",
    "gen_server_tuple_state",
    "sup_tuple_form",
    "sup_supervisor_child",
    "sup_simple_one_for_one",
    "sup_partial",
    "sup_mixed_literal_dynamic",
    "sup_map_form",
    "sup_significant",
];

/// The float shapes a Core Erlang renderer has to survive.
///
/// The first four are the ones that broke the sibling crates' Erlang
/// renderings: an integer-valued float whose `Display` drops the
/// fractional part, and zero in both signs. The rest cover the exponent
/// extremes, where a naive renderer reaches for a notation the scanner
/// may not accept.
const ROUND_TRIP_FLOATS: &[(&str, f64)] = &[
    ("one", 1.0),
    ("neg_two", -2.0),
    ("zero", 0.0),
    ("neg_zero", -0.0),
    ("big", 1e16),
    ("small", 1e-10),
    ("denormal_min", 5e-324),
    ("f64_max", f64::MAX),
    ("f64_min", f64::MIN),
    ("min_positive", f64::MIN_POSITIVE),
    ("plain", 3.5),
    ("many_digits", 123.45),
    ("pi", std::f64::consts::PI),
];

#[test]
fn rendered_oracle_modules_compile_via_from_core() {
    if !escript_available() {
        return;
    }

    let sources: Vec<(String, String)> = FIXTURE_NAMES
        .iter()
        .map(|name| ((*name).to_owned(), render(&fixture_module(name)).unwrap()))
        .collect();
    let blocks: Vec<(&str, &str)> = sources
        .iter()
        .map(|(name, source)| (name.as_str(), source.as_str()))
        .collect();

    let mut seen = BTreeSet::new();
    for (name, fields) in probe(&blocks, false) {
        let source = sources
            .iter()
            .find(|(candidate, _)| *candidate == name)
            .map(|(_, source)| source.as_str())
            .unwrap_or_else(|| panic!("probe reported an unexpected fixture `{name}`"));
        assert!(
            seen.insert(name.clone()),
            "probe reported duplicate fixture `{name}`"
        );
        assert_eq!(
            fields.first().map(String::as_str),
            Some("ok"),
            "OTP rejected the rendering of `{name}`: {}\n\nRendered source:\n{source}",
            fields.join("\t")
        );
    }

    let expected: BTreeSet<String> = FIXTURE_NAMES.iter().map(|s| (*s).to_owned()).collect();
    assert_eq!(
        seen, expected,
        "probe fixture coverage mismatch: expected every fixture exactly once"
    );
}

#[test]
fn literal_and_variable_spellings_compile_via_from_core() {
    if !escript_available() {
        return;
    }

    let fname = FunctionName {
        name: Atom::known("f"),
        arity: 6,
    };
    let vars: Vec<_> = [
        VarName::Atom(Atom::known("Value")),
        VarName::Atom(Atom::known("_tmp")),
        VarName::Atom(Atom::known("@r0")),
        VarName::Atom(Atom::known("plain")),
        VarName::Atom(Atom::known("\u{c9}tat")),
        VarName::Integer(12),
    ]
    .into_iter()
    .map(|name| Cerl::Var(CVar { anno: vec![], name }))
    .collect();
    let empty_segment = |tail| Term::List {
        elements: vec![],
        tail: Box::new(tail),
    };
    let mut es = vars.clone();
    es.push(Cerl::Literal(CLiteral {
        anno: vec![],
        val: empty_segment(Term::Export(erly_etf::Export {
            module: Atom::known("erlang"),
            function: Atom::known("length"),
            arity: 1,
        })),
    }));
    let module = Module {
        anno: vec![empty_segment(Term::Atom(Atom::known("tag")))],
        name: Atom::known("core_literal_round_trip"),
        exports: vec![fname.clone()],
        attrs: vec![],
        defs: vec![(
            fname,
            Cerl::Fun(CFun {
                anno: vec![],
                vars,
                body: Box::new(Cerl::Tuple(CTuple { anno: vec![], es })),
            }),
        )],
    };
    let source = render(&module).unwrap();
    let results = probe(&[("literals", &source)], false);
    assert_eq!(
        results,
        [(
            "literals".into(),
            vec!["ok".into(), "core_literal_round_trip".into()]
        )],
        "{source}"
    );
}

#[test]
fn float_literals_round_trip_through_otp() {
    if !escript_available() {
        return;
    }

    let source = render(&float_module()).unwrap();
    let results = probe(&[("floats", &source)], true);

    let mut seen = BTreeSet::new();
    for (_, fields) in &results {
        let mut fields = fields.iter().map(String::as_str);
        match fields.next() {
            Some("ok") => continue,
            Some("float") => {}
            _ => panic!(
                "OTP rejected the rendered float module: {}\n\nRendered source:\n{source}",
                fields.collect::<Vec<_>>().join("\t")
            ),
        }
        let name = fields.next().unwrap_or_default();
        let bits_hex = fields.next().unwrap_or_default();
        let float_to_list = fields.next().unwrap_or_default();

        let expected = ROUND_TRIP_FLOATS
            .iter()
            .find(|(candidate, _)| *candidate == name)
            .map(|(_, value)| *value)
            .unwrap_or_else(|| panic!("probe reported an unexpected function `{name}`"));
        assert!(
            seen.insert(name.to_owned()),
            "probe reported duplicate float function `{name}`\n\nRendered source:\n{source}"
        );
        let got_bits =
            u64::from_str_radix(bits_hex, 16).expect("probe reports 16 hex digits of float bits");

        assert_eq!(
            got_bits,
            expected.to_bits(),
            "{name}: float value changed across the round trip \
             (ours {expected:e}, recompiled {:e})\n\nRendered source:\n{source}",
            f64::from_bits(got_bits)
        );
        let def_header = format!("'{name}'/0 =");
        let def_start = source.find(&def_header).unwrap_or_else(|| {
            panic!(
                "rendered source missing definition `{def_header}`\n\nRendered source:\n{source}"
            )
        });
        let def_tail = &source[def_start + def_header.len()..];
        let def_end = def_tail
            .find("\n'")
            .or_else(|| def_tail.find("\nend"))
            .unwrap_or(def_tail.len());
        let def_body = &def_tail[..def_end];
        // Compare the complete trimmed expression line, not a substring: a
        // non-canonical spelling such as `03.50000000000000000000e+00`
        // contains the canonical `3.50000000000000000000e+00`, and a wrong
        // literal with the canonical text only in a trailing comment
        // (`3.5 % 3.50000000000000000000e+00`) carries the canonical token.
        let literal_line = def_body
            .lines()
            .rev()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or_default();
        assert_eq!(
            literal_line, float_to_list,
            "{name}: rendered expression line `{literal_line}` is not exactly \
             float_to_list/1 output `{float_to_list}` -- render disagrees with \
             float_to_list/1, which is what core_pp.erl uses for float literals\n\n\
             Rendered source:\n{source}"
        );
    }

    let expected: BTreeSet<String> = ROUND_TRIP_FLOATS
        .iter()
        .map(|(name, _)| (*name).to_owned())
        .collect();
    assert_eq!(
        seen, expected,
        "probe float function coverage mismatch\n\nRendered source:\n{source}"
    );
}

// ---------------------------------------------------------------------------
// Module construction
// ---------------------------------------------------------------------------

/// Decode a committed oracle fixture into a `Module`.
fn fixture_module(name: &str) -> Module {
    let path = workspace_root()
        .join(ORACLE_OUTPUTS)
        .join(format!("{name}.cmodule.etf.hex"));
    let hex = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("cannot read fixture {}: {e}", path.display()));
    let hex = hex.trim();
    let bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("invalid hex in fixture"))
        .collect();
    let term = decode_with_prefix(&bytes).unwrap_or_else(|e| panic!("{name}: ETF decode: {e}"));
    from_term(&term).unwrap_or_else(|e| panic!("{name}: from_term: {e}"))
}

/// A module of zero-arity functions, one per curated float, each
/// returning that float as a literal.
fn float_module() -> Module {
    let fname = |name: &str| FunctionName {
        name: name.parse().expect("valid atom"),
        arity: 0,
    };
    let literal_fun = |value: f64| {
        Cerl::Fun(CFun {
            anno: Vec::new(),
            vars: Vec::new(),
            body: Box::new(Cerl::Literal(CLiteral {
                anno: Vec::new(),
                val: Term::Float(EtfFloat::try_from(value).expect("finite float")),
            })),
        })
    };

    let name: Atom = "core_float_round_trip".parse().expect("valid atom");
    Module {
        anno: Vec::new(),
        name,
        exports: ROUND_TRIP_FLOATS
            .iter()
            .map(|(name, _)| fname(name))
            .collect(),
        attrs: Vec::new(),
        defs: ROUND_TRIP_FLOATS
            .iter()
            .map(|(name, value)| (fname(name), literal_fun(*value)))
            .collect(),
    }
}

// ---------------------------------------------------------------------------
// Probe plumbing
// ---------------------------------------------------------------------------

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root not found")
        .to_path_buf()
}

/// Self-skip guard: `escript` (the BEAM toolchain) must be on PATH.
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

/// Feed `blocks` (description, Core Erlang source) to the probe and
/// return its output lines as `(description, fields)`.
fn probe(blocks: &[(&str, &str)], call_floats: bool) -> Vec<(String, Vec<String>)> {
    let probe_path = workspace_root().join("crates/xtask/oracles/core-erlang/round_trip_probe.erl");
    let mut command = common::otp_command("escript");
    command.arg(&probe_path);
    if call_floats {
        command.arg("--call-floats");
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("failed to spawn escript for {}: {e}", probe_path.display()));

    let mut stdin = child.stdin.take().expect("stdin was piped");
    for (desc, source) in blocks {
        writeln!(stdin, "{desc}\n{source}\n===END===").expect("probe accepts blocks on stdin");
    }
    drop(stdin);

    let output = child.wait_with_output().expect("probe runs to completion");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success(),
        "probe exited with {}: {stdout}{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );

    stdout
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.is_empty())
        .map(|line| {
            let mut fields = line.split('\t').map(str::to_owned);
            let desc = fields.next().unwrap_or_default();
            (desc, fields.collect())
        })
        .collect()
}
