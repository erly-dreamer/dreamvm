//! Bake the pinned Erlang version into the crate at compile time.
//!
//! Toolchain discovery has to reject an installation that is not the pinned
//! one, and it cannot ask the installation itself what the project pinned. The
//! pin lives in the workspace `mise.toml`; reading it here turns it into a
//! compile-time constant, so discovery needs no workspace-root search at test
//! runtime and no dependency on the interpreter's `PINNED_OTP_VERSION`.
//!
//! `cargo xtask check-version-stamps` is what keeps the pin and every other
//! structural version reference agreeing; this script only transports it.

use std::path::{Path, PathBuf};

fn main() {
    let manifest = PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo always sets CARGO_MANIFEST_DIR"),
    );
    let workspace_root = manifest
        .parent()
        .and_then(Path::parent)
        .expect("crates/<name> always has a workspace root two levels up");
    let mise_toml = workspace_root.join("mise.toml");

    println!("cargo::rerun-if-changed={}", mise_toml.display());
    println!("cargo::rerun-if-changed=build.rs");

    let text = std::fs::read_to_string(&mise_toml)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", mise_toml.display()));
    let version = parse_pinned_erlang(&text).unwrap_or_else(|| {
        panic!(
            "{} has no `erlang = \"<version>\"` pin",
            mise_toml.display()
        )
    });

    println!("cargo::rustc-env=DREAMVM_PINNED_OTP_VERSION={version}");
}

/// Extract the `erlang = "<version>"` value from `mise.toml` text.
///
/// Deliberately a line scan rather than a TOML parse: this crate carries no
/// dependencies, and the pin is a top-level `[tools]` scalar whose shape is
/// fixed by the same gate that keeps it honest.
fn parse_pinned_erlang(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#'))
        .find_map(|line| {
            let rest = line.strip_prefix("erlang")?.trim_start();
            let value = rest.strip_prefix('=')?.trim();
            let unquoted = value.strip_prefix('"')?;
            let end = unquoted.find('"')?;
            Some(unquoted[..end].to_owned())
        })
}
