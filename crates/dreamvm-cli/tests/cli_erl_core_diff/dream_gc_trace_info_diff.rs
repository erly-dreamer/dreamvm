//! Differential test: the `garbage_collection` trace event's `Info` proplist
//! must agree with `process_info(Pid, garbage_collection_info)` on DREAM as on
//! OTP-29, without pinning proplist key ordering or exact C word counts.
//!
//! Per OTP's `trace` documentation, callers must not depend on proplist key
//! order in `Info`. This probe sorts the key lists before comparing the key set
//! against OTP, checks that every value is a non-negative integer, verifies
//! self-consistency between the trace `Info` and `process_info(Pid,
//! garbage_collection_info)` on stable block counters, and verifies `wordsize`
//! is distinct from `heap_size`.
//!
//! Skips (never fails the gate) when the mise-pinned OTP is not installed.

#[allow(unused_imports)]
use crate::support;

use std::process::Command;
use support::{TempFile, executable_tempfile};

const PROBE_BODY: &str = r#"
    Self = self(),
    P = spawn(fun() ->
        receive go -> ok end,
        burn(400),
        Self ! ready,
        receive stop -> ok end
    end),
    erlang:trace(P, true, [garbage_collection]),
    P ! go,
    receive ready -> ok after 30000 -> halt(3) end,
    DRef = erlang:trace_delivered(P),
    receive {trace_delivered, P, DRef} -> ok after 10000 -> halt(4) end,
    Evs = drain([]),
    Starts = [I || {T, I} <- Evs, T =:= gc_minor_start orelse T =:= gc_major_start],
    Ends   = [I || {T, I} <- Evs, T =:= gc_minor_end orelse T =:= gc_major_end],
    io:format("HAS_EVENTS=~p~n", [Starts =/= [] andalso Ends =/= []]),
    LastEnd = lists:last(Ends),
    {garbage_collection_info, GCI} = process_info(P, garbage_collection_info),

    TraceSorted = lists:sort([K || {K, _} <- LastEnd]),
    GciSorted = lists:sort([K || {K, _} <- GCI]),
    io:format("TRACE_SORTED_KEYS=~p~n", [TraceSorted]),
    io:format("GCI_SORTED_KEYS=~p~n", [GciSorted]),
    io:format("TRACE_KEYS_MATCH_GCI_PLUS_WORDSIZE=~p~n",
              [TraceSorted =:= lists:sort([wordsize | GciSorted])]),

    AllInt = lists:all(fun({_, I}) ->
        lists:all(fun({K, V}) -> is_atom(K) andalso is_integer(V) andalso V >= 0 end, I)
    end, Evs),
    io:format("ALL_INT=~p~n", [AllInt]),

    Stable = [old_heap_block_size, heap_block_size, mbuf_size,
              bin_vheap_block_size, bin_old_vheap_block_size],
    Pick = fun(L) -> [{K, proplists:get_value(K, L)} || K <- Stable] end,
    io:format("BLOCKS_EQ=~p~n", [Pick(LastEnd) =:= Pick(GCI)]),

    io:format("HEAP_BLOCK_GT0=~p~n", [proplists:get_value(heap_block_size, LastEnd) > 0]),
    io:format("BIN_VHEAP_BLOCK_GT0=~p~n",
              [proplists:get_value(bin_vheap_block_size, LastEnd) > 0]),

    Ne = fun(L) -> proplists:get_value(wordsize, L) =/=
                   proplists:get_value(heap_size, L) end,
    io:format("START_WS_NE_HEAP=~p~n", [lists:any(Ne, Starts)]),
    io:format("END_WS_NE_HEAP=~p~n", [lists:any(Ne, Ends)]),

    Fresh = fun(L) -> proplists:get_value(recent_size, L) <
                      proplists:get_value(heap_size, L) end,
    io:format("START_HAS_FRESH_WORDS=~p~n", [lists:any(Fresh, Starts)]),
    io:format("GCI_HAS_FRESH_WORDS=~p~n", [Fresh(GCI)]),

    halt(0).

burn(0) -> ok;
burn(N) -> _ = lists:seq(1, 200), burn(N - 1).

drain(Acc) ->
    receive
        {trace, _, T, I} when is_list(I) -> drain([{T, I} | Acc])
    after 0 -> lists:reverse(Acc)
    end.
"#;

fn write_probe_escript() -> TempFile {
    let src = format!(
        "#!/usr/bin/env escript\n%%! -noshell\nmain(_) ->{}\n",
        PROBE_BODY
    );
    executable_tempfile("gc-trace-info", ".escript", src)
}

fn probe_lines(stdout: &str) -> String {
    let mut out = String::new();
    for line in stdout.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        match t.split_once('=') {
            Some((key, _))
                if !key.is_empty()
                    && key
                        .chars()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_') =>
            {
                out.push('\n');
                out.push_str(t);
            }
            _ => out.push_str(t),
        }
    }
    out.push('\n');
    out.trim_start().to_owned()
}

fn run(cmd: &mut Command) -> String {
    let out = cmd.output().expect("spawn probe");
    probe_lines(&String::from_utf8_lossy(&out.stdout))
}

#[test]
fn gc_trace_info_agrees_with_process_info_like_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };
    let script = write_probe_escript();

    let otp = run(Command::new(otp_root.join("bin/escript")).arg(&script));

    for expected in [
        "HAS_EVENTS=true",
        "TRACE_KEYS_MATCH_GCI_PLUS_WORDSIZE=true",
        "ALL_INT=true",
        "BLOCKS_EQ=true",
        "HEAP_BLOCK_GT0=true",
        "BIN_VHEAP_BLOCK_GT0=true",
        "START_WS_NE_HEAP=true",
        "END_WS_NE_HEAP=true",
        "START_HAS_FRESH_WORDS=true",
        "GCI_HAS_FRESH_WORDS=true",
    ] {
        assert!(
            otp.contains(expected),
            "OTP sanity: expected {expected}; got:\n{otp}"
        );
    }

    let dream = run(Command::new(support::dream_bin())
        .arg("escript")
        .arg(&script)
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off"));

    assert_eq!(
        dream, otp,
        "DREAM's garbage_collection trace Info diverged from OTP-29.\n\
         --- DREAM ---\n{dream}\n--- OTP ---\n{otp}"
    );
}
