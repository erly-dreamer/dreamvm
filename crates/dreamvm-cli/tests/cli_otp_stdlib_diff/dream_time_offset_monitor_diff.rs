//! `erlang:monitor(time_offset, clock_service)` against the pinned OTP in
//! `no_time_warp` mode.
//!
//! A time offset monitor sends `{'CHANGE', Ref, time_offset, clock_service,
//! Offset}` when the offset changes (`erts_monitor_time_offset`,
//! erl_time_sup.c). With `+C no_time_warp` the offset is final from boot, so
//! `system_flag(time_offset, finalize)` answers `final` and no monitor ever
//! fires; each monitor is still a fresh reference that `demonitor/1,2` accepts,
//! and any target other than `clock_service` is `badarg`. Both VMs run the probe
//! in that mode, the only one DREAM implements; see `otp-parity-gaps.md`, which
//! also records that DREAM does not list these monitors in
//! `process_info(Pid, monitors)` or report them to `demonitor(Ref, [info])`.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, result_lines, run_dream_escript, run_otp_escript};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell +C no_time_warp
-mode(compile).
main(_) ->
    out(mode, erlang:system_info(time_warp_mode)),
    out(state, erlang:system_info(time_offset)),
    R1 = erlang:monitor(time_offset, clock_service),
    R2 = erlang:monitor(time_offset, clock_service),
    out(refs, {is_reference(R1), is_reference(R2), R1 =/= R2}),
    Self = self(),
    Other = spawn(fun() ->
        R = erlang:monitor(time_offset, clock_service),
        Self ! ready,
        receive M -> Self ! {other, M, R} after 1000 -> Self ! {other, none, R} end
    end),
    receive ready -> ok end,
    out(finalize, erlang:system_flag(time_offset, finalize)),
    out(finalize_again, erlang:system_flag(time_offset, finalize)),
    out(state_after, erlang:system_info(time_offset)),
    out(delivered, receive {'CHANGE', _, _, _, _} = M -> M after 300 -> none end),
    receive {other, Got, _} -> out(other_delivered, Got) end,
    out(demonitor, {erlang:demonitor(R1), erlang:demonitor(R2, [flush])}),
    [out(bad_target, {Tag, error_info(fun() -> erlang:monitor(time_offset, T) end)})
     || {Tag, T} <- [{atom, other}, {pid, self()}, {tuple, {clock_service, node()}}]],
    out(bad_finalize, error_info(fun() -> erlang:system_flag(time_offset, preliminary) end)),
    exit(Other, kill).
out(Tag, Value) -> io:format("~p|~w~n", [Tag, Value]).
error_info(F) ->
    try F() of R -> {returned, R}
    catch error:R:St ->
        [{erlang, _, _, Info} | _] = St,
        {R, proplists:get_value(error_info, Info)}
    end.
"#;

#[test]
fn a_time_offset_monitor_never_fires_once_the_offset_is_final_like_otp() {
    let Some(otp) = otp_root() else {
        eprintln!("skip: requires the mise-pinned OTP");
        return;
    };
    let script = support::executable_tempfile("time-offset-monitor", ".escript", PROBE);
    let otp_out = result_lines(&run_otp_escript(&otp, &script, &[]));
    let dream_out = result_lines(&run_dream_escript(&otp, &script, &[]));
    assert!(
        otp_out.iter().any(|l| l == "mode|no_time_warp")
            && otp_out.iter().any(|l| l == "delivered|none"),
        "the pinned OTP must run in no_time_warp mode: {otp_out:?}"
    );
    assert_eq!(
        dream_out, otp_out,
        "DREAM's time offset monitor diverged from OTP"
    );
}
