//! A true facade-only consumer: a generated crate that depends on the
//! `dreamvm` SDK under a Cargo alias with no `dreamvm-core-bif` or
//! `inventory` dependency of its own must compile `#[bif]` expansions whose
//! generated paths route through the facade's `__private` module while
//! authored paths (a module constant under a local `inventory` module) are
//! emitted verbatim.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use dreamvm_test::toolchain::output_bounded;

const BOUND: Duration = Duration::from_secs(150);

fn workspace_target_dir() -> PathBuf {
    // Walk upwards from the test binary to the ancestor marked `CACHEDIR.TAG`:
    // that is the real Cargo target dir root, whatever build-dir layout the
    // running Cargo uses.
    let exe = std::env::current_exe().expect("test binary path");
    let mut candidate = exe.as_path();
    while let Some(parent) = candidate.parent() {
        if parent.join("CACHEDIR.TAG").is_file() {
            return parent.to_path_buf();
        }
        candidate = parent;
    }
    std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("target"))
}

fn write_consumer(dir: &Path, dreamvm_path: &Path) {
    let src = dir.join("src");
    fs::create_dir_all(&src).expect("src dir");
    fs::write(
        dir.join("Cargo.toml"),
        format!(
            r#"[package]
name = "facade_only_consumer"
version = "0.0.0"
edition = "2024"

# The facade under a Cargo alias and nothing else: no dreamvm-core-bif and
# no inventory dependency in this consumer's graph. beam-core is the
# smallest feature set exposing the bif surface.
[dependencies]
facade_only = {{ package = "dreamvm", path = "{}", default-features = false, features = ["beam-core"] }}
"#,
            dreamvm_path.display()
        ),
    )
    .expect("consumer manifest");
    fs::write(
        src.join("main.rs"),
        r#"use facade_only::bif::{BifErr, BifRet, BifVal, CoreBifEnv, bif};

// An authored module named like a runtime crate: the expansion must emit it
// verbatim and must not redirect it through the facade.
mod inventory {
    pub const MOD: &str = "facade_only_mod";
}

#[bif(module = crate::inventory::MOD, name = "facade_probe", arity = 1)]
fn facade_probe<'ctx, 'call, 'vm>(
    _env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let _ = BifErr::BadArg;
    BifRet::ok(args[0])
}

fn main() {
    assert_eq!(FACADE_PROBE_MODULE, inventory::MOD);
}
"#,
    )
    .expect("consumer source");
}

#[test]
fn a_facade_only_consumer_compiles_with_an_authored_inventory_module() {
    let dir = tempfile::tempdir().expect("consumer tempdir");
    let manifest = std::env::var("CARGO_MANIFEST_DIR").expect("dreamvm manifest dir");
    let dreamvm_path = PathBuf::from(manifest);
    write_consumer(dir.path(), &dreamvm_path);

    let mut cmd = Command::new("cargo");
    cmd.arg("check")
        .arg("--manifest-path")
        .arg(dir.path().join("Cargo.toml"))
        .arg("--offline")
        .env("CARGO_TARGET_DIR", workspace_target_dir());
    let output = output_bounded(&mut cmd, BOUND);
    assert!(
        output.status.success(),
        "a facade-only consumer must compile: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("facade_only_consumer"),
        "the consumer crate itself was checked: {stderr}"
    );
}
