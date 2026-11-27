//! Real BEAM differential for selected tuple constructors and field BIFs.

#[allow(unused_imports)]
use crate::support;

use std::path::PathBuf;
use std::process::Command;

use support::{otp_root, tempfile};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Pr = fun(Tag, Value) -> io:format("~s=~0tp~n", [Tag, Value]) end,
    Result = fun(F) -> try F() catch error:Reason -> {error, Reason} end end,
    Pr("EMPTY", erlang:make_tuple(0, ignored, [])),
    Pr("DEFAULT", erlang:make_tuple(3, {nested, [1]}, [])),
    Pr("LAST_WINS", erlang:make_tuple(3, x, [{2, first}, {1, [a]}, {2, last}])),
    Pr("IMPROPER", Result(fun() -> erlang:make_tuple(1, x, [{1, ok} | bad]) end)),
    Pr("BAD_PAIR", Result(fun() -> erlang:make_tuple(1, x, [{1, ok, extra}]) end)),
    Pr("BAD_INDEX", Result(fun() -> erlang:make_tuple(1, x, [{0, ok}]) end)),
    Pr("ELEMENT", erlang:element(2, {a, {nested, [b]}})),
    Pr("TUPLE_SIZE", erlang:tuple_size({a, b, c})),
    Pr("DELETE", erlang:delete_element(2, {a, b, c})),
    Pr("INSERT", erlang:insert_element(2, {a, c}, b)),
    Pr("APPEND", erlang:append_element({a, b}, c)),
    Pr("SET", erlang:setelement(2, {a, b}, {nested, [c]})),
    Pr("BAD_DELETE", Result(fun() -> erlang:delete_element(0, {a}) end)),
    Pr("BAD_INSERT", Result(fun() -> erlang:insert_element(3, {}, x) end)),
    Pr("TO_LIST", erlang:tuple_to_list({a, {nested, [b]}, 3})),
    Pr("TO_TUPLE", erlang:list_to_tuple([a, {nested, [b]}, 3])),
    Pr("BAD_TO_LIST", Result(fun() -> erlang:tuple_to_list([a]) end)),
    Pr("BAD_TO_TUPLE", Result(fun() -> erlang:list_to_tuple([a | bad]) end)),
    halt(0).
"#;

fn run(command: &mut Command) -> String {
    let output = command.output().expect("run tuple probe");
    assert!(output.status.success(), "probe failed: {output:?}");
    String::from_utf8(output.stdout).expect("tuple probe writes UTF-8")
}

#[test]
fn selected_tuple_bifs_match_pinned_otp() {
    let Some(root) = otp_root() else {
        return;
    };
    let script = tempfile("make-tuple3-diff", ".escript", PROBE);
    let otp = run(Command::new(root.join("bin/escript")).arg(&script));
    let dream = run(Command::new(PathBuf::from(env!("CARGO_BIN_EXE_dreamvm")))
        .arg("escript")
        .arg(&script)
        .env("DREAMVM_OTP_ROOT", &root));
    assert_eq!(dream, otp);
}
