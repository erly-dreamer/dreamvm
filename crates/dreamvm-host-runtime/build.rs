//! Captures compiler identity, target triple, and profile metadata for the
//! dev-reload `.dreamvm_abi_stamp`.

use std::env;
use std::path::Path;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=RUSTC");
    println!("cargo:rerun-if-env-changed=PROFILE");
    println!("cargo:rerun-if-env-changed=OPT_LEVEL");
    println!("cargo:rerun-if-env-changed=TARGET");

    stage_workspace_files();

    // Everything captured below feeds only the dev-reload stamp (`dev_reload`)
    // and its leaf builder. Skip the rustc identity subprocess and the
    // emissions when that feature is off.
    if env::var_os("CARGO_FEATURE_DEV_RELOAD").is_some() {
        let rustc = env::var("RUSTC").unwrap_or_else(|_| "rustc".to_owned());
        let rustc_vv = Command::new(&rustc)
            .arg("-vV")
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .trim()
                    .replace('\n', " | ")
            })
            .unwrap_or_else(|| "rustc-unknown".to_owned());

        let target = env::var("TARGET").unwrap_or_else(|_| "unknown-target".to_owned());
        // The profile component of the stamp: Cargo's profile family plus the
        // resolved optimization level, formatted `{PROFILE}:opt={OPT_LEVEL}`.
        let profile = env::var("PROFILE").unwrap_or_else(|_| "debug".to_owned());
        let opt_level = env::var("OPT_LEVEL").unwrap_or_else(|_| "0".to_owned());

        println!("cargo:rustc-env=DREAMVM_DEV_RUSTC_VV={rustc_vv}");
        println!("cargo:rustc-env=DREAMVM_DEV_TARGET={target}");
        println!("cargo:rustc-env=DREAMVM_DEV_PROFILE_FLAGS={profile}:opt={opt_level}");

        // Every enabled feature that can change a type's layout across the
        // dev-reload boundary: a leaf must be built with exactly this set.
        const NON_ABI_FEATURES: &[&str] = &[
            "default",
            "dev-reload",
            "dev-reload-beam",
            "dev-reload-builder",
            "dev-reload-leaf",
            "force-dev-reload",
            "embedded-otp",
            "embedded-elixir",
        ];
        let mut abi_features: Vec<String> = env::vars()
            .filter_map(|(key, _)| {
                key.strip_prefix("CARGO_FEATURE_")
                    .map(|name| name.to_ascii_lowercase().replace('_', "-"))
            })
            .filter(|name| !NON_ABI_FEATURES.contains(&name.as_str()))
            .collect();
        abi_features.sort();
        println!(
            "cargo:rustc-env=DREAMVM_DEV_ABI_FEATURES={}",
            abi_features.join(",")
        );
    }

    let is_unix = env::var_os("CARGO_CFG_UNIX").is_some();
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let has_dev_reload = env::var_os("CARGO_FEATURE_DEV_RELOAD").is_some();
    let is_leaf_cdylib = env::var_os("CARGO_FEATURE_DEV_RELOAD_LEAF").is_some();
    let is_debug_or_forced = env::var("PROFILE").map_or(true, |profile| {
        profile != "release" || env::var_os("CARGO_FEATURE_FORCE_DEV_RELOAD").is_some()
    });

    if is_unix
        && has_dev_reload
        && !is_leaf_cdylib
        && is_debug_or_forced
        && target_os != "macos"
        && target_os != "ios"
    {
        println!("cargo:rustc-link-arg=-Wl,--export-dynamic");
    }
}

fn stage_workspace_files() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let ws_root = manifest_dir.parent().and_then(Path::parent);
    let out_dir = env::var_os("OUT_DIR").expect("OUT_DIR");
    let out = Path::new(&out_dir);

    let staged = [
        ("otp-matrix.toml", "otp-matrix.toml"),
        ("mise.toml", "mise.toml"),
        ("rust-toolchain.toml", "rust-toolchain.toml"),
        (
            "docs/reference/beam-compat-matrix.md",
            "beam-compat-matrix.md",
        ),
    ];
    let compat_inputs = manifest_dir.join("compat_inputs");
    for (ws_rel, out_name) in staged {
        let dst = out.join(out_name);
        let ws_src = ws_root.map(|r| r.join(ws_rel));
        if let Some(ref src) = ws_src
            && src.is_file()
        {
            println!("cargo:rerun-if-changed={}", src.display());
            std::fs::copy(src, &dst).unwrap_or_else(|e| {
                panic!(
                    "dreamvm-host-runtime build.rs: failed to stage {}: {e}",
                    ws_rel
                )
            });
        } else {
            let packaged = compat_inputs.join(out_name);
            println!("cargo:rerun-if-changed={}", packaged.display());
            std::fs::copy(&packaged, &dst).unwrap_or_else(|e| {
                panic!(
                    "dreamvm-host-runtime build.rs: failed to stage packaged {}: {e}",
                    out_name
                )
            });
        }
    }
}
