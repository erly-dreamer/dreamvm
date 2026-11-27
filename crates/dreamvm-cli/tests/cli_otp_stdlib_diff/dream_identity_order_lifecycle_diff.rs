//! Mutable internal-identity ordering characterization for ADR 0040.
//!
//! Keeps cross-node PID ordering, creation lifecycle (`net_kernel` start,
//! stop, same-name restart), `phash2` invariance, `global` arbitrary-term
//! registration, Mnesia `ordered_set`, and fresh cross-node maps/ETS
//! `ordered_set` contracts, without pinning `erl_db_tree.c` stale static-stack
//! behavior after node rename breaks invariant key order.

#[allow(unused_imports)]
use crate::support;

use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use dreamvm_test::toolchain::SpawnedEpmd;
use dreamvm_test::toolchain::free_port;
use support::{dream_bin, tempdir, tempfile, tool_bin, toolchain_path};

const PROBE: &str = include_str!("../fixtures/identity_order_lifecycle.escript");

const NORMALIZED_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
-mode(compile).

-define(MNESIA_OPERATION_TIMEOUT_MS, 1000).
-define(MNESIA_CLEANUP_TIMEOUT_MS, 1000).

main(_) ->
    spawn(fun() -> timer:sleep(20000), halt(2) end),

    P = self(),
    C0 = erlang:system_info(creation),
    H0 = erlang:phash2(P),

    {ok, _} = net_kernel:start([mnode, shortnames]),
    Cm = erlang:system_info(creation),
    Hm = erlang:phash2(P),
    MnodeBytes = term_to_binary(P),
    ok = net_kernel:stop(),
    CstopM = erlang:system_info(creation),
    HstopM = erlang:phash2(P),

    E = binary_to_term(MnodeBytes),
    Registry = new_global_registry(P, E),
    ok = start_isolated_mnesia(),
    try
        M = #{P => internal, E => external},
        T = new_ordered_set(P, E),
        Mnesia = new_mnesia_tables(P, E),

        PreActivation =
            {map_state(M, P, E),
             ordered_set_state(T, P, E),
             global_registry_state(main, Registry, P, E),
             mnesia_state(maps:get(main, Mnesia), P, E)},

        {ok, _} = net_kernel:start([anode, shortnames]),
        Ca1 = erlang:system_info(creation),
        Ha1 = erlang:phash2(P),
        MActive = #{P => internal, E => external},
        TActive = new_ordered_set(P, E),
        TUpdateP = new_ordered_set(P, E),
        TUpdateE = new_ordered_set(P, E),
        TDeleteP = new_ordered_set(P, E),
        TDeleteE = new_ordered_set(P, E),
        Active =
            {map_state(MActive, P, E),
             ordered_set_state(TActive, P, E),
             ordered_set_mutations(TUpdateP, TUpdateE, TDeleteP, TDeleteE, P, E),
             global_registry_state(main, Registry, P, E),
             global_registry_mutations(Registry, P, E)},

        AnodeBytes = term_to_binary(P),
        ok = net_kernel:stop(),
        CstopA1 = erlang:system_info(creation),
        HstopA1 = erlang:phash2(P),
        MStopped = #{P => internal, E => external},
        TStopped = new_ordered_set(P, E),
        Stopped =
            {map_state(MStopped, P, E),
             ordered_set_state(TStopped, P, E),
             global_registry_state(main, Registry, P, E),
             mnesia_state(maps:get(main, Mnesia), P, E)},

        AOld = binary_to_term(AnodeBytes),
        BeforeRestart =
            {node(P) =:= node(AOld), P =:= AOld, P == AOld,
             P < AOld, AOld < P},
        {ok, _} = net_kernel:start([anode, shortnames]),
        Ca2 = erlang:system_info(creation),
        Ha2 = erlang:phash2(P),
        MRestarted = #{P => internal, E => external},
        TRestarted = new_ordered_set(P, E),
        Restarted =
            {{node(P) =:= node(AOld), P =:= AOld, P == AOld,
              P < AOld, AOld < P},
             map_state(MRestarted, P, E),
             ordered_set_state(TRestarted, P, E),
             global_registry_state(main, Registry, P, E)},
        ok = net_kernel:stop(),
        CstopA2 = erlang:system_info(creation),
        HstopA2 = erlang:phash2(P),

        Creation =
            {C0 =:= 0,
             Cm >= 4,
             CstopM =:= 0,
             Ca1 >= 4,
             CstopA1 =:= 0,
             Ca2 >= 4,
             Ca2 =/= Ca1,
             CstopA2 =:= 0,
             H0 =:= Hm andalso
             Hm =:= HstopM andalso
             HstopM =:= Ha1 andalso
             Ha1 =:= HstopA1 andalso
             HstopA1 =:= Ha2 andalso
             Ha2 =:= HstopA2},

        io:format("REPORT=~w~n",
                  [{Creation, PreActivation, Active, Stopped,
                    BeforeRestart, Restarted}])
    after
        stop_isolated_mnesia(),
        delete_global_registry(Registry, P, E)
    end,
    halt(0).

new_global_registry(P, E) ->
    Tags = [main, update_internal, update_external,
            delete_internal, delete_external],
    Initial =
        maps:from_list(
          [{{Tag, Key}, spawn_holder()} || Tag <- Tags,
                                         Key <- [internal, external]]),
    Registry =
        Initial#{{replacement, internal} => spawn_holder(),
                 {replacement, external} => spawn_holder()},
    lists:foreach(
      fun(Tag) ->
              yes = global:register_name(global_key(Tag, P),
                                         maps:get({Tag, internal}, Registry)),
              yes = global:register_name(global_key(Tag, E),
                                         maps:get({Tag, external}, Registry))
      end,
      Tags),
    Registry.

delete_global_registry(Registry, P, E) ->
    Tags = [main, update_internal, update_external,
            delete_internal, delete_external],
    lists:foreach(
      fun(Tag) ->
              ok = global:unregister_name(global_key(Tag, P)),
              ok = global:unregister_name(global_key(Tag, E))
      end,
      Tags),
    maps:foreach(fun(_Label, Holder) -> Holder ! stop end, Registry),
    ok.

spawn_holder() ->
    spawn(fun holder_loop/0).

holder_loop() ->
    receive
        stop -> ok
    end.

global_key(Tag, Identity) ->
    {identity_order_lifecycle, Tag, Identity}.

global_registry_state(Tag, Registry, P, E) ->
    ExpectedP = maps:get({Tag, internal}, Registry),
    ExpectedE = maps:get({Tag, external}, Registry),
    global_registry_state_with_expected(Tag, P, E, ExpectedP, ExpectedE).

global_registry_mutations(Registry, P, E) ->
    NewP = maps:get({replacement, internal}, Registry),
    NewE = maps:get({replacement, external}, Registry),

    yes = global:re_register_name(global_key(update_internal, P), NewP),
    UpdateP =
        global_registry_state_with_expected(update_internal, P, E, NewP,
                                            maps:get({update_internal,
                                                      external}, Registry)),
    yes = global:re_register_name(global_key(update_external, E), NewE),
    UpdateE =
        global_registry_state_with_expected(update_external, P, E,
                                            maps:get({update_external,
                                                      internal}, Registry),
                                            NewE),

    ok = global:unregister_name(global_key(delete_internal, P)),
    DeleteP =
        global_registry_state_with_expected(delete_internal, P, E, undefined,
                                            maps:get({delete_internal,
                                                      external}, Registry)),
    ok = global:unregister_name(global_key(delete_external, E)),
    DeleteE =
        global_registry_state_with_expected(delete_external, P, E,
                                            maps:get({delete_external,
                                                      internal}, Registry),
                                            undefined),
    {UpdateP, UpdateE, DeleteP, DeleteE}.

global_registry_state_with_expected(Tag, P, E, ExpectedP, ExpectedE) ->
    Names =
        [project_key(Identity, P, E) ||
            {identity_order_lifecycle, NameTag, Identity}
                <- global:registered_names(),
            NameTag =:= Tag],
    {P < E,
     lists:sort(Names),
     global_lookup_status(global_key(Tag, P), ExpectedP),
     global_lookup_status(global_key(Tag, E), ExpectedE)}.

global_lookup_status(Name, undefined) ->
    case global:whereis_name(Name) of
        undefined -> missing;
        _ -> unexpected
    end;
global_lookup_status(Name, Expected) ->
    case global:whereis_name(Name) of
        Expected -> expected;
        undefined -> missing;
        _ -> unexpected
    end.

start_isolated_mnesia() ->
    Dir =
        case os:getenv("DREAMVM_IDENTITY_MNESIA_DIR") of
            false -> erlang:error(missing_mnesia_scratch_directory);
            Value -> Value
        end,
    ok = mnesia:start([{schema_location, ram}, {dir, Dir}]),
    false = mnesia:system_info(use_dir),
    ok.

stop_isolated_mnesia() ->
    case application:stop(mnesia) of
        ok -> ok;
        {error, {not_started, mnesia}} -> ok
    end,
    ok.

new_mnesia_tables(P, E) ->
    Tables = #{main => identity_order_mnesia_main},
    maps:foreach(
      fun(_Purpose, Tab) ->
              {atomic, ok} =
                  mnesia:create_table(
                    Tab,
                    [{type, ordered_set},
                     {ram_copies, [node()]},
                     {attributes, [key, value]}]),
              ok = mnesia:wait_for_tables([Tab], 5000),
              ok = mnesia:dirty_write(Tab, {Tab, P, internal}),
              ok = mnesia:dirty_write(Tab, {Tab, E, external})
      end,
      Tables),
    Tables.

mnesia_state(Tab, P, E) ->
    {P < E,
     bounded_projected_mnesia_rows(fun() -> mnesia_rows(Tab) end, P, E),
     bounded_projected_mnesia_rows(
       fun() -> mnesia:dirty_read(Tab, P) end, P, E),
     bounded_projected_mnesia_rows(
       fun() -> mnesia:dirty_read(Tab, E) end, P, E),
     bounded_projected_mnesia_key(
       fun() -> mnesia:dirty_first(Tab) end, P, E),
     bounded_projected_mnesia_key(
       fun() -> mnesia:dirty_last(Tab) end, P, E),
     bounded_projected_mnesia_key(
       fun() -> mnesia:dirty_next(Tab, P) end, P, E),
     bounded_projected_mnesia_key(
       fun() -> mnesia:dirty_next(Tab, E) end, P, E),
     bounded_projected_mnesia_key(
       fun() -> mnesia:dirty_prev(Tab, P) end, P, E),
     bounded_projected_mnesia_key(
       fun() -> mnesia:dirty_prev(Tab, E) end, P, E)}.

mnesia_rows(Tab) ->
    mnesia_rows(Tab, mnesia:dirty_first(Tab), []).

mnesia_rows(_Tab, '$end_of_table', Acc) ->
    lists:reverse(Acc);
mnesia_rows(Tab, Key, Acc) ->
    Rows = mnesia:dirty_read(Tab, Key),
    mnesia_rows(Tab, mnesia:dirty_next(Tab, Key),
                lists:reverse(Rows, Acc)).

bounded_projected_mnesia_rows(Fun, P, E) ->
    case bounded_mnesia(Fun) of
        {ok, Rows} -> {ok, project_mnesia_rows(Rows, P, E)};
        Boundary -> Boundary
    end.

bounded_projected_mnesia_key(Fun, P, E) ->
    case bounded_mnesia(Fun) of
        {ok, Key} -> {ok, project_key(Key, P, E)};
        Boundary -> Boundary
    end.

bounded_mnesia(Fun) ->
    Parent = self(),
    Ref = make_ref(),
    {Pid, Monitor} =
        spawn_monitor(
          fun() ->
                  Result =
                      try Fun() of
                          Value -> {ok, Value}
                      catch
                          exit:{aborted, {node_not_running, _Node}} ->
                              {error, node_not_running};
                          exit:{aborted, {no_exists, _Operation}} ->
                              {error, no_exists}
                      end,
                  Parent ! {Ref, Result}
          end),
    receive
        {Ref, Result} ->
            true = erlang:demonitor(Monitor, [flush]),
            Result;
        {'DOWN', Monitor, process, Pid, Reason} ->
            erlang:error({unexpected_mnesia_failure, Reason})
    after ?MNESIA_OPERATION_TIMEOUT_MS ->
            exit(Pid, kill),
            receive
                {'DOWN', Monitor, process, Pid, Reason}
                    when Reason =:= killed;
                         Reason =:= normal;
                         Reason =:= noproc ->
                    drain_late_mnesia_result(Ref),
                    {error, timeout};
                {'DOWN', Monitor, process, Pid, Reason} ->
                    drain_late_mnesia_result(Ref),
                    erlang:error({unexpected_mnesia_cleanup_failure, Reason})
            after ?MNESIA_CLEANUP_TIMEOUT_MS ->
                    erlang:error(mnesia_worker_cleanup_timeout)
            end
    end.

drain_late_mnesia_result(Ref) ->
    receive
        {Ref, _Result} -> ok
    after 0 ->
            ok
    end.

project_mnesia_rows(Rows, P, E) ->
    [{project_key(K, P, E), V} || {_Tab, K, V} <- Rows].

new_ordered_set(P, E) ->
    T = ets:new(identity_order_lifecycle, [ordered_set]),
    true = ets:insert(T, [{P, internal}, {E, external}]),
    T.

map_state(M, P, E) ->
    Pairs = maps:to_list(M),
    Rebuilt = maps:from_list(Pairs),
    {P < E,
     lists:sort(project_pairs(Pairs, P, E)),
     maps:find(P, M),
     maps:find(E, M),
     M =:= Rebuilt,
     M == Rebuilt,
     lists:sort(project_pairs(maps:to_list(maps:update(P, internal_updated, M)), P, E)),
     lists:sort(project_pairs(maps:to_list(maps:update(E, external_updated, M)), P, E)),
     lists:sort(project_pairs(maps:to_list(maps:put(P, internal_put, M)), P, E)),
     lists:sort(project_pairs(maps:to_list(maps:put(E, external_put, M)), P, E)),
     lists:sort(project_pairs(maps:to_list(maps:remove(P, M)), P, E)),
     lists:sort(project_pairs(maps:to_list(maps:remove(E, M)), P, E))}.

ordered_set_state(T, P, E) ->
    {P < E,
     project_rows(ets:tab2list(T), P, E),
     project_rows(ets:lookup(T, P), P, E),
     project_rows(ets:lookup(T, E), P, E),
     project_key(ets:first(T), P, E),
     project_key(ets:last(T), P, E),
     project_key(ets:next(T, P), P, E),
     project_key(ets:next(T, E), P, E),
     project_key(ets:prev(T, P), P, E),
     project_key(ets:prev(T, E), P, E)}.

ordered_set_mutations(TUpdateP, TUpdateE, TDeleteP, TDeleteE, P, E) ->
    UpdateP = ets:update_element(TUpdateP, P, {2, internal_updated}),
    UpdateE = ets:update_element(TUpdateE, E, {2, external_updated}),
    DeleteP = ets:delete(TDeleteP, P),
    DeleteE = ets:delete(TDeleteE, E),
    {{UpdateP, project_rows(ets:tab2list(TUpdateP), P, E)},
     {UpdateE, project_rows(ets:tab2list(TUpdateE), P, E)},
     {DeleteP, project_rows(ets:tab2list(TDeleteP), P, E)},
     {DeleteE, project_rows(ets:tab2list(TDeleteE), P, E)}}.

project_pairs(Pairs, P, E) ->
    [{project_key(K, P, E), V} || {K, V} <- Pairs].

project_rows(Rows, P, E) ->
    [{project_key(K, P, E), V} || {K, V} <- Rows].

project_key('$end_of_table', _P, _E) ->
    end_of_table;
project_key(K, P, _E) when K =:= P ->
    internal;
project_key(K, _P, E) when K =:= E ->
    external;
project_key(K, _P, _E) ->
    erlang:error({unexpected_identity_key, K}).
"#;

const COMPILE_PROBE: &str = r#"
Source = os:getenv("DREAMVM_IDENTITY_SOURCE_ESCRIPT"),
Target = os:getenv("DREAMVM_IDENTITY_BEAM_ESCRIPT"),
{ok, Sections} = escript:extract(Source, [compile_source]),
{source, Beam} = lists:keyfind(source, 1, Sections),
ok = escript:create(Target, [shebang, comment, {beam, Beam}]),
halt(0).
"#;

const EXPECTED_OTP_CAPTURE: &str =
    include_str!("../fixtures/identity_order_lifecycle_otp29.report");

fn expected_otp_report() -> &'static str {
    EXPECTED_OTP_CAPTURE
        .lines()
        .find_map(|line| line.strip_prefix("REPORT="))
        .expect("committed OTP identity-order capture must contain REPORT=")
}

struct Run {
    status: ExitStatus,
    stdout: String,
    stderr: String,
    timed_out: bool,
}

impl Run {
    fn report(&self, runtime: &str) -> &str {
        self.stdout
            .lines()
            .find_map(|line| line.trim().strip_prefix("REPORT="))
            .unwrap_or_else(|| {
                panic!(
                    "{runtime} emitted no REPORT= line\nstatus: {}\nstdout:\n{}\nstderr:\n{}",
                    self.status, self.stdout, self.stderr
                )
            })
    }

    fn assert_success(&self, runtime: &str) {
        assert!(
            !self.timed_out,
            "{runtime} identity-order probe timed out after 30s\nstdout:\n{}\nstderr:\n{}",
            self.stdout, self.stderr
        );
        assert!(
            self.status.success(),
            "{runtime} identity-order probe failed\nstatus: {}\nstdout:\n{}\nstderr:\n{}",
            self.status,
            self.stdout,
            self.stderr
        );
    }
}

fn required_otp_root() -> PathBuf {
    let otp = support::canonical_otp().expect(
        "mutable-identity ordering coverage requires the mise.toml-pinned OTP `erl` on PATH or a \
         valid DREAMVM_OTP_ROOT; run `mise install`",
    );
    otp.executable("epmd")
        .unwrap_or_else(|error| panic!("invalid selected OTP installation: {error}"));
    otp.root().to_path_buf()
}

fn run(mut command: Command) -> Run {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().expect("spawn identity-order probe");
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut timed_out = false;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                timed_out = true;
                break;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("could not poll identity-order probe: {error}");
            }
        }
    }
    let output = child
        .wait_with_output()
        .expect("reap and collect identity-order probe");
    Run {
        status: output.status,
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        timed_out,
    }
}

fn run_otp(otp_root: &Path, port: u16, script: &Path, mnesia_dir: &Path) -> Run {
    let mut command = Command::new(tool_bin(otp_root, "escript"));
    command
        .arg(script)
        .env("ERL_EPMD_PORT", port.to_string())
        .env("ERL_EPMD_ADDRESS", "127.0.0.1")
        .env_remove("ERL_FLAGS")
        .env_remove("ERL_AFLAGS")
        .env_remove("ERL_ZFLAGS")
        .env("DREAMVM_IDENTITY_MNESIA_DIR", mnesia_dir)
        .env("LANG", "C.UTF-8")
        .env("PATH", toolchain_path(otp_root));
    run(command)
}

fn run_dream(otp_root: &Path, port: u16, script: &Path, mnesia_dir: &Path) -> Run {
    let mut command = Command::new(dream_bin());
    command
        .arg("escript")
        .arg(script)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("ERL_EPMD_PORT", port.to_string())
        .env("ERL_EPMD_ADDRESS", "127.0.0.1")
        .env_remove("ERL_FLAGS")
        .env_remove("ERL_AFLAGS")
        .env_remove("ERL_ZFLAGS")
        .env("DREAMVM_IDENTITY_MNESIA_DIR", mnesia_dir)
        .env("LANG", "C.UTF-8")
        .env("PATH", toolchain_path(otp_root))
        .env("RUST_LOG", "off");
    run(command)
}

fn compile_probe(otp_root: &Path, source: &Path, target: &Path) {
    let mut command = Command::new(tool_bin(otp_root, "erl"));
    command
        .args(["-noshell", "-eval", COMPILE_PROBE])
        .env("DREAMVM_IDENTITY_SOURCE_ESCRIPT", source)
        .env("DREAMVM_IDENTITY_BEAM_ESCRIPT", target)
        .env_remove("ERL_FLAGS")
        .env_remove("ERL_AFLAGS")
        .env_remove("ERL_ZFLAGS")
        .env("LANG", "C.UTF-8")
        .env("PATH", toolchain_path(otp_root));
    let compilation = run(command);
    compilation.assert_success("pinned OTP identity-order fixture compilation");
    assert!(
        target.is_file(),
        "pinned OTP fixture compilation produced no BEAM-bodied escript at {}",
        target.display()
    );
}

#[test]
fn pinned_otp_29_mutable_identity_ordering_characterization() {
    let otp_root = required_otp_root();
    let port = free_port();
    let _epmd = SpawnedEpmd::start(&otp_root, port);
    let source = tempfile("identity-order-lifecycle-source", ".escript", PROBE);
    let script_dir = tempdir("identity-order-compiled-otp");
    let script = script_dir.join("identity-order-lifecycle.beam.escript");
    compile_probe(&otp_root, &source, &script);
    let mnesia_dir = tempdir("identity-order-mnesia-otp");

    let otp = run_otp(&otp_root, port, &script, &mnesia_dir);
    otp.assert_success("pinned OTP");
    assert_eq!(
        otp.report("pinned OTP"),
        expected_otp_report(),
        "pinned OTP mutable-identity collection behavior drifted; audit the \
         supported OTP source and ADR 0040 before changing this capture"
    );
}

#[test]
fn dream_identity_ordering_matches_otp_across_node_lifecycle() {
    let otp_root = required_otp_root();
    let source = tempfile(
        "identity-order-lifecycle-source",
        ".escript",
        NORMALIZED_PROBE,
    );
    let script_dir = tempdir("identity-order-compiled-replay");
    let script = script_dir.join("identity-order-lifecycle.beam.escript");
    compile_probe(&otp_root, &source, &script);

    let otp_port = free_port();
    let otp = {
        let _epmd = SpawnedEpmd::start(&otp_root, otp_port);
        let mnesia_dir = tempdir("identity-order-mnesia-otp-replay");
        run_otp(&otp_root, otp_port, &script, &mnesia_dir)
    };
    otp.assert_success("pinned OTP");

    let dream_port = free_port();
    let dream = {
        let _epmd = SpawnedEpmd::start(&otp_root, dream_port);
        let mnesia_dir = tempdir("identity-order-mnesia-dream-replay");
        run_dream(&otp_root, dream_port, &script, &mnesia_dir)
    };
    dream.assert_success("DREAM");

    assert_eq!(
        dream.report("DREAM"),
        otp.report("pinned OTP"),
        "DREAM diverges from pinned OTP's cross-node identity ordering \
         across distribution activation, stop, or restart"
    );
}
