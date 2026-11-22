//! The selected atomics NIFs share one retained array with OTP's BEAM wrappers.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, run_dream_escript, run_otp_escript, tempdir};

const PROBE: &str = r##"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Ref = atomics:new(2, []),
    RawInfo = atomics:info(Ref),
    Mem = maps:get(memory, RawInfo),
    BigMem = maps:get(memory, atomics:info(atomics:new(17, []))),
    Info = lists:sort(maps:to_list(RawInfo#{memory := (is_integer(Mem) andalso Mem > 0 andalso BigMem > Mem)})),
    Put = atomics:put(Ref, 1, 7),
    Initial = atomics:get(Ref, 1),
    Add = atomics:add(Ref, 1, 5),
    Added = atomics:get(Ref, 1),
    Swapped = atomics:compare_exchange(Ref, 1, 12, 21),
    Mismatch = atomics:compare_exchange(Ref, 1, 12, 99),
    Final = atomics:get(Ref, 1),
    Identity = {is_reference(Ref), lists:prefix("#Ref<", ref_to_list(Ref))},
    Copy = binary_to_term(term_to_binary(Ref)),
    true = erlang:garbage_collect(),
    ok = atomics:put(Copy, 2, 33),
    Shared = {Copy =:= Ref, atomics:get(Ref, 2)},
    RetiredBytes = retired_array(),
    true = erlang:garbage_collect(),
    Retired = try atomics:get(binary_to_term(RetiredBytes), 1) of
                  _ -> accepted
              catch error:badarg -> rejected end,
    io:format("result=~0tp~n",
              [[Info, Put, Initial, Add, Added, Swapped, Mismatch, Final, Identity, Shared, Retired]]).

retired_array() ->
    term_to_binary(atomics:new(1, [])).
"##;

fn result_line(output: &str) -> Option<&str> {
    output.lines().find(|line| line.starts_with("result="))
}

#[test]
fn selected_atomics_success_matches_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("atomics-success");
    let script = dir.join("probe.escript");
    std::fs::write(&script, PROBE).expect("write atomics BEAM probe");

    let otp = run_otp_escript(&otp_root, &script, &[]);
    let dream = run_dream_escript(&otp_root, &script, &[]);
    let expected = "result=[[{max,9223372036854775807},{memory,true},{min,-9223372036854775808},{size,2}],ok,7,ok,12,ok,21,21,{true,true},{true,33},rejected]";
    assert_eq!(
        result_line(&otp),
        Some(expected),
        "pinned OTP changed: {otp}"
    );
    assert_eq!(
        result_line(&dream),
        Some(expected),
        "selected atomics changed the shared array result: {dream}"
    );
}
