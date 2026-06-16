//! End-to-end differential test for `dream escript` (CB-2): run real escripts
//! of all three script kinds and prove DREAM's stdout + exit code match OTP-29's
//! own `escript`.
//!
//! This is the CB-2 DoD (`docs/design/compat-binary-tree.md`): `dream escript
//! <file>` runs an escript without a system OTP emulator -- consuming OTP's own
//! `escript.beam` on DREAM's VM (ADR 0012). The launcher
//! (`main.rs::escript_erl_flags`) assembles `-noshell -boot no_dot_erlang
//! [%%!-row args] -run escript start -extra <script> <args>` (mirroring
//! `erts/etc/common/escript.c::main` + `append_shebang_args`) and runs it
//! through `run_as_erl`.
//!
//! ## The three (here four) script kinds under test
//!
//! `escript.erl::parse_file/2` classifies a script as one of:
//!   - **source**: an Erlang-source `main/1` (default mode `interpret`, via
//!     `erl_eval`); shebang + optional `%%!` row + Erlang forms.
//!   - **beam**: a precompiled `.beam` with a shebang header
//!     (`escript:create/2` `{beam, Bin}`), loaded via `code:load_binary/3`.
//!   - **archive**: a ZIP after the header (`escript:create/2` `{archive, ...}`),
//!     loaded via `erl_prim_loader:set_primary_archive/4`. The main module is
//!     the script basename, OR an explicit `-escript main <Module>` on the
//!     `%%!` row (read back via `init:get_argument(escript)`). Both archive
//!     sub-forms are exercised.
//!
//! ## Why differential, not golden
//!
//! Exit codes and stdout are the escript contract; we assert DREAM produces the
//! *same* bytes + exit code as OTP-29's `escript` on the same script, rather
//! than a hard-coded golden, so the test tracks OTP behaviour if it shifts.
//! `RUST_LOG=off` + the launcher's quiet-mode keep DREAM's stdout free of any
//! `dreamvm daemon:` progress lines (the CB-2 stdout-contract fix).

use std::path::{Path, PathBuf};
use std::process::Command;

/// The `mise`-pinned OTP install root. `None` when not installed (CI without
/// `mise install` skips rather than fails).
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_bin(otp_root: &Path, name: &str) -> PathBuf {
    otp_root.join("bin").join(name)
}

/// The DREAM binary under test, invoked as the `escript` subcommand.
fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm-cli missing: {bin:?}");
    bin
}

/// (stdout, exit_code) for a command. A signal-killed process reports code -1.
struct Run {
    stdout: String,
    code: i32,
}

fn run_otp_escript(otp_root: &Path, script: &Path, args: &[&str]) -> Run {
    let out = Command::new(otp_bin(otp_root, "escript"))
        .arg(script)
        .args(args)
        .output()
        .expect("spawn OTP escript");
    Run {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        code: out.status.code().unwrap_or(-1),
    }
}

fn run_dream_escript(otp_root: &Path, script: &Path, args: &[&str]) -> Run {
    let out = Command::new(dream_bin())
        .arg("escript")
        .arg(script)
        .args(args)
        // DREAM consumes OTP's escript.beam from the install tree.
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dream escript");
    Run {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        code: out.status.code().unwrap_or(-1),
    }
}

/// Assert DREAM and OTP agree on stdout + exit code for `script args`.
fn assert_escript_matches(otp_root: &Path, label: &str, script: &Path, args: &[&str]) {
    let otp = run_otp_escript(otp_root, script, args);
    let dream = run_dream_escript(otp_root, script, args);
    assert_eq!(
        dream.stdout, otp.stdout,
        "[{label}] stdout diverged: dream={:?} otp={:?}\n\
         (DREAM stdout must carry ONLY the script's output -- no `dreamvm daemon:` lines)",
        dream.stdout, otp.stdout
    );
    assert_eq!(
        dream.code, otp.code,
        "[{label}] exit code diverged: dream={} otp={} \
         (escript's halt/N code must propagate; first-writer-wins on the halt drain)",
        dream.code, otp.code
    );
}

fn tempdir() -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!("dream-escript-test-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&p).expect("create tempdir");
    p
}

/// Build a precompiled-`.beam` escript and an archive escript from a compiled
/// module, using OTP's own `escript:create/2`. Returns the OTP root + tempdir
/// so callers can run the fixtures through both VMs.
fn make_module_beam(otp_root: &Path, dir: &Path, module: &str, src: &str) -> PathBuf {
    let erl = dir.join(format!("{module}.erl"));
    std::fs::write(&erl, src).expect("write module source");
    let status = Command::new(otp_bin(otp_root, "erlc"))
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn OTP erlc");
    assert!(status.success(), "OTP erlc failed for {module}");
    let beam = dir.join(format!("{module}.beam"));
    assert!(beam.is_file(), "OTP erlc did not write {beam:?}");
    beam
}

/// Drive OTP `erl` to run `escript:create/2` with the given option term, then
/// `chmod +x` the result. `create_opts` is an Erlang term string referencing
/// `B` (the module beam binary, bound for the eval) and the output `Out` path.
fn create_escript(otp_root: &Path, beam: &Path, out: &Path, create_opts: &str) {
    let expr = format!(
        "{{ok,B}}=file:read_file(\"{beam}\"), \
         ok=escript:create(\"{out}\", {opts}), \
         ok=file:change_mode(\"{out}\", 8#755), halt(0).",
        beam = beam.display(),
        out = out.display(),
        opts = create_opts,
    );
    let status = Command::new(otp_bin(otp_root, "erl"))
        .arg("-noshell")
        .arg("-eval")
        .arg(&expr)
        .status()
        .expect("spawn OTP erl for escript:create");
    assert!(status.success(), "escript:create failed: {create_opts}");
    assert!(out.is_file(), "escript:create did not write {out:?}");
}

/// (a) A plain source escript (`main/1` in shebang Erlang source). This hits the
/// runtime-interpret path (`escript:interpret/4` via `erl_eval`).
#[test]
fn dream_escript_runs_source_script_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_escript_runs_source_script_like_otp requires mise OTP 29.0.1");
        return;
    };
    let dir = tempdir();
    let script = dir.join("hello.escript");
    std::fs::write(
        &script,
        "#!/usr/bin/env escript\n\
         %% CB-2 source-mode probe\n\
         main(Args) ->\n\
         \x20\x20\x20\x20Sum = lists:sum([1,2,3,4,5]),\n\
         \x20\x20\x20\x20io:format(\"hello args=~p sum=~p~n\", [Args, Sum]),\n\
         \x20\x20\x20\x20halt(7).\n",
    )
    .expect("write source escript");
    assert_escript_matches(&otp_root, "source", &script, &["alpha", "beta"]);
}

/// `erlang:halt/N` inside the script must stop it and propagate the code:
/// first-writer-wins on the halt drain means a `halt(7)` is not clobbered by
/// escript's trailing `halt(0)` in `escript:run/2`.
#[test]
fn dream_escript_propagates_halt_exit_code_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_escript_propagates_halt_exit_code_like_otp requires mise OTP 29.0.1"
        );
        return;
    };
    let dir = tempdir();
    let script = dir.join("halt.escript");
    std::fs::write(
        &script,
        "#!/usr/bin/env escript\n\
         main(_) -> io:format(\"before~n\"), halt(7).\n",
    )
    .expect("write halt escript");
    let otp = run_otp_escript(&otp_root, &script, &[]);
    let dream = run_dream_escript(&otp_root, &script, &[]);
    assert_eq!(otp.code, 7, "sanity: OTP escript halt(7) exits 7");
    assert_eq!(
        dream.code, otp.code,
        "halt(7) exit code must match OTP (got dream={})",
        dream.code
    );
}

/// `erlang:halt/N` inside a script stops the calling process at the halt site.
/// Code after the halt must not emit extra stdout.
#[test]
fn dream_escript_halt_stops_before_later_output_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_escript_halt_stops_before_later_output_like_otp requires mise OTP 29.0.1"
        );
        return;
    };
    let dir = tempdir();
    let script = dir.join("halt_at_site.escript");
    std::fs::write(
        &script,
        "#!/usr/bin/env escript\n\
         main(_) ->\n\
         \x20\x20\x20\x20io:format(\"before~n\"),\n\
         \x20\x20\x20\x20halt(7),\n\
         \x20\x20\x20\x20io:format(\"after~n\").\n",
    )
    .expect("write halt-at-site escript");
    assert_escript_matches(&otp_root, "halt-at-site", &script, &[]);
}

/// (b) A precompiled-`.beam` escript (`escript:create/2` `{beam, Bin}`),
/// loaded via `code:load_binary/3`.
#[test]
fn dream_escript_runs_beam_script_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_escript_runs_beam_script_like_otp requires mise OTP 29.0.1");
        return;
    };
    let dir = tempdir();
    let beam = make_module_beam(
        &otp_root,
        &dir,
        "hello_beam_src",
        "-module(hello_beam_src).\n-export([main/1]).\n\
         main(Args) -> io:format(\"beam args=~p~n\", [Args]), halt(9).\n",
    );
    let script = dir.join("hello_beam.escript");
    create_escript(&otp_root, &beam, &script, "[shebang, {beam, B}]");
    assert_escript_matches(&otp_root, "beam", &script, &["x", "y"]);
}

/// (c) An archive escript with the main module named after the script basename
/// (the default `parse_archive` fallback). Exercises
/// `erl_prim_loader:set_primary_archive/4` + the primary-archive ROOT module
/// resolution (CB-2 `CodePath` Case 4 -- a flat `escript:create/2` archive puts
/// the `.beam` at the ZIP root, not under `<app>/ebin/`).
#[test]
fn dream_escript_runs_archive_script_basename_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_escript_runs_archive_script_basename_like_otp requires mise OTP 29.0.1"
        );
        return;
    };
    let dir = tempdir();
    // The escript basename (no extension) must equal the module name for the
    // fallback path, so name the script `arch` and the module `arch`.
    let beam = make_module_beam(
        &otp_root,
        &dir,
        "arch",
        "-module(arch).\n-export([main/1]).\n\
         main(Args) -> io:format(\"arch args=~p~n\", [Args]), halt(3).\n",
    );
    let script = dir.join("arch");
    create_escript(
        &otp_root,
        &beam,
        &script,
        "[shebang, {archive, [{\"arch.beam\", B}], []}]",
    );
    assert_escript_matches(&otp_root, "archive-basename", &script, &["z"]);
}

/// (c') An archive escript whose main module differs from the script basename,
/// named via `-escript main <Module>` on the `%%!` row. Exercises the
/// shebang-arg splice (`escript_erl_flags` -> `parse_shebang_args`, reading the
/// `%%!` row from the *binary* archive header) -> `init:get_argument(escript)`
/// -> `escript.erl::parse_archive/2`'s `{ok, [["main", M]]}` branch.
#[test]
fn dream_escript_runs_archive_script_escript_main_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_escript_runs_archive_script_escript_main_like_otp requires mise OTP 29.0.1"
        );
        return;
    };
    let dir = tempdir();
    let beam = make_module_beam(
        &otp_root,
        &dir,
        "real_main",
        "-module(real_main).\n-export([main/1]).\n\
         main(Args) -> io:format(\"realmain args=~p~n\", [Args]), halt(5).\n",
    );
    let script = dir.join("named.escript");
    create_escript(
        &otp_root,
        &beam,
        &script,
        "[shebang, {emu_args, \"-escript main real_main\"}, \
         {archive, [{\"real_main.beam\", B}], []}]",
    );
    assert_escript_matches(&otp_root, "archive-escript-main", &script, &["p", "q"]);
}

/// `escript:script_name/0` resolves to the script path (the `-extra` head),
/// matching OTP. Confirms the plain-argument wiring the escript runtime reads.
#[test]
fn dream_escript_script_name_resolves_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_escript_script_name_resolves_like_otp requires mise OTP 29.0.1");
        return;
    };
    let dir = tempdir();
    let script = dir.join("sn.escript");
    std::fs::write(
        &script,
        "#!/usr/bin/env escript\n\
         main(_) -> io:format(\"name=~s~n\", [escript:script_name()]), halt(0).\n",
    )
    .expect("write script_name escript");
    // Both VMs see the same absolute path, so stdout should be byte-identical.
    assert_escript_matches(&otp_root, "script_name", &script, &[]);
}
