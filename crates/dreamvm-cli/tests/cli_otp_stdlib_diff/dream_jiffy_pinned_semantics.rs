//! Native `jiffy` vs values recorded from the real jiffy 2.0.1 C NIF.
//!
//! OTP ships no `jiffy`, so the expectations below are literals captured by
//! building the hex package `jiffy-2.0.1` against the pinned OTP and calling
//! it. Each battery prints `tag|value` lines that must match byte for byte.

#[allow(unused_imports)]
use crate::support;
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
        .env("DREAMVM_OTP_ROOT", &otp_root)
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
    %% Range errors come from jiffy:finish_decode/1, after the whole document parsed:
    %% the first failing value in its traversal order, never a value dedupe_keys dropped.
    show("first_range", catch_error(<<"[1, 1e400, 2e400]">>)),
    show("deduped_range", jiffy:decode(<<"{\"a\":1e400,\"a\":1}">>, [dedupe_keys])),
    show("map_order_range", catch_error(<<"{\"b\":1e500,\"a\":1e400}">>, [return_maps])),
    show("trailer_range", catch_error(<<"[1e400] x">>, [return_trailer])),
    show("trailing", catch_error(<<"[1]x">>)),
    show("truncated", catch_error(<<"[1,2">>)),
    show("bad_number", catch_error(<<"[01]">>)),
    show("bad_escape", catch_error(<<"\"a\\x\"">>)),
    show("big", jiffy:decode(<<"[123456789012345678901234567890, 9223372036854775807, -0]">>)),
    Deep = lists:foldl(fun(_, Acc) -> [Acc] end, [], lists:seq(1, 20000)),
    show("deep_roundtrip", jiffy:decode(jiffy:encode(Deep)) =:= Deep),
    ok.

catch_error(Bin) ->
    catch_error(Bin, []).

catch_error(Bin, Opts) ->
    try jiffy:decode(Bin, Opts) catch error:Reason -> {error, Reason} end.

show(Tag, Value) -> io:format("~s|~0p~n", [Tag, Value]).
"##;

const LARGE_LITERAL_MAP: &str = r##"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {large_map, Map} = large_literal(),
    Expected = maps:from_list([
        {<<"k", (integer_to_binary(I))/binary>>, I}
        || I <- lists:seq(0, 39)
    ]),
    Encoded = iolist_to_binary(jiffy:encode(Map)),
    Decoded = jiffy:decode(Encoded, [return_maps]),
    io:format("literal_size|~B~n", [map_size(Map)]),
    io:format("literal_content|~p~n", [Map =:= Expected]),
    io:format("roundtrip|~p~n", [Decoded =:= Expected]),
    io:format("encoded|~p~n", [byte_size(Encoded) > 0]),
    ok.

large_literal() ->
    {large_map,
     #{<<"k0">> => 0, <<"k1">> => 1, <<"k2">> => 2, <<"k3">> => 3,
      <<"k4">> => 4, <<"k5">> => 5, <<"k6">> => 6, <<"k7">> => 7,
      <<"k8">> => 8, <<"k9">> => 9, <<"k10">> => 10, <<"k11">> => 11,
      <<"k12">> => 12, <<"k13">> => 13, <<"k14">> => 14, <<"k15">> => 15,
      <<"k16">> => 16, <<"k17">> => 17, <<"k18">> => 18, <<"k19">> => 19,
      <<"k20">> => 20, <<"k21">> => 21, <<"k22">> => 22, <<"k23">> => 23,
      <<"k24">> => 24, <<"k25">> => 25, <<"k26">> => 26, <<"k27">> => 27,
      <<"k28">> => 28, <<"k29">> => 29, <<"k30">> => 30, <<"k31">> => 31,
      <<"k32">> => 32, <<"k33">> => 33, <<"k34">> => 34, <<"k35">> => 35,
      <<"k36">> => 36, <<"k37">> => 37, <<"k38">> => 38, <<"k39">> => 39}}.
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
        "first_range|{error,{range,<<\"1e400\">>}}",
        "deduped_range|{[{<<\"a\">>,1}]}",
        "map_order_range|{error,{range,<<\"1e400\">>}}",
        "trailer_range|{error,{range,<<\"1e400\">>}}",
        "trailing|{error,{4,invalid_trailing_data}}",
        "truncated|{error,{5,truncated_json}}",
        "bad_number|{error,{2,invalid_number}}",
        "bad_escape|{error,{4,invalid_string}}",
        "big|[123456789012345678901234567890,9223372036854775807,0]",
        "deep_roundtrip|true",
    ];
    assert_eq!(lines, expected);
}

/// A module's literal map exercises Jiffy's exact-key snapshot path above the
/// small-map representation, then checks a real encode/decode consumer pair.
#[test]
fn jiffy_roundtrips_a_large_literal_map() {
    let Some(lines) = run_battery("jiffy_large_literal_map", LARGE_LITERAL_MAP) else {
        return;
    };
    let expected = [
        "literal_size|40",
        "literal_content|true",
        "roundtrip|true",
        "encoded|true",
    ];
    assert_eq!(lines, expected);
}
