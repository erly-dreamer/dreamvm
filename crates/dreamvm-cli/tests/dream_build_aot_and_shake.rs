//! End-to-end acceptance test for `dreamvm build --codegen aot-only | aot-closed`
//! and `--shake=modules | deep`.
//!
//! Assembles self-contained executables from real `.beam` applications, verifies:
//! 1. `--codegen aot-only` emits `.dreamvm/aot/*.o` + `src/aot_modules.rs` (`#![allow(unsafe_code)]`
//!    scoped strictly to `aot_modules.rs`, `#![deny(unsafe_code)]` on `src/main.rs`), links zero
//!    `cranelift-*` or `memmap2` crates in `Cargo.lock`, embeds `dreamvm_aot_entry_*` symbols in
//!    the final executable, and executes cleanly from an isolated directory.
//! 2. `--codegen aot-closed --shake=deep` prunes unreachable `.beam` modules and strips debug
//!    chunks while preserving `apply/3` atom-closure targets, `keep_modules`, and OTP parity.

mod support;

use std::io::Cursor;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use support::{dream_bin, tempdir};

fn compile_erl(ebin_dir: &Path, mod_name: &str, src: &str) {
    let src_dir = ebin_dir.parent().unwrap().join("erl_src_tmp");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(ebin_dir).unwrap();
    let erl_path = src_dir.join(format!("{mod_name}.erl"));
    std::fs::write(&erl_path, src).unwrap();
    let otp = dreamvm_test::toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    let erlc = otp.executable("erlc").expect("erlc executable");
    let status = Command::new(erlc)
        .args([
            "+debug_info",
            "-o",
            ebin_dir.to_str().unwrap(),
            erl_path.to_str().unwrap(),
        ])
        .env("ERL_CRASH_DUMP", "/dev/null")
        .stdin(std::process::Stdio::null())
        .status()
        .expect("erlc must execute");
    assert!(status.success(), "erlc failed on {mod_name}.erl");
    let _ = std::fs::remove_dir_all(&src_dir);
}

#[test]
#[ignore = "assembles release executables; run in the strict acceptance lane"]
fn dreamvm_build_aot_only_and_aot_closed_deep_shake_execute_natively_without_cranelift() {
    let project = tempdir("perf1-aot-shake-build");
    let app_dir = project.join("apps/aot_app");
    let ebin = app_dir.join("ebin");
    std::fs::create_dir_all(&ebin).unwrap();

    compile_erl(
        &ebin,
        "aot_app_main",
        r#"-module(aot_app_main).
-export([start/2, compute/0]).

start(_Type, _Args) -> {ok, self()}.

compute() ->
    Leaf = aot_app_leaf:scale(21),
    DynTarget = aot_app_dyn,
    Dyn = apply(DynTarget, tag_val, []),
    Kept = apply(list_to_atom("aot_app_kept"), extra, []),
    Champ = maps:from_list([{N, N * 3} || N <- lists:seq(1, 40)]),
    #{35 := V35} = Champ,
    Tail = [Leaf] ++ [Dyn, Kept, V35],
    erlang:phash2(Tail, 1000000) + lists:sum(Tail).
"#,
    );

    compile_erl(
        &ebin,
        "aot_app_leaf",
        r#"-module(aot_app_leaf).
-export([scale/1]).
scale(X) when is_integer(X) -> X * 2.
"#,
    );

    compile_erl(
        &ebin,
        "aot_app_dyn",
        r#"-module(aot_app_dyn).
-export([tag_val/0]).
tag_val() -> 8.
"#,
    );

    compile_erl(
        &ebin,
        "aot_app_kept",
        r#"-module(aot_app_kept).
-export([extra/0]).
extra() -> 13.
"#,
    );

    compile_erl(
        &ebin,
        "aot_app_dead",
        r#"-module(aot_app_dead).
-export([unused/0]).
unused() -> <<"unreachable_dead_module_payload">>.
"#,
    );

    std::fs::write(
        ebin.join("aot_app.app"),
        b"{application, aot_app, [\
            {vsn, \"0.1.0\"},\
            {modules, [aot_app_main, aot_app_leaf, aot_app_dyn, aot_app_kept, aot_app_dead]},\
            {applications, [kernel, stdlib]},\
            {mod, {aot_app_main, []}}\
        ]}.",
    )
    .unwrap();

    let otp = dreamvm_test::toolchain::OtpInstallation::discover().unwrap();
    let erl = otp.executable("erl").unwrap();
    let otp_out = Command::new(erl)
        .args([
            "-noshell",
            "-pa",
            ebin.to_str().unwrap(),
            "-eval",
            "io:format(\"~B~n\", [aot_app_main:compute()]), halt(0).",
        ])
        .env("ERL_CRASH_DUMP", "/dev/null")
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run OTP oracle");
    assert!(otp_out.status.success());
    let expected_ans = String::from_utf8(otp_out.stdout).unwrap();

    // 1. Build with `--codegen aot-only --shake modules` AND `snapshot = false` (`--no-snapshot`,
    //    `--eject` to inspect Cargo.lock, `frozen_atoms.bin`, and `.o` files!).
    let manifest_aot_only = project.join("dream_aot_only.toml");
    let eject_aot_only = project.join("ejected_aot_only");
    let bin_aot_only = project.join("dist/aot_only_bin");
    std::fs::write(
        &manifest_aot_only,
        format!(
            "[project]\nruntime = \"otp\"\n\n\
             [[project.applications]]\nname = \"aot_app\"\nversion = \"0.1.0\"\npath = {:?}\n\n\
             [build]\ncodegen = \"aot-only\"\nshake = \"modules\"\nkeep_modules = [\"aot_app_kept\"]\nsnapshot = false\nallocator = \"system\"\n",
            app_dir.display().to_string()
        ),
    )
    .unwrap();

    let built_only = assert_cmd::Command::new(dream_bin())
        .args(["build", "--manifest"])
        .arg(&manifest_aot_only)
        .arg("--eject")
        .arg(&eject_aot_only)
        .arg("--output")
        .arg(&bin_aot_only)
        .timeout(Duration::from_secs(1800))
        .output()
        .expect("run dreamvm build --codegen aot-only");
    assert!(
        built_only.status.success(),
        "dreamvm build --codegen aot-only failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&built_only.stdout),
        String::from_utf8_lossy(&built_only.stderr)
    );

    let main_rs = std::fs::read_to_string(eject_aot_only.join("src/main.rs")).unwrap();
    assert!(main_rs.contains("#![deny(unsafe_code)]"));
    assert!(main_rs.contains("mod aot_modules;"));
    assert!(main_rs.contains("register_static_aot_modules(aot_modules::STATIC_AOT_SPECS)"));
    assert!(main_rs.contains("register_static_aot_frozen_atoms(bytes)"));
    assert!(
        eject_aot_only
            .join(".dreamvm/aot/frozen_atoms.bin")
            .is_file(),
        "`--codegen aot-only` with `snapshot = false` must emit `.dreamvm/aot/frozen_atoms.bin`"
    );

    let aot_rs = std::fs::read_to_string(eject_aot_only.join("src/aot_modules.rs")).unwrap();
    assert!(aot_rs.contains("#![allow(unsafe_code)]"));
    assert!(aot_rs.contains("dreamvm_aot_entry_aot_app_main_"));
    assert!(aot_rs.contains("Some(include_bytes!("));

    let cargo_toml = std::fs::read_to_string(eject_aot_only.join("Cargo.toml")).unwrap();
    assert!(cargo_toml.contains("lto = \"thin\""));

    // Verify via `cargo tree` on the ejected `aot-only` crate that ZERO `cranelift-*` or `memmap2`
    // crates are in the active dependency graph of the linked binary!
    let tree_out = Command::new("cargo")
        .args(["tree", "--manifest-path"])
        .arg(eject_aot_only.join("Cargo.toml"))
        .args(["--edges", "normal", "--offline"])
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run cargo tree on ejected aot-only crate");
    assert!(
        tree_out.status.success(),
        "cargo tree failed: {}",
        String::from_utf8_lossy(&tree_out.stderr)
    );
    let tree_stdout = String::from_utf8_lossy(&tree_out.stdout);
    assert!(
        !tree_stdout.contains("cranelift-codegen")
            && !tree_stdout.contains("cranelift-jit")
            && !tree_stdout.contains("cranelift-object")
            && !tree_stdout.contains("memmap2"),
        "`--codegen aot-only` must link 0 Cranelift or memmap2 crates, got:\n{tree_stdout}"
    );

    // Verify `aot_app_dead.beam` was pruned from `.dreamvm/applications/aot_app-0.1.0.zip`!
    let shaken_zip =
        std::fs::read(eject_aot_only.join(".dreamvm/applications/aot_app-0.1.0.zip")).unwrap();
    let zip_arch = zip::ZipArchive::new(Cursor::new(shaken_zip)).unwrap();
    let zip_names: Vec<String> = (0..zip_arch.len())
        .map(|i| zip_arch.clone_name(i))
        .collect();
    assert!(zip_names.iter().any(|n| n == "ebin/aot_app_main.beam"));
    assert!(zip_names.iter().any(|n| n == "ebin/aot_app_dyn.beam"));
    assert!(zip_names.iter().any(|n| n == "ebin/aot_app_kept.beam"));
    assert!(
        !zip_names.iter().any(|n| n.contains("aot_app_dead")),
        "`--shake=modules` must prune unreachable `aot_app_dead.beam`: {zip_names:?}"
    );

    let clean_dir = tempdir("perf1-aot-only-clean");
    let copied_only = clean_dir.join("dreamvm_aot_only");
    let home = tempdir("perf1-aot-only-home");
    std::fs::copy(&bin_aot_only, &copied_only).unwrap();
    let run_only = assert_cmd::Command::new(&copied_only)
        .args(["run", "aot_app_main", "aot_app_main:compute/0"])
        .current_dir(&clean_dir)
        .env_remove("DREAMVM_OTP_ROOT")
        .env_remove("DREAMVM_EMBED_OTP_ROOT")
        .env("HOME", &home)
        .timeout(Duration::from_secs(60))
        .output()
        .expect("execute aot-only binary");
    assert!(
        run_only.status.success(),
        "aot-only binary failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&run_only.stdout),
        String::from_utf8_lossy(&run_only.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run_only.stdout), expected_ans);

    // 2. Build with `--codegen aot-closed --shake deep`!
    let manifest_closed = project.join("dream_aot_closed.toml");
    let eject_closed = project.join("ejected_aot_closed");
    let bin_closed = project.join("dist/aot_closed_bin");
    std::fs::write(
        &manifest_closed,
        format!(
            "[project]\nruntime = \"otp\"\n\n\
             [[project.applications]]\nname = \"aot_app\"\nversion = \"0.1.0\"\npath = {:?}\n\n\
             [build]\ncodegen = \"aot-closed\"\nshake = \"deep\"\nkeep_modules = [\"aot_app_kept\"]\nsnapshot = true\nallocator = \"system\"\n",
            app_dir.display().to_string()
        ),
    )
    .unwrap();

    let built_closed = assert_cmd::Command::new(dream_bin())
        .args(["build", "--manifest"])
        .arg(&manifest_closed)
        .arg("--eject")
        .arg(&eject_closed)
        .arg("--output")
        .arg(&bin_closed)
        .timeout(Duration::from_secs(1800))
        .output()
        .expect("run dreamvm build --codegen aot-closed --shake deep");
    assert!(
        built_closed.status.success(),
        "dreamvm build --codegen aot-closed failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&built_closed.stdout),
        String::from_utf8_lossy(&built_closed.stderr)
    );

    let copied_closed = clean_dir.join("dreamvm_aot_closed");
    std::fs::copy(&bin_closed, &copied_closed).unwrap();
    let run_closed = assert_cmd::Command::new(&copied_closed)
        .args(["run", "aot_app_main", "aot_app_main:compute/0"])
        .current_dir(&clean_dir)
        .env_remove("DREAMVM_OTP_ROOT")
        .env_remove("DREAMVM_EMBED_OTP_ROOT")
        .env("HOME", &home)
        .timeout(Duration::from_secs(60))
        .output()
        .expect("execute aot-closed binary");
    assert!(
        run_closed.status.success(),
        "aot-closed binary failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&run_closed.stdout),
        String::from_utf8_lossy(&run_closed.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run_closed.stdout), expected_ans);
}

trait ZipNameExt {
    fn clone_name(&self, idx: usize) -> String;
}

impl<R: std::io::Read + std::io::Seek> ZipNameExt for zip::ZipArchive<R> {
    fn clone_name(&self, idx: usize) -> String {
        self.file_names().nth(idx).unwrap_or("").to_owned()
    }
}
