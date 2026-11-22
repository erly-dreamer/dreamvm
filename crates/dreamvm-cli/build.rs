//! Build script for `dreamvm-cli`.
//!
//! Installs the `embedded-source` workspace archive used by `dreamvm build`:
//!
//!   - `embedded-source`: the DREAM and erly Cargo workspaces needed by
//!     `dreamvm build`, written to `$OUT_DIR/embedded_source.zip`.
//!
//! OTP and Elixir runtime archives (`embedded-otp` and `embedded-elixir`) and
//! `mise.toml` toolchain pins are owned by the Layer 6 leaf crate
//! `dreamvm-embedded-bundles`.

use std::path::{Path, PathBuf};

#[path = "build_support.rs"]
mod build_support;

use build_support::pack_source_workspaces;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=build_support.rs");

    embed_source();
}

/// Pack the unpublished DREAM + erly workspaces used by `dreamvm build`.
///
/// The generated application points Cargo at this extracted bundle with a
/// relative path. That keeps an ejected project buildable after it is copied
/// away from the checkout where the generator binary was compiled.
fn embed_source() {
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR set by cargo"));
    let output = out_dir.join("embedded_source.zip");
    if std::env::var_os("CARGO_FEATURE_EMBEDDED_SOURCE").is_none() {
        write_if_changed(&output, &[]);
        return;
    }

    let dream_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("dreamvm-cli: cannot resolve the DREAM workspace root");
    let erly_root = dream_root
        .parent()
        .expect("DREAM workspace has a parent")
        .join("erly")
        .canonicalize()
        .unwrap_or_else(|error| {
            panic!(
                "dreamvm-cli: embedded-source requires the erly workspace beside DREAM: {} ({error})",
                dream_root.parent().unwrap().join("erly").display()
            )
        });

    let bytes = pack_source_workspaces(&dream_root, &erly_root).unwrap_or_else(|error| {
        panic!("dreamvm-cli: failed to package distributable runtime sources: {error}")
    });
    write_if_changed(&output, &bytes);
    emit_size_note("embedded-source", &output);
}

fn emit_size_note(kind: &str, zip: &Path) {
    if let Ok(meta) = std::fs::metadata(zip) {
        println!(
            "cargo:warning={kind}: packed archive is {:.1} MB",
            meta.len() as f64 / 1024.0 / 1024.0
        );
    }
}

/// Write `bytes` to `path` only if the content differs, to avoid touching the
/// file's mtime (and thus a needless `include_bytes!` recompile) when nothing
/// changed.
fn write_if_changed(path: &Path, bytes: &[u8]) {
    if std::fs::read(path).ok().as_deref() == Some(bytes) {
        return;
    }
    std::fs::write(path, bytes).expect("write build output");
}
