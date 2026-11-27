//! Differential: what a call trace carries when the traced function's argument
//! register holds a binary MATCH CONTEXT, DREAM vs the pinned OTP 29.
//!
//! The compiler's match-context reuse turns a recursive binary walker's
//! parameter into a live match context rather than a fresh sub-binary. The
//! generated code for
//!
//! ```erlang
//! bs_sum_a(<<H,T/binary>>, Acc) -> bs_sum_a(T, H+Acc);
//! bs_sum_a(<<>>, Acc) -> Acc.
//! ```
//!
//! annotates `{'%',{var_info,{x,0},[accepts_match_context]}}` and ends its
//! recursive clause with `{move,{x,2},{x,0}}` / `{call_only,2,...}`, where
//! `{x,2}` is the context `bs_start_match3` created. So every call after the
//! first is traced with a context in an argument register, not a binary.
//!
//! ## The authority
//!
//! OTP hands the tracer an ORDINARY bitstring of the unconsumed bits.
//! `copy_struct` (`erts/emulator/beam/copy.c`, the `SUB_BITS_SUBTAG` arm)
//! branches on whether the `ErlSubBits`' `orig` is a `BinRef`; when it is not,
//! "we need to copy the underlying data instead of the match context", and
//! copies `sb->end - sb->start` bits into a plain heap bitstring
//! (`HEAP_BITSTRING(hbot, erl_sub_bits_get_base(from_sb), from_sb->start,
//! size)`). `size_object` sizes the same arm as `heap_bits_size(sb->end -
//! sb->start)`. `sb->start` is the live match position -- `erl_bits.c` advances
//! it on every extraction -- so what the tracer gets is exactly the tail that
//! has not been consumed yet. `erts/emulator/test/trace_local_SUITE.erl`'s
//! `bit_syntax_test/0` asserts those terms literally, including the sub-byte
//! `bs_sum_c` walk.
//!
//! What is NOT at issue is the representation. In OTP 29 a match context is not
//! a separate term type: it is an `ErlSubBits` with a mutable flag
//! (`erts/emulator/beam/erl_bits.h`), so it already IS a bitstring. DREAM keeps
//! a distinct internal `MatchContext`, which is a fine private choice as long as
//! one never escapes into a user-visible term. The defect was the escape.
//!
//! ## Why this shape
//!
//! Printing alone does not discriminate: a formatter can render an escaped
//! context as `<<2,3>>` and look like agreement. The probe therefore asks the
//! questions that separate a context from a bitstring -- `is_binary/1`,
//! `bit_size/1`, `term_to_binary/1` round-trip, `=:=` against the literal the
//! trace should be carrying, and an ORDER comparison against an atom, which is
//! the one that reaches general term ordering. It asserts on the SECOND call:
//! the first still carries the caller's original binary and agrees even with the
//! defect present. `bs_sum_c` walks 4 bits at a time so a non-byte-aligned tail
//! is covered next to the byte-aligned one.
//!
//! The second half drives the same call under a match SPEC whose guard order-
//! compares the argument. That list is consumed by the match-spec evaluator
//! inside the TRACED process, before any message is built, so it is a second,
//! independent consumer of the same published argument list.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// The probe. Every line prints one verdict; nothing else is compared.
const PROBE_SRC: &str = r#"-module(dream_trace_ctx_probe).
-export([main/0, bs_sum_a/2, bs_sum_c/2]).

%% The shape that puts a match context in an argument register.
bs_sum_a(<<H,T/binary>>, Acc) -> bs_sum_a(T, H+Acc);
bs_sum_a(<<>>, Acc) -> Acc.

%% Same, but 4 bits at a time, so the tail is not byte-aligned.
bs_sum_c(<<H:4,T/bits>>, Acc) -> bs_sum_c(T, H+Acc);
bs_sum_c(<<>>, Acc) -> Acc.

t(F) -> try F() of V -> V catch C:R -> {C,R} end.

main() ->
    message_verdicts(),
    match_spec_verdicts(),
    io:format("done~n"),
    halt(0).

%% What the TRACER receives.
message_verdicts() ->
    Self = self(),
    Slave = spawn(fun() ->
                          receive go -> ok end,
                          6 = bs_sum_a(<<1,2,3>>, 0),
                          26 = bs_sum_c(<<3:4,5:4,7:4,11:4>>, 0),
                          Self ! done
                  end),
    erlang:trace(Slave, true, [call]),
    erlang:trace_pattern({?MODULE,'_','_'}, [], [local]),
    Slave ! go,
    receive done -> ok after 20000 -> io:format("TIMEOUT~n") end,
    collect(1),
    erlang:trace_pattern({?MODULE,'_','_'}, false, [local]),
    ok.

collect(N) ->
    receive
        {trace, _P, call, {_,F,[Arg|_]}} ->
            io:format("~p ~p print     = ~p~n",
                      [N, F, t(fun() -> lists:flatten(io_lib:format("~p", [Arg])) end)]),
            io:format("~p ~p is_binary = ~p~n", [N, F, t(fun() -> is_binary(Arg) end)]),
            io:format("~p ~p is_bitstr = ~p~n", [N, F, t(fun() -> is_bitstring(Arg) end)]),
            io:format("~p ~p bit_size  = ~p~n", [N, F, t(fun() -> bit_size(Arg) end)]),
            %% The comparison: an internal value reaching general term ordering.
            io:format("~p ~p cmp_atom  = ~p~n", [N, F, t(fun() -> Arg < an_atom end)]),
            io:format("~p ~p cmp_int   = ~p~n", [N, F, t(fun() -> Arg > 0 end)]),
            io:format("~p ~p eq_lit    = ~p~n", [N, F, t(fun() -> Arg =:= <<2,3>> end)]),
            io:format("~p ~p roundtrip = ~p~n",
                      [N, F, t(fun() -> binary_to_term(term_to_binary(Arg)) =:= Arg end)]),
            io:format("~p ~p to_list   = ~p~n", [N, F, t(fun() -> binary_to_list(Arg) end)]),
            collect(N + 1)
    after 500 -> ok
    end.

%% What the MATCH SPEC evaluator sees. The guard order-compares the argument,
%% and it runs inside the traced process against the same published list.
match_spec_verdicts() ->
    Self = self(),
    Sink = spawn(fun() -> sink(0) end),
    Slave = spawn(fun() ->
                          receive go -> ok end,
                          Self ! {sum, t(fun() -> bs_sum_a(<<1,2,3>>, 0) end)}
                  end),
    Ref = erlang:monitor(process, Slave),
    erlang:trace(Slave, true, [call, {tracer, Sink}]),
    MS = [{['$1','_'], [{'<', '$1', an_atom}], []}],
    erlang:trace_pattern({?MODULE,bs_sum_a,2}, MS, [local]),
    Slave ! go,
    Sum = receive {sum, V} -> V after 20000 -> no_result end,
    Down = receive {'DOWN', Ref, _, _, Why} -> Why after 5000 -> still_alive end,
    erlang:trace_pattern({?MODULE,bs_sum_a,2}, false, [local]),
    exit(Sink, kill),
    io:format("ms guard sum      = ~p~n", [Sum]),
    io:format("ms guard exit     = ~p~n", [Down]),
    ok.

sink(N) -> receive _ -> sink(N + 1) end.
"#;

fn run(binary: PathBuf, dream: bool, otp_root: &Path, dir: &Path) -> String {
    let mut command = Command::new(binary);
    if dream {
        command.arg("erl");
    }
    let out = command
        .args(["-noshell", "-pa"])
        .arg(dir)
        .args(["-eval", "dream_trace_ctx_probe:main()."])
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off")
        .output()
        .expect("run probe");
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn dream_traced_match_context_argument_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("trace-match-context");
    let erlc = otp_root.join("bin").join("erlc");
    support::erlc(&erlc, &dir, &[("dream_trace_ctx_probe", PROBE_SRC)]);

    let oracle = run(otp_root.join("bin").join("erl"), false, &otp_root, &dir);
    let oracle_verdicts = support::verdicts(&oracle, "=");

    // State the oracle's own claim explicitly, on the SECOND `bs_sum_a` call --
    // the first still carries the caller's original binary, so it would agree
    // even with the defect present and proves nothing. Without these the
    // comparison below would still pass if a future OTP started publishing
    // something other than a plain bitstring.
    for expected in [
        "2 bs_sum_a print     = \"<<2,3>>\"",
        "2 bs_sum_a is_binary = true",
        "2 bs_sum_a bit_size  = 16",
        "2 bs_sum_a cmp_atom  = false",
        "2 bs_sum_a eq_lit    = true",
        "2 bs_sum_a roundtrip = true",
        "2 bs_sum_a to_list   = [2,3]",
        // The sub-byte tail: a bitstring, not a binary.
        "6 bs_sum_c is_binary = false",
        "6 bs_sum_c is_bitstr = true",
        "6 bs_sum_c bit_size  = 12",
        // The match-spec guard runs against the same list and the traced call
        // completes normally.
        "ms guard sum      = 6",
        "ms guard exit     = normal",
    ] {
        assert!(
            oracle_verdicts.contains(expected),
            "the pinned OTP oracle must report {expected:?}; it said:\n{oracle_verdicts}"
        );
    }

    let dream = run(support::dream_bin(), true, &otp_root, &dir);
    assert_eq!(
        support::verdicts(&dream, "="),
        oracle_verdicts,
        "a traced call whose argument register holds a live match context must \
         publish the same ordinary bitstring OTP publishes, to the tracer and to \
         the match-spec evaluator alike, and comparing it must neither raise nor \
         abort the VM.\n\
         DREAM raw output:\n{dream}"
    );
}

#[test]
fn scalar_match_consumers_match_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("scalar-match-consumer");
    std::fs::write(
        dir.join("binary_match_admission.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("binary_match_admission"),
    )
    .expect("stage pinned binary-match fixture");
    std::fs::write(
        dir.join("bin_match.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("bin_match"),
    )
    .expect("stage pinned binary-match caller");

    let run = |dream: bool| {
        let binary = if dream {
            support::dream_bin()
        } else {
            support::tool_bin(&otp_root, "erl")
        };
        let mut command = Command::new(binary);
        if dream {
            command.arg("erl");
        }
        command
            .args(["+S", "1", "-noshell", "-pa"])
            .arg(&dir)
            .args([
                "-eval",
                "io:format(\"~0p~n\", [{binary_match_admission:scalar_match_probe(), bin_match:scalar_external(<<1:32,2:32>>, 4)}]), halt(0).",
            ])
            .env("DREAMVM_OTP_ROOT", &otp_root)
            .env("RUST_LOG", "off");
        let output = support::run_bounded(command, Duration::from_secs(45));
        assert!(
            output.status.success() && !output.timed_out,
            "scalar match probe failed: status {}, timeout {}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            output.timed_out,
            output.stdout,
            output.stderr,
        );
        output.stdout
    };

    let otp = run(false);
    assert!(
        otp.contains("{3,<<3:2>>}")
            && otp.contains(",3000,1119000,")
            && otp.contains(",20000,1,{6000,<<>>}")
            && otp.ends_with("},12}\n"),
        "pinned OTP did not execute the expected scalar match paths: {otp}"
    );
    let dream = run(true);
    assert_eq!(dream, otp, "scalar match output differs from pinned OTP");
}
