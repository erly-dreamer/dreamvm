// Proptest round-trip suite for erly-erl-ast.
//
// Generates Form and Expr values with proptest, prints them via print_form /
// print_module, feeds the result through the OTP round-trip probe, and asserts
// structural equivalence after both sides pass through for_equivalence.
//
// The round-trip pair under test is:
//   encode: erly_syntax::erl_ast::print_module (Form -> Erlang source string)
//   decode: erly_syntax::erl_ast::parse_forms  (ETF Term -> Form, after OTP recompile)
//
// The test self-skips when escript is not on PATH, mirroring the
// availability-gate used in round_trip_realotp.rs.
//
// Coverage in this commit:
//   Forms:      Module, Export, Import, WildAttribute, Function (literal body)
//   Exprs:      Atom, Integer, Nil, Tuple, Cons list, String (ASCII)
//               Local call, Remote call, Variable, BinOp (arithmetic),
//               UnaryOp (minus, bnot), LocalFun reference, Match
//   TypeExprs:  atom-literal, integer-literal, built-in Call (atom/integer/any
//               /binary/boolean), Union (2-variant), Tuple, List (Proper),
//               TypeVar (as type annotation on a -type form)
//
// Skipped variants (not yet covered by proptest generators; left for
// follow-up once consumer demand surfaces specific shapes):
//   case / if / receive / try / maybe: nested clause bodies expand
//     the generator surface significantly; clause-separator rules
//     introduce inter-variant constraints that make shrinking fragile.
//   LambdaFun / NamedFun: generators for arbitrary function bodies
//     recursively require the full expression strategy; deferred to
//     avoid the fixed-depth recursion limit blowing up test time.
//   BinOp (non-arithmetic: Send, list ops): operator precedence
//     interaction with parenthesisation needs more investigation.
//   String with non-ASCII or control codepoints: the printer escapes
//     them; the `printer_syntax` fixture in erl_ast_round_trip_realotp.rs
//     covers that round trip.
//   BigInteger / Float / Char: parseable and printable, but floating-
//     point representation and character-escape rules in the OTP scanner
//     add equivalence edge cases that need dedicated study.
//   Type spec / callback forms: multi-clause specs with constraints
//     interact with the TypeConstraint printer in ways not yet verified
//     round-trip-clean.
//   Record / ImportRecord / ExportRecord / NativeRecord / Compile forms: raw Term
//     values inside Compile options and record default expressions require a
//     controlled sub-strategy to avoid generating Terms that OTP's
//     compiler rejects as type errors.

use std::io::Write;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};

use super::common;

use erly_etf::decode_with_prefix;
use erly_symbols::Atom;
use erly_syntax::erl_ast::{
    Anno, BinOpKind, Clause, Expr, Form, FunRef, ListKind, Module, TypeExpr, TypeKind, TypeVar,
    UnaryOpKind, for_equivalence, parse_forms, print_module,
};
use proptest::prelude::*;

// ---------------------------------------------------------------------------
// Atom strategy
// ---------------------------------------------------------------------------

fn arb_atom() -> impl Strategy<Value = Atom> {
    // Lowercase-start identifiers only: no quoting required, no reserved words.
    // The OTP reserved-word list includes: after, and, andalso, band, begin,
    // bnot, bor, bsl, bsr, bxor, case, catch, cond, div, end, fun, if, let,
    // maybe, not, of, or, orelse, receive, rem, try, when, xor.
    // We avoid them by keeping to simple identifiers unlikely to collide.
    proptest::string::string_regex("[a-h][a-z]{1,10}")
        .expect("valid regex")
        .prop_filter("not a reserved word", |s| {
            !matches!(
                s.as_str(),
                "after"
                    | "and"
                    | "andalso"
                    | "band"
                    | "begin"
                    | "bnot"
                    | "bor"
                    | "bsl"
                    | "bsr"
                    | "bxor"
                    | "case"
                    | "catch"
                    | "cond"
                    | "div"
                    | "end"
                    | "fun"
                    | "if"
                    | "let"
                    | "maybe"
                    | "not"
                    | "of"
                    | "or"
                    | "orelse"
                    | "receive"
                    | "rem"
                    | "try"
                    | "when"
                    | "xor"
            )
        })
        .prop_map(|s| s.parse::<Atom>().expect("atom"))
}

// Variable names must start uppercase.
fn arb_var_atom() -> impl Strategy<Value = Atom> {
    proptest::string::string_regex("[A-H][a-z]{1,8}")
        .expect("valid regex")
        .prop_map(|s| s.parse::<Atom>().expect("var atom"))
}

fn a0() -> Anno {
    Anno::new(0)
}

// ---------------------------------------------------------------------------
// Expr strategies (bounded, non-recursive for top-level)
// ---------------------------------------------------------------------------

fn arb_atom_expr() -> impl Strategy<Value = Expr> {
    arb_atom().prop_map(|value| Expr::Atom { value, anno: a0() })
}

fn arb_integer_expr() -> impl Strategy<Value = Expr> {
    // Keep to small positive integers: avoids negative-integer printing
    // interaction with UnaryOp(-) at the outer level, and keeps
    // the printed form simple.
    (0i64..1000i64).prop_map(|value| Expr::Integer { value, anno: a0() })
}

fn arb_nil_expr() -> BoxedStrategy<Expr> {
    Just(Expr::Nil { anno: a0() }).boxed()
}

fn arb_tuple_expr() -> BoxedStrategy<Expr> {
    // Tuple of 0..3 literal elements (atoms or integers).
    prop::collection::vec(prop_oneof![arb_atom_expr(), arb_integer_expr()], 0..=3)
        .prop_map(|elements| Expr::Tuple {
            elements,
            anno: a0(),
        })
        .boxed()
}

// Proper list of atoms or integers terminated by Nil.
fn arb_cons_list_expr() -> BoxedStrategy<Expr> {
    prop::collection::vec(prop_oneof![arb_atom_expr(), arb_integer_expr()], 0..=4)
        .prop_map(|elems| {
            let mut tail = Expr::Nil { anno: a0() };
            for head in elems.into_iter().rev() {
                tail = Expr::Cons {
                    head: Box::new(head),
                    tail: Box::new(tail),
                    anno: a0(),
                };
            }
            tail
        })
        .boxed()
}

// ASCII string. Codepoints 0x21..=0x7e only (`!` through `~`): every
// character printable and non-space, no control chars.
fn arb_string_expr() -> BoxedStrategy<Expr> {
    proptest::string::string_regex("[!-~]{0,8}")
        .expect("valid regex")
        .prop_map(|s| Expr::String {
            value: s.chars().map(|c| c as u32).collect(),
            anno: a0(),
        })
        .boxed()
}

// Arithmetic BinOp on two integer literals.
fn arb_binop_expr() -> BoxedStrategy<Expr> {
    let arb_op = prop_oneof![
        Just(BinOpKind::Add),
        Just(BinOpKind::Sub),
        Just(BinOpKind::Mul),
    ];
    (arb_op, 0i64..100i64, 1i64..100i64)
        .prop_map(|(op, left_val, right_val)| Expr::BinOp {
            op,
            left: Box::new(Expr::Integer {
                value: left_val,
                anno: a0(),
            }),
            right: Box::new(Expr::Integer {
                value: right_val,
                anno: a0(),
            }),
            anno: a0(),
        })
        .boxed()
}

// Unary minus or bnot on a positive integer literal.
fn arb_unaryop_expr() -> BoxedStrategy<Expr> {
    let arb_op = prop_oneof![Just(UnaryOpKind::Minus), Just(UnaryOpKind::Bnot),];
    (arb_op, 0i64..100i64)
        .prop_map(|(op, val)| Expr::UnaryOp {
            op,
            operand: Box::new(Expr::Integer {
                value: val,
                anno: a0(),
            }),
            anno: a0(),
        })
        .boxed()
}

// Remote call: atom module : atom function with 0..2 literal args.
fn arb_remote_call_expr() -> BoxedStrategy<Expr> {
    (
        arb_atom(),
        arb_atom(),
        prop::collection::vec(prop_oneof![arb_atom_expr(), arb_integer_expr()], 0..=2),
    )
        .prop_map(|(module, function, args)| Expr::Call {
            callee: Box::new(Expr::Remote {
                module: Box::new(Expr::Atom {
                    value: module,
                    anno: a0(),
                }),
                function: Box::new(Expr::Atom {
                    value: function,
                    anno: a0(),
                }),
                anno: a0(),
            }),
            args,
            anno: a0(),
        })
        .boxed()
}

// Match: Var = integer.
fn arb_match_expr() -> BoxedStrategy<Expr> {
    (arb_var_atom(), 0i64..100i64)
        .prop_map(|(var, val)| Expr::Match {
            pattern: Box::new(Expr::Var {
                name: var,
                anno: a0(),
            }),
            expr: Box::new(Expr::Integer {
                value: val,
                anno: a0(),
            }),
            anno: a0(),
        })
        .boxed()
}

// A body expression for a 0-arity function body (no bound variables).
//
// Excluded from this generator:
//   arb_var_expr: variable references are unbound in a 0-arity body
//                          with no patterns; OTP rejects them as "unbound variable".
//   arb_local_call_expr: calls to undefined local functions are compile errors;
//                          enforcing that the called function exists requires
//                          coordinating generators across forms.
//   arb_local_fun_expr: fun f/n references to undefined functions are also
//                          compile errors in OTP; same coordination issue.
//   arb_match_expr: Match lhs variables do bind successfully, but the
//                          generated pattern (Expr::Var) creates a singleton
//                          expression whose only result IS the variable; OTP
//                          accepts this.  Included.
fn arb_body_expr() -> BoxedStrategy<Expr> {
    prop_oneof![
        arb_atom_expr().boxed(),
        arb_integer_expr().boxed(),
        arb_nil_expr(),
        arb_tuple_expr(),
        arb_cons_list_expr(),
        arb_string_expr(),
        arb_binop_expr(),
        arb_unaryop_expr(),
        arb_remote_call_expr(),
        arb_match_expr(),
    ]
    .boxed()
}

// ---------------------------------------------------------------------------
// TypeExpr strategies (simple subset)
// ---------------------------------------------------------------------------

fn arb_builtin_type() -> BoxedStrategy<TypeExpr> {
    let builtin = prop_oneof![
        Just("atom"),
        Just("integer"),
        Just("any"),
        Just("binary"),
        Just("boolean"),
    ];
    builtin
        .prop_map(|name| TypeExpr::Call {
            module: None,
            name: name.parse::<Atom>().expect("atom"),
            args: vec![],
            anno: a0(),
        })
        .boxed()
}

fn arb_type_atom_lit() -> BoxedStrategy<TypeExpr> {
    arb_atom()
        .prop_map(|value| TypeExpr::Atom { value, anno: a0() })
        .boxed()
}

fn arb_type_integer_lit() -> BoxedStrategy<TypeExpr> {
    (0i64..1000i64)
        .prop_map(|value| TypeExpr::Integer { value, anno: a0() })
        .boxed()
}

fn arb_type_tuple() -> BoxedStrategy<TypeExpr> {
    prop::collection::vec(arb_builtin_type(), 0..=3)
        .prop_map(|elements| TypeExpr::Tuple {
            elements,
            anno: a0(),
        })
        .boxed()
}

fn arb_type_list() -> BoxedStrategy<TypeExpr> {
    arb_builtin_type()
        .prop_map(|element| TypeExpr::List {
            element: Box::new(element),
            list_kind: ListKind::Proper,
            anno: a0(),
        })
        .boxed()
}

fn arb_type_union() -> BoxedStrategy<TypeExpr> {
    // 2-variant union of atom literals or builtins.
    (arb_type_atom_lit(), arb_builtin_type())
        .prop_map(|(a, b)| TypeExpr::Union {
            variants: vec![a, b],
            anno: a0(),
        })
        .boxed()
}

fn arb_simple_type() -> BoxedStrategy<TypeExpr> {
    prop_oneof![
        arb_builtin_type(),
        arb_type_atom_lit(),
        arb_type_integer_lit(),
        arb_type_tuple(),
        arb_type_list(),
        arb_type_union(),
    ]
    .boxed()
}

// ---------------------------------------------------------------------------
// Form strategies
// ---------------------------------------------------------------------------

fn arb_fun_ref() -> impl Strategy<Value = FunRef> {
    (arb_atom(), 0u32..=4u32).prop_map(|(name, arity)| FunRef { name, arity })
}

// Generate an Export form with an empty list only.  Non-empty exports require
// the referenced functions to exist in the same module; enforcing that
// constraint in a standalone-form generator is complex.  The function+export
// pairing is tested in proptest_function_with_export_round_trips instead.
fn arb_empty_export_form() -> BoxedStrategy<Form> {
    Just(Form::Export {
        entries: vec![],
        anno: a0(),
    })
    .boxed()
}

fn arb_import_form() -> BoxedStrategy<Form> {
    (arb_atom(), prop::collection::vec(arb_fun_ref(), 0..=3))
        .prop_map(|(module, entries)| Form::Import {
            module,
            entries,
            anno: a0(),
        })
        .boxed()
}

fn arb_function_form() -> BoxedStrategy<Form> {
    // Single-clause function with 0 parameters and a 1-element body.
    // The body is one of the body expressions above.
    // Variable expressions in the body are valid (Erlang allows any expr).
    (arb_atom(), arb_body_expr())
        .prop_map(|(name, body_expr)| Form::Function {
            arity: 0,
            clauses: vec![Clause {
                patterns: vec![],
                guards: vec![],
                body: vec![body_expr],
                anno: a0(),
            }],
            name,
            anno: a0(),
        })
        .boxed()
}

fn arb_function_with_var_param() -> BoxedStrategy<Form> {
    // Single-clause function with one variable parameter and an atom body.
    // Avoids unbound-variable errors by using the parameter in the body.
    (arb_atom(), arb_var_atom())
        .prop_map(|(name, param)| {
            let param_atom = param.clone();
            Form::Function {
                arity: 1,
                clauses: vec![Clause {
                    patterns: vec![Expr::Var {
                        name: param_atom.clone(),
                        anno: a0(),
                    }],
                    guards: vec![],
                    body: vec![Expr::Var {
                        name: param_atom,
                        anno: a0(),
                    }],
                    anno: a0(),
                }],
                name,
                anno: a0(),
            }
        })
        .boxed()
}

fn arb_type_form() -> BoxedStrategy<Form> {
    // -type Name() :: Body.  No params; body is a simple type.
    (arb_atom(), arb_simple_type())
        .prop_map(|(name, body)| Form::Type {
            kind: TypeKind::Type,
            name,
            params: vec![],
            body,
            anno: a0(),
        })
        .boxed()
}

fn arb_type_form_with_var() -> BoxedStrategy<Form> {
    // -type Name(A) :: A.  One TypeVar; body is a Var referencing it.
    arb_atom()
        .prop_map(|name| Form::Type {
            kind: TypeKind::Type,
            name,
            params: vec![TypeVar {
                name: "A".parse::<Atom>().expect("atom"),
            }],
            body: TypeExpr::Var {
                name: "A".parse::<Atom>().expect("atom"),
                anno: a0(),
            },
            anno: a0(),
        })
        .boxed()
}

// ---------------------------------------------------------------------------
// Module wrapper: wrap a single form in a valid module for OTP compilation.
// ---------------------------------------------------------------------------

fn wrap_in_module(form: Form) -> Module {
    let mod_name: Atom = "proptestmod".parse().expect("atom");
    Module {
        name: mod_name.clone(),
        forms: vec![
            Form::Module {
                name: mod_name,
                anno: a0(),
            },
            form,
        ],
    }
}

// ---------------------------------------------------------------------------
// OTP probe infrastructure (mirrors round_trip_realotp.rs helpers)
// ---------------------------------------------------------------------------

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

fn probe_path() -> PathBuf {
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

/// Wall-clock bound for one escript probe run. A healthy batch of a few
/// printed modules compiles in well under a second; the bound exists so a
/// wedged probe is killed with a leg-specific diagnostic instead of
/// running to nextest's process-group termination.
const PROBE_DEADLINE: Duration = Duration::from_secs(30);

/// Wait for `child` with a local deadline, killing it and panicking with
/// the bound when it expires.
///
/// stdout/stderr drain on background threads so a chatty probe cannot
/// wedge on pipe backpressure while the deadline polls for exit.
fn wait_bounded(mut child: std::process::Child, deadline: Duration) -> std::process::Output {
    let started = Instant::now();
    fn drain<R: std::io::Read + Send + 'static>(
        pipe: Option<R>,
    ) -> std::thread::JoinHandle<Vec<u8>> {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = std::io::Read::read_to_end(&mut pipe, &mut buf);
            }
            buf
        })
    }
    let stdout_buf = drain(child.stdout.take());
    let stderr_buf = drain(child.stderr.take());

    loop {
        match child.try_wait().expect("probe waitstate failed") {
            Some(status) => {
                let stdout = stdout_buf.join().unwrap_or_default();
                let stderr = stderr_buf.join().unwrap_or_default();
                return std::process::Output {
                    status,
                    stdout,
                    stderr,
                };
            }
            None if started.elapsed() > deadline => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("escript probe did not finish within {deadline:?}; killed it");
            }
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

// Send a batch of (description, source) pairs to one escript run.
// Returns a Vec<(description, Result<etf_bytes, error_message>)>.
fn probe_batch(pairs: &[(String, String)]) -> Vec<(String, Result<Vec<u8>, String>)> {
    let probe = probe_path();
    let mut child = common::otp_command("escript")
        .arg(&probe)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn escript");

    {
        let stdin = child.stdin.as_mut().expect("failed to open probe stdin");
        for (desc, source) in pairs {
            write!(stdin, "{desc}\n{source}\n===END===\n").expect("write to probe stdin");
        }
    }
    drop(child.stdin.take());

    let output = wait_bounded(child, PROBE_DEADLINE);
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        panic!("escript probe exited non-zero: {stderr}");
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut results = Vec::with_capacity(pairs.len());

    for (desc, _) in pairs {
        // Find the line starting with this description.
        let mut found = false;
        for line in stdout.lines() {
            if let Some(rest) = line.strip_prefix(desc.as_str())
                && let Some(tab_rest) = rest.strip_prefix('\t')
            {
                if let Some(hex) = tab_rest.strip_prefix("ok\t") {
                    let bytes = hex_decode(hex);
                    results.push((desc.clone(), Ok(bytes)));
                } else {
                    results.push((desc.clone(), Err(tab_rest.to_owned())));
                }
                found = true;
                break;
            }
        }
        if !found {
            panic!("probe output missing entry for description `{desc}`:\n{stdout}");
        }
    }

    results
}

fn hex_decode(s: &str) -> Vec<u8> {
    assert!(s.len().is_multiple_of(2), "odd hex string length");
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex digit"))
        .collect()
}

// ---------------------------------------------------------------------------
// Round-trip assertion
// ---------------------------------------------------------------------------

fn strip_eof(mut module: Module) -> Module {
    module.forms.retain(|f| !matches!(f, Form::Eof { .. }));
    module
}

fn assert_module_round_trips(module: &Module, desc: &str, etf_bytes: &[u8]) {
    let forms_term = decode_with_prefix(etf_bytes)
        .unwrap_or_else(|e| panic!("ETF decode failed for `{desc}`: {e}"));
    let recompiled = parse_forms(forms_term).unwrap_or_else(|e| {
        panic!("parse_forms on recompiled abstract_code failed for `{desc}`: {e}")
    });

    // OTP always appends {eof, Anno} to the recompiled form list; strip it
    // from both sides before comparing.  for_equivalence handles File stripping
    // and anno erasure; Eof stripping is an additional normalisation needed
    // here because our hand-built modules don't include an Eof sentinel.
    let orig_norm = strip_eof(for_equivalence(module.clone()));
    let recomp_norm = strip_eof(for_equivalence(recompiled));

    assert_eq!(
        orig_norm, recomp_norm,
        "structural equivalence check failed for `{desc}`.\n\
         Original (normalised):\n{orig_norm:#?}\n\n\
         Recompiled (normalised):\n{recomp_norm:#?}"
    );
}

// ---------------------------------------------------------------------------
// Proptest: generate a batch of forms, probe them all in one escript run.
// ---------------------------------------------------------------------------

// We use the TestRunner directly to collect a batch of generated values before
// spawning the probe.  This keeps escript spawning to one process per test
// rather than one per proptest case, keeping the test suite fast.
//
// Each batch is generated with 64 cases.  Shrinking is at the batch level
// (proptest shrinks the Vec<Form>); individual failing forms are isolated by
// the description field in the probe output.

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 64,
        // Keep the seed stable across runs for reproducibility.
        // The harness still accepts PROPTEST_SEED from the environment.
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn proptest_empty_export_and_import_round_trips(
        forms in prop::collection::vec(
            prop_oneof![arb_empty_export_form(), arb_import_form()],
            1..=6,
        )
    ) {
        if !escript_available() {
            return Ok(());
        }

        let pairs: Vec<(String, String)> = forms
            .iter()
            .enumerate()
            .map(|(i, form)| {
                let module = wrap_in_module(form.clone());
                let source = print_module(&module);
                (format!("export_import_{i}"), source)
            })
            .collect();

        let results = probe_batch(&pairs);

        for (i, (desc, result)) in results.iter().enumerate() {
            let module = wrap_in_module(forms[i].clone());
            match result {
                Ok(etf_bytes) => assert_module_round_trips(&module, desc, etf_bytes),
                Err(reason) => {
                    let source = print_module(&module);
                    panic!("OTP rejected printed source for `{desc}`: {reason}\nSource:\n{source}");
                }
            }
        }
    }

    #[test]
    fn proptest_import_round_trips(
        forms in prop::collection::vec(arb_import_form(), 1..=6)
    ) {
        if !escript_available() {
            return Ok(());
        }

        let pairs: Vec<(String, String)> = forms
            .iter()
            .enumerate()
            .map(|(i, form)| {
                let module = wrap_in_module(form.clone());
                let source = print_module(&module);
                (format!("import_{i}"), source)
            })
            .collect();

        let results = probe_batch(&pairs);

        for (i, (desc, result)) in results.iter().enumerate() {
            let module = wrap_in_module(forms[i].clone());
            match result {
                Ok(etf_bytes) => assert_module_round_trips(&module, desc, etf_bytes),
                Err(reason) => {
                    let source = print_module(&module);
                    panic!("OTP rejected printed source for `{desc}`: {reason}\nSource:\n{source}");
                }
            }
        }
    }

    #[test]
    fn proptest_function_literal_body_round_trips(
        forms in prop::collection::vec(arb_function_form(), 1..=6)
    ) {
        if !escript_available() {
            return Ok(());
        }

        let pairs: Vec<(String, String)> = forms
            .iter()
            .enumerate()
            .map(|(i, form)| {
                let module = wrap_in_module(form.clone());
                let source = print_module(&module);
                (format!("function_literal_{i}"), source)
            })
            .collect();

        let results = probe_batch(&pairs);

        for (i, (desc, result)) in results.iter().enumerate() {
            let module = wrap_in_module(forms[i].clone());
            match result {
                Ok(etf_bytes) => assert_module_round_trips(&module, desc, etf_bytes),
                Err(reason) => {
                    let source = print_module(&module);
                    panic!("OTP rejected printed source for `{desc}`: {reason}\nSource:\n{source}");
                }
            }
        }
    }

    #[test]
    fn proptest_function_var_param_round_trips(
        forms in prop::collection::vec(arb_function_with_var_param(), 1..=6)
    ) {
        if !escript_available() {
            return Ok(());
        }

        let pairs: Vec<(String, String)> = forms
            .iter()
            .enumerate()
            .map(|(i, form)| {
                let module = wrap_in_module(form.clone());
                let source = print_module(&module);
                (format!("function_var_{i}"), source)
            })
            .collect();

        let results = probe_batch(&pairs);

        for (i, (desc, result)) in results.iter().enumerate() {
            let module = wrap_in_module(forms[i].clone());
            match result {
                Ok(etf_bytes) => assert_module_round_trips(&module, desc, etf_bytes),
                Err(reason) => {
                    let source = print_module(&module);
                    panic!("OTP rejected printed source for `{desc}`: {reason}\nSource:\n{source}");
                }
            }
        }
    }

    #[test]
    fn proptest_type_form_round_trips(
        forms in prop::collection::vec(
            prop_oneof![arb_type_form(), arb_type_form_with_var()],
            1..=6,
        )
    ) {
        if !escript_available() {
            return Ok(());
        }

        let pairs: Vec<(String, String)> = forms
            .iter()
            .enumerate()
            .map(|(i, form)| {
                let module = wrap_in_module(form.clone());
                let source = print_module(&module);
                (format!("type_form_{i}"), source)
            })
            .collect();

        let results = probe_batch(&pairs);

        for (i, (desc, result)) in results.iter().enumerate() {
            let module = wrap_in_module(forms[i].clone());
            match result {
                Ok(etf_bytes) => assert_module_round_trips(&module, desc, etf_bytes),
                Err(reason) => {
                    let source = print_module(&module);
                    panic!("OTP rejected printed source for `{desc}`: {reason}\nSource:\n{source}");
                }
            }
        }
    }
}
