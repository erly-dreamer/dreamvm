//! Real BEAM differential for the selected `erlang:make_tuple/3` constructor.

mod support;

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
    halt(0).
"#;

fn run(command: &mut Command) -> String {
    let output = command.output().expect("run tuple probe");
    assert!(output.status.success(), "probe failed: {output:?}");
    String::from_utf8(output.stdout).expect("tuple probe writes UTF-8")
}

#[test]
fn make_tuple3_matches_pinned_otp() {
    let Some(root) = otp_root() else {
        return;
    };
    let script = tempfile("make-tuple3-diff", ".escript", PROBE);
    let otp = run(Command::new(root.join("bin/escript")).arg(&script));
    let dream = run(
        Command::new(PathBuf::from(env!("CARGO_BIN_EXE_dreamvm")))
            .arg("escript")
            .arg(&script)
            .env("DREAM_OTP_ROOT", &root),
    );
    assert_eq!(dream, otp);
}
