//! Differential test: the `garbage_collection` trace event's `Info` proplist
//! must be the SAME set of facts `process_info(Pid, garbage_collection_info)`
//! reports, on DREAM exactly as on OTP-29.
//!
//! # What it proves
//!
//! OTP builds the two by construction from one function. `trace_gc` does
//!
//! ```c
//! msg = erts_process_gc_info(p, NULL, &hp, 0, 0);
//! tup = TUPLE2(hp, am_wordsize, make_small(size));
//! msg = CONS(hp, tup, msg);
//! ```
//!
//! (`erl_trace.c:1439`) -- and `erts_process_gc_info` (`erl_gc.c:3619`) is the
//! same function `ERTS_PI_IX_GARBAGE_COLLECTION_INFO` calls. So the trace
//! `Info` is exactly `[{wordsize, Size} | process_info(gci)]`, and the two can
//! never disagree. DREAM built the trace list separately with almost every
//! value hardcoded to `0`, so the two paths reported different facts about the
//! same heap; at most one of them could be right.
//!
//! `wordsize` is the one key that is NOT a heap counter, and it is not a heap
//! size either. OTP passes `trace_gc`'s `size` argument straight through, and
//! the `erl_gc.c` call sites pass two different quantities:
//!
//! - start events (`erl_gc.c:802`, `:827`): `need`, the words the allocation
//!   that triggered the collection asked for.
//! - end events (`erl_gc.c:810`, `:870`): `reclaimed_now`, the words the
//!   collection freed (`size_before - size_after`, `erl_gc.c:1476` / `:1922`).
//!
//! DREAM used to pass the young-generation length for both, which made
//! `wordsize` a duplicate of `heap_size` in every event. The `START_WS_NE_HEAP`
//! / `END_WS_NE_HEAP` probes are exactly the assertions that construction
//! cannot satisfy.
//!
//! # Why the probes are engine-independent booleans
//!
//! Heap counters are allocator-dependent, so their VALUES are not comparable
//! between a Rust VM and C BEAM. What IS comparable is whether the two paths
//! AGREE with each other on the same engine -- which is the property the item
//! is about. Every probe therefore collapses to a boolean or to a key list
//! (OTP's fixed `tags[]` order, which DREAM must reproduce exactly). No pids,
//! refs, or word counts are printed.
//!
//! Two keys are deliberately outside the compared subset:
//!
//! - `stack_size`: the trace event and a CROSS-process `process_info` disagree
//!   on OTP itself (measured on 29.0.5: `6` in the event, `2` in the read-back)
//!   because the process's stack moved between the two observations.
//! - `heap_size` / `recent_size` / `old_heap_size`: live counts that the tracee
//!   changes by merely returning from the allocation loop.
//!
//! The block sizes and `mbuf_size` are stable across that gap on both engines
//! and are compared exactly. `heap_block_size` is precisely the key DREAM
//! reported as `0` in the trace and as the real young capacity in
//! `process_info`, so `BLOCKS_EQ` is the discriminating probe.
//!
//! Skips (never fails the gate) when the mise-pinned OTP is not installed.

mod support;

use std::process::Command;
use support::{TempFile, executable_tempfile};

/// The probe.
///
/// A tracee allocates hard enough to force real collections, reports `ready`,
/// then parks forever in a `receive` so nothing it does can perturb the
/// counters between the last trace event and the `process_info` read-back.
/// `erlang:trace_delivered/1` flushes the trace stream before the read, so the
/// last recorded end event really is the most recent collection.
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

    %% OTP's fixed key order, reproduced verbatim by any conforming VM.
    io:format("TRACE_KEYS=~p~n", [[K || {K, _} <- LastEnd]]),
    io:format("GCI_KEYS=~p~n", [[K || {K, _} <- GCI]]),
    %% The trace Info without `wordsize` IS the process_info proplist.
    io:format("TAIL_KEYS_EQ_GCI=~p~n", [[K || {K, _} <- tl(LastEnd)] =:= [K || {K, _} <- GCI]]),

    %% Every value in every event is a non-negative integer (no atoms, no
    %% truncated lists).
    AllInt = lists:all(fun({_, I}) ->
        lists:all(fun({K, V}) -> is_atom(K) andalso is_integer(V) andalso V >= 0 end, I)
    end, Evs),
    io:format("ALL_INT=~p~n", [AllInt]),

    %% The two paths agree on the counters that a parked tracee cannot move.
    Stable = [old_heap_block_size, heap_block_size, mbuf_size,
              bin_vheap_block_size, bin_old_vheap_block_size],
    Pick = fun(L) -> [{K, proplists:get_value(K, L)} || K <- Stable] end,
    io:format("BLOCKS_EQ=~p~n", [Pick(LastEnd) =:= Pick(GCI)]),

    %% ... and they are real accounting, not zeros that happen to match.
    io:format("HEAP_BLOCK_GT0=~p~n", [proplists:get_value(heap_block_size, LastEnd) > 0]),
    io:format("BIN_VHEAP_BLOCK_GT0=~p~n",
              [proplists:get_value(bin_vheap_block_size, LastEnd) > 0]),

    %% `wordsize` is `need` / `reclaimed_now`, NOT the heap size. A VM that
    %% passes the young-generation length for both cannot make either true.
    Ne = fun(L) -> proplists:get_value(wordsize, L) =/=
                   proplists:get_value(heap_size, L) end,
    io:format("START_WS_NE_HEAP=~p~n", [lists:any(Ne, Starts)]),
    io:format("END_WS_NE_HEAP=~p~n", [lists:any(Ne, Ends)]),

    %% recent_size is the original high-water prefix, not all young words.
    %% This allocation loop leaves fresh words both at a GC start and at the
    %% final parked process-info observation.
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

/// Keep the `KEY=value` probe lines, joining the continuation lines `~p`
/// wraps a long key list onto.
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
            // `io:format("~p")` wraps long lists; fold the continuation back in.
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

    // Sanity on the oracle: if OTP itself does not exhibit these, the probe is
    // not measuring what the module comment claims.
    for expected in [
        "HAS_EVENTS=true",
        "TAIL_KEYS_EQ_GCI=true",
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
    assert!(
        otp.contains(
            "TRACE_KEYS=[wordsize,old_heap_block_size,heap_block_size,mbuf_size,\
                      recent_size,stack_size,old_heap_size,heap_size,bin_vheap_size,\
                      bin_vheap_block_size,bin_old_vheap_size,bin_old_vheap_block_size]"
        ),
        "OTP sanity: the trace Info key order must be `wordsize` prepended to \
         `erts_process_gc_info`'s tags[]; got:\n{otp}"
    );

    let dream = run(Command::new(support::dream_bin())
        .arg("escript")
        .arg(&script)
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off"));

    assert_eq!(
        dream, otp,
        "DREAM's garbage_collection trace Info diverged from OTP-29.\n\
         --- DREAM ---\n{dream}\n--- OTP ---\n{otp}"
    );
}
