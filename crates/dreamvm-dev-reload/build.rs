//! Captures compiler version/commit, target triple, and profile metadata for `.dreamvm_abi_stamp`.

use std::env;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=RUSTC");
    println!("cargo:rerun-if-env-changed=PROFILE");
    println!("cargo:rerun-if-env-changed=OPT_LEVEL");
    println!("cargo:rerun-if-env-changed=TARGET");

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
    let profile = env::var("PROFILE").unwrap_or_else(|_| "debug".to_owned());
    let opt_level = env::var("OPT_LEVEL").unwrap_or_else(|_| "0".to_owned());

    println!("cargo:rustc-env=DREAMVM_DEV_RUSTC_VV={rustc_vv}");
    println!("cargo:rustc-env=DREAMVM_DEV_TARGET={target}");
    println!("cargo:rustc-env=DREAMVM_DEV_PROFILE_FLAGS={profile}:opt={opt_level}");
}
