//! Differential coverage for modern-socket per-class operation queues.
//!
//! OTP's Unix esock backend permits one current reader, writer, and acceptor
//! per socket. Once an operation would block and returns `select`, another
//! process attempting the same class is queued without touching the descriptor.
//! Completion, cancellation, or death of the current requestor promotes exactly
//! one FIFO successor. This probe drives those public observables against the
//! `mise.toml`-pinned OTP 29.0.5 rather than inferring parity from internal
//! readiness-task structure.

mod support;

use std::path::Path;
use std::process::Command;

use support::{TempFile, dream_bin, executable_tempfile, otp_root, tool_bin};

const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell +S 2:2
main(_) ->
    p("reader_fifo", fun reader_fifo/0),
    p("reader_cancel", fun reader_cancel/0),
    p("reader_exit", fun reader_exit/0),
    p("acceptor_fifo", fun acceptor_fifo/0),
    p("acceptor_cancel", fun acceptor_cancel/0),
    p("writer_fifo", fun writer_fifo/0),
    p("close_abort", fun close_abort/0),
    p("controller_exit", fun controller_exit/0),
    halt(0).

p(Tag, F) ->
    Result = try F() catch Class:Reason:_ -> {caught, Class, Reason} end,
    io:format("~s|~0p~n", [Tag, Result]).

pair() ->
    {ok, L} = socket:open(inet, stream, tcp),
    ok = socket:bind(L, #{family => inet, addr => loopback, port => 0}),
    ok = socket:listen(L),
    {ok, #{port := Port}} = socket:sockname(L),
    {ok, C} = socket:open(inet, stream, tcp),
    ok = socket:connect(C, #{family => inet, addr => loopback, port => Port}),
    {ok, A} = socket:accept(L, 2000),
    ok = socket:close(L),
    {A, C}.

spawn_on(Scheduler, Fun) ->
    spawn_opt(Fun, [{scheduler, Scheduler}]).

await_armed(Id) ->
    receive
        {armed, Id, Pid, Info, Scheduler} -> {Pid, Info, Scheduler}
    after 3000 -> error({arm_timeout, Id})
    end.

await_selected(Id) ->
    receive
        {selected, Id, Pid} -> Pid
    after 3000 -> error({select_timeout, Id})
    end.

early_selected(Id) ->
    receive
        {selected, Id, Pid} -> {true, Pid}
    after 100 -> {false, undefined}
    end.

recv_worker(Socket, Id, Parent) ->
    Result = socket:recv(Socket, 1, [], nowait),
    {select, Info = {select_info, recv, Handle}} = Result,
    Parent ! {armed, Id, self(), Info, erlang:system_info(scheduler_id)},
    receive
        {cancel, Id} ->
            Parent ! {cancelled, Id, self(), socket:cancel(Socket, Info)},
            exit(normal);
        {'$socket', Socket, select, Handle} -> Parent ! {selected, Id, self()};
        {'$socket', Socket, abort, {Handle, Why}} ->
            Parent ! {aborted, Id, self(), Why}, exit(normal)
    end,
    receive
        {continue, Id} ->
            Parent ! {done, Id, self(), socket:recv(Socket, 1, [], Handle)}
    end.

reader_fifo() ->
    {A, C} = pair(),
    Parent = self(),
    R1 = spawn_on(1, fun() -> recv_worker(A, 1, Parent) end),
    {R1, _, _} = await_armed(1),
    R2 = spawn_on(2, fun() -> recv_worker(A, 2, Parent) end),
    {R2, _, _} = await_armed(2),
    #{num_readers := Armed} = socket:info(A),
    ok = socket:send(C, <<"a">>),
    R1 = await_selected(1),
    {Early, EarlyPid} = early_selected(2),
    R1 ! {continue, 1},
    D1 = receive {done, 1, R1, X1} -> X1 after 3000 -> timeout end,
    ok = socket:send(C, <<"b">>),
    case Early of false -> R2 = await_selected(2); true -> R2 = EarlyPid end,
    R2 ! {continue, 2},
    D2 = receive {done, 2, R2, X2} -> X2 after 3000 -> timeout end,
    #{num_readers := Final} = socket:info(A),
    ok = socket:close(A), ok = socket:close(C),
    {Armed, Early, D1, D2, Final}.

reader_cancel() ->
    {A, C} = pair(),
    Parent = self(),
    R1 = spawn_on(1, fun() -> recv_worker(A, 1, Parent) end),
    {R1, Info1, _} = await_armed(1),
    R2 = spawn_on(2, fun() -> recv_worker(A, 2, Parent) end),
    {R2, _, _} = await_armed(2),
    R1 ! {cancel, 1},
    Cancel = receive {cancelled, 1, R1, C0} -> C0 after 3000 -> timeout end,
    #{num_readers := AfterCancel} = socket:info(A),
    ok = socket:send(C, <<"x">>),
    R2 = await_selected(2),
    R2 ! {continue, 2},
    Done = receive {done, 2, R2, X} -> X after 3000 -> timeout end,
    Stale = receive {'$socket', A, _, _} -> true after 0 -> false end,
    ok = socket:close(A), ok = socket:close(C),
    {is_reference(element(3, Info1)), Cancel, AfterCancel, Done, Stale}.

reader_exit() ->
    {A, C} = pair(),
    Parent = self(),
    {R1, M1} = spawn_monitor(fun() -> recv_worker(A, 1, Parent) end),
    {R1, _, _} = await_armed(1),
    R2 = spawn_on(2, fun() -> recv_worker(A, 2, Parent) end),
    {R2, _, _} = await_armed(2),
    exit(R1, kill),
    receive {'DOWN', M1, process, R1, killed} -> ok after 3000 -> error(no_down) end,
    timer:sleep(20),
    #{num_readers := AfterExit} = socket:info(A),
    ok = socket:send(C, <<"z">>),
    R2 = await_selected(2),
    R2 ! {continue, 2},
    Done = receive {done, 2, R2, X} -> X after 3000 -> timeout end,
    ok = socket:close(A), ok = socket:close(C),
    {AfterExit, Done}.

listener() ->
    {ok, L} = socket:open(inet, stream, tcp),
    ok = socket:bind(L, #{family => inet, addr => loopback, port => 0}),
    ok = socket:listen(L),
    {ok, #{port := Port}} = socket:sockname(L),
    {L, #{family => inet, addr => loopback, port => Port}}.

connect(Address) ->
    {ok, C} = socket:open(inet, stream, tcp),
    ok = socket:connect(C, Address),
    C.

accept_worker(L, Id, Parent) ->
    {select, Info = {select_info, accept, Handle}} = socket:accept(L, nowait),
    Parent ! {armed, Id, self(), Info, erlang:system_info(scheduler_id)},
    receive
        {cancel, Id} ->
            Parent ! {cancelled, Id, self(), socket:cancel(L, Info)},
            exit(normal);
        {'$socket', L, select, Handle} -> Parent ! {selected, Id, self()};
        {'$socket', L, abort, {Handle, Why}} ->
            Parent ! {aborted, Id, self(), Why}, exit(normal)
    end,
    receive
        {continue, Id} -> Parent ! {accepted, Id, self(), socket:accept(L, Handle)}
    end.

acceptor_fifo() ->
    {L, Address} = listener(),
    Parent = self(),
    A1 = spawn_on(1, fun() -> accept_worker(L, 1, Parent) end),
    {A1, _, _} = await_armed(1),
    A2 = spawn_on(2, fun() -> accept_worker(L, 2, Parent) end),
    {A2, _, _} = await_armed(2),
    #{num_acceptors := Armed} = socket:info(L),
    C1 = connect(Address),
    A1 = await_selected(1),
    {Early, EarlyPid} = early_selected(2),
    A1 ! {continue, 1},
    {ok, Srv1} = receive {accepted, 1, A1, X1} -> X1 after 3000 -> timeout end,
    C2 = connect(Address),
    case Early of false -> A2 = await_selected(2); true -> A2 = EarlyPid end,
    A2 ! {continue, 2},
    {ok, Srv2} = receive {accepted, 2, A2, X2} -> X2 after 3000 -> timeout end,
    #{num_acceptors := Final} = socket:info(L),
    lists:foreach(fun socket:close/1, [Srv1, Srv2, C1, C2, L]),
    {Armed, Early, Final}.

acceptor_cancel() ->
    {L, Address} = listener(),
    Parent = self(),
    A1 = spawn_on(1, fun() -> accept_worker(L, 1, Parent) end),
    {A1, _, _} = await_armed(1),
    A2 = spawn_on(2, fun() -> accept_worker(L, 2, Parent) end),
    {A2, _, _} = await_armed(2),
    A1 ! {cancel, 1},
    Cancel = receive {cancelled, 1, A1, C0} -> C0 after 3000 -> timeout end,
    #{num_acceptors := AfterCancel} = socket:info(L),
    C = connect(Address),
    A2 = await_selected(2),
    A2 ! {continue, 2},
    {ok, Srv} = receive {accepted, 2, A2, X} -> X after 3000 -> timeout end,
    lists:foreach(fun socket:close/1, [Srv, C, L]),
    {Cancel, AfterCancel}.

send_worker(Socket, Data, Id, Parent) ->
    {Info, Handle, Rest} =
        case socket:send(Socket, Data, [], nowait) of
            {select, {I = {select_info, {send, _}, H}, R}} -> {I, H, R};
            {select, I = {select_info, {send, _}, H}} -> {I, H, Data}
        end,
    Parent ! {armed_send, Id, self(), Info, Rest,
              erlang:system_info(scheduler_id)},
    receive
        {'$socket', Socket, select, Handle} -> Parent ! {selected_send, Id, self()};
        {'$socket', Socket, abort, {Handle, Why}} ->
            Parent ! {aborted_send, Id, self(), Why}, exit(normal)
    end,
    receive
        {continue_send, Id} ->
            Parent ! {done_send, Id, self(), continue_send(Socket, Rest, Info)}
    end.

continue_send(Socket, Data, Info) ->
    case socket:send(Socket, Data, Info, nowait) of
        ok -> ok;
        {select, {NextInfo = {select_info, {send, _}, Handle}, Rest}} ->
            receive {'$socket', Socket, select, Handle} -> ok end,
            continue_send(Socket, Rest, NextInfo);
        {select, NextInfo = {select_info, {send, _}, Handle}} ->
            receive {'$socket', Socket, select, Handle} -> ok end,
            continue_send(Socket, Data, NextInfo);
        Error -> Error
    end.

drain_exact(_Socket, Need, Acc) when byte_size(Acc) >= Need -> Acc;
drain_exact(Socket, Need, Acc) ->
    case socket:recv(Socket, 0, 5000) of
        {ok, Bin} -> drain_exact(Socket, Need, <<Acc/binary, Bin/binary>>);
        Error -> {drain_error, Error, byte_size(Acc)}
    end.

writer_fifo() ->
    {A, C} = pair(),
    ok = socket:setopt(C, socket, sndbuf, 4096),
    Parent = self(),
    Data1 = binary:copy(<<"A">>, 512 * 1024),
    Data2 = binary:copy(<<"B">>, 128 * 1024),
    W1 = spawn_on(1, fun() -> send_worker(C, Data1, 1, Parent) end),
    receive {armed_send, 1, W1, _, _, _} -> ok
    after 5000 -> error(writer1_not_blocked) end,
    W2 = spawn_on(2, fun() -> send_worker(C, Data2, 2, Parent) end),
    receive {armed_send, 2, W2, _, _, _} -> ok
    after 5000 -> error(writer2_not_queued) end,
    #{num_writers := Armed} = socket:info(C),
    Drainer = spawn(fun() ->
        Parent ! {drained, drain_exact(A, byte_size(Data1) + byte_size(Data2), <<>>)}
    end),
    receive {selected_send, 1, W1} -> ok after 5000 -> error(writer1_not_selected) end,
    {Early, EarlyPid} = receive
        {selected_send, 2, W2} -> {true, W2}
    after 100 -> {false, undefined}
    end,
    W1 ! {continue_send, 1},
    D1 = receive {done_send, 1, W1, X1} -> X1 after 15000 -> timeout end,
    Selected2 = case Early of
        false -> receive {selected_send, 2, W2} -> true after 5000 -> false end;
        true -> W2 = EarlyPid, true
    end,
    case Selected2 of true -> W2 ! {continue_send, 2}; false -> ok end,
    D2 = case Selected2 of
        true -> receive {done_send, 2, W2, X2} -> X2 after 15000 -> timeout end;
        false -> not_selected
    end,
    Received = receive {drained, Bin} -> Bin after 15000 -> timeout end,
    exit(Drainer, kill),
    Ordered = is_binary(Received) andalso Received =:= <<Data1/binary, Data2/binary>>,
    #{num_writers := Final} = socket:info(C),
    ok = socket:close(A), ok = socket:close(C),
    {Armed, Early, D1, Selected2, D2, Ordered, Final}.

close_abort() ->
    {A, C} = pair(),
    Parent = self(),
    R1 = spawn_on(1, fun() -> recv_worker(A, 1, Parent) end),
    {R1, _, _} = await_armed(1),
    R2 = spawn_on(2, fun() -> recv_worker(A, 2, Parent) end),
    {R2, _, _} = await_armed(2),
    ok = socket:close(A),
    B1 = receive {aborted, 1, R1, Why1} -> Why1 after 3000 -> timeout end,
    B2 = receive {aborted, 2, R2, Why2} -> Why2 after 3000 -> timeout end,
    ok = socket:close(C),
    {B1, B2}.

controller_exit() ->
    Parent = self(),
    {Controller, Monitor} = spawn_monitor(fun() ->
        {A, C} = pair(),
        Parent ! {controlled_pair, self(), A, C},
        receive stop -> ok end
    end),
    {A, _C} = receive
        {controlled_pair, Controller, A0, C0} -> {A0, C0}
    after 3000 -> error(controller_pair_timeout)
    end,
    R1 = spawn_on(1, fun() -> recv_worker(A, 1, Parent) end),
    {R1, _, _} = await_armed(1),
    R2 = spawn_on(2, fun() -> recv_worker(A, 2, Parent) end),
    {R2, _, _} = await_armed(2),
    Controller ! stop,
    receive {'DOWN', Monitor, process, Controller, normal} -> ok
    after 3000 -> error(controller_down_timeout)
    end,
    B1 = receive {aborted, 1, R1, Why1} -> Why1 after 3000 -> timeout end,
    B2 = receive {aborted, 2, R2, Why2} -> Why2 after 3000 -> timeout end,
    {B1, B2}.
"#;

fn write_driver() -> TempFile {
    executable_tempfile("socket-operation-queue", ".escript", DRIVER)
}

fn run_driver(bin: &Path, prefix_args: &[&str], script: &Path, otp: &Path) -> Vec<String> {
    let out = Command::new(bin)
        .args(prefix_args)
        .arg(script)
        .env("DREAM_OTP_ROOT", otp)
        .env("RUST_LOG", "off")
        .env("LANG", "C.UTF-8")
        .output()
        .expect("spawn socket operation-queue driver");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|line| line.split_once('|').is_some())
        .map(str::to_owned)
        .collect()
}

#[test]
fn dream_socket_operation_queues_match_otp() {
    let Some(otp) = otp_root() else {
        return;
    };
    let script = write_driver();
    let otp_lines = run_driver(&tool_bin(&otp, "escript"), &[], &script, &otp);
    assert_eq!(
        otp_lines.len(),
        8,
        "sanity: OTP operation-queue driver did not complete:\n{}",
        otp_lines.join("\n")
    );
    assert!(
        otp_lines.iter().all(|line| !line.contains("caught")),
        "sanity: OTP operation-queue probe raised:\n{}",
        otp_lines.join("\n")
    );

    let dream_lines = run_driver(&dream_bin(), &["escript"], &script, &otp);
    assert_eq!(dream_lines.len(), 8, "DREAM queue probe did not complete");
    assert_eq!(
        &dream_lines[..7],
        &otp_lines[..7],
        "DREAM per-socket reader/writer/acceptor queues diverged from OTP 29.0.5"
    );
    // OTP's controller-down callback races the already-selected head: native
    // runs expose either a silent current plus a closed queued follower, or
    // closed for both. Both are leak-free terminal outcomes; require DREAM to
    // stay inside that observed native set without pinning a race winner.
    let controller_outcomes = [
        "controller_exit|{timeout,closed}",
        "controller_exit|{closed,closed}",
    ];
    assert!(controller_outcomes.contains(&otp_lines[7].as_str()));
    assert!(controller_outcomes.contains(&dream_lines[7].as_str()));
}
