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
//! ## `--no_indentation` (the exact differential)
//!
//! The default warning formatter wraps the success-typing signature across
//! lines via `dialyzer.erl:sig/2`'s indent path. DREAM's analysis result is
//! identical, but the *default* indent path currently falls back to the
//! unwrapped form on DREAM (a residual tracked in
//! `docs/design/dialyzer-typer-compat.md`, DT-3 notes). `--no_indentation`
//! (`dialyzer.erl:sig(Src, false) -> Src`) pins the warning text to the
//! single-line form on *both* VMs, making the differential exact and
//! CI-stable. Under it, DREAM matches OTP byte-for-byte.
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
fn run_dialyzer(mut cmd: Command, subcommand: bool, subject: &Path, plt: &Path) -> (String, i32) {
    // DREAM is invoked as `dream dialyzer ...` (the subcommand); OTP's own
    // `dialyzer` binary IS dialyzer, so it takes no leading subcommand arg.
    if subcommand {
        cmd.arg("dialyzer");
    }
    let out = cmd
        .arg("--no_indentation")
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
#[ignore = "full classic-PLT dialyzer analysis on DREAM takes minutes; run \
            on demand with --ignored --nocapture. Fast coverage: phash_oracle \
            + the launcher unit tests."]
fn dream_dialyzer_matches_otp_against_prebuilt_plt() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_dialyzer_matches_otp_against_prebuilt_plt requires the \
             mise-pinned OTP 29.0.1 (run `mise install`)"
        );
        return;
    };
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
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
}
