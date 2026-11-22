//! `process_flag(save_calls, N)` and `process_info(Pid, last_calls)` against the
//! pinned OTP.
//!
//! OTP accepts a depth of `0..=10000`, answers the previous depth, and reports a
//! bad depth as `badarg` with cause `none` (`process_flag_aux`, bif.c) and an
//! unknown flag with cause `badopt`. `last_calls` is `false` while the flag is
//! off and the saved calls while it is on (`process_info_aux`,
//! erl_bif_info.c), for the caller and for another process alike.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, result_lines, run_dream_escript, run_otp_escript};

const FLAG: &str = r#"#!/usr/bin/env escript
%%! -noshell
-mode(compile).
main(_) ->
    Self = self(),
    out(off, process_info(Self, last_calls)),
    out(enable, process_flag(save_calls, 5)),
    out(on_shape, shape(process_info(Self, last_calls))),
    out(raise, process_flag(save_calls, 7)),
    out(disable, process_flag(save_calls, 0)),
    out(cleared, process_info(Self, last_calls)),
    out(max, process_flag(save_calls, 10000)),
    out(max_back, process_flag(save_calls, 0)),
    [out(bad, {V, error_info(fun() -> process_flag(save_calls, V) end)})
     || V <- [10001, -1, x, 1.5, 1 bsl 70]],
    [out(unknown, {F, error_info(fun() -> process_flag(F, 1) end)})
     || F <- [no_such_flag, {a, b}, 7]],
    Other = spawn(fun() -> receive {set, N, From} -> From ! {set, process_flag(save_calls, N)} end,
                           receive stop -> ok end end),
    out(other_off, process_info(Other, last_calls)),
    Other ! {set, 3, Self},
    receive {set, Prev} -> out(other_prev, Prev) end,
    out(other_on_shape, shape(process_info(Other, last_calls))),
    Other ! stop.
out(Tag, Value) -> io:format("~p|~w~n", [Tag, Value]).
shape({last_calls, L}) when is_list(L) -> {last_calls, list};
shape(X) -> X.
error_info(F) ->
    try F() of R -> {returned, R}
    catch error:R:St ->
        [{erlang, process_flag, _, Info} | _] = St,
        {R, proplists:get_value(error_info, Info)}
    end.
"#;

#[test]
fn save_calls_flag_and_last_calls_switch_like_otp() {
    let Some(otp) = otp_root() else {
        eprintln!("skip: requires the mise-pinned OTP");
        return;
    };
    let script = support::executable_tempfile("save-calls-flag", ".escript", FLAG);
    let otp_out = result_lines(&run_otp_escript(&otp, &script, &[]));
    let dream_out = result_lines(&run_dream_escript(&otp, &script, &[]));
    assert!(
        otp_out
            .iter()
            .any(|l| l == "bad|{10001,{badarg,#{cause => none,module => erl_erts_errors}}}"),
        "the pinned OTP must report a bad depth with cause none: {otp_out:?}"
    );
    assert_eq!(
        dream_out, otp_out,
        "DREAM's save_calls flag diverged from OTP"
    );
}
