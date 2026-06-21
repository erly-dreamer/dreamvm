//! Differential test of `io_lib:format` term-pretty-printing line-wrapping vs
//! OTP 29.0.1 -- the multi-line `~p`/`~P`/`~W` cases the sweep battery
//! (`dream_io_lib_format_sweep_diff.rs`) cannot carry because its result lines
//! are single-line `Idx|Body` records.
//!
//! ## Why a separate file
//!
//! When a term is wider than the line length (80 cols by default),
//! `io_lib_pretty` breaks it across lines with a specific indentation/break
//! algorithm. That algorithm -- and depth truncation (`~P`/`~W`) on wide nested
//! terms -- is the crash-report-body case: every supervisor crash, every
//! `error_logger`/`logger` report with a deep stacktrace, and every
//! `io:format("~p", [BigTerm])` on a wide structure flows through it. Two prior
//! lanes flagged column-wrapping in crash-report bodies as a residual `~p`
//! divergence; this battery proves the wrapping algorithm itself is
//! byte-faithful (the only divergence prior lanes saw was atom-keyed map order
//! flowing *through* a wrapped term -- a pinned known-divergence, see
//! `docs/process/backlog.md`).
//!
//! ## Surface covered (all confirmed byte-identical, OTP 29.0.1, 2026-06-21)
//!
//! Wide tuples (50 elements) forcing a break; deeply-nested tuples (30 deep);
//! `~P`/`~W` depth truncation on wide + deep terms; realistic stacktrace terms;
//! column-shifted wrapping (a prefix pushes the break to a different column);
//! big binaries; long printable strings; wide atom lists; nested lists of
//! lists; the `~p`-vs-`~w` flat-vs-wrapped distinction.
//!
//! ## Deliberately map-free
//!
//! Every case avoids atom-keyed maps: their print order is OTP's per-run
//! atom-table-index order, which has no portable oracle (pinned
//! known-divergence). Integer-keyed maps (term order == OTP storage order) are
//! safe and one is included to exercise a map inside a wrapped structure.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The `mise`-pinned OTP install root. `None` when not installed (CI without
/// `mise install` skips rather than fails).
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_escript(otp_root: &Path) -> PathBuf {
    otp_root.join("bin").join("escript")
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm-cli missing: {bin:?}");
    bin
}

/// One case: a format string and an Erlang term literal for the args list. The
/// expected output is taken live from OTP 29.0.1 as the oracle; DREAM must match
/// it byte-for-byte. (We do not pin the multi-line strings as constants -- the
/// live OTP run is the authority and keeps the test robust to whitespace.)
struct Case {
    fmt: &'static str,
    args: &'static str,
}

const fn c(fmt: &'static str, args: &'static str) -> Case {
    Case { fmt, args }
}

#[rustfmt::skip]
const CASES: &[Case] = &[
    // wide tuple (50 elements) -- forces a line break
    c("~p", "[list_to_tuple(lists:seq(1,50))]"),
    c("~w", "[list_to_tuple(lists:seq(1,50))]"),
    // wide list -- the canonical wrap case
    c("~p", "[lists:seq(1,40)]"),
    // deeply nested tuple (30 deep)
    c("~p", "[lists:foldl(fun(N,A) -> {N,A} end, base, lists:seq(1,30))]"),
    // depth truncation on a deep term
    c("~P", "[lists:foldl(fun(N,A) -> {N,A} end, base, lists:seq(1,30)), 10]"),
    c("~W", "[lists:foldl(fun(N,A) -> {N,A} end, base, lists:seq(1,30)), 10]"),
    c("~P", "[list_to_tuple(lists:seq(1,50)), 3]"),
    // realistic stacktrace term (the crash-report-body case)
    c("~p", "[[{my_module,my_function,[arg1,arg2,{tuple,arg,here}],\
              [{file,\"src/my_module.erl\"},{line,142}]},\
             {gen_server,handle_call,3,[{file,\"gen_server.erl\"},{line,1234}]},\
             {proc_lib,init_p_do_apply,3,[{file,\"proc_lib.erl\"},{line,240}]}]]"),
    c("~P", "[[{my_module,my_function,[arg1,arg2,{tuple,arg,here}],\
              [{file,\"src/my_module.erl\"},{line,142}]},\
             {gen_server,handle_call,3,[{file,\"gen_server.erl\"},{line,1234}]}], 5]"),
    // column-shifted: a prefix pushes the first break to a different column
    c("Error in handler: ~p", "[lists:seq(1,40)]"),
    c("    ~p", "[lists:foldl(fun(N,A) -> {N,A} end, base, lists:seq(1,20))]"),
    // big binary + long string (printable heuristic + wrap)
    c("~p", "[list_to_binary(lists:seq(1,60))]"),
    c("~p", "[lists:duplicate(120, $x)]"),
    // wide atom list
    c("~p", "[[list_to_atom(\"atom_number_\"++integer_to_list(N)) || N <- lists:seq(1,20)]]"),
    // nested lists of lists
    c("~p", "[[[[[[1,2,3],[4,5,6]],[[7,8,9],[10,11,12]]]]]]"),
    // integer-keyed map inside a wrapped structure (map order is safe here)
    c("~p", "[{outer, #{1 => a, 2 => b, 3 => c}, lists:seq(1,30)}]"),
    // mixed deep structure with an improper tail
    c("~p", "[{outer,[{a,[1,2,3]},{b,\"string value here\"},{c,{nested,tuple,structure}}],\
             <<\"binary data\">>,[improper|tail]}]"),
];

/// Build an escript that renders every case and prints it inside unambiguous
/// `<<<N>>>...<<<END>>>` markers so the multi-line bodies survive parsing.
fn build_escript() -> String {
    let mut body = String::from("#!/usr/bin/env escript\n%%! -noshell\nmain(_) ->\n");
    for (i, case) in CASES.iter().enumerate() {
        body.push_str(&format!(
            "    io:format(\"<<<{i}>>>~ts<<<END>>>~n\", \
             [unicode:characters_to_binary(io_lib:format(\"{}\", {}))]),\n",
            case.fmt, case.args
        ));
    }
    body.push_str("    halt(0).\n");
    body
}

fn write_escript(body: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!(
        "dream-io-pretty-wrap-{}-{nanos}.escript",
        std::process::id()
    ));
    std::fs::write(&p, body).expect("write escript");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = std::fs::metadata(&p).expect("stat escript").permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&p, perm).expect("chmod escript");
    }
    p
}

/// Split the marker-delimited output into a vec of `(index, body)` so the
/// multi-line bodies are compared exactly (including the internal newlines and
/// continuation indentation -- the whole point of the wrap test).
fn parse_blocks(stdout: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut rest = stdout;
    while let Some(open) = rest.find("<<<") {
        let after_open = &rest[open + 3..];
        let Some(close_idx) = after_open.find(">>>") else {
            break;
        };
        let idx_str = &after_open[..close_idx];
        // The END marker also starts with `<<<`; skip it -- a real case marker
        // is a bare integer.
        if let Ok(idx) = idx_str.parse::<usize>() {
            let body_start = &after_open[close_idx + 3..];
            if let Some(end) = body_start.find("<<<END>>>") {
                out.push((idx, body_start[..end].to_string()));
                rest = &body_start[end + "<<<END>>>".len()..];
                continue;
            }
        }
        rest = &after_open[close_idx + 3..];
    }
    out
}

fn run(bin: &Path, prefix_args: &[&str], script: &Path, otp_root: &Path) -> Vec<(usize, String)> {
    let mut cmd = Command::new(bin);
    cmd.args(prefix_args)
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off");
    let out = cmd.output().expect("spawn pretty-wrap escript");
    parse_blocks(&String::from_utf8_lossy(&out.stdout))
}

/// The `io_lib_pretty` line-wrapping + depth-truncation algorithm renders
/// byte-for-byte identically on DREAM (`dream escript`, the real bytecode +
/// erly format-engine path running OTP's own `io_lib_pretty.beam`) and OTP
/// 29.0.1 (`escript`) across wide tuples, deep nesting, `~P`/`~W` depth limits,
/// stacktrace terms, and column-shifted breaks. This locks in the
/// crash-report-body pretty-printer against regression.
#[test]
fn dream_io_lib_pretty_wrap_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_io_lib_pretty_wrap_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let script = write_escript(&build_escript());

    // OTP is the live oracle: collect its rendering of every case.
    let otp_blocks = run(&otp_escript(&otp_root), &[], &script, &otp_root);
    assert_eq!(
        otp_blocks.len(),
        CASES.len(),
        "OTP did not render every wrap case (got {} of {})",
        otp_blocks.len(),
        CASES.len()
    );

    // DREAM must match OTP byte-for-byte on every case.
    let dream_blocks = run(&dream_bin(), &["escript"], &script, &otp_root);
    let _ = std::fs::remove_file(&script);

    assert_eq!(
        dream_blocks.len(),
        otp_blocks.len(),
        "DREAM rendered {} wrap blocks, OTP rendered {}",
        dream_blocks.len(),
        otp_blocks.len()
    );

    for ((di, db), (oi, ob)) in dream_blocks.iter().zip(otp_blocks.iter()) {
        assert_eq!(di, oi, "case index mismatch (DREAM {di} vs OTP {oi})");
        assert_eq!(
            db, ob,
            "case {di} ({} / {}): DREAM pretty-print wrapping diverged from OTP 29.0.1\n\
             DREAM:\n{db}\n--- OTP:\n{ob}",
            CASES[*di].fmt, CASES[*di].args
        );
    }
}
