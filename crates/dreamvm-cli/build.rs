//! Build script for `dreamvm-cli`.
//!
//! Installs the `embedded-source` workspace archive used by `dreamvm build`:
//!
//!   - `embedded-source`: the unified DREAM Cargo workspace (`crates/erly-*` +
//!     `crates/dreamvm-*`) needed by `dreamvm build`, written to
//!     `$OUT_DIR/embedded_source.zip`.
//!
//! OTP and Elixir runtime archives (`embedded-otp` and `embedded-elixir`) and
//! `mise.toml` toolchain pins are owned by the Layer 6 leaf crate
//! `dreamvm-embedded-bundles`.

use std::path::{Path, PathBuf};

#[path = "build_support.rs"]
mod build_support;

use build_support::{emit_source_rerun_and_stamp, pack_source_workspace};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=build_support.rs");

    // `dreamvm dev`, `run`, and `test` load leaf `cdylib`s into this executable.
    // Leaves receive all host callbacks via `DreamDevHostVtable` in
    // `__dreamvm_dev_register`; the only symbol resolved via `dlsym(RTLD_DEFAULT, ...)`
    // is `__DREAMVM_DEV_HOST_ALLOC`. Mach-O adds a leading underscore to
    // the linker spelling of the symbol.
    let target_vendor = std::env::var("CARGO_CFG_TARGET_VENDOR").unwrap_or_default();
    if target_vendor == "apple" {
        println!("cargo:rustc-link-arg-bin=dreamvm=-Wl,-exported_symbol,___DREAMVM_DEV_HOST_ALLOC");
    } else if std::env::var_os("CARGO_CFG_UNIX").is_some() {
        let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR set by cargo"));
        let exports_path = out_dir.join("dreamvm_host_exports.syms");
        write_if_changed(&exports_path, b"{\n  __DREAMVM_DEV_HOST_ALLOC;\n};\n");
        println!(
            "cargo:rustc-link-arg=-Wl,--dynamic-list={}",
            exports_path.display()
        );
    }

    embed_source();
}

/// Pack the unpublished crates of the unified DREAM workspace (`erly-*` and
/// `dreamvm-*`) used by `dreamvm build`.
///
/// The generated application points Cargo at this extracted bundle with a
/// relative path. That keeps an ejected project buildable after it is copied
/// away from the checkout where the generator binary was compiled.
fn embed_source() {
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR set by cargo"));
    let output = out_dir.join("embedded_source.zip");
    let stamp_out = out_dir.join("embedded_source.stamp");
    if std::env::var_os("CARGO_FEATURE_EMBEDDED_SOURCE").is_none() {
        write_if_changed(&output, &[]);
        let _ = std::fs::remove_file(&stamp_out);
        return;
    }

    let dream_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("dreamvm-cli: cannot resolve the DREAM workspace root");

    let want_stamp =
        emit_source_rerun_and_stamp(build_script_hash(), &dream_root).unwrap_or_else(|error| {
            panic!("dreamvm-cli: failed to scan distributable runtime sources: {error}")
        });
    if std::fs::metadata(&output).is_ok_and(|meta| meta.is_file() && meta.len() > 0)
        && std::fs::read_to_string(&stamp_out).ok().as_deref() == Some(want_stamp.as_str())
    {
        return;
    }

    let bytes = pack_source_workspace(&dream_root).unwrap_or_else(|error| {
        panic!("dreamvm-cli: failed to package distributable runtime sources: {error}")
    });
    let changed = write_if_changed(&output, &bytes);
    write_if_changed(&stamp_out, want_stamp.as_bytes());
    if changed {
        emit_size_note("embedded-source", &output);
    }
}

fn build_script_hash() -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for name in ["build.rs", "build_support.rs"] {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(name);
        std::fs::read(&path).unwrap_or_default().hash(&mut hasher);
    }
    hasher.finish()
}

fn emit_size_note(kind: &str, zip: &Path) {
    if std::env::var_os("DREAMVM_BUILD_VERBOSE").is_none() {
        return;
    }
    if let Ok(meta) = std::fs::metadata(zip) {
        println!(
            "cargo:warning={kind}: packed archive is {:.1} MB",
            meta.len() as f64 / 1024.0 / 1024.0
        );
    }
}

/// Write `bytes` to `path` only if the content differs, to avoid touching the
/// file's mtime (and thus a needless `include_bytes!` recompile) when nothing
/// changed. Returns `true` when the file was written.
fn write_if_changed(path: &Path, bytes: &[u8]) -> bool {
    if std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() == bytes.len() as u64)
        && std::fs::read(path).ok().as_deref() == Some(bytes)
    {
        return false;
    }
    std::fs::write(path, bytes).expect("write build output");
    true
}
