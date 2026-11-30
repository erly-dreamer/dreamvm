//! Differential test: the `sensitive` process flag is APPLIED, not merely
//! stored.
//!
//! `process_flag(sensitive, true)` must both (a) suppress every trace event a
//! sensitive process would otherwise emit and (b) scrub the payload-bearing
//! `process_info` reads -- exactly as the pinned OTP does. Ground truth:
//!
//!   - Tracing: `bif.c::process_flag_2` sets `ERTS_P_ALL_TRACE_FLAGS(p) =
//!     F_SENSITIVE`, and `erts_sum_all_trace_flags` (`erl_trace.c`) keeps it
//!     collapsed to `F_SENSITIVE` while set. Because `F_SENSITIVE` shares no bit
//!     with any tracee event flag, every `all_trace_flags & <event>` test reads
//!     zero -- so send / receive / call (and spawn / exit / gc, and
//!     `set_on_spawn` inheritance) emit nothing.
//!   - `process_info`: `erl_bif_info.c` guards `ERTS_PI_IX_MESSAGES`,
//!     `ERTS_PI_IX_DICTIONARY`, and `ERTS_PI_IX_DICTIONARY_LOOKUP` on
//!     `ERTS_IS_PROC_SENSITIVE(rp)`, returning `[]` / `[]` / `undefined`
//!     respectively. `ERTS_PI_IX_MESSAGE_QUEUE_LEN` is a SEPARATE case and is
//!     NOT scrubbed, so the *count* stays truthful while the contents hide.
//!
//! Before this landed, DREAM stored + reported the flag via `process_info` but
//! applied neither effect -- a silent divergence (loud-not-silent violation):
//! a sensitive process still emitted the full trace-event set and still handed
//! back its mailbox + dictionary contents. This probe fails on that baseline and
//! passes once the flag is honored at the trace-emission gates
//! (`ProcessFlags::effective_trace_flags`) and the `process_info` payload reads.
//!
//! Crashdump payload-scrub (OTP `erl_process_dump.c` `ERTS_IS_PROC_SENSITIVE`)
//! has no DREAM analogue to exercise here: DREAM's crash/break dump captures
//! only process metadata (state, current call, reductions, mq length, heap
//! words) and never the message / stack / dictionary payloads OTP suppresses, so
//! there is nothing to leak.

#[allow(unused_imports)]
use crate::support;

use support::{
    normalize_escript_module_names, otp_root, run_dream_escript, run_otp_escript, tempdir,
};

const PROBE_SRC: &str = "#!/usr/bin/env escript\n\
    %%! -noshell\n\
    main(_) ->\n\
    \x20   io:format(\"== sensitive_true ==~n\"), run(true),\n\
    \x20   io:format(\"== sensitive_false ==~n\"), run(false),\n\
    \x20   halt(0).\n\
    \n\
    run(Sensitive) ->\n\
    \x20   Main = self(),\n\
    \x20   MsgT = spawn(fun() ->\n\
    \x20       case Sensitive of true -> process_flag(sensitive, true); false -> ok end,\n\
    \x20       put(k1, v1), put(k2, v2),\n\
    \x20       Main ! {mready, self()},\n\
    \x20       receive never -> ok end\n\
    \x20   end),\n\
    \x20   receive {mready, MsgT} -> ok end,\n\
    \x20   MsgT ! msg_a, MsgT ! msg_b, MsgT ! msg_c,\n\
    \x20   timer:sleep(30),\n\
    \x20   io:format(\"  messages=~p~n\", [process_info(MsgT, messages)]),\n\
    \x20   io:format(\"  message_queue_len=~p~n\", [process_info(MsgT, message_queue_len)]),\n\
    \x20   io:format(\"  dictionary=~p~n\", [normalize_dictionary(process_info(MsgT, dictionary))]),\n\
    \x20   io:format(\"  dict_key_k1=~p~n\", [process_info(MsgT, [{dictionary, k1}])]),\n\
    \x20   Tracer = spawn(fun() -> tloop([], Main) end),\n\
    \x20   Sink = spawn(fun() -> receive {ping, P} -> P ! {pong, 7} end end),\n\
    \x20   T = spawn(fun() ->\n\
    \x20       case Sensitive of true -> process_flag(sensitive, true); false -> ok end,\n\
    \x20       Main ! {ready, self()},\n\
    \x20       receive go -> ok end,\n\
    \x20       Sink ! {ping, self()},\n\
    \x20       receive {pong, V} -> V end,\n\
    \x20       _ = lists:seq(1, 3),\n\
    \x20       Main ! {tdone, self()}\n\
    \x20   end),\n\
    \x20   receive {ready, T} -> ok end,\n\
    \x20   erlang:trace(T, true, [send, 'receive', call, {tracer, Tracer}]),\n\
    \x20   erlang:trace_pattern({lists, seq, 2}, true, [local]),\n\
    \x20   T ! go,\n\
    \x20   receive {tdone, T} -> ok end,\n\
    \x20   Expected = case Sensitive of true -> 0; false -> 5 end,\n\
    \x20   Events = collect(Tracer, Main, Expected),\n\
    \x20   io:format(\"  trace_tags=~p~n\", [lists:sort([tag(E) || E <- Events])]),\n\
    \x20   ok.\n\
    \n\
    normalize_dictionary({dictionary, Entries}) ->\n\
    \x20   {dictionary, lists:sort(Entries)}.\n\
    \n\
    tag({trace, _, call, {M,F,A}}) -> {call,M,F,length(A)};\n\
    tag({trace, _, Tag, _}) -> Tag;\n\
    tag({trace, _, Tag, _, _}) -> Tag;\n\
    tag(Other) -> {other, Other}.\n\
    \n\
    tloop(Acc, Main) ->\n\
    \x20   receive\n\
    \x20       {dump, Main} -> Main ! {events, Acc}, tloop(Acc, Main);\n\
    \x20       E -> tloop([E | Acc], Main)\n\
    \x20   end.\n\
    \n\
    collect(Tracer, Main, 0) ->\n\
    \x20   timer:sleep(250),\n\
    \x20   dump(Tracer, Main);\n\
    collect(Tracer, Main, Expected) ->\n\
    \x20   until(Tracer, Main, Expected,\n\
    \x20         erlang:monotonic_time(millisecond) + 10000).\n\
    \n\
    until(Tracer, Main, Expected, Deadline) ->\n\
    \x20   Es = dump(Tracer, Main),\n\
    \x20   Done = length(Es) >= Expected\n\
    \x20       orelse erlang:monotonic_time(millisecond) >= Deadline,\n\
    \x20   case Done of\n\
    \x20       true -> Es;\n\
    \x20       false -> timer:sleep(10),\n\
    \x20                until(Tracer, Main, Expected, Deadline)\n\
    \x20   end.\n\
    \n\
    dump(Tracer, Main) ->\n\
    \x20   Tracer ! {dump, Main},\n\
    \x20   receive {events, Es} -> Es end.\n";

#[test]
fn dream_sensitive_flag_suppresses_trace_and_scrubs_process_info_like_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("sensitive-flag-test");
    let script = dir.join("probe.escript");
    std::fs::write(&script, PROBE_SRC).expect("write probe escript");

    let otp = run_otp_escript(&otp_root, &script, &[]);
    let dream = run_dream_escript(&otp_root, &script, &[]);

    let otp_norm = normalize_escript_module_names(&otp);
    let dream_norm = normalize_escript_module_names(&dream);

    // Oracle sanity: a SENSITIVE process hides its mailbox + dictionary payloads
    // and emits no trace events, while its message-queue LENGTH stays truthful.
    assert!(
        otp_norm.contains("messages={messages,[]}")
            && otp_norm.contains("message_queue_len={message_queue_len,3}")
            && otp_norm.contains("dictionary={dictionary,[]}")
            && otp_norm.contains("dict_key_k1=[{{dictionary,k1},undefined}]")
            && otp_norm.contains("trace_tags=[]"),
        "OTP oracle drifted: a sensitive process must scrub messages/dictionary \
         (not mq_len) and suppress all trace events\nOTP output:\n{otp}"
    );
    // Oracle sanity: a NON-sensitive process reports everything and traces the
    // full send/receive/call set (proves the probe genuinely exercises the
    // behavior it asserts is absent under `sensitive`).
    assert!(
        otp_norm.contains("messages={messages,[msg_a,msg_b,msg_c]}")
            && otp_norm.contains("dictionary={dictionary,[{k1,v1},{k2,v2}]}")
            && otp_norm.contains("dict_key_k1=[{{dictionary,k1},v1}]")
            && otp_norm.contains("trace_tags=['receive','receive',send,send,{call,lists,seq,2}]"),
        "OTP oracle drifted: a non-sensitive process must report its payloads \
         and emit the full trace set\nOTP output:\n{otp}"
    );

    assert_eq!(
        dream_norm, otp_norm,
        "DREAM's `sensitive` process-flag behavior does not match the pinned OTP \
         (trace suppression + process_info payload scrub).\n\
         DREAM output:\n{dream}\n---\nOTP output:\n{otp}"
    );
}

/// The rest of `sensitive` (bif.c, beam_bp.c, erl_trace.c, erl_bif_info.c):
/// `process_flag/2` answers the old value and spends the slice; the session
/// flags still read back while the process makes no event and its breakpoints
/// count nothing; `message_queue_len` reads 0 beside `messages`; tracing
/// resumes once the flag is cleared; and no sequential trace message concerns
/// a sensitive process.
const MORE_PROBE_SRC: &str = r#"-module(dream_sensitive_more_probe).
-export([main/0, f/0, seq/0]).
f() -> ok.
line(L, V) -> io:format("~s -> ~0p~n", [L, V]).
drain(Acc) -> receive M -> drain([M | Acc]) after 200 -> lists:reverse(Acc) end.
main() ->
    Me = self(),
    line("ret1", process_flag(sensitive, false)),
    {reductions, R0} = process_info(self(), reductions),
    line("ret2", process_flag(sensitive, true)),
    {reductions, R1} = process_info(self(), reductions),
    line("bump", R1 - R0 >= 4000),
    line("ret3", process_flag(sensitive, true)),
    line("ret4", process_flag(sensitive, false)),
    P = spawn(fun() ->
                  put(k, v),
                  process_flag(sensitive, true),
                  receive go -> ok end,
                  ?MODULE:f(),
                  Me ! from_p,
                  receive back -> ok end,
                  process_flag(sensitive, false),
                  ?MODULE:f(),
                  Me ! again,
                  receive stop -> ok end
              end),
    1 = erlang:trace(P, true, [call, send, 'receive', procs]),
    erlang:trace_pattern({?MODULE, f, 0}, true, [local]),
    erlang:trace_pattern({?MODULE, f, 0}, true, [call_count]),
    timer:sleep(20),
    line("flags_while_sensitive", erlang:trace_info(P, flags)),
    line("trace_item", process_info(P, trace)),
    P ! {m1}, P ! go,
    receive from_p -> ok end,
    line("other_view", process_info(P, [messages, dictionary, {dictionary, k}, message_queue_len, last_calls])),
    line("count_while", erlang:trace_info({?MODULE, f, 0}, call_count)),
    P ! back,
    receive again -> ok end,
    line("count_after", erlang:trace_info({?MODULE, f, 0}, call_count)),
    Evs = [element(3, E) || E <- drain([]), is_tuple(E), element(1, E) =:= trace],
    line("events", Evs),
    P ! stop,
    seq(),
    halt(0).

seq() ->
    Me = self(),
    seq_trace:set_system_tracer(Me),
    Sink = spawn(fun() -> receive _ -> ok end, receive _ -> ok end end),
    [spawn(fun() ->
         process_flag(sensitive, S),
         seq_trace:set_token(label, 7), seq_trace:set_token(send, true), seq_trace:set_token(print, true),
         Sink ! {hi, S},
         seq_trace:print(7, {printed, S}),
         Me ! {done, S}
     end) || S <- [true, false]],
    timer:sleep(200),
    Ms = lists:sort([case M of {seq_trace, 7, {K, _, _, _, Msg}} -> {K, Msg}; {seq_trace, 7, {K, _, _, _, Msg}, _} -> {K, Msg}; {done, S} -> {done, S}; Other -> Other end || M <- element(2, process_info(self(), messages)), element(1, M) =/= trace]),
    line("seq_trace", Ms).
"#;

#[test]
fn sensitive_flag_details_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("sensitive-flag-more");
    support::erlc(
        &otp_root.join("bin").join("erlc"),
        &code_dir,
        &[("dream_sensitive_more_probe", MORE_PROBE_SRC)],
    );
    support::assert_erl_eval_matches_otp(
        "sensitive flag details",
        &otp_root,
        &code_dir,
        &[],
        "dream_sensitive_more_probe:main().",
        &[],
        12,
    );
}
