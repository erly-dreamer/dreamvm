//! Shared fixture loading for the standalone `gleam-cache-oracle` differential suite.

#![allow(dead_code)]

pub mod shape;

pub const FIXTURE_NAMES: &[&str] = &[
    "gleam_stdlib_option",
    "gleam_stdlib_result",
    "gleam_external",
    "gleam_internal",
    "gleam_records",
    "gleam_warnings",
    "gleam_constants",
];

pub fn fixture(name: &str) -> Vec<u8> {
    let path = format!(
        "{}/../../../crates/erly-gleam-cache/tests/fixtures/{name}.cache",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read(&path).unwrap_or_else(|e| panic!("reading fixture {path}: {e}"))
}

pub fn fixtures() -> Vec<(&'static str, Vec<u8>)> {
    FIXTURE_NAMES
        .iter()
        .map(|name| (*name, fixture(name)))
        .collect()
}
