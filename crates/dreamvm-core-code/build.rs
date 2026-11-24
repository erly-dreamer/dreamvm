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
    let text = std::fs::read_to_string(&mise_path).ok();

    let otp_release = text
        .as_deref()
        .and_then(|t| pinned_tool_version(t, "erlang"))
        .unwrap_or_else(|| FALLBACK_OTP_RELEASE.to_owned());
    let rebar_pin = text
        .as_deref()
        .and_then(|t| pinned_tool_version(t, "rebar"))
        .unwrap_or_else(|| FALLBACK_REBAR_PIN.to_owned());
    let gleam_pin = text
        .as_deref()
        .and_then(|t| pinned_tool_version(t, "gleam"))
        .unwrap_or_else(|| FALLBACK_GLEAM_PIN.to_owned());

    println!("cargo:rustc-env=DREAM_SUPPORTED_OTP_RELEASE={otp_release}");
    println!("cargo:rustc-env=DREAM_MISE_PIN_REBAR={rebar_pin}");
    println!("cargo:rustc-env=DREAM_MISE_PIN_GLEAM={gleam_pin}");
}

fn pinned_tool_version(text: &str, key: &str) -> Option<String> {
    for line in text.lines() {
        let Some(rest) = line.trim().strip_prefix(key) else {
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
