//! A real BEAM probe for the selected flatmap key tuple callback.

mod support;

use support::{otp_root, run_dream_escript, run_otp_escript, tempdir};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Large = maps:from_list([{I, I} || I <- lists:seq(1, 33)]),
    io:format("keys=~p~n", [erts_internal:map_to_tuple_keys(
        #{[1,2] => foo, a => bar, {b} => baz, 0 => zero})]),
    io:format("empty=~p~n", [erts_internal:map_to_tuple_keys(#{})]),
    Map = maps:from_list([{id(1), left}, {id(2), right}]),
    Keys = erts_internal:map_to_tuple_keys(Map),
    io:format("identity=~p~n", [erts_debug:same(Keys,
        erts_internal:map_to_tuple_keys(Map))]),
    io:format("badmap=~p~n", [reason(fun() ->
        erts_internal:map_to_tuple_keys(42) end)]),
    io:format("hashmap=~p~n", [reason(fun() ->
        erts_internal:map_to_tuple_keys(Large) end)]).

id(X) -> X.

reason(Fun) ->
    try Fun() of Value -> {ok, Value}
    catch error:Reason -> {error, Reason} end.
"#;

fn result_lines(output: &str) -> Vec<&str> {
    output
        .lines()
        .filter(|line| {
            ["keys=", "empty=", "identity=", "badmap=", "hashmap="]
                .iter()
                .any(|prefix| line.starts_with(prefix))
        })
        .collect()
}

#[test]
fn dream_erts_internal_flatmap_keys_match_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("erts-internal-map-keys");
    let script = dir.join("probe.escript");
    std::fs::write(&script, PROBE).expect("write map-key BEAM probe");

    let otp = run_otp_escript(&otp_root, &script, &[]);
    let expected = [
        "keys={0,a,{b},[1,2]}",
        "empty={}",
        "identity=true",
        "badmap={error,{badmap,42}}",
        "hashmap={error,badarg}",
    ];
    assert_eq!(
        result_lines(&otp),
        expected,
        "pinned OTP oracle drifted: {otp}"
    );

    let dream = run_dream_escript(&otp_root, &script, &[]);
    assert_eq!(
        result_lines(&dream),
        expected,
        "map-key result differs: {dream}"
    );
}
