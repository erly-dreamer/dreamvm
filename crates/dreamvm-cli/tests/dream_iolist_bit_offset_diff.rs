//! A binary of whole bytes that starts at a bit offset is iodata, as OTP's
//! `ERTS_GET_BITSTRING` reads it: `iolist_to_binary/1`, `list_to_binary/1`
//! and `erlang:md5/1` accept one at the top level, nested in a list and as
//! an improper tail, large enough to build across turns, while a bitstring
//! that is not whole bytes stays `badarg`.

mod support;

use std::process::Command;

const EVAL: &str = concat!(
    "<<_:3, U:100/binary, _/bitstring>> = list_to_binary(lists:seq(0, 200)),",
    "<<_:5, Big:100000/binary, _/bitstring>> = binary:copy(<<\"abcdefgh\">>, 13000),",
    "C = fun(F) -> try F() catch error:R -> {error, R} end end,",
    "Rows = [{top, iolist_to_binary(U)},",
    " {one, list_to_binary([U])},",
    " {nested, iolist_to_binary([1, [U], 2])},",
    " {tail, list_to_binary([1 | U])},",
    " {nested_tail, iolist_to_binary([[3, U] | U])},",
    " {large, erlang:phash2(iolist_to_binary([Big, Big | Big]))},",
    " {md5, erlang:md5([U | U])},",
    " {bits_top, C(fun() -> iolist_to_binary(<<1:3>>) end)},",
    " {bits_nested, C(fun() -> list_to_binary([<<1:3>>]) end)},",
    " {bits_tail, C(fun() -> list_to_binary([1 | <<1:3>>]) end)}],",
    "[io:format(\"~w~n\", [Row]) || Row <- Rows], halt()."
);

#[test]
fn whole_byte_binaries_at_a_bit_offset_are_iodata_like_otp() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let run = |command: &mut Command| {
        let output = support::output_bounded(command, std::time::Duration::from_secs(30));
        assert!(
            output.status.success(),
            "probe failed: {:?}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    let expected =
        run(Command::new(support::tool_bin(otp.root(), "erl")).args(["-noshell", "-eval", EVAL]));
    assert_eq!(
        expected.lines().count(),
        10,
        "OTP oracle output: {expected}"
    );
    let actual = run(Command::new(support::dream_bin())
        .env("DREAM_OTP_ROOT", otp.root())
        .args(["erl", "-noshell", "-eval", EVAL]));
    assert_eq!(actual, expected);
}
