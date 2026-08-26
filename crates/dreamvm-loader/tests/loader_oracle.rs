//! Differential check of the `ModuleRepr` assembly boundary against OTP's
//! `beam_disasm:file/1` and `beam_lib:chunks/3` projections.
//!
//! Terms -- attributes, compile info, and the literal table -- are compared
//! through a canonical rendering that `cargo xtask gen-loader-oracle` emits
//! from the Erlang side and [`canonical`] reproduces here.

use dreamvm_loader::ModuleRepr;
use erly_etf::{Sign, Term};

const ORACLE: &str = include_str!("oracles/loader_oracle.toml");

#[test]
fn module_repr_matches_pinned_otp_projection_entry_by_entry() {
    let oracle: toml::Value = toml::from_str(ORACLE).expect("loader oracle must be valid TOML");
    let fixtures = oracle
        .get("fixtures")
        .and_then(toml::Value::as_array)
        .expect("loader oracle must contain [[fixtures]] entries");

    assert!(!fixtures.is_empty(), "loader oracle must not be empty");
    for fixture in fixtures {
        compare_fixture(fixture);
    }
}

fn compare_fixture(expected: &toml::Value) {
    let fixture = string_field(expected, "fixture", "fixture entry");
    let module = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(fixture))
        .unwrap_or_else(|error| panic!("{fixture}.beam must load: {error}"));

    assert_eq!(
        module.name.as_str(),
        string_field(expected, "module", fixture),
        "{fixture}: module name differs from OTP beam_disasm:file/1"
    );
    compare_exports(fixture, &module, expected);
    compare_functions(fixture, &module, expected);
    compare_imports(fixture, &module, expected);
    compare_locals(fixture, &module, expected);
    compare_terms(fixture, &module, expected);
}

fn compare_imports(fixture: &str, module: &ModuleRepr, expected: &toml::Value) {
    let expected = table_array_field(expected, "imports");
    assert_eq!(
        module.imports.len(),
        expected.len(),
        "{fixture}: import count differs from OTP"
    );

    // ImpT order is load-bearing: bytecode operands index this table.
    for (index, (actual, expected)) in module.imports.iter().zip(expected).enumerate() {
        let context = format!("{fixture}: import entry {index}");
        assert_eq!(
            (
                actual.module.as_str(),
                actual.name.as_str(),
                u64::from(actual.arity)
            ),
            (
                string_field(expected, "module", &context),
                string_field(expected, "name", &context),
                integer_field(expected, "arity", &context)
            ),
            "{context} differs from OTP"
        );
    }
}

fn compare_locals(fixture: &str, module: &ModuleRepr, expected: &toml::Value) {
    let expected = table_array_field(expected, "locals");
    // `beam_lib` sorts the LocT table it extracts, so the oracle compares the
    // same sorted projection rather than chunk order.
    let mut actual = module.locals.iter().collect::<Vec<_>>();
    actual.sort_by(|left, right| {
        (left.name.as_str(), left.arity).cmp(&(right.name.as_str(), right.arity))
    });
    assert_eq!(
        actual.len(),
        expected.len(),
        "{fixture}: local function count differs from OTP"
    );

    for (index, (actual, expected)) in actual.into_iter().zip(expected).enumerate() {
        let context = format!("{fixture}: local entry {index}");
        assert_eq!(
            (
                actual.name.as_str(),
                u64::from(actual.arity),
                u64::from(actual.label)
            ),
            (
                string_field(expected, "name", &context),
                integer_field(expected, "arity", &context),
                integer_field(expected, "entry", &context)
            ),
            "{context} differs from OTP"
        );
    }
}

fn compare_terms(fixture: &str, module: &ModuleRepr, expected: &toml::Value) {
    let attributes = module.attributes.clone().unwrap_or(Term::Nil);
    assert_eq!(
        canonical(&attributes),
        string_field(expected, "attributes", fixture),
        "{fixture}: module attributes differ from OTP"
    );

    let compile_info = module.compile_info.clone().unwrap_or(Term::Nil);
    assert_eq!(
        canonical(&compile_info),
        string_field(expected, "compile_info", fixture),
        "{fixture}: compile info differs from OTP"
    );

    let expected_literals = array_field(expected, "literals", fixture);
    assert_eq!(
        module.literal_image.len(),
        expected_literals.len(),
        "{fixture}: literal count differs from OTP"
    );
    for (index, (actual, expected)) in module
        .literal_image
        .iter()
        .zip(expected_literals)
        .enumerate()
    {
        assert_eq!(
            canonical(actual),
            expected
                .as_str()
                .unwrap_or_else(|| panic!("{fixture}: literal {index} must be a string")),
            "{fixture}: literal {index} differs from OTP"
        );
    }
}

/// Render a term the way the oracle generator's Erlang side renders it.
///
/// Integers are hex and floats are IEEE-754 bits, so neither side has to agree
/// about decimal formatting, and no clause uses Erlang's printable-list
/// heuristic, so a term has exactly one rendering.
fn canonical(term: &Term) -> String {
    let mut out = String::new();
    write_canonical(&mut out, term);
    out
}

fn write_canonical(out: &mut String, term: &Term) {
    use std::fmt::Write as _;

    match term {
        Term::SmallInteger(value) => {
            let _ = write!(out, "i({value:X})");
        }
        Term::Integer(value) => {
            let _ = if *value < 0 {
                write!(out, "i(-{:X})", value.unsigned_abs())
            } else {
                write!(out, "i({value:X})")
            };
        }
        Term::BigInt(value) => {
            out.push_str("i(");
            if value.sign == Sign::Negative {
                out.push('-');
            }
            let mut digits = value.digits.iter().rev().skip_while(|&&byte| byte == 0);
            match digits.next() {
                None => out.push('0'),
                Some(first) => {
                    let _ = write!(out, "{first:X}");
                    for byte in digits {
                        let _ = write!(out, "{byte:02X}");
                    }
                }
            }
            out.push(')');
        }
        Term::Float(value) => {
            let _ = write!(out, "f({:X})", value.value().to_bits());
        }
        Term::Atom(atom) => {
            let _ = write!(out, "a({})", atom.as_str());
        }
        Term::Tuple(elements) => {
            out.push_str("t(");
            write_joined(out, elements);
            out.push(')');
        }
        Term::Nil => out.push_str("l()"),
        Term::List { elements, tail } => {
            out.push_str("l(");
            write_joined(out, elements);
            if !matches!(**tail, Term::Nil) {
                out.push('|');
                write_canonical(out, tail);
            }
            out.push(')');
        }
        Term::Binary(bytes) => {
            out.push_str("b(");
            write_hex(out, bytes);
            out.push(')');
        }
        Term::BitBinary(value) => {
            let bits = match value.bytes().len() {
                0 => 0,
                bytes => (bytes - 1) * 8 + usize::from(value.bits_in_last_byte()),
            };
            out.push_str("s(");
            write_hex(out, value.bytes());
            let _ = write!(out, ",{bits})");
        }
        Term::Map(pairs) => {
            let mut rendered = pairs
                .iter()
                .map(|(key, value)| format!("{}=>{}", canonical(key), canonical(value)))
                .collect::<Vec<_>>();
            rendered.sort();
            let _ = write!(out, "m({})", rendered.join(","));
        }
        other => panic!(
            "loader oracle has no canonical rendering for {other:?}; extend both sides together"
        ),
    }
}

fn write_joined(out: &mut String, terms: &[Term]) {
    for (index, term) in terms.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        write_canonical(out, term);
    }
}

fn write_hex(out: &mut String, bytes: &[u8]) {
    use std::fmt::Write as _;

    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
}

fn compare_exports(fixture: &str, module: &ModuleRepr, expected: &toml::Value) {
    let expected = array_field(expected, "exports", fixture);
    // beam_disasm:file/1 presents exports in canonical MFA order rather than
    // preserving ExpT chunk order. Compare the same semantic projection.
    let mut actual = module.exports.iter().collect::<Vec<_>>();
    actual.sort_by(|left, right| {
        (left.name.as_str(), left.arity).cmp(&(right.name.as_str(), right.arity))
    });
    assert_eq!(
        actual.len(),
        expected.len(),
        "{fixture}: export count differs from OTP; DREAM exports: {}",
        display_exports(module)
    );

    for (index, (actual, expected)) in actual.into_iter().zip(expected).enumerate() {
        let context = format!("{fixture}: export entry {index}");
        assert_eq!(
            actual.name.as_str(),
            string_field(expected, "name", &context),
            "{context} name differs from OTP"
        );
        assert_eq!(
            u64::from(actual.arity),
            integer_field(expected, "arity", &context),
            "{context} arity differs from OTP for {}/{}",
            actual.name.as_str(),
            actual.arity
        );
        assert_eq!(
            u64::from(actual.label),
            integer_field(expected, "entry", &context),
            "{context} entry label differs from OTP for {}/{}",
            actual.name.as_str(),
            actual.arity
        );
    }
}

fn compare_functions(fixture: &str, module: &ModuleRepr, expected: &toml::Value) {
    let expected = array_field(expected, "functions", fixture);
    assert_eq!(
        module.functions.len(),
        expected.len(),
        "{fixture}: function count differs from OTP; DREAM functions: {}",
        display_functions(module)
    );

    for (index, (actual, expected)) in module.functions.iter().zip(expected).enumerate() {
        let context = format!("{fixture}: function entry {index}");
        assert_eq!(
            actual.name.as_str(),
            string_field(expected, "name", &context),
            "{context} name differs from OTP"
        );
        assert_eq!(
            u64::from(actual.arity),
            integer_field(expected, "arity", &context),
            "{context} arity differs from OTP for {}/{}",
            actual.name.as_str(),
            actual.arity
        );
        assert_eq!(
            u64::from(actual.entry),
            integer_field(expected, "entry", &context),
            "{context} entry label differs from OTP for {}/{}",
            actual.name.as_str(),
            actual.arity
        );
        assert_eq!(
            actual.instructions.len() as u64,
            integer_field(expected, "instruction_count", &context),
            "{context} instruction count differs from OTP for {}/{}; DREAM opcodes: {}",
            actual.name.as_str(),
            actual.arity,
            actual
                .instructions
                .iter()
                .map(|instruction| instruction.op.name)
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
}

fn string_field<'a>(value: &'a toml::Value, field: &str, context: &str) -> &'a str {
    value
        .get(field)
        .and_then(toml::Value::as_str)
        .unwrap_or_else(|| panic!("{context}: missing string field {field:?}"))
}

fn integer_field(value: &toml::Value, field: &str, context: &str) -> u64 {
    value
        .get(field)
        .and_then(toml::Value::as_integer)
        .and_then(|number| u64::try_from(number).ok())
        .unwrap_or_else(|| panic!("{context}: missing non-negative integer field {field:?}"))
}

/// An array-of-tables field that the generator omits entirely when the table
/// is empty, which is how TOML spells "no entries".
fn table_array_field<'a>(value: &'a toml::Value, field: &str) -> &'a [toml::Value] {
    value
        .get(field)
        .and_then(toml::Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn array_field<'a>(value: &'a toml::Value, field: &str, context: &str) -> &'a [toml::Value] {
    value
        .get(field)
        .and_then(toml::Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_else(|| panic!("{context}: missing array field {field:?}"))
}

fn display_exports(module: &ModuleRepr) -> String {
    module
        .exports
        .iter()
        .map(|export| format!("{}/{}@{}", export.name.as_str(), export.arity, export.label))
        .collect::<Vec<_>>()
        .join(", ")
}

fn display_functions(module: &ModuleRepr) -> String {
    module
        .functions
        .iter()
        .map(|function| {
            format!(
                "{}/{}@{} ({} instructions)",
                function.name.as_str(),
                function.arity,
                function.entry,
                function.instructions.len()
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}
