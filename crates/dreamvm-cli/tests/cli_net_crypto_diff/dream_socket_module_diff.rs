//! Differential probe for the modern `socket` module (the native-host socket
//! API, distinct from `gen_tcp`/`inet`) and the `gen_tcp {inet_backend, socket}`
//! option, against the pinned OTP.
//!
//! ## What this guards
//!
//! OTP 29 ships `esock` (the modern `socket`/`net` NIF surface) enabled by
//! default, so `socket:open/bind/connect/listen/accept/send/recv/...` must work
//! faithfully in DREAM. DREAM does NOT implement the C
//! `erl_nif` ABI (ADR 0025); instead it provides a native Rust host for the
//! `prim_socket` public API in `dreamvm-bif-io::net::socket_nif`.
//!
//! `socket.erl` calls the `prim_socket` public functions cross-module
//! (`call_ext`), which the merged BIF table dispatches; those functions locally
//! call `nif_*` (a local call bypasses BIF dispatch). So DREAM intercepts the
//! public API and the raw Erlang `socket.beam`/`prim_socket.beam` bytecode drives
//! the rest. Stream and datagram send, receive, connect, and accept operations
//! use nonblocking readiness notifications and never block a scheduler thread.
//!
//! These tests compare real `socket:*` calls on DREAM with the pinned OTP. The
//! suite also covers a `gen_tcp {inet_backend, socket}` round-trip through
//! the loaded OTP backend wrappers and their native socket operations.

#[allow(unused_imports)]
use crate::support;

use support::{TempFile, executable_tempfile};

use std::path::Path;
use std::process::Command;
use std::time::Duration;

/// A loopback `socket:*` TCP round-trip with accepted-child receive-buffer
/// inheritance. The kernel completes the handshake into the listen backlog,
/// so `connect` succeeds before `accept` is called (single-process is fine).
const TCP_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    R = try
        {ok, L} = socket:open(inet, stream, tcp),
        ok = socket:setopt(L, {otp, rcvbuf}, {2, 4096}),
        ok = socket:bind(L, #{family => inet, addr => {127,0,0,1}, port => 0}),
        ok = socket:listen(L),
        {ok, #{port := Port}} = socket:sockname(L),
        {ok, C} = socket:open(inet, stream, tcp),
        ok = socket:connect(C, #{family => inet, addr => {127,0,0,1}, port => Port}),
        {ok, A} = socket:accept(L),
        Inherited = socket:getopt(A, {otp, rcvbuf}),
        ok = socket:send(C, <<"hello-esock">>),
        {ok, Bin} = socket:recv(A, 0),
        ok = socket:close(A), ok = socket:close(C), ok = socket:close(L),
        {Bin, Inherited}
    catch Cl:E -> {caught, Cl, E} end,
    io:format("tcp_roundtrip=~p~n", [R]),
    halt(0).
"#;

/// Modern Unix-domain stream lifecycle, pathname and Linux abstract addresses,
/// metadata/options, ordinary I/O, and sendfile under forced Unix-socket
/// backpressure, including continuation, byte integrity, and cancellation.
/// Fixed names are safe because each VM unlinks the pathname before and after
/// its sequential run.
const LOCAL_STREAM_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Path = <<"/tmp/dream-modern-local-stream.sock">>,
    _ = file:delete(Path),
    _ = file:delete([945]),
    Source = <<"/tmp/dream-modern-local-sendfile.dat">>,
    Payload = <<"modern-local-sendfile">>,
    ok = file:write_file(Source, Payload),

    BadProtocol = socket:open(local, stream, tcp),
    BindResult =
        fun(Addr) ->
            {ok, S} = socket:open(local, stream, default),
            Result = try socket:bind(S, Addr)
                     catch Class:Reason -> {raised, Class, Reason}
                     end,
            ok = socket:close(S),
            Result
        end,
    MissingPathMap = #{family => local},
    ExtraKeyMap = #{family => local, path => <<"unused">>, extra => true},
    MissingPath =
        BindResult(MissingPathMap) =:=
            {error, {invalid, {sockaddr, path, MissingPathMap}}},
    ExtraKey =
        BindResult(ExtraKeyMap) =:=
            {error, {invalid, {sockaddr, {keys, [extra]}, ExtraKeyMap}}},
    BadPathMap = #{family => local, path => not_a_path},
    BadPath = BindResult(BadPathMap) =:=
                  {error, {invalid, {sockaddr, path, BadPathMap}}},
    TooManyListMap = #{family => local, path => lists:duplicate(256, $a)},
    TooManyList = BindResult(TooManyListMap) =:=
                      {error, {invalid, {sockaddr, path, TooManyListMap}}},
    TooManyBinaryMap =
        #{family => local, path => binary:copy(<<$a>>, 256)},
    TooManyBinary = BindResult(TooManyBinaryMap) =:=
                        {error, {invalid, {sockaddr, path, TooManyBinaryMap}}},
    ImproperMap = #{family => local, path => [945 | bad_tail]},
    Improper = BindResult(ImproperMap) =:=
                   {error, {invalid, {sockaddr, path, ImproperMap}}},
    BadUnicode = BindResult(#{family => local, path => [16#D800]}),
    PositiveBig = 1 bsl 100,
    NegativeBig = -PositiveBig,
    PositiveBigPath = [PositiveBig],
    NegativeBigPath = [NegativeBig],
    PositiveBigUnicode =
        BindResult(#{family => local, path => PositiveBigPath}) =:=
            {error, {invalid, {path, PositiveBigPath}}},
    NegativeBigUnicode =
        BindResult(#{family => local, path => NegativeBigPath}) =:=
            {error, {invalid, {path, NegativeBigPath}}},
    BadElement = BindResult(#{family => local, path => [bad_element]}),
    UnicodeBind = BindResult(#{family => local, path => [945]}),
    _ = file:delete([945]),
    DeepPath = lists:foldl(fun(_, Acc) -> [Acc] end, [945], lists:seq(1, 4096)),
    DeepBind = BindResult(#{family => local, path => DeepPath}),
    _ = file:delete([945]),
    AddressValidation =
        {MissingPath,
         ExtraKey,
         BadPath,
         TooManyList,
         TooManyBinary,
         Improper,
         case BadUnicode of {error, {invalid, {path, _}}} -> true; _ -> false end,
         PositiveBigUnicode,
         NegativeBigUnicode,
         BadElement,
         UnicodeBind,
         DeepBind},
    {ok, MissingSocket} = socket:open(local, stream, default),
    Missing = socket:connect(
                MissingSocket,
                #{family => local, path => <<"/tmp/dream-local-missing">>}),
    ok = socket:close(MissingSocket),

    CounterBefore = maps:get(counters, socket:info()),
    {ok, CounterSocket} = socket:open(local, stream, default),
    CounterDuring = maps:get(counters, socket:info()),
    ok = socket:close(CounterSocket),
    CounterAfter = maps:get(counters, socket:info()),
    CounterDelta =
        {{maps:get(num_dlocal, CounterDuring) -
              maps:get(num_dlocal, CounterBefore),
          maps:get(num_dinet6, CounterDuring) -
              maps:get(num_dinet6, CounterBefore)},
         {maps:get(num_dlocal, CounterAfter) -
              maps:get(num_dlocal, CounterBefore),
          maps:get(num_dinet6, CounterAfter) -
              maps:get(num_dinet6, CounterBefore)}},

    {ok, L} = socket:open(local, stream, default),
    OpenInfo = socket:info(L),
    ok = socket:bind(L, #{family => local, path => Path}),
    {ok, #{family := local, path := Path}} = socket:sockname(L),
    ok = socket:listen(L),
    {select, AcceptInfo} = socket:accept(L, nowait),
    AcceptCancel = socket:cancel(L, AcceptInfo),
    AcceptMailbox = receive _ -> dirty after 0 -> clean end,
    {ok, C} = socket:open(local, stream, default),
    ok = socket:connect(C, #{family => local, path => binary_to_list(Path)}),
    {ok, A} = socket:accept(L),
    PathOf = fun({ok, #{family := local, path := P}}) -> P end,
    Names =
        {PathOf(socket:sockname(C)), PathOf(socket:peername(C)),
         PathOf(socket:sockname(A)), PathOf(socket:peername(A))},
    {select, RecvInfo} = socket:recv(A, 4, [], nowait),
    RecvCancel = socket:cancel(A, RecvInfo),
    RecvMailbox = receive _ -> dirty after 0 -> clean end,
    ok = socket:send(C, <<"ping">>),
    {ok, <<"ping">>} = socket:recv(A, 4),
    ok = socket:setopt(C, socket, rcvbuf, 8192),
    {ok, RcvBuf} = socket:getopt(C, socket, rcvbuf),
    Meta =
        {socket:getopt(C, otp, domain),
         socket:getopt(C, socket, type),
         socket:getopt(C, socket, protocol),
         {maps:get(domain, OpenInfo), maps:get(type, OpenInfo),
          maps:get(protocol, OpenInfo)},
         is_integer(RcvBuf) andalso RcvBuf >= 8192},
    {ok, Fd} = file:open(Source, [read, raw, binary]),
    SendfileNowait = socket:sendfile(C, Fd, 0, 0, nowait),
    ok = file:close(Fd),
    {ok, Payload} = socket:recv(A, byte_size(Payload)),
    {ok, Fd2} = file:open(Source, [read, raw, binary]),
    SendfileSync = socket:sendfile(C, Fd2, 0, 0, 5000),
    ok = file:close(Fd2),
    {ok, Payload} = socket:recv(A, byte_size(Payload)),
    BackpressureSendfile = sendfile_backpressure_case(),
    ok = socket:shutdown(C, write),
    Eof = socket:recv(A, 1),
    ok = socket:close(A), ok = socket:close(C), ok = socket:close(L),

    Abstract =
        case os:type() of
            {unix, linux} -> abstract_case();
            _ -> unsupported
        end,
    io:format("local_stream=~0p~n",
              [{socket:is_supported(local),
                {BadProtocol, AddressValidation, Missing},
                CounterDelta,
                {AcceptCancel, AcceptMailbox, RecvCancel, RecvMailbox},
                Names, Meta,
                {SendfileNowait, SendfileSync, BackpressureSendfile}, Eof,
                Abstract}]),
    _ = file:delete(Path), _ = file:delete(Source), _ = file:delete([945]),
    halt(0).

abstract_case() ->
    Name = <<0, "dream-modern-local-abstract">>,
    Addr = #{family => local, path => Name},
    {ok, L} = socket:open(local, stream, default),
    ok = socket:bind(L, Addr), ok = socket:listen(L),
    {ok, C} = socket:open(local, stream, default),
    ok = socket:connect(C, Addr),
    {ok, A} = socket:accept(L),
    ok = socket:send(C, <<"a">>),
    {ok, <<"a">>} = socket:recv(A, 1),
    {ok, #{family := local, path := ListenerPath}} = socket:sockname(L),
    {ok, #{family := local, path := ClientPeerPath}} = socket:peername(C),
    ok = socket:close(A), ok = socket:close(C), ok = socket:close(L),
    RawName = <<0, 255>>,
    {ok, Raw} = socket:open(local, stream, default),
    ok = socket:bind(Raw, #{family => local, path => RawName}),
    {ok, #{family := local, path := RawPath}} = socket:sockname(Raw),
    ok = socket:close(Raw),
    {ListenerPath, ClientPeerPath, RawPath}.

sendfile_backpressure_case() ->
    Path = <<"/tmp/dream-modern-local-sendfile-backpressure.sock">>,
    Source = <<"/tmp/dream-modern-local-sendfile-backpressure.dat">>,
    _ = file:delete(Path), _ = file:delete(Source),
    Pattern = list_to_binary(lists:seq(0, 255)),
    Payload = binary:copy(Pattern, 8192),
    Size = byte_size(Payload),
    ok = file:write_file(Source, Payload),
    {ok, L} = socket:open(local, stream, default),
    ok = socket:bind(L, #{family => local, path => Path}),
    ok = socket:listen(L),
    {ok, C} = socket:open(local, stream, default),
    ok = socket:setopt(C, socket, sndbuf, 4096),
    ok = socket:connect(C, #{family => local, path => Path}),
    {ok, A} = socket:accept(L),
    ok = socket:setopt(A, socket, rcvbuf, 4096),

    {ok, Fd} = file:open(Source, [read, raw, binary]),
    First = socket:sendfile(C, Fd, 0, Size, nowait),
    ok = file:close(Fd),
    Parent = self(),
    spawn(fun() -> Parent ! {drained, recv_exact(A, Size, [])} end),
    {FirstSelected, Total, SelectCount} =
        continue_sendfile(C, First, 0, Size, 0, 0),
    Integrity =
        receive
            {drained, Received} -> Received =:= Payload
        after 10000 -> timeout
        end,

    {ok, CancelFd} = file:open(Source, [read, raw, binary]),
    CancelStart = socket:sendfile(C, CancelFd, 0, Size, nowait),
    ok = file:close(CancelFd),
    {CancelSelected, CancelResult} =
        case CancelStart of
            {select, {SelectInfo, _Bytes}} ->
                {true, socket:cancel(C, SelectInfo)};
            {select, SelectInfo} ->
                {true, socket:cancel(C, SelectInfo)};
            Other ->
                {false, Other}
        end,
    CancelMailbox = receive _ -> dirty after 0 -> clean end,
    ok = socket:close(A), ok = socket:close(C), ok = socket:close(L),
    _ = file:delete(Path), _ = file:delete(Source),
    {FirstSelected, Total =:= Size, SelectCount > 0, Integrity,
     CancelSelected, CancelResult, CancelMailbox}.

continue_sendfile(_Socket, {ok, Bytes}, _Offset, _Remaining, Total, Selects) ->
    {Selects > 0, Total + Bytes, Selects};
continue_sendfile(Socket, {select, {SelectInfo, Bytes}}, Offset, Remaining,
                  Total, Selects) ->
    ok = await_sendfile_select(Socket, SelectInfo),
    NextOffset = Offset + Bytes,
    NextRemaining = Remaining - Bytes,
    Next = socket:sendfile(
             Socket, SelectInfo, NextOffset, NextRemaining, nowait),
    continue_sendfile(
      Socket, Next, NextOffset, NextRemaining, Total + Bytes, Selects + 1);
continue_sendfile(Socket, {select, SelectInfo}, Offset, Remaining,
                  Total, Selects) ->
    ok = await_sendfile_select(Socket, SelectInfo),
    Next = socket:sendfile(Socket, SelectInfo, Offset, Remaining, nowait),
    continue_sendfile(Socket, Next, Offset, Remaining, Total, Selects + 1).

await_sendfile_select(Socket, {select_info, _Tag, Handle}) ->
    receive
        {'$socket', Socket, select, Handle} -> ok
    after 10000 -> timeout
    end.

recv_exact(_Socket, 0, Acc) ->
    iolist_to_binary(lists:reverse(Acc));
recv_exact(Socket, Remaining, Acc) ->
    Length = erlang:min(Remaining, 65536),
    case socket:recv(Socket, Length, [], 10000) of
        {ok, Data} ->
            recv_exact(Socket, Remaining - byte_size(Data), [Data | Acc]);
        Other ->
            {recv_error, Other, Remaining}
    end.
"#;

/// A loopback `socket:*` UDP round-trip: open/bind two dgram sockets,
/// `sendto`/`recvfrom` a datagram, verify the payload and that the source
/// address is reported.
const UDP_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    R = try
        {ok, S1} = socket:open(inet, dgram, udp),
        ok = socket:bind(S1, #{family => inet, addr => {127,0,0,1}, port => 0}),
        {ok, S2} = socket:open(inet, dgram, udp),
        ok = socket:bind(S2, #{family => inet, addr => {127,0,0,1}, port => 0}),
        {ok, #{port := P1}} = socket:sockname(S1),
        ok = socket:sendto(S2, <<"ping-esock">>,
                           #{family => inet, addr => {127,0,0,1}, port => P1}),
        {ok, {#{addr := Addr}, Data}} = socket:recvfrom(S1, 0),
        ok = socket:close(S1), ok = socket:close(S2),
        {Addr, Data}
    catch Cl:E -> {caught, Cl, E} end,
    io:format("udp_roundtrip=~p~n", [R]),
    halt(0).
"#;

/// The first `sendto` on a fresh UDP socket asks the host for an ephemeral
/// local address and port. OTP leaves its descriptor-state lists unchanged by
/// that implicit host bind even though `sockname` and the received source
/// address expose the assigned port.
const UNBOUND_SENDTO_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok, Receiver} = socket:open(inet, dgram, udp),
    ok = socket:bind(
           Receiver, #{family => inet, addr => loopback, port => 0}),
    {ok, #{port := Port}} = socket:sockname(Receiver),
    {ok, Sender} = socket:open(inet, dgram, udp),
    {ok, #{addr := BeforeAddr, port := BeforePort}} =
        socket:sockname(Sender),
    BeforeInfo = socket:info(Sender),
    Dest = #{family => inet, addr => loopback, port => Port},

    Send = socket:sendto(Sender, <<"auto">>, Dest),
    {ok, #{addr := AfterAddr, port := AfterPort}} =
        socket:sockname(Sender),
    AfterInfo = socket:info(Sender),
    Received =
        case socket:recvfrom(Receiver, 0, [], 50) of
            {ok, {#{addr := SourceAddr, port := SourcePort}, Data}} ->
                {Data, SourceAddr, SourcePort =:= AfterPort};
            Other -> Other
        end,
    BindAgain = socket:bind(
                  Sender, #{family => inet, addr => loopback, port => 0}),

    Result =
        {Send,
         {BeforeAddr, BeforePort,
          maps:get(rstates, BeforeInfo), maps:get(wstates, BeforeInfo)},
         {AfterAddr, is_integer(AfterPort), AfterPort > 0,
          maps:get(rstates, AfterInfo), maps:get(wstates, AfterInfo)},
         Received, BindAgain},
    ok = socket:close(Sender),
    ok = socket:close(Receiver),
    io:format("unbound_sendto=~0p~n", [Result]),
    halt(0).
"#;

/// Public `socket:sendto/5` result shapes across every Unix timeout/handle
/// entry mode. Loopback sends complete immediately; blocked-send cancellation
/// races are covered deterministically in the native host's focused tests.
const SENDTO_MODES_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok, Receiver} = socket:open(inet, dgram, udp),
    ok = socket:bind(
           Receiver, #{family => inet, addr => loopback, port => 0}),
    {ok, #{port := Port}} = socket:sockname(Receiver),
    {ok, Sender} = socket:open(inet, dgram, udp),
    ok = socket:bind(Sender, #{family => inet, addr => loopback, port => 0}),
    Dest = #{family => inet, addr => loopback, port => Port},
    Send = fun(Payload, Timeout) ->
        Result = socket:sendto(Sender, Payload, Dest, [], Timeout),
        Received = case socket:recvfrom(Receiver, 0, [], 1000) of
            {ok, {_Source, Data}} -> Data;
            Error -> Error
        end,
        {Result, Received}
    end,

    {Nowait, NowaitData} = Send(<<"nowait">>, nowait),
    Handle = make_ref(),
    {Explicit, ExplicitData} = Send(<<"handle">>, Handle),
    {Zero, ZeroData} = Send(<<"zero">>, 0),
    {Infinity, InfinityData} = Send(<<"infinity">>, infinity),
    {Deadline, DeadlineData} = Send(<<"deadline">>, 25),
    Oversize = socket:sendto(
                 Sender, <<0:(65508 * 8)>>, Dest, [], nowait),
    Mailbox = receive _ -> message after 0 -> empty end,

    ok = socket:close(Sender),
    ok = socket:close(Receiver),
    io:format(
      "sendto_modes=~0p~n",
      [{Nowait, NowaitData, Explicit, ExplicitData, Zero, ZeroData,
        Infinity, InfinityData, Deadline, DeadlineData,
        Oversize, Mailbox}]),
    halt(0).
"#;

/// The Unix select-mode state machine for `socket:accept/2`. Each cancellation
/// case then accepts the same queued connection, proving that readiness alone
/// never dequeues or abandons a client.
const ACCEPT_MODES_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok, L} = socket:open(inet, stream, tcp),
    ok = socket:bind(L, #{family => inet, addr => loopback, port => 0}),
    ok = socket:listen(L),
    {ok, #{port := Port}} = socket:sockname(L),
    Connect = fun() ->
        {ok, C} = socket:open(inet, stream, tcp),
        ok = socket:connect(
               C, #{family => inet, addr => loopback, port => Port}),
        C
    end,

    Zero = socket:accept(L, 0),
    {select, {select_info, accept, CancelHandle} = CancelInfo} =
        socket:accept(L, nowait),
    Cancel = socket:cancel(L, CancelInfo),
    CancelMailbox = receive _ -> message after 0 -> empty end,
    CancelClient = Connect(),
    {ok, CancelAccepted} = socket:accept(L, 0),
    ok = socket:close(CancelAccepted),
    ok = socket:close(CancelClient),

    Deadline = socket:accept(L, 10),
    DeadlineMailbox = receive _ -> message after 0 -> empty end,

    Handle = make_ref(),
    {select, {select_info, accept, Handle}} = socket:accept(L, Handle),
    HandleClient = Connect(),
    SelectReceived =
        receive
            {'$socket', L, select, Handle} -> true
        after 1000 -> false
        end,
    {ok, HandleAccepted} = socket:accept(L, Handle),
    ok = socket:close(HandleAccepted),
    ok = socket:close(HandleClient),

    Parent = self(),
    BlockingPid = spawn(fun() ->
        timer:sleep(10),
        BlockingClient = Connect(),
        Parent ! {blocking_client, self(), BlockingClient},
        receive stop -> ok = socket:close(BlockingClient) end
    end),
    {ok, BlockingAccepted} = socket:accept(L, infinity),
    receive {blocking_client, BlockingPid, _} -> ok end,
    BlockingPid ! stop,
    ok = socket:close(BlockingAccepted),

    {select, QueuedInfo} = socket:accept(L, nowait),
    QueuedClient = Connect(),
    timer:sleep(20),
    QueuedCancel = socket:cancel(L, QueuedInfo),
    QueuedMailbox = receive _ -> message after 0 -> empty end,
    {ok, QueuedAccepted} = socket:accept(L, 0),
    ok = socket:close(QueuedAccepted),
    ok = socket:close(QueuedClient),

    {select, {select_info, accept, CloseHandle}} =
        socket:accept(L, nowait),
    ok = socket:close(L),
    CloseAbort =
        receive
            {'$socket', L, abort, {CloseHandle, closed}} -> true
        after 1000 -> false
        end,

    io:format("accept_modes=~0p~n",
              [{Zero,
                is_reference(CancelHandle), Cancel, CancelMailbox,
                is_tuple(CancelAccepted),
                Deadline, DeadlineMailbox,
                SelectReceived, is_tuple(HandleAccepted),
                is_tuple(BlockingAccepted),
                QueuedCancel, QueuedMailbox, is_tuple(QueuedAccepted),
                CloseAbort}]),
    halt(0).
"#;

/// The Unix select-mode state machine for `socket:connect/3` and its explicit
/// `connect/1` finalizer. Canceled sockets are inspected to ensure cancellation
/// retires the logical connector even though POSIX leaves kernel state uncertain.
const CONNECT_MODES_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Pair = fun() ->
        {ok, L} = socket:open(inet, stream, tcp),
        ok = socket:bind(L, #{family => inet, addr => loopback, port => 0}),
        ok = socket:listen(L),
        {ok, #{port := Port}} = socket:sockname(L),
        {ok, C} = socket:open(inet, stream, tcp),
        Addr = #{family => inet, addr => loopback, port => Port},
        {L, C, Addr}
    end,

    {CancelL, CancelC, CancelAddr} = Pair(),
    {select, {select_info, connect, CancelHandle} = CancelInfo} =
        socket:connect(CancelC, CancelAddr, nowait),
    Cancel = socket:cancel(CancelC, CancelInfo),
    CancelMailbox = receive _ -> message after 0 -> empty end,
    CancelReleased =
        not lists:member(connecting, maps:get(wstates, socket:info(CancelC))),
    ok = socket:close(CancelC),
    ok = socket:close(CancelL),

    {HandleL, HandleC, HandleAddr} = Pair(),
    Handle = make_ref(),
    {select, {select_info, connect, Handle}} =
        socket:connect(HandleC, HandleAddr, Handle),
    SelectReceived =
        receive
            {'$socket', HandleC, select, Handle} -> true
        after 1000 -> false
        end,
    Finalize = socket:connect(HandleC),
    {ok, HandleAccepted} = socket:accept(HandleL, 0),
    ok = socket:close(HandleAccepted),
    ok = socket:close(HandleC),
    ok = socket:close(HandleL),

    {BlockingL, BlockingC, BlockingAddr} = Pair(),
    Blocking = socket:connect(BlockingC, BlockingAddr, infinity),
    {ok, BlockingAccepted} = socket:accept(BlockingL, 0),
    ok = socket:close(BlockingAccepted),
    ok = socket:close(BlockingC),
    ok = socket:close(BlockingL),

    {QueuedL, QueuedC, QueuedAddr} = Pair(),
    {select, QueuedInfo} = socket:connect(QueuedC, QueuedAddr, nowait),
    timer:sleep(20),
    QueuedCancel = socket:cancel(QueuedC, QueuedInfo),
    QueuedMailbox = receive _ -> message after 0 -> empty end,
    QueuedReleased =
        not lists:member(connecting, maps:get(wstates, socket:info(QueuedC))),
    ok = socket:close(QueuedC),
    ok = socket:close(QueuedL),

    io:format("connect_modes=~0p~n",
              [{is_reference(CancelHandle), Cancel, CancelMailbox, CancelReleased,
                SelectReceived, Finalize, is_tuple(HandleAccepted),
                Blocking, is_tuple(BlockingAccepted),
                QueuedCancel, QueuedMailbox, QueuedReleased}]),
    halt(0).
"#;

/// The Unix select-mode state machine for `socket:recvfrom/4`. References and
/// socket handles are normalized to booleans so the output remains directly
/// comparable across VMs.
const RECVFROM_MODES_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok, R} = socket:open(inet, dgram, udp),
    ok = socket:bind(R, #{family => inet, addr => loopback, port => 0}),
    {ok, W} = socket:open(inet, dgram, udp),
    ok = socket:bind(W, #{family => inet, addr => loopback, port => 0}),
    {ok, #{port := Port}} = socket:sockname(R),
    Dest = #{family => inet, addr => loopback, port => Port},

    Zero = socket:recvfrom(R, 4, [], 0),
    {select, {select_info, recvfrom, CancelHandle} = CancelInfo} =
        socket:recvfrom(R, 4, [], nowait),
    Cancel = socket:cancel(R, CancelInfo),
    CancelMailbox = receive _ -> message after 0 -> empty end,
    ok = socket:sendto(W, <<1,2,3,4,5,6>>, Dest),
    {ok, {_CancelSource, Truncated}} = socket:recvfrom(R, 4, [], 0),

    Deadline = socket:recvfrom(R, 4, [], 10),
    DeadlineMailbox = receive _ -> message after 0 -> empty end,

    Handle = make_ref(),
    {select, {select_info, recvfrom, Handle}} =
        socket:recvfrom(R, 4, [], Handle),
    ok = socket:sendto(W, <<"live">>, Dest),
    SelectReceived =
        receive
            {'$socket', R, select, Handle} -> true
        after 1000 -> false
        end,
    {ok, {_SelectSource, SelectedData}} =
        socket:recvfrom(R, 4, [], Handle),

    spawn(fun() ->
        timer:sleep(10),
        ok = socket:sendto(W, <<"wait">>, Dest)
    end),
    {ok, {_BlockingSource, BlockingData}} =
        socket:recvfrom(R, 4, [], infinity),

    {select, QueuedInfo} = socket:recvfrom(R, 4, [], nowait),
    ok = socket:sendto(W, <<"race">>, Dest),
    timer:sleep(20),
    QueuedCancel = socket:cancel(R, QueuedInfo),
    QueuedMailbox = receive _ -> message after 0 -> empty end,
    {ok, {_QueuedSource, QueuedData}} = socket:recvfrom(R, 4, [], 0),

    ok = socket:close(R),
    ok = socket:close(W),
    io:format("recvfrom_modes=~0p~n",
              [{Zero,
                is_reference(CancelHandle), Cancel, CancelMailbox, Truncated,
                Deadline, DeadlineMailbox,
                SelectReceived, SelectedData, BlockingData,
                QueuedCancel, QueuedMailbox, QueuedData}]),
    halt(0).
"#;

/// The Unix select-mode state machine for stream `socket:recv/4`, including
/// partial reads. References and socket handles are normalized so only the
/// public data, timeout, cancellation, and close lifecycle remains.
const RECV_MODES_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Pair = fun() ->
        {ok, L} = socket:open(inet, stream, tcp),
        ok = socket:bind(L, #{family => inet, addr => loopback, port => 0}),
        ok = socket:listen(L),
        {ok, #{port := Port}} = socket:sockname(L),
        {ok, W} = socket:open(inet, stream, tcp),
        ok = socket:connect(W, #{family => inet, addr => loopback, port => Port}),
        {ok, R} = socket:accept(L),
        ok = socket:close(L),
        {R, W}
    end,
    ClosePair = fun(R, W) ->
        ok = socket:close(R),
        ok = socket:close(W)
    end,

    {CancelR, CancelW} = Pair(),
    Zero = socket:recv(CancelR, 4, [], 0),
    {select, {select_info, recv, CancelHandle} = CancelInfo} =
        socket:recv(CancelR, 4, [], nowait),
    Cancel = socket:cancel(CancelR, CancelInfo),
    CancelMailbox = receive _ -> message after 0 -> empty end,
    ok = socket:send(CancelW, <<"data">>),
    {ok, CancelData} = socket:recv(CancelR, 4, [], infinity),
    ClosePair(CancelR, CancelW),

    {DeadlineR, DeadlineW} = Pair(),
    Deadline = socket:recv(DeadlineR, 4, [], 10),
    DeadlineMailbox = receive _ -> message after 0 -> empty end,
    ClosePair(DeadlineR, DeadlineW),

    {HandleR, HandleW} = Pair(),
    Handle = make_ref(),
    {select, {select_info, recv, Handle}} =
        socket:recv(HandleR, 4, [], Handle),
    ok = socket:send(HandleW, <<"live">>),
    SelectReceived =
        receive
            {'$socket', HandleR, select, Handle} -> true
        after 1000 -> false
        end,
    {ok, HandleData} = socket:recv(HandleR, 4, [], Handle),
    ClosePair(HandleR, HandleW),

    {BlockingR, BlockingW} = Pair(),
    spawn(fun() ->
        timer:sleep(10),
        ok = socket:send(BlockingW, <<"wait">>)
    end),
    {ok, BlockingData} = socket:recv(BlockingR, 4, [], infinity),
    ClosePair(BlockingR, BlockingW),

    {QueuedR, QueuedW} = Pair(),
    {select, QueuedInfo} = socket:recv(QueuedR, 4, [], nowait),
    ok = socket:send(QueuedW, <<"race">>),
    timer:sleep(20),
    QueuedCancel = socket:cancel(QueuedR, QueuedInfo),
    QueuedMailbox = receive _ -> message after 0 -> empty end,
    {ok, QueuedData} = socket:recv(QueuedR, 4, [], 0),
    ClosePair(QueuedR, QueuedW),

    {PartialR, PartialW} = Pair(),
    ok = socket:send(PartialW, <<"ab">>),
    timer:sleep(20),
    {select, {{select_info, recv, _PartialHandle} = PartialInfo,
              PartialData}} = socket:recv(PartialR, 4, [], nowait),
    PartialCancel = socket:cancel(PartialR, PartialInfo),
    PartialMailbox = receive _ -> message after 0 -> empty end,
    ok = socket:send(PartialW, <<"cd">>),
    {ok, PartialRemainder} = socket:recv(PartialR, 2, [], infinity),
    ClosePair(PartialR, PartialW),

    {PartialDeadlineR, PartialDeadlineW} = Pair(),
    ok = socket:send(PartialDeadlineW, <<"ab">>),
    timer:sleep(20),
    PartialDeadline = socket:recv(PartialDeadlineR, 4, [], 10),
    PartialDeadlineMailbox = receive _ -> message after 0 -> empty end,
    ClosePair(PartialDeadlineR, PartialDeadlineW),

    {CloseR, CloseW} = Pair(),
    {select, {select_info, recv, CloseHandle}} =
        socket:recv(CloseR, 4, [], nowait),
    ok = socket:close(CloseR),
    CloseAbort =
        receive
            {'$socket', CloseR, abort, {CloseHandle, closed}} -> true
        after 1000 -> false
        end,
    ok = socket:close(CloseW),

    io:format("recv_modes=~0p~n",
              [{Zero,
                is_reference(CancelHandle), Cancel, CancelMailbox, CancelData,
                Deadline, DeadlineMailbox,
                SelectReceived, HandleData, BlockingData,
                QueuedCancel, QueuedMailbox, QueuedData,
                PartialData, PartialCancel, PartialMailbox, PartialRemainder,
                PartialDeadline, PartialDeadlineMailbox,
                CloseAbort}]),
    halt(0).
"#;

/// The Unix select-mode state machine for stream `socket:send/4`. Large writes
/// make partial progress before blocking on loopback; exact byte counts are
/// host-dependent, so the probe compares continuation shapes and lifecycle
/// behavior instead.
const SEND_MODES_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Pair = fun() ->
        {ok, L} = socket:open(inet, stream, tcp),
        ok = socket:bind(L, #{family => inet, addr => loopback, port => 0}),
        ok = socket:listen(L),
        {ok, #{port := Port}} = socket:sockname(L),
        {ok, C} = socket:open(inet, stream, tcp),
        ok = socket:connect(C, #{family => inet, addr => loopback, port => Port}),
        {ok, A} = socket:accept(L),
        ok = socket:close(L),
        {C, A}
    end,
    ClosePair = fun(C, A) ->
        ok = socket:close(C),
        ok = socket:close(A)
    end,
    Drain = fun F(S, N, 0) ->
                    case socket:recv(S, 0, [], 0) of
                        {ok, Bin} -> F(S, N + byte_size(Bin), 20);
                        {error, timeout} -> N
                    end;
                F(S, N, Tries) ->
                    case socket:recv(S, 0, [], 0) of
                        {ok, Bin} -> F(S, N + byte_size(Bin), 20);
                        {error, timeout} ->
                            timer:sleep(1),
                            F(S, N, Tries - 1)
                    end
            end,
    Large = <<0:(16 * 1024 * 1024 * 8)>>,

    {SmallC, SmallA} = Pair(),
    Small = socket:send(SmallC, <<"ok">>, [], nowait),
    {ok, <<"ok">>} = socket:recv(SmallA, 2),
    ClosePair(SmallC, SmallA),

    {CancelC, CancelA} = Pair(),
    {select, {{select_info, {send, 0}, CancelHandle} = CancelInfo,
              CancelRest}} = socket:send(CancelC, Large, [], nowait),
    CancelShape = is_reference(CancelHandle) andalso
                  is_binary(CancelRest) andalso byte_size(CancelRest) > 0,
    Cancel = socket:cancel(CancelC, CancelInfo),
    CancelMailbox = receive _ -> message after 0 -> empty end,
    ClosePair(CancelC, CancelA),

    {DeadlineC, DeadlineA} = Pair(),
    Deadline0 = socket:send(DeadlineC, Large, [], 10),
    Deadline =
        case Deadline0 of
            {error, {timeout, DeadlineRest}}
              when is_binary(DeadlineRest), byte_size(DeadlineRest) > 0 ->
                partial_timeout;
            OtherDeadline -> OtherDeadline
        end,
    DeadlineMailbox = receive _ -> message after 0 -> empty end,
    ClosePair(DeadlineC, DeadlineA),

    {HandleC, HandleA} = Pair(),
    ExplicitHandle = make_ref(),
    {select, {{select_info, {send, 0}, ExplicitHandle} = ExplicitInfo,
              ExplicitRest}} = socket:send(HandleC, Large, [], ExplicitHandle),
    ExplicitShape = is_binary(ExplicitRest) andalso byte_size(ExplicitRest) > 0,
    ExplicitCancel = socket:cancel(HandleC, ExplicitInfo),
    ClosePair(HandleC, HandleA),

    {QueuedC, QueuedA} = Pair(),
    {select, {{select_info, {send, 0}, _QueuedHandle} = QueuedInfo,
              QueuedRest}} = socket:send(QueuedC, Large, [], nowait),
    QueuedShape = is_binary(QueuedRest) andalso byte_size(QueuedRest) > 0,
    Drained = Drain(QueuedA, 0, 20),
    timer:sleep(20),
    QueuedCancel = socket:cancel(QueuedC, QueuedInfo),
    QueuedMailbox = receive _ -> message after 0 -> empty end,
    ClosePair(QueuedC, QueuedA),

    {CloseC, CloseA} = Pair(),
    {select, {{select_info, {send, 0}, CloseHandle}, CloseRest}} =
        socket:send(CloseC, Large, [], nowait),
    CloseShape = is_binary(CloseRest) andalso byte_size(CloseRest) > 0,
    ok = socket:close(CloseC),
    CloseAbort =
        receive
            {'$socket', CloseC, abort, {CloseHandle, closed}} -> true
        after 1000 -> false
        end,
    ok = socket:close(CloseA),

    {BlockingC, BlockingA} = Pair(),
    Parent = self(),
    spawn(fun() ->
        Parent ! {blocking_recv,
                  case socket:recv(BlockingA, byte_size(Large), [], infinity) of
                      {ok, Got} -> byte_size(Got) =:= byte_size(Large);
                      _ -> false
                  end}
    end),
    BlockingSend = socket:send(BlockingC, Large, [], infinity),
    BlockingRecv = receive {blocking_recv, B} -> B after 5000 -> timeout end,
    ClosePair(BlockingC, BlockingA),

    io:format("send_modes=~0p~n",
              [{Small,
                CancelShape, Cancel, CancelMailbox,
                Deadline, DeadlineMailbox,
                ExplicitShape, ExplicitCancel,
                QueuedShape, Drained > 0, QueuedCancel, QueuedMailbox,
                CloseShape, CloseAbort,
                BlockingSend, BlockingRecv}]),
    halt(0).
"#;

/// A connected stream shutdown matrix. Each direction uses a fresh pair so
/// host half-close state cannot leak between cases. The probe also covers the
/// public wrapper's invalid-`How` exception and unconnected descriptor errors.
const SHUTDOWN_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Pair = fun() ->
        {ok, L} = socket:open(inet, stream, tcp),
        ok = socket:bind(L, #{family => inet, addr => loopback, port => 0}),
        ok = socket:listen(L),
        {ok, #{port := Port}} = socket:sockname(L),
        {ok, Client} = socket:open(inet, stream, tcp),
        ok = socket:connect(
               Client,
               #{family => inet, addr => loopback, port => Port}),
        {ok, Accepted} = socket:accept(L),
        ok = socket:close(L),
        {Accepted, Client}
    end,
    Catch = fun(F) ->
        try F()
        catch Class:Reason -> {caught, Class, Reason}
        end
    end,

    {InvalidSocket, InvalidPeer} = Pair(),
    {'$socket', InvalidRef} = InvalidSocket,
    Invalid =
        {Catch(fun() -> socket:shutdown(InvalidSocket, bogus) end),
         Catch(fun() -> prim_socket:shutdown(InvalidRef, bogus) end)},
    ok = socket:close(InvalidSocket),
    Closed = socket:shutdown(InvalidSocket, read),
    ok = socket:close(InvalidPeer),

    {Read, ReadPeer} = Pair(),
    ReadBefore = socket:info(Read),
    ReadResult =
        {socket:shutdown(Read, read),
         socket:shutdown(Read, read),
         socket:recv(Read, 0, [], 0),
         socket:send(Read, <<"out">>),
         socket:recv(ReadPeer, 0, [], 0),
         socket:send(ReadPeer, <<"in">>),
         socket:recv(Read, 0, [], 0),
         {maps:get(rstates, ReadBefore), maps:get(wstates, ReadBefore)} =:=
           begin
             ReadAfter = socket:info(Read),
             {maps:get(rstates, ReadAfter), maps:get(wstates, ReadAfter)}
           end},
    ok = socket:close(Read),
    ok = socket:close(ReadPeer),

    {Write, WritePeer} = Pair(),
    WriteResult =
        {socket:shutdown(Write, write),
         socket:shutdown(Write, write),
         socket:send(Write, <<"out">>),
         socket:recv(WritePeer, 0, [], 0),
         socket:send(WritePeer, <<"in">>),
         socket:recv(Write, 0, [], 0)},
    ok = socket:close(Write),
    ok = socket:close(WritePeer),

    {Both, BothPeer} = Pair(),
    BothResult =
        {socket:shutdown(Both, read_write),
         socket:shutdown(Both, read_write),
         socket:recv(Both, 0, [], 0),
         socket:send(Both, <<"out">>),
         socket:recv(BothPeer, 0, [], 0)},
    ok = socket:close(Both),
    ok = socket:close(BothPeer),

    {ok, Unconnected} = socket:open(inet, stream, tcp),
    UnconnectedResult =
        [socket:shutdown(Unconnected, How)
         || How <- [read, write, read_write]],
    ok = socket:close(Unconnected),
    {ok, UnconnectedUdp} = socket:open(inet, dgram, udp),
    UnconnectedUdpResult =
        [socket:shutdown(UnconnectedUdp, How)
         || How <- [read, write, read_write]],
    ok = socket:close(UnconnectedUdp),
    io:format("socket_shutdown=~0p~n",
              [{Invalid, Closed, ReadResult, WriteResult,
                BothResult, UnconnectedResult, UnconnectedUdpResult}]),
    halt(0).
"#;

/// The `gen_tcp {inet_backend, socket}` round-trip: a loopback
/// connect/accept/send/recv that must return the sent bytes identically on
/// DREAM and OTP.
const BACKEND_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    R = try
        {ok, L} = gen_tcp:listen(0, [{inet_backend, socket}, binary, {active, false}]),
        {ok, Port} = inet:port(L),
        {ok, C} = gen_tcp:connect("127.0.0.1", Port,
                                  [{inet_backend, socket}, binary, {active, false}]),
        {ok, A} = gen_tcp:accept(L),
        ok = gen_tcp:send(C, <<"hello-sock">>),
        {ok, Got} = gen_tcp:recv(A, 0, 2000),
        gen_tcp:close(C), gen_tcp:close(A), gen_tcp:close(L),
        Got
    catch Cl:E:Stack ->
        io:format(standard_error, "BACKEND_ROUNDTRIP_FAILURE ~p:~p ~p~n", [Cl, E, Stack]),
        {caught, Cl, E}
    end,
    io:format("backend_roundtrip=~p~n", [R]),
    halt(0).
"#;

/// Backend overrides and the kernel default belong to the loaded OTP wrapper.
const BACKEND_SELECTION_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Key = {kernel, inet_backend},
    Saved = try {present, persistent_term:get(Key)}
            catch error:badarg -> absent end,
    Results = try
        Explicit = roundtrip([{inet_backend, inet}, binary, {active, false}]),
        persistent_term:put(Key, socket),
        Configured = roundtrip([binary, {active, false}]),
        Invalid = try gen_tcp:listen(0, [{inet_backend, invalid_backend}])
                  catch Class:Reason -> {caught, Class, Reason} end,
        {Explicit, Configured, Invalid}
    after
        case Saved of
            {present, Value} -> persistent_term:put(Key, Value);
            absent -> persistent_term:erase(Key)
        end
    end,
    io:format("backend_selection=~0p~n", [Results]),
    halt(0).

roundtrip(Options) ->
    {ok, L} = gen_tcp:listen(0, Options),
    {ok, Port} = inet:port(L),
    {ok, C} = gen_tcp:connect("127.0.0.1", Port, Options),
    {ok, A} = gen_tcp:accept(L),
    ok = gen_tcp:send(C, <<"hello-sock">>),
    {ok, Got} = gen_tcp:recv(A, 0, 2000),
    Handle = case L of
                 {'$inet', gen_tcp_socket, _} -> socket;
                 _ when is_port(L) -> inet
             end,
    ok = gen_tcp:close(C), ok = gen_tcp:close(A), ok = gen_tcp:close(L),
    {Handle, Got}.
"#;

/// The supported inet/inet6 stream/datagram open matrix. Successful handles
/// are closed and normalized to `ok`; failures retain OTP's public error term.
/// The option cases lock the NIF's permissive behavior for debug,
/// use_registry, unknown keys, and invalid values (all fall back or are
/// ignored rather than rejecting the open). A `netns` path is entered before
/// the socket is created: a missing file is `enoent`, a file that is not a
/// namespace is `einval`, a non-string value is ignored, and a list that is
/// not a path is rejected by `prim_socket` before the NIF. A binary path is
/// read at any bit offset and length and ends at its first NUL, so an
/// unaligned copy of a missing path is `enoent` and a path longer than the
/// system allows is `enametoolong`.
const OPEN_MATRIX_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Open = fun(Domain, Type, Protocol, Opts) ->
        case socket:open(Domain, Type, Protocol, Opts) of
            {ok, Socket} -> ok = socket:close(Socket), ok;
            Error -> Error
        end
    end,
    Protocols = [default, ip, tcp, udp, 0, 6, 17, unknown_protocol],
    Matrix =
        [{{Domain, Type},
          [{Protocol, Open(Domain, Type, Protocol, #{})}
           || Protocol <- Protocols]}
         || Domain <- [inet, inet6], Type <- [stream, dgram]],
    Options =
        [{Opts, Open(inet, stream, tcp, Opts)}
         || Opts <- [#{},
                     #{debug => true},
                     #{debug => invalid},
                     #{use_registry => false},
                     #{use_registry => invalid},
                     #{unknown => value},
                     #{netns => 42},
                     #{netns => "/nonexistent/netns"},
                     #{netns => <<"/nonexistent/netns">>},
                     #{netns => "/etc/passwd"},
                     #{netns => [1 bsl 30]},
                     #{netns => "/nonexistent/netns\0x"}]],
    <<_:1, Unaligned:18/binary, _:7>> = <<0:1, "/nonexistent/netns", 0:7>>,
    TooLong = binary:copy(<<"a">>, 64 * 1024 * 1024 + 1),
    Netns =
        [{Label, Open(inet, stream, tcp, #{netns => Path})}
         || {Label, Path} <- [{unaligned_missing, Unaligned},
                              {too_long, TooLong}]],
    io:format("open_matrix=~0p~n",
              [{socket:is_supported(netns), Matrix, Options, Netns}]),
    halt(0).
"#;

/// Common descriptor-backed socket options. Buffer readback is normalized to
/// relations because Linux doubles requested sizes and applies host minima and
/// maxima. Linger values and all error shapes remain exact.
const HOST_OPTIONS_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Buffer =
        fun(Socket, Option, Requested) ->
            Set = socket:setopt(Socket, Option, Requested),
            Read =
                case socket:getopt(Socket, Option) of
                    {ok, Value} ->
                        {ok, is_integer(Value), Value > 0,
                         (Requested =< 0) orelse (Value >= Requested)};
                    Error -> Error
                end,
            {Set, Read}
        end,
    {ok, Tcp} = socket:open(
                  inet, stream, tcp, #{use_registry => false}),
    {ok, Udp} = socket:open(
                  inet, dgram, udp, #{use_registry => false}),
    Buffers =
        {Buffer(Tcp, {socket, rcvbuf}, 4096),
         Buffer(Tcp, {socket, sndbuf}, 4096),
         Buffer(Udp, {socket, rcvbuf}, 1),
         Buffer(Udp, {socket, sndbuf}, 0),
         Buffer(Udp, {socket, rcvbuf}, -1)},

    Linger =
        {socket:setopt(Tcp, {socket, linger}, abort),
         socket:getopt(Tcp, {socket, linger}),
         socket:setopt(
           Tcp, {socket, linger}, #{onoff => false, linger => 7}),
         socket:getopt(Tcp, {socket, linger}),
         socket:setopt(
           Tcp, {socket, linger}, #{onoff => true, linger => 2}),
         socket:getopt(Tcp, {socket, linger}),
         socket:setopt(Udp, {socket, linger}, abort),
         socket:getopt(Udp, {socket, linger})},
    Invalid =
        {socket:setopt(Tcp, {socket, rcvbuf}, bad),
         socket:setopt(Tcp, {socket, sndbuf}, 999999999999999999999999),
         socket:setopt(Tcp, {socket, linger}, #{}),
         socket:setopt(
           Tcp, {socket, linger}, #{onoff => true, linger => -1}),
         socket:setopt(Tcp, {socket, dream_bogus}, true)},

    Parent = self(),
    spawn(fun() ->
              Parent !
                  {non_owner,
                   socket:setopt(Tcp, {socket, rcvbuf}, 4096),
                   socket:getopt(Tcp, {socket, rcvbuf})}
          end),
    NonOwner =
        receive
            {non_owner, SetByOther, {ok, SizeByOther}} ->
                {SetByOther, is_integer(SizeByOther), SizeByOther >= 4096}
        after 5000 ->
            timeout
        end,

    %% POSIX inherits these listener options onto an accepted stream. Compare
    %% the host-normalized values instead of inventing requested-size equality.
    ok = socket:setopt(Tcp, {socket, rcvbuf}, 4096),
    ok = socket:setopt(Tcp, {socket, sndbuf}, 8192),
    ok = socket:setopt(
           Tcp, {socket, linger}, #{onoff => true, linger => 3}),
    ok = socket:bind(
           Tcp, #{family => inet, addr => loopback, port => 0}),
    ok = socket:listen(Tcp),
    {ok, #{port := Port}} = socket:sockname(Tcp),
    {ok, Client} = socket:open(
                     inet, stream, tcp, #{use_registry => false}),
    ok = socket:connect(
           Client, #{family => inet, addr => loopback, port => Port}),
    {ok, Accepted} = socket:accept(Tcp),
    Inherited =
        {socket:getopt(Tcp, {socket, rcvbuf}) =:=
           socket:getopt(Accepted, {socket, rcvbuf}),
         socket:getopt(Tcp, {socket, sndbuf}) =:=
           socket:getopt(Accepted, {socket, sndbuf}),
         socket:getopt(Tcp, {socket, linger}) =:=
           socket:getopt(Accepted, {socket, linger})},

    Capabilities =
        {socket:is_supported(options, {socket, rcvbuf}),
         socket:is_supported(options, {socket, sndbuf}),
         socket:is_supported(options, {socket, linger}),
         socket:is_supported(options, {socket, dream_bogus})},
    ok = socket:close(Accepted),
    ok = socket:close(Client),
    ok = socket:close(Tcp),
    Closed =
        {socket:getopt(Tcp, {socket, rcvbuf}),
         socket:setopt(Tcp, {socket, linger}, abort)},
    ok = socket:close(Udp),
    io:format("socket_host_options=~0p~n",
              [{Buffers, Linger, Invalid, NonOwner, Inherited,
                Capabilities, Closed}]),
    halt(0).
"#;

/// IPv4 packet lifetime and IPv6 unicast hop-limit controls are ordinary
/// descriptor-backed options. Reads expose the host-normalized value and
/// invalid values retain `socket`'s public error shape.
const PACKET_LIFETIME_OPTIONS_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok, V4} = socket:open(
                 inet, dgram, udp, #{use_registry => false}),
    V4Result =
        {socket:is_supported(options, {ip, ttl}),
         socket:getopt(V4, {ip, ttl}),
         socket:setopt(V4, {ip, ttl}, 42),
         socket:getopt(V4, {ip, ttl}),
         socket:setopt(V4, {ip, ttl}, 0),
         socket:getopt(V4, {ip, ttl}),
         socket:setopt(V4, {ip, ttl}, bad)},
    ok = socket:close(V4),

    V6Result =
        case socket:open(
               inet6, dgram, udp, #{use_registry => false}) of
            {ok, V6} ->
                Result =
                    {socket:is_supported(
                       options, {ipv6, unicast_hops}),
                     socket:getopt(V6, {ipv6, unicast_hops}),
                     socket:setopt(V6, {ipv6, unicast_hops}, 37),
                     socket:getopt(V6, {ipv6, unicast_hops}),
                     socket:setopt(V6, {ipv6, unicast_hops}, default),
                     socket:getopt(V6, {ipv6, unicast_hops}),
                     socket:setopt(V6, {ipv6, unicast_hops}, 256)},
                ok = socket:close(V6),
                Result;
            Error -> Error
        end,
    io:format("packet_lifetime_options=~0p~n", [{V4Result, V6Result}]),
    halt(0).
"#;

/// IPv4 type-of-service accepts OTP's native integer, legacy TOS, DSCP, and
/// structured legacy forms. Every successful write is read from the live
/// descriptor in OTP's three-view map.
const TRAFFIC_CLASS_OPTIONS_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok, Socket} = socket:open(
                     inet, dgram, udp, #{use_registry => false}),
    Read = fun() ->
        case socket:getopt(Socket, {ip, tos}) of
            {ok, #{native := Native,
                   tos := #{precedence := Precedence, tos := Tos},
                   dscp := Dscp}} ->
                {ok, Native, Precedence, Tos, Dscp};
            Error -> Error
        end
    end,
    Initial = Read(),
    Native =
        {socket:setopt(Socket, {ip, tos}, 184),
         Read()},
    Legacy =
        {socket:setopt(Socket, {ip, tos}, lowdelay),
         Read()},
    Dscp =
        {socket:setopt(Socket, {ip, tos}, ef),
         Read()},
    Structured =
        {socket:setopt(
           Socket, {ip, tos}, #{precedence => priority, tos => throughput}),
         Read()},
    ok = socket:setopt(Socket, {ip, tos}, af21),
    Preserve =
        {socket:setopt(Socket, {ip, ttl}, 37),
         Read()},
    Invalid =
        {socket:setopt(Socket, {ip, tos}, bad),
         socket:setopt(Socket, {ip, tos}, default),
         socket:setopt(Socket, {ip, tos}, #{}),
         Read()},
    Supported = socket:is_supported(options, {ip, tos}),
    ok = socket:close(Socket),
    io:format(
      "traffic_class_options=~0p~n",
      [{Supported, Initial, Native, Legacy, Dscp, Structured,
        Preserve, Invalid}]),
    halt(0).
"#;

/// Modern IPv6 traffic-class and multicast controls. Each ordinary option is
/// written to and read back from the live descriptor; the set-only membership
/// options reach `IPV6_ADD_MEMBERSHIP` / `IPV6_DROP_MEMBERSHIP` and share
/// `socket`'s public validation and set-only readback shapes. The IPv6
/// `tclass` value is an integer despite the `socket.erl` type doc naming a
/// boolean; the NIF encodes it through `esock_setopt_int_opt`
/// ([noted for upstream](../upstream-issues.md)).
const IPV6_MODERN_OPTIONS_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    case socket:open(inet6, dgram, udp, #{use_registry => false}) of
        {ok, S} ->
            Caps = {socket:is_supported(options, {ipv6, tclass}),
                    socket:is_supported(options, {ipv6, multicast_hops}),
                    socket:is_supported(options, {ipv6, multicast_if}),
                    socket:is_supported(options, {ipv6, multicast_loop}),
                    socket:is_supported(options, {ipv6, add_membership}),
                    socket:is_supported(options, {ipv6, drop_membership})},
            TClass = {socket:getopt(S, {ipv6, tclass}),
                      socket:setopt(S, {ipv6, tclass}, 96),
                      socket:getopt(S, {ipv6, tclass}),
                      socket:setopt(S, {ipv6, tclass}, 0),
                      socket:getopt(S, {ipv6, tclass}),
                      socket:setopt(S, {ipv6, tclass}, 256),
                      socket:setopt(S, {ipv6, tclass}, bad)},
            MHops = {socket:getopt(S, {ipv6, multicast_hops}),
                     socket:setopt(S, {ipv6, multicast_hops}, 5),
                     socket:getopt(S, {ipv6, multicast_hops}),
                     socket:setopt(S, {ipv6, multicast_hops}, default),
                     socket:getopt(S, {ipv6, multicast_hops}),
                     socket:setopt(S, {ipv6, multicast_hops}, 256),
                     socket:setopt(S, {ipv6, multicast_hops}, bad)},
            MIf = {socket:getopt(S, {ipv6, multicast_if}),
                   socket:setopt(S, {ipv6, multicast_if}, 0),
                   socket:getopt(S, {ipv6, multicast_if}),
                   socket:setopt(S, {ipv6, multicast_if}, bad)},
            MLoop = {socket:getopt(S, {ipv6, multicast_loop}),
                     socket:setopt(S, {ipv6, multicast_loop}, false),
                     socket:getopt(S, {ipv6, multicast_loop}),
                     socket:setopt(S, {ipv6, multicast_loop}, true),
                     socket:getopt(S, {ipv6, multicast_loop}),
                     socket:setopt(S, {ipv6, multicast_loop}, bad)},
            Group = #{multiaddr => {65282,0,0,0,0,0,0,1}, interface => 0},
            Member = {socket:setopt(S, {ipv6, add_membership}, Group),
                      socket:getopt(S, {ipv6, add_membership}),
                      socket:setopt(S, {ipv6, drop_membership}, Group),
                      socket:setopt(S, {ipv6, add_membership},
                                    #{multiaddr => {65282,0,0,0,0,0,0,1}}),
                      socket:setopt(S, {ipv6, add_membership}, bad)},
            ok = socket:close(S),
            io:format("ipv6_modern_options=~0p~n",
                      [{Caps, TClass, MHops, MIf, MLoop, Member}]),
            halt(0);
        Error ->
            io:format("ipv6_modern_options=~0p~n", [{skip, Error}]),
            halt(0)
    end.
"#;

/// Modern IPv6 receive/ancillary controls. The receive-enable options are
/// live boolean setopts; enabling them makes `socket:recvmsg` return the
/// kernel's control messages in OTP's `#{level, type, data, value}` shape.
/// The probe proves real ancillary delivery (traffic class, hop limit, and
/// packet info reach the `ctrl` list from a live datagram), not a round-trip.
/// The sender's ephemeral port is masked so the source address stays
/// deterministic; the flow label is intentionally not enabled for delivery
/// because the kernel randomizes it per five-tuple.
const IPV6_RECVMSG_ANCILLARY_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell

%% Canonicalize maps to sorted key/value lists so the comparison does not
%% depend on map key *print* order (OTP orders flatmap keys by atom index;
%% DREAM sorts them), while preserving every key and value at full fidelity.
canon(M) when is_map(M) -> lists:sort([{K, canon(V)} || {K, V} <- maps:to_list(M)]);
canon(L) when is_list(L) -> [canon(E) || E <- L];
canon(X) -> X.

main(_) ->
    Caps = {socket:is_supported(options, {ipv6, recvtclass}),
            socket:is_supported(options, {ipv6, recvhoplimit}),
            socket:is_supported(options, {ipv6, hoplimit}),
            socket:is_supported(options, {ipv6, recvpktinfo}),
            socket:is_supported(options, {ipv6, flowinfo})},
    {ok, O} = socket:open(inet6, dgram, udp, #{use_registry => false}),
    Opt = {socket:getopt(O, {ipv6, recvtclass}),
           socket:setopt(O, {ipv6, recvtclass}, true),
           socket:getopt(O, {ipv6, recvtclass}),
           socket:setopt(O, {ipv6, recvtclass}, false),
           socket:getopt(O, {ipv6, recvtclass}),
           socket:setopt(O, {ipv6, recvhoplimit}, true),
           socket:setopt(O, {ipv6, hoplimit}, true),
           socket:setopt(O, {ipv6, flowinfo}, true),
           socket:setopt(O, {ipv6, recvtclass}, bad),
           socket:setopt(O, {ipv6, recvtclass}, 1)},
    ok = socket:close(O),
    {ok, R} = socket:open(inet6, dgram, udp, #{use_registry => false}),
    ok = socket:bind(R, #{family => inet6, addr => {0,0,0,0,0,0,0,1}, port => 0}),
    {ok, #{port := Port}} = socket:sockname(R),
    ok = socket:setopt(R, {ipv6, recvtclass}, true),
    ok = socket:setopt(R, {ipv6, recvhoplimit}, true),
    ok = socket:setopt(R, {ipv6, recvpktinfo}, true),
    {ok, S} = socket:open(inet6, dgram, udp, #{use_registry => false}),
    ok = socket:setopt(S, {ipv6, tclass}, 96),
    ok = socket:setopt(S, {ipv6, unicast_hops}, 5),
    Dest = #{family => inet6, addr => {0,0,0,0,0,0,0,1}, port => Port},
    ok = socket:sendto(S, <<"ping">>, Dest),
    {ok, Msg} = socket:recvmsg(R),
    #{addr := Addr} = Msg,
    NormMsg = Msg#{addr := Addr#{port := masked}},
    ok = socket:close(S),
    ok = socket:close(R),
    io:format("recvmsg_ancillary=~0p~n", [{Caps, Opt, {ok, canon(NormMsg)}}]),
    halt(0).
"#;

/// Modern IPv6 send-side ancillary controls: `socket:sendmsg` carries the
/// `ctrl` list OUTBOUND, encoding tclass/hoplimit into cmsg on the sendmsg(2)
/// call. The symmetric counterpart to the recvmsg decoder. The probe sends a
/// datagram WITH ancillary (both the `value` and `data` ctrl forms) and
/// receives it with the landed recvmsg path, asserting the delivered ctrl
/// matches what was sent, plus the validation/error shapes (unknown protocol
/// level, un-encodable value). `canon/1` sorts map keys AND recurses tuples so
/// the map-bearing error terms compare independently of map print order.
const IPV6_SENDMSG_ANCILLARY_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell

canon(M) when is_map(M) -> lists:sort([{K, canon(V)} || {K, V} <- maps:to_list(M)]);
canon(T) when is_tuple(T) -> list_to_tuple([canon(E) || E <- tuple_to_list(T)]);
canon(L) when is_list(L) -> [canon(E) || E <- L];
canon(X) -> X.

main(_) ->
    {ok, R} = socket:open(inet6, dgram, udp, #{use_registry => false}),
    ok = socket:bind(R, #{family => inet6, addr => {0,0,0,0,0,0,0,1}, port => 0}),
    {ok, #{port := Port}} = socket:sockname(R),
    ok = socket:setopt(R, {ipv6, recvtclass}, true),
    ok = socket:setopt(R, {ipv6, recvhoplimit}, true),
    {ok, S} = socket:open(inet6, dgram, udp, #{use_registry => false}),
    Dest = #{family => inet6, addr => {0,0,0,0,0,0,0,1}, port => Port},
    Ctrl = [#{level => ipv6, type => tclass, value => 96},
            #{level => ipv6, type => hoplimit, value => 5}],
    SendOk = socket:sendmsg(S, #{addr => Dest, ctrl => Ctrl, iov => [<<"ping">>]}),
    BadLevel = socket:sendmsg(
                 S, #{addr => Dest,
                      ctrl => [#{level => bogus, type => tclass, value => 1}],
                      iov => [<<"x">>]}),
    BadValue = socket:sendmsg(
                 S, #{addr => Dest,
                      ctrl => [#{level => ipv6, type => tclass, value => bad}],
                      iov => [<<"x">>]}),
    DataForm = socket:sendmsg(
                 S, #{addr => Dest,
                      ctrl => [#{level => ipv6, type => tclass, data => <<96,0,0,0>>}],
                      iov => [<<"d">>]}),
    {ok, RMsg} = socket:recvmsg(R),
    #{addr := A} = RMsg,
    Norm = RMsg#{addr := A#{port := masked}},
    ok = socket:close(S),
    ok = socket:close(R),
    io:format("sendmsg_ancillary=~0p~n",
              [canon({SendOk, BadLevel, BadValue, DataForm, {ok, Norm}})]),
    halt(0).
"#;

/// `socket:recvmmsg/6` receives multiple datagrams in one call, returning
/// OTP's list of per-message `msg_recv()` maps -- one `#{iov, ctrl, addr,
/// flags}` per datagram, each carrying its own decoded ancillary. The probe
/// sends three datagrams with an IPv6 traffic class set and `recvtclass`
/// enabled on the receiver, so every message in the returned list must carry
/// its own `tclass` ctrl entry (proving per-message ancillary decode, not just
/// the first). A final short-buffer receive proves per-message truncation
/// (`flags => [trunc]`, iov clipped). The sender's ephemeral port is masked so
/// the source address stays deterministic.
const RECVMMSG_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell

canon(M) when is_map(M) -> lists:sort([{K, canon(V)} || {K, V} <- maps:to_list(M)]);
canon(L) when is_list(L) -> [canon(E) || E <- L];
canon(X) -> X.

mask(#{addr := A} = M) -> M#{addr := A#{port := masked}};
mask(M) -> M.

main(_) ->
    {ok, R} = socket:open(inet6, dgram, udp, #{use_registry => false}),
    ok = socket:bind(R, #{family => inet6, addr => {0,0,0,0,0,0,0,1}, port => 0}),
    {ok, #{port := Port}} = socket:sockname(R),
    ok = socket:setopt(R, {ipv6, recvtclass}, true),
    {ok, S} = socket:open(inet6, dgram, udp, #{use_registry => false}),
    ok = socket:setopt(S, {ipv6, tclass}, 96),
    Dest = #{family => inet6, addr => {0,0,0,0,0,0,0,1}, port => Port},
    ok = socket:sendto(S, <<"m1">>, Dest),
    ok = socket:sendto(S, <<"m2">>, Dest),
    ok = socket:sendto(S, <<"m3">>, Dest),
    timer:sleep(50),
    {ok, Msgs} = socket:recvmmsg(R, 5, 0, 0, [], 2000),
    Masked = [canon(mask(M)) || M <- Msgs],
    ok = socket:sendto(S, <<"hello">>, Dest),
    timer:sleep(50),
    {ok, [Trunc]} = socket:recvmmsg(R, 5, 2, 0, [], 2000),
    ok = socket:close(S),
    ok = socket:close(R),
    io:format("recvmmsg=~0p~n", [{length(Msgs), Masked, canon(mask(Trunc))}]),
    halt(0).
"#;

/// Pre-bind options that determine listener topology. The probe also checks
/// the host behavior each option exists to provide, rather than trusting a
/// successful readback alone.
const LISTENER_TOPOLOGY_OPTIONS_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    ReuseSupported =
        socket:is_supported(options, {socket, reuseport}),
    {ok, V4Tcp} = socket:open(
                    inet, stream, tcp, #{use_registry => false}),
    {ok, V4Udp} = socket:open(
                    inet, dgram, udp, #{use_registry => false}),
    {ok, V6Tcp} = socket:open(
                    inet6, stream, tcp, #{use_registry => false}),
    {ok, V6Udp} = socket:open(
                    inet6, dgram, udp, #{use_registry => false}),

    Reuse =
        case ReuseSupported of
            true ->
                {socket:setopt(V4Tcp, {socket, reuseport}, true),
                 socket:getopt(V4Tcp, {socket, reuseport}),
                 socket:setopt(V4Udp, {socket, reuseport}, true),
                 socket:getopt(V4Udp, {socket, reuseport})};
            false ->
                unsupported
        end,
    V6Only =
        {socket:setopt(V6Tcp, {ipv6, v6only}, true),
         socket:getopt(V6Tcp, {ipv6, v6only}),
         socket:setopt(V6Udp, {ipv6, v6only}, true),
         socket:getopt(V6Udp, {ipv6, v6only})},
    Invalid =
        {socket:setopt(V4Tcp, {socket, reuseport}, bad),
         socket:setopt(V6Tcp, {ipv6, v6only}, bad)},
    WrongFamily =
        {socket:setopt(V4Tcp, {ipv6, v6only}, true),
         socket:getopt(V4Tcp, {ipv6, v6only})},

    Parent = self(),
    spawn(fun() ->
              Parent !
                  {non_owner,
                   socket:setopt(V6Tcp, {ipv6, v6only}, false),
                   socket:getopt(V6Tcp, {ipv6, v6only})}
          end),
    NonOwner =
        receive
            {non_owner, SetByOther, GetByOther} ->
                {SetByOther, GetByOther}
        after 5000 ->
            timeout
        end,

    ok = socket:setopt(V6Tcp, {ipv6, v6only}, true),
    case ReuseSupported of
        true -> ok = socket:setopt(V6Tcp, {socket, reuseport}, true);
        false -> ok
    end,
    ok = socket:bind(
           V6Tcp, #{family => inet6, addr => loopback, port => 0}),
    ok = socket:listen(V6Tcp),
    {ok, #{port := ListenerPort}} = socket:sockname(V6Tcp),
    {ok, Client} = socket:open(
                     inet6, stream, tcp, #{use_registry => false}),
    ok = socket:connect(
           Client,
           #{family => inet6, addr => loopback, port => ListenerPort}),
    {ok, Accepted} = socket:accept(V6Tcp),
    ReuseInherited =
        case ReuseSupported of
            true ->
                socket:getopt(V6Tcp, {socket, reuseport}) =:=
                    socket:getopt(Accepted, {socket, reuseport});
            false ->
                unsupported
        end,
    Inherited =
        {ReuseInherited,
         socket:getopt(V6Tcp, {ipv6, v6only}) =:=
             socket:getopt(Accepted, {ipv6, v6only})},
    ok = socket:close(Accepted),
    ok = socket:close(Client),

    ReuseBind =
        case ReuseSupported of
            true ->
                {ok, R1} = socket:open(
                             inet, stream, tcp,
                             #{use_registry => false}),
                {ok, R2} = socket:open(
                             inet, stream, tcp,
                             #{use_registry => false}),
                ok = socket:setopt(R1, {socket, reuseport}, true),
                ok = socket:setopt(R2, {socket, reuseport}, true),
                ok = socket:bind(
                       R1, #{family => inet, addr => loopback, port => 0}),
                ok = socket:listen(R1),
                {ok, #{port := ReusePort}} = socket:sockname(R1),
                SecondBind =
                    socket:bind(
                      R2,
                      #{family => inet, addr => loopback,
                        port => ReusePort}),
                SecondListen =
                    case SecondBind of
                        ok -> socket:listen(R2);
                        _ -> skipped
                    end,
                ok = socket:close(R2),
                ok = socket:close(R1),
                {SecondBind, SecondListen};
            false ->
                unsupported
        end,

    V6OnlyBind = v6_only_bind(8),

    ok = socket:close(V4Udp),
    ok = socket:close(V6Udp),
    ok = socket:close(V4Tcp),
    ok = socket:close(V6Tcp),
    Closed =
        {socket:getopt(V6Tcp, {ipv6, v6only}),
         socket:setopt(V6Tcp, {socket, reuseport}, false)},
    Capabilities =
        {ReuseSupported,
         socket:is_supported(options, {ipv6, v6only}),
         socket:is_supported(options, {ipv6, dream_bogus})},
    io:format(
      "listener_topology_options=~0p~n",
      [{Reuse, V6Only, Invalid, WrongFamily, NonOwner, Inherited,
        ReuseBind, V6OnlyBind, Closed, Capabilities}]),
    halt(0).

%% Port zero reserves an IPv6-only port. The same number may already be
%% occupied on IPv4, so retry that collision with both test sockets closed.
v6_only_bind(Attempts) ->
    {ok, Only6} = socket:open(
                    inet6, stream, tcp, #{use_registry => false}),
    ok = socket:setopt(Only6, {ipv6, v6only}, true),
    ok = socket:bind(
           Only6, #{family => inet6, addr => any, port => 0}),
    ok = socket:listen(Only6),
    {ok, #{port := Only6Port}} = socket:sockname(Only6),
    {ok, Alongside4} = socket:open(
                         inet, stream, tcp, #{use_registry => false}),
    V4AlongsideBind =
        socket:bind(
          Alongside4,
          #{family => inet, addr => any, port => Only6Port}),
    V4AlongsideListen =
        case V4AlongsideBind of
            ok -> socket:listen(Alongside4);
            _ -> skipped
        end,
    ok = socket:close(Alongside4),
    ok = socket:close(Only6),
    case V4AlongsideBind of
        {error, eaddrinuse} when Attempts > 1 ->
            v6_only_bind(Attempts - 1);
        _ ->
            {V4AlongsideBind, V4AlongsideListen}
    end.
"#;

/// Observable `socket:info/1` state and counters for the modern socket path.
/// Volatile pids and host-dependent select-state details are reduced to stable
/// predicates, while the public map keys, identity, lifecycle, and successful
/// I/O counters remain exact.
const INFO_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok, L} = socket:open(inet, stream, tcp),
    Open = socket:info(L),
    ok = socket:bind(L, #{family => inet, addr => loopback, port => 0}),
    Bound = socket:info(L),
    ok = socket:listen(L),
    Listening = socket:info(L),
    {ok, #{port := Port}} = socket:sockname(L),
    {ok, C} = socket:open(inet, stream, tcp),
    ok = socket:connect(C, #{family => inet, addr => loopback, port => Port}),
    {ok, A} = socket:accept(L),
    ok = socket:send(C, <<1,2,3,4>>),
    {ok, <<1,2,3,4>>} = socket:recv(A, 4),
    Client = socket:info(C),
    Accepted = socket:info(A),
    Listener = socket:info(L),
    {ok, U} = socket:open(inet6, dgram, udp),
    Udp = socket:info(U),
    Bad = try socket:info({'$socket', make_ref()})
          catch error:badarg -> badarg;
                Class:Reason -> {Class, Reason}
          end,
    Keys = lists:sort([counters, ctype, domain, num_acceptors, num_readers,
                       num_writers, owner, protocol, rstates, type, wstates]),
    CC = maps:get(counters, Client),
    AC = maps:get(counters, Accepted),
    LC = maps:get(counters, Listener),
    Result =
        {lists:sort(maps:keys(Open)) =:= Keys,
         {maps:get(domain, Open), maps:get(type, Open),
          maps:get(protocol, Open), maps:get(owner, Open) =:= self(),
          maps:get(ctype, Open), maps:get(rstates, Open), maps:get(wstates, Open)},
         lists:member(bound, maps:get(rstates, Bound)),
         lists:member(listening, maps:get(rstates, Listening)),
         lists:member(connected, maps:get(wstates, Client)),
         {maps:get(write_byte, CC), maps:get(write_pkg, CC),
          maps:get(write_pkg_max, CC)},
         {maps:get(read_byte, AC), maps:get(read_pkg, AC),
          maps:get(read_pkg_max, AC)},
         maps:get(owner, Accepted) =:= self(),
         maps:get(acc_success, LC),
         {maps:get(num_acceptors, Open), maps:get(num_readers, Open),
          maps:get(num_writers, Open)},
         {maps:get(domain, Udp), maps:get(type, Udp),
          maps:get(protocol, Udp), maps:get(owner, Udp) =:= self()},
         Bad},
    ok = socket:close(U), ok = socket:close(A),
    ok = socket:close(C), ok = socket:close(L),
    io:format("socket_info=~0p~n", [Result]),
    halt(0).
"#;

/// Global host metadata and live descriptor counters from `socket:info/0`.
/// Backend names and toggle values describe the implementation, so the probe
/// checks their public types while comparing the host IOV limit and every
/// descriptor counter exactly across the full socket lifecycle.
const GLOBAL_INFO_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    CounterKeys = [num_cnt_bits, num_sockets,
                   num_tdgrams, num_tstreams, num_tseqpkgs,
                   num_dlocal, num_dinet, num_dinet6,
                   num_pip, num_ptcp, num_pudp, num_psctp],
    Counters = fun() ->
        C = maps:get(counters, socket:info()),
        [maps:get(K, C) || K <- CounterKeys]
    end,
    SI0 = socket:info(),
    PI0 = prim_socket:info(),
    BoolKeys = [debug, socket_debug, eei, use_registry, iow],
    Backend = maps:get(io_backend, SI0),
    LoadResult = maps:get(load_nif_result, SI0),
    ValidLoadResult =
        case LoadResult of
            undefined -> true;
            ok -> true;
            {error, _} -> true;
            _ -> false
        end,
    Host =
        {lists:sort(maps:keys(SI0)),
         lists:sort(maps:keys(PI0)),
         lists:sort(maps:keys(maps:get(counters, SI0))),
         ValidLoadResult,
         maps:get(iov_max, SI0),
         maps:get(iov_max, SI0) =:= maps:get(iov_max, PI0),
         lists:all(fun(K) -> is_boolean(maps:get(K, SI0)) end, BoolKeys),
         {lists:sort(maps:keys(Backend)),
          is_atom(maps:get(name, Backend))}},
    %% The backend's sctp slot is a BUILD capability, not a version
    %% contract: the same pinned OTP reports `undefined` without libsctp
    %% at build time and a capability map with it. Print it separately so
    %% the strict differential stays build-independent.
    SctpSlot =
        case maps:get(sctp, Backend) of
            undefined -> absent;
            M when is_map(M) -> supported;
            Other -> {unexpected, Other}
        end,
    Zero = Counters(),
    {ok, L} = socket:open(inet, stream, tcp),
    Open = Counters(),
    ok = socket:bind(L, #{family => inet, addr => loopback, port => 0}),
    ok = socket:listen(L),
    {ok, #{port := Port}} = socket:sockname(L),
    {ok, C} = socket:open(inet, stream, tcp),
    ok = socket:connect(C, #{family => inet, addr => loopback, port => Port}),
    {ok, A} = socket:accept(L),
    {ok, U} = socket:open(inet6, dgram, udp),
    Live = Counters(),
    ok = socket:send(C, <<1,2,3,4>>),
    {ok, <<1,2,3,4>>} = socket:recv(A, 4),
    AfterIo = Counters(),
    ok = socket:close(A),
    ClosedOne = Counters(),
    ok = socket:close(C), ok = socket:close(L), ok = socket:close(U),
    ClosedAll = Counters(),
    io:format("socket_global_info=~0p~n",
              [{Host, Zero, Open, Live, AfterIo, ClosedOne, ClosedAll}]),
    io:format("socket_global_load_result=~0p~n", [LoadResult]),
    io:format("socket_sctp_backend=~0p~n", [SctpSlot]),
    halt(0).
"#;

/// Public capability queries. The `common` line contains the stable part that
/// must match OTP exactly; `dream_contract` describes DREAM's deliberately
/// smaller positive set for flags, ioctls and options. Protocol names are
/// host number mappings, so their complete set belongs to the paired oracle.
const SUPPORTS_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    PairList = fun(L) ->
        is_list(L) andalso
            lists:all(fun({_, B}) when is_boolean(B) -> true;
                         (_) -> false
                      end, L)
    end,
    S0 = socket:supports(),
    Common =
        {lists:sort([K || {K, _} <- S0]),
         lists:all(fun({_, V}) -> is_boolean(V) orelse is_list(V);
                      (_) -> false
                   end, S0),
         PairList(socket:supports(protocols)),
         lists:sort([Name || {Name, true} <- socket:supports(protocols)]),
         socket:is_supported(protocols, sctp),
         PairList(socket:supports(options)),
         PairList(socket:supports(options, socket)),
         socket:supports(unknown),
         socket:supports(options, unknown),
         socket:is_supported(ipv6),
         socket:is_supported(protocols),
         socket:is_supported(protocols, tcp),
         socket:is_supported(protocols, udp),
         socket:is_supported(protocols, unknown),
         socket:is_supported(options, {socket, reuseaddr}),
         socket:is_supported(options, {otp, domain}),
         socket:is_supported(msg_flags, unknown)},
    io:format("supports_common=~0p~n", [Common]),
    io:format("supports_sendfile=~0p~n",
              [{proplists:get_value(sendfile, S0),
                socket:is_supported(sendfile)}]),
    %% is_supported(sctp) is a BUILD capability of the host's OTP compile
    %% (libsctp present or not), not a version contract; print it on its
    %% own line so the strict differential stays build-independent.
    io:format("supports_sctp=~0p~n", [socket:is_supported(sctp)]),
    True = fun(L) -> lists:sort([K || {K, true} <- L]) end,
    DreamContract =
        {{socket:is_supported(ipv6), socket:is_supported(local),
          socket:is_supported(netns), socket:is_supported(sendfile)},
         True(socket:supports(options)),
         True(socket:supports(options, socket)),
         True(socket:supports(options, ip)),
         True(socket:supports(options, ipv6)),
         lists:sort(socket:supports(msg_flags)),
         lists:sort(socket:supports(ioctl_requests)),
         lists:sort(socket:supports(ioctl_flags)),
         socket:is_supported(options, {socket, keepalive}),
         socket:is_supported(msg_flags, peek),
         socket:is_supported(ioctl_requests, nread)},
    io:format("dream_contract=~0p~n", [DreamContract]),
    halt(0).
"#;

/// Public socket-registry enumeration and monitoring. References are reduced
/// to predicates and matching `DOWN` reasons so the line remains stable across
/// VMs while still exercising the real registry process and socket handles.
const REGISTRY_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell +S 2
main(_) ->
    Catch = fun(F) ->
        try F()
        catch Class:Reason -> {caught, Class, Reason}
        end
    end,
    Base = length(socket:which_sockets()),
    DefaultRegistry = maps:get(use_registry, socket:info()),
    ok = socket:use_registry(false),
    DisabledRegistry = maps:get(use_registry, socket:info()),
    {ok, GlobalHiddenSocket} = socket:open(inet, dgram, udp),
    GlobalHidden =
        lists:member(GlobalHiddenSocket, socket:which_sockets()),
    ok = socket:close(GlobalHiddenSocket),
    ok = socket:use_registry(true),
    RestoredRegistry = maps:get(use_registry, socket:info()),
    GlobalToggle =
        {DefaultRegistry, DisabledRegistry, GlobalHidden, RestoredRegistry},

    {ok, HiddenSocket} =
        socket:open(inet, stream, tcp, #{use_registry => false}),
    Hidden =
        {length(socket:which_sockets()) - Base,
         lists:member(HiddenSocket, socket:which_sockets()),
         socket:getopt(HiddenSocket, {otp, use_registry})},
    HiddenMonitor = socket:monitor(HiddenSocket),
    Activated =
        {is_reference(HiddenMonitor),
         lists:member(HiddenSocket, socket:which_sockets()),
         socket:getopt(HiddenSocket, {otp, use_registry}),
         socket:cancel_monitor(HiddenMonitor)},
    ok = socket:close(HiddenSocket),
    CanceledDown =
        receive
            {'DOWN', HiddenMonitor, socket, HiddenSocket, _} -> unexpected
        after 0 -> none
        end,

    {ok, Listener} =
        socket:open(inet, stream, tcp, #{use_registry => false}),
    ok = socket:bind(
           Listener, #{family => inet, addr => loopback, port => 0}),
    ok = socket:listen(Listener),
    {ok, #{port := ListenerPort}} = socket:sockname(Listener),
    {ok, Client} =
        socket:open(inet, stream, tcp, #{use_registry => false}),
    ok = socket:connect(
           Client,
           #{family => inet, addr => loopback, port => ListenerPort}),
    {ok, Accepted} = socket:accept(Listener),
    AcceptedHidden =
        {socket:getopt(Accepted, {otp, use_registry}),
         lists:member(Accepted, socket:which_sockets())},
    AcceptedMonitor = socket:monitor(Accepted),
    AcceptedActivated =
        {lists:member(Accepted, socket:which_sockets()),
         socket:cancel_monitor(AcceptedMonitor)},
    ok = socket:close(Accepted),
    ok = socket:close(Client),
    ok = socket:close(Listener),

    {ok, Socket} = socket:open(inet, dgram, udp),
    Filters =
        {lists:member(Socket, socket:which_sockets()),
         lists:member(Socket, socket:which_sockets(inet)),
         lists:member(Socket, socket:which_sockets(dgram)),
         lists:member(Socket, socket:which_sockets(udp)),
         lists:member(Socket, socket:which_sockets(self())),
         lists:member(
           Socket,
           socket:which_sockets(
             fun(Info) -> maps:get(protocol, Info) =:= udp end)),
         lists:member(Socket, socket:which_sockets(fun(_) -> false end))},
    Monitor = socket:monitor(Socket),
    Parent0 = self(),
    Watcher = spawn(
                fun() ->
                    WatcherMonitor = socket:monitor(Socket),
                    Parent0 ! {watching, self(), WatcherMonitor},
                    receive stop -> ok end
                end),
    receive {watching, Watcher, WatcherMonitor} -> ok end,
    WatcherBefore =
        {socket:cancel_monitor(WatcherMonitor),
         socket_registry:number_of_monitors(),
         length(socket_registry:which_monitors(Watcher))},
    Watcher ! stop,
    WaitForCleanup =
        fun Wait(0) -> timeout;
            Wait(N) ->
                case socket_registry:number_of_monitors() of
                    1 -> clean;
                    _ -> receive after 10 -> Wait(N - 1) end
                end
        end,
    WatcherAfter = WaitForCleanup(100),
    ok = socket:close(Socket),
    AfterClose =
        {socket:cancel_monitor(Monitor),
         lists:member(Socket, socket:which_sockets())},
    Closed =
        receive
            {'DOWN', Monitor, socket, Socket, Reason} -> {'DOWN', Reason}
        after 1000 -> timeout
        end,
    ClosedMonitor = socket:monitor(Socket),
    ClosedAgain =
        receive
            {'DOWN', ClosedMonitor, socket, Socket, Reason2} ->
                {'DOWN', Reason2}
        after 1000 -> timeout
        end,
    Errors =
        {Catch(fun() -> socket:which_sockets(bogus) end),
         Catch(fun() -> socket:monitor(bogus) end),
         socket:cancel_monitor(make_ref())},

    Parent = self(),
    Owner = spawn(
              fun() ->
                  {ok, Owned} = socket:open(inet, dgram, udp),
                  Parent ! {owned, Owned, self()},
                  receive stop -> ok end
              end),
    receive {owned, OwnedSocket, Owner} -> ok end,
    OwnerMonitor = socket:monitor(OwnedSocket),
    OwnerBefore =
        lists:member(OwnedSocket, socket:which_sockets(Owner)),
    Owner ! stop,
    OwnerDown =
        receive
            {'DOWN', OwnerMonitor, socket, OwnedSocket, OwnerReason} ->
                {'DOWN', OwnerReason}
        after 1000 -> timeout
        end,
    OwnerAfter =
        {lists:member(OwnedSocket, socket:which_sockets()),
         socket:cancel_monitor(OwnerMonitor)},

    io:format(
      "socket_registry=~0p~n",
      [{GlobalToggle, Hidden, Activated, CanceledDown,
        {AcceptedHidden, AcceptedActivated}, Filters,
        {WatcherBefore, WatcherAfter},
        is_reference(Monitor), Closed, AfterClose,
        is_reference(ClosedMonitor), ClosedAgain, Errors,
        OwnerBefore, OwnerDown, OwnerAfter}]),
    halt(0).
"#;

fn write_probe(name: &str, body: &str) -> TempFile {
    executable_tempfile(name, ".escript", body)
}

fn line_starting<'a>(stdout: &'a str, prefix: &str) -> Option<&'a str> {
    stdout.lines().find(|l| l.starts_with(prefix))
}

fn dream_line(script: &Path, prefix: &str) -> Option<String> {
    let out = Command::new(support::dream_bin())
        .arg("escript")
        .arg(script)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dreamvm escript");
    let s = String::from_utf8_lossy(&out.stdout);
    let line = line_starting(&s, prefix).map(str::to_string);
    if line.is_none() {
        eprintln!(
            "dreamvm probe produced no {prefix:?} line (status {}):\nstdout:\n{}\nstderr:\n{}",
            out.status,
            s,
            String::from_utf8_lossy(&out.stderr)
        );
    }
    line
}

fn otp_line(otp_root: &Path, script: &Path, prefix: &str) -> Option<String> {
    let out = Command::new(support::tool_bin(otp_root, "escript"))
        .arg(script)
        .output()
        .expect("spawn OTP escript");
    let s = String::from_utf8_lossy(&out.stdout);
    line_starting(&s, prefix).map(str::to_string)
}

/// The native `socket:*` TCP round-trip must deliver the sent bytes and copy
/// the listener's OTP receive-buffer setting to the accepted child, matching
/// The pinned OTP.
#[test]
fn dream_socket_module_tcp_roundtrip_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP");
        return;
    };
    let script = write_probe("dream-socket-tcp", TCP_PROBE);
    let otp = otp_line(&otp_root, &script, "tcp_roundtrip=");
    let dream = dream_line(&script, "tcp_roundtrip=");

    assert_eq!(
        otp.as_deref(),
        Some("tcp_roundtrip={<<\"hello-esock\">>,{ok,{2,4096}}}"),
        "sanity: pinned OTP socket:* TCP/accept baseline changed"
    );
    assert_eq!(
        dream, otp,
        "DREAM socket:* TCP round-trip diverged from the pinned OTP:\n  \
         dream={dream:?}\n  otp={otp:?}"
    );
}

/// The modern local-domain stream surface must preserve pathname and abstract
/// addresses, unnamed peer endpoints, metadata, options, I/O, shutdown, and
/// backpressured sendfile continuation/cancellation behavior from the pinned
/// OTP host.
#[test]
fn dream_socket_local_stream_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP");
        return;
    };
    let script = write_probe("dream-socket-local-stream", LOCAL_STREAM_PROBE);
    let otp = otp_line(&otp_root, &script, "local_stream=");
    let dream = dream_line(&script, "local_stream=");

    let otp_line = otp
        .as_deref()
        .expect("OTP must print the local stream contract");
    assert!(
        otp_line.starts_with("local_stream={true,"),
        "sanity: pinned OTP no longer advertises local sockets: {otp_line}"
    );
    assert!(
        otp_line.contains("{ok,default}") && otp_line.contains("{local,stream,ip}"),
        "sanity: pinned OTP local protocol metadata changed: {otp_line}"
    );
    assert!(
        otp_line.contains("{{ok,21},{ok,21},")
            && otp_line.contains("{true,true,true,true,true,ok,clean}"),
        "sanity: pinned OTP local sendfile/shutdown behavior changed: {otp_line}"
    );
    assert_eq!(
        dream, otp,
        "DREAM modern local stream behavior diverged from the pinned OTP:\n  \
         dream={dream:?}\n  otp={otp:?}"
    );
}

/// The native `socket:*` UDP round-trip (`sendto`/`recvfrom`) must deliver the
/// datagram and report the source address identically on DREAM and the pinned OTP.
#[test]
fn dream_socket_module_udp_roundtrip_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP");
        return;
    };
    let script = write_probe("dream-socket-udp", UDP_PROBE);
    let otp = otp_line(&otp_root, &script, "udp_roundtrip=");
    let dream = dream_line(&script, "udp_roundtrip=");

    assert_eq!(
        otp.as_deref(),
        Some("udp_roundtrip={{127,0,0,1},<<\"ping-esock\">>}"),
        "sanity: pinned OTP socket:* UDP round-trip baseline changed"
    );
    assert_eq!(
        dream, otp,
        "DREAM socket:* UDP round-trip diverged from the pinned OTP:\n  \
         dream={dream:?}\n  otp={otp:?}"
    );
}

/// A UDP socket becomes host-bound on its first `sendto`, without requiring a
/// preceding `socket:bind/2`. Its assigned source port must be observable and
/// reusable for replies while the esock state lists retain OTP's native shape.
#[test]
fn dream_socket_unbound_sendto_implicitly_binds_like_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP");
        return;
    };
    let script = write_probe("dream-socket-unbound-sendto", UNBOUND_SENDTO_PROBE);
    let otp = otp_line(&otp_root, &script, "unbound_sendto=");
    let dream = dream_line(&script, "unbound_sendto=");

    let expected = "unbound_sendto={ok,{{0,0,0,0},0,[],[]},{{0,0,0,0},true,true,[],[]},{<<\"auto\">>,{127,0,0,1},true},{error,einval}}";
    assert_eq!(
        otp.as_deref(),
        Some(expected),
        "sanity: pinned OTP implicit UDP bind contract changed"
    );
    assert_eq!(
        dream, otp,
        "DREAM first socket:sendto/3 on an unbound UDP socket diverged from the pinned OTP:\n  \
         dream={dream:?}\n  otp={otp:?}"
    );
}

/// Immediate datagram sends must retain OTP's public result and error shapes
/// for nowait, explicit-handle, poll, deadline, and blocking entry modes.
#[test]
fn dream_socket_sendto_modes_match_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP");
        return;
    };
    let script = write_probe("dream-socket-sendto-modes", SENDTO_MODES_PROBE);
    let otp = otp_line(&otp_root, &script, "sendto_modes=");
    let dream = dream_line(&script, "sendto_modes=");

    let expected = "sendto_modes={ok,<<\"nowait\">>,ok,<<\"handle\">>,ok,<<\"zero\">>,ok,<<\"infinity\">>,ok,<<\"deadline\">>,{error,emsgsize},empty}";
    assert_eq!(
        otp.as_deref(),
        Some(expected),
        "sanity: pinned OTP sendto result contract changed"
    );
    assert_eq!(
        dream, otp,
        "DREAM socket:sendto/5 modes diverged from the pinned OTP:\n  \
         dream={dream:?}\n  otp={otp:?}"
    );
}

/// Accept must retain OTP's select lifecycle across every public timeout and
/// handle mode, including cancellation after readiness reached native ingress.
#[test]
fn dream_socket_accept_modes_and_cancellation_match_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP");
        return;
    };
    let script = write_probe("dream-socket-accept-modes", ACCEPT_MODES_PROBE);
    let otp = otp_line(&otp_root, &script, "accept_modes=");
    let dream = dream_line(&script, "accept_modes=");

    let expected = "accept_modes={{error,timeout},true,ok,empty,true,{error,timeout},empty,true,true,true,ok,empty,true,true}";
    assert_eq!(
        otp.as_deref(),
        Some(expected),
        "sanity: pinned OTP accept select contract changed"
    );
    assert_eq!(
        dream, otp,
        "DREAM socket:accept/2 modes diverged from the pinned OTP:\n  \
         dream={dream:?}\n  otp={otp:?}"
    );
}

/// Connect readiness, caller-side finalization, and cancellation must follow
/// OTP's Unix select lifecycle without leaving stale notifications or state.
#[test]
fn dream_socket_connect_modes_and_cancellation_match_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP");
        return;
    };
    let script = write_probe("dream-socket-connect-modes", CONNECT_MODES_PROBE);
    let otp = otp_line(&otp_root, &script, "connect_modes=");
    let dream = dream_line(&script, "connect_modes=");

    let expected = "connect_modes={true,ok,empty,true,true,ok,true,ok,true,ok,empty,true}";
    assert_eq!(
        otp.as_deref(),
        Some(expected),
        "sanity: pinned OTP connect select contract changed"
    );
    assert_eq!(
        dream, otp,
        "DREAM socket:connect/3 modes diverged from the pinned OTP:\n  \
         dream={dream:?}\n  otp={otp:?}"
    );
}

/// `recvfrom` must use OTP's Unix select protocol for every timeout/handle
/// mode, including cancellation after readiness has raced into the mailbox.
#[test]
fn dream_socket_recvfrom_modes_and_cancellation_match_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP");
        return;
    };
    let script = write_probe("dream-socket-recvfrom-modes", RECVFROM_MODES_PROBE);
    let otp = otp_line(&otp_root, &script, "recvfrom_modes=");
    let dream = dream_line(&script, "recvfrom_modes=");

    let expected = "recvfrom_modes={{error,timeout},true,ok,empty,<<1,2,3,4>>,{error,timeout},empty,true,<<\"live\">>,<<\"wait\">>,ok,empty,<<\"race\">>}";
    assert_eq!(
        otp.as_deref(),
        Some(expected),
        "sanity: pinned OTP recvfrom select contract changed"
    );
    assert_eq!(
        dream, otp,
        "DREAM socket:recvfrom/4 modes diverged from the pinned OTP:\n  \
         dream={dream:?}\n  otp={otp:?}"
    );
}

/// Stream receives must retain OTP's select lifecycle across every public
/// timeout/handle mode, including partial data and cancellation after a select
/// notification has raced into the mailbox.
#[test]
fn dream_socket_recv_modes_and_cancellation_match_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP");
        return;
    };
    let script = write_probe("dream-socket-recv-modes", RECV_MODES_PROBE);
    let otp = otp_line(&otp_root, &script, "recv_modes=");
    let dream = dream_line(&script, "recv_modes=");

    let expected = "recv_modes={{error,timeout},true,ok,empty,<<\"data\">>,{error,timeout},empty,true,<<\"live\">>,<<\"wait\">>,ok,empty,<<\"race\">>,<<\"ab\">>,ok,empty,<<\"cd\">>,{error,{timeout,<<\"ab\">>}},empty,true}";
    assert_eq!(
        otp.as_deref(),
        Some(expected),
        "sanity: pinned OTP stream-recv select contract changed"
    );
    assert_eq!(
        dream, otp,
        "DREAM socket:recv/4 modes diverged from the pinned OTP:\n  \
         dream={dream:?}\n  otp={otp:?}"
    );
}

/// Stream sends must make one nonblocking attempt and preserve OTP's partial
/// write continuation, timeout, cancellation, close-abort, and blocking-driver
/// contracts without parking a scheduler thread.
#[test]
fn dream_socket_send_modes_and_cancellation_match_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP");
        return;
    };
    let script = write_probe("dream-socket-send-modes", SEND_MODES_PROBE);
    let otp = otp_line(&otp_root, &script, "send_modes=");
    let dream = dream_line(&script, "send_modes=");

    let expected = "send_modes={ok,true,ok,empty,partial_timeout,empty,true,ok,true,true,ok,empty,true,true,ok,true}";
    assert_eq!(
        otp.as_deref(),
        Some(expected),
        "sanity: pinned OTP stream-send select contract changed"
    );
    assert_eq!(
        dream, otp,
        "DREAM socket:send/4 modes diverged from the pinned OTP:\n  \
         dream={dream:?}\n  otp={otp:?}"
    );
}

/// `socket:shutdown/2` must apply the same directional half-close as OTP,
/// including repeat calls, post-shutdown I/O, invalid arguments, and
/// unconnected-socket errors. It is a synchronous descriptor operation; no
/// select message or scheduler-blocking wait is involved.
#[test]
fn dream_socket_shutdown_directions_match_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP");
        return;
    };
    let script = write_probe("dream-socket-shutdown", SHUTDOWN_PROBE);
    let otp = otp_line(&otp_root, &script, "socket_shutdown=");
    let dream = dream_line(&script, "socket_shutdown=");

    let expected = "socket_shutdown={{{caught,error,{invalid,{how,bogus}}},{caught,error,{invalid,{how,bogus}}}},{error,closed},{ok,ok,{error,closed},ok,{ok,<<\"out\">>},ok,{ok,<<\"in\">>},true},{ok,ok,{error,epipe},{error,closed},ok,{ok,<<\"in\">>}},{ok,ok,{error,closed},{error,epipe},{error,closed}},[{error,enotconn},{error,enotconn},{error,enotconn}],[{error,enotconn},{error,enotconn},{error,enotconn}]}";
    assert_eq!(
        otp.as_deref(),
        Some(expected),
        "sanity: pinned OTP socket shutdown contract changed"
    );
    assert_eq!(
        dream, otp,
        "DREAM socket:shutdown/2 diverged from the pinned OTP:\n  \
         dream={dream:?}\n  otp={otp:?}"
    );
}

/// The `gen_tcp {inet_backend, socket}` connect/accept/send/recv round-trip
/// must work and be byte-identical on DREAM and the pinned OTP through the
/// requested socket backend.
#[test]
fn dream_gen_tcp_inet_backend_socket_roundtrip_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP");
        return;
    };
    let script = write_probe("dream-socket-backend", BACKEND_PROBE);
    let otp = otp_line(&otp_root, &script, "backend_roundtrip=");
    let dream = dream_line(&script, "backend_roundtrip=");

    assert_eq!(
        otp.as_deref(),
        Some("backend_roundtrip=<<\"hello-sock\">>"),
        "sanity: pinned OTP {{inet_backend, socket}} round-trip baseline changed"
    );
    assert_eq!(
        dream, otp,
        "DREAM gen_tcp {{inet_backend, socket}} round-trip diverged from the pinned OTP:\n  \
         dream={dream:?}\n  otp={otp:?}"
    );
}

#[test]
fn dream_gen_tcp_backend_selection_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP");
        return;
    };
    let script = write_probe("dream-tcp-backend-selection", BACKEND_SELECTION_PROBE);
    let otp = otp_line(&otp_root, &script, "backend_selection=");
    let dream = dream_line(&script, "backend_selection=");
    assert_eq!(
        otp.as_deref(),
        Some(
            "backend_selection={{inet,<<\"hello-sock\">>},{socket,<<\"hello-sock\">>},{caught,error,function_clause}}"
        ),
        "pinned OTP backend selection baseline changed"
    );
    assert_eq!(dream, otp, "TCP backend selection diverged from OTP");
}

/// Domain, type, protocol, and ordinary option validation must match the
/// pinned OTP host. In particular, a stream/UDP or datagram/TCP combination
/// must report `eprotonosupport` instead of silently opening the default
/// protocol for the type.
#[test]
fn dream_socket_open_matrix_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP");
        return;
    };
    let script = write_probe("dream-socket-open-matrix", OPEN_MATRIX_PROBE);
    let otp = otp_line(&otp_root, &script, "open_matrix=");
    let dream = dream_line(&script, "open_matrix=");

    let otp_line = otp.as_deref().expect("OTP must print open matrix");
    assert!(
        otp_line.contains("{udp,{error,eprotonosupport}}"),
        "sanity: OTP stream/UDP rejection changed: {otp_line}"
    );
    assert!(
        otp_line.contains("{unknown_protocol,{error,{invalid,{protocol,unknown_protocol}}}}"),
        "sanity: OTP unknown-protocol rejection changed: {otp_line}"
    );
    assert!(
        otp_line.contains("{#{netns => \"/nonexistent/netns\"},{error,enoent}}"),
        "sanity: OTP missing-namespace open changed: {otp_line}"
    );
    assert!(
        otp_line.contains("[{unaligned_missing,{error,enoent}},{too_long,{error,enametoolong}}]"),
        "sanity: OTP binary namespace path handling changed: {otp_line}"
    );
    assert_eq!(
        dream, otp,
        "DREAM socket:open/4 validation diverged from the pinned OTP:\n  \
         dream={dream:?}\n  otp={otp:?}"
    );
}

/// Common descriptor-backed options must use the operating system rather than
/// a shadow metadata map. That includes host-normalized buffer sizes, linger's
/// public map form, listener inheritance, validation, and closed descriptors.
#[test]
fn dream_socket_host_options_match_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP");
        return;
    };
    let script = write_probe("dream-socket-host-options", HOST_OPTIONS_PROBE);
    let otp = otp_line(&otp_root, &script, "socket_host_options=");
    let dream = dream_line(&script, "socket_host_options=");

    let otp_line = otp.as_deref().expect("OTP must print host option contract");
    assert!(
        otp_line.contains("{{ok,{ok,true,true,true}}"),
        "sanity: OTP buffer option contract changed: {otp_line}"
    );
    assert!(
        otp_line.contains("#{linger => 2,onoff => true}"),
        "sanity: OTP linger option contract changed: {otp_line}"
    );
    assert!(
        otp_line.contains(",{ok,true,true},{true,true,true},{true,true,true,false},{{error,closed},{error,closed}}}"),
        "sanity: OTP ownership/inheritance/capability/close contract changed: {otp_line}"
    );
    assert_eq!(
        dream, otp,
        "DREAM common socket options diverged from the pinned OTP:\n  \
         dream={dream:?}\n  otp={otp:?}"
    );
}

/// Packet lifetime options must reach the live host descriptor, advertise the
/// capability, and preserve OTP's validation and readback behavior.
#[test]
fn dream_socket_packet_lifetime_options_match_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP");
        return;
    };
    let script = write_probe(
        "dream-socket-packet-lifetime-options",
        PACKET_LIFETIME_OPTIONS_PROBE,
    );
    let otp = otp_line(&otp_root, &script, "packet_lifetime_options=");
    let dream = dream_line(&script, "packet_lifetime_options=");

    let otp_line = otp
        .as_deref()
        .expect("OTP must print packet-lifetime option contract");
    assert!(
        otp_line.contains("{true,{ok,64},ok,{ok,42},{error,einval},{ok,42}"),
        "sanity: OTP IPv4 TTL contract changed: {otp_line}"
    );
    assert!(
        otp_line.contains("{true,{ok,64},ok,{ok,37},ok,{ok,64}"),
        "sanity: OTP IPv6 hop-limit contract changed: {otp_line}"
    );
    assert_eq!(
        dream, otp,
        "DREAM packet-lifetime socket options diverged from the pinned OTP:\n  \
         dream={dream:?}\n  otp={otp:?}"
    );
}

/// IPv4 traffic-class controls must support every public OTP value form,
/// report the live host value, and retain it across other option writes.
#[test]
fn dream_socket_traffic_class_options_match_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP");
        return;
    };
    let script = write_probe(
        "dream-socket-traffic-class-options",
        TRAFFIC_CLASS_OPTIONS_PROBE,
    );
    let otp = otp_line(&otp_root, &script, "traffic_class_options=");
    let dream = dream_line(&script, "traffic_class_options=");

    let otp_line = otp
        .as_deref()
        .expect("OTP must print traffic-class option contract");
    assert!(
        otp_line.starts_with("traffic_class_options={true,{ok,0,routine,default,cs0}"),
        "sanity: OTP traffic-class default/capability changed: {otp_line}"
    );
    assert!(
        otp_line.contains("{ok,184,5,12,ef}"),
        "sanity: OTP DSCP encoding changed: {otp_line}"
    );
    assert_eq!(
        dream, otp,
        "DREAM traffic-class socket options diverged from the pinned OTP:\n  \
         dream={dream:?}\n  otp={otp:?}"
    );
}

/// Modern IPv6 traffic-class and multicast controls are descriptor-backed:
/// ordinary options round-trip through the live socket, membership joins reach
/// the kernel, and every value form keeps `socket`'s public validation and
/// set-only readback shapes.
#[test]
fn dream_socket_ipv6_modern_options_match_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP");
        return;
    };
    let script = write_probe(
        "dream-socket-ipv6-modern-options",
        IPV6_MODERN_OPTIONS_PROBE,
    );
    let otp = otp_line(&otp_root, &script, "ipv6_modern_options=");
    let dream = dream_line(&script, "ipv6_modern_options=");

    let otp_line = otp
        .as_deref()
        .expect("OTP must print IPv6 modern-socket option contract");
    assert!(
        otp_line.starts_with("ipv6_modern_options={{true,true,true,true,true,true}"),
        "sanity: OTP IPv6 modern-option capability set changed: {otp_line}"
    );
    assert!(
        otp_line.contains("{{ok,0},ok,{ok,96},ok,{ok,0},{error,einval}"),
        "sanity: OTP IPv6 tclass live round-trip changed: {otp_line}"
    );
    assert!(
        otp_line.contains("{{ok,true},ok,{ok,false},ok,{ok,true}"),
        "sanity: OTP IPv6 multicast_loop live round-trip changed: {otp_line}"
    );
    assert!(
        otp_line.contains("{ok,{error,{invalid,{socket_option,{ipv6,add_membership}}}},ok,"),
        "sanity: OTP IPv6 membership set/set-only-readback changed: {otp_line}"
    );
    assert_eq!(
        dream, otp,
        "DREAM IPv6 modern-socket options diverged from the pinned OTP:\n  \
         dream={dream:?}\n  otp={otp:?}"
    );
}

/// Modern IPv6 receive/ancillary controls: the receive-enable setopts are live,
/// and enabling them makes `socket:recvmsg` deliver the kernel's control
/// messages in OTP's `#{level, type, data, value}` shape. This proves real
/// ancillary delivery, not a descriptor round-trip, and pins `recvmsg`'s
/// message-map, `ctrl`-list, and `addr`/`flags` shapes to pinned OTP.
#[test]
fn dream_socket_ipv6_recvmsg_ancillary_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP");
        return;
    };
    let script = write_probe(
        "dream-socket-ipv6-recvmsg-ancillary",
        IPV6_RECVMSG_ANCILLARY_PROBE,
    );
    let otp = otp_line(&otp_root, &script, "recvmsg_ancillary=");
    let dream = dream_line(&script, "recvmsg_ancillary=");

    let otp_line = otp
        .as_deref()
        .expect("OTP must print IPv6 recvmsg ancillary contract");
    assert!(
        otp_line.starts_with("recvmsg_ancillary={{true,true,true,true,true}"),
        "sanity: OTP IPv6 recv-ancillary capability set changed: {otp_line}"
    );
    assert!(
        otp_line.contains("{{ok,false},ok,{ok,true},ok,{ok,false},ok,{error,enoprotoopt},ok,"),
        "sanity: OTP recv-enable setopt/getopt + hoplimit-enoprotoopt contract changed: {otp_line}"
    );
    assert!(
        otp_line.contains("{data,<<96,0,0,0>>},{level,ipv6},{type,tclass},{value,96}"),
        "sanity: OTP recvmsg tclass ancillary delivery changed: {otp_line}"
    );
    assert!(
        otp_line.contains("{type,pktinfo},{value,[{addr,{0,0,0,0,0,0,0,1}},{ifindex,1}]}"),
        "sanity: OTP recvmsg pktinfo ancillary delivery changed: {otp_line}"
    );
    assert_eq!(
        dream, otp,
        "DREAM IPv6 recvmsg ancillary delivery diverged from the pinned OTP:\n  \
         dream={dream:?}\n  otp={otp:?}"
    );
}

/// Modern IPv6 send-side ancillary: `socket:sendmsg` encodes the `ctrl` list
/// into cmsg on the sendmsg(2) call, so a datagram carries its traffic class
/// and hop limit outbound and the receiver's `recvmsg` sees them. Proves the
/// live send-side encoding (both value and data ctrl forms) plus OTP's
/// validation shapes, against pinned OTP.
#[test]
fn dream_socket_ipv6_sendmsg_ancillary_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP");
        return;
    };
    let script = write_probe(
        "dream-socket-ipv6-sendmsg-ancillary",
        IPV6_SENDMSG_ANCILLARY_PROBE,
    );
    let otp = otp_line(&otp_root, &script, "sendmsg_ancillary=");
    let dream = dream_line(&script, "sendmsg_ancillary=");

    let otp_line = otp
        .as_deref()
        .expect("OTP must print IPv6 sendmsg ancillary contract");
    assert!(
        otp_line.starts_with("sendmsg_ancillary={ok,{error,{invalid,{protocol,bogus}}}"),
        "sanity: OTP sendmsg success + unknown-protocol-level error changed: {otp_line}"
    );
    assert!(
        otp_line.contains(
            "{error,{invalid,{msg,ctrl,[{ctrl,[[{level,ipv6},{type,tclass},{value,bad}]]}]}}}"
        ),
        "sanity: OTP sendmsg un-encodable ctrl-value error shape changed: {otp_line}"
    );
    assert!(
        otp_line.contains("{data,<<96,0,0,0>>},{level,ipv6},{type,tclass},{value,96}"),
        "sanity: OTP sendmsg-encoded tclass did not arrive via recvmsg: {otp_line}"
    );
    assert_eq!(
        dream, otp,
        "DREAM IPv6 sendmsg ancillary encoding diverged from the pinned OTP:\n  \
         dream={dream:?}\n  otp={otp:?}"
    );
}

/// `socket:recvmmsg/6` must return OTP's list of per-message maps -- one
/// `#{iov, ctrl, addr, flags}` per datagram received in the single call -- with
/// each message carrying its own decoded ancillary and truncation flags. This
/// pins the multi-message list shape, per-message ctrl decode, and short-buffer
/// truncation to pinned OTP.
#[test]
fn dream_socket_recvmmsg_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP");
        return;
    };
    let script = write_probe("dream-socket-recvmmsg", RECVMMSG_PROBE);
    let otp = otp_line(&otp_root, &script, "recvmmsg=");
    let dream = dream_line(&script, "recvmmsg=");

    let otp_line = otp
        .as_deref()
        .expect("OTP must print the recvmmsg multi-message contract");
    assert!(
        otp_line.starts_with("recvmmsg={3,"),
        "sanity: OTP recvmmsg did not return all three datagrams in one call: {otp_line}"
    );
    assert!(
        otp_line.contains("{iov,[<<\"m1\">>]}") && otp_line.contains("{iov,[<<\"m3\">>]}"),
        "sanity: OTP recvmmsg did not carry each datagram's payload: {otp_line}"
    );
    assert!(
        otp_line.contains("{level,ipv6},{type,tclass},{value,96}"),
        "sanity: OTP recvmmsg did not decode per-message tclass ancillary: {otp_line}"
    );
    assert!(
        otp_line.contains("{flags,[trunc]}") && otp_line.contains("{iov,[<<\"he\">>]}"),
        "sanity: OTP recvmmsg short-buffer truncation changed: {otp_line}"
    );
    assert_eq!(
        dream, otp,
        "DREAM recvmmsg multi-message delivery diverged from the pinned OTP:\n  \
         dream={dream:?}\n  otp={otp:?}"
    );
}

/// Listener topology options must change the host's binding behavior, remain
/// available to non-owners, and carry the same descriptor state through
/// accept as the pinned OTP implementation.
#[test]
fn dream_socket_listener_topology_options_match_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP");
        return;
    };
    let script = write_probe(
        "dream-socket-listener-topology-options",
        LISTENER_TOPOLOGY_OPTIONS_PROBE,
    );
    let otp = otp_line(&otp_root, &script, "listener_topology_options=");
    let dream = dream_line(&script, "listener_topology_options=");

    let otp_line = otp
        .as_deref()
        .expect("OTP must print listener topology option contract");
    assert!(
        otp_line.contains("{{error,enoprotoopt},{error,enotsup}}"),
        "sanity: OTP v6only wrong-family errors changed: {otp_line}"
    );
    assert!(
        otp_line.contains(",{ok,ok},{{error,closed},"),
        "sanity: OTP IPv6-only binding/close behavior changed: {otp_line}"
    );
    if cfg!(all(
        unix,
        not(any(
            target_os = "solaris",
            target_os = "illumos",
            target_os = "cygwin"
        ))
    )) {
        assert!(
            otp_line.contains(",{ok,ok},{ok,ok},{{error,closed},{error,closed}},"),
            "sanity: OTP reuseport binding/close behavior changed: {otp_line}"
        );
    }
    assert_eq!(
        dream, otp,
        "DREAM listener topology options diverged from the pinned OTP:\n  \
         dream={dream:?}\n  otp={otp:?}"
    );
}

/// `socket:info/1` is an observable runtime contract, not just diagnostic
/// decoration: it identifies the controlling process, lifecycle state, and
/// successful I/O performed through a socket. DREAM must expose the same
/// stable map shape and values as the pinned OTP host.
#[test]
fn dream_socket_info_tracks_live_state_and_io_like_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP");
        return;
    };
    let script = write_probe("dream-socket-info", INFO_PROBE);
    let otp = otp_line(&otp_root, &script, "socket_info=");
    let dream = dream_line(&script, "socket_info=");

    let expected = "socket_info={true,{inet,stream,tcp,true,normal,[],[]},true,true,true,{4,1,4},{4,1,4},true,1,{0,0,0},{inet6,dgram,udp,true},badarg}";
    assert_eq!(
        otp.as_deref(),
        Some(expected),
        "sanity: pinned OTP socket:info/1 contract changed"
    );
    assert_eq!(
        dream, otp,
        "DREAM socket:info/1 diverged from the pinned OTP:\n  dream={dream:?}\n  otp={otp:?}"
    );
}

/// Global socket information is the per-VM view of the modern socket host.
/// It must expose OTP's public map shape and count live descriptors without
/// retaining closed handles or changing counts merely because I/O occurred.
#[test]
fn dream_socket_global_info_tracks_live_descriptors_like_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP");
        return;
    };
    let script = write_probe("dream-socket-global-info", GLOBAL_INFO_PROBE);
    let otp = otp_line(&otp_root, &script, "socket_global_info=");
    let dream = dream_line(&script, "socket_global_info=");
    let dream_load_result = dream_line(&script, "socket_global_load_result=");
    let otp_load_result = otp_line(&otp_root, &script, "socket_global_load_result=");
    let otp_sctp = otp_line(&otp_root, &script, "socket_sctp_backend=");
    let dream_sctp = dream_line(&script, "socket_sctp_backend=");

    let expected = "socket_global_info={{[counters,debug,eei,io_backend,iov_max,iow,load_nif_result,socket_debug,use_registry],[counters,debug,eei,io_backend,iov_max,iow,socket_debug,use_registry],[num_cnt_bits,num_dinet,num_dinet6,num_dlocal,num_pip,num_psctp,num_ptcp,num_pudp,num_sockets,num_tdgrams,num_tseqpkgs,num_tstreams],true,1024,true,true,{[name,sctp],true}},[64,0,0,0,0,0,0,0,0,0,0,0],[64,1,0,1,0,0,1,0,0,1,0,0],[64,4,1,3,0,0,3,1,0,3,1,0],[64,4,1,3,0,0,3,1,0,3,1,0],[64,3,1,2,0,0,2,1,0,2,1,0],[64,0,0,0,0,0,0,0,0,0,0,0]}";
    assert_eq!(
        otp.as_deref(),
        Some(expected),
        "sanity: pinned OTP socket:info/0 contract changed"
    );
    assert_eq!(
        dream, otp,
        "DREAM socket:info/0 diverged from the pinned OTP:\n  dream={dream:?}\n  otp={otp:?}"
    );
    // This slot names the libsctp helper entry points a backend links against
    // (`sctp_bindx`, `sctp_connectx`, `sctp_peeloff`, the address-list
    // accessors), so OTP's answer is a build capability rather than part of the
    // 29.0.5 version contract. It is a narrower question than
    // `socket:supports(sctp)`: DREAM opens and drives SCTP descriptors through
    // plain `socket(2)` and the ordinary send/receive family, linking none of
    // those helpers, so its slot stays `absent` on every host.
    assert!(
        matches!(
            otp_sctp.as_deref(),
            Some("socket_sctp_backend=absent") | Some("socket_sctp_backend=supported")
        ),
        "sanity: OTP sctp backend slot has an unexpected shape: {otp_sctp:?}"
    );
    assert_eq!(
        dream_sctp.as_deref(),
        Some("socket_sctp_backend=absent"),
        "DREAM must not advertise libsctp helper entry points it does not link"
    );
    // `ok` on both engines. This asserted `{error,{load,not_supported}}` while
    // DREAM reported that for a backend that demonstrably worked --
    // `socket:open(inet, seqpacket, sctp)` succeeds and
    // `socket:is_supported(sctp)` answers `true` on the same binary. It was a
    // false negative, and OTP's own suites gate on this field: it skipped
    // `socket_traffic_SUITE` (71 cases) and `socket_sctp_SUITE` (32) outright.
    //
    // The value reports whether a socket backend loaded, not whose. DREAM's is
    // native rather than OTP's NIF, and `prim_socket`'s `on_load/1` commits
    // either way; the result only ever changed what the module *said*.
    assert_eq!(
        dream_load_result.as_deref(),
        otp_load_result.as_deref(),
        "DREAM's socket backend loads, so it must report the same load result \
         as OTP rather than a false negative that skips upstream suites"
    );
}

/// The query surface keeps OTP's public shapes and common answers while
/// reporting DREAM's actual smaller option, flag and ioctl capability set.
/// Protocol queries report known numbers and aliases, not open permissions.
#[test]
fn dream_socket_support_queries_are_shaped_like_otp_and_truthful() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP");
        return;
    };
    let script = write_probe("dream-socket-supports", SUPPORTS_PROBE);
    let otp = otp_line(&otp_root, &script, "supports_common=");
    let dream = dream_line(&script, "supports_common=");
    let dream_contract = dream_line(&script, "dream_contract=");
    let otp_sendfile = otp_line(&otp_root, &script, "supports_sendfile=");
    let dream_sendfile = dream_line(&script, "supports_sendfile=");

    let otp_sctp = otp_line(&otp_root, &script, "supports_sctp=");
    let dream_sctp = dream_line(&script, "supports_sctp=");

    let common = otp.as_deref().expect("OTP must print capability contract");
    assert!(
        common.contains(",true,true,true,true,false,true,false,false}"),
        "sanity: OTP representative capability answers changed: {common}"
    );
    assert_eq!(
        dream, otp,
        "DREAM socket capability query shapes/common answers diverged from the pinned OTP:\n  dream={dream:?}\n  otp={otp:?}"
    );
    assert_eq!(
        otp_sendfile.as_deref(),
        Some("supports_sendfile={true,true}"),
        "sanity: pinned OTP sendfile capability changed"
    );
    assert_eq!(
        dream_sendfile, otp_sendfile,
        "DREAM must advertise its compiled blocking socket sendfile backend"
    );
    // is_supported(sctp) tracks the host OTP's build capability (libsctp at
    // compile time), not the 29.0.5 version contract. DREAM answers from the
    // kernel instead, so its value is a host fact here rather than a constant;
    // `dream_socket_sctp_caps_diff` owns comparing the two runtimes and proving
    // DREAM can open what it claims.
    assert!(
        matches!(
            otp_sctp.as_deref(),
            Some("supports_sctp=true") | Some("supports_sctp=false")
        ),
        "sanity: OTP sctp support answer has an unexpected shape: {otp_sctp:?}"
    );
    assert!(
        matches!(
            dream_sctp.as_deref(),
            Some("supports_sctp=true") | Some("supports_sctp=false")
        ),
        "DREAM sctp support answer has an unexpected shape: {dream_sctp:?}"
    );
    let reuseport = cfg!(all(
        unix,
        not(any(
            target_os = "solaris",
            target_os = "illumos",
            target_os = "cygwin"
        ))
    ));
    let tos = !cfg!(any(
        target_os = "fuchsia",
        target_os = "redox",
        target_os = "solaris",
        target_os = "illumos",
        target_os = "haiku"
    ));
    // Restated here as an independent list, not derived from the host's own
    // tables: the point of this assertion is to fail when DREAM starts
    // advertising a name it does not implement, which a derivation could not
    // catch. Each entry is one option `setopt`/`getopt` really serves.
    let socket_options: Vec<&str> = [
        "acceptconn",
        "bindtodevice",
        "broadcast",
        "debug",
        "domain",
        "dontroute",
        "keepalive",
        "linger",
        "oobinline",
        "passcred",
        "priority",
        "protocol",
        "rcvbuf",
        "rcvlowat",
        "reuseaddr",
        "sndbuf",
        "sndlowat",
        "timestamp",
        "timestampns",
        "type",
    ]
    .into_iter()
    .chain(reuseport.then_some("reuseport"))
    .collect();
    let ip_options: Vec<&str> = [
        "add_membership",
        "add_source_membership",
        "block_source",
        "drop_membership",
        "drop_source_membership",
        "freebind",
        "hdrincl",
        "minttl",
        "msfilter",
        "mtu",
        "mtu_discover",
        "multicast_all",
        "multicast_if",
        "multicast_loop",
        "multicast_ttl",
        "nodefrag",
        "pktinfo",
        "pktoptions",
        "recverr",
        "recvopts",
        "recvorigdstaddr",
        "recvtos",
        "recvttl",
        "retopts",
        "router_alert",
        "transparent",
        "ttl",
        "unblock_source",
    ]
    .into_iter()
    .chain(tos.then_some("tos"))
    .collect();
    let ipv6_options: Vec<&str> = vec![
        "add_membership",
        "addrform",
        "authhdr",
        "drop_membership",
        "dstopts",
        "flowinfo",
        "hoplimit",
        "hopopts",
        "mtu",
        "mtu_discover",
        "multicast_hops",
        "multicast_if",
        "multicast_loop",
        "recverr",
        "recvhoplimit",
        "recvpktinfo",
        "recvtclass",
        "router_alert",
        "rthdr",
        "tclass",
        "unicast_hops",
        "v6only",
    ];
    let sctp_options: Vec<&str> = vec![
        "autoclose",
        "disable_fragments",
        "i_want_mapped_v4_addr",
        "maxseg",
        "nodelay",
    ];
    let tcp_options: Vec<&str> = vec![
        "congestion",
        "cork",
        "keepcnt",
        "keepidle",
        "keepintvl",
        "maxseg",
        "nodelay",
        "user_timeout",
    ];
    let udp_options: Vec<&str> = vec!["cork"];

    /// Render one level's names as the sorted `[a,b,c]` list the probe prints.
    fn level_list(names: &[&str]) -> String {
        let mut names = names.to_vec();
        names.sort_unstable();
        format!("[{}]", names.join(","))
    }
    /// Render the whole `{Level, Opt}` pair list, sorted the way the probe is.
    ///
    /// Sorting the *pair* rather than the rendered text matters: Erlang orders
    /// `{ipv6, mtu}` before `{ipv6, mtu_discover}`, while the rendered strings
    /// put `mtu_discover` first because `_` sorts below `}`.
    fn pair_list(levels: &[(&str, &[&str])]) -> String {
        let mut pairs: Vec<(&str, &str)> = levels
            .iter()
            .flat_map(|(level, names)| names.iter().map(move |name| (*level, *name)))
            .collect();
        pairs.sort_unstable();
        format!(
            "[{}]",
            pairs
                .iter()
                .map(|(level, name)| format!("{{{level},{name}}}"))
                .collect::<Vec<_>>()
                .join(",")
        )
    }

    let option_pairs = pair_list(&[
        ("ip", &ip_options),
        ("ipv6", &ipv6_options),
        ("sctp", &sctp_options),
        ("socket", &socket_options),
        ("tcp", &tcp_options),
        ("udp", &udp_options),
    ]);
    let socket_options = level_list(&socket_options);
    let ip_options = level_list(&ip_options);
    let ipv6_options = level_list(&ipv6_options);
    fn bool_pair_list(pairs: &[(&str, bool)]) -> String {
        let mut pairs = pairs.to_vec();
        pairs.sort_by_key(|(name, _)| *name);
        format!(
            "[{}]",
            pairs
                .iter()
                .map(|(name, supported)| format!("{{{name},{supported}}}"))
                .collect::<Vec<_>>()
                .join(",")
        )
    }

    let linux = cfg!(target_os = "linux");
    // `supports(msg_flags | ioctl_requests | ioctl_flags)` fold `prim_socket`'s
    // name maps, so the probe sorts each pair list to assert the exact capability
    // set independently of VM map iteration order.
    let msg_flags = bool_pair_list(&[
        ("peek", linux),
        ("oob", linux),
        ("notification", false),
        ("nosignal", linux),
        ("errqueue", linux),
        ("eor", linux),
        ("ctrunc", linux),
        ("confirm", linux),
        ("cmsg_cloexec", linux),
        ("dontroute", linux),
        ("trunc", linux),
        ("more", linux),
    ]);
    // Protocol names and aliases are compared with pinned OTP above. They
    // identify known numbers independently of kernel open/build capability.
    // The `ioctl` request and flag tables are the implementation: every name
    // reported supported has a real `ioctl(2)` behind it. `sifnetmask` and
    // `sifhwaddr` are absent because `prim_socket_nif.c` never registers them
    // either, so OTP rejects both as unknown requests.
    let ioctl_requests = if linux {
        bool_pair_list(&[
            ("siftxqlen", true),
            ("sifmtu", true),
            ("sifdstaddr", true),
            ("sifbrdaddr", true),
            ("sifaddr", true),
            ("nread", true),
            ("giftxqlen", true),
            ("gifnetmask", true),
            ("gifname", true),
            ("gifmtu", true),
            ("gifmap", true),
            ("gifindex", true),
            ("gifhwaddr", true),
            ("gifflags", true),
            ("gifdstaddr", true),
            ("gifconf", true),
            ("gifbrdaddr", true),
            ("gifaddr", true),
            ("atmark", true),
            ("sifflags", true),
        ])
    } else {
        "[]".to_string()
    };
    let ioctl_flags = bool_pair_list(&[
        ("promisc", linux),
        ("lower_up", linux),
        ("dynamic", linux),
        ("loopback", linux),
        ("dormant", linux),
        ("link2", false),
        ("pointopoint", linux),
        ("debug", linux),
        ("dying", false),
        ("ppromisc", false),
        ("private", false),
        ("renaming", false),
        ("portsel", linux),
        ("up", linux),
        ("oactive", false),
        ("dhcprunning", false),
        ("automedia", linux),
        ("notrailers", linux),
        ("running", linux),
        ("slave", linux),
        ("noarp", linux),
        ("staticarp", false),
        ("multicast", linux),
        ("monitor", false),
        ("broadcast", linux),
        ("allmulti", linux),
        ("nogroup", false),
        ("cantconfig", false),
        ("echo", linux),
        ("simplex", false),
        ("link0", false),
        ("link1", false),
        ("master", linux),
        ("knowsepoch", false),
    ]);
    let nread_supported = if linux { "true" } else { "false" };
    let expected_contract = format!(
        "dream_contract={{{{true,true,{linux},true}},{option_pairs},{socket_options},{ip_options},{ipv6_options},{msg_flags},{ioctl_requests},{ioctl_flags},true,{},{nread_supported}}}",
        cfg!(target_os = "linux")
    );
    assert_eq!(
        dream_contract.as_deref(),
        Some(expected_contract.as_str()),
        "DREAM must advertise only capabilities backed by its modern socket host"
    );
}

/// Native sockets must participate in OTP's real `socket_registry` process so
/// arbitrary filters, monitor cancellation, close notifications, and owner
/// cleanup retain the public `socket` module's semantics.
#[test]
fn dream_socket_registry_filters_and_monitors_match_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP");
        return;
    };
    let script = write_probe("dream-socket-registry", REGISTRY_PROBE);
    let otp = otp_line(&otp_root, &script, "socket_registry=");
    let dream = dream_line(&script, "socket_registry=");

    let expected = "socket_registry={{true,false,false,true},{0,false,{ok,false}},{true,true,{ok,true},true},none,{{{ok,false},false},{true,true}},{true,true,true,true,true,true,false},{{false,2,1},clean},true,{'DOWN',closed},{false,false},true,{'DOWN',closed},{{caught,error,badarg},{caught,error,badarg},false},true,{'DOWN',closed},{false,false}}";
    assert_eq!(
        otp.as_deref(),
        Some(expected),
        "sanity: pinned OTP socket registry contract changed"
    );
    assert_eq!(
        dream, otp,
        "DREAM socket registry behavior diverged from the pinned OTP:\n  \
         dream={dream:?}\n  otp={otp:?}"
    );
}

/// A failed controller monitor closes an unselected descriptor synchronously.
/// OTP's esock_setopt_otp_ctrl_proc calls essio_down_ctrl, whose direct close
/// publishes the registry delete before the same caller can send its request.
#[test]
fn dream_socket_dead_controller_registry_delete_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP");
        return;
    };
    let script = write_probe(
        "dream-socket-dead-controller-registry",
        r#"#!/usr/bin/env escript
%%! -noshell +S 2
main(_) ->
    {Dead, Death} = spawn_monitor(fun() -> ok end),
    receive {'DOWN', Death, process, Dead, normal} -> ok
    after 1000 -> error(controller_did_not_exit)
    end,
    {ok, Socket = {'$socket', SockRef}} = socket:open(inet, dgram, udp),
    Monitor = socket:monitor(Socket),
    ok = prim_socket:setopt(SockRef, {otp, controlling_process}, Dead),
    Listed = lists:member(Socket, socket:which_sockets()),
    ClosedMonitor = socket:monitor(Socket),
    Closed = receive
        {'DOWN', Monitor, socket, Socket, Reason} -> Reason
    after 1000 -> timeout
    end,
    ClosedAgain = receive
        {'DOWN', ClosedMonitor, socket, Socket, Reason2} -> Reason2
    after 1000 -> timeout
    end,
    DeadControllerOption = socket:getopt(Socket, {otp, use_registry}),
    {ok, ExplicitClose} = socket:open(inet, dgram, udp),
    ok = socket:close(ExplicitClose),
    ExplicitCloseOption = socket:getopt(ExplicitClose, {otp, use_registry}),
    io:format("dead_controller_registry=~0p~n",
              [{Listed, Closed, ClosedAgain,
                socket:cancel_monitor(Monitor),
                socket:cancel_monitor(ClosedMonitor),
                ExplicitCloseOption, DeadControllerOption}]),
    halt(0).
"#,
    );
    let otp = otp_line(&otp_root, &script, "dead_controller_registry=");
    let dream = dream_line(&script, "dead_controller_registry=");
    assert_eq!(
        otp.as_deref(),
        Some("dead_controller_registry={false,closed,closed,false,false,{ok,true},{ok,true}}"),
        "sanity: pinned OTP dead-controller registry contract changed"
    );
    assert_eq!(
        dream, otp,
        "dead-controller registry delete diverged from OTP"
    );
}

/// Availability follows the native implementation; capability flags remain
/// truthful when OTP tracing and namespace switching are unavailable.
#[test]
fn dream_net_info_reports_native_capabilities_like_otp() {
    let otp = support::otp_root().expect("pinned OTP is required for net metadata");
    let script = write_probe(
        "dream-net-info",
        r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Info = net:info(),
    io:format("NET=~0p~n", [{maps:get(load_nif_result, Info),
        maps:get(debug, Info, missing), is_boolean(maps:get(netns, Info, missing)),
        case net:gethostname() of {ok,H} -> is_list(H); _ -> false end}]).
"#,
    );
    let run = |dream: bool| {
        let mut command = if dream {
            let mut command = Command::new(support::dream_bin());
            command.arg("escript");
            command
        } else {
            Command::new(support::tool_bin(&otp, "escript"))
        };
        command
            .arg(&*script)
            .env("DREAMVM_OTP_ROOT", &otp)
            .env("DREAMVM_LOG", "off")
            .env("RUST_LOG", "off");
        let output = support::output_bounded(&mut command, Duration::from_secs(30));
        assert!(
            output.status.success(),
            "{}: {}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        line_starting(&stdout, "NET=")
            .expect("network capability verdict")
            .to_owned()
    };
    let stock = run(false);
    assert_eq!(stock, "NET={ok,false,true,true}");
    assert_eq!(run(true), stock);
}
