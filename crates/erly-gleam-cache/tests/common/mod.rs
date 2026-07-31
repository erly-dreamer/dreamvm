//! Shared fixture loading for the `erly-gleam-cache` test suites.

#![allow(dead_code)]

pub mod shape;

/// Every fixture in the corpus, by base name.
pub const FIXTURE_NAMES: &[&str] = &[
    "gleam_stdlib_option",
    "gleam_stdlib_result",
    "gleam_external",
    "gleam_internal",
    "gleam_records",
    "gleam_warnings",
    "gleam_inline_result",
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
