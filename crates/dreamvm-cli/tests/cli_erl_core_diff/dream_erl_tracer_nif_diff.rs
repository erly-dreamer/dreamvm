//! Differential: `erl_tracer:enabled/3` and `erl_tracer:trace/5`, DREAM vs the
//! pinned OTP.
//!
//! `erl_tracer` is OTP's default tracer module, loaded by `erl_init:start/2`
//! at boot. Its NIFs (`erts/emulator/nifs/common/erl_tracer_nif.c`) decide
//! whether a trace point still has a live tracer and shape the trace message
//! from the event's options. Timestamps differ between runs, so the probe
//! reports their type, not their value.

#[allow(unused_imports)]
use crate::support;

use std::process::Command;

use support::{dream_bin, otp_root};

const PROBE: &str = r#"
Me = self(),
P = spawn(fun() -> receive stop -> ok end end),
Dead = spawn(fun() -> ok end),
Ref = monitor(process, Dead),
receive {'DOWN', Ref, _, _, _} -> ok end,
Got = fun() -> receive M -> M after 200 -> none end end,
Shape = fun(T) when is_integer(T) -> integer;
           ({A, B}) when is_integer(A), is_integer(B) -> pair;
           ({A, B, C}) when is_integer(A), is_integer(B), is_integer(C) -> triple;
           (Other) -> Other end,
Ts = fun(Kind) ->
         ok = erl_tracer:trace(call, Me, P, x, #{timestamp => Kind}),
         case Got() of
             {trace_ts, P, call, x, T} -> {Kind, Shape(T)};
             Other -> {Kind, Other}
         end
     end,
io:format("~w~n", [[
    erlang:module_loaded(erl_tracer),
    erl_tracer:enabled(trace_status, Me, P),
    erl_tracer:enabled(call, Me, P),
    erl_tracer:enabled(call, Dead, P),
    erl_tracer:enabled(trace_status, Dead, P),
    erl_tracer:enabled(call, Me, Me),
    erl_tracer:enabled(call, not_a_tracer, P),
    erl_tracer:enabled(trace_status, not_a_tracer, P),
    erl_tracer:trace(call, Me, P, {m, f, []}, #{}), Got() =:= {trace, P, call, {m, f, []}},
    erl_tracer:trace(seq_trace, Me, 7, msg, #{}), Got() =:= {seq_trace, 7, msg},
    erl_tracer:trace(send, Me, P, hello,
                     #{extra => to, match_spec_result => true, scheduler_id => 1}),
    Got() =:= {trace, P, send, hello, to, true, 1},
    Ts(monotonic), Ts(strict_monotonic), Ts(timestamp), Ts(cpu_timestamp),
    erl_tracer:trace(call, Dead, P, x, #{}), Got(),
    erl_tracer:trace(call, Me, P, x, not_a_map), Got() =:= {trace, P, call, x}
]]),
P ! stop,
halt().
"#;

#[test]
fn erl_tracer_nifs_match_pinned_otp() {
    let Some(otp) = otp_root() else { return };
    let expr = PROBE.split_whitespace().collect::<Vec<_>>().join(" ");
    let run = |dream: bool| {
        let mut command = if dream {
            let mut c = Command::new(dream_bin());
            c.arg("erl");
            c
        } else {
            Command::new(otp.join("bin/erl"))
        };
        let output = command
            .args(["-noshell", "-eval", &expr])
            .env("DREAMVM_OTP_ROOT", &otp)
            .env("RUST_LOG", "off")
            .output()
            .expect("run erl_tracer probe");
        assert!(output.status.success(), "{output:?}");
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    let oracle = run(false);
    assert!(
        oracle.contains("[true,trace,trace,discard,remove,discard,discard,remove,ok,true,"),
        "OTP oracle: {oracle}"
    );
    assert_eq!(run(true), oracle);
}
