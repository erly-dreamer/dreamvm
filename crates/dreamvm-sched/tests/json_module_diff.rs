#![cfg(feature = "beam")]

//! Byte-level differential battery for the OTP 27+ native `json` module
//! (`stdlib:json`), run as real OTP 29.0.5 bytecode on the DREAM scheduler.
//!
//! DREAM ships OTP's `json.beam` as a committed fixture and auto-loads it from
//! the stdlib ebin. The module's behaviour therefore exercises DREAM's own
//! substrate end-to-end: float-to-binary shortest-round-trip formatting,
//! binary BIFs, `bs_match` UTF-8 scanning, bignum arithmetic, map ordering,
//! and exception shapes. A single wrong byte (a float repr, a string escape)
//! or a wrong decode (integer vs float, a botched surrogate pair) is a real
//! BEAM-compatibility bug, since `json` increasingly backs Phoenix/Plug JSON.
//!
//! ## How the differential contract works
//!
//! Each case carries an *expected* value captured from OTP 29.0.5 (via
//! `escript` against the same `json.beam` DREAM loads). The Erlang fixture
//! runs `json:encode`/`decode`/`format`/`decode_continue` on DREAM and
//! compares the result against the hardcoded OTP-captured constant *in
//! Erlang*. The fixture returns `[]` when every case matches, or a list of
//! `{Category, Label, Got, Expected}` tuples for the mismatches. The Rust
//! side asserts the returned term is the empty list, rendering the mismatch
//! list through the canonical ETF projection on failure.
//!
//! Because the expected values are committed OTP-captured constants -- not a
//! re-run of `json:encode` on the same VM -- a DREAM divergence cannot hide:
//! the comparison is against the oracle, not against DREAM itself.
//!
//! OTP reference: OTP 29.0.5 stdlib-8.0 `json` (exports `encode/1,2`,
//! `decode/1,3`, `decode_start/3`, `decode_continue/2`, `format/1,2,3`,
//! `encode_binary_escape_all/1`). Note: this OTP version exposes no
//! `decode/2` and no `format_value/1`; the battery covers the real surface.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{RunResult, Scheduler};
use erly_etf::Term;

// ---------------------------------------------------------------------------
// Harness (mirrors stdlib_autoload_smoke.rs)
// ---------------------------------------------------------------------------

/// Locate `erlc` in the pinned OTP installation.
fn erlc_path() -> Option<PathBuf> {
    let erlc = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .executable("erlc")
        .ok()?;
    erlc.is_file().then_some(erlc)
}

/// Locate the selected OTP installation's stdlib ebin directory.
fn stdlib_ebin() -> PathBuf {
    dreamvm_test_toolchain::OtpInstallation::discover()
        .and_then(|otp| otp.app_ebin("stdlib"))
        .expect("OTP stdlib must be installed")
}

/// Compile `<name>.erl` from `src` into `dir` via `erlc`.
fn compile(erlc: &Path, dir: &Path, name: &str, src: &str) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl source");
    let out = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .output()
        .expect("spawn erlc");
    assert!(
        out.status.success(),
        "erlc failed for {name}:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Create a unique tmp dir tagged with `tag` + PID + timestamp.
fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-json-diff-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir");
    p
}

/// Build a scheduler with the stdlib ebin + the smoke dir on the code path,
/// register `<name>:run/0`, and drive it to a terminal state, returning the
/// process's exit value (the mismatch list).
fn drive(dir: &Path, name: &str, max_slots: usize) -> Term {
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
    let _ = dreamvm_bif_maps::selected_stateless_bif_link_anchor();
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut sched = Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");

    // Register lists + maps eagerly (json depends on them).
    for mod_name in &["lists", "maps"] {
        let beam = stdlib_ebin().join(format!("{mod_name}.beam"));
        if beam.is_file()
            && let Ok(bytes) = std::fs::read(&beam)
            && let Ok(repr) = dreamvm_loader::parse_beam(&bytes)
            && let Ok(module) = lower(&repr, sched.arc_environment().bifs.bif_table.as_ref())
        {
            sched
                .activate_portable_module(Arc::new(module))
                .expect("activate exact JSON support owner");
        }
    }

    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP runtime");
    for application in ["kernel", "stdlib", "erts"] {
        sched.code_path_mut().add_pathz(
            otp.app_ebin(application)
                .expect("pinned OTP application dependencies"),
        );
    }
    sched.code_path_mut().add_pathz(dir.to_path_buf());

    let bytes = std::fs::read(dir.join(format!("{name}.beam"))).expect("read smoke .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse smoke .beam");
    let module: DreamModule =
        lower(&repr, sched.arc_environment().bifs.bif_table.as_ref()).expect("lower smoke .beam");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate exact smoke owner");

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let prepared = sched
        .prepare_selected_direct_entry(run_fn, &[])
        .expect("prepare JSON battery entry");
    let entry = sched.spawn_activated_module(module, prepared, SpawnOpts::default());

    let mut idle_parks = 0;
    for _ in 0..max_slots {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if pid == entry => {
                return dreamvm_etf::owned_to_etf(value).expect("project JSON battery result");
            }
            RunResult::Exception(pid, err) if pid == entry => {
                if let dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception) = &err {
                    panic!(
                        "json battery raised {:?}: {:?}, stack {:?}",
                        exception.class(),
                        dreamvm_etf::owned_to_etf(exception.reason().clone()),
                        dreamvm_etf::owned_to_etf(exception.stacktrace().clone())
                    );
                }
                panic!("json battery process raised: {err:?}")
            }
            RunResult::Drained => {
                sched.park_for_io_public(10);
                idle_parks += 1;
                assert!(idle_parks <= 500, "scheduler stayed idle for five seconds");
            }
            _ => idle_parks = 0,
        }
    }
    panic!("json battery did not exit within {max_slots} slots");
}

/// The Erlang battery. Every expected value is an OTP 29.0.5-captured
/// constant; `run/0` returns `[]` iff DREAM matches the oracle on every case.
///
/// Categories: `enc` (encode/1 bytes), `dec` (decode/1 term), `decerr`
/// (decode/1 error reason), `f` (float encode bytes), `ctrl`/`del` (string
/// escaping), `e2` (encode/2 custom encoder), `eall`
/// (encode_binary_escape_all), `sax` (decode/3 SAX decoder map), `cont`
/// (decode_start/3 + decode_continue/2 streaming), `eoi`
/// (decode_continue end_of_input), `dec3` (decode/3 single-callback Acc),
/// `fmt` (format/1,2 pretty-printing), `deep` (deep-nesting round-trip).
const BATTERY_SRC: &str = r##"-module(json_battery).
-export([run/0]).

run() ->
    enc() ++ floats() ++ ctrl() ++ enc2() ++ dec() ++ decerr() ++ sax() ++
        cont() ++ dec3() ++ fmt() ++ deep().

%% --- encode/1: the type mapping -------------------------------------------
enc() ->
    Cases = [
      {"atom true", true, <<"true">>},
      {"atom false", false, <<"false">>},
      {"atom null", null, <<"null">>},
      {"atom other", foo, <<"\"foo\"">>},
      {"int 0", 0, <<"0">>},
      {"int neg", -42, <<"-42">>},
      {"int 2^53", 9007199254740992, <<"9007199254740992">>},
      {"int huge", 123456789012345678901234567890,
                   <<"123456789012345678901234567890">>},
      {"bin simple", <<"hello">>, <<"\"hello\"">>},
      {"bin quote", <<"a\"b">>, <<"\"a\\\"b\"">>},
      {"bin backslash", <<"a\\b">>, <<"\"a\\\\b\"">>},
      {"bin newline", <<"a\nb">>, <<"\"a\\nb\"">>},
      {"bin tab", <<"a\tb">>, <<"\"a\\tb\"">>},
      {"bin slash (NOT escaped)", <<"a/b">>, <<"\"a/b\"">>},
      {"bin utf8 raw", <<"caf", 195, 169>>, <<"\"caf", 195, 169, "\"">>},
      {"bin emoji raw", <<240, 159, 152, 128>>, <<"\"", 240, 159, 152, 128, "\"">>},
      {"empty list", [], <<"[]">>},
      {"empty map", #{}, <<"{}">>},
      {"list ints", [1, 2, 3], <<"[1,2,3]">>},
      {"nested", #{<<"a">> => [1, #{<<"b">> => true}]},
                 <<"{\"a\":[1,{\"b\":true}]}">>},
      {"map atom key", #{foo => 1}, <<"{\"foo\":1}">>},
      {"map bin key", #{<<"foo">> => 1}, <<"{\"foo\":1}">>}
    ],
    lists:filtermap(fun({L, T, Exp}) ->
        Got = try iolist_to_binary(json:encode(T)) catch C:E -> {exc, C, E} end,
        case Got of Exp -> false; _ -> {true, {enc, L, Got, Exp}} end
    end, Cases).

%% --- encode/1: float shortest-round-trip ----------------------------------
%% The exact byte forms OTP emits, including the exponent-notation thresholds
%% and subnormal/denormal extremes.
floats() ->
    Cases = [
      {1.0, <<"1.0">>}, {0.1, <<"0.1">>}, {-3.14, <<"-3.14">>},
      {0.0, <<"0.0">>}, {-0.0, <<"-0.0">>}, {1.5, <<"1.5">>}, {2.5, <<"2.5">>},
      {0.3, <<"0.3">>}, {100.0, <<"100.0">>}, {1234567.0, <<"1234567.0">>},
      {123456789.0, <<"123456789.0">>}, {1234.5678, <<"1234.5678">>},
      {123.456, <<"123.456">>}, {0.0001, <<"0.0001">>},
      {1.0e20, <<"1.0e20">>}, {1.0e21, <<"1.0e21">>},
      {1.0e-7, <<"1.0e-7">>}, {1.0e-6, <<"1.0e-6">>}, {1000000.0, <<"1.0e6">>},
      {100000000000000000.0, <<"1.0e17">>}, {0.000001, <<"1.0e-6">>},
      {1.23456789012345e10, <<"12345678901.2345">>},
      {3.141592653589793, <<"3.141592653589793">>},
      {9.999999999999999, <<"9.999999999999998">>},
      {0.1234567890123456789, <<"0.12345678901234568">>},
      {9.999999999999999e22, <<"1.0e23">>},
      {9007199254740993.0, <<"9.007199254740992e15">>},
      {5.551115123125783e-17, <<"5.551115123125783e-17">>},
      {1.0e300, <<"1.0e300">>}, {1.0e-300, <<"1.0e-300">>},
      {1.7976931348623157e308, <<"1.7976931348623157e308">>},
      {8.98846567431158e307, <<"8.98846567431158e307">>},
      {2.2250738585072014e-308, <<"2.2250738585072014e-308">>},
      {2.0e-308, <<"2.0e-308">>}, {1.7e-310, <<"1.7e-310">>},
      {5.0e-324, <<"5.0e-324">>},
      {1.401298464324817e-45, <<"1.401298464324817e-45">>}
    ],
    lists:filtermap(fun({F, Exp}) ->
        Got = iolist_to_binary(json:encode(F)),
        case Got of Exp -> false; _ -> {true, {f, F, Got, Exp}} end
    end, Cases).

%% --- encode/1: control-char + DEL escaping --------------------------------
%% 0x00..0x1f: short escapes where they exist (\b \t \n \f \r), else \uXXXX
%% with UPPERCASE hex. 0x7f (DEL) is NOT escaped.
ctrl() ->
    CtrlExp = <<"\"\\u0000\",\"\\u0001\",\"\\u0002\",\"\\u0003\",\"\\u0004\","
                "\"\\u0005\",\"\\u0006\",\"\\u0007\",\"\\b\",\"\\t\",\"\\n\","
                "\"\\u000B\",\"\\f\",\"\\r\",\"\\u000E\",\"\\u000F\",\"\\u0010\","
                "\"\\u0011\",\"\\u0012\",\"\\u0013\",\"\\u0014\",\"\\u0015\","
                "\"\\u0016\",\"\\u0017\",\"\\u0018\",\"\\u0019\",\"\\u001A\","
                "\"\\u001B\",\"\\u001C\",\"\\u001D\",\"\\u001E\",\"\\u001F\"">>,
    Ctrls = [json:encode(<<C>>) || C <- lists:seq(0, 31)],
    CtrlGot = iolist_to_binary(lists:join(<<",">>, Ctrls)),
    CtrlFails = [{ctrl, all, CtrlGot, CtrlExp} || CtrlGot =/= CtrlExp],
    Del = iolist_to_binary(json:encode(<<127>>)),
    DelFails = [{del, "0x7f", Del, <<"\"", 127, "\"">>} || Del =/= <<"\"", 127, "\"">>],
    CtrlFails ++ DelFails.

%% --- encode/2 custom encoder + encode_binary_escape_all -------------------
enc2() ->
    Enc = fun(V, Encoder) when is_atom(V) -> json:encode_atom(V, Encoder);
             ({tag, X}, Encoder) -> json:encode_value(X, Encoder);
             (V, Encoder) -> json:encode_value(V, Encoder) end,
    E2a = iolist_to_binary(json:encode({tag, 42}, Enc)),
    E2b = iolist_to_binary(json:encode([{tag, 1}, {tag, 2}], Enc)),
    EAll = iolist_to_binary(json:encode_binary_escape_all(<<"caf", 195, 169>>)),
    [{e2, "scalar", E2a, <<"42">>} || E2a =/= <<"42">>] ++
    [{e2, "list", E2b, <<"[1,2]">>} || E2b =/= <<"[1,2]">>] ++
    [{eall, "non-ascii", EAll, <<"\"caf\\u00E9\"">>} || EAll =/= <<"\"caf\\u00E9\"">>].

%% --- decode/1: the inverse mapping ----------------------------------------
dec() ->
    Cases = [
      {"true", <<"true">>, true},
      {"false", <<"false">>, false},
      {"null", <<"null">>, null},
      {"int", <<"42">>, 42},
      {"int neg", <<"-42">>, -42},
      {"int big (stays int)", <<"9007199254740993">>, 9007199254740993},
      {"int huge", <<"100000000000000000000000000000">>,
                   100000000000000000000000000000},
      {"float", <<"3.14">>, 3.14},
      {"float 1.0", <<"1.0">>, 1.0},
      {"float exp lower", <<"1.0e20">>, 1.0e20},
      {"float exp cap E", <<"1E2">>, 100.0},
      {"float exp big", <<"1e100">>, 1.0e100},
      {"int -0 -> 0", <<"-0">>, 0},
      {"float -0.0", <<"-0.0">>, -0.0},
      {"string", <<"\"hello\"">>, <<"hello">>},
      {"string esc quote", <<"\"a\\\"b\"">>, <<"a\"b">>},
      {"string esc nl", <<"\"a\\nb\"">>, <<"a\nb">>},
      {"string esc slash", <<"\"a\\/b\"">>, <<"a/b">>},
      {"string uXXXX", <<"\"caf\\u00e9\"">>, <<"caf", 195, 169>>},
      {"surrogate pair", <<"\"\\ud83d\\ude00\"">>, <<240, 159, 152, 128>>},
      {"array", <<"[1,2,3]">>, [1, 2, 3]},
      {"empty array", <<"[]">>, []},
      {"empty obj", <<"{}">>, #{}},
      {"obj", <<"{\"a\":1,\"b\":true}">>, #{<<"a">> => 1, <<"b">> => true}},
      {"nested", <<"{\"a\":[1,{\"b\":null}]}">>,
                 #{<<"a">> => [1, #{<<"b">> => null}]}},
      {"dup key (first wins)", <<"{\"a\":1,\"a\":2}">>, #{<<"a">> => 1}},
      {"whitespace", <<"  {  \"a\" :  1 }  ">>, #{<<"a">> => 1}}
    ],
    lists:filtermap(fun({L, B, Exp}) ->
        Got = try json:decode(B) catch C:E -> {exc, C, E} end,
        case Got of Exp -> false; _ -> {true, {dec, L, Got, Exp}} end
    end, Cases).

%% --- decode/1: malformed-input error reasons ------------------------------
decerr() ->
    Cases = [
      {"trailing byte", <<"{\"a\":1}x">>, {invalid_byte, 120}},
      {"incomplete obj", <<"{\"a\":">>, unexpected_end},
      {"bad literal", <<"nul">>, unexpected_end},
      {"empty input", <<"">>, unexpected_end},
      {"leading zero", <<"01">>, {invalid_byte, 49}},
      {"lone open brace", <<"{">>, unexpected_end},
      {"lone open bracket", <<"[">>, unexpected_end},
      {"array trailing comma", <<"[1,]">>, {invalid_byte, 93}},
      {"obj no colon", <<"{\"a\"}">>, {invalid_byte, 125}},
      {"unterminated string", <<"\"oops">>, unexpected_end},
      {"bare float dot", <<"1.">>, unexpected_end},
      {"bare minus", <<"-">>, unexpected_end},
      {"bare exp", <<"1e">>, unexpected_end},
      {"missing comma", <<"[1 2]">>, {invalid_byte, 50}},
      {"obj leading comma", <<"{,}">>, {invalid_byte, 44}},
      {"bad escape", <<"\"\\x\"">>, {invalid_byte, 120}},
      {"bad \\u hex", <<"\"\\u00g0\"">>, {unexpected_sequence, <<"\\u00g0">>}},
      {"number trailing alpha", <<"123abc">>, {invalid_byte, 97}}
    ],
    lists:filtermap(fun({L, B, ExpR}) ->
        Got = try json:decode(B), no_error catch error:R -> {err, R} end,
        case Got of {err, ExpR} -> false; _ -> {true, {decerr, L, Got, ExpR}} end
    end, Cases).

%% --- decode/3: full SAX decoder map ---------------------------------------
sax() ->
    Decoders = #{
        array_start  => fun(Acc) -> {[], Acc} end,
        array_push   => fun(V, {L, Acc}) -> {[V | L], Acc} end,
        array_finish => fun({L, _}, Acc) -> {lists:reverse(L), Acc} end,
        object_start => fun(Acc) -> {[], Acc} end,
        object_push  => fun(K, V, {L, Acc}) -> {[{K, V} | L], Acc} end,
        object_finish=> fun({L, _}, Acc) -> {lists:reverse(L), Acc} end,
        integer => fun(B) -> {int, binary_to_integer(B)} end,
        float   => fun(B) -> {flt, binary_to_float(B)} end,
        string  => fun(B) -> {str, B} end,
        null    => nil
    },
    Exp = {[{{str, <<"a">>}, {int, 1}}, {{str, <<"b">>}, [{int, 2}, nil]}], ok, <<>>},
    Got = json:decode(<<"{\"a\":1,\"b\":[2,null]}">>, ok, Decoders),
    [{sax, "full map", Got, Exp} || Got =/= Exp].

%% --- decode_start/3 + decode_continue/2 streaming -------------------------
cont() ->
    Start = json:decode_start(<<"[1,2">>, ok, #{}),
    case Start of
        {continue, State} ->
            Got = json:decode_continue(<<",3]">>, State),
            Exp = {[1, 2, 3], ok, <<>>},
            [{cont, "two chunks", Got, Exp} || Got =/= Exp];
        Other ->
            [{cont, "start partial", Other, '{continue,_}'}]
    end ++ eoi().

%% decode_continue(end_of_input, ..) on an incomplete stream -> error tuple.
eoi() ->
    {continue, S} = json:decode_start(<<"[1,2">>, ok, #{}),
    Got = try json:decode_continue(end_of_input, S) catch C:E -> {C, E} end,
    [{eoi, "incomplete", Got, {error, unexpected_end}} || Got =/= {error, unexpected_end}].

%% --- decode/3: single-callback Acc (array_push only) ----------------------
dec3() ->
    Push = fun(V, Acc) -> [V | Acc] end,
    Got = json:decode(<<"[1,2,3]">>, ok, #{array_push => Push}),
    Exp = {[1, 2, 3], ok, <<>>},
    [{dec3, "array_push", Got, Exp} || Got =/= Exp].

%% --- format/1,2: pretty-printing ------------------------------------------
fmt() ->
    Cases = [
      {"map", #{<<"a">> => 1, <<"b">> => [1, 2]},
              <<"{\n  \"a\": 1,\n  \"b\": [1,2]\n}\n">>},
      {"nested", #{<<"x">> => #{<<"y">> => true}},
                 <<"{\n  \"x\": { \"y\": true }\n}\n">>},
      {"list", [1, 2, 3], <<"[1,2,3]\n">>},
      {"scalar", 42, <<"42\n">>},
      {"string", <<"hi">>, <<"\"hi\"\n">>},
      {"empty map", #{}, <<"{}\n">>},
      {"empty list", [], <<"[]\n">>},
      {"atom keys", #{a => 1, b => 2}, <<"{\n  \"a\": 1,\n  \"b\": 2\n}\n">>}
    ],
    F1 = lists:filtermap(fun({L, T, Exp}) ->
        Got = try iolist_to_binary(json:format(T)) catch C:E -> {exc, C, E} end,
        case Got of Exp -> false; _ -> {true, {fmt, L, Got, Exp}} end
    end, Cases),
    %% format/2 with the indent option (note OTP's compact-spacing behaviour).
    F2 = iolist_to_binary(json:format(#{<<"a">> => 1}, #{indent => 4})),
    F1 ++ [{fmt, "indent=4", F2, <<"{ \"a\": 1 }\n">>} || F2 =/= <<"{ \"a\": 1 }\n">>].

%% --- deep nesting round-trip ----------------------------------------------
deep() ->
    Deep = lists:foldl(fun(_, A) -> [A] end, [], lists:seq(1, 50)),
    Json = iolist_to_binary(json:encode(Deep)),
    Back = json:decode(Json),
    [{deep, "50 levels", Back, Deep} || Back =/= Deep].
"##;

/// The full byte-level json differential battery. Skips cleanly if the
/// `mise`-pinned OTP 29.0.5 `erlc` is not installed (the fixture must be
/// compiled against the same OTP that produced the oracle constants).
#[test]
fn json_module_differential_battery() {
    std::thread::Builder::new()
        .name("json-module-differential".into())
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(json_module_differential_battery_on_scheduler_stack)
        .expect("start JSON battery on the production scheduler stack")
        .join()
        .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
}

fn json_module_differential_battery_on_scheduler_stack() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("battery");
    compile(&erlc, &dir, "json_battery", BATTERY_SRC);

    // The fixture is heavy (deep nesting, many cases); give it ample slots.
    let result = drive(&dir, "json_battery", 1_000_000);
    let _ = std::fs::remove_dir_all(&dir);

    assert!(
        matches!(result, Term::Nil),
        "json differential battery found divergences vs OTP 29.0.5 \
         (list of {{Category, Label, Got, Expected}}):\n{result:?}"
    );
}
