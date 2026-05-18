// Round-trip-through-OTP property test for rizer-erl-ast's pretty-printer.
//
// For each committed .beam fixture: parse the Dbgi chunk via rizer-beam-format,
// parse to Module via rizer_erl_ast::parse_forms, pretty-print via
// rizer_erl_ast::print_module, then feed the printed source through the
// round_trip_probe.erl escript.  The probe compiles the source, extracts
// abstract_code from the resulting BEAM, and returns it as ETF hex.
//
// The test then decodes the ETF hex, parses the form list into a Module,
// and compares it to the original Module under the equivalence relation
// defined in docs/crates/rizer-erl-ast.md and print.rs:1-9:
//
//   Anno-erased AST + literal canonicalisation + parenthesisation-ignored.
//
// Specifically:
//   - Every Anno is replaced with Anno::default() before comparison.
//     The pretty-printer emits no line numbers; OTP assigns its own on
//     recompile, so the line values will differ.
//   - Cons chains of Integer codepoints terminated by Nil are normalised
//     to Expr::String.  The printer emits non-ASCII String literals as
//     integer lists ([C1, C2, ...]) which OTP recompiles to Cons chains.
//     Canonical form is Expr::String so both sides unify.
//   - Form::File paths are normalised to basename only.  The probe's
//     normalise_file_attrs does this on the ETF before sending it back;
//     we do the same to the original Module so both sides carry just the
//     filename without its directory prefix.
//
// Tests are `#[ignore]` by default -- require escript (BEAM toolchain) on PATH.
// Run with:
//   cargo test -p rizer-erl-ast --test round_trip_realotp -- --ignored
//
// The probe lives at:
//   crates/xtask/oracles/erl-ast/round_trip_probe.erl

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use rizer_beam_format::{DebugInfo, ParsedBeam};
use rizer_erl_ast::{
    Anno, BinElement, Clause, Expr, Form, FunctionType, FunctionTypeShape, MapEntry, MapTypeEntry,
    Module, Qualifier, ReceiveAfter, RecordFieldDecl, RecordFieldInit, TypeConstraint, TypeExpr,
    parse_forms, print_module,
};
use rizer_etf::decode_with_prefix;

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

// From rizer-symbols (used by the existing realfixture.rs tests).
static TEST_SIMPLE_BEAM: &[u8] =
    include_bytes!("../../rizer-symbols/tests/fixtures/test_simple.beam");
static GLEAM_BEAM: &[u8] =
    include_bytes!("../../rizer-symbols/tests/fixtures/cross_lang_calls_gleam.beam");

// From rizer-erl-rewrite -- these exercise the constructs the clause-separator
// bug (case/if/receive/try/maybe) and the spurious `when`-prefix bug touched.
static BOOL_OPS_BEAM: &[u8] =
    include_bytes!("../../rizer-erl-rewrite/tests/fixtures/bool_ops.beam");
static CASE_IF_BEAM: &[u8] = include_bytes!("../../rizer-erl-rewrite/tests/fixtures/case_if.beam");
static GUARDS_BEAM: &[u8] = include_bytes!("../../rizer-erl-rewrite/tests/fixtures/guards.beam");
static COMPREHENSIONS_BEAM: &[u8] =
    include_bytes!("../../rizer-erl-rewrite/tests/fixtures/comprehensions.beam");
static NESTED_BEAM: &[u8] = include_bytes!("../../rizer-erl-rewrite/tests/fixtures/nested.beam");

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
#[ignore = "requires escript on PATH (mise BEAM toolchain)"]
fn test_simple_round_trips() {
    assert_round_trips(TEST_SIMPLE_BEAM, "test_simple");
}

#[test]
#[ignore = "requires escript on PATH (mise BEAM toolchain)"]
fn gleam_compiled_round_trips() {
    assert_round_trips(GLEAM_BEAM, "cross_lang_calls_gleam");
}

#[test]
#[ignore = "requires escript on PATH (mise BEAM toolchain)"]
fn bool_ops_round_trips() {
    assert_round_trips(BOOL_OPS_BEAM, "bool_ops");
}

#[test]
#[ignore = "requires escript on PATH (mise BEAM toolchain)"]
fn case_if_round_trips() {
    assert_round_trips(CASE_IF_BEAM, "case_if");
}

#[test]
#[ignore = "requires escript on PATH (mise BEAM toolchain)"]
fn guards_round_trips() {
    assert_round_trips(GUARDS_BEAM, "guards");
}

#[test]
#[ignore = "requires escript on PATH (mise BEAM toolchain)"]
fn comprehensions_round_trips() {
    assert_round_trips(COMPREHENSIONS_BEAM, "comprehensions");
}

#[test]
#[ignore = "requires escript on PATH (mise BEAM toolchain)"]
fn nested_round_trips() {
    assert_round_trips(NESTED_BEAM, "nested");
}

// ---------------------------------------------------------------------------
// Core helpers
// ---------------------------------------------------------------------------

fn assert_round_trips(beam: &[u8], desc: &str) {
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

    let orig_norm = normalise_module(original_module);
    let recompiled_norm = normalise_module(recompiled_module);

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
    // (crates/rizer-erl-ast).  Walk up two levels to reach the workspace root.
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
    let mut child = Command::new("escript")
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

// ---------------------------------------------------------------------------
// Equivalence relation
//
// The equivalence relation from print.rs and docs/crates/rizer-erl-ast.md:
//
//   Anno-erased + literal-canonicalised + file-path-basename-only.
//
// `normalise_module` applies all three normalisations and returns a Module
// that can be compared with `PartialEq`.
//
// Literal canonicalisation direction:
//   Cons chains of Integer codepoints terminated by Nil  ->  Expr::String.
//   Rationale: the printer emits non-ASCII Expr::String values as integer
//   lists `[C1, C2, ...]` (see print.rs:print_string).  OTP recompiles
//   `[C1, C2, ...]` and stores it as a Cons chain in the absform, which our
//   parser reads as Expr::Cons.  Normalising Cons->String unifies both sides.
//   ASCII strings are emitted as `"..."` and round-trip as Expr::String on
//   both sides, so no normalisation is needed for those.
// ---------------------------------------------------------------------------

fn normalise_module(mut m: Module) -> Module {
    // Filter out Form::File before normalising.  The probe writes source to a
    // tmp .erl file, so OTP injects a synthetic File form pointing at the tmp
    // path.  Any -file directives present in the printed source are re-emitted
    // after that injected form.  The original module has only the source's own
    // File forms.  Since the File form is source-provenance metadata rather
    // than semantic content, stripping all File forms from both sides is the
    // cleanest comparison surface.
    m.forms = m
        .forms
        .into_iter()
        .filter(|f| !matches!(f, Form::File { .. }))
        .map(normalise_form)
        .collect();
    m
}

fn normalise_form(form: Form) -> Form {
    match form {
        Form::Module { name, .. } => Form::Module {
            name,
            anno: Anno::default(),
        },
        Form::Export { entries, .. } => Form::Export {
            entries,
            anno: Anno::default(),
        },
        Form::Import {
            module, entries, ..
        } => Form::Import {
            module,
            entries,
            anno: Anno::default(),
        },
        Form::File { path, line, .. } => Form::File {
            // Normalise to basename only -- the probe's normalise_file_attrs
            // does the same on the ETF side before emitting the hex.
            path: basename(&path),
            line,
            anno: Anno::default(),
        },
        Form::Behaviour {
            name,
            attribute_atom,
            ..
        } => Form::Behaviour {
            name,
            attribute_atom,
            anno: Anno::default(),
        },
        Form::Compile { options, .. } => Form::Compile {
            options,
            anno: Anno::default(),
        },
        Form::Record { name, fields, .. } => Form::Record {
            name,
            fields: fields
                .into_iter()
                .map(normalise_record_field_decl)
                .collect(),
            anno: Anno::default(),
        },
        Form::NativeRecord { name, fields, .. } => Form::NativeRecord {
            name,
            fields: fields
                .into_iter()
                .map(normalise_record_field_decl)
                .collect(),
            anno: Anno::default(),
        },
        Form::Type {
            kind,
            name,
            params,
            body,
            ..
        } => Form::Type {
            kind,
            name,
            params,
            body: normalise_type_expr(body),
            anno: Anno::default(),
        },
        Form::Spec {
            target,
            name,
            arity,
            clauses,
            ..
        } => Form::Spec {
            target,
            name,
            arity,
            clauses: clauses.into_iter().map(normalise_function_type).collect(),
            anno: Anno::default(),
        },
        Form::Function {
            name,
            arity,
            clauses,
            ..
        } => Form::Function {
            name,
            arity,
            clauses: clauses.into_iter().map(normalise_clause).collect(),
            anno: Anno::default(),
        },
        Form::WildAttribute { name, value, .. } => Form::WildAttribute {
            name,
            value,
            anno: Anno::default(),
        },
        Form::Eof { .. } => Form::Eof {
            anno: Anno::default(),
        },
    }
}

fn normalise_record_field_decl(f: RecordFieldDecl) -> RecordFieldDecl {
    RecordFieldDecl {
        name: f.name,
        default: f.default.map(normalise_record_field_init),
        field_type: f.field_type.map(normalise_type_expr),
        anno: Anno::default(),
    }
}

fn normalise_record_field_init(init: RecordFieldInit) -> RecordFieldInit {
    RecordFieldInit {
        name: init.name,
        value: normalise_expr(init.value),
        anno: Anno::default(),
    }
}

fn normalise_function_type(ft: FunctionType) -> FunctionType {
    FunctionType {
        args: ft.args.into_iter().map(normalise_type_expr).collect(),
        result: normalise_type_expr(ft.result),
        constraints: ft
            .constraints
            .into_iter()
            .map(normalise_type_constraint)
            .collect(),
        anno: Anno::default(),
    }
}

fn normalise_type_constraint(c: TypeConstraint) -> TypeConstraint {
    TypeConstraint {
        name: c.name,
        args: c.args.into_iter().map(normalise_type_expr).collect(),
        anno: Anno::default(),
    }
}

fn normalise_type_expr(te: TypeExpr) -> TypeExpr {
    match te {
        TypeExpr::Var { name, .. } => TypeExpr::Var {
            name,
            anno: Anno::default(),
        },
        TypeExpr::Atom { value, .. } => TypeExpr::Atom {
            value,
            anno: Anno::default(),
        },
        TypeExpr::Integer { value, .. } => TypeExpr::Integer {
            value,
            anno: Anno::default(),
        },
        TypeExpr::Char { value, .. } => TypeExpr::Char {
            value,
            anno: Anno::default(),
        },
        TypeExpr::BigInteger { value, .. } => TypeExpr::BigInteger {
            value,
            anno: Anno::default(),
        },
        TypeExpr::Range { low, high, .. } => TypeExpr::Range {
            low: Box::new(normalise_type_expr(*low)),
            high: Box::new(normalise_type_expr(*high)),
            anno: Anno::default(),
        },
        TypeExpr::Binary {
            base_size, unit, ..
        } => TypeExpr::Binary {
            base_size: Box::new(normalise_type_expr(*base_size)),
            unit: Box::new(normalise_type_expr(*unit)),
            anno: Anno::default(),
        },
        TypeExpr::Union { variants, .. } => TypeExpr::Union {
            variants: variants.into_iter().map(normalise_type_expr).collect(),
            anno: Anno::default(),
        },
        TypeExpr::Annotated { name, body, .. } => TypeExpr::Annotated {
            name,
            body: Box::new(normalise_type_expr(*body)),
            anno: Anno::default(),
        },
        TypeExpr::Tuple { elements, .. } => TypeExpr::Tuple {
            elements: elements.into_iter().map(normalise_type_expr).collect(),
            anno: Anno::default(),
        },
        TypeExpr::Map { entries, .. } => TypeExpr::Map {
            entries: entries.into_iter().map(normalise_map_type_entry).collect(),
            anno: Anno::default(),
        },
        TypeExpr::Record {
            name,
            field_overrides,
            ..
        } => TypeExpr::Record {
            name,
            field_overrides: field_overrides
                .into_iter()
                .map(normalise_map_type_entry)
                .collect(),
            anno: Anno::default(),
        },
        TypeExpr::List {
            element, list_kind, ..
        } => TypeExpr::List {
            element: Box::new(normalise_type_expr(*element)),
            list_kind,
            anno: Anno::default(),
        },
        TypeExpr::Call {
            module, name, args, ..
        } => TypeExpr::Call {
            module,
            name,
            args: args.into_iter().map(normalise_type_expr).collect(),
            anno: Anno::default(),
        },
        TypeExpr::Fun { spec, .. } => TypeExpr::Fun {
            spec: match spec {
                FunctionTypeShape::Any => FunctionTypeShape::Any,
                FunctionTypeShape::AnyArity { result } => FunctionTypeShape::AnyArity {
                    result: Box::new(normalise_type_expr(*result)),
                },
                FunctionTypeShape::Fixed { args, result } => FunctionTypeShape::Fixed {
                    args: args.into_iter().map(normalise_type_expr).collect(),
                    result: Box::new(normalise_type_expr(*result)),
                },
            },
            anno: Anno::default(),
        },
    }
}

fn normalise_map_type_entry(e: MapTypeEntry) -> MapTypeEntry {
    MapTypeEntry {
        kind: e.kind,
        key: normalise_type_expr(e.key),
        value: normalise_type_expr(e.value),
        anno: Anno::default(),
    }
}

fn normalise_clause(c: Clause) -> Clause {
    Clause {
        patterns: c.patterns.into_iter().map(normalise_expr).collect(),
        guards: c
            .guards
            .into_iter()
            .map(|g| g.into_iter().map(normalise_expr).collect())
            .collect(),
        body: c.body.into_iter().map(normalise_expr).collect(),
        anno: Anno::default(),
    }
}

fn normalise_map_entry(e: MapEntry) -> MapEntry {
    MapEntry {
        kind: e.kind,
        key: normalise_expr(e.key),
        value: normalise_expr(e.value),
        anno: Anno::default(),
    }
}

fn normalise_bin_element(el: BinElement) -> BinElement {
    BinElement {
        value: Box::new(normalise_expr(*el.value)),
        size: el.size.map(|s| Box::new(normalise_expr(*s))),
        type_specs: el.type_specs,
        anno: Anno::default(),
    }
}

fn normalise_receive_after(ra: ReceiveAfter) -> ReceiveAfter {
    ReceiveAfter {
        timeout: Box::new(normalise_expr(*ra.timeout)),
        body: ra.body.into_iter().map(normalise_expr).collect(),
        anno: Anno::default(),
    }
}

fn normalise_qualifier(q: Qualifier) -> Qualifier {
    match q {
        Qualifier::Generate {
            strict,
            pattern,
            expr,
            ..
        } => Qualifier::Generate {
            strict,
            pattern: Box::new(normalise_expr(*pattern)),
            expr: Box::new(normalise_expr(*expr)),
            anno: Anno::default(),
        },
        Qualifier::BinGenerate {
            strict,
            pattern,
            expr,
            ..
        } => Qualifier::BinGenerate {
            strict,
            pattern: Box::new(normalise_expr(*pattern)),
            expr: Box::new(normalise_expr(*expr)),
            anno: Anno::default(),
        },
        Qualifier::MapGenerate {
            strict,
            key_pattern,
            value_pattern,
            expr,
            ..
        } => Qualifier::MapGenerate {
            strict,
            key_pattern: Box::new(normalise_expr(*key_pattern)),
            value_pattern: Box::new(normalise_expr(*value_pattern)),
            expr: Box::new(normalise_expr(*expr)),
            anno: Anno::default(),
        },
        Qualifier::Zip { qualifiers, .. } => Qualifier::Zip {
            qualifiers: qualifiers.into_iter().map(normalise_qualifier).collect(),
            anno: Anno::default(),
        },
        Qualifier::Filter { expr, .. } => Qualifier::Filter {
            expr: Box::new(normalise_expr(*expr)),
            anno: Anno::default(),
        },
    }
}

/// Normalise an expression: erase annos and canonicalise literals.
///
/// Literal canonicalisation: Cons chains of Integer codepoints terminated
/// by Nil are collapsed to Expr::String.  This handles non-ASCII strings
/// that the printer emits as `[C1, C2, ...]` which OTP recompiles to Cons
/// chains (see print.rs::print_string for the inverse direction).
fn normalise_expr(expr: Expr) -> Expr {
    // First, attempt cons-chain -> string canonicalisation before
    // recursing, so we can consume the box chain cleanly.
    if let Some(codepoints) = try_cons_to_string(&expr) {
        return Expr::String {
            value: codepoints,
            anno: Anno::default(),
        };
    }

    match expr {
        Expr::Atom { value, .. } => Expr::Atom {
            value,
            anno: Anno::default(),
        },
        Expr::Integer { value, .. } => Expr::Integer {
            value,
            anno: Anno::default(),
        },
        Expr::BigInteger { value, .. } => Expr::BigInteger {
            value,
            anno: Anno::default(),
        },
        Expr::Float { value, .. } => Expr::Float {
            value,
            anno: Anno::default(),
        },
        Expr::Char { value, .. } => Expr::Char {
            value,
            anno: Anno::default(),
        },
        Expr::String { value, .. } => Expr::String {
            value,
            anno: Anno::default(),
        },
        Expr::Var { name, .. } => Expr::Var {
            name,
            anno: Anno::default(),
        },
        Expr::Match { pattern, expr, .. } => Expr::Match {
            pattern: Box::new(normalise_expr(*pattern)),
            expr: Box::new(normalise_expr(*expr)),
            anno: Anno::default(),
        },
        Expr::Nil { .. } => Expr::Nil {
            anno: Anno::default(),
        },
        Expr::Tuple { elements, .. } => Expr::Tuple {
            elements: elements.into_iter().map(normalise_expr).collect(),
            anno: Anno::default(),
        },
        // Cons that was NOT a pure-integer-list (already handled above).
        Expr::Cons { head, tail, .. } => Expr::Cons {
            head: Box::new(normalise_expr(*head)),
            tail: Box::new(normalise_expr(*tail)),
            anno: Anno::default(),
        },
        Expr::Map { entries, .. } => Expr::Map {
            entries: entries.into_iter().map(normalise_map_entry).collect(),
            anno: Anno::default(),
        },
        Expr::MapUpdate { base, entries, .. } => Expr::MapUpdate {
            base: Box::new(normalise_expr(*base)),
            entries: entries.into_iter().map(normalise_map_entry).collect(),
            anno: Anno::default(),
        },
        Expr::Bin { elements, .. } => Expr::Bin {
            elements: elements.into_iter().map(normalise_bin_element).collect(),
            anno: Anno::default(),
        },
        Expr::Record {
            base, name, fields, ..
        } => Expr::Record {
            base: base.map(|b| Box::new(normalise_expr(*b))),
            name,
            fields: fields
                .into_iter()
                .map(normalise_record_field_init)
                .collect(),
            anno: Anno::default(),
        },
        Expr::RecordFieldAccess {
            base, name, field, ..
        } => Expr::RecordFieldAccess {
            base: Box::new(normalise_expr(*base)),
            name,
            field,
            anno: Anno::default(),
        },
        Expr::RecordIndex { name, field, .. } => Expr::RecordIndex {
            name,
            field,
            anno: Anno::default(),
        },
        Expr::BinOp {
            op, left, right, ..
        } => Expr::BinOp {
            op,
            left: Box::new(normalise_expr(*left)),
            right: Box::new(normalise_expr(*right)),
            anno: Anno::default(),
        },
        Expr::UnaryOp { op, operand, .. } => Expr::UnaryOp {
            op,
            operand: Box::new(normalise_expr(*operand)),
            anno: Anno::default(),
        },
        Expr::Call { callee, args, .. } => Expr::Call {
            callee: Box::new(normalise_expr(*callee)),
            args: args.into_iter().map(normalise_expr).collect(),
            anno: Anno::default(),
        },
        Expr::Remote {
            module, function, ..
        } => Expr::Remote {
            module: Box::new(normalise_expr(*module)),
            function: Box::new(normalise_expr(*function)),
            anno: Anno::default(),
        },
        Expr::LocalFun {
            module,
            name,
            arity,
            ..
        } => Expr::LocalFun {
            module: module.map(|m| Box::new(normalise_expr(*m))),
            name: Box::new(normalise_expr(*name)),
            arity: Box::new(normalise_expr(*arity)),
            anno: Anno::default(),
        },
        Expr::LambdaFun { clauses, .. } => Expr::LambdaFun {
            clauses: clauses.into_iter().map(normalise_clause).collect(),
            anno: Anno::default(),
        },
        Expr::NamedFun { name, clauses, .. } => Expr::NamedFun {
            name,
            clauses: clauses.into_iter().map(normalise_clause).collect(),
            anno: Anno::default(),
        },
        Expr::Case {
            subject, clauses, ..
        } => Expr::Case {
            subject: Box::new(normalise_expr(*subject)),
            clauses: clauses.into_iter().map(normalise_clause).collect(),
            anno: Anno::default(),
        },
        Expr::If { clauses, .. } => Expr::If {
            clauses: clauses.into_iter().map(normalise_clause).collect(),
            anno: Anno::default(),
        },
        Expr::Receive {
            clauses,
            after_clause,
            ..
        } => Expr::Receive {
            clauses: clauses.into_iter().map(normalise_clause).collect(),
            after_clause: after_clause.map(normalise_receive_after),
            anno: Anno::default(),
        },
        Expr::Try {
            body,
            of_clauses,
            catch_clauses,
            after_body,
            ..
        } => Expr::Try {
            body: body.into_iter().map(normalise_expr).collect(),
            of_clauses: of_clauses.into_iter().map(normalise_clause).collect(),
            catch_clauses: catch_clauses.into_iter().map(normalise_clause).collect(),
            after_body: after_body.into_iter().map(normalise_expr).collect(),
            anno: Anno::default(),
        },
        Expr::Catch { expr, .. } => Expr::Catch {
            expr: Box::new(normalise_expr(*expr)),
            anno: Anno::default(),
        },
        Expr::Block { body, .. } => Expr::Block {
            body: body.into_iter().map(normalise_expr).collect(),
            anno: Anno::default(),
        },
        Expr::Maybe {
            body, else_clauses, ..
        } => Expr::Maybe {
            body: body.into_iter().map(normalise_expr).collect(),
            else_clauses: else_clauses.into_iter().map(normalise_clause).collect(),
            anno: Anno::default(),
        },
        Expr::MaybeMatch { pattern, expr, .. } => Expr::MaybeMatch {
            pattern: Box::new(normalise_expr(*pattern)),
            expr: Box::new(normalise_expr(*expr)),
            anno: Anno::default(),
        },
        Expr::Lc {
            elements,
            qualifiers,
            ..
        } => Expr::Lc {
            elements: elements.into_iter().map(normalise_expr).collect(),
            qualifiers: qualifiers.into_iter().map(normalise_qualifier).collect(),
            anno: Anno::default(),
        },
        Expr::Bc {
            element,
            qualifiers,
            ..
        } => Expr::Bc {
            element: Box::new(normalise_expr(*element)),
            qualifiers: qualifiers.into_iter().map(normalise_qualifier).collect(),
            anno: Anno::default(),
        },
        Expr::Mc {
            entries,
            qualifiers,
            ..
        } => Expr::Mc {
            entries: entries.into_iter().map(normalise_map_entry).collect(),
            qualifiers: qualifiers.into_iter().map(normalise_qualifier).collect(),
            anno: Anno::default(),
        },
    }
}

/// Attempt to flatten a Cons chain of Integer codepoints terminated by Nil
/// into a Vec<u32>.  Returns None if the chain contains any non-Integer head
/// or a non-Nil improper tail.
///
/// This is the inverse of print.rs::print_integer_list: the printer emits
/// non-ASCII Expr::String as `[C1, C2, ...]`, which OTP stores as a Cons
/// chain in the absform.  Normalising Cons->String lets both sides compare
/// equal after anno erasure.
fn try_cons_to_string(expr: &Expr) -> Option<Vec<u32>> {
    let mut codepoints = Vec::new();
    let mut current = expr;
    loop {
        match current {
            Expr::Cons { head, tail, .. } => {
                match head.as_ref() {
                    Expr::Integer { value, .. } if *value >= 0 && *value <= u32::MAX as i64 => {
                        codepoints.push(*value as u32);
                    }
                    _ => return None,
                }
                current = tail.as_ref();
            }
            Expr::Nil { .. } => return Some(codepoints),
            _ => return None,
        }
    }
}

/// Return the basename of a file path (the last path component).
///
/// Mirrors the Erlang probe's `filename:basename/1` call in
/// normalise_file_attrs.
fn basename(path: &str) -> String {
    std::path::Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(path)
        .to_owned()
}
