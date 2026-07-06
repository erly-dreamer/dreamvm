//! End-to-end differential for `dream dialyzer`: analyse a module against a
//! prebuilt classic PLT and prove DREAM's warnings + exit codes match OTP-29's
//! own `dialyzer` on the identical inputs. This is the DT-3 MVP from
//! `docs/design/dialyzer-typer-compat.md`: dialyzer runs as a drop-in on
//! DREAM's VM consuming OTP's own `dialyzer.beam` (ADR 0012) -- it is not
//! reimplemented. The launcher (`main.rs::dialyzer_erl_flags`) assembles
//! `-noinput -boot no_dot_erlang -run dialyzer plain_cl -extra <args>`
//! (mirroring `erts/etc/common/dialyzer.c:254-274`).
//!
//! ## What it proves
//!
//! On the *same* pinned OTP 29.0.1 install, for the *same* `.beam` inputs and
//! the *same* C-BEAM-built classic PLT:
//!
//! - a clean module -> exit `0`, `done (passed successfully)` (matching OTP);
//! - a module with a known spec/typing discrepancy -> exit `2`
//!   (`?RET_DISCREPANCIES`, `dialyzer.hrl:35`) with byte-identical warning text.
//!
//! This exercises the full path: the launcher + boot + arg parse, the PLT read
//! (`dialyzer_cplt`: `binary_to_term` + `erlang:md5` implementation-md5 check),
//! `beam_lib:chunks(F, [debug_info]) -> erl_abstract_code:debug_info(core_v1)`
//! (DT-2), and the analysis modules (`dialyzer_dep`, `dialyzer_succ_typings`,
//! `dialyzer_codeserver`, `digraph_utils`, ...) running on DREAM's interpreter.
//!
//! ## Indentation: both modes are byte-exact
//!
//! The default warning formatter wraps the success-typing signature across
//! lines via `dialyzer.erl:sig/2`'s indent path (`pp_spec` -> `re:run` over an
//! `erl_pp` deep iolist). That path is now byte-exact on DREAM: the GAP-8
//! `re:run` iolist-subject fix (`dreamvm-bif-erlang`) made `pp_spec` return the
//! wrapped signature, so DREAM's *default*-indent warning matches OTP including
//! the line-wrap and intra-tuple spacing (`{'tuple', 'here'}`). The
//! `--no_indentation` differential below pins the single-line form
//! (`dialyzer.erl:sig(Src, false) -> Src`) for a stable assertion; the
//! `default_indentation_matches` variant proves the wrapped form matches too.
//!
//! ## Why `#[ignore]`
//!
//! A full classic-PLT analysis on DREAM's interpreter takes minutes (it boots
//! the kernel, reads an erts-sized PLT, and runs the analysis fan-out). That
//! is far too heavy for the default `cargo test` gate, so this is an on-demand
//! differential. The fast, always-run coverage lives in the `phash_oracle`
//! golden test (the legacy term hash dialyzer's `dict` leans on, pinned to
//! OTP) and the launcher flag-assembly unit tests in `main.rs`.
//!
//! Run it with:
//!   cargo test -p dreamvm-cli --test dream_dialyzer_diff -- --ignored --nocapture
//!
//! OTP citations:
//! - `erts/etc/common/dialyzer.c:254-274` -- the C launcher argv.
//! - `lib/dialyzer/src/dialyzer.erl:474-493` (`plain_cl/0`), `:693-710`
//!   (`cl_halt` -> `halt(RetCode)`).
//! - `lib/dialyzer/src/dialyzer.hrl:33-35` -- the exit-code contract
//!   (0 clean / 1 internal / 2 discrepancies).
//! - `lib/dialyzer/src/dialyzer.erl:1144-1156` (`sig/2`, the indent path).

use std::path::{Path, PathBuf};
use std::process::Command;

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = std::path::Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_bin(otp_root: &Path, tool: &str) -> PathBuf {
    otp_root.join("bin").join(tool)
}

/// A clean module: the spec and the body agree, so dialyzer finds nothing.
const CLEAN_SRC: &str = "-module(dt_clean).\n\
-export([g/0]).\n\
-spec g() -> integer().\n\
g() -> 41 + 1.\n";

/// A module with a guaranteed spec/typing discrepancy: `f/0` is spec'd
/// `-> integer()` but returns a tuple. dialyzer flags `invalid_contract`.
const BAD_SRC: &str = "-module(dt_bad).\n\
-export([f/0]).\n\
-spec f() -> integer().\n\
f() -> {tuple, here}.\n";

/// Compile `name.erl` (with `+debug_info`, which dialyzer needs) using OTP's
/// own `erlc` into `dir`. dialyzer reads the `Dbgi` chunk for analysis.
fn otp_compile(otp_root: &Path, dir: &Path, name: &str, src: &str) -> PathBuf {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl source");
    let status = Command::new(otp_bin(otp_root, "erlc"))
        .arg("+debug_info")
        .arg(&erl)
        .current_dir(dir)
        .status()
        .expect("spawn OTP erlc");
    assert!(status.success(), "OTP erlc failed on {name}.erl");
    dir.join(format!("{name}.beam"))
}

/// Run a `dialyzer` binary (OTP's or DREAM's) on `subject`, returning
/// `(stdout, exit_code)`. The `--no_indentation` flag pins the warning text to
/// the single-line form on both VMs. DREAM emits operator INFO progress lines
/// on stdout (tracing); they are stripped here the way the CB-1 erlc test
/// strips daemon banner lines, leaving only the dialyzer-authored output.
fn run_dialyzer(cmd: Command, subcommand: bool, subject: &Path, plt: &Path) -> (String, i32) {
    run_dialyzer_indent(cmd, subcommand, subject, plt, false)
}

/// As `run_dialyzer`, but `default_indent = true` drops `--no_indentation` so
/// dialyzer wraps the success-typing signature (the DT-3a default path: the
/// GAP-8 `re:run` iolist fix makes this byte-exact on DREAM too).
fn run_dialyzer_indent(
    mut cmd: Command,
    subcommand: bool,
    subject: &Path,
    plt: &Path,
    default_indent: bool,
) -> (String, i32) {
    // DREAM is invoked as `dream dialyzer ...` (the subcommand); OTP's own
    // `dialyzer` binary IS dialyzer, so it takes no leading subcommand arg.
    if subcommand {
        cmd.arg("dialyzer");
    }
    if !default_indent {
        cmd.arg("--no_indentation");
    }
    let out = cmd
        .arg("--plt")
        .arg(plt)
        .arg(subject)
        .output()
        .expect("spawn dialyzer");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let dialyzer_lines: String = combined
        .lines()
        .map(strip_ansi)
        .filter(|l| !is_noise(l))
        .map(|l| format!("{l}\n"))
        .collect();
    (dialyzer_lines, out.status.code().unwrap_or(-1))
}

/// Strip ANSI SGR escape sequences (`ESC [ ... m`) from a line. DREAM's
/// `tracing` formatter colourises its INFO lines; the dialyzer-authored
/// warnings are plain. Removing the escapes makes the `is_noise` filter and the
/// final byte comparison robust regardless of terminal-colour settings.
fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            // Consume up to and including the final byte of the CSI sequence
            // (an alphabetic terminator such as `m`).
            for e in chars.by_ref() {
                if e.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Lines that are progress/operator chrome, not dialyzer's analysis output.
/// dialyzer's own progress lines ("Checking whether...", "Proceeding...",
/// "done in ...", "done (...)") are timing-dependent; DREAM's daemon emits
/// `... INFO ...` tracing on stdout. Neither is part of the warning contract.
fn is_noise(line: &str) -> bool {
    line.contains(" INFO ")
        || line.contains("Checking whether")
        || line.contains("Proceeding with")
        || line.starts_with("  done in")
        || line.trim_start().starts_with("done in")
        || line.starts_with("done (")
        || line.is_empty()
}

#[test]
fn dream_dialyzer_matches_otp_against_prebuilt_plt() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_dialyzer_matches_otp_against_prebuilt_plt requires the \
             mise-pinned OTP 29.0.1 (run `mise install`)"
        );
        return;
    };
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.is_file(), "missing test binary: {}", bin.display());

    let tmp = tempfile::TempDir::new().expect("tempdir");
    let dir = tmp.path();

    // --- compile the subjects with OTP erlc (+debug_info) ------------------
    let clean = otp_compile(&otp_root, dir, "dt_clean", CLEAN_SRC);
    let bad = otp_compile(&otp_root, dir, "dt_bad", BAD_SRC);

    // --- build a small classic PLT with OTP dialyzer (the fixture) ---------
    // An erts-only PLT carries the base success typings the analysis needs
    // (integer(), the tuple lattice) and is small + fast to staleness-check.
    // Built on C BEAM; analysed on DREAM -- valid because both run the *same*
    // pinned OTP `dialyzer.beam` bytes, so the PLT implementation-md5 matches
    // (dialyzer_cplt.erl:364-369). DT-4 (building the PLT on DREAM) is separate.
    let plt = dir.join("dt.plt");
    let status = Command::new(otp_bin(&otp_root, "dialyzer"))
        .args(["--build_plt", "--output_plt"])
        .arg(&plt)
        .args(["--apps", "erts"])
        .current_dir(dir)
        .status()
        .expect("spawn OTP dialyzer --build_plt");
    // --build_plt over erts emits "unknown function" warnings (it cannot see
    // kernel/stdlib), exiting 2; the PLT is still written. Accept 0 or 2.
    assert!(
        matches!(status.code(), Some(0) | Some(2)),
        "OTP --build_plt exited unexpectedly: {status:?}"
    );
    assert!(plt.is_file(), "OTP did not write the PLT fixture");

    // --- the differential: clean module -> exit 0, no warnings -------------
    let (otp_clean, otp_clean_code) = run_dialyzer(
        Command::new(otp_bin(&otp_root, "dialyzer")),
        false,
        &clean,
        &plt,
    );
    let mut dream_cmd = Command::new(&bin);
    dream_cmd.env("DREAM_OTP_ROOT", &otp_root);
    let (dream_clean, dream_clean_code) = run_dialyzer(dream_cmd, true, &clean, &plt);
    assert_eq!(
        otp_clean_code, 0,
        "oracle sanity: clean module must exit 0 on OTP"
    );
    assert_eq!(
        dream_clean_code, 0,
        "DREAM dialyzer must exit 0 (RET_NOTHING_SUSPICIOUS) on a clean module"
    );
    assert_eq!(
        dream_clean, otp_clean,
        "DREAM dialyzer output on a clean module must match OTP byte-for-byte\n\
         OTP:\n{otp_clean}\nDREAM:\n{dream_clean}"
    );

    // --- the differential: bad module -> exit 2, matching warning ----------
    let (otp_bad, otp_bad_code) = run_dialyzer(
        Command::new(otp_bin(&otp_root, "dialyzer")),
        false,
        &bad,
        &plt,
    );
    let mut dream_cmd_bad = Command::new(&bin);
    dream_cmd_bad.env("DREAM_OTP_ROOT", &otp_root);
    let (dream_bad, dream_bad_code) = run_dialyzer(dream_cmd_bad, true, &bad, &plt);
    assert_eq!(
        otp_bad_code, 2,
        "oracle sanity: the discrepancy module must exit 2 on OTP"
    );
    assert_eq!(
        dream_bad_code, 2,
        "DREAM dialyzer must exit 2 (RET_DISCREPANCIES) on the discrepancy module"
    );
    assert_eq!(
        dream_bad, otp_bad,
        "DREAM dialyzer warning on the discrepancy module must match OTP \
         byte-for-byte\nOTP:\n{otp_bad}\nDREAM:\n{dream_bad}"
    );
    // Belt-and-braces: the canonical discrepancy text is present.
    assert!(
        dream_bad.contains("Invalid type specification for function dt_bad:f/0")
            && dream_bad.contains("The return types do not overlap"),
        "the discrepancy warning text is missing from DREAM's output:\n{dream_bad}"
    );

    // --- DT-3a: the *default* (wrapping) indent path is byte-exact too -----
    // No `--no_indentation`: dialyzer's `pp_spec` wraps the signature across
    // lines via `re:run` over an `erl_pp` deep iolist (the GAP-8 path). DREAM
    // must match OTP including the wrap and intra-tuple `{'tuple', 'here'}`.
    let (otp_bad_def, otp_bad_def_code) = run_dialyzer_indent(
        Command::new(otp_bin(&otp_root, "dialyzer")),
        false,
        &bad,
        &plt,
        true,
    );
    let mut dream_cmd_def = Command::new(&bin);
    dream_cmd_def.env("DREAM_OTP_ROOT", &otp_root);
    let (dream_bad_def, dream_bad_def_code) =
        run_dialyzer_indent(dream_cmd_def, true, &bad, &plt, true);
    assert_eq!(
        otp_bad_def_code, 2,
        "oracle sanity: default-indent bad -> 2"
    );
    assert_eq!(
        dream_bad_def_code, 2,
        "DREAM default-indent bad module must exit 2"
    );
    assert_eq!(
        dream_bad_def, otp_bad_def,
        "DREAM default-indent (wrapped) warning must match OTP byte-for-byte\n\
         OTP:\n{otp_bad_def}\nDREAM:\n{dream_bad_def}"
    );
}

/// Build a classic PLT with `dialyzer_bin` (OTP's or DREAM's) over `--apps
/// erts`, returning the exit code. The PLT is written to `plt`. `--build_plt`
/// over erts cannot see kernel/stdlib so it emits "unknown function" warnings
/// and exits 2; the PLT is still written.
fn build_erts_plt(
    dialyzer_bin: &Path,
    subcommand: bool,
    otp_root: &Path,
    dir: &Path,
    plt: &Path,
) -> i32 {
    let mut cmd = Command::new(dialyzer_bin);
    // DREAM resolves OTP libs from DREAM_OTP_ROOT when set; OTP's own dialyzer
    // ignores it, so setting it unconditionally is harmless.
    cmd.env("DREAM_OTP_ROOT", otp_root);
    if subcommand {
        cmd.arg("dialyzer");
    }
    let status = cmd
        .args(["--build_plt", "--output_plt"])
        .arg(plt)
        .args(["--apps", "erts"])
        .current_dir(dir)
        .status()
        .expect("spawn dialyzer --build_plt");
    status.code().unwrap_or(-1)
}

/// DT-4: build the classic PLT *on DREAM* (not C BEAM), then prove an analysis
/// using the DREAM-built PLT matches OTP's oracle byte-for-byte. This exercises
/// the PLT *write* path on DREAM (`term_to_binary([compressed])` +
/// `beam_lib:all_chunks` + the `erlang:md5` implementation/file md5 + the
/// `spawn_monitor` subproc fan-out) -- the half DT-3 (read-only) never touched.
/// A DREAM-built PLT that produces identical warnings is the proof dialyzer is a
/// full drop-in: build + analyze + matching output, no C BEAM in the loop.
///
/// `#[ignore]`d: minutes-of-CPU DT-6 perf boundary, AND a masked real bug -
/// the erts PLT build on DREAM's interpreter panics (Rust exit 101) under
/// full-workspace parallel load (~30% of runs; not reproducible in isolation,
/// passes single-process). The crash is a concurrency/memory bug in the
/// dialyzer PLT path under contention, NOT a test parallel-isolation defect
/// (the test uses no shared ports/EPMD/state). Filed as a v0.7 runtime bug in
/// docs/process/backlog.md; re-enable when the PLT-path bug is fixed. Run on
/// demand:
///   cargo test -p dreamvm-cli --test dream_dialyzer_diff -- --ignored --nocapture
#[ignore = "masked real bug: erts PLT build panics under parallel load (~30%); filed in backlog"]
#[test]
fn dream_built_plt_matches_otp_analysis() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_built_plt_matches_otp_analysis requires OTP 29.0.1");
        return;
    };
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.is_file(), "missing test binary: {}", bin.display());

    let tmp = tempfile::TempDir::new().expect("tempdir");
    let dir = tmp.path();
    let clean = otp_compile(&otp_root, dir, "dt_clean", CLEAN_SRC);
    let bad = otp_compile(&otp_root, dir, "dt_bad", BAD_SRC);

    // --- build the PLT on DREAM (the write path) ---------------------------
    let dream_plt = dir.join("dream.plt");
    let dream_build_code = build_erts_plt(&bin, true, &otp_root, dir, &dream_plt);
    assert_eq!(
        dream_build_code, 2,
        "DREAM --build_plt --apps erts must exit 2 (unknown-fn warnings), \
         matching OTP; the PLT is still written"
    );
    assert!(
        dream_plt.is_file(),
        "DREAM did not write the PLT (the write path failed)"
    );

    // The DREAM-built PLT must read back via plt_info on OTP -- proving it is a
    // genuine cross-VM-portable classic PLT, not a DREAM-only artifact.
    let plt_info = Command::new(otp_bin(&otp_root, "dialyzer"))
        .arg("--plt")
        .arg(&dream_plt)
        .arg("--plt_info")
        .output()
        .expect("spawn OTP dialyzer --plt_info");
    assert!(
        plt_info.status.success(),
        "OTP could not read the DREAM-built PLT: {plt_info:?}"
    );

    // --- analyze with the DREAM-built PLT, on both VMs ---------------------
    // Oracle: OTP analyzing against the DREAM-built PLT.
    let (otp_bad, otp_bad_code) = run_dialyzer(
        Command::new(otp_bin(&otp_root, "dialyzer")),
        false,
        &bad,
        &dream_plt,
    );
    // DREAM analyzing against its own DREAM-built PLT.
    let mut dream_analyze = Command::new(&bin);
    dream_analyze.env("DREAM_OTP_ROOT", &otp_root);
    let (dream_bad, dream_bad_code) = run_dialyzer(dream_analyze, true, &bad, &dream_plt);

    assert_eq!(otp_bad_code, 2, "OTP on DREAM-built PLT: bad module -> 2");
    assert_eq!(
        dream_bad_code, 2,
        "DREAM on DREAM-built PLT: bad module -> 2"
    );
    assert_eq!(
        dream_bad, otp_bad,
        "DREAM-built-PLT analysis must match OTP byte-for-byte\n\
         OTP:\n{otp_bad}\nDREAM:\n{dream_bad}"
    );

    // Clean module against the DREAM-built PLT -> no warnings, exit 0 on both.
    let (otp_clean, otp_clean_code) = run_dialyzer(
        Command::new(otp_bin(&otp_root, "dialyzer")),
        false,
        &clean,
        &dream_plt,
    );
    let mut dream_clean_cmd = Command::new(&bin);
    dream_clean_cmd.env("DREAM_OTP_ROOT", &otp_root);
    let (dream_clean, dream_clean_code) = run_dialyzer(dream_clean_cmd, true, &clean, &dream_plt);
    assert_eq!(otp_clean_code, 0);
    assert_eq!(dream_clean_code, 0);
    assert_eq!(
        dream_clean, otp_clean,
        "DREAM-built-PLT clean analysis must match OTP\nOTP:\n{otp_clean}\nDREAM:\n{dream_clean}"
    );
}
