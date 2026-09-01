//! Differential: writable-binary growth for `<<Acc/binary, ...>>`, DREAM vs the
//! pinned OTP 29.
//!
//! Appending to a binary in a loop is the canonical BEAM accumulator, and OTP
//! makes it linear: an `append` or `private_append` construction segment does
//! not build a right-sized binary, it builds a WRITABLE one that over-allocates
//! and is then grown in place (`erts_bs_append_checked`,
//! `erts_bs_private_append_checked`, and `GROW_PROC_BIN_SIZE` in
//! `erts/emulator/beam/erl_bits.c`). Without that, every iteration copies the
//! whole accumulator and the loop is quadratic.
//!
//! ## Why the assertions are allocation sizes and not a clock
//!
//! A wall-clock threshold rots on a faster host and cannot tell "three times
//! faster but still quadratic" from a real fix. The over-allocation is
//! structurally observable instead: `binary:referenced_byte_size/1` reports the
//! ALLOCATION behind a binary, not the value, so the growth schedule is a
//! value the two engines can be compared on directly.
//!
//! An exact-allocation-per-append implementation reports
//! `referenced_byte_size == byte_size` at every step. Matching OTP's staircase
//! instead pins the geometric retained-capacity schedule and its observable
//! alias policy. A separate lower test proves that continuation within retained
//! capacity reuses the current writer and charges no source copy; the
//! differential alone cannot distinguish that path from an implementation
//! that copies into a same-capacity replacement.
//!
//! `growth_steps` counts distinct final capacity buckets across independent
//! completed builds. Linear geometric growth adds one bucket per doubling of
//! the input. It does not count allocation events inside one build.
//!
//! ## Footgun avoided here
//!
//! The accumulator functions are called directly rather than handed to a helper
//! as a fun: under `erl -noshell -eval`, wrapping one of these in a fun makes
//! the pinned OTP print nothing further and never exit. See
//! `docs/process/upstream-footguns.md`.

mod support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::Command;

/// The probe. Every line prints one verdict; nothing else is compared.
const PROBE_SRC: &str = r#"-module(dream_binary_append_probe).
-export([main/0, private/1, shared/1, steps/1, zero_source/1, active_bytes/1,
         eep_resident_y/2, eep_activated/1, eep_float_width/2]).
-compile({no_inline, [id/1, active_bytes/1]}).

id(X) -> X.

r(B) -> {byte_size(B), binary:referenced_byte_size(B)}.

%% Build one checked-append writer with a known 300-byte value and 600-byte
%% retained capacity on both engines. Unlike a comprehension result, this does
%% not cross a helper-generated builder-finalization edge before the probe.
active_bytes(N) ->
    A = id(<<>>),
    <<A/binary, 0:(N*8)>>.

active_source_policy() ->
    A = active_bytes(300),
    {r(A), r(<<A/binary, 0:8>>)}.

%% Seeded from a literal `<<>>` inside the module, so the compiler proves single
%% ownership and emits `bs_init_writable` + `private_append`.
private(N) -> priv_loop(N, <<>>).
priv_loop(0, Acc) -> Acc;
priv_loop(N, Acc) -> priv_loop(N - 1, <<Acc/binary, 0:128>>).

%% Seeded opaquely, so the compiler cannot prove single ownership and emits the
%% plain `append` segment. OTP amortises this flavour too.
shared(N) -> shared_loop(N, id(<<>>)).
shared_loop(0, Acc) -> Acc;
shared_loop(N, Acc) -> shared_loop(N - 1, <<Acc/binary, 0:128>>).

%% An empty comprehension materialises as bs_init_writable(256). The list
%% context makes private_zero's value unique while ordinary_zero keeps one
%% alias alive, forcing private_append and append respectively.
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
    {Outcome, R1 - R0 >= 2000}.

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
    binary:referenced_byte_size(A).

utf16_ref(V) ->
    A = active_bytes(300),
    _ = try <<A/binary, 0:(299*8), V/utf16>> catch error:badarg -> badarg end,
    binary:referenced_byte_size(A).

utf_refs(V) -> {utf8_ref(V), utf16_ref(V)}.

frame_arity(Args) when is_list(Args) -> length(Args);
frame_arity(Arity) -> Arity.

failure_shape(Reason, [{M,F,A,Info}|_]) ->
    ErrorInfo = proplists:get_value(error_info, Info, #{}),
    {Reason, {M,F,frame_arity(A)},
     maps:get(cause, ErrorInfo, no_cause),
     maps:get(function, ErrorInfo, no_function),
     maps:get(module, ErrorInfo, no_module)}.

%% Keeping A live in the catch body forces one instruction operand through a
%% Y slot. The failing integer value is retained as a resident holder root.
eep_resident_y(A, V) ->
    Snapshot = r(A),
    try <<A/binary, V:8/integer>> of
        _ -> unexpected_success
    catch
        error:Reason:Stack -> {{V, Snapshot}, failure_shape(Reason, Stack)}
    end.

%% The partial bitstring is a module literal, so its unit failure names an
%% activated literal rather than a resident register word.
eep_activated(A) ->
    try <<A/binary, <<1:1>>/binary>> of
        _ -> unexpected_success
    catch
        error:Reason:Stack -> {r(A), failure_shape(Reason, Stack)}
    end.

%% Float validates the resolved field width before it reads the value. The
%% EEP54 offender is therefore the resolved small width, not V.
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

%% How many DISTINCT allocations the schedule passes through on the way to N
%% appends. Each build is independent and finished before it is measured, so
%% the observation cannot change what it observes; a build that is observed
%% from inside its own loop keeps the accumulator reachable, which is a
%% different question about aliasing and not the growth schedule.
steps(N) ->
    length(lists:usort([binary:referenced_byte_size(dream_binary_append_probe:private(I))
                        || I <- lists:seq(0, N, 8)])).

%% Shapes that are not loops but still go through an append segment.
a_tiny() -> B = id(<<"abc">>), <<B/binary, 1, 2>>.
a_100() -> B = id(binary:copy(<<0>>, 100)), <<B/binary, 1, 2>>.
a_300() -> B = id(binary:copy(<<0>>, 300)), <<B/binary, 1, 2>>.
a_concat() ->
    A = id(binary:copy(<<0>>, 100)),
    C = id(binary:copy(<<1>>, 100)),
    <<A/binary, C/binary>>.
a_bits() -> B = id(<<1:4>>), <<B/bitstring, 0:4>>.
a_subbyte() -> B = id(<<1:4>>), <<B/bitstring, 0:1>>.

main() ->
    io:format("limits        -> ~0p~n",
              [{erlang:system_info(process_limit), erlang:system_info(port_limit)}]),
    io:format("acc_private   -> ~0p~n",
              [[r(dream_binary_append_probe:private(N))
                || N <- [0, 1, 2, 4, 8, 16, 17, 31, 32, 33, 64, 65, 100, 1000, 10000]]]),
    io:format("acc_shared    -> ~0p~n",
              [[r(dream_binary_append_probe:shared(N))
                || N <- [0, 1, 2, 4, 8, 16, 17, 31, 32, 33, 64, 65, 100, 1000, 10000]]]),
    io:format("growth_steps  -> ~0p~n",
              [[dream_binary_append_probe:steps(N) || N <- [64, 256, 1024]]]),
    io:format("no_append     -> ~0p~n", [[r(id(<<1,2,3>>)), r(id(<<1,2,3,4,5>>))]]),
    io:format("a_tiny        -> ~0p~n", [r(a_tiny())]),
    io:format("a_100         -> ~0p~n", [r(a_100())]),
    io:format("a_300         -> ~0p~n", [r(a_300())]),
    io:format("a_concat      -> ~0p~n", [r(a_concat())]),
    io:format("a_bits        -> ~0p~n", [r(a_bits())]),
    io:format("a_subbyte     -> ~p ~0p~n", [bit_size(a_subbyte()), binary:referenced_byte_size(a_subbyte())]),
    io:format("zero_private  -> ~0p~n", [pin_size(private_zero())]),
    {ZeroSource, ZeroResult} = ordinary_zero(),
    io:format("zero_ordinary -> ~0p~n",
              [{pin_size(ZeroSource), pin_size(ZeroResult)}]),
    io:format("active_source -> ~0p~n", [active_source_policy()]),
    io:format("late_capacity -> ~0p~n", [late_capacity()]),
    io:format("late_reds     -> ~0p~n", [late_reductions()]),
    io:format("zero_checkbad -> ~0p~n",
              [[checked_zero_integer(), checked_zero_binary(), checked_zero_float()]]),
    io:format("zero_privbad  -> ~0p~n",
              [[private_zero_integer(), private_zero_binary(), private_zero_float()]]),
    io:format("utf_sizing    -> ~0p~n",
              [[utf_refs(-1), utf_refs(16#d800), utf_refs(16#110000),
                utf_refs(false), utf_refs([]), utf_refs(1.0),
                utf_refs(1 bsl 100), utf_refs({a}), utf_refs([a]),
                utf_refs(<<>>), utf_refs(self()), utf_refs(-(1 bsl 60))]]),
    io:format("eep_resident  -> ~0p~n",
              [eep_resident_y(active_bytes(300), not_integer)]),
    io:format("eep_activated -> ~0p~n",
              [eep_activated(active_bytes(300))]),
    io:format("eep_resolved  -> ~0p~n",
              [eep_float_width(active_bytes(300), not_number)]),
    io:format("fail_branch   -> ~0p~n",
              [begin
                   A = active_bytes(300),
                   {branched, dream_bs_init_probe:branch(A, not_integer), r(A)}
               end]),
    io:format("init_hints    -> ~0p~n",
              [[init_result(0), init_result(257),
                init_result(1 bsl 59), init_result(-1), init_result(not_integer)]]),
    %% The accumulated VALUE must be unaffected by the allocation schedule.
    io:format("value         -> ~0p~n",
              [begin
                   V = dream_binary_append_probe:private(700),
                   {byte_size(V), erlang:crc32(V), V =:= dream_binary_append_probe:shared(700)}
               end]),
    io:format("done~n"),
    halt(0).
"#;

/// A real BEAM module that exposes `bs_init_writable` with its entry X0 as the
/// size hint. Erlang source normally hides this opcode behind comprehension
/// lowering, so the fixture uses OTP's supported assembly input just like the
/// standalone opcode fixtures in `dreamvm-test-fixtures`.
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

fn compile(erlc: &Path, dir: &Path, name: &str, source: &str) {
    let path = dir.join(format!("{name}.erl"));
    std::fs::write(&path, source).expect("write probe source");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&path)
        .status()
        .expect("run erlc");
    assert!(status.success(), "the pinned erlc must compile {name}.erl");
}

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
        .env("DREAM_OTP_ROOT", otp_root)
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off")
        .output()
        .expect("run probe");
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// Keep only the probe's own verdict lines, so incidental banner differences
/// between the engines cannot fail the comparison.
fn verdicts(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|line| line.contains("->"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn dream_binary_append_growth_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("binary-append-growth");
    let erlc = otp_root.join("bin").join("erlc");
    compile(&erlc, &dir, "dream_binary_append_probe", PROBE_SRC);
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
    for function in ["eep_resident_y", "eep_activated", "eep_float_width"] {
        let marker = format!("{{function,{function},");
        let start = disasm
            .find(&marker)
            .unwrap_or_else(|| panic!("the probe must contain {function}"));
        let tail = &disasm[start + marker.len()..];
        let end = tail.find("{function,").unwrap_or(tail.len());
        let body = &tail[..end];
        assert!(
            body.contains("{bs_create_bin,"),
            "{function} must retain its binary construction: {body}"
        );
    }
    let y_marker = "{function,eep_resident_y,";
    let y_start = disasm.find(y_marker).expect("resident EEP54 probe exists");
    let y_tail = &disasm[y_start + y_marker.len()..];
    let y_end = y_tail.find("{function,").unwrap_or(y_tail.len());
    let y_body = &y_tail[..y_end];
    let compact_y = y_body
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect::<String>();
    assert!(
        compact_y.contains("{atom,integer},2,1,nil,{y,"),
        "resident EEP54 probe must use a Y operand as the failing integer value: {y_body}"
    );
    let activated_marker = "{function,eep_activated,";
    let activated_start = disasm
        .find(activated_marker)
        .expect("activated EEP54 probe exists");
    let activated_tail = &disasm[activated_start + activated_marker.len()..];
    let activated_end = activated_tail
        .find("{function,")
        .unwrap_or(activated_tail.len());
    assert!(
        activated_tail[..activated_end].contains("{literal,"),
        "activated EEP54 probe must retain a literal operand: {}",
        &activated_tail[..activated_end]
    );
    let mut branch_disasm_eval = format!(
        "{{beam_file,_,_,_,_,Code}}=beam_disasm:file(\"{}\"), ",
        dir.join("dream_bs_init_probe.beam").display()
    );
    branch_disasm_eval.push_str(concat!(
        "[Branch]=[X || X={function,branch,2,_,_} <- Code], ",
        "io:format(\"~tp~n\", [Branch]), halt().",
    ));
    let branch_disasm = Command::new(otp_root.join("bin").join("erl"))
        .args(["-noshell", "-eval", &branch_disasm_eval])
        .output()
        .expect("disassemble fail-label probe");
    assert!(
        branch_disasm.status.success(),
        "the pinned OTP must disassemble the fail-label probe"
    );
    let branch_body =
        String::from_utf8(branch_disasm.stdout).expect("fail-label disassembly must be UTF-8");
    let compact_branch = branch_body
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect::<String>();
    assert!(
        compact_branch.contains("{bs_create_bin,{f,5},0,2,8,{x,1}"),
        "guard construction must retain bs_create_bin: {branch_body}"
    );
    assert!(
        compact_branch.contains("{label,5},{move,{x,1},{x,0}},return"),
        "the fail label must observe the unchanged destination register: {branch_body}"
    );

    let oracle = run(otp_root.join("bin").join("erl"), false, &otp_root, &dir);
    let oracle_verdicts = verdicts(&oracle);

    // State the oracle's own claim explicitly. Without this the comparison
    // below would still pass if a future OTP stopped over-allocating. It would
    // just be testing something else.
    for expected in [
        // 10000 appends of 16 bytes is 160000 bytes of value behind a 294880
        // byte allocation, pinning OTP's retained-capacity schedule.
        "{160000,294880}",
        // A four-fold input increase adds two final-capacity buckets, one per
        // doubling.
        "growth_steps  -> [3,5,7]",
        // A construction with no append segment is exactly sized.
        "no_append     -> [{3,3},{5,5}]",
        // The smallest append still takes OTP's 256-byte floor.
        "a_tiny        -> {5,256}",
        "zero_private  -> {0,0}",
        "zero_ordinary -> {{0,256},{0,256}}",
        "active_source -> {{300,600},{301,600}}",
        "limits        -> {1048576,524288}",
        "late_capacity -> {{300,600},{300,1852},destination_unchanged}",
        "late_reds     -> {destination_unchanged,true}",
        "zero_checkbad -> [{badarg,{0,256}},{badarg,{0,256}},{badarg,{0,256}}]",
        "zero_privbad  -> [badarg,badarg,badarg]",
        "utf_sizing    -> [{600,1206},{600,1202},{600,1206},{600,1202},{600,1202},{600,1206},{600,1206},{600,1206},{600,1206},{600,1206},{600,1202},{600,1206}]",
        "eep_resident  -> {{not_integer,{300,600}},{badarg,{dream_binary_append_probe,eep_resident_y,2},{2,integer,type,not_integer},format_bs_fail,erl_erts_errors}}",
        "eep_activated -> {{300,600},{badarg,{dream_binary_append_probe,eep_activated,1},{2,binary,unit,<<1:1>>},format_bs_fail,erl_erts_errors}}",
        "eep_resolved  -> {{300,600},{badarg,{dream_binary_append_probe,eep_float_width,2},{2,float,invalid,1},format_bs_fail,erl_erts_errors}}",
        "fail_branch   -> {branched,not_integer,{300,1852}}",
        "init_hints    -> [{ok,{0,0}},{ok,{0,257}},{ok,{0,1024}},{ok,{0,1024}},{ok,{0,1024}}]",
    ] {
        assert!(
            oracle_verdicts.contains(expected),
            "the pinned OTP oracle must report {expected:?}; it said:\n{oracle_verdicts}"
        );
    }

    let dream = run(support::dream_bin(), true, &otp_root, &dir);
    assert_eq!(
        verdicts(&dream),
        oracle_verdicts,
        "DREAM's writable-binary growth schedule must match OTP.\n\
         DREAM raw output:\n{dream}"
    );
}
