//! Compare module information from preloaded and disk-loaded code against OTP.

#[allow(unused_imports)]
use crate::support;

use support::otp_root;

use std::process::Command;
use std::time::Duration;

/// Keep only the `label => value` contract lines.
fn contract_lines(s: &str) -> String {
    let mut out: Vec<&str> = s.lines().filter(|l| l.contains(" => ")).collect();
    out.push(""); // trailing newline parity
    out.join("\n")
}

/// ERTS preloads stripped images. Both arities must expose empty attributes
/// and compile info while preserving the original exports. The disk-loaded
/// module also exercises direct, apply, and fun call routes.
const BATTERY: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Mods = [erlang, init, prim_file, erts_internal, atomics, persistent_term],
    [probe(M) || M <- Mods],
    route_probe(lists),
    ok.

probe(M) ->
    pp(io_lib:format("~w.module_loaded", [M]), erlang:module_loaded(M)),
    pp(io_lib:format("~w.module", [M]), erlang:get_module_info(M, module)),
    pp(io_lib:format("~w.attributes", [M]), erlang:get_module_info(M, attributes)),
    pp(io_lib:format("~w.compile", [M]), erlang:get_module_info(M, compile)),
    Info = erlang:get_module_info(M),
    pp(io_lib:format("~w.info_metadata", [M]),
       {proplists:get_value(attributes, Info), proplists:get_value(compile, Info)}),
    pp(io_lib:format("~w.exports_len", [M]),
       length(erlang:get_module_info(M, exports))).

route_probe(M) ->
    All = erlang:get_module_info(M),
    pp("routes.info_keys", [K || {K, _} <- All]),
    Keys = [module, md5, exports, functions, nifs, attributes, compile,
            native_addresses, native],
    [pp(io_lib:format("routes.~w", [K]), shape(erlang:get_module_info(M, K)))
     || K <- Keys],
    Direct = tail_direct(M, module),
    Apply3 = tail_apply3(M, module),
    F = fun erlang:get_module_info/2,
    CallFun = tail_fun(F, M, module),
    Apply2 = apply(F, [M, module]),
    [Staged] = lists:map(fun erlang:get_module_info/1, [M]),
    pp("routes.equal", Direct =:= Apply3 andalso Apply3 =:= CallFun
       andalso CallFun =:= Apply2 andalso Staged =:= All).

tail_direct(M, K) -> erlang:get_module_info(M, K).
tail_apply3(M, K) -> apply(erlang, get_module_info, [M, K]).
tail_fun(F, M, K) -> F(M, K).

shape(V) when is_list(V) -> {list, length(V)};
shape(V) when is_binary(V) -> {binary, byte_size(V)};
shape(V) when is_atom(V) -> {atom, V};
shape(_) -> other.

pp(L, V) -> io:format("~s => ~p~n", [L, V]).
"#;

#[test]
fn preloaded_get_module_info_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };

    let script_path = support::tempfile("preloaded-module-info", ".escript", BATTERY);

    // Reference: pinned OTP escript.
    let mut sys = Command::new(otp_root.join("bin").join("escript"));
    sys.arg(&script_path);
    let reference = support::run_bounded(sys, Duration::from_secs(20));
    assert!(!reference.timed_out, "OTP escript timed out");
    assert_eq!(
        reference.code(),
        0,
        "OTP escript stderr:\n{}",
        reference.stderr
    );

    // DREAM running the same escript through its own runtime.
    let mut dream = Command::new(support::dream_bin());
    dream
        .arg("escript")
        .arg(&script_path)
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off");
    let actual = support::run_bounded(dream, Duration::from_secs(40));

    assert!(
        !actual.timed_out,
        "dreamvm escript timed out; stderr:\n{}",
        actual.stderr
    );
    assert_eq!(
        actual.code(),
        0,
        "dreamvm escript stderr:\n{}",
        actual.stderr
    );

    // The exact OTP contract (asserted directly so a reference drift is caught,
    // not just a DREAM-vs-reference equality). A preloaded module reports
    // module_loaded=true, attributes=[], compile=[], with the real exports.
    for needle in [
        "erlang.module_loaded => true",
        "erlang.module => erlang",
        "erlang.attributes => []",
        "erlang.compile => []",
        "erlang.exports_len => 353",
        "prim_file.attributes => []",
        "prim_file.compile => []",
        "erts_internal.attributes => []",
        "routes.info_keys => [module,exports,attributes,compile,md5]",
        "routes.md5 => {binary,16}",
        "routes.native_addresses => {list,0}",
        "routes.native => {atom,false}",
        "routes.equal => true",
    ] {
        assert!(
            reference.stdout.contains(needle),
            "OTP reference missing expected line `{needle}`:\n{}",
            reference.stdout
        );
    }

    assert_eq!(
        contract_lines(&actual.stdout),
        contract_lines(&reference.stdout),
        "DREAM get_module_info output diverged from OTP.\n\
         --- OTP ---\n{}\n--- DREAM ---\n{}",
        reference.stdout,
        actual.stdout
    );
}
