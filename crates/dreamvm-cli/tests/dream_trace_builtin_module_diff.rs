//! OTP's built-in `erl_tracer` module forwards a local Port State through
//! the same trace session order as a process tracer. The IP port exercises
//! the Module callback route for receive, send, call, and exception_from. A
//! packet-framed OS port checks that the same callback can use port_command.

mod support;

use support::{assert_result_lines_match, otp_root, run_dream_escript, run_otp_escript};

const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
-export([worker/0, boom/1]).

main(_) ->
    Port = (dbg:trace_port(ip, 0))(),
    <<0, PortNo:16>> = erlang:port_control(Port, $p, []),
    {ok, Socket} = gen_tcp:connect({127,0,0,1}, PortNo,
                                    [binary, {active, false}], 5000),
    ProcessSession = trace:session_create(process_destination, self(), []),
    ModuleSession = trace:session_create(module_port_destination,
                                         {erl_tracer, Port}, []),
    Worker = spawn(?MODULE, worker, []),
    Flags = [send, 'receive', call],
    1 = trace:process(ProcessSession, Worker, true, Flags),
    1 = trace:process(ModuleSession, Worker, true, Flags),
    MatchSpec = [{'_', [], [{exception_trace}]}],
    1 = trace:function(ProcessSession, {?MODULE, boom, 1}, MatchSpec, [local]),
    1 = trace:function(ModuleSession, {?MODULE, boom, 1}, MatchSpec, [local]),
    Worker ! {go, self()},
    receive {done, Worker} -> ok after 5000 -> erlang:error(worker_timeout) end,
    Ref = erlang:trace_delivered(Worker),
    receive {trace_delivered, Worker, Ref} -> ok
    after 5000 -> erlang:error(delivery_timeout)
    end,
    ProcessEvents = [read_process(Worker) || _ <- lists:seq(1, 5)],
    PortEvents = [read_port(Socket, Worker) || _ <- lists:seq(1, 5)],
    io:format("process=~0p port=~0p~n", [ProcessEvents, PortEvents]),
    Worker ! stop,
    trace:session_destroy(ModuleSession),
    trace:session_destroy(ProcessSession),
    gen_tcp:close(Socket),
    port_close(Port),
    halt(0).

worker() ->
    receive {go, Parent} ->
        Parent ! ready,
        try boom(1) catch error:boom -> ok end,
        Parent ! {done, self()},
        receive stop -> ok end
    end.

boom(_) -> erlang:error(boom).

read_process(Worker) ->
    receive
        Event = {trace, Worker, _, _} -> event(Event);
        Event = {trace, Worker, _, _, _} -> event(Event)
    after 5000 -> erlang:error(process_trace_timeout)
    end.

read_port(Socket, Worker) ->
    {ok, <<0, Size:32>>} = gen_tcp:recv(Socket, 5, 5000),
    {ok, Binary} = gen_tcp:recv(Socket, Size, 5000),
    Event = binary_to_term(Binary),
    Worker = element(2, Event),
    event(Event).

event({trace, _, 'receive', {go, _}}) -> 'receive';
event({trace, _, send, ready, _}) -> send;
event({trace, _, call, {_, boom, [1]}}) -> call;
event({trace, _, exception_from, {_, boom, 1}, {error, boom}}) -> exception_from;
event({trace, _, send, {done, _}, _}) -> done_send;
event(Other) -> {unexpected, Other}.
"#;

#[test]
fn builtin_module_port_state_matches_process_session_for_each_event_class() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("trace-builtin-module", ".escript", DRIVER);
    let otp = run_otp_escript(&otp_root, &script, &[]);
    let expected = probe_lines(&otp);
    assert_eq!(
        expected,
        ["process=['receive',send,call,exception_from,done_send] \
          port=['receive',send,call,exception_from,done_send]"],
        "OTP built-in module oracle changed: {otp}"
    );
    let dream = run_dream_escript(&otp_root, &script, &[]);
    let actual = probe_lines(&dream);
    assert_result_lines_match(&actual, &expected, &dream, "built-in module port tracer");
}

const OS_DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Port = open_port({spawn_executable, "/bin/cat"}, [binary, {packet, 4}]),
    Session = trace:session_create(os_module, {erl_tracer, Port}, []),
    Worker = spawn(fun() ->
        receive {go, Parent} ->
            Parent ! ping,
            receive stop -> ok end
        end
    end),
    1 = trace:process(Session, Worker, true, [send]),
    Worker ! {go, self()},
    receive ping -> ok after 5000 -> erlang:error(worker_timeout) end,
    Ref = erlang:trace_delivered(Worker),
    receive {trace_delivered, Worker, Ref} -> ok
    after 5000 -> erlang:error(delivery_timeout)
    end,
    receive {Port, {data, Binary}} ->
        {trace, Worker, send, ping, Parent} = binary_to_term(Binary),
        Parent = self(),
        io:format("os=send~n")
    after 5000 -> erlang:error(port_timeout)
    end,
    Worker ! stop,
    trace:session_destroy(Session),
    port_close(Port),
    halt(0).
"#;

#[test]
fn builtin_module_os_port_state_receives_etf_command() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("trace-builtin-module-os", ".escript", OS_DRIVER);
    let otp = run_otp_escript(&otp_root, &script, &[]);
    let expected = probe_lines(&otp);
    assert_eq!(expected, ["os=send"], "OTP OS port oracle changed: {otp}");
    let dream = run_dream_escript(&otp_root, &script, &[]);
    let actual = probe_lines(&dream);
    assert_result_lines_match(&actual, &expected, &dream, "built-in module OS port tracer");
}

fn probe_lines(output: &str) -> Vec<String> {
    output
        .lines()
        .filter(|line| {
            line.starts_with("process=") || line.starts_with("os=") || line.starts_with("file_")
        })
        .map(str::to_owned)
        .collect()
}

// OTP dbg.erl::trace_port1(file, ...) opens the same linked-in driver used
// by fprof's file mode. Keep flush/readback separate from port termination:
// neither a trace-delivered acknowledgment nor a live descriptor is a flush.
const FILE_DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([Path]) ->
    process_flag(trap_exit, true),
    io:format("opening file tracer~n"),
    Port = (dbg:trace_port(file, Path))(),
    io:format("opened file tracer~n"),
    Session = trace:session_create(file_destination, Port, []),
    1 = trace:process(Session, self(), true, [send]),
    self() ! file_trace_probe,
    receive file_trace_probe -> ok after 5000 -> error(probe_timeout) end,
    1 = trace:process(Session, self(), false, [send]),
    [0] = erlang:port_control(Port, $f, []),
    {ok, Bytes} = file:read_file(Path),
    <<0, Size:32, Encoded:Size/binary>> = Bytes,
    {trace, Owner, send, file_trace_probe, Owner} = binary_to_term(Encoded),
    Owner = self(),
    io:format("file_flush=exact_event~n"),
    true = port_close(Port),
    receive {'EXIT', Port, normal} -> ok
    after 5000 -> error(port_close_timeout)
    end,
    {ok, Bytes} = file:read_file(Path),
    Parent = self(),
    Client = dbg:trace_client(file, Path,
        {fun(end_of_trace, State) -> Parent ! file_readback_done, State;
            (Event, State) -> Parent ! {file_readback, Event}, State
         end, []}),
    true = is_pid(Client),
    receive {file_readback, {trace, Owner, send, file_trace_probe, Owner}} -> ok
    after 5000 -> error(file_readback_timeout)
    end,
    receive file_readback_done -> ok
    after 5000 -> error(file_readback_end_timeout)
    end,
    trace:session_destroy(Session),
    io:format("file_close=exact_readback~n"),
    halt(0).
"#;

#[test]
fn nonwrapping_file_tracer_flush_and_close_preserve_exact_event() {
    check_file_driver(
        FILE_DRIVER,
        &["file_flush=exact_event", "file_close=exact_readback"],
    );
}

fn check_file_driver(driver: &str, expected: &[&str]) {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("trace-file", ".escript", driver);
    let work = support::tempdir("trace-file");
    for dream in [false, true] {
        let path = work.join(if dream { "dream.trace" } else { "otp.trace" });
        let mut command = std::process::Command::new("timeout");
        command.arg("30");
        if dream {
            command.arg(support::dream_bin()).arg("escript");
        } else {
            command.arg(otp_root.join("bin/escript"));
        }
        let output = command
            .arg(&script)
            .arg(&path)
            .env("DREAM_OTP_ROOT", &otp_root)
            .env("ERL_FLAGS", "+S 2:2")
            .env("RUST_LOG", "off")
            .output()
            .expect("run real file tracer probe");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        assert!(output.status.success(), "dream={dream}: {text}");
        assert_eq!(probe_lines(&text), expected, "dream={dream}: {text}",);
    }
}

const CROSS_OWNER_FILE_DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
-export([work/0, install/2, frames/2]).
main([Path]) ->
    process_flag(scheduler, 1),
    1 = erlang:system_info(scheduler_id),
    Owner = self(),
    put(file_owner, Owner),
    Worker = spawn_opt(?MODULE, install, [Owner, Path], [{scheduler, 2}]),
    receive {armed, Worker} -> ok after 5000 -> error(trace_enable_timeout) end,
    2 = work(),
    once = get(file_body),
    Owner = get(file_owner),
    Owner = self(),
    1 = erlang:system_info(scheduler_id),
    Child = get(file_child),
    Worker ! {stop, Child},
    receive {stopped, Worker} -> ok after 5000 -> error(trace_stop_timeout) end,
    io:format("file_cross_owner=original_pid_body_once~n"),
    halt(0).
install(Owner, Path) ->
    2 = erlang:system_info(scheduler_id),
    Port = (dbg:trace_port(file, Path))(),
    {connected, Me} = erlang:port_info(Port, connected),
    Me = self(),
    1 = erlang:trace_pattern({?MODULE, work, 0},
        [{'_', [], [{message, {{cp, {caller}}}}, {return_trace}]}], [local]),
    1 = erlang:trace(Owner, true,
        [call, return_to, running, procs, garbage_collection, arity,
         strict_monotonic_timestamp, set_on_spawn, {tracer, Port}]),
    Owner ! {armed, self()},
    Child = receive {stop, Pid} -> Pid after 5000 -> error(owner_timeout) end,
    1 = erlang:trace(Owner, false, [all]),
    1 = erlang:trace(Child, false, [all]),
    [0] = port_control(Port, $f, []),
    {ok, Bytes} = file:read_file(Path),
    Events = frames(Bytes, []),
    1 = length([ok || {trace_ts, Pid, call, {?MODULE, work, 0}, {cp, _}, _} <- Events,
                     Pid =:= Owner]),
    true = lists:any(fun({trace_ts, Pid, spawn, Kid, _, _}) ->
                             Pid =:= Owner andalso Kid =:= Child;
                        (_) -> false end, Events),
    true = lists:any(fun({trace_ts, Pid, link, Kid, _}) ->
                             Pid =:= Owner andalso Kid =:= Child;
                        (_) -> false end, Events),
    true = lists:any(fun({trace_ts, Pid, gc_major_end, _, _}) -> Pid =:= Owner;
                        (_) -> false end, Events),
    OwnerEvents = [Event || Event <- Events, element(2, Event) =:= Owner],
    Clocks = [element(tuple_size(Event), Event) || Event <- OwnerEvents],
    true = increasing(Clocks),
    true = lists:any(fun({trace_ts, Pid, return_from, {?MODULE, work, 0}, 2, _}) ->
                             Pid =:= Owner;
                        (_) -> false end, Events),
    true = port_close(Port),
    Child ! stop,
    Owner ! {stopped, self()}.
work() ->
    undefined = put(file_body, once),
    Child = spawn_link(fun() -> receive stop -> ok end end),
    put(file_child, Child),
    true = erlang:garbage_collect(),
    length([a,b]).
increasing([]) -> true;
increasing([_]) -> true;
increasing([A,B|Rest]) when A < B -> increasing([B|Rest]);
increasing(Clocks) -> error({unordered_file_trace, Clocks}).
frames(<<>>, Acc) -> lists:reverse(Acc);
frames(<<0, Size:32, Event:Size/binary, Rest/binary>>, Acc) ->
    frames(Rest, [binary_to_term(Event) | Acc]).
"#;

#[test]
fn file_tracer_at_another_scheduler_home_preserves_running_caller() {
    check_file_driver(
        CROSS_OWNER_FILE_DRIVER,
        &["file_cross_owner=original_pid_body_once"],
    );
}

const EXIT_OWNER_FILE_DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
-export([target/1, observe/3, frames/2]).
main([Path]) ->
    process_flag(scheduler, 1),
    1 = erlang:system_info(scheduler_id),
    Owner = self(),
    Target = spawn_opt(?MODULE, target, [Owner], [{scheduler, 1}]),
    Observer = spawn_opt(?MODULE, observe, [Owner, Target, Path], [{scheduler, 2}]),
    receive {armed, Observer} -> ok after 5000 -> error(trace_enable_timeout) end,
    Target ! finish,
    receive {body, Target} -> ok after 5000 -> error(body_timeout) end,
    receive {observed, Observer} -> ok after 5000 -> error(exit_trace_timeout) end,
    io:format("file_exit=original_pid_reason_once~n"),
    halt(0).
target(Owner) ->
    1 = erlang:system_info(scheduler_id),
    undefined = put(exit_body, once),
    receive {link_ready, Observer} -> Observer ! {link_ready, self()} end,
    receive finish -> ok end,
    once = get(exit_body),
    Owner ! {body, self()},
    exit({file_exit, <<"original reason">>}).
observe(Owner, Target, Path) ->
    2 = erlang:system_info(scheduler_id),
    process_flag(trap_exit, true),
    Port = (dbg:trace_port(file, Path))(),
    {connected, Me} = erlang:port_info(Port, connected),
    Me = self(),
    Ref = monitor(process, Target),
    true = link(Target),
    %% The same sender's message follows its link signal at Target.
    Target ! {link_ready, self()},
    receive {link_ready, Target} -> ok
        after 5000 -> error(link_setup_timeout) end,
    1 = erlang:trace(Target, true, [procs, {tracer, Port}]),
    Owner ! {armed, self()},
    Reason = {file_exit, <<"original reason">>},
    receive {'DOWN', Ref, process, Target, Reason} -> ok
        after 5000 -> error(monitor_timeout) end,
    receive {'EXIT', Target, Reason} -> ok
        after 5000 -> error(link_timeout) end,
    undefined = process_info(Target),
    [0] = port_control(Port, $f, []),
    {ok, Bytes} = file:read_file(Path),
    [{trace, Target, exit, Reason}] = frames(Bytes, []),
    true = port_close(Port),
    receive {'EXIT', Port, normal} -> ok
        after 5000 -> error(port_close_timeout) end,
    {ok, Bytes} = file:read_file(Path),
    Owner ! {observed, self()}.
frames(<<>>, Acc) -> lists:reverse(Acc);
frames(<<0, Size:32, Event:Size/binary, Rest/binary>>, Acc) ->
    frames(Rest, [binary_to_term(Event) | Acc]).
"#;

#[test]
fn file_tracer_at_another_scheduler_home_receives_original_exit() {
    check_file_driver(
        EXIT_OWNER_FILE_DRIVER,
        &["file_exit=original_pid_reason_once"],
    );
}

const NAME_OWNER_FILE_DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
-export([install_names/2, name_frames/2]).
main([Path]) ->
    process_flag(scheduler, 1),
    Owner = self(),
    put(name_trace_owner, Owner),
    Installer = spawn_opt(?MODULE, install_names, [Owner, Path], [{scheduler, 2}]),
    receive {names_armed, Installer} -> ok
    after 5000 -> error(name_trace_enable_timeout)
    end,
    undefined = put(name_trace_body, once),
    true = register(file_trace_registered_owner, Owner),
    Owner = whereis(file_trace_registered_owner),
    ok = name_badarg(fun() -> register(file_trace_registered_owner, Owner) end),
    Owner = whereis(file_trace_registered_owner),
    true = unregister(file_trace_registered_owner),
    undefined = whereis(file_trace_registered_owner),
    ok = name_badarg(fun() -> unregister(file_trace_registered_owner) end),
    undefined = whereis(file_trace_registered_owner),
    once = get(name_trace_body),
    Owner = get(name_trace_owner),
    Owner = self(),
    Installer ! names_stop,
    receive {names_stopped, Installer} -> ok
    after 5000 -> error(name_trace_stop_timeout)
    end,
    io:format("file_cross_owner_names=register_unregister_once~n"),
    halt(0).
install_names(Owner, Path) ->
    2 = erlang:system_info(scheduler_id),
    Port = (dbg:trace_port(file, Path))(),
    1 = erlang:trace(Owner, true, [procs, {tracer, Port}]),
    Owner ! {names_armed, self()},
    receive names_stop -> ok after 5000 -> error(name_owner_timeout) end,
    1 = erlang:trace(Owner, false, [all]),
    [0] = port_control(Port, $f, []),
    {ok, Bytes} = file:read_file(Path),
    [{trace, Owner, register, file_trace_registered_owner},
     {trace, Owner, unregister, file_trace_registered_owner}] = name_frames(Bytes, []),
    true = port_close(Port),
    Owner ! {names_stopped, self()}.
name_badarg(Fun) ->
    try Fun() of Value -> error({expected_badarg, Value})
    catch error:badarg -> ok
    end.
name_frames(<<>>, Acc) -> lists:reverse(Acc);
name_frames(<<0, Size:32, Event:Size/binary, Rest/binary>>, Acc) ->
    name_frames(Rest, [binary_to_term(Event) | Acc]).
"#;

#[test]
fn file_tracer_at_another_scheduler_home_preserves_name_events() {
    check_file_driver(
        NAME_OWNER_FILE_DRIVER,
        &["file_cross_owner_names=register_unregister_once"],
    );
}
