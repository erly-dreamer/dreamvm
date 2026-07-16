//! Differential check of the `ModuleRepr` assembly boundary against OTP's
//! `beam_disasm:file/1` projection.

use dreamvm_loader::ModuleRepr;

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
