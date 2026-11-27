//! Build script for `dreamvm-core-code`.
//!
//! Reads the pinned toolchain versions (`erlang`, `rebar`, `gleam`) from the
//! workspace `mise.toml` when available, falling back to the checked release
//! pins so packaged standalone builds preserve the exact same constants.

use std::path::Path;

const FALLBACK_OTP_RELEASE: &str = "29.1.2";
const FALLBACK_REBAR_PIN: &str = "3.25.1";
const FALLBACK_GLEAM_PIN: &str = "1.19.2";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let mise_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../mise.toml");
    if mise_path.exists() {
        println!("cargo:rerun-if-changed={}", mise_path.display());
    }
    // A packaged crate has no workspace `mise.toml` and falls back to the
    // checked release pins. A workspace file that exists but cannot be read,
    // or that does not carry a `[tools]` pin, must fail the build rather
    // than silently shipping a stale constant.
    let text = match std::fs::read_to_string(&mise_path) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => panic!(
            "cannot read the workspace toolchain pin {}: {error}",
            mise_path.display()
        ),
    };
    let pinned = |key: &str, fallback: &'static str| -> String {
        match text.as_deref().and_then(|t| pinned_tool_version(t, key)) {
            Some(version) => version,
            None if text.is_some() => panic!(
                "workspace {} carries no `[tools]` pin for `{key}`",
                mise_path.display()
            ),
            None => fallback.to_owned(),
        }
    };

    let otp_release = pinned("erlang", FALLBACK_OTP_RELEASE);
    let rebar_pin = pinned("rebar", FALLBACK_REBAR_PIN);
    let gleam_pin = pinned("gleam", FALLBACK_GLEAM_PIN);

    println!("cargo:rustc-env=DREAMVM_SUPPORTED_OTP_RELEASE={otp_release}");
    println!("cargo:rustc-env=DREAMVM_MISE_PIN_REBAR={rebar_pin}");
    println!("cargo:rustc-env=DREAMVM_MISE_PIN_GLEAM={gleam_pin}");
}

/// Reads `key = "version"` from the `[tools]` section only, so a field of
/// the same name in another section cannot impersonate the toolchain pin.
fn pinned_tool_version(text: &str, key: &str) -> Option<String> {
    let mut in_tools = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_tools = trimmed == "[tools]";
            continue;
        }
        if !in_tools {
            continue;
        }
        let Some(rest) = trimmed.strip_prefix(key) else {
            continue;
        };
        let Some(rest) = rest.trim_start().strip_prefix('=') else {
            continue;
        };
        if let Some(v) = rest.split('"').nth(1)
            && !v.is_empty()
        {
            return Some(v.to_string());
        }
    }
    None
}
