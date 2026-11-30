//! Live `typer` spec-inference + dialyzer opaque/`format_warning` differential
//! vs the pinned OTP. The companion to `dream_dialyzer_live_analysis_diff.rs`: that
//! battery pins the `dialyzer:run/1` warning *set*; this one pins the two
//! surfaces the brief calls out as the remaining high-yield exactness spots and
//! which had no coverage:
//!
//!   1. `typer` -- the spec *annotator*. typer infers a `-spec` for every
//!      exported function from the success typing and prints it. It is a wholly
//!      separate driver (`typer.beam`, booted via `-run typer start`) from
//!      `dialyzer.beam`; a divergence here would be entirely invisible to the
//!      dialyzer battery. Asserts DREAM's inferred specs match OTP byte-for-byte
//!      (`number()` arithmetic widening, the `{'ok',_}` tuple, the
//!      `maybe_improper_list()` list-pattern inference, and the tiny-PLT
//!      `Unknown functions:` note).
//!
//!   2. opaque-type misuse + `dialyzer:format_warning/2` -- a module does
//!      arithmetic on another module's opaque return (`oq_adt:new() + 1`), which
//!      dialyzer flags with the opaque type *rendered* in the message
//!      (`erlang:'+'(oq_adt:t(),1)`). The warning is then re-formatted through
//!      `dialyzer:format_warning/2` with default (wrapping) indentation -- the
//!      `re:run`-over-`erl_pp`-iolist line-wrap path (the GAP-8 surface) -- so
//!      the assertion covers both the opaque-type detection/rendering and the
//!      programmatic formatter, not just the CLI's own print path.
//!
//! Both run as real OTP `typer.beam` / `dialyzer.beam` bytecode on DREAM's
//! interpreter (ADR 0012 -- DREAM does not reimplement them); a divergence
//! routes into the loader / `beam_lib` / abstract-code / `erl_types` / `re` /
//! ETS layer, never the tooling `.beam`.
//!
//! ## Why not `#[ignore]`
//!
//! The PLT is built (by OTP `dialyzer`, the only invariant being the VM that
//! later runs typer / the analysis) over the tiny subject modules themselves,
//! not erts/kernel/stdlib -- typer's `number()`/list/tuple lattice lives in
//! `erl_types` (compiled in), not the PLT. That keeps each DREAM run ~1-3s,
//! fast enough to run by default, unlike the erts-PLT launcher differential
//! (`dream_dialyzer_diff.rs`) which is `#[ignore]`d at minutes.
//!
//! OTP citations:
//! - `lib/dialyzer/src/typer.erl` -- `start/0`, the annotator entry.
//! - `erts/etc/common/typer.c` -- the `-run typer start` launcher argv.
//! - `lib/dialyzer/src/dialyzer.erl` -- `format_warning/2`, the indent path.

#[allow(unused_imports)]
use crate::support;
use std::path::{Path, PathBuf};

use support::TempDir;

use std::process::Command;

/// A labelled scratch directory removed when its test leaves scope.
fn fresh_dir(tag: &str) -> TempDir {
    support::tempdir(tag)
}

/// Compile `name.erl` with the pinned OTP `erlc` (`+debug_info`, which both
/// typer and dialyzer require) into `dir`.
fn otp_compile(otp_root: &Path, dir: &Path, name: &str, src: &str) -> PathBuf {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl source");
    let status = Command::new(support::tool_bin(otp_root, "erlc"))
        .arg("+debug_info")
        .arg(&erl)
        .current_dir(dir)
        .status()
        .expect("spawn OTP erlc");
    assert!(status.success(), "OTP erlc failed on {name}.erl");
    dir.join(format!("{name}.beam"))
}

/// Build a tiny classic PLT with OTP `dialyzer` over `beams`, written to `plt`.
/// Built on C BEAM but consumed on either VM: valid because both run the *same*
/// pinned OTP `dialyzer.beam`/`typer.beam` bytes, so the PLT implementation-md5
/// matches. `--build_plt` over a bare module emits no kernel/stdlib coverage, so
/// it exits with a warnings code; the PLT is still written.
fn build_tiny_plt(otp_root: &Path, dir: &Path, plt: &Path, beams: &[&Path]) {
    let mut cmd = Command::new(support::tool_bin(otp_root, "dialyzer"));
    cmd.args(["--build_plt", "--output_plt"]).arg(plt);
    for b in beams {
        cmd.arg(b);
    }
    let status = cmd
        .current_dir(dir)
        .status()
        .expect("spawn OTP dialyzer --build_plt");
    assert!(
        matches!(status.code(), Some(0) | Some(2)),
        "OTP --build_plt exited unexpectedly: {status:?}"
    );
    assert!(plt.is_file(), "OTP did not write the tiny PLT fixture");
}

/// The typer subject: arithmetic that widens to `number()`, a tuple-wrapping
/// function (`{'ok',_}`), and a list-head/empty pattern (`maybe_improper_list()`
/// -> `any()`). These exercise three distinct corners of typer's success-typing
/// -> `-spec` rendering.
const TYPER_SRC: &str = "-module(tp).\n\
-export([add/2, tag/1, pick/1]).\n\
add(X, Y) -> X + Y.\n\
tag(X) -> {ok, X}.\n\
pick([H|_]) -> H;\n\
pick([]) -> empty.\n";

/// `typer` infers identical `-spec` annotations on DREAM and the pinned OTP.
///
/// typer is the spec *annotator* -- a wholly separate driver from dialyzer
/// (`typer.beam`, `-run typer start`). It cracks the `.beam`'s abstract code,
/// runs the success-typing inference, and prints a suggested `-spec` per
/// exported function. This locks the inferred-spec text (the `number()`
/// arithmetic widening, the `{'ok',_}` tuple, the `maybe_improper_list()` list
/// inference) byte-for-byte against OTP, including the tiny-PLT
/// `Unknown functions:` note typer prints when the PLT lacks
/// `erlang:get_module_info`.
#[test]
fn dream_typer_specs_match_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: dream_typer_specs_match_otp requires mise-pinned OTP");
        return;
    };
    let dir = fresh_dir("typer");

    let tp_beam = otp_compile(&otp_root, &dir, "tp", TYPER_SRC);
    let plt = dir.join("tiny.plt");
    build_tiny_plt(&otp_root, &dir, &plt, &[&tp_beam]);

    let tp_src = dir.join("tp.erl");

    // Oracle: OTP typer.
    let otp = run_typer(
        &support::tool_bin(&otp_root, "typer"),
        &[],
        &plt,
        &tp_src,
        &otp_root,
    );
    // DREAM typer (the `typer` subcommand).
    let dream = run_typer(&support::dream_bin(), &["typer"], &plt, &tp_src, &otp_root);
    let _ = std::fs::remove_dir_all(&dir);

    // Sanity: the oracle inferred the specs we expect (a baseline shift fails
    // loudly rather than silently re-pinning).
    let (otp_out, dream_out) = (otp.stdout, dream.stdout);
    assert!(
        otp_out.contains("-spec add(number(),number()) -> number().")
            && otp_out.contains("-spec tag(_) -> {'ok',_}.")
            && otp_out.contains("-spec pick(maybe_improper_list()) -> any()."),
        "oracle baseline shifted -- OTP typer output:\n{otp_out}"
    );

    assert_eq!(
        dream_out, otp_out,
        "DREAM typer inferred a different -spec set than the pinned OTP (a \
         divergence routes into the DREAM loader / beam_lib / abstract-code / \
         erl_types layer, never typer.beam)\nOTP:\n{otp_out}\nDREAM:\n{dream_out}"
    );
    assert_eq!(
        dream.stderr, otp.stderr,
        "DREAM typer wrote different diagnostics than the pinned OTP"
    );
}

/// A finished child with normalised, separate output streams.
struct Observed {
    stdout: String,
    stderr: String,
}

/// Require a zero exit, then keep the streams apart. DREAM emits operator INFO
/// tracing; `RUST_LOG=off` plus the `INFO`-line filter strips it, leaving only
/// the tool's authored output.
fn observed_success(what: &str, out: &std::process::Output) -> Observed {
    let normalise = |bytes: &[u8]| -> String {
        String::from_utf8_lossy(bytes)
            .lines()
            .filter(|l| !l.contains(" INFO "))
            .map(|l| format!("{}\n", l.trim_end()))
            .collect()
    };
    let observed = Observed {
        stdout: normalise(&out.stdout),
        stderr: normalise(&out.stderr),
    };
    assert!(
        out.status.success(),
        "{what} must exit zero, got {:?}\nstdout:\n{}\nstderr:\n{}",
        out.status,
        observed.stdout,
        observed.stderr
    );
    observed
}

/// Run a `typer` binary (OTP's or DREAM's) on `src` against `plt`, returning the
/// inferred-spec block (stdout) and diagnostics (stderr) of a successful run.
fn run_typer(
    bin: &Path,
    prefix_args: &[&str],
    plt: &Path,
    src: &Path,
    otp_root: &Path,
) -> Observed {
    let out = Command::new(bin)
        .args(prefix_args)
        .arg("--plt")
        .arg(plt)
        .arg(src)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn typer");
    observed_success("typer", &out)
}

/// The opaque ADT module: `new/0` returns an opaque `t()`.
const OPAQUE_ADT_SRC: &str = "-module(oq_adt).\n\
-export([new/0]).\n\
-export_type([t/0]).\n\
-opaque t() :: {wrapped, integer()}.\n\
-spec new() -> t().\n\
new() -> {wrapped, 0}.\n";

/// The opaque misuser: does arithmetic on `oq_adt`'s opaque return -- an opaque
/// violation dialyzer flags with the opaque type rendered in the message.
const OPAQUE_USE_SRC: &str = "-module(oq_use).\n\
-export([bad/0]).\n\
-spec bad() -> integer().\n\
bad() -> oq_adt:new() + 1.\n";

/// The driver escript: run a `succ_typings` analysis over the opaque modules and
/// re-format each warning through `dialyzer:format_warning/2` with the default
/// (wrapping) indentation, printing the formatted strings sorted. This pins both
/// the opaque-type detection/rendering AND the programmatic `format_warning/2`
/// indent path (the `re:run`-over-`erl_pp`-iolist line-wrap, the GAP-8 surface).
const FORMAT_DRIVER: &str = r##"#!/usr/bin/env escript
%%! -noshell
main([Dir, Plt]) ->
    J = fun(N) -> filename:join(Dir, N) end,
    Ws = dialyzer:run([{analysis_type, succ_typings},
                       {init_plt, Plt},
                       {files, [J("oq_adt.beam"), J("oq_use.beam")]},
                       {warnings, [no_unknown]}]),
    Lines = lists:sort([dialyzer:format_warning(W, basename) || W <- Ws]),
    lists:foreach(fun(L) -> io:format("~s", [L]) end, Lines),
    halt(0).
"##;

/// dialyzer flags an opaque-type misuse (arithmetic on another module's opaque
/// return) identically on DREAM and OTP, and `dialyzer:format_warning/2` renders
/// it identically -- including the opaque type name in the message
/// (`erlang:'+'(oq_adt:t(),1)`) and the default-indent line-wrap.
///
/// This is the opaque + programmatic-formatter half the dialyzer warning-set
/// battery (which compares `{Tag, {File, Loc}, _Msg}` shapes, not the rendered
/// `_Msg`) does not reach: it asserts on the *formatted* text, exercising the
/// `re:run` iolist wrap path and the opaque-type rendering end to end.
#[test]
fn dream_opaque_format_warning_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: dream_opaque_format_warning_matches_otp requires mise-pinned OTP");
        return;
    };
    let dir = fresh_dir("opaque");

    let adt = otp_compile(&otp_root, &dir, "oq_adt", OPAQUE_ADT_SRC);
    let _use = otp_compile(&otp_root, &dir, "oq_use", OPAQUE_USE_SRC);
    // A tiny PLT over the opaque ADT carries the opaque `t()` typing the
    // misuser's analysis needs. The misuser itself is analysed live.
    let plt = dir.join("oq.plt");
    build_tiny_plt(&otp_root, &dir, &plt, &[&adt]);

    let driver = dir.join("fw.escript");
    std::fs::write(&driver, FORMAT_DRIVER).expect("write format driver");

    let otp = run_format_driver(
        &support::tool_bin(&otp_root, "escript"),
        &[],
        &driver,
        &dir,
        &plt,
        &otp_root,
    );
    let dream = run_format_driver(
        &support::dream_bin(),
        &["escript"],
        &driver,
        &dir,
        &plt,
        &otp_root,
    );
    let _ = std::fs::remove_dir_all(&dir);

    // Sanity: the oracle rendered the opaque type and the contract discrepancy.
    let (otp_out, dream_out) = (otp.stdout, dream.stdout);
    assert!(
        otp_out.contains("erlang:'+'")
            && otp_out.contains("oq_adt:t()")
            && otp_out.contains("Invalid type specification for function oq_use:bad/0"),
        "oracle baseline shifted -- OTP format_warning output:\n{otp_out}"
    );

    assert_eq!(
        dream_out, otp_out,
        "DREAM dialyzer:format_warning/2 on an opaque-type misuse diverged from \
         the pinned OTP (the opaque-type rendering or the re:run line-wrap routes \
         into the DREAM erl_types / re / erl_pp layer, never dialyzer.beam)\n\
         OTP:\n{otp_out}\nDREAM:\n{dream_out}"
    );
    assert_eq!(
        dream.stderr, otp.stderr,
        "DREAM wrote different diagnostics than the pinned OTP"
    );
}

/// Run the format-warning driver escript under `bin` and return its authored
/// output (the formatted warnings), stripping DREAM's INFO tracing.
fn run_format_driver(
    bin: &Path,
    prefix_args: &[&str],
    script: &Path,
    dir: &Path,
    plt: &Path,
    otp_root: &Path,
) -> Observed {
    let out = Command::new(bin)
        .args(prefix_args)
        .arg(script)
        .arg(dir)
        .arg(plt)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn format-warning escript");
    observed_success("format-warning escript", &out)
}
