//! Inline Erlang and Elixir source compiled and evaluated inside DREAM, without
//! an `erlc` subprocess or temporary source files.
//!
//! The suite covers:
//!
//! - compiling, loading, and running inline Erlang with DREAM's hosted OTP
//!   compiler;
//! - byte-for-byte comparison of `compile:forms/2` output with C BEAM;
//! - OTP compile diagnostics and `erl_eval` bindings;
//! - inline Erlang and Elixir calling a native Rust process in a live VM;
//! - `erlang:load_module/2` accepting DREAM's prepared-code handle; and
//! - the requirement that the `:elixir` application be started before
//!   evaluating `defmodule`.

use std::time::Duration;

use dreamvm_test::{
    Atom, Decode, Encode, LiveVm, OwnedTerm, Pid, Request, TestVmError, Vm, stub_server,
};

fn small(value: i64) -> OwnedTerm {
    OwnedTerm::portable_small(value).expect("test integer is portable")
}

fn assert_small(value: &OwnedTerm, expected: i64) {
    assert_eq!(value.as_portable_small(), Some(expected));
}

/// Every test self-skips without a toolchain (the `NoOtpRoot` contract), so the
/// suite still runs on a box with no OTP.
macro_rules! vm_or_skip {
    () => {
        match Vm::with_otp() {
            Ok(vm) => vm,
            Err(TestVmError::NoOtpRoot) => {
                eprintln!("SKIP: no OTP root");
                return;
            }
            Err(e) => panic!("{e}"),
        }
    };
}

const ADDER: &str = "-module(adder).\n\
                     -export([add/2, twice/1]).\n\
                     add(A, B) -> A + B.\n\
                     twice(X) -> add(X, X).\n";

#[test]
fn dream_compiles_and_runs_inline_erlang() {
    let mut vm = vm_or_skip!();

    let compiled = vm.load_erl(ADDER).expect("compile + load");
    assert_eq!(compiled.module, "adder");
    assert!(!compiled.bytes.is_empty());

    let sum = vm
        .call("adder", "add", &[small(3), small(4)])
        .expect("adder:add/2");
    assert_small(&sum, 7);

    // An intra-module call inside the freshly compiled module, too.
    let twice = vm.call("adder", "twice", &[small(21)]).expect("twice/1");
    assert_small(&twice, 42);
}

/// Compare one source input through DREAM and the pinned C BEAM compiler.
///
/// DREAM runs `erl_scan -> erl_parse -> compile:forms/2` on the source; C BEAM
/// runs the same pipeline on the same source, out of process, under the pinned
/// OTP. The `.beam` images must be byte-for-byte identical. A bug while DREAM
/// executes the compiler therefore fails here instead of producing a subtly
/// wrong inline fixture.
///
/// **Why the reference is `compile:forms` and not `erlc`.** Byte-comparing
/// against `erlc` is not possible even between two stock OTP runs: `erlc`
/// compiles a file through `epp`, so its image carries a `Meta` chunk
/// (`enabled_features`), a `Line` chunk with a source-name entry, and therefore
/// a different `Attr` `vsn` MD5. `compile:forms/2` has no file and emits none of
/// those. That is an OTP-side property of the two entry points, not a DREAM
/// divergence. The reference is therefore OTP running the identical entry
/// point. Nothing is normalized beyond the `deterministic` option passed on
/// both sides.
#[test]
fn in_vm_compile_matches_c_beam_byte_for_byte() {
    let vm = vm_or_skip!();

    let ours = vm.compile_erl(ADDER).expect("in-VM compile");
    let theirs = c_beam_compile_forms(ADDER);

    assert_eq!(
        ours.bytes.len(),
        theirs.len(),
        "DREAM and C BEAM produced different-sized images from the same forms \
         ({} vs {} bytes) -- DREAM's hosted OTP compiler DIVERGES",
        ours.bytes.len(),
        theirs.len()
    );
    assert!(
        ours.bytes == theirs,
        "DREAM and C BEAM produced different bytes from the same forms -- \
         DREAM's hosted OTP compiler DIVERGES (first difference at offset {:?})",
        ours.bytes
            .iter()
            .zip(&theirs)
            .position(|(a, b)| a != b)
            .unwrap_or(0)
    );
}

/// The oracle: C BEAM running the very pipeline `Vm::compile_erl` runs on DREAM.
fn c_beam_compile_forms(src: &str) -> Vec<u8> {
    let dir = std::env::temp_dir().join(format!(
        "dream-compile-oracle-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let src_path = dir.join("src.erl");
    let out_path = dir.join("out.beam");
    std::fs::write(&src_path, src).unwrap();

    // Same options, same order, same entry point as `source::compile_erl`.
    let script = format!(
        r#"{{ok, Src}} = file:read_file("{src}"),
           {{ok, Ts, _}} = erl_scan:string(binary_to_list(Src)),
           Split = fun Split(Toks) ->
               case lists:splitwith(fun(T) -> element(1, T) =/= dot end, Toks) of
                   {{[], []}} -> [];
                   {{Form, [Dot | Rest]}} -> [Form ++ [Dot] | Split(Rest)]
               end
           end,
           Forms = [begin {{ok, F}} = erl_parse:parse_form(C), F end || C <- Split(Ts)],
           {{ok, _, Bin}} = compile:forms(Forms, [binary, return_errors, deterministic]),
           ok = file:write_file("{out}", Bin),
           halt(0)."#,
        src = src_path.display(),
        out = out_path.display(),
    );
    // Resolve the oracle explicitly. A bare `erl` would resolve from PATH,
    // where DREAM's own compatibility entry may sit first -- and this test
    // compares `compile:forms/2` output byte-for-byte, so DREAM-versus-DREAM
    // would pass while proving nothing.
    let otp = dreamvm_test::toolchain::OtpInstallation::discover()
        .expect("the pinned C BEAM oracle must be resolvable");
    otp.require_canonical_beam()
        .expect("the compile:forms oracle must be the C BEAM, not DREAM");
    let erl = otp.executable("erl").expect("pinned erl");
    let run = std::process::Command::new(&erl)
        .args(["-noshell", "-boot", "no_dot_erlang", "-eval", &script])
        .output()
        .expect("pinned erl runs");
    assert!(
        run.status.success(),
        "the C BEAM oracle failed: {}{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let bytes = std::fs::read(&out_path).expect("oracle image");
    let _ = std::fs::remove_dir_all(&dir);
    bytes
}

#[test]
fn a_compile_error_comes_back_as_otps_own_diagnostic() {
    let vm = vm_or_skip!();

    // An unbound variable: valid syntax, rejected by `erl_lint` inside
    // `compile:forms/2` -- so this exercises the COMPILER's diagnostic path,
    // not the scanner's.
    let err = vm
        .compile_erl("-module(bad).\n-export([go/0]).\ngo() -> X + 1.\n")
        .expect_err("X is unbound");
    let msg = err.to_string();
    assert!(
        matches!(err, TestVmError::ErlCompile(_)),
        "expected a compile error, got: {err:?}"
    );
    // OTP's own wording: "variable 'X' is unbound". Assert on the passthrough
    // (a location + OTP's sentence), not on exact phrasing an OTP bump could
    // reword.
    assert!(
        msg.contains("unbound"),
        "the diagnostic should be OTP's own text: {msg}"
    );
    assert!(
        msg.contains("3:"),
        "the diagnostic should name the offending line: {msg}"
    );

    // And the scanner's path, for a genuinely unparseable source.
    let err = vm
        .compile_erl("-module(bad2).\ngo( -> ok.\n")
        .expect_err("unbalanced parens");
    assert!(
        matches!(err, TestVmError::ErlSyntax(_)),
        "expected a syntax error, got: {err:?}"
    );
    assert!(
        err.to_string().contains("syntax error"),
        "expected OTP's syntax-error text: {err}"
    );
}

#[test]
fn dream_evaluates_inline_erlang_expressions() {
    let vm = vm_or_skip!();

    // Against OTP modules lazily loaded from the code path.
    let sum = vm.eval_erl("lists:sum([1, 2, 3, 4]).").expect("eval");
    assert_small(&sum, 10);

    // A multi-expression sequence: the LAST expression's value is the result.
    let v = vm
        .eval_erl("X = 20, Y = 22, X + Y.")
        .expect("multi-expression eval");
    assert_small(&v, 42);

    // With a Rust-built term bound in.
    let xs = vm.eval_erl("[41, 1].").expect("owned list binding");
    let bound = vm
        .eval_erl_with("lists:sum(Xs).", &[("Xs", xs)])
        .expect("eval with bindings");
    assert_small(&bound, 42);

    // Key search compares numeric values with ==; member uses =:=.
    let searched = vm
        .eval_erl(
            "false = lists:keymember(needle, 1, [{wrong, 1}]), \
             {needle, 2} = lists:keyfind(needle, 1, [{wrong, 1}, {needle, 2}]), \
             {1.0, ok} = lists:keyfind(1, 1, [{1.0, ok}]), \
             false = lists:member(1, [1.0]), 42.",
        )
        .expect("rooted list search preserves immediate and numeric equality");
    assert_small(&searched, 42);
}

#[test]
fn keyfind_small_integer_lossy_float_matches_otp() {
    let vm = vm_or_skip!();
    // OTP's is_small(Key) fast path in keyfind/keysearch/keymember casts 60-bit
    // small-integer keys to double, matching floats where `Key == Float` in Erlang is false.
    let expr = "SmallKey = 9007199254740993, \
                Float = 9007199254740992.0, \
                false = (SmallKey == Float), \
                {Float, a} = lists:keyfind(SmallKey, 1, [{Float, a}]), \
                true = lists:keymember(SmallKey, 1, [{Float, a}]), \
                {value, {Float, a}} = lists:keysearch(SmallKey, 1, [{Float, a}]), \
                false = lists:keyfind(Float, 1, [{SmallKey, a}]), \
                false = lists:keymember(Float, 1, [{SmallKey, a}]), \
                false = lists:keysearch(Float, 1, [{SmallKey, a}]), \
                false = lists:keyfind(SmallKey, 1, [{9007199254740992, a}]), \
                NegSmallKey = -9007199254740993, \
                NegFloat = -9007199254740992.0, \
                false = (NegSmallKey == NegFloat), \
                {NegFloat, a} = lists:keyfind(NegSmallKey, 1, [{NegFloat, a}]), \
                true = lists:keymember(NegSmallKey, 1, [{NegFloat, a}]), \
                {value, {NegFloat, a}} = lists:keysearch(NegSmallKey, 1, [{NegFloat, a}]), \
                false = lists:keyfind(NegFloat, 1, [{NegSmallKey, a}]), \
                BigKey = 1 bsl 59, \
                BigFloat = (1 bsl 59) * 1.0, \
                {BigFloat, b} = lists:keyfind(BigKey, 1, [{BigFloat, b}]), \
                false = lists:keyfind(BigKey, 1, [{(1 bsl 59) + 1, b}]), \
                42.";
    let res = vm.eval_erl(expr).expect("eval");
    assert_small(&res, 42);
}

/// A module compiled in-memory, then CALLED from an inline eval -- rungs 3 and 4
/// composed, all inside one VM.
#[test]
fn inline_eval_calls_an_inline_compiled_module() {
    let mut vm = vm_or_skip!();
    vm.load_erl(ADDER).expect("compile + load");
    let v = vm.eval_erl("adder:twice(4).").expect("eval");
    assert_small(&v, 8);
}

/// The payoff: inline Erlang, evaluated against a LIVE VM, `gen_server:call`s a
/// **native Rust process**.
///
/// This is the shape the interop surface actually needs from a test helper --
/// three lines of Erlang glue, written where the Rust test can see them, with no
/// `.beam` fixture committed to exercise them.
#[test]
fn inline_erlang_calls_a_native_rust_gen_server_on_a_live_vm() {
    let vm = match LiveVm::with_otp() {
        Ok(vm) => vm,
        Err(TestVmError::NoOtpRoot) => {
            eprintln!("SKIP: no OTP root");
            return;
        }
        Err(e) => panic!("{e}"),
    };

    // The live VM's own message sink is a native Rust process (a `RustProcess`
    // driven by the scheduler) registered under a name. Inline Erlang sends to
    // it by name, and the Rust side observes the delivery.
    let sink = vm.sink();
    let _ = vm
        .eval_erl_with(
            "Name ! {hello, 42}.",
            &[("Name", OwnedTerm::portable_atom(sink.clone()))],
            Duration::from_secs(2),
        )
        .expect("inline send to the native process");

    let (tag, n): (Atom, i64) = vm.assert_received();
    assert_eq!((tag.as_str(), n), ("hello", 42));

    // ... and the reverse direction: a Rust-held pid handed INTO the snippet.
    let pid_term = vm
        .eval_erl_with(
            "erlang:whereis(Name).",
            &[("Name", OwnedTerm::portable_atom(sink.clone()))],
            Duration::from_secs(2),
        )
        .expect("whereis");
    assert_eq!(
        pid_term.decode::<Pid>().ok(),
        Some(vm.sink_pid()),
        "whereis(sink) should resolve the native process's pid, got {pid_term:?}"
    );
}

#[derive(Encode, Decode)]
#[term(tuple)]
struct Add {
    left: i64,
    right: i64,
}

impl Request for Add {
    type Reply = i64;
}

/// Inline Erlang calls a typed Rust stub through the ordinary gen-server wire.
#[test]
fn inline_erlang_gen_server_calls_a_native_rust_server() {
    let vm = match LiveVm::with_otp() {
        Ok(vm) => vm,
        Err(TestVmError::NoOtpRoot) => {
            eprintln!("SKIP: no OTP root");
            return;
        }
        Err(e) => panic!("{e}"),
    };

    let _adder = stub_server::<Add>(&vm, "adder", |request| request.left + request.right)
        .expect("start typed adder stub");

    let registered = vm
        .eval_erl_with_timeout("erlang:whereis(adder).", Duration::from_secs(2))
        .expect("the native server is registered in the live VM");
    assert_eq!(
        registered.decode::<Pid>().ok(),
        Some(_adder.pid()),
        "registered adder pid: {registered:?}"
    );

    let sum = vm
        .eval_erl("gen_server:call(adder, {add, 2, 40}).")
        .expect("inline gen_server:call into the Rust server");
    assert_small(&sum, 42);
}

/// A module compiled in memory and loaded into the running VM via
/// `code:load_binary/3`, then called by a live process.
#[test]
fn live_vm_loads_an_inline_compiled_module() {
    let vm = match LiveVm::with_otp() {
        Ok(vm) => vm,
        Err(TestVmError::NoOtpRoot) => {
            eprintln!("SKIP: no OTP root");
            return;
        }
        Err(e) => panic!("{e}"),
    };

    let compiled = vm
        .load_erl(ADDER, Duration::from_secs(10))
        .expect("compile + load_binary");
    assert_eq!(compiled.module, "adder");

    let v = vm
        .eval_erl_with_timeout("adder:twice(21).", Duration::from_secs(2))
        .expect("call it from the VM");
    assert_small(&v, 42);
}

/// `erlang:load_module/2` is not a BIF: it is OTP bytecode in `erlang.erl`, and
/// it guards its prepared-code handle:
///
/// ```erlang
/// case erlang:prepare_loading(Mod, Code) of
///     {error,_}=Error -> Error;
///     Prep when erlang:is_reference(Prep) -> ...
/// end
/// ```
///
/// The prepared-code handle must be a reference, matching OTP's opaque
/// `prepared_code()` type. Returning a tuple instead makes this code raise
/// `case_clause` before the module can load.
#[test]
fn erlang_load_module_returns_the_module_tuple() {
    let vm = match LiveVm::with_otp() {
        Ok(vm) => vm,
        Err(TestVmError::NoOtpRoot) => {
            eprintln!("SKIP: no OTP root");
            return;
        }
        Err(e) => panic!("{e}"),
    };

    // Compile without loading, then drive OTP's own erlang.erl load path.
    let plain = vm_or_skip!();
    let compiled = plain.compile_erl(ADDER).expect("compile");

    let binary = compiled
        .bytes
        .iter()
        .map(u8::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let loaded = vm
        .eval_erl_with(
            &format!("erlang:load_module(M, <<{binary}>>)."),
            &[("M", OwnedTerm::portable_atom("adder".parse().unwrap()))],
            // Cold OTP scan, parse and evaluation share this budget. The
            // assertions below certify loading semantics, not latency.
            Duration::from_secs(10),
        )
        .expect("erlang:load_module/2 must not raise");

    // C BEAM: `{module, adder}`.
    let (tag, module): (Atom, Atom) = loaded
        .decode()
        .unwrap_or_else(|_| panic!("expected {{module, adder}}, got {loaded:?}"));
    assert_eq!((tag.as_str(), module.as_str()), ("module", "adder"));

    // And the module is genuinely callable afterwards.
    assert_small(
        &vm.eval_erl_with_timeout("adder:add(1, 2).", Duration::from_secs(2))
            .expect("call"),
        3,
    );
}

/// A VM with no OTP code path gives a clear, actionable error rather than a
/// mysterious `undef`.
#[test]
fn inline_source_without_otp_says_so() {
    let vm = Vm::new();
    let err = vm.compile_erl(ADDER).expect_err("no OTP on the code path");
    assert!(
        matches!(err, TestVmError::ModuleNotOnCodePath(ref m) if m == "erl_scan"),
        "expected ModuleNotOnCodePath(erl_scan), got: {err:?}"
    );
    assert!(err.to_string().contains("Vm::with_otp"));
}

// ---------------------------------------------------------------------------
// Elixir
// ---------------------------------------------------------------------------

fn explicit_elixir_roots() -> Option<(std::path::PathBuf, std::path::PathBuf)> {
    let otp = dreamvm_test::otp_root().ok()?;
    // `DREAMVM_ELIXIR_ROOT`, then the `elixir` on PATH, using the same order
    // through the shared resolver that also rejects DREAM's own `elixir`
    // compatibility entry.
    let elixir = dreamvm_test::toolchain::ElixirInstallation::discover().ok()?;
    Some((otp, elixir.root().to_path_buf()))
}

#[test]
fn explicit_elixir_roots_evaluate_without_facade_discovery() {
    let Some((otp, elixir)) = explicit_elixir_roots() else {
        eprintln!("SKIP: no OTP/Elixir toolchain");
        return;
    };

    let vm = Vm::with_elixir_roots(otp, elixir).expect("explicit toolchain roots");
    assert_small(&vm.eval_ex("Enum.sum([20, 22])").expect("Elixir eval"), 42);
}

/// DREAM evaluates inline **Elixir** through the hosted `Code.eval_string/2`.
///
/// Every one of these is DREAM running Elixir's own evaluator: remote calls into
/// `Enum`, bindings, string interpolation, a real pid.
#[test]
fn dream_evaluates_inline_elixir_expressions() {
    let vm = match Vm::with_elixir() {
        Ok(vm) => vm,
        Err(TestVmError::NoOtpRoot) | Err(TestVmError::NoElixirRoot) => {
            eprintln!("SKIP: no OTP/Elixir toolchain");
            return;
        }
        Err(e) => panic!("{e}"),
    };

    assert_small(&vm.eval_ex("1 + 1").expect("eval"), 2);
    assert_small(&vm.eval_ex("Enum.sum([1, 2, 3])").expect("Enum"), 6);
    assert_small(
        &vm.eval_ex_with("x + 2", &[("x", small(40))])
            .expect("bindings"),
        42,
    );
    // String interpolation -- the Elixir compiler's own quoted-expr machinery.
    let text = vm.eval_ex(r#""a#{1 + 1}b""#).expect("interpolation");
    assert_eq!(vm.decode::<String>(&text).expect("an Elixir binary"), "a2b");
}

/// Inline Elixir calls the same ordinary typed stub from `GenServer.call/2`.
#[test]
fn inline_elixir_gen_server_calls_a_native_rust_server() {
    let vm = match LiveVm::with_elixir() {
        Ok(vm) => vm,
        Err(TestVmError::NoOtpRoot) | Err(TestVmError::NoElixirRoot) => {
            eprintln!("SKIP: no OTP/Elixir toolchain");
            return;
        }
        Err(e) => panic!("{e}"),
    };

    let _adder = stub_server::<Add>(&vm, "adder", |request| request.left + request.right)
        .expect("start typed adder stub");

    let sum = vm
        .eval_ex_with_timeout(
            "GenServer.call(:adder, {:add, 2, 40})",
            Duration::from_secs(2),
        )
        .expect("inline Elixir GenServer.call into the Rust server");
    assert_small(&sum, 42);
}

/// `defmodule` reaches the `:elixir` application's `elixir_config` ETS table,
/// so it needs the `elixir` application started. `LiveVm::with_elixir` starts
/// it, and a module defined from source is then callable like any other.
#[test]
fn elixir_module_definition_runs_with_the_elixir_application_started() {
    let vm = match LiveVm::with_elixir() {
        Ok(vm) => vm,
        Err(TestVmError::NoOtpRoot) | Err(TestVmError::NoElixirRoot) => {
            eprintln!("SKIP: no OTP/Elixir toolchain");
            return;
        }
        Err(e) => panic!("{e}"),
    };

    vm.eval_ex_with_timeout(
        "defmodule Probe do\n  def go, do: :ok\nend",
        Duration::from_secs(10),
    )
    .expect("defmodule with the elixir application started");
    let result = vm
        .eval_ex("Probe.go()")
        .expect("the defined module is callable");
    assert_eq!(result.decode::<Atom>().unwrap().as_str(), "ok");
}

#[test]
fn live_vm_compile_erl_invalidates_cache_on_direct_node_code_path_and_load_mutations() {
    let compiler_vm = vm_or_skip!();

    let pt_src = "\
        -module(live_cache_pt).\n\
        -export([parse_transform/2]).\n\
        parse_transform(Forms, _Options) ->\n\
            Val = try live_cache_helper:value() catch error:undef -> 10 end,\n\
            [rewrite(F, Val) || F <- Forms].\n\
        rewrite({function, L, val, 0, [{clause, CL, [], [], [_]}]}, Val) ->\n\
            {function, L, val, 0, [{clause, CL, [], [], [{integer, CL, Val}]}]};\n\
        rewrite(Other, _Val) -> Other.\n";
    let pt_v30_src = "\
        -module(live_cache_pt).\n\
        -export([parse_transform/2]).\n\
        parse_transform(Forms, _Options) -> [rewrite(F) || F <- Forms].\n\
        rewrite({function, L, val, 0, [{clause, CL, [], [], [_]}]}) ->\n\
            {function, L, val, 0, [{clause, CL, [], [], [{integer, CL, 30}]}]};\n\
        rewrite(Other) -> Other.\n";
    let helper_v20_src = "\
        -module(live_cache_helper).\n\
        -export([value/0]).\n\
        value() -> 20.\n";
    let target_src = "\
        -module(live_cache_target).\n\
        -compile({parse_transform, live_cache_pt}).\n\
        -export([val/0]).\n\
        val() -> 1.\n";

    let pt = compiler_vm
        .compile_erl(pt_src)
        .expect("compile parse_transform");
    let pt_v30 = compiler_vm
        .compile_erl(pt_v30_src)
        .expect("compile replacement parse_transform");
    let helper_v20 = compiler_vm
        .compile_erl(helper_v20_src)
        .expect("compile helper v20");

    let dir_v20 = tempfile::tempdir().expect("tempdir v20");
    let ebin_v20 = dir_v20.path().join("helper_app-1.0").join("ebin");
    std::fs::create_dir_all(&ebin_v20).expect("create v20 ebin");
    std::fs::write(ebin_v20.join("live_cache_helper.beam"), &helper_v20.bytes)
        .expect("write helper beam");

    let make_staged_vm = || {
        let mut vm = Vm::with_otp().expect("OTP root available");
        vm.load_beam(&pt.bytes).expect("stage parse_transform");
        vm
    };

    // Warm the shared compile_erl cache for (otp + staged pt, target_src) -> 10.
    let mut warm_vm = make_staged_vm();
    let warm_compiled = warm_vm
        .load_erl(target_src)
        .expect("warm compile without helper on path");
    assert_eq!(
        warm_vm
            .call_typed::<_, i64>("live_cache_target", "val", ())
            .expect("warm target returns fallback value"),
        10
    );

    // 1. Direct `live.node().code_path()` mutation (`add_patha`) must bypass
    // the warm cache and compile against the newly added helper directory.
    let live_path_mut =
        LiveVm::start(make_staged_vm()).expect("start live VM for code_path mutation");
    {
        let code_path = live_path_mut
            .node()
            .code_path()
            .expect("live VM has code_path");
        code_path
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .add_patha(ebin_v20.clone());
    }
    let compiled_after_path = live_path_mut
        .compile_erl(target_src, Duration::from_secs(30))
        .expect("compile_erl after direct code_path mutation");
    assert_ne!(
        compiled_after_path.bytes, warm_compiled.bytes,
        "direct code_path mutation must not return stale cached bytes"
    );
    live_path_mut
        .load_beam(&compiled_after_path.bytes)
        .expect("load compiled target");
    assert_eq!(
        live_path_mut
            .call_typed::<_, i64>("live_cache_target", "val", ())
            .expect("target compiled after add_patha must see live_cache_helper"),
        20
    );

    // 2. Direct `live.node().load_beam_bytes_blocking(...)` loading a new module must
    // bypass the warm cache and compile against the newly loaded helper.
    let live_load_mut =
        LiveVm::start(make_staged_vm()).expect("start live VM for direct load_beam_bytes mutation");
    live_load_mut
        .node()
        .load_beam_bytes_blocking(&helper_v20.bytes)
        .expect("load helper directly on node");
    let compiled_after_load = live_load_mut
        .compile_erl(target_src, Duration::from_secs(30))
        .expect("compile_erl after direct node load_beam_bytes");
    assert_ne!(
        compiled_after_load.bytes, warm_compiled.bytes,
        "direct node load_beam_bytes must not return stale cached bytes"
    );
    live_load_mut
        .load_beam(&compiled_after_load.bytes)
        .expect("load compiled target");
    assert_eq!(
        live_load_mut
            .call_typed::<_, i64>("live_cache_target", "val", ())
            .expect("target compiled after direct load_beam_bytes must see helper"),
        20
    );

    // 3. Direct `live.node().load_beam_bytes_blocking(...)` replacing an already-staged
    // module must also bypass the warm cache.
    let live_replace_mut =
        LiveVm::start(make_staged_vm()).expect("start live VM for staged module replacement");
    live_replace_mut
        .node()
        .load_beam_bytes_blocking(&pt_v30.bytes)
        .expect("replace staged parse transform directly on node");
    let compiled_after_replace = live_replace_mut
        .compile_erl(target_src, Duration::from_secs(30))
        .expect("compile_erl after replacing staged module via node");
    assert_ne!(
        compiled_after_replace.bytes, warm_compiled.bytes,
        "direct replacement of a staged module must not return stale cached bytes"
    );
    live_replace_mut
        .load_beam(&compiled_after_replace.bytes)
        .expect("load compiled target");
    assert_eq!(
        live_replace_mut
            .call_typed::<_, i64>("live_cache_target", "val", ())
            .expect("target compiled after staged module replacement must use v30"),
        30
    );

    // 4. Repeated `live.compile_erl` without external mutation stays consistent.
    let live_repeat =
        LiveVm::start(make_staged_vm()).expect("start live VM for repeated compile_erl");
    let first = live_repeat
        .compile_erl(target_src, Duration::from_secs(30))
        .expect("first compile_erl");
    let second = live_repeat
        .compile_erl(target_src, Duration::from_secs(30))
        .expect("second compile_erl");
    assert_eq!(first.bytes, warm_compiled.bytes);
    assert_eq!(second.bytes, warm_compiled.bytes);
}
