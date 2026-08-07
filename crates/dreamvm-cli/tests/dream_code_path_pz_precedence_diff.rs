//! Differential test: `-pa`/`-pz` code-path precedence vs the kernel/stdlib
//! boot ebins, matched byte-for-byte against the `mise`-pinned OTP 29.0.5.
//!
//! ## The divergence this locks down
//!
//! `dreamvm erl -pz <dir>` consulted the appended `-pz` directories AHEAD of
//! its embedded kernel/stdlib ebins. A `-pz` dir holding a stub `global.beam`
//! therefore shadowed the real `kernel` `global`, and kernel boot died `undef`
//! on `global:start_link/0` (the `global_name_server` child of the kernel
//! supervisor). OTP keeps `-pz` strictly LAST: `code:get_path()` is
//! `[-pa dirs] ++ [kernel/stdlib boot ebins, lib ebins, "."] ++ [-pz dirs]`
//! (`lib/kernel/src/code_server.erl::add_pa_pz/3`, 608-616; `init.erl::
//! make_path/4`, 1417-1418, `Pa ++ Path ++ Pz`), so a `-pz` dir can never
//! shadow a kernel module. `-pa` is prepended and DOES win by path position
//! (`code:which/1` resolves to the `-pa` copy).
//!
//! Two root causes, both fixed:
//!   1. The CLI appended the discovered/embedded OTP ebins to the code path
//!      AFTER `-pz` instead of before it.
//!   2. `CodePath::add_pathz` moved an already-present dir to the tail on
//!      de-dup (OTP's `do_add(last, ...)` keeps it in place), so the boot
//!      script's `{path,...}` re-add of the kernel ebin jumped it behind the
//!      `-pz` dir already on the tail.
//!
//! ## Live OTP is the oracle
//!
//! Expected output is taken live from the `mise`-pinned OTP 29.0.5; DREAM must
//! match byte-for-byte. Skips (does not fail) when the pinned OTP is absent.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The `mise`-pinned OTP install root. `None` when not installed (CI without
/// `mise install` skips rather than fails).
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.5");
    root.is_dir().then_some(root)
}

fn otp_bin(otp_root: &Path, name: &str) -> PathBuf {
    otp_root.join("bin").join(name)
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

/// Compile a stub `<module>.beam` into `dir` via the pinned `erlc`. The stub
/// body is irrelevant -- these tests only exercise code-PATH resolution, and a
/// `code:which/1` lookup never loads the module.
fn compile_stub(otp_root: &Path, dir: &Path, module: &str) {
    let src = dir.join(format!("{module}.erl"));
    std::fs::write(
        &src,
        format!("-module({module}).\n-export([stub/0]).\nstub() -> stub.\n"),
    )
    .expect("write stub source");
    let out = Command::new(otp_bin(otp_root, "erlc"))
        .current_dir(dir)
        .arg(format!("{module}.erl"))
        .output()
        .expect("spawn erlc");
    assert!(
        out.status.success(),
        "erlc {module} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        dir.join(format!("{module}.beam")).is_file(),
        "no {module}.beam"
    );
}

/// Run OTP `erl <flags...> -noshell -eval <eval> `, returning stdout.
fn otp_erl(otp_root: &Path, flags: &[&str], eval: &str) -> String {
    let mut args: Vec<String> = flags.iter().map(|s| s.to_string()).collect();
    args.extend(["-noshell".into(), "-eval".into(), eval.into()]);
    let out = Command::new(otp_bin(otp_root, "erl"))
        .args(&args)
        .stdin(Stdio::null())
        .output()
        .expect("spawn erl oracle");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Run `dreamvm erl <flags...> -noshell -eval <eval>`, returning (stdout, exit).
fn dream_erl(flags: &[&str], eval: &str) -> (String, i32) {
    let mut args: Vec<String> = vec!["erl".into()];
    args.extend(flags.iter().map(|s| s.to_string()));
    args.extend(["-noshell".into(), "-eval".into(), eval.into()]);
    let out = Command::new(dream_bin())
        .args(&args)
        .stdin(Stdio::null())
        .env("RUST_LOG", "off")
        .env("DREAM_LOG", "off")
        .output()
        .expect("spawn dreamvm erl");
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        out.status.code().unwrap_or(-1),
    )
}

/// A `-pz` directory holding a stub `global.beam` must NOT shadow the real
/// `kernel` `global`: the node boots clean and `global` is the working
/// kernel gen_server, exactly as under OTP.
#[test]
fn pz_dir_does_not_shadow_kernel_global() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: pz_dir_does_not_shadow_kernel_global requires mise OTP 29.0.5");
        return;
    };
    let dir = tempfile::tempdir().expect("temp dir");
    compile_stub(&otp_root, dir.path(), "global");
    let pz = dir.path().to_str().unwrap();

    // `global:registered_names()` is `[]` on a fresh node ONLY if the real
    // kernel `global` gen_server booted; the stub `global` has no such export
    // and would have wedged kernel boot. `which_from_pz` proves the resolved
    // `global.beam` is not the shadowing `-pz` dir.
    let eval = format!(
        "io:format(\"names=~p~n\",[global:registered_names()]), \
         io:format(\"which_from_pz=~p~n\",\
           [string:find(code:which(global),\"{pz}\") =/= nomatch]), \
         halt(0).",
    );

    let otp = otp_erl(&otp_root, &["-pz", pz], &eval);
    let (dream, exit) = dream_erl(&["-pz", pz], &eval);

    assert_eq!(
        exit, 0,
        "`dreamvm erl -pz <global-stub>` must boot clean (was: kernel `undef` on \
         global:start_link/0). stdout:\n{dream}"
    );
    assert_eq!(
        dream, otp,
        "`dreamvm erl -pz <global-stub>` diverged from OTP 29.0.5: a `-pz` dir must \
         not shadow the kernel `global` module.\nDREAM:\n{dream}\n--- OTP:\n{otp}"
    );
    assert!(
        otp.contains("names=[]") && otp.contains("which_from_pz=false"),
        "oracle sanity failed (unexpected OTP output):\n{otp}"
    );
}

/// The symmetric positive: a `-pa` directory holding a stub for an OTP module
/// DOES win by path position -- `code:which/1` resolves to the `-pa` copy,
/// byte-identically to OTP. Uses `dict` (a pure-stdlib module not loaded during
/// kernel/stdlib boot) so shadowing it does not perturb the boot sequence;
/// `code:which/1` resolves the path without loading the stub.
#[test]
fn pa_dir_shadows_otp_module_matching_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: pa_dir_shadows_otp_module_matching_otp requires mise OTP 29.0.5");
        return;
    };
    let dir = tempfile::tempdir().expect("temp dir");
    compile_stub(&otp_root, dir.path(), "dict");
    let pa = dir.path().to_str().unwrap();
    // The `-pa` dir is a real on-disk path in BOTH runs, so `code:which/1`
    // yields an identical absolute path when `-pa` wins.
    let expected = dir.path().join("dict.beam");

    let eval = "io:format(\"~s~n\",[code:which(dict)]), halt(0).";
    let otp = otp_erl(&otp_root, &["-pa", pa], eval);
    let (dream, exit) = dream_erl(&["-pa", pa], eval);

    assert_eq!(
        exit, 0,
        "`dreamvm erl -pa <dict-stub>` must boot clean:\n{dream}"
    );
    assert_eq!(
        dream.trim(),
        expected.to_str().unwrap(),
        "`dreamvm erl -pa <dict-stub>`: `code:which(dict)` must resolve to the `-pa` \
         copy (path-position shadow wins).\nDREAM:\n{dream}"
    );
    assert_eq!(
        dream, otp,
        "`-pa` shadow diverged from OTP 29.0.5.\nDREAM:\n{dream}\n--- OTP:\n{otp}"
    );
}
