//! Build script for `dreamvm-runner`, recording the Cargo `TARGET` triple.

#![forbid(unsafe_code)]

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if let Ok(target) = std::env::var("TARGET") {
        println!("cargo:rustc-env=DREAMVM_HOST_TARGET={target}");
    }
}
