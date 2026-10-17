//! Native `jiffy` vs values recorded from the real jiffy 2.0.1 C NIF.
//!
//! OTP ships no `jiffy`, so the expectations below are literals captured by
//! building the hex package `jiffy-2.0.1` against the pinned OTP and calling
//! it. Each battery prints `tag|value` lines that must match byte for byte.

mod support;
use std::process::Command;
use support::{dream_bin, otp_root, result_lines, tempdir};

/// Run one escript battery under DREAM and return its `tag|value` lines.
///
/// Only a missing OTP installation skips (`None`). A crashed or failing DREAM
/// fails the test, so silence can never pass.
fn run_battery(name: &str, source: &str) -> Option<Vec<String>> {
    let otp_root = otp_root()?;
    let dir = tempdir(name);
    let script = dir.join(format!("{name}.escript"));
    std::fs::write(&script, source).expect("write battery");
    let output = Command::new(dream_bin())
        .arg("escript")
        .arg(&script)
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dreamvm escript");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "dreamvm escript {name} exited with {}:\n{stdout}{stderr}",
        output.status
    );
    let lines = result_lines(&stdout);
    assert!(
        !lines.is_empty(),
        "battery {name} printed nothing:\n{stderr}"
    );
    Some(lines)
}

const FLOAT_ENCODING: &str = r##"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Floats = [1.0, 100.0, -0.0, 0.0, 1.0e300, 1.5, 1.0e-5, 123456789.0, 1.0e15,
              1.0e16, 1.0e21, 5.0e-324, 1.7976931348623157e308, 0.1, 123456.789,
              1.0e-7, 1.2345678901234567e19, -1.0e100],
    [io:format("float|~s~n", [jiffy:encode(F)]) || F <- Floats],
    io:format("float_key|~s~n", [jiffy:encode(#{1.0 => a})]),
    ok.
"##;

/// Integral floats keep their float marker and use Erlang's shortest layout,
/// and `-0.0` encodes as `0.0`, as jiffy's bundled Ryu does.
#[test]
fn encode_formats_floats_like_jiffy() {
    let Some(lines) = run_battery("jiffy_float", FLOAT_ENCODING) else {
        return;
    };
    let expected = [
        "float|1.0",
        "float|100.0",
        "float|0.0",
        "float|0.0",
        "float|1.0e300",
        "float|1.5",
        "float|1.0e-5",
        "float|123456789.0",
        "float|1.0e15",
        "float|1.0e16",
        "float|1.0e21",
        "float|5.0e-324",
        "float|1.7976931348623157e308",
        "float|0.1",
        "float|123456.789",
        "float|1.0e-7",
        "float|1.2345678901234567e19",
        "float|-1.0e100",
        "float_key|{\"1.0\":\"a\"}",
    ];
    assert_eq!(lines, expected);
}

const USE_NIL: &str = r##"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    show("use_nil", jiffy:decode(<<"[null]">>, [use_nil])),
    show("use_nil_then_null_term", jiffy:decode(<<"[null]">>, [use_nil, {null_term, foo}])),
    show("null_term_then_use_nil", jiffy:decode(<<"[null]">>, [{null_term, foo}, use_nil])),
    show("encode_nil", iolist_to_binary(jiffy:encode([nil], [use_nil]))),
    ok.

show(Tag, Value) -> io:format("~s|~0p~n", [Tag, Value]).
"##;

/// `use_nil` is `{null_term, nil}`: the last of the two options wins, and it
/// decodes `null` as the atom `nil` rather than the empty list.
#[test]
fn use_nil_decodes_null_as_the_atom_nil() {
    let Some(lines) = run_battery("jiffy_use_nil", USE_NIL) else {
        return;
    };
    let expected = [
        "use_nil|[nil]",
        "use_nil_then_null_term|[foo]",
        "null_term_then_use_nil|[nil]",
        "encode_nil|<<\"[null]\">>",
    ];
    assert_eq!(lines, expected);
}

const DECODE_SEMANTICS: &str = r##"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    show("trailer", jiffy:decode(<<"1 2">>, [return_trailer])),
    show("no_trailer", jiffy:decode(<<"[1] ">>, [return_trailer])),
    show("range", catch_error(<<"[1, 1e400]">>)),
    show("bad_literal", catch_error(<<"[1, tru]">>)),
    show("syntax_beats_range", catch_error(<<"[1e400, ]">>)),
    show("trailing", catch_error(<<"[1]x">>)),
    show("truncated", catch_error(<<"[1,2">>)),
    show("bad_number", catch_error(<<"[01]">>)),
    show("bad_escape", catch_error(<<"\"a\\x\"">>)),
    show("big", jiffy:decode(<<"[123456789012345678901234567890, 9223372036854775807, -0]">>)),
    Deep = lists:foldl(fun(_, Acc) -> [Acc] end, [], lists:seq(1, 20000)),
    show("deep_roundtrip", jiffy:decode(jiffy:encode(Deep)) =:= Deep),
    ok.

catch_error(Bin) ->
    try jiffy:decode(Bin) catch error:Reason -> {error, Reason} end.

show(Tag, Value) -> io:format("~s|~0p~n", [Tag, Value]).
"##;

/// `return_trailer` wraps in `has_trailer`, out-of-range numbers raise
/// `{range, Text}` only for an otherwise valid document, error positions match
/// the NIF, and nesting depth is not capped.
#[test]
fn decode_follows_jiffy_for_options_errors_and_depth() {
    let Some(lines) = run_battery("jiffy_decode", DECODE_SEMANTICS) else {
        return;
    };
    let expected = [
        "trailer|{has_trailer,1,<<\"2\">>}",
        "no_trailer|[1]",
        "range|{error,{range,<<\"1e400\">>}}",
        "bad_literal|{error,{5,invalid_literal}}",
        "syntax_beats_range|{error,{9,invalid_json}}",
        "trailing|{error,{4,invalid_trailing_data}}",
        "truncated|{error,{5,truncated_json}}",
        "bad_number|{error,{2,invalid_number}}",
        "bad_escape|{error,{4,invalid_string}}",
        "big|[123456789012345678901234567890,9223372036854775807,0]",
        "deep_roundtrip|true",
    ];
    assert_eq!(lines, expected);
}
