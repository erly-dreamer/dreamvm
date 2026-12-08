//! Bake the pinned Erlang version into the crate at compile time.
//!
//! Toolchain discovery has to reject an installation that is not the pinned
//! one, and it cannot ask the installation itself what the project pinned. The
//! pin comes from the workspace `mise.toml` or the release fallback in a
//! Cargo package. Baking it in avoids a workspace-root search at test
//! runtime and a dependency on the interpreter's `PINNED_OTP_VERSION`.

use std::path::PathBuf;

const FALLBACK_OTP_PIN: &str = "29.1.2";

fn main() {
    let manifest = PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo always sets CARGO_MANIFEST_DIR"),
    );
    let mise_toml = manifest.join("../../mise.toml");
    println!("cargo::rerun-if-changed=build.rs");

    let text = match std::fs::read_to_string(&mise_toml) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            println!("cargo::rustc-env=DREAMVM_PINNED_OTP_VERSION={FALLBACK_OTP_PIN}");
            return;
        }
        Err(error) => panic!("cannot read {}: {error}", mise_toml.display()),
    };
    println!("cargo::rerun-if-changed={}", mise_toml.display());
    let version = parse_pinned_erlang(&text).unwrap_or_else(|| {
        panic!(
            "{} has no `erlang = \"<version>\"` pin",
            mise_toml.display()
        )
    });
    assert_eq!(
        version, FALLBACK_OTP_PIN,
        "Update FALLBACK_OTP_PIN in crates/dreamvm-test-toolchain/build.rs to match the Erlang pin in mise.toml"
    );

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
