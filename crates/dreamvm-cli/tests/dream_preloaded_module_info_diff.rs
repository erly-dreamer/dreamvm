//! Differential pin for `erlang:get_module_info/2` on ERTS preloaded modules,
//! DREAM vs the pinned OTP 29.0.5.
//!
//! ## The gap this guards
//!
//! ERTS preloaded modules (`erlang`, `init`, `prim_file`, `erts_internal`, ...)
//! are dispatched natively by DREAM and never built into a `DreamModule`. Once
//! they are registered in the code-server `preloaded_set` (so
//! `code:is_loaded(erlang)` / `erlang:module_loaded(erlang)` report `true` to
//! match OTP), any consumer that branches on `module_loaded/1` and then calls
//! `erlang:get_module_info(Mod, Key)` reaches a code path DREAM had no answer
//! for -- it raised `badarg` where OTP returns real data.
//!
//! The canonical victim is `xref` with `{builtins, true}`:
//! `xref:get_module_attrs/1` does
//! `case erlang:module_loaded(Mod) of true -> erlang:get_module_info(Mod,
//! attributes); ...`, so a `true` from `module_loaded` routes `erlang` into
//! `get_module_info(erlang, attributes)`. A `badarg` there crashes the xref
//! gen_server mid-query (`xref:q(S, "XU")` throws), which is exactly the
//! regression `dream_xref_live_analysis_diff` caught.
//!
//! ## The OTP contract (differential-verified, OTP 29.0.5)
//!
//! A preloaded module is loaded from a STRIPPED image baked into the ERTS
//! executable at build time. So for every preloaded module:
//!
//! - `get_module_info(Mod, attributes)` => `[]`   (chunk stripped)
//! - `get_module_info(Mod, compile)`    => `[]`   (chunk stripped)
//! - `get_module_info(Mod, module)`     => `Mod`
//! - `get_module_info(Mod, exports)`    => the real export list
//!
//! DREAM reads the on-disk `.beam` (which retains the attribute/compile chunks)
//! and must blank `attributes` + `compile` to reproduce the stripped image,
//! while keeping the real exports.
//!
//! ## Why `#[ignore]`
//!
//! Each run boots the full DREAM runtime to execute an escript plus the OTP
//! reference. Heavier than the default unit loop; run with
//! `cargo test -p dreamvm-cli --test dream_preloaded_module_info_diff -- --ignored`.

mod support;

use support::otp_root;

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

struct Run {
    stdout: String,
    stderr: String,
    code: i32,
    timed_out: bool,
}

fn run_bounded(mut cmd: Command, wall: Duration) -> Run {
    let start = Instant::now();
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn bounded command");

    let mut timed_out = false;
    loop {
        match child.try_wait().expect("poll bounded command") {
            Some(_) => break,
            None if start.elapsed() >= wall => {
                let _ = child.kill();
                timed_out = true;
                break;
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }

    let out = child.wait_with_output().expect("collect bounded command");
    Run {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        code: out.status.code().unwrap_or(-1),
        timed_out,
    }
}

/// Keep only the `label => value` contract lines.
fn contract_lines(s: &str) -> String {
    let mut out: Vec<&str> = s.lines().filter(|l| l.contains(" => ")).collect();
    out.push(""); // trailing newline parity
    out.join("\n")
}

/// The probe queries `get_module_info/2` on a spread of ERTS preloaded modules
/// for the keys a real consumer (xref) reads, printing one `label => value`
/// line per probe. The OTP reference and DREAM must agree byte-for-byte.
///
/// `module_loaded` must be `true` (so consumers branch into the
/// `get_module_info` path); `attributes` and `compile` must be `[]` (stripped
/// image); `module` must echo the atom; `exports` length must be the real
/// count.
///
/// Failing-first (pre-fix) DREAM output, for the record: every
/// `get_module_info(<preloaded>, _)` raised `badarg`, so the escript aborted
/// before printing the contract lines.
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
    let reference = run_bounded(sys, Duration::from_secs(20));
    assert!(!reference.timed_out, "OTP escript timed out");
    assert_eq!(
        reference.code, 0,
        "OTP escript stderr:\n{}",
        reference.stderr
    );

    // DREAM running the same escript through its own runtime.
    let mut dream = Command::new(dream_bin());
    dream
        .arg("escript")
        .arg(&script_path)
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off");
    let actual = run_bounded(dream, Duration::from_secs(40));

    assert!(
        !actual.timed_out,
        "dreamvm escript timed out; stderr:\n{}",
        actual.stderr
    );
    assert_eq!(actual.code, 0, "dreamvm escript stderr:\n{}", actual.stderr);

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
