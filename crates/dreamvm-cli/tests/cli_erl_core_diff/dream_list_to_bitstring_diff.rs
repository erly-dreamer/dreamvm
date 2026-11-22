//! Selected `erlang:list_to_bitstring/1` against the pinned OTP emulator.
//! The probe covers nested bit-level iolists, a bitstring improper tail,
//! unaligned input, singleton sharing, invalid elements, and yielding input.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, run_dream_escript, run_otp_escript, tempdir};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell

main(_) ->
    Pr = fun(Tag, Value) -> io:format("~s=~0tp~n", [Tag, Value]) end,
    Bad = fun(Value) ->
        try erlang:list_to_bitstring(Value)
        catch error:badarg -> badarg
        end
    end,
    Pr("basic", {erlang:list_to_bitstring([]),
                 erlang:list_to_bitstring([<<5:3>>]),
                 erlang:list_to_bitstring([[<<1:4>>], [<<2:4>>]])}),
    Pr("straddle", erlang:list_to_bitstring([<<5:3>>, 200, <<3:2>>])),
    Pr("improper_tail", erlang:list_to_bitstring([1 | <<3:4>>])),
    <<_:1, Unaligned:11/bitstring, _:4>> = <<1:1, 5:3, 200, 0:4>>,
    Pr("unaligned", erlang:list_to_bitstring([Unaligned, <<3:2>>])),
    Backing = binary:copy(<<7>>, 256),
    <<_:8, Slice:128/binary, _/binary>> = Backing,
    Shared = erlang:list_to_bitstring([Slice]),
    Pr("singleton", {Shared =:= Slice, binary:referenced_byte_size(Shared)}),
    Pr("badarg", {Bad(<<1>>), Bad([256]), Bad([-1]), Bad([atom]),
                  Bad([1 | 2]), Bad([[1 | 2]])}),
    Long = erlang:list_to_bitstring([lists:duplicate(5000, 17), <<5:3>>]),
    <<Head:8, _:4999/binary, Tail:3>> = Long,
    Pr("yielding", {bit_size(Long), Head, Tail}),
    Deep = lists:foldl(fun(_, Acc) -> [Acc] end, [1], lists:seq(1, 3000)),
    Pr("deep", erlang:list_to_bitstring(Deep)).
"#;

const EXPECTED: [&str; 8] = [
    "basic={<<>>,<<5:3>>,<<18>>}",
    "straddle=<<185,3:5>>",
    "improper_tail=<<1,3:4>>",
    "unaligned=<<185,3:5>>",
    "singleton={true,256}",
    "badarg={badarg,badarg,badarg,badarg,badarg,badarg}",
    "yielding={40003,17,5}",
    "deep=<<1>>",
];

fn result_lines(output: &str) -> Vec<&str> {
    output.lines().filter(|line| line.contains('=')).collect()
}

#[test]
fn list_to_bitstring_matches_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("list-to-bitstring");
    let script = dir.join("probe.escript");
    std::fs::write(&script, PROBE).expect("write list-to-bitstring BEAM probe");

    let otp = run_otp_escript(&otp_root, &script, &[]);
    let dream = run_dream_escript(&otp_root, &script, &[]);
    assert_eq!(
        result_lines(&otp).as_slice(),
        EXPECTED.as_slice(),
        "pinned OTP changed: {otp}"
    );
    assert_eq!(
        result_lines(&dream),
        result_lines(&otp),
        "DREAM: {dream}\nOTP: {otp}"
    );
}
