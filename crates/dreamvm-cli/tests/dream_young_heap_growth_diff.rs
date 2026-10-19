//! A process that churns short garbage collects like OTP's does.
//!
//! OTP sizes the young heap after each collection from the usage it traced
//! (`erl_gc.c` `minor_collection` / `major_collection`), so a process that
//! allocates small garbage grows its heap until collections become rare. DREAM
//! used to size the heap from live data only and collected every few calls:
//! 143 collections where OTP made 11 over 1000 yielding BIF calls, each ending
//! the slot.
//!
//! The counts are not equal. DREAM commits a BIF's whole build after allocating
//! where OTP prechecks and collects in chunks, and OTP runs a major collection
//! while no old heap exists. This differential pins the order of magnitude: the
//! process grows its heap past the 233-word minimum, and collections and
//! context switches stay within a fixed factor of OTP's. Tighten the factor as
//! the collector converges.

mod support;

use support::{otp_root, result_lines, run_dream_escript, run_otp_escript};

const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([]) ->
    {Pid, Ref} = spawn_monitor(fun() -> exit(measure()) end),
    receive {'DOWN', Ref, process, Pid, R} -> emit(R) end.

measure() ->
    Map = maps:from_list([{{k, I}, I} || I <- lists:seq(1, 3)]),
    erlang:garbage_collect(),
    {G0, _, _} = erlang:statistics(garbage_collection),
    {C0, _} = erlang:statistics(context_switches),
    Heap = loop(1000, Map, 0),
    {G1, _, _} = erlang:statistics(garbage_collection),
    {C1, _} = erlang:statistics(context_switches),
    {G1 - G0, C1 - C0, Heap}.

%% The peak heap size over the loop, not the size at its end: a collection
%% that lands last may have just shrunk the heap.
loop(0, _, Peak) -> Peak;
loop(N, M, Peak) ->
    maps:next(maps:iterator(M)),
    loop(N - 1, M, sample(N, Peak)).

%% Sampling is itself a call, so take it every 50th iteration.
sample(N, Peak) when N rem 50 =:= 0 ->
    {_, Heap} = process_info(self(), heap_size),
    max(Peak, Heap);
sample(_, Peak) -> Peak.

emit({Gcs, Switches, Heap}) ->
    io:format("gcs|~p~nswitches|~p~nheap|~p~n", [Gcs, Switches, Heap]).
"#;

/// DREAM may collect this many times per OTP collection. It makes about six
/// today; the bug it guards against made about thirteen in the main process.
const GC_FACTOR: u64 = 8;

fn value(lines: &[String], tag: &str) -> u64 {
    lines
        .iter()
        .find_map(|line| line.strip_prefix(&format!("{tag}|")))
        .and_then(|value| value.parse().ok())
        .unwrap_or_else(|| panic!("no numeric {tag} row in {lines:?}"))
}

#[test]
fn a_garbage_churning_process_grows_its_young_heap_and_collects_within_a_factor_of_otp() {
    let Some(otp) = otp_root() else {
        eprintln!("skip: requires the mise-pinned OTP");
        return;
    };
    let script = support::executable_tempfile("young-heap-growth", ".escript", DRIVER);
    let otp_out = result_lines(&run_otp_escript(&otp, &script, &[]));
    let dream_out = result_lines(&run_dream_escript(&otp, &script, &[]));

    let (otp_gcs, dream_gcs) = (value(&otp_out, "gcs"), value(&dream_out, "gcs"));
    assert!(
        otp_gcs > 0 && value(&otp_out, "heap") > 233,
        "the pinned OTP must collect and grow, otherwise the comparison is vacuous: {otp_out:?}"
    );
    assert!(
        value(&dream_out, "heap") > 233,
        "DREAM's young heap stayed at its 233-word minimum: {dream_out:?} (OTP {otp_out:?})"
    );
    assert!(
        dream_gcs <= otp_gcs * GC_FACTOR,
        "DREAM collected {dream_gcs} times against OTP's {otp_gcs}"
    );
    let (otp_cs, dream_cs) = (value(&otp_out, "switches"), value(&dream_out, "switches"));
    assert!(
        dream_cs <= (otp_cs + 1) * GC_FACTOR * 3,
        "DREAM made {dream_cs} context switches against OTP's {otp_cs}"
    );
}
