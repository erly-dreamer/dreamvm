//! Shared fixture loading for the `erly-gleam-cache` test suites.

/// Every fixture in the corpus, by base name.
pub const FIXTURE_NAMES: &[&str] = &[
    "gleam_stdlib_option",
    "gleam_stdlib_result",
    "gleam_external",
    "gleam_internal",
    "gleam_records",
    "gleam_warnings",
    "gleam_constants",
];

/// Read one fixture's `.cache` bytes.
pub fn fixture(name: &str) -> Vec<u8> {
    let path = format!("{}/tests/fixtures/{name}.cache", env!("CARGO_MANIFEST_DIR"));
    std::fs::read(&path).unwrap_or_else(|e| panic!("reading fixture {path}: {e}"))
}

/// Read every fixture, paired with its name.
pub fn fixtures() -> Vec<(&'static str, Vec<u8>)> {
    FIXTURE_NAMES
        .iter()
        .map(|name| (*name, fixture(name)))
        .collect()
}

/// A smallest valid [`ModuleInterface`], for hand-built encode cases.
pub fn minimal_module() -> erly_syntax::gleam_cache::types::ModuleInterface {
    use erly_syntax::gleam_cache::types::{LineNumbers, ModuleInterface, Origin, References};
    use erly_syntax::gleam_cache::version::Version;

    ModuleInterface {
        name: "demo".into(),
        origin: Origin::Src,
        package: "pkg".into(),
        types: Default::default(),
        types_value_constructors: Default::default(),
        values: Default::default(),
        accessors: Default::default(),
        line_numbers: LineNumbers {
            line_starts: vec![0],
            length: 0,
            mapping: Default::default(),
        },
        src_path: "src/demo.gleam".into(),
        is_internal: false,
        warnings: Vec::new(),
        minimum_required_version: Version::new(1, 0, 0),
        type_aliases: Default::default(),
        documentation: Vec::new(),
        contains_echo: false,
        references: References::default(),
    }
}
