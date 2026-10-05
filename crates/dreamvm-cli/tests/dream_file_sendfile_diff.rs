//! Public classic-socket `file:sendfile/2,5` differential against pinned OTP.
//!
//! DREAM represents classic inet sockets as resources rather than ports or
//! `{'$inet', Module, Handle}` tuples. OTP's `file.erl` wrapper dispatches only
//! those standard shapes, so the native classic-sendfile implementation must
//! be reached at the public wrapper boundary without changing the socket term.

mod support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell

main(_) ->
    Path = filename:join(
             "/tmp",
             "dream-file-sendfile-" ++ integer_to_list(erlang:unique_integer([positive]))),
    Content = <<"classic-sendfile-payload-0123456789">>,
    ok = file:write_file(Path, Content),
    run_case(Path, Content, whole),
    run_case(Path, Content, partial),
    run_case(Path, Content, bad_option),
    run_case(Path ++ ".missing", Content, missing),
    run_closed_before_case(Path),
    run_nonstream_case(Path),
    run_close_case(Path),
    ok = file:delete(Path),
    halt(0).

run_case(Path, Content, Mode) ->
    {Offset, Count, Expected} =
        case Mode of
            whole -> {0, 0, Content};
            partial -> {9, 12, binary:part(Content, 9, 12)};
            bad_option -> {0, 0, <<>>};
            missing -> {0, 0, <<>>}
        end,
    {ok, Listener} = gen_tcp:listen(
                       0, [binary, {active, false}, {ip, {127,0,0,1}},
                           {reuseaddr, true}]),
    {ok, Port} = inet:port(Listener),
    Parent = self(),
    spawn(fun() ->
        {ok, Client} = gen_tcp:connect(
                         {127,0,0,1}, Port, [binary, {active, false}], 5000),
        Received = recv_all(Client, byte_size(Expected), <<>>),
        ok = gen_tcp:close(Client),
        Parent ! {received, Mode, Received}
    end),
    {ok, Socket} = gen_tcp:accept(Listener, 5000),
    StatKeys = [send_oct, send_cnt, send_max, send_avg],
    {ok, BeforeStats} = inet:getstat(Socket, StatKeys),
    Result =
        try
            case Mode of
                whole -> file:sendfile(Path, Socket);
                partial ->
                    {ok, Fd} = file:open(Path, [read, raw, binary]),
                    R = file:sendfile(Fd, Socket, Offset, Count,
                                      [{chunk_size, 4}]),
                    ok = file:close(Fd),
                    R;
                bad_option ->
                    {ok, Fd} = file:open(Path, [read, raw, binary]),
                    R = file:sendfile(Fd, Socket, Offset, Count,
                                      [{chunk_size, invalid}]),
                    ok = file:close(Fd),
                    R;
                missing ->
                    file:sendfile(Path, Socket)
            end
        catch
            error:{case_clause, _} -> case_clause;
            Class:Reason -> {Class, Reason}
        end,
    {ok, AfterStats} = inet:getstat(Socket, StatKeys),
    case Mode of
        whole ->
            %% inet_drv native sendfile bypasses inet_output_count.
            io:format("file_sendfile_stats|~0p~n",
                      [{BeforeStats, AfterStats}]);
        _ -> ok
    end,
    ok = gen_tcp:close(Socket),
    ok = gen_tcp:close(Listener),
    Received = receive
        {received, Mode, Bytes} -> Bytes
    after 5000 -> timeout
    end,
    io:format("file_sendfile_~p|~0p|~0p~n",
              [Mode, Result,
               {Received =:= Expected,
                case Received of timeout -> timeout; _ -> byte_size(Received) end}]).

%% A closed classic port is still a typed socket operand. With valid raw
%% file arguments, prim_inet:sendfile sees port_info(...,connected)=undefined
%% and returns einval before admitting a transfer.
run_closed_before_case(Path) ->
    {ok, Listener} = gen_tcp:listen(
                       0, [binary, {active, false}, {ip, {127,0,0,1}},
                           {reuseaddr, true}]),
    {ok, Port} = inet:port(Listener),
    {ok, Client} = gen_tcp:connect(
                     {127,0,0,1}, Port, [binary, {active, false}], 5000),
    {ok, Peer} = gen_tcp:accept(Listener, 5000),
    {ok, Fd} = file:open(Path, [read, raw, binary]),
    ok = gen_tcp:close(Client),
    Result = file:sendfile(Fd, Client, 0, 1, [{chunk_size, 4}]),
    ok = file:close(Fd),
    ok = gen_tcp:close(Peer),
    ok = gen_tcp:close(Listener),
    io:format("file_sendfile_closed_before|~0p~n", [Result]).

%% Standard classic handles retain their driver-specific refusal shape.
%% All calls use one valid caller-owned raw file and identical valid options.
run_nonstream_case(Path) ->
    {ok, Fd} = file:open(Path, [read, raw, binary]),
    {ok, Listener} = gen_tcp:listen(
                       0, [binary, {active, false}, {ip, {127,0,0,1}}]),
    ListenerLive = file:sendfile(Fd, Listener, 0, 1, [{chunk_size, 4}]),
    ListenerInvalidRange = file:sendfile(Fd, Listener, -1, 1, [{chunk_size, 4}]),
    ok = gen_tcp:close(Listener),
    ListenerClosed = file:sendfile(Fd, Listener, 0, 1, [{chunk_size, 4}]),
    {ok, Udp} = gen_udp:open(
                  0, [binary, {active, false}, {ip, {127,0,0,1}}]),
    UdpLive = file:sendfile(Fd, Udp, 0, 1, [{chunk_size, 4}]),
    UdpInvalidRange = file:sendfile(Fd, Udp, -1, 1, [{chunk_size, 4}]),
    ok = gen_udp:close(Udp),
    UdpClosed = file:sendfile(Fd, Udp, 0, 1, [{chunk_size, 4}]),
    ok = file:close(Fd),
    io:format("file_sendfile_nonstream|~0p~n",
              [{ListenerLive, ListenerClosed, UdpLive, UdpClosed,
                ListenerInvalidRange, UdpInvalidRange}]).

%% The writer opens both handles itself, preserving raw-file and socket
%% controller identity. Tiny buffers and a peer which stops after one prefix
%% keep the native transfer incomplete until a separate local process closes it.
run_close_case(Path) ->
    Big = binary:copy(<<7>>, 1024 * 1024),
    ok = file:write_file(Path, Big),
    {ok, Listener} = gen_tcp:listen(
                       0, [binary, {active, false}, {ip, {127,0,0,1}},
                           {reuseaddr, true}, {recbuf, 4096}]),
    {ok, Port} = inet:port(Listener),
    Parent = self(),
    {Writer, Monitor} = spawn_monitor(fun() ->
        %% prim_inet:sendfile_1 receives the linked port EXIT on local close.
        process_flag(trap_exit, true),
        {ok, Client} = gen_tcp:connect(
                         {127,0,0,1}, Port,
                         [binary, {active, false}, {sndbuf, 4096}], 5000),
        {ok, Fd} = file:open(Path, [read, raw, binary]),
        Parent ! {writer_ready, self(), Client},
        Result = file:sendfile(Fd, Client, 0, byte_size(Big), []),
        ClosedFile = file:close(Fd),
        Parent ! {writer_finished, self(), Result, ClosedFile}
    end),
    {ok, Peer} = gen_tcp:accept(Listener, 5000),
    Client = receive
        {writer_ready, Writer, WriterSocket} -> WriterSocket
    after 5000 -> error(writer_not_ready)
    end,
    {ok, Prefix} = gen_tcp:recv(Peer, 1024, 5000),
    true = Prefix =:= binary:copy(<<7>>, 1024),
    %% No timeout, sleep, or peer close substitutes for local close admission.
    receive
        {writer_finished, Writer, EarlyResult, _} ->
            error({transfer_completed_before_close, EarlyResult})
    after 0 -> ok
    end,
    Closer = spawn(fun() ->
        ok = gen_tcp:close(Client),
        Parent ! {client_closed, self()}
    end),
    receive {client_closed, Closer} -> ok
    after 5000 -> error(client_close_timeout)
    end,
    {Result, ClosedFile} = receive
        {writer_finished, Writer, R, F} -> {R, F}
    after 5000 -> error(writer_not_woken_by_close)
    end,
    Exit = receive {'DOWN', Monitor, process, Writer, Reason} -> Reason
    after 5000 -> error(writer_not_retired)
    end,
    ok = gen_tcp:close(Peer),
    ok = gen_tcp:close(Listener),
    io:format("file_sendfile_local_close|~0p~n",
              [{Result, ClosedFile, Exit}]).

recv_all(_Socket, Want, Acc) when byte_size(Acc) >= Want -> Acc;
recv_all(Socket, Want, Acc) ->
    case gen_tcp:recv(Socket, Want - byte_size(Acc), 5000) of
        {ok, Data} -> recv_all(Socket, Want, <<Acc/binary, Data/binary>>);
        {error, _} -> Acc
    end.
"#;

#[test]
fn classic_file_sendfile_wrappers_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("file-sendfile-parity", ".escript", PROBE);
    let otp_out = run_otp_escript(&otp_root, &script, &[]);
    let dream_out = run_dream_escript(&otp_root, &script, &[]);
    let otp = result_lines(&otp_out);
    let dream = result_lines(&dream_out);

    assert_eq!(
        otp,
        vec![
            "file_sendfile_stats|{[{send_oct,0},{send_cnt,0},{send_max,0},{send_avg,0}],[{send_oct,0},{send_cnt,0},{send_max,0},{send_avg,0}]}",
            "file_sendfile_whole|{ok,35}|{true,35}",
            "file_sendfile_partial|{ok,12}|{true,12}",
            "file_sendfile_bad_option|{error,badarg}|{true,0}",
            "file_sendfile_missing|{error,enoent}|{true,0}",
            "file_sendfile_closed_before|{error,einval}",
            "file_sendfile_nonstream|{{error,enotconn},{error,einval},{error,exbadport},{error,einval},{error,einval},{error,einval}}",
            "file_sendfile_local_close|{{error,closed},ok,normal}",
        ],
        "sanity: pinned OTP classic file sendfile baseline changed:\n{otp:#?}"
    );
    assert_result_lines_match(
        &dream,
        &otp,
        &dream_out,
        "DREAM public classic-socket file:sendfile behavior diverged from pinned OTP",
    );
}
