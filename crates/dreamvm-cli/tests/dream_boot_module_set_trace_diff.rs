//! Differential: which modules are loaded when a trace pattern is installed,
//! DREAM vs the pinned OTP 29.
//!
//! A trace pattern covers the code that is loaded when `trace_pattern/3` runs
//! and no more (`erts_set_trace_pattern` resolves it against
//! `erts_active_code_ix()`; see `dream_trace_pattern_code_load_diff`). That
//! rule makes a difference in the two engines' BOOT module sets directly
//! observable: a pattern installed at the top of a script covers a module on
//! one engine and not the other, purely because one booted with it loaded.
//!
//! DREAM serves `io` and `rand` natively, so nothing dispatches through their
//! `.beam` and the code server never loads them. OTP's boot does load both.
//! Everything downstream of the load agrees exactly -- this is a boot module
//! set difference, NOT a trace-layer or a natively-served-module defect, and
//! the second half of this probe is what says so.
//!
//! ## What is compared
//!
//! **The disagreement, asserted to persist.** `code:is_loaded(io)` is `true` on
//! OTP and `false` on DREAM at boot, and a `{io, format, 2}` pattern installed
//! at that moment matches 1 on OTP and 0 on DREAM. Asserted to still differ, so
//! closing the gap fails this test and retires the register row with the fix.
//!
//! **The agreement, asserted row for row.** After `code:ensure_loaded(io)` both
//! engines match the same function count, install the same breakpoint, read
//! back `{call_count, 0}`, and count the next call. Nothing about serving a
//! module natively makes it untraceable; it only has to be loaded first, which
//! is the same rule OTP follows.
//!
//! **The boot-set difference is enumerated, not assumed.** The probe reports
//! which of a fixed list of common modules each engine has NOT loaded, so the
//! register row can name the exact set rather than gesturing at "some
//! natively-served modules", and so a future DREAM that stops loading a third
//! module fails here instead of silently widening the gap.
//!
//! `{io, '_', '_'}` is deliberately NOT probed: arming a `call_count`
//! breakpoint across all of `io` takes the pinned OTP's own `io:format/2`
//! output path down mid-probe, so the shape measures the harness rather than
//! the semantics.

mod support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::Command;

const PROBE_SRC: &str = r#"-module(dream_boot_module_probe).
-export([main/0]).

line(Label, Value) -> io:format("~s|~w~n", [Label, Value]).

%% Install a pattern, read it back, then remove it. Reports both halves,
%% because a match count of 1 with a `false` read-back would mean something
%% different from either alone.
pattern(Mfa) ->
    Matched = erlang:trace_pattern(Mfa, true, [call_count]),
    Info = erlang:trace_info(Mfa, call_count),
    _ = erlang:trace_pattern(Mfa, false, [call_count]),
    {matched, Matched, info, Info}.

%% A fixed list rather than `code:all_loaded/0`: the two engines' full loaded
%% sets differ in ways that have nothing to do with this row (boot scripts,
%% embedded archives), and an unstable list would make the comparison noise.
probed_modules() ->
    [array, base64, binary, calendar, code, counters, crypto, dict, digraph,
     erl_eval, erl_parse, erlang, error_handler, ets, file, filename, init, io,
     io_lib, lists, maps, math, orddict, ordsets, os, persistent_term,
     proplists, queue, rand, re, sets, sofs, string, timer, unicode].

main() ->
    %% --- the boot module set ---------------------------------------------
    NotLoaded = [M || M <- probed_modules(), code:is_loaded(M) =:= false],
    line("a_not_loaded_at_boot", lists:sort(NotLoaded)),

    %% --- a pattern installed before first use ----------------------------
    line("b_io_loaded_at_boot", code:is_loaded(io) =/= false),
    line("c_pattern_before_load", pattern({io, format, 2})),

    %% --- and after the module is loaded on demand ------------------------
    line("d_ensure_loaded", code:ensure_loaded(io)),
    line("e_io_loaded_after", code:is_loaded(io) =/= false),
    line("f_pattern_after_load", pattern({io, format, 2})),

    %% The breakpoint really counts once installed.
    _ = erlang:trace_pattern({io, format, 2}, true, [call_count]),
    io:format("", []),
    line("g_count_after_one_call", erlang:trace_info({io, format, 2}, call_count)),
    _ = erlang:trace_pattern({io, format, 2}, false, [call_count]),

    io:format("done|ok~n"),
    halt(0).
"#;

fn compile(erlc: &Path, out_dir: &Path, name: &str, source: &str) {
    let path = out_dir.join(format!("{name}.erl"));
    std::fs::write(&path, source).expect("write probe source");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(out_dir)
        .arg(&path)
        .status()
        .expect("run erlc");
    assert!(status.success(), "the pinned erlc must compile {name}.erl");
}

fn erl_command(binary: PathBuf, dream: bool, otp_root: &Path, dir: &Path) -> Command {
    let mut command = Command::new(binary);
    if dream {
        command.arg("erl");
    }
    command
        .args(["-noshell", "-pa"])
        .arg(dir)
        .args(["-eval", "dream_boot_module_probe:main()."])
        .env("DREAM_OTP_ROOT", otp_root)
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

fn rows(text: &str) -> Vec<(String, String)> {
    text.lines()
        .map(str::trim)
        .filter_map(|line| line.split_once('|'))
        .filter(|(tag, _)| {
            !tag.is_empty() && tag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
        .map(|(tag, value)| (tag.to_string(), value.to_string()))
        .collect()
}

fn row<'a>(rows: &'a [(String, String)], tag: &str) -> &'a str {
    rows.iter()
        .find(|(row_tag, _)| row_tag == tag)
        .map(|(_, value)| value.as_str())
        .unwrap_or_else(|| panic!("transcript must carry a `{tag}` row"))
}

fn run(mut command: Command) -> String {
    let out = command.output().expect("run probe");
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn a_natively_served_module_is_traceable_once_loaded_but_boots_unloaded() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("boot-module-set-trace");
    compile(
        &otp_root.join("bin").join("erlc"),
        &dir,
        "dream_boot_module_probe",
        PROBE_SRC,
    );

    let oracle_text = run(erl_command(
        otp_root.join("bin").join("erl"),
        false,
        &otp_root,
        &dir,
    ));
    let otp = rows(&oracle_text);

    // State the oracle's own claim, so a future OTP that changed one of these
    // semantics fails here rather than letting the comparison below pass while
    // silently testing something else.
    assert_eq!(
        row(&otp, "b_io_loaded_at_boot"),
        "true",
        "pinned OTP must boot with `io` loaded:\n{oracle_text}"
    );
    assert_eq!(
        row(&otp, "c_pattern_before_load"),
        "{matched,1,info,{call_count,0}}",
        "pinned OTP must install a call_count breakpoint on `io:format/2` \
         straight away:\n{oracle_text}"
    );
    assert_eq!(row(&otp, "done"), "ok", "OTP probe did not finish");

    let dream_text = run(erl_command(support::dream_bin(), true, &otp_root, &dir));
    let dream = rows(&dream_text);
    assert_eq!(row(&dream, "done"), "ok", "DREAM probe did not finish");

    // --- REGISTERED DIVERGENCE: DREAM's boot module set --------------------
    // `io` and `rand` are served natively, so nothing dispatches through their
    // `.beam` and the code server never loads them at boot.
    assert_eq!(
        row(&dream, "a_not_loaded_at_boot"),
        "[array,base64,calendar,crypto,dict,digraph,io,math,rand,re,sofs,string,timer]",
        "DREAM's unloaded-at-boot set changed. If a module LEFT the list the gap \
         narrowed -- update the register row. If one JOINED it, the gap widened \
         and needs a reason.\n{dream_text}"
    );
    assert_eq!(
        row(&otp, "a_not_loaded_at_boot"),
        "[array,base64,calendar,crypto,dict,digraph,math,re,sofs,string,timer]",
        "pinned OTP's unloaded-at-boot set changed; re-derive the difference \
         before editing the register row.\n{oracle_text}"
    );
    assert_eq!(
        row(&dream, "b_io_loaded_at_boot"),
        "false",
        "DREAM now boots with `io` loaded. That is good news: retire the boot \
         module set row from docs/reference/otp-parity-gaps.md and fold these \
         rows back into the comparison below.\n{dream_text}"
    );
    assert_eq!(
        row(&dream, "c_pattern_before_load"),
        "{matched,0,info,{call_count,false}}",
        "DREAM's pattern-before-load answer changed shape. Re-characterise it \
         before updating this expectation.\n{dream_text}"
    );

    // --- AGREEMENT: nothing about serving a module natively makes it
    // untraceable. Once loaded, every row matches OTP exactly.
    for tag in [
        "d_ensure_loaded",
        "e_io_loaded_after",
        "f_pattern_after_load",
        "g_count_after_one_call",
    ] {
        assert_eq!(
            row(&dream, tag),
            row(&otp, tag),
            "`{tag}` must match OTP once the module is loaded\n\
             === DREAM ===\n{dream_text}\n=== ORACLE ===\n{oracle_text}"
        );
    }
    // ... and state what that agreement IS, so the rows above cannot both drift
    // into agreeing on something wrong.
    assert_eq!(
        row(&dream, "f_pattern_after_load"),
        "{matched,1,info,{call_count,0}}",
        "a loaded `io` must accept the breakpoint on both engines\n{dream_text}"
    );
    assert_eq!(
        row(&dream, "g_count_after_one_call"),
        "{call_count,1}",
        "the installed breakpoint must count the next call on both engines\n{dream_text}"
    );
}
