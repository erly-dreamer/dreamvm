//! End-to-end differential test for `dreamvm escript`: run real escripts
//! of all three script kinds and prove DREAM's stdout + exit code match OTP-29's
//! own `escript`.
//!
//! `dreamvm escript <file>` runs an escript without a system OTP emulator,
//! consuming OTP's own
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

mod support;

use support::TempDir;

use std::path::{Path, PathBuf};
use std::process::Command;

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

/// The DREAM binary under test, invoked as the `escript` subcommand.
fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

/// Captured output and exit code. A signal-killed process reports code -1.
struct Run {
    stdout: String,
    stderr: String,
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
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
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
        .expect("spawn dreamvm escript");
    Run {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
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
         (DREAM stdout must carry ONLY the script's output -- no `dreamvm daemon:` lines)\n\
         dream exit={} stderr={:?}; otp exit={} stderr={:?}",
        dream.stdout, otp.stdout, dream.code, dream.stderr, otp.code, otp.stderr
    );
    assert_eq!(
        dream.code, otp.code,
        "[{label}] exit code diverged: dream={} otp={} \
         (escript's halt/N code must propagate; first-writer-wins on the halt drain)",
        dream.code, otp.code
    );
}

fn tempdir() -> TempDir {
    support::tempdir("escript-test")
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
/// default source-compilation path (`compile:forms` followed by module loading).
#[test]
fn dream_escript_runs_source_script_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_escript_runs_source_script_like_otp requires mise OTP 29.0.5");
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
            "skip: dream_escript_propagates_halt_exit_code_like_otp requires mise OTP 29.0.5"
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
            "skip: dream_escript_halt_stops_before_later_output_like_otp requires mise OTP 29.0.5"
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

/// `erlang:halt/N` reached as a captured external fun (`fun erlang:halt/1`)
/// handed to a native higher-order BIF (`lists:foreach`) must behave exactly
/// like a direct `halt/N` call: the buffered io before it flushes, code after
/// the HO-BIF call does not emit, and the exit code propagates.
///
/// This exercises the `apply_fun_inner` external-fun arm, which routes the
/// dispatched `erlang:halt` through the same runtime-BIF intercept + scheduler
/// halt-drain the direct `op_call_ext` path uses (`maybe_arm_halt_drain` arms
/// the drain and sets `halt_caller`; the HO BIF then observes
/// `apply_fun_requested_halt` and bails). Nothing else in the tree covers a
/// captured `fun erlang:halt/N` driven by a native HO BIF, and the wiring
/// (halt_caller propagation back up through the HO-BIF driver) is subtle
/// enough to warrant a pin. Verified live against OTP 29.0.5: flush + suppress
/// + exit-code all match.
#[test]
fn dream_halt_via_higher_order_fun_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_halt_via_higher_order_fun_matches_otp requires mise OTP 29.0.5");
        return;
    };
    let dir = tempdir();
    let script = dir.join("halt_via_ho_fun.escript");
    std::fs::write(
        &script,
        "#!/usr/bin/env escript\n\
         %%! -noshell\n\
         main(_) ->\n\
         \x20\x20\x20\x20io:format(\"before-~w~n\", [42]),\n\
         \x20\x20\x20\x20lists:foreach(fun erlang:halt/1, [7]),\n\
         \x20\x20\x20\x20io:format(\"after~n\").\n",
    )
    .expect("write halt-via-ho-fun escript");
    assert_escript_matches(&otp_root, "halt-via-ho-fun", &script, &[]);
}

/// (b) A precompiled-`.beam` escript (`escript:create/2` `{beam, Bin}`),
/// loaded via `code:load_binary/3`.
#[test]
fn dream_escript_runs_beam_script_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_escript_runs_beam_script_like_otp requires mise OTP 29.0.5");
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
            "skip: dream_escript_runs_archive_script_basename_like_otp requires mise OTP 29.0.5"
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
            "skip: dream_escript_runs_archive_script_escript_main_like_otp requires mise OTP 29.0.5"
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
        eprintln!("skip: dream_escript_script_name_resolves_like_otp requires mise OTP 29.0.5");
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

/// The escript/boot ROOT process reports `process_info(self(), initial_call) =
/// {erlang, apply, 2}`, matching OTP.
///
/// OTP starts the escript `main/1` entry through `erlang:apply/2`, so the root
/// process's `initial_call` is `{erlang, apply, 2}` (what recon / observer_cli /
/// the shell's `i()` surface). DREAM dispatches its boot driver directly via
/// `Scheduler::spawn`, which left `initial_call` unset -> reported as
/// `undefined`, diverging from OTP. The boot executor now pre-seeds
/// `{erlang, apply, 2}` on the root process.
///
/// Differential, not golden: assert DREAM's stdout matches OTP's own escript
/// for the same probe, so the test tracks OTP if it shifts. A regression (the
/// unset `initial_call`) makes DREAM print `{initial_call,undefined}` where OTP
/// prints `{initial_call,{erlang,apply,2}}`, reds the byte diff.
#[test]
fn dream_escript_root_initial_call_is_erlang_apply_2_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_escript_root_initial_call_is_erlang_apply_2_like_otp \
             requires mise OTP 29.0.5"
        );
        return;
    };
    let dir = tempdir();
    let script = dir.join("initial_call.escript");
    std::fs::write(
        &script,
        "#!/usr/bin/env escript\n\
         main(_) ->\n\
         \x20   io:format(\"ic=~p~n\", [erlang:process_info(self(), initial_call)]),\n\
         \x20   halt(0).\n",
    )
    .expect("write initial_call escript");
    assert_escript_matches(&otp_root, "root-initial-call", &script, &[]);
}

/// A stacktrace raised from the interpreted `main/1` carries the script's
/// `{file, _}` slot VERBATIM -- the absolute path the script was launched with,
/// directory component intact -- matching OTP.
///
/// erl_eval-interpreted escript `main/1` runs as an OTP-bytecode interpreter
/// over the parsed forms; the form annotations name a `LineFile::Named` entry
/// whose fname literal is the full script path. OTP emits that literal verbatim
/// (`erts_build_mfa_item`, `utils.c:3435`), so a `try ... catch _:_:St`
/// captures `St`'s head frame with `{file, "/abs/path/raise.escript"}`.
///
/// Regression guard: DREAM's IR lowering used to basename EVERY frame file
/// (`file_basename`), collapsing the absolute script path to its basename
/// (`raise.escript`) and diverging from OTP. The fix (`resolve_frame_file`)
/// keeps `LineFile::Named` literals verbatim and only collapses the module's
/// own `LineFile::Source` entry to `<module>.erl`. The tempdir is absolute, so
/// a basename-stripping regression makes DREAM's stdout drop the directory and
/// this differential check reds.
#[test]
fn dream_escript_stacktrace_file_is_verbatim_absolute_path_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_escript_stacktrace_file_is_verbatim_absolute_path_like_otp \
             requires mise OTP 29.0.5"
        );
        return;
    };
    let dir = tempdir();
    let script = dir.join("raise.escript");
    // Raise from `main/1`, catch with a 3-arg class:reason:stacktrace clause,
    // and print the head frame's `{file, _}` value. That frame is the
    // interpreted `main` fun -- its file annotation is the script path.
    std::fs::write(
        &script,
        "#!/usr/bin/env escript\n\
         main(_) ->\n\
         \x20   St = try erlang:error(boom) catch error:boom:T -> T end,\n\
         \x20   [{_, _, _, Loc} | _] = St,\n\
         \x20   io:format(\"file=~p~n\", [proplists:get_value(file, Loc)]),\n\
         \x20   halt(0).\n",
    )
    .expect("write raise escript");
    // The script lives at an absolute tempdir path; OTP reports that full path
    // in the frame, so DREAM's stdout must carry the same directory-qualified
    // string byte-for-byte.
    assert_escript_matches(&otp_root, "stacktrace-file", &script, &[]);
}

/// Boot-tail fidelity: a stacktrace caught in an escript `main/1` bottoms out
/// in OTP's preloaded `init` boot chain -- `{init,start_it,1,[]}`,
/// `{init,start_em,1,[]}`, `{init,do_boot,3,[]}` -- NOT in DREAM's internal
/// boot driver.
///
/// `dreamvm escript` walks the boot script through `dreamvm_boot_driver`
/// (DREAM's analogue of `init:do_boot/3 -> start_em/1 -> start_it/1`), so an
/// untreated trace leaked `{dreamvm_boot_driver,handle_apply,3,_}` /
/// `{dreamvm_boot_driver,eval_script,1,_}` where C BEAM shows the `init` chain
/// (`erts/preloaded/src/init.erl`). The `escript,run,2` / `escript,start,1`
/// frames above the tail already matched; only the boot tail differed.
///
/// The escript module name is per-run (`<base>__escript__<digits>`), so the
/// in-script `norm/1` collapses the user `main/1` frame to `'SCRIPT'` and
/// drops every `Loc`; the diff then pins the module/fun/arity chain --
/// including the `init` tail -- byte-for-byte against OTP's own escript.
#[test]
fn dream_escript_boot_tail_stacktrace_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_escript_boot_tail_stacktrace_matches_otp requires mise OTP 29.0.5");
        return;
    };
    let dir = tempdir();
    let script = dir.join("boot_tail.escript");
    std::fs::write(
        &script,
        "#!/usr/bin/env escript\n\
         main(_) ->\n\
         \x20   St = try erlang:error(boom) catch error:boom:T -> T end,\n\
         \x20   io:format(\"~p~n\", [[norm(F) || F <- St]]),\n\
         \x20   halt(0).\n\
         norm({_M, main, 1, _}) -> {'SCRIPT', main, 1};\n\
         norm({M, F, A, _}) -> {M, F, A}.\n",
    )
    .expect("write boot_tail escript");
    assert_escript_matches(&otp_root, "boot-tail", &script, &[]);
}

/// Regression: the interactive-boot + crypto:start surface.
///
/// This pins the lane that re-applied `init:get_argument(mode) -> error`
/// (interactive default, not embedded) on top of the `erl_prim_loader`
/// interactive-boot fix. Two things must both hold, and they are coupled:
///
/// 1. **Interactive in-process kernel boot must succeed.** A `dreamvm escript`
///    boots the kernel through `BootExecutor::run`; on the interactive
///    `code_server:init/3` path that walks
///    `create_namedb -> insert_dir -> absname -> erl_prim_loader:get_cwd/0 ->
///    get_loader_config/0`. `get_loader_config/0` is
///    `persistent_term:get(erl_prim_loader)`, which `badarg`s unless the loader
///    config was seeded ahead of the script (the C emulator's
///    `erl_prim_loader:start_efile/1` does `set_loader_config({efile,
///    undefined})`). `BootExecutor::run` now seeds it. If that seed regresses,
///    the escript never produces any output -- the boot crashes with the
///    `erl_prim_loader` `badarg` -- and stdout diverges from OTP.
///
/// 2. **Starting crypto must commit.** `crypto:on_load/0` branches
///    `{code:get_mode(), application:load(crypto)}` and RAISES the
///    "embedded mode" error on `{embedded, ok}`. The `init:get_argument(mode)
///    -> error` default makes `code:get_mode()` report `interactive`, so the
///    first autoloaded `crypto:*` call (here `application:start(crypto)`, the
///    form `crypto:start/0` wraps) commits its on_load instead of surfacing a
///    spurious `undef`.
///
/// Asserted differentially against OTP's own escript -- the oracle for the
/// exact result lines (`crypto_start=ok`, `code_get_mode=interactive`,
/// `init_mode=error`, `crypto_stop=ok` on OTP 29.0.5).
#[test]
fn dream_escript_interactive_boot_and_crypto_start_match_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_escript_interactive_boot_and_crypto_start_match_otp \
             requires mise OTP 29.0.5"
        );
        return;
    };
    let dir = tempdir();
    let script = dir.join("crypto_boot.escript");
    // `crypto:start/0` + `crypto:stop/0` emit a deprecation warning and a
    // timestamped `=INFO REPORT=` (the `application: crypto exited: stopped`
    // line) that both VMs print but whose wall-clock differs run to run, so a
    // raw byte diff is non-deterministic. We instead pin the four load-bearing
    // `key=value` RESULT lines (each prefixed `RES:` so they are trivially
    // siftable from the surrounding warning/report noise) and diff only those.
    // Those lines ARE the lane contract: crypto:start ok, interactive mode,
    // init:get_argument(mode) = error, crypto:stop ok.
    std::fs::write(
        &script,
        "#!/usr/bin/env escript\n\
         main(_) ->\n\
         \x20   io:format(\"RES:crypto_start=~p~n\", [application:start(crypto)]),\n\
         \x20   io:format(\"RES:code_get_mode=~p~n\", [code:get_mode()]),\n\
         \x20   io:format(\"RES:init_mode=~p~n\", [init:get_argument(mode)]),\n\
         \x20   io:format(\"RES:crypto_stop=~p~n\", [application:stop(crypto)]),\n\
         \x20   halt(0).\n",
    )
    .expect("write crypto_boot escript");

    let result_lines = |run: &Run| -> Vec<String> {
        run.stdout
            .lines()
            .filter(|l| l.starts_with("RES:"))
            .map(str::to_owned)
            .collect()
    };
    let otp = run_otp_escript(&otp_root, &script, &[]);
    let dream = run_dream_escript(&otp_root, &script, &[]);
    let otp_lines = result_lines(&otp);
    let dream_lines = result_lines(&dream);

    // OTP is the oracle: it must produce all four result lines, and DREAM must
    // match them exactly. (If DREAM's interactive boot crashed on the
    // `erl_prim_loader` badarg, it would produce NO result lines and this would
    // red on the empty-vs-four mismatch.)
    assert_eq!(
        otp_lines,
        vec![
            "RES:crypto_start=ok".to_string(),
            "RES:code_get_mode=interactive".to_string(),
            "RES:init_mode=error".to_string(),
            "RES:crypto_stop=ok".to_string(),
        ],
        "OTP 29.0.5 oracle drifted -- regenerate the expected result lines"
    );
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM interactive-boot + crypto surface diverged from OTP:\n\
         dream={dream_lines:?}\notp={otp_lines:?}\n\
         (empty dream lines => interactive kernel boot crashed on the \
         erl_prim_loader get_loader_config badarg)"
    );
    assert_eq!(
        dream.code, otp.code,
        "exit code diverged: dream={} otp={}",
        dream.code, otp.code
    );
}

/// `erlang:function_exported/3` must flip `false` once a module is deleted, and
/// flip back `true` when it is reloaded -- matching OTP, which reflects the
/// CURRENT export set (verified against OTP 29.0.5: the answer goes `false` on
/// `code:delete`, before any `code:purge`).
///
/// DREAM populates a per-Scheduler export registry at module-load time so
/// `function_exported/3` can answer without reaching the dispatch table
/// (`dreamvm-bif-erlang::ExportRegistry`). That registry had a registration path
/// but NO removal path, so a deleted module's exports survived: DREAM reported
/// `function_exported(M, F, A) = true` for code that `code:delete` had removed,
/// where OTP reports `false`. `ModuleRegistry::remove` (the `code:delete`
/// slot-end seam that already despliches the dispatch table) now unregisters the
/// module's exports in lockstep.
///
/// Three cases, one probe:
///   - `a_after_delete` flips `true -> false` on delete (the headline fix).
///   - `b_after_a_delete` stays `true`: a same-named `helper/1` export in a
///     SIBLING module is untouched (the registry keys on the module atom, so
///     removal is module-scoped, not `{F, A}`-scoped).
///   - `a_after_reload` flips back `true`: a reload re-asserts the exports.
///
/// Differential against OTP's own escript: the pre-fix DREAM binary prints
/// `RES:a_after_delete=true` where OTP prints `RES:a_after_delete=false`, so the
/// byte diff reds before the fix and greens after.
#[test]
fn dream_function_exported_flips_false_on_delete_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_function_exported_flips_false_on_delete_like_otp requires mise OTP 29.0.5"
        );
        return;
    };
    let dir = tempdir();
    // Two modules in a shared code dir, each exporting the SAME `helper/1`, so
    // the probe can prove deleting one does not drop the other's export.
    let code = dir.join("code");
    std::fs::create_dir_all(&code).expect("create code dir");
    make_module_beam(
        &otp_root,
        &code,
        "fe_a",
        "-module(fe_a).\n-export([helper/1]).\nhelper(X) -> X.\n",
    );
    make_module_beam(
        &otp_root,
        &code,
        "fe_b",
        "-module(fe_b).\n-export([helper/1]).\nhelper(X) -> X.\n",
    );

    // The probe runs from the escript main module (a DIFFERENT module), so
    // deleting `fe_a` never severs a live frame and no purge/kill is involved.
    // `fe_a:helper/1` after the delete auto-reloads `fe_a` off the code path,
    // which must re-register its exports.
    let script = dir.join("fexp_delete.escript");
    std::fs::write(
        &script,
        "#!/usr/bin/env escript\n\
         main([Dir]) ->\n\
         \x20\x20true = code:add_patha(Dir),\n\
         \x20\x20{module, fe_a} = code:ensure_loaded(fe_a),\n\
         \x20\x20{module, fe_b} = code:ensure_loaded(fe_b),\n\
         \x20\x20io:format(\"RES:a_loaded=~p~n\", \
         [erlang:function_exported(fe_a, helper, 1)]),\n\
         \x20\x20io:format(\"RES:b_loaded=~p~n\", \
         [erlang:function_exported(fe_b, helper, 1)]),\n\
         \x20\x20true = code:delete(fe_a),\n\
         \x20\x20io:format(\"RES:a_after_delete=~p~n\", \
         [erlang:function_exported(fe_a, helper, 1)]),\n\
         \x20\x20io:format(\"RES:b_after_a_delete=~p~n\", \
         [erlang:function_exported(fe_b, helper, 1)]),\n\
         \x20\x201 = fe_a:helper(1),\n\
         \x20\x20io:format(\"RES:a_after_reload=~p~n\", \
         [erlang:function_exported(fe_a, helper, 1)]),\n\
         \x20\x20halt(0).\n",
    )
    .expect("write fexp_delete escript");

    let code_arg = code.to_string_lossy().into_owned();
    let result_lines = |run: &Run| -> Vec<String> {
        run.stdout
            .lines()
            .filter(|l| l.starts_with("RES:"))
            .map(str::to_owned)
            .collect()
    };
    let otp = run_otp_escript(&otp_root, &script, &[&code_arg]);
    let dream = run_dream_escript(&otp_root, &script, &[&code_arg]);
    let otp_lines = result_lines(&otp);
    let dream_lines = result_lines(&dream);

    // OTP is the oracle: pin the expected sequence so an OTP drift is loud and a
    // DREAM binary that crashed (no RES lines) reds rather than passing an
    // empty-vs-empty compare.
    assert_eq!(
        otp_lines,
        vec![
            "RES:a_loaded=true".to_string(),
            "RES:b_loaded=true".to_string(),
            "RES:a_after_delete=false".to_string(),
            "RES:b_after_a_delete=true".to_string(),
            "RES:a_after_reload=true".to_string(),
        ],
        "OTP 29.0.5 oracle drifted -- regenerate the expected result lines"
    );
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM function_exported/3 across code:delete diverged from OTP:\n\
         dream={dream_lines:?}\notp={otp_lines:?}\n\
         (pre-fix DREAM left a deleted module's exports in the registry, so \
         a_after_delete reads true where OTP reads false)"
    );
    assert_eq!(
        dream.code, otp.code,
        "exit code diverged: dream={} otp={}",
        dream.code, otp.code
    );
}

/// Boot-resident set must match OTP's interactive-mode loading: stdlib modules
/// that the boot script `primLoad`s *after* `{kernel_load_completed}` are NOT
/// loaded at boot -- they load lazily on first reference, exactly as
/// `init.erl::eval_script` does (`prim_load = (Mode == embedded)`).
///
/// Before the fix, DREAM's `BootExecutor` eager-loaded every `primLoad`
/// instruction regardless of the `{kernel_load_completed}` marker, leaving ~92
/// more stdlib modules resident than C BEAM. That made
/// `erlang:function_exported(timer, apply_after, 2)` and `code:is_loaded(M)`
/// report `true` for not-yet-used modules where OTP reports `false`/`false`,
/// breaking the `function_exported(M,F,A) andalso M:F(...)` feature-detection
/// idiom, hot-reload probes, and every `code:is_loaded`/`all_loaded` consumer.
///
/// This is a differential test: the SAME script runs through OTP 29's `escript`
/// and DREAM's `escript`, and the load-status `RES:` lines must match. On the
/// pre-fix binary the DREAM lines read `loaded=true` where OTP reads
/// `loaded=false`, so the test reds. The trailing `loaded_after_use=true`
/// assertion proves the lazy-load path still works (the modules ARE callable;
/// they just are not resident until first use).
#[test]
fn dream_escript_boot_resident_set_matches_otp_lazy_loading() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_escript_boot_resident_set_matches_otp_lazy_loading \
             requires mise OTP 29.0.5"
        );
        return;
    };
    let dir = tempdir();
    let script = dir.join("resident.escript");
    // Probe a representative slice of the post-`kernel_load_completed` stdlib
    // (`timer`, `math`, `re`, `dict`) plus the headline `function_exported`
    // case. Each load-bearing line is prefixed `RES:` so it sifts cleanly from
    // any surrounding boot noise. `loaded_after_use` confirms the lazy path
    // still loads `timer` once it is actually called.
    std::fs::write(
        &script,
        "#!/usr/bin/env escript\n\
         main(_) ->\n\
         \x20\x20io:format(\"RES:fexp_timer=~p~n\", \
         [erlang:function_exported(timer, apply_after, 2)]),\n\
         \x20\x20io:format(\"RES:is_loaded_timer=~p~n\", [code:is_loaded(timer) =/= false]),\n\
         \x20\x20io:format(\"RES:is_loaded_math=~p~n\", [code:is_loaded(math) =/= false]),\n\
         \x20\x20io:format(\"RES:is_loaded_re=~p~n\", [code:is_loaded(re) =/= false]),\n\
         \x20\x20io:format(\"RES:is_loaded_dict=~p~n\", [code:is_loaded(dict) =/= false]),\n\
         \x20\x20_ = timer:hms(0, 0, 1),\n\
         \x20\x20io:format(\"RES:loaded_after_use=~p~n\", \
         [code:is_loaded(timer) =/= false]),\n\
         \x20\x20halt(0).\n",
    )
    .expect("write resident escript");

    let result_lines = |run: &Run| -> Vec<String> {
        run.stdout
            .lines()
            .filter(|l| l.starts_with("RES:"))
            .map(str::to_owned)
            .collect()
    };
    let otp = run_otp_escript(&otp_root, &script, &[]);
    let dream = run_dream_escript(&otp_root, &script, &[]);
    let otp_lines = result_lines(&otp);
    let dream_lines = result_lines(&dream);

    // OTP is the oracle. Pin the expected lines so an OTP drift is loud, and so
    // a DREAM binary that produced NO lines (a boot crash) reds rather than
    // silently passing an empty-vs-empty compare.
    assert_eq!(
        otp_lines,
        vec![
            "RES:fexp_timer=false".to_string(),
            "RES:is_loaded_timer=false".to_string(),
            "RES:is_loaded_math=false".to_string(),
            "RES:is_loaded_re=false".to_string(),
            "RES:is_loaded_dict=false".to_string(),
            "RES:loaded_after_use=true".to_string(),
        ],
        "OTP 29.0.5 oracle drifted -- regenerate the expected result lines"
    );
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM boot-resident set diverged from OTP interactive loading:\n\
         dream={dream_lines:?}\notp={otp_lines:?}\n\
         (pre-fix DREAM eager-loaded post-kernel_load_completed primLoads, so \
         not-yet-used stdlib modules report loaded=true where OTP reports false)"
    );
    assert_eq!(
        dream.code, otp.code,
        "exit code diverged: dream={} otp={}",
        dream.code, otp.code
    );
}

/// `code:module_status/1` accepts EITHER a single module atom (returns one
/// status atom) OR a *list* of modules (returns `[{Module, Status}]`). OTP
/// 29.0.5 `lib/kernel/src/code.erl`:
///
/// ```erlang
/// module_status(Modules) when is_list(Modules) ->
///     PathFiles = path_files(),
///     [{M, module_status(M, PathFiles)} || M <- Modules];
/// module_status(Module) ->
///     module_status(Module, code:get_path()).
/// ```
///
/// The list form preserves input order and duplicates, returns `[]` for the
/// empty list, raises `function_clause` (from `is_loaded/1`'s `is_atom(Mod)`
/// head guard) on a non-atom element, and raises `{bad_generator, Tail}` (the
/// list-comprehension generator error) on an improper tail. DREAM intercepts
/// `code:module_status/1` natively, so the native arm must reproduce all of
/// these. Before the list-form arm landed, DREAM returned `badarg` for every
/// non-atom argument, so all four list cases below diverged from OTP while the
/// scalar form already matched.
///
/// Differential: run the same probe escript through OTP's `escript` and
/// `dreamvm escript`, asserting identical stdout + exit code.
#[test]
fn dream_escript_code_module_status_list_form_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_escript_code_module_status_list_form_like_otp requires mise OTP 29.0.5"
        );
        return;
    };
    let dir = tempdir();
    let script = dir.join("module_status_list.escript");
    std::fs::write(
        &script,
        "#!/usr/bin/env escript\n\
         %% Differential probe for code:module_status/1 list-form (+ scalar).\n\
         main(_) ->\n\
         \x20\x20\x20\x20show(\"list\", fun() -> code:module_status([lists, dream_no_such_mod_zzz, lists]) end),\n\
         \x20\x20\x20\x20show(\"empty\", fun() -> code:module_status([]) end),\n\
         \x20\x20\x20\x20show(\"nonatom\", fun() -> code:module_status([lists, 42]) end),\n\
         \x20\x20\x20\x20show(\"improper\", fun() -> code:module_status([lists | foo]) end),\n\
         \x20\x20\x20\x20show(\"scalar\", fun() -> code:module_status(lists) end).\n\
         \n\
         show(Label, F) ->\n\
         \x20\x20\x20\x20R = try F() catch Class:Reason -> {caught, Class, Reason} end,\n\
         \x20\x20\x20\x20io:format(\"~s=~p~n\", [Label, R]).\n",
    )
    .expect("write module_status escript");
    assert_escript_matches(&otp_root, "module_status_list", &script, &[]);
}

/// Real-`.beam` differential for the `undef` stacktrace shape (BEAM-compat).
///
/// When code calls a missing module/function, OTP synthesises the MISSING
/// CALLEE as the innermost stacktrace frame `{Mod, Fun, Args, []}` (via
/// `call_error_handler` -> `error_handler:undefined_function/3`). Two things
/// must match C BEAM byte-for-byte and BOTH were divergences DREAM had to close:
///
///   1. **Synthesised callee frame.** The trace leads with `{Mod, Fun, Args,
///      []}` for the function that was undefined. `Args` is the actual
///      argument LIST when the arity is known (`nomod:nofun()` -> `[]`,
///      `lists:nonexistent(1, 2)` -> `[1, 2]`), NOT the integer arity.
///
///   2. **Tail-caller omission.** A TAIL-position undef (`call_ext_only` /
///      `apply`-last) reuses the caller's continuation, so the tail-caller's
///      own frame is GONE -- OTP lists the synthesised callee followed directly
///      by the tail-caller's *caller*. A NON-tail undef (the call result is
///      consumed) keeps the caller frame.
///
/// `tu.erl` is compiled by OTP's own `erlc` to a real `.beam`; `dreamvm escript`
/// loads those exact bytes and runs `tu:probe/0` on DREAM's VM, while OTP's
/// `escript` runs the same `.beam` on C BEAM. `probe/0` catches three undef
/// flavours and keeps only the USER-MODULE prefix of each trace (frames in
/// `[tu, nomod, lists]`), dropping the escript/`erl_eval`/boot tail frames that
/// differ by design between the two runtimes. Direct `CallExt`, dynamic
/// `erlang:apply/2`, and dynamic `erlang:apply/3` each exercise tail and
/// non-tail misses. The remaining prefix, including the synthesised callee
/// frame and exact caller frames with source lines, must be identical. A
/// regression on either half (missing synthetic frame, integer arity instead
/// of args, or a stray tail-caller frame) flips stdout and fails the assertion.
#[test]
fn dream_escript_undef_stacktrace_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_escript_undef_stacktrace_matches_otp requires mise OTP 29.0.5");
        return;
    };
    let dir = tempdir();
    // Compile the probe module with OTP's own erlc -> a real `.beam` fixture
    // that BOTH runtimes load. Line numbers in the trace come from this source,
    // so both VMs report the same `{file, line}` for each caller frame.
    //
    //   line 3: tcaller/0  -- TAIL undef (no args)
    //   line 4: ncaller/0  -- NON-tail undef (result consumed by `1 + _`)
    //   line 5: acaller/0  -- TAIL undef WITH args (lists:nonexistent(1, 2))
    //   lines 6-9: apply/2 and apply/3, each in tail and non-tail position
    let tu_src = "-module(tu).\n\
                  -export([probe/0]).\n\
                  tcaller() -> nomod:nofun().\n\
                  ncaller() -> 1 + nomod:nofun().\n\
                  acaller() -> lists:nonexistent(1, 2).\n\
                  apply2_tcaller(M, F) -> G = fun M:F/0, erlang:apply(G, []).\n\
                  apply2_ncaller(M, F) -> G = fun M:F/0, 1 + erlang:apply(G, []).\n\
                  apply3_tcaller(M, F) -> erlang:apply(M, F, []).\n\
                  apply3_ncaller(M, F) -> 1 + erlang:apply(M, F, []).\n\
                  probe() ->\n\
                  \x20\x20\x20\x20[user_prefix(catch tcaller()),\n\
                  \x20\x20\x20\x20\x20user_prefix(catch ncaller()),\n\
                  \x20\x20\x20\x20\x20user_prefix(catch acaller()),\n\
                  \x20\x20\x20\x20\x20user_prefix(catch apply2_tcaller(nomod, nofun)),\n\
                  \x20\x20\x20\x20\x20user_prefix(catch apply2_ncaller(nomod, nofun)),\n\
                  \x20\x20\x20\x20\x20user_prefix(catch apply3_tcaller(nomod, nofun)),\n\
                  \x20\x20\x20\x20\x20user_prefix(catch apply3_ncaller(nomod, nofun))].\n\
                  user_prefix({'EXIT', {undef, Stack}}) ->\n\
                  \x20\x20\x20\x20{undef, [F || F = {M, _, _, _} <- Stack,\n\
                  \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20lists:member(M, [tu, nomod, lists])]};\n\
                  user_prefix(Other) -> Other.\n";
    let _beam = make_module_beam(&otp_root, &dir, "tu", tu_src);

    // Source escript: add the fixture dir to the code path so both VMs locate
    // `tu.beam`, then print `tu:probe/0`. `~0p` keeps each term on one line so
    // the stdout comparison is a single exact byte match.
    let script = dir.join("undef_trace.escript");
    std::fs::write(
        &script,
        format!(
            "#!/usr/bin/env escript\n\
             %%! -pa {dir}\n\
             main(_) -> io:format(\"~0p~n\", [tu:probe()]).\n",
            dir = dir.display(),
        ),
    )
    .expect("write undef_trace escript");

    // Sanity: OTP must actually emit the synthesised callee frame + the args
    // list, so the differential is meaningful (not "both empty").
    let otp = run_otp_escript(&otp_root, &script, &[]);
    assert!(
        otp.stdout.contains("{nomod,nofun,[],[]}")
            && otp.stdout.contains("{lists,nonexistent,[1,2],[]}"),
        "sanity: OTP undef trace must carry the synthesised callee frames; got {:?}",
        otp.stdout
    );
    assert_eq!(
        otp.stdout.matches("{nomod,nofun,[],[]}").count(),
        6,
        "sanity: direct, apply/2, and apply/3 misses all need synthetic frames; got {:?}",
        otp.stdout
    );
    // The tail-caller frames (tcaller/0, acaller/0) must be ABSENT, the
    // corresponding non-tail callers PRESENT. This proves OTP's tail-omission
    // shape at all three dispatch boundaries.
    assert!(
        !otp.stdout.contains("{tu,tcaller")
            && !otp.stdout.contains("{tu,acaller")
            && !otp.stdout.contains("{tu,apply2_tcaller")
            && !otp.stdout.contains("{tu,apply3_tcaller")
            && otp.stdout.contains("{tu,ncaller,0,")
            && otp.stdout.contains("{tu,apply2_ncaller,2,")
            && otp.stdout.contains("{tu,apply3_ncaller,2,"),
        "sanity: OTP omits tail-callers, keeps the non-tail caller; got {:?}",
        otp.stdout
    );

    assert_escript_matches(&otp_root, "undef_stacktrace", &script, &[]);
}
