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

fn write_consumer(dir: &Path, dreamvm_path: &Path) {
    let src = dir.join("src");
    fs::create_dir_all(&src).expect("src dir");
    fs::copy(
        dreamvm_path.join("../../Cargo.lock"),
        dir.join("Cargo.lock"),
    )
    .expect("seed consumer Cargo.lock from workspace");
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
        r#"use facade_only::bif::{BifErr, BifRet, BifVal, BifEnv, bif};

// An authored module named like a runtime crate: the expansion must emit it
// verbatim and must not redirect it through the facade.
mod inventory {
    pub const MOD: &str = "facade_only_mod";
}

#[bif(raw, module = crate::inventory::MOD, name = "facade_probe", arity = 1)]
fn facade_probe<'call>(
    _env: &mut BifEnv<'_, 'call>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let _ = BifErr::BadArg;
    BifRet::ok(args[0])
}

#[bif(elixir = "NativeSdk.Typed")]
fn read_only(env: &BifEnv<'_, '_>, text: &str, data: &[u8]) -> usize {
    let _ = env.reductions_remaining();
    text.len() + data.len()
}

#[bif(raw_module = "Quoted.Erlang")]
fn exact() -> bool { true }

#[facade_only::imports::beam_module(elixir = "NativeSdk.Typed")]
mod typed_import {
    #[import]
    pub fn read_only(text: String, data: facade_only::codec::Bytes) -> usize;
}

fn main() {
    assert_eq!(FACADE_PROBE_MODULE, inventory::MOD);
    assert_eq!(READ_ONLY_MODULE, "Elixir.NativeSdk.Typed");
    assert_eq!(EXACT_MODULE, "Quoted.Erlang");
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
        .env(
            "CARGO_TARGET_DIR",
            Path::new(env!("CARGO_TARGET_TMPDIR")).join("facade-only-consumer"),
        );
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

    fs::write(
        dir.path().join("src/main.rs"),
        r#"use facade_only::bif::{BifVal, BifRet};
use facade_only::codec::raw::RawWord;
use facade_only::__private::core_bif::BIF_RAW;
fn main() {
    let _ = BifVal::from_raw_unchecked_call(RawWord::nil());
    let _ = BifVal::atom(0);
    let _ = BifVal::pid(0, 0);
    let _ = BifVal::small(42);
    let _ = BifVal::nil().raw();
    let _ = BifVal::nil().as_atom();
    let _ = BifRet::from_heap_result(Ok(RawWord::nil()));
    let _ = BifRet::cold_outcome();
}
"#,
    )
    .expect("write negative provenance witness");
    let rejected = output_bounded(&mut cmd, Duration::from_secs(15));
    let diagnostics = String::from_utf8_lossy(&rejected.stderr);
    assert!(
        !rejected.status.success(),
        "raw constructors must require a token"
    );
    assert!(
        diagnostics.contains("unresolved import") && diagnostics.contains("BIF_RAW"),
        "{diagnostics}"
    );
    for method in [
        "from_raw_unchecked_call",
        "atom(0)",
        "pid(0, 0)",
        "small(42)",
        ".raw()",
        ".as_atom()",
        "from_heap_result",
        "cold_outcome",
    ] {
        assert!(diagnostics.contains(method), "{method}: {diagnostics}");
    }
}
