//! Differential: `call_time` / `call_memory` for an MFA served by an interpreter
//! INTERCEPT, DREAM vs the pinned OTP 29.
//!
//! `erlang:put/2`, `persistent_term:get/1`, `code:which/1`, `file:read_file/1`
//! and the rest of the ordered intercept chain are ordinary exported functions
//! to OTP: `erts_set_trace_pattern` arms them like any other, and `tprof` /
//! `eprof` report them. DREAM already counted them (`call_count`) and reported
//! the `call` event, but opened neither per-process cursor, so
//! `trace_info({erlang, put, 2}, call_time)` answered `{call_time, []}` where
//! OTP answers a row. An empty list is not a small number: `tprof`'s
//! `combine_trace` drops absent rows, so the function disappears from the
//! profile rather than reporting zero.
//!
//! ## Why the seam could not just open a cursor
//!
//! Which arm of the chain claims an MFA is only decidable by running it, so the
//! trace seam fires AFTER the intercept body. Both cursor classes work by
//! flushing the previously-active MFA and leaving a new one open, so opening one
//! late charges the caller with this call's cost and then charges this MFA with
//! the caller's next span. That is why the classes were skipped rather than
//! charged late.
//!
//! The seam does not need a cursor. The pre-chain snapshot already records the
//! call's opening edge (it exists to capture the arguments before the body can
//! overwrite them), and the seam is the closing edge, so a finished call has
//! both ends in hand: charge the interval directly, flush the caller as of the
//! OPENING edge, and re-arm it at the closing one. That is what OTP's
//! `erts_trace_call_acc` / `erts_call_trace_return` pair does across two
//! breakpoint events, expressed as one.
//!
//! ## What this pins, and what it deliberately does not
//!
//! `wrap/2` conses once per iteration AND calls the intercepted MFA once per
//! iteration; `build/2` is the same loop with no intercepted call. Their word
//! totals must be equal: that is what proves the intercept's interval is
//! EXCLUDED from its caller's rather than folded into it. A double charge would
//! show up as `wrap` exceeding `build`.
//!
//! Two values are deliberately outside the compared set:
//!
//! * The `call_time` MICROSECONDS. OTP reported `erlang:put/2` as both charged
//!   and uncharged across runs of this very probe, because the call is faster
//!   than its clock's resolution. The per-pid COUNT in the `call_time` registry
//!   is the stable half, and a count of 5 there is what proves the class opened
//!   a row at all.
//! * The intercept's allocated WORDS. OTP charges what the native body
//!   allocated (3 words for these five `erlang:put/2` calls); DREAM's word
//!   counter only observes interpreter data-construction opcodes, so a body
//!   that allocates in Rust contributes 0. That is the separate, already
//!   registered `call_memory` gap, and it applies to every native BIF, not to
//!   intercepts specifically. It is asserted here per-engine so that closing
//!   that gap fails this test rather than silently passing it.

mod support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::Command;

const PROBE_SRC: &str = r#"-module(dream_intercept_profile_probe).
-export([main/0, wrap/2, build/2, args/1]).
-compile({no_inline, [wrap/2, build/2, args/1]}).

args(F) -> [F, []].

%% Conses once per iteration AND calls an intercepted MFA once per iteration.
wrap(0, Acc) -> Acc;
wrap(N, Acc) ->
    _ = erlang:put(k, N),
    wrap(N - 1, [N | Acc]).

%% The same loop with NO intercepted call: the control for the caller's own
%% allocation, so a double charge is visible as a difference.
build(0, Acc) -> Acc;
build(N, Acc) -> build(N - 1, [N | Acc]).

line(L, V) -> io:format("~s -> ~w~n", [L, V]).

only([X]) -> X;
only(L) -> L.
count({call_memory, L}) -> only([C || {_P, C, _W} <- L]);
count({call_time, L})   -> only([C || {_P, C, _S, _U} <- L]);
count(X) -> X.
words({call_memory, L}) -> only([W || {_P, _C, W} <- L]);
words(X) -> X.

run(Kind, MFAs, Drive) ->
    [erlang:trace_pattern(M, true, [Kind]) || M <- MFAs],
    _ = erlang:trace(self(), true, [call]),
    _ = Drive(),
    R = [erlang:trace_info(M, Kind) || M <- MFAs],
    _ = erlang:trace(self(), false, [call]),
    [erlang:trace_pattern(M, false, [Kind]) || M <- MFAs],
    R.

main() ->
    Put = {erlang, put, 2},
    Wrap = {?MODULE, wrap, 2},
    [MW, MP] = run(call_memory, [Wrap, Put], fun() -> wrap(5, []) end),
    [MB] = run(call_memory, [{?MODULE, build, 2}], fun() -> build(5, []) end),
    [TW, TP] = run(call_time, [Wrap, Put], fun() -> wrap(5, []) end),

    %% `erlang:apply/2` is intercept-served too, and it is the one entry a
    %% dynamic `apply(M, F, A)` lands on. All three classes must agree on 1:
    %% the entry has exactly one owner. `eprof:profile/2` runs its workload as
    %% `erlang:apply(erlang, apply, [Fun, []])`, so this row is the one it reads.
    A2 = {erlang, apply, 2},
    M = list_to_atom("erlang"),
    F = list_to_atom("apply"),
    Dyn = fun() -> apply(M, F, args(fun() -> 1 end)) end,
    [CA] = run(call_count, [A2], Dyn),
    [TA] = run(call_time, [A2], Dyn),
    [MA] = run(call_memory, [A2], Dyn),
    %% The STATIC form compiles to `i_apply_fun`, never reaches the export
    %% entry, and must stay absent from the table entirely.
    [SA] = run(call_time, [A2], fun() -> erlang:apply(fun() -> 1 end, []) end),

    %% The intercepted MFA is counted by both classes, not absent from them.
    line("mem_count_put", count(MP)),
    line("time_count_put", count(TP)),
    %% ... and its caller is counted normally alongside it.
    line("mem_count_wrap", count(MW)),
    line("time_count_wrap", count(TW)),
    %% The caller's words are its OWN: equal to the same loop with no
    %% intercepted call in it.
    line("mem_words_wrap", words(MW)),
    line("mem_words_build_control", words(MB)),
    line("dyn_apply2_call_count", CA),
    line("dyn_apply2_time_count", count(TA)),
    line("dyn_apply2_mem_count", count(MA)),
    line("static_apply2_absent", SA),
    %% Outside the compared set; see the module docs.
    line("engine_specific_mem_words_put", words(MP)),
    io:format("done -> ok~n"),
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
        .args(["-eval", "dream_intercept_profile_probe:main()."])
        .env("DREAM_OTP_ROOT", otp_root)
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

/// The probe's verdict lines, minus the one value that is legitimately
/// engine-specific (asserted separately, per engine).
fn verdicts(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|line| line.contains(" -> "))
        .filter(|line| !line.starts_with("engine_specific_"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn engine_specific(text: &str, label: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| line.starts_with(label))
        .unwrap_or_else(|| panic!("probe did not print {label}:\n{text}"))
        .to_string()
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
fn an_intercepted_mfa_is_charged_by_both_profile_classes() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("intercept-profile-charge");
    compile(
        &otp_root.join("bin").join("erlc"),
        &dir,
        "dream_intercept_profile_probe",
        PROBE_SRC,
    );

    let oracle_text = run(erl_command(
        otp_root.join("bin").join("erl"),
        false,
        &otp_root,
        &dir,
    ));
    let oracle = verdicts(&oracle_text);

    // State the oracle's own claim, so a future OTP that changed one of these
    // fails here rather than letting the comparison below pass while silently
    // testing something else.
    for expected in [
        "mem_count_put -> 5",
        "time_count_put -> 5",
        "mem_count_wrap -> 6",
        "time_count_wrap -> 6",
        // Equal to each other: the intercept's own allocation is not folded
        // into its caller's span.
        "mem_words_wrap -> 10",
        "mem_words_build_control -> 10",
        // One entry, one owner: the dynamic route counts once in every class.
        "dyn_apply2_call_count -> {call_count,1}",
        "dyn_apply2_time_count -> 1",
        "dyn_apply2_mem_count -> 1",
        // The static route never reaches the export entry at all.
        "static_apply2_absent -> {call_time,[]}",
        "done -> ok",
    ] {
        assert!(
            oracle.contains(expected),
            "OTP oracle drifted: expected {expected:?}\nOTP said:\n{oracle}"
        );
    }

    let dream_text = run(erl_command(support::dream_bin(), true, &otp_root, &dir));
    assert_eq!(
        verdicts(&dream_text),
        oracle,
        "an intercepted MFA must be charged by both profile classes, and must \
         not be charged to its caller\n=== DREAM ===\n{dream_text}\n=== ORACLE \
         ===\n{oracle_text}"
    );

    // The one value that is not expected to agree yet: OTP counts words the
    // native body allocated, DREAM's counter only sees interpreter-built data.
    // Registered as the `call_memory`-native-words gap, which is not specific to
    // intercepts. When it closes, DREAM's line becomes OTP's and this fails.
    assert_eq!(
        engine_specific(&oracle_text, "engine_specific_mem_words_put"),
        "engine_specific_mem_words_put -> 3",
        "OTP oracle drifted on the native-allocation column\n{oracle_text}"
    );
    assert_eq!(
        engine_specific(&dream_text, "engine_specific_mem_words_put"),
        "engine_specific_mem_words_put -> 0",
        "DREAM's native-allocation column moved; if `call_memory` learned to \
         count words allocated inside a native body, retire the registered gap \
         and make this equal OTP's 3\n{dream_text}"
    );
}
