//! Live `dialyzer:run/1` type-analysis sweep vs OTP 29.0.1.
//!
//! dialyzer is the type checker every serious Erlang/Elixir project runs. It
//! has no Rust BIFs: it runs as real `dialyzer` bytecode on DREAM. This battery
//! drives the *programmatic* API (`dialyzer:run/1`, `dialyzer:plt_info/1`,
//! `dialyzer:format_warning/1`) rather than the `dream dialyzer` CLI launcher --
//! that is the deeper surface, because the launcher differential
//! (`dream_dialyzer_diff.rs`, DT-1..DT-5) pins the boot + arg path and the
//! warning *text* against a prebuilt classic PLT, whereas this exercises a live
//! PLT *build* + a live success-typing *analysis* end to end and diffs the
//! warning *set* (the `{Tag, {File, Location}, _Msg}` shape) against OTP.
//!
//! The work routes through a deep stdlib + dialyzer stack:
//!   - `beam_lib:chunks(F, [debug_info]) -> erl_abstract_code:debug_info` to
//!     crack each `.beam`'s `Dbgi` chunk into Core Erlang (the abstract-code
//!     extraction);
//!   - `dialyzer_typesig` / `erl_types` for the success-typing inference;
//!   - `dialyzer_cplt` (`term_to_binary([compressed])` + `erlang:md5`) for the
//!     PLT write + read;
//!   - `dialyzer_succ_typings` / `dialyzer_contracts` for the contract /
//!     pattern / guard discrepancy detection;
//!   - ETS + `digraph` for dialyzer's internal codeserver + call graph.
//!
//! A divergence anywhere in that stack shows up as a missed discrepancy, a
//! false discrepancy, a wrong flagged location, or a PLT that does not round
//! trip.
//!
//! ## The discrepancy modules
//!
//! `dt_disc` and `dt_match` carry one deliberate discrepancy per category the
//! brief names:
//!   - `dt_disc:bad_call/0` calls `callee/1` (spec'd `integer()`) with an atom
//!     -> `warn_failing_call` (+ the induced `warn_return_no_exit` and the
//!     `warn_contract_types` on `bad_call`'s own now-`none()` success typing);
//!   - `dt_disc:contract_lie/0` is spec'd `-> integer()` but returns a tuple
//!     -> `warn_contract_types` (the spec contradicts the success typing);
//!   - `dt_match` clause `_ -> 20` after `1 -> 10` over a literal `1`
//!     -> `warn_matching` (a clause that can never match);
//!   - `dt_match` guard `is_integer(Y)` over `Y = an_atom`
//!     -> `warn_matching` (a guard test that can never succeed).
//!
//! The PLT is built over two trivial self-contained libs (`lib_a` / `lib_b`),
//! NOT erts/kernel/stdlib: dialyzer's number/integer/tuple lattice lives in
//! `erl_types` (compiled in), not the PLT, so the discrepancies fire against a
//! tiny PLT. `{warnings, [no_unknown]}` suppresses the `erlang:get_module_info`
//! unknown-function note the tiny PLT would otherwise emit. This keeps the whole
//! battery (build + analyze) ~4-5s on DREAM -- fast enough to run by default,
//! unlike the erts-PLT launcher differential which is `#[ignore]`d at minutes.
//!
//! ## Findings
//!
//! Clean sweep. DREAM's live dialyzer is byte-identical to OTP 29.0.1:
//!   - the `plt_build` write path produces a PLT with the same file count
//!     (`plt_info`), and (verified out of band) byte-identical PLT bytes;
//!   - the `succ_typings` analysis finds the SAME warning set -- the same tags
//!     (`warn_contract_types`, `warn_failing_call`, `warn_return_no_exit`,
//!     `warn_matching`) for the SAME MFAs at the SAME `{Line, Col}` locations;
//!   - no discrepancy is missed and no false discrepancy is reported.
//!
//! The comparison is on the warning *set* (tag + basename + location), sorted,
//! so it is robust to ETS / warning-collection order. OTP runs live as a sanity
//! gate -- a baseline shift fails loudly rather than silently re-pinning.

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

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm-cli missing: {bin:?}");
    bin
}

/// The probe modules. `lib_a` / `lib_b` are trivial clean libs the PLT is built
/// over; `dt_disc` / `dt_match` carry the deliberate discrepancies. Each is
/// `(filename, source)`, compiled with the pinned OTP `erlc` (`+debug_info`,
/// which dialyzer requires) so the only variable is the VM that later cracks the
/// `.beam` and runs the analysis.
const PROBE_MODULES: &[(&str, &str)] = &[
    (
        "lib_a.erl",
        "-module(lib_a).\n\
         -export([inc/1]).\n\
         -spec inc(integer()) -> integer().\n\
         inc(X) -> X + 1.\n",
    ),
    (
        "lib_b.erl",
        "-module(lib_b).\n\
         -export([dbl/1]).\n\
         -spec dbl(integer()) -> integer().\n\
         dbl(X) -> X * 2.\n",
    ),
    (
        "dt_disc.erl",
        "-module(dt_disc).\n\
         -export([bad_call/0, contract_lie/0, callee/1]).\n\
         \n\
         -spec callee(integer()) -> integer().\n\
         callee(X) -> X + 1.\n\
         \n\
         -spec bad_call() -> integer().\n\
         bad_call() -> callee(an_atom).\n\
         \n\
         -spec contract_lie() -> integer().\n\
         contract_lie() -> {tuple, here}.\n",
    ),
    (
        "dt_match.erl",
        "-module(dt_match).\n\
         -export([never_match/0, guard_fail/0]).\n\
         \n\
         -spec never_match() -> integer().\n\
         never_match() ->\n\
         \x20   X = 1,\n\
         \x20   case X of\n\
         \x20       1 -> 10;\n\
         \x20       _ -> 20\n\
         \x20   end.\n\
         \n\
         -spec guard_fail() -> ok.\n\
         guard_fail() ->\n\
         \x20   Y = an_atom,\n\
         \x20   if is_integer(Y) -> ok;\n\
         \x20      true -> ok\n\
         \x20   end.\n",
    ),
];

/// The dialyzer driver, run as an escript `main/1`. It builds a PLT over the
/// tiny libs via `plt_build` (the abstract-code extraction + type inference +
/// PLT write path), prints the PLT file count from `plt_info`, then runs a
/// `succ_typings` analysis over the discrepancy modules and prints one
/// `w|<tag>|<basename>|<location>` line per warning -- sorted, so the diff is on
/// the warning *set* not collection order. `{warnings, [no_unknown]}` drops the
/// tiny-PLT `erlang:get_module_info` unknown-function note on both VMs.
const DRIVER: &str = r##"#!/usr/bin/env escript
%%! -noshell
main([Dir]) ->
    J = fun(N) -> filename:join(Dir, N) end,
    Plt = J("battery.plt"),
    [] = dialyzer:run([{analysis_type, plt_build},
                       {output_plt, Plt},
                       {files, [J("lib_a.beam"), J("lib_b.beam")]},
                       {warnings, [no_unknown]}]),
    {ok, Info} = dialyzer:plt_info(Plt),
    io:format("plt_files|~p~n", [length(proplists:get_value(files, Info, []))]),
    Ws = dialyzer:run([{analysis_type, succ_typings},
                       {init_plt, Plt},
                       {files, [J("dt_disc.beam"), J("dt_match.beam")]},
                       {warnings, [no_unknown]}]),
    Lines = lists:sort(
              [lists:flatten(
                 io_lib:format("w|~p|~s|~p",
                               [Tag, filename:basename(F), Loc]))
               || {Tag, {F, Loc}, _Msg} <- Ws]),
    lists:foreach(fun(L) -> io:format("~s~n", [L]) end, Lines),
    io:format("total|~p~n", [length(Ws)]),
    halt(0).
"##;

/// Compile every probe module with the pinned OTP `erlc` (`+debug_info`, which
/// dialyzer requires) into `dir`, and write the driver escript.
fn compile_probes(otp_root: &Path, dir: &Path) -> PathBuf {
    let mut sources: Vec<PathBuf> = Vec::new();
    for (name, src) in PROBE_MODULES {
        let p = dir.join(name);
        std::fs::write(&p, src).expect("write probe .erl");
        sources.push(p);
    }
    let status = Command::new(otp_bin(otp_root, "erlc"))
        .arg("+debug_info")
        .args(&sources)
        .current_dir(dir)
        .status()
        .expect("spawn OTP erlc");
    assert!(status.success(), "OTP erlc failed on the dialyzer probes");

    let driver = dir.join("dt_battery.escript");
    std::fs::write(&driver, DRIVER).expect("write driver escript");
    driver
}

/// Run the driver escript under `bin` (prefixing `escript` for the dream
/// subcommand) and return the result lines, in driver order. A result line is
/// `plt_files|N`, `w|tag|file|loc`, or `total|N`. DREAM emits operator INFO
/// tracing on stdout; only the `|`-bearing result tags are kept (the same shape
/// the xref battery filters on).
fn run_driver(
    bin: &Path,
    prefix_args: &[&str],
    script: &Path,
    dir: &Path,
    otp_root: &Path,
) -> Vec<String> {
    let out = Command::new(bin)
        .args(prefix_args)
        .arg(script)
        .arg(dir)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dialyzer escript");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| {
            (l.starts_with("plt_files|") || l.starts_with("w|") || l.starts_with("total|"))
                && l.contains('|')
        })
        .map(|l| l.to_string())
        .collect()
}

/// The whole live dialyzer battery -- a `plt_build` PLT write over tiny libs,
/// then a `succ_typings` analysis over modules with one deliberate discrepancy
/// per category -- produces an identical warning *set* on DREAM (running the
/// real `dialyzer` bytecode over DREAM's `beam_lib` / abstract-code /
/// `erl_types` / `digraph` / ETS stack) and OTP 29.0.1.
///
/// This is the regression lock for: the live PLT build (abstract-code
/// extraction + type inference + PLT write), `dialyzer:plt_info/1`, and the
/// success-typing discrepancy detection -- `warn_contract_types` (spec
/// contradicts the success typing), `warn_failing_call` (a call that can never
/// return), `warn_return_no_exit` (the induced no-local-return), and
/// `warn_matching` (a clause that can never match + a guard that can never
/// succeed) -- each at the right MFA + `{Line, Col}`.
///
/// It runs by default (not `#[ignore]`d): the PLT is built over two trivial
/// libs, not erts/kernel/stdlib, so the whole battery is ~4-5s on DREAM, unlike
/// the erts-PLT launcher differential (`dream_dialyzer_diff.rs`) which is
/// `#[ignore]`d at minutes.
#[test]
fn dream_dialyzer_live_analysis_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_dialyzer_live_analysis_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let dir = std::env::temp_dir().join(format!(
        "dream-dialyzer-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("mkdir dialyzer temp");

    let driver = compile_probes(&otp_root, &dir);

    // Sanity gate: OTP 29.0.1 must build the PLT and find every discrepancy.
    let otp_lines = run_driver(
        &otp_bin(&otp_root, "escript"),
        &[],
        &driver,
        &dir,
        &otp_root,
    );
    assert!(
        otp_lines.contains(&"plt_files|2".to_string()),
        "sanity: OTP 29.0.1 plt_build did not write a 2-module PLT -- output:\n{}",
        otp_lines.join("\n")
    );
    assert!(
        otp_lines.contains(&"total|6".to_string()),
        "sanity: OTP 29.0.1 succ_typings found an unexpected warning count (the \
         oracle baseline shifted) -- output:\n{}",
        otp_lines.join("\n")
    );

    // The contract: DREAM matches OTP line-for-line across the whole battery --
    // the PLT file count and the full warning set (tag + MFA file + location).
    let dream_lines = run_driver(&dream_bin(), &["escript"], &driver, &dir, &otp_root);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(
        dream_lines,
        otp_lines,
        "DREAM live dialyzer analysis diverged from OTP 29.0.1 (a divergence \
         routes into the DREAM loader / beam_lib / abstract-code / erl_types / \
         digraph / ETS layer, never the dialyzer .beam)\n\
         OTP:\n{}\nDREAM:\n{}",
        otp_lines.join("\n"),
        dream_lines.join("\n")
    );
}
