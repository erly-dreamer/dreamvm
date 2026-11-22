//! `persistent_term:get/0` after the same process read a pid-bearing value.
//!
//! `get/1` installs the value into the caller's heap and records a resident
//! origin for every object except local pids and ports. A later `get/0` then
//! reuses that resident tuple, and its pid child, which has no origin, was
//! planned anyway and left unreferenced, so the install was refused with
//! `InvalidReference` and the VM faulted. OTP answers with the same list.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, result_lines, run_dream_escript, run_otp_escript};

const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([]) ->
    Live = spawn(fun() -> receive stop -> ok end end),
    Keys = [{pt_reuse, a}, {pt_reuse, b}, {pt_reuse, c}],
    persistent_term:put({pt_reuse, a}, {logger_proxy, Live, {logger_olp, logger_proxy}}),
    persistent_term:put({pt_reuse, b}, [Live, {Live, Live}, #{owner => Live}]),
    persistent_term:put({pt_reuse, c}, {port_like, Live, make_ref()}),
    {Pid, Ref} = spawn_monitor(fun() -> exit(snapshot(Keys, Live)) end),
    receive {'DOWN', Ref, process, Pid, Result} -> emit(Result) end.

snapshot(Keys, Live) ->
    %% Install each value into this heap first, so get/0 can reuse the copies.
    Held = [persistent_term:get(Key) || Key <- Keys],
    All = [Entry || {Key, _} = Entry <- persistent_term:get(), lists:member(Key, Keys)],
    Ordered = lists:sort(All),
    {length(All), Ordered =:= lists:sort(lists:zip(Keys, Held)), Live =:= element(2, hd(Held))}.

emit({N, Same, Pid}) ->
    io:format("entries|~p~nsame_as_get1|~p~nowner_pid|~p~n", [N, Same, Pid]).
"#;

#[test]
fn get_all_after_get_one_reuses_resident_pid_bearing_values_like_otp() {
    let Some(otp) = otp_root() else {
        eprintln!("skip: requires the mise-pinned OTP");
        return;
    };
    let script = support::executable_tempfile("pt-resident-reuse", ".escript", DRIVER);
    let otp_out = result_lines(&run_otp_escript(&otp, &script, &[]));
    let dream_out = result_lines(&run_dream_escript(&otp, &script, &[]));
    assert_eq!(
        otp_out,
        ["entries|3", "same_as_get1|true", "owner_pid|true"],
        "the pinned OTP baseline changed"
    );
    assert_eq!(dream_out, otp_out);
}
