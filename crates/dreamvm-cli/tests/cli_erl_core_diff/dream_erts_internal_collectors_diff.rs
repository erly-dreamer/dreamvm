//! The preloaded `erts_internal` BEAM module owns its message collectors.
//! Native immediate-result callbacks would suppress those receive loops.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, run_dream_escript, run_otp_escript, tempdir};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Names = [{gather_io_bytes, 2},
             {await_sched_wall_time_modifications, 2},
             {gather_sched_wall_time_result, 1}],
    io:format("builtin=~p~n",
              [[erlang:is_builtin(erts_internal, F, A) || {F, A} <- Names]]),
    IoRef = make_ref(),
    self() ! {IoRef, 1, 7, 11},
    io:format("io=~p~n", [erts_internal:gather_io_bytes(IoRef, 1)]),
    Schedulers = erlang:system_info(schedulers),
    AckRef = make_ref(),
    [self() ! AckRef || _ <- lists:seq(1, Schedulers)],
    io:format("await=~p~n",
              [erts_internal:await_sched_wall_time_modifications(AckRef, true)]),
    WallRef = make_ref(),
    [self() ! {WallRef, {1, 2, 3}} || _ <- lists:seq(1, Schedulers)],
    Wall = erts_internal:gather_sched_wall_time_result(WallRef),
    io:format("wall=~p~n",
              [length(Wall) =:= Schedulers andalso
               lists:usort(Wall) =:= [{1, 2, 3}]]).
"#;

fn result_lines(output: &str) -> Vec<&str> {
    output
        .lines()
        .filter(|line| {
            line.starts_with("builtin=")
                || line.starts_with("io=")
                || line.starts_with("await=")
                || line.starts_with("wall=")
        })
        .collect()
}

#[test]
fn dream_erts_internal_collectors_run_pinned_beam_receives() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("erts-internal-collectors");
    let script = dir.join("probe.escript");
    std::fs::write(&script, PROBE).expect("write collector BEAM probe");

    let otp = run_otp_escript(&otp_root, &script, &[]);
    let dream = run_dream_escript(&otp_root, &script, &[]);
    let expected = [
        "builtin=[false,false,false]",
        "io={{input,7},{output,11}}",
        "await=true",
        "wall=true",
    ];
    assert_eq!(
        result_lines(&otp),
        expected,
        "pinned OTP oracle drifted: {otp}"
    );
    assert_eq!(
        result_lines(&dream),
        expected,
        "DREAM did not run the preloaded collector clauses: {dream}"
    );
}
