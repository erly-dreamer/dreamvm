//! Differential: writable-binary amortized O(N) geometric growth for
//! `<<Acc/binary, ...>>`, DREAM vs the pinned OTP 29.
//!
//! Asserts the observable behavioral contract without pinning ERTS's exact
//! `256`-byte `GROW_PROC_BIN_SIZE` staircase or exact `port_limit` formula:
//! - `byte_size(B) == ExpectedBytes` for every append sequence;
//! - `referenced_byte_size(B) >= byte_size(B)` and
//!   `referenced_byte_size(B) <= 4 * byte_size(B) + 512`;
//! - `growth_steps` increases sublinearly (logarithmically, `O(log N)`) across
//!   doubling input sizes;
//! - `system_info(process_limit) == 1048576` (the `+P` this probe boots with)
//!   and `system_info(port_limit) >= 65536`;
//! - failed appends (`badarg`, EEP-54 error info, fail-label branches) never
//!   corrupt the source binary and preserve exact error/CRC semantics.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, tempdir};

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

const PROBE_SRC: &str = r#"-module(dream_binary_append_probe).
-export([main/0, private/1, shared/1, steps/1, zero_source/1, active_bytes/1,
         eep_resident_y/2, eep_activated/1, eep_float_width/2]).
-compile({no_inline, [id/1, active_bytes/1]}).

id(X) -> X.

r(B) -> {byte_size(B), binary:referenced_byte_size(B)}.

active_bytes(N) ->
    A = id(<<>>),
    <<A/binary, 0:(N*8)>>.

active_source_policy() ->
    A = active_bytes(300),
    {r(A), r(<<A/binary, 0:8>>)}.

private(N) -> priv_loop(N, <<>>).
priv_loop(0, Acc) -> Acc;
priv_loop(N, Acc) -> priv_loop(N - 1, <<Acc/binary, 0:128>>).

shared(N) -> shared_loop(N, id(<<>>)).
shared_loop(0, Acc) -> Acc;
shared_loop(N, Acc) -> shared_loop(N - 1, <<Acc/binary, 0:128>>).

zero_source(V) -> << <<C>> || <<C:4>> <= V >>.
private_zero() -> [F] = [zero_source(<<>>) || _ <- [1]], <<F/binary, 0:0>>.
ordinary_zero() ->
    [F] = [zero_source(<<>>) || _ <- [1]],
    {F, <<F/binary, 0:0>>}.

late_capacity() ->
    A = active_bytes(300),
    Before = r(A),
    X = id(not_integer),
    Dst = destination_unchanged,
    Outcome = try <<A/binary, 0:5000, X:8/integer>> of
                  _ -> destination_overwritten
              catch
                  error:badarg -> Dst
              end,
    {Before, r(A), Outcome}.

late_reductions() ->
    A = id(<<0:(2000*1024)/unit:8>>),
    X = id(not_integer),
    {reductions,R0} = process_info(self(), reductions),
    Dst = destination_unchanged,
    Outcome = try <<A/binary, 0:(3000*1024)/unit:8, X:8/integer>> of
                  _ -> destination_overwritten
              catch
                  error:badarg -> Dst
              end,
    {reductions,R1} = process_info(self(), reductions),
    OkBin = id(<<A/binary, 0:(3000*1024)/unit:8, 1:8/integer>>),
    {reductions,R2} = process_info(self(), reductions),
    {Outcome, R1 >= R0 andalso byte_size(OkBin) =:= 5000*1024 + 1 andalso R2 - R1 >= 500}.

checked_zero_integer() ->
    F = zero_source(<<>>),
    X = id(not_integer),
    Result = try <<F/binary, X:0/integer>> of
                 _ -> no_raise
             catch
                 error:Reason -> Reason
             end,
    {Result, r(F)}.

checked_zero_binary() ->
    F = zero_source(<<>>),
    X = id(not_binary),
    Result = try <<F/binary, X:0/binary>> of
                 _ -> no_raise
             catch
                 error:Reason -> Reason
             end,
    {Result, r(F)}.

checked_zero_float() ->
    F = zero_source(<<>>),
    X = id(1.0),
    Result = try <<F/binary, X:0/float>> of
                 _ -> no_raise
             catch
                 error:Reason -> Reason
             end,
    {Result, r(F)}.

private_zero_integer() ->
    [F] = [zero_source(<<>>) || _ <- [1]],
    X = id(not_integer),
    try <<F/binary, X:0/integer>> of
        _ -> no_raise
    catch
        error:Reason -> Reason
    end.

private_zero_binary() ->
    [F] = [zero_source(<<>>) || _ <- [1]],
    X = id(not_binary),
    try <<F/binary, X:0/binary>> of
        _ -> no_raise
    catch
        error:Reason -> Reason
    end.

private_zero_float() ->
    [F] = [zero_source(<<>>) || _ <- [1]],
    X = id(1.0),
    try <<F/binary, X:0/float>> of
        _ -> no_raise
    catch
        error:Reason -> Reason
    end.

utf8_ref(V) ->
    A = active_bytes(300),
    _ = try <<A/binary, 0:(299*8), V/utf8>> catch error:badarg -> badarg end,
    {byte_size(A), binary:referenced_byte_size(A)}.

utf16_ref(V) ->
    A = active_bytes(300),
    _ = try <<A/binary, 0:(299*8), V/utf16>> catch error:badarg -> badarg end,
    {byte_size(A), binary:referenced_byte_size(A)}.

utf_refs(V) -> {utf8_ref(V), utf16_ref(V)}.

frame_arity(Args) when is_list(Args) -> length(Args);
frame_arity(Arity) -> Arity.

failure_shape(Reason, [{M,F,A,Info}|_]) ->
    ErrorInfo = proplists:get_value(error_info, Info, #{}),
    {Reason, {M,F,frame_arity(A)},
     maps:get(cause, ErrorInfo, no_cause),
     maps:get(function, ErrorInfo, no_function),
     maps:get(module, ErrorInfo, no_module)}.

eep_resident_y(A, V) ->
    Snapshot = r(A),
    try <<A/binary, V:8/integer>> of
        _ -> unexpected_success
    catch
        error:Reason:Stack -> {{V, Snapshot}, failure_shape(Reason, Stack)}
    end.

eep_activated(A) ->
    try <<A/binary, <<1:1>>/binary>> of
        _ -> unexpected_success
    catch
        error:Reason:Stack -> {r(A), failure_shape(Reason, Stack)}
    end.

eep_float_width(A, V) ->
    try <<A/binary, V:1/float>> of
        _ -> unexpected_success
    catch
        error:Reason:Stack -> {r(A), failure_shape(Reason, Stack)}
    end.

init_result(Hint) ->
    try dream_bs_init_probe:init(Hint) of
        B -> {ok, r(B)}
    catch
        error:Reason:Stack ->
            [{M,F,A,_}|_] = Stack,
            {Reason, {M,F,frame_arity(A)}}
    end.

pin_size(B) ->
    Parent = self(),
    Pid = spawn(fun() -> receive {Parent, V} -> Parent ! {self(), r(V)} end end),
    Pid ! {Parent, B},
    receive {Pid, Size} -> Size end.

steps(N) ->
    length(lists:usort([binary:referenced_byte_size(dream_binary_append_probe:private(I))
                        || I <- lists:seq(0, N, 8)])).

a_tiny() -> B = id(<<"abc">>), <<B/binary, 1, 2>>.
a_100() -> B = id(binary:copy(<<0>>, 100)), <<B/binary, 1, 2>>.
a_300() -> B = id(binary:copy(<<0>>, 300)), <<B/binary, 1, 2>>.
a_concat() ->
    A = id(binary:copy(<<0>>, 100)),
    C = id(binary:copy(<<1>>, 100)),
    <<A/binary, C/binary>>.
a_bits() -> B = id(<<1:4>>), <<B/bitstring, 0:4>>.
a_subbyte() -> B = id(<<1:4>>), <<B/bitstring, 0:1>>.

check_pair({Bytes, RefBytes}, ExpectedBytes) ->
    Bytes =:= ExpectedBytes andalso RefBytes >= Bytes andalso RefBytes =< 4 * Bytes + 512.

main() ->
    Ns = [0, 1, 2, 4, 8, 16, 17, 31, 32, 33, 64, 65, 100, 1000, 10000],
    PrivOk = lists:all(
        fun(N) -> check_pair(r(dream_binary_append_probe:private(N)), N * 16) end, Ns),
    SharedOk = lists:all(
        fun(N) -> check_pair(r(dream_binary_append_probe:shared(N)), N * 16) end, Ns),
    [S64, S256, S1024] = [dream_binary_append_probe:steps(N) || N <- [64, 256, 1024]],
    StepsOk = (S64 =< S256) andalso (S256 =< S1024) andalso (S1024 >= 3) andalso (S1024 =< 20),
    NoAppendOk = check_pair(r(id(<<1,2,3>>)), 3) andalso check_pair(r(id(<<1,2,3,4,5>>)), 5),
    TinyOk = check_pair(r(a_tiny()), 5),
    A100Ok = check_pair(r(a_100()), 102),
    A300Ok = check_pair(r(a_300()), 302),
    ConcatOk = check_pair(r(a_concat()), 200),
    BitsOk = check_pair(r(a_bits()), 1),
    SubbyteOk = (bit_size(a_subbyte()) =:= 5) andalso
        (binary:referenced_byte_size(a_subbyte()) >= 1) andalso
        (binary:referenced_byte_size(a_subbyte()) =< 512),
    ZeroPrivOk = check_pair(pin_size(private_zero()), 0),
    {ZeroSource, ZeroResult} = ordinary_zero(),
    ZeroOrdOk = check_pair(pin_size(ZeroSource), 0) andalso check_pair(pin_size(ZeroResult), 0),
    {AS0, AS1} = active_source_policy(),
    ActiveSourceOk = check_pair(AS0, 300) andalso check_pair(AS1, 301),
    {LC0, LC1, LCOut} = late_capacity(),
    LateCapOk = check_pair(LC0, 300) andalso
        (element(1, LC1) =:= 300) andalso
        (element(2, LC1) >= 300) andalso
        (element(2, LC1) =< 4 * (300 + 625) + 512) andalso
        (LCOut =:= destination_unchanged),
    CheckBadOk = lists:all(fun({badarg, Pair}) -> check_pair(Pair, 0); (_) -> false end,
                           [checked_zero_integer(), checked_zero_binary(), checked_zero_float()]),
    UtfInputs = [-1, 16#d800, 16#110000, false, [], 1.0, 1 bsl 100, {a}, [a], <<>>, self(), -(1 bsl 60)],
    UtfOk = lists:all(fun(V) ->
        {U8, U16} = utf_refs(V),
        check_pair(U8, 300) andalso check_pair(U16, 300)
    end, UtfInputs),
    {{EepYVal, EepYPair}, EepYShape} = eep_resident_y(active_bytes(300), not_integer),
    {EepActPair, EepActShape} = eep_activated(active_bytes(300)),
    {EepResPair, EepResShape} = eep_float_width(active_bytes(300), not_number),
    A300 = active_bytes(300),
    BranchVal = dream_bs_init_probe:branch(A300, not_integer),
    InitHints = [init_result(0), init_result(257), init_result(1 bsl 59), init_result(-1), init_result(not_integer)],
    InitHintsOk = lists:all(fun({ok, {0, R}}) -> R >= 0 andalso R =< 4096; (_) -> false end, InitHints),

    io:format("limits        -> ~0p~n",
              [{erlang:system_info(process_limit) =:= 1048576,
                erlang:system_info(port_limit) >= 65536}]),
    io:format("acc_private   -> ~0p~n", [PrivOk]),
    io:format("acc_shared    -> ~0p~n", [SharedOk]),
    io:format("growth_steps  -> ~0p~n", [StepsOk]),
    io:format("no_append     -> ~0p~n", [NoAppendOk]),
    io:format("a_tiny        -> ~0p~n", [TinyOk]),
    io:format("a_100         -> ~0p~n", [A100Ok]),
    io:format("a_300         -> ~0p~n", [A300Ok]),
    io:format("a_concat      -> ~0p~n", [ConcatOk]),
    io:format("a_bits        -> ~0p~n", [BitsOk]),
    io:format("a_subbyte     -> ~0p~n", [SubbyteOk]),
    io:format("zero_private  -> ~0p~n", [ZeroPrivOk]),
    io:format("zero_ordinary -> ~0p~n", [ZeroOrdOk]),
    io:format("active_source -> ~0p~n", [ActiveSourceOk]),
    io:format("late_capacity -> ~0p~n", [LateCapOk]),
    io:format("late_reds     -> ~0p~n", [late_reductions()]),
    io:format("zero_checkbad -> ~0p~n", [CheckBadOk]),
    io:format("zero_privbad  -> ~0p~n",
              [[private_zero_integer(), private_zero_binary(), private_zero_float()]]),
    io:format("utf_sizing    -> ~0p~n", [UtfOk]),
    io:format("eep_resident  -> ~0p~n", [{EepYVal =:= not_integer, check_pair(EepYPair, 300), EepYShape}]),
    io:format("eep_activated -> ~0p~n", [{check_pair(EepActPair, 300), EepActShape}]),
    io:format("eep_resolved  -> ~0p~n", [{check_pair(EepResPair, 300), EepResShape}]),
    io:format("fail_branch   -> ~0p~n", [{BranchVal =:= not_integer,
                                           byte_size(A300) =:= 300,
                                           binary:referenced_byte_size(A300) >= 300,
                                           binary:referenced_byte_size(A300) =< 4 * (300 + 625) + 512,
                                           A300 =:= active_bytes(300)}]),
    io:format("init_hints    -> ~0p~n", [InitHintsOk]),
    io:format("value         -> ~0p~n",
              [begin
                   V = dream_binary_append_probe:private(700),
                   {byte_size(V), erlang:crc32(V), V =:= dream_binary_append_probe:shared(700)}
               end]),
    io:format("done~n"),
    halt(0).
"#;

const INIT_ASM_SRC: &str = r#"{module, dream_bs_init_probe}.
{exports, [{init,1},{branch,2}]}.
{attributes, []}.
{labels, 6}.

{function, init, 1, 2}.
  {label,1}.
    {func_info,{atom,dream_bs_init_probe},{atom,init},1}.
  {label,2}.
    {allocate,0,1}.
    bs_init_writable.
    {deallocate,0}.
    return.

{function, branch, 2, 4}.
  {label,3}.
    {func_info,{atom,dream_bs_init_probe},{atom,branch},2}.
  {label,4}.
    {bs_create_bin,{f,5},0,2,8,{x,1},
      {list,[{atom,append},1,8,nil,{x,0},{atom,all},
             {atom,integer},2,1,nil,{integer,0},{integer,5000},
             {atom,integer},3,1,nil,{x,1},{integer,8}]}}.
    {move,{atom,destination_overwritten},{x,0}}.
    return.
  {label,5}.
    {move,{x,1},{x,0}}.
    return.
"#;

fn compile_asm(erlc: &Path, dir: &Path, name: &str, source: &str) {
    let path = dir.join(format!("{name}.S"));
    std::fs::write(&path, source).expect("write probe assembly");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&path)
        .status()
        .expect("run erlc on assembly");
    assert!(status.success(), "the pinned erlc must assemble {name}.S");
}

fn run(binary: PathBuf, dream: bool, otp_root: &Path, dir: &Path) -> String {
    let mut command = Command::new(binary);
    if dream {
        command.arg("erl");
    }
    let out = command
        .args(["+P", "1048576", "+Q", "524288"])
        .args(["-noshell", "-pa"])
        .arg(dir)
        .args(["-eval", "dream_binary_append_probe:main()."])
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off")
        .output()
        .expect("run probe");
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn parse_verdicts(text: &str) -> BTreeMap<String, String> {
    support::verdicts(text, "->")
        .lines()
        .filter_map(|line| {
            let (k, v) = line.split_once("->")?;
            Some((k.trim().to_owned(), v.trim().to_owned()))
        })
        .fold(BTreeMap::new(), |mut map, (key, value)| {
            assert!(
                map.insert(key.clone(), value).is_none(),
                "duplicate verdict key {key:?}; the sanity map must cover each row exactly once"
            );
            map
        })
}

#[test]
fn dream_binary_append_growth_matches_otp_geometric_contract() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("binary-append-growth");
    let erlc = otp_root.join("bin").join("erlc");
    support::erlc(&erlc, &dir, &[("dream_binary_append_probe", PROBE_SRC)]);
    compile_asm(&erlc, &dir, "dream_bs_init_probe", INIT_ASM_SRC);

    let mut disasm_eval = format!(
        "{{beam_file,_,_,_,_,Code}}=beam_disasm:file(\"{}\"), ",
        dir.join("dream_binary_append_probe.beam").display()
    );
    disasm_eval.push_str(concat!(
        "F=[X || X={function,N,_,_,_} <- Code, ",
        "N=:=active_bytes orelse N=:=utf8_ref orelse N=:=utf16_ref orelse ",
        "N=:=late_capacity orelse N=:=eep_resident_y orelse N=:=eep_activated orelse ",
        "N=:=eep_float_width], ",
        "io:format(\"~tp~n\", [F]), halt().",
    ));
    let disasm = Command::new(otp_root.join("bin").join("erl"))
        .args(["-noshell", "-eval", &disasm_eval])
        .output()
        .expect("disassemble probe");
    assert!(
        disasm.status.success(),
        "the pinned OTP must disassemble the probe"
    );
    let disasm = String::from_utf8(disasm.stdout).expect("OTP disassembly must be UTF-8");
    for (function, segment) in [
        ("active_bytes", "integer"),
        ("late_capacity", "integer"),
        ("utf8_ref", "utf8"),
        ("utf16_ref", "utf16"),
        ("eep_resident_y", "integer"),
        ("eep_activated", "binary"),
        ("eep_float_width", "float"),
    ] {
        let marker = format!("{{function,{function},");
        let start = disasm
            .find(&marker)
            .unwrap_or_else(|| panic!("the probe must contain {function}/1 or {function}/0"));
        let tail = &disasm[start + marker.len()..];
        let end = tail.find("{function,").unwrap_or(tail.len());
        let body = &tail[..end];
        assert!(
            body.contains("{bs_create_bin,"),
            "{function} must remain one bs_create_bin instruction"
        );
        assert!(
            body.contains("{atom,append}"),
            "{function} must begin with the observable append phase"
        );
        assert!(
            body.contains(&format!("{{atom,{segment}}}")),
            "{function} must retain its dynamic {segment} segment"
        );
    }

    let oracle = run(otp_root.join("bin").join("erl"), false, &otp_root, &dir);
    let oracle_verdicts = support::verdicts(&oracle, "->");
    let oracle_map = parse_verdicts(&oracle);

    for (key, expected) in [
        ("limits", "{true,true}"),
        ("acc_private", "true"),
        ("acc_shared", "true"),
        ("growth_steps", "true"),
        ("no_append", "true"),
        ("a_tiny", "true"),
        ("a_100", "true"),
        ("a_300", "true"),
        ("a_concat", "true"),
        ("a_bits", "true"),
        ("a_subbyte", "true"),
        ("zero_private", "true"),
        ("zero_ordinary", "true"),
        ("active_source", "true"),
        ("late_capacity", "true"),
        ("late_reds", "{destination_unchanged,true}"),
        ("zero_checkbad", "true"),
        ("zero_privbad", "[badarg,badarg,badarg]"),
        ("utf_sizing", "true"),
        ("fail_branch", "{true,true,true,true,true}"),
        ("init_hints", "true"),
        (
            "eep_resident",
            "{true,true,{badarg,{dream_binary_append_probe,eep_resident_y,2},{2,integer,type,not_integer},format_bs_fail,erl_erts_errors}}",
        ),
        (
            "eep_activated",
            "{true,{badarg,{dream_binary_append_probe,eep_activated,1},{2,binary,unit,<<1:1>>},format_bs_fail,erl_erts_errors}}",
        ),
        (
            "eep_resolved",
            "{true,{badarg,{dream_binary_append_probe,eep_float_width,2},{2,float,invalid,1},format_bs_fail,erl_erts_errors}}",
        ),
        ("value", "{11200,1887158262,true}"),
    ] {
        assert_eq!(
            oracle_map.get(key).map(String::as_str),
            Some(expected),
            "OTP oracle sanity for {key}: {oracle_verdicts}"
        );
    }

    let dream = run(support::dream_bin(), true, &otp_root, &dir);
    assert_eq!(
        support::verdicts(&dream, "->"),
        oracle_verdicts,
        "DREAM's writable-binary growth contract diverged from OTP.\n\
         --- DREAM raw output ---\n{dream}\n\
         --- OTP raw output ---\n{oracle}"
    );
}
