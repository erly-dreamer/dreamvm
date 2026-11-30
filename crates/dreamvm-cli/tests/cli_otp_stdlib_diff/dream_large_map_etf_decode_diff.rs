//! Decode and execute large map operations from identical stock-prepared ETF.
//!
//! Keeps the million-entry ETF decode check and verifies sorted result parity,
//! balanced `out`/`in` trace pairs, and co-scheduled sibling progress under
//! `+S 1` without pinning private OTP trap MFAs.

#[allow(unused_imports)]
use crate::support;

use std::process::Command;

const OBSERVER_ESCRIPT: &str = r#"#!/usr/bin/env escript
%%! +S 1:1 -noshell

main([Name, File]) ->
    Op = list_to_existing_atom(Name),
    {ok, Bytes} = file:read_file(File),
    Input = binary_to_term(Bytes),
    Parent = self(),
    Phase = ets:new(phase, [set, public]),
    ets:insert(Phase, {phase, before}),
    {Pid, Mon} = spawn_monitor(fun() ->
        Parent ! {ready, self()},
        receive go -> ok end,
        %% Only the operation runs while scheduling is traced, so every
        %% in/out record counted below comes from it or its continuation.
        ets:insert(Phase, {phase, inside}),
        erlang:trace(self(), true, [running, {tracer, Parent}]),
        Result = invoke(Op, Input),
        erlang:trace(self(), false, [running]),
        ets:insert(Phase, {phase, finished}),
        Parent ! {done, self(), digest(Op, Result)}
    end),
    receive
        {ready, Pid} -> Pid ! go;
        {'DOWN', Mon, process, Pid, Reason} -> error({setup_exit, Reason})
    end,
    Sibling = spawn_link(fun() -> watch(Phase, 0, Parent) end),
    {Digest, Events} = collect(Pid, mfa(Op), []),
    receive {'DOWN', Mon, process, Pid, normal} -> ok end,
    Sibling ! stop,
    Ticks = receive {ticks, T} -> T after 5000 -> -1 end,
    ets:delete(Phase),
    Balanced = Events =/= [] andalso paired(Events),
    io:format("RESULT=~w~n", [{Op, Digest, Balanced, Ticks > 0}]).

%% Every schedule-out is followed, in arrival order, by its schedule-in.
paired([]) -> true;
paired([{out, _}, {in, _} | Rest]) -> paired(Rest);
paired(_) -> false.

invoke(from_list, Input) -> maps:from_list(Input);
invoke(from_keys, Input) -> maps:from_keys(Input, ok);
invoke(keys, Input) -> maps:keys(Input);
invoke(values, Input) -> maps:values(Input).

digest(Op, M) when Op =:= from_list; Op =:= from_keys ->
    {map_size(M), erlang:phash2(lists:sort(maps:to_list(M)))};
digest(_, L) ->
    {length(L), erlang:phash2(lists:sort(L))}.

watch(Phase, Ticks, Parent) ->
    receive
        stop -> Parent ! {ticks, Ticks}
    after 0 ->
        Next = case ets:lookup(Phase, phase) of
            [{phase, inside}] -> Ticks + 1;
            _ -> Ticks
        end,
        erlang:yield(),
        watch(Phase, Next, Parent)
    end.

%% Only scheduling records of the public `maps` operation count.
mfa(from_list) -> {maps, from_list, 1};
mfa(from_keys) -> {maps, from_keys, 2};
mfa(keys) -> {maps, keys, 1};
mfa(values) -> {maps, values, 1}.

collect(Pid, Want, Acc) ->
    receive
        {trace, Pid, Event, Want} when Event =:= out; Event =:= in ->
            collect(Pid, Want, [{Event, Want} | Acc]);
        {done, Pid, Digest} ->
            Ref = erlang:trace_delivered(Pid),
            {Digest, finish(Pid, Want, Ref, Acc)};
        {trace, Pid, _, _} ->
            collect(Pid, Want, Acc);
        {'DOWN', _, process, Pid, Reason} ->
            error({operation_exit, Reason})
    end.

finish(Pid, Want, Ref, Acc) ->
    receive
        {trace, Pid, Event, Want} when Event =:= out; Event =:= in ->
            finish(Pid, Want, Ref, [{Event, Want} | Acc]);
        {trace, Pid, _, _} ->
            finish(Pid, Want, Ref, Acc);
        {trace_delivered, Pid, Ref} ->
            lists:reverse(Acc)
    end.
"#;

#[test]
fn original_large_map_argument_decodes_from_the_same_valid_etf() {
    let operation = "keys";
    let Some(otp) = support::otp_root() else {
        return;
    };
    let input = support::tempfile("maps-original-input", ".etf", []);
    let mut script = b"#!/usr/bin/env escript\n%%! +S 1:1 -noshell\n".to_vec();
    script.extend_from_slice(dreamvm_test_support::fixtures::fixture_bytes(
        "maps_yielding",
    ));
    let script = support::executable_tempfile("maps-yielding", ".escript", script);
    let run = |leg: &str, wall: std::time::Duration, command: &mut Command| {
        let output = support::output_bounded(command, wall);
        assert!(
            output.status.success(),
            "{operation} control failed on {leg}: {:?}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("map control output is UTF-8")
    };
    let expected = run(
        "the pinned OTP",
        std::time::Duration::from_secs(60),
        Command::new(support::tool_bin(&otp, "escript"))
            .arg(&script)
            .arg("save")
            .arg(operation)
            .arg(&input),
    );
    assert_eq!(
        expected,
        format!(
            "INPUT_READY={operation}\nRESULT={{{operation},paired_yields,co_scheduled_progress}}\n"
        ),
        "the pinned control must observe target-BIF out/in pairs and progress"
    );
    let actual = run(
        "DREAM",
        std::time::Duration::from_secs(60),
        Command::new(env!("CARGO_BIN_EXE_dreamvm"))
            .arg("escript")
            .arg(&script)
            .arg("decode_map")
            .arg(operation)
            .arg(&input)
            .env("DREAMVM_OTP_ROOT", &otp)
            .env("DREAMVM_SCHEDULERS", "1")
            .env("RUST_LOG", "off"),
    );
    assert_eq!(actual, "DECODED_MAP=1000001\n");
}

fn assert_large_map_yielding_schedule_matches_otp(operation: &str) {
    let Some(otp) = support::otp_root() else {
        return;
    };
    let input = support::tempfile(&format!("maps-schedule-{operation}"), ".etf", []);
    let mut prep_script = b"#!/usr/bin/env escript\n%%! +S 1:1 -noshell\n".to_vec();
    prep_script.extend_from_slice(dreamvm_test_support::fixtures::fixture_bytes(
        "maps_yielding",
    ));
    let prep_script = support::executable_tempfile("maps-yielding", ".escript", prep_script);
    let observer = support::executable_tempfile("maps-observer", ".escript", OBSERVER_ESCRIPT);
    let run = |leg: &str, wall: std::time::Duration, command: &mut Command| {
        let output = support::output_bounded(command, wall);
        assert!(
            output.status.success(),
            "{operation} failed on {leg}: {:?}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("map observer output is UTF-8")
    };
    let _ = run(
        "OTP ETF prep",
        std::time::Duration::from_secs(45),
        Command::new(support::tool_bin(&otp, "escript"))
            .arg(&prep_script)
            .arg("save")
            .arg(operation)
            .arg(&input),
    );
    let expected = run(
        "the pinned OTP",
        std::time::Duration::from_secs(45),
        Command::new(support::tool_bin(&otp, "escript"))
            .arg(&observer)
            .arg(operation)
            .arg(&input),
    );
    assert!(
        expected.contains(",true,true}\n"),
        "OTP observer sanity failed for {operation}: {expected}"
    );
    let actual = run(
        "DREAM",
        std::time::Duration::from_secs(45),
        Command::new(env!("CARGO_BIN_EXE_dreamvm"))
            .arg("escript")
            .arg(&observer)
            .arg(operation)
            .arg(&input)
            .env("DREAMVM_OTP_ROOT", &otp)
            .env("DREAMVM_SCHEDULERS", "1")
            .env("RUST_LOG", "off"),
    );
    assert_eq!(actual, expected);
}

#[test]
fn large_map_from_keys_yielding_schedule_matches_otp() {
    assert_large_map_yielding_schedule_matches_otp("from_keys");
}

#[test]
fn large_map_from_list_yielding_schedule_matches_otp() {
    assert_large_map_yielding_schedule_matches_otp("from_list");
}

#[test]
fn large_map_keys_yielding_schedule_matches_otp() {
    assert_large_map_yielding_schedule_matches_otp("keys");
}

#[test]
fn large_map_values_yielding_schedule_matches_otp() {
    assert_large_map_yielding_schedule_matches_otp("values");
}
