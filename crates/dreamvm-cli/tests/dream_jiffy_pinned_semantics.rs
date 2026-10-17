//! Native `jiffy` vs values recorded from the real jiffy 2.0.1 C NIF.
//!
//! OTP ships no `jiffy`, so the expectations below are literals captured by
//! building the hex package `jiffy-2.0.1` against the pinned OTP and calling
//! it. Each battery prints `tag|value` lines that must match byte for byte.

mod support;
use support::{otp_root, result_lines, run_dream_escript, tempdir};

fn run_battery(name: &str, source: &str) -> Vec<String> {
    let Some(otp_root) = otp_root() else {
        return Vec::new();
    };
    let dir = tempdir(name);
    let script = dir.join(format!("{name}.escript"));
    std::fs::write(&script, source).expect("write battery");
    result_lines(&run_dream_escript(&otp_root, &script, &[]))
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
    let lines = run_battery("jiffy_float", FLOAT_ENCODING);
    if lines.is_empty() {
        return;
    }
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
    let lines = run_battery("jiffy_use_nil", USE_NIL);
    if lines.is_empty() {
        return;
    }
    let expected = [
        "use_nil|[nil]",
        "use_nil_then_null_term|[foo]",
        "null_term_then_use_nil|[nil]",
        "encode_nil|<<\"[null]\">>",
    ];
    assert_eq!(lines, expected);
}
