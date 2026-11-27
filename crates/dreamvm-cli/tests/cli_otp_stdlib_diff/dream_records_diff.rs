//! Real BEAM differential for OTP 29 native records module BIFs.

#[allow(unused_imports)]
use crate::support;

use std::path::PathBuf;
use std::process::Command;

use support::{otp_root, tempfile};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Pr = fun(Tag, Value) -> io:format("~s=~0tp~n", [Tag, Value]) end,
    Result = fun(F) -> try F() catch Class:Reason -> {Class, Reason} end end,
    R = records:create(test_mod, rec, [{a, 1}, {b, 2}, {c, [3, 4]}], #{is_exported => true}),
    Pr("MOD", records:get_module(R)),
    Pr("NAME", records:get_name(R)),
    Pr("FIELDS", records:get_field_names(R)),
    Pr("IS_EXP", records:is_exported(R)),
    Pr("GET_A", records:get(a, R)),
    Pr("GET_C", records:get(c, R)),
    R2 = records:update(R, test_mod, rec, #{b => 99}),
    Pr("UPDATE_B", records:get(b, R2)),
    Pr("UPDATE_A_UNTOUCHED", records:get(a, R2)),
    R3 = records:update(R2, '_', '_', #{a => 42}),
    Pr("WILD_A", records:get(a, R3)),
    Pr("WILD_B", records:get(b, R3)),
    Fields = [{list_to_atom("f" ++ integer_to_list(I)), I} || I <- lists:seq(1, 40)],
    BigRec = records:create(big_mod, big_rec, Fields, #{is_exported => false}),
    BigMap = maps:from_list([{list_to_atom("f" ++ integer_to_list(I)), I * 100} || I <- lists:seq(1, 35)]),
    UpdatedBig = records:update(BigRec, big_mod, big_rec, BigMap),
    Pr("HAMT_F1", records:get(f1, UpdatedBig)),
    Pr("HAMT_F35", records:get(f35, UpdatedBig)),
    Pr("HAMT_F40", records:get(f40, UpdatedBig)),
    Pr("BADRECORD_GET_FIELDS", Result(fun() -> records:get_field_names(not_a_record) end)),
    Pr("BADRECORD_IS_EXP", Result(fun() -> records:is_exported(not_a_record) end)),
    Pr("BADRECORD_UPDATE_NONREC", Result(fun() -> records:update(not_a_record, test_mod, rec, #{}) end)),
    Pr("BADRECORD_CREATE_MOD", Result(fun() -> records:create(123, rec, [], #{is_exported => true}) end)),
    Pr("BADRECORD_CREATE_NAME", Result(fun() -> records:create(test_mod, 123, [], #{is_exported => true}) end)),
    Pr("BADRECORD_UPDATE_MOD", Result(fun() -> records:update(R, wrong_mod, rec, #{}) end)),
    Pr("BADRECORD_UPDATE_NAME", Result(fun() -> records:update(R, test_mod, wrong_rec, #{}) end)),
    Pr("BADMAP_CREATE", Result(fun() -> records:create(test_mod, rec, [], not_a_map) end)),
    Pr("BADMAP_UPDATE", Result(fun() -> records:update(R, test_mod, rec, not_a_map) end)),
    Pr("BADFIELD_CREATE", Result(fun() -> records:create(test_mod, rec, [{123, 1}], #{is_exported => true}) end)),
    Pr("BADFIELD_UPDATE_NONATOM", Result(fun() -> records:update(R, test_mod, rec, #{123 => 1}) end)),
    Pr("BADFIELD_UPDATE_UNKNOWN", Result(fun() -> records:update(R, test_mod, rec, #{unknown => 1}) end)),
    Pr("BADARG_GET_MISSING", Result(fun() -> records:get(missing, R) end)),
    Pr("BADARG_GET_NONREC", Result(fun() -> records:get(a, not_a_record) end)),
    Pr("BADARG_GET_DEF_NONEXIST", Result(fun() -> records:get_definition(no_such_mod, no_such_rec) end)),
    Pr("BADARG_GET_DEF_NONATOM", Result(fun() -> records:get_definition(123, rec) end)),
    Pr("BADARG_CREATE_DUPE", Result(fun() -> records:create(test_mod, rec, [{a, 1}, {a, 2}], #{is_exported => true}) end)),
    Pr("BADARG_CREATE_IMPROPER", Result(fun() -> records:create(test_mod, rec, [{a, 1} | bad], #{is_exported => true}) end)),
    halt(0).
"#;

fn run(command: &mut Command) -> String {
    let output = command.output().expect("run records probe");
    assert!(output.status.success(), "probe failed: {output:?}");
    String::from_utf8(output.stdout).expect("records probe writes UTF-8")
}

#[test]
fn selected_records_bifs_match_pinned_otp() {
    let Some(root) = otp_root() else {
        return;
    };
    let script = tempfile("records-bifs-diff", ".escript", PROBE);
    let otp = run(Command::new(root.join("bin/escript")).arg(&script));
    let dream = run(Command::new(PathBuf::from(env!("CARGO_BIN_EXE_dreamvm")))
        .arg("escript")
        .arg(&script)
        .env("DREAMVM_OTP_ROOT", &root));
    assert_eq!(dream, otp);
}
