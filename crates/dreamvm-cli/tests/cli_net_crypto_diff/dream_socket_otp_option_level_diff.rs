//! Differential coverage for the modern socket's `otp` option level.
//!
//! `{otp, _}` options never reach `setsockopt(2)`. OTP keeps them on the esock
//! descriptor (`esock_setopt_otp` / `esock_getopt_otp` in
//! `erts/emulator/nifs/common/prim_socket_nif.c`) and answers from there, which
//! is why they work on a socket the kernel knows nothing about and why they are
//! absent from `socket:supports(options)`. DREAM intercepts the public
//! `prim_socket:setopt/3` and `getopt/2`, ahead of `prim_socket.erl`'s
//! `enc_sockopt`, so it has to host the whole level itself.
//!
//! Three kinds of probe, because the level fails in three different ways:
//!
//! * **Stored and read back.** `debug`, `iow`, `select_read`, `meta`, and the
//!   three buffer sizes. Their defaults are load-bearing (`8192`, `1024`,
//!   `1024`) and their rejections are specific -- an integer is not a boolean,
//!   and a zero buffer size is not a buffer size.
//! * **Really applied.** `rcvbuf` sizes a `Length = 0` receive, so its default
//!   is observable *without touching the option at all*: a 20 000-byte datagram
//!   read with `socket:recv(S, 0)` comes back as 8192 bytes on OTP. Its
//!   `{Reads, Size}` form makes a stream receive read up to `Reads` buffers,
//!   which is why `{4, 4}` yields sixteen bytes where a bare `4` yields four.
//!   `controlling_process` moves ownership: the descriptor stops dying with the
//!   process that opened it and starts dying with the one that holds it.
//! * **Refused.** Only the current controlling process may write
//!   `controlling_process` or `meta` (`{error, {invalid, not_owner}}`), and
//!   `domain` and `fd` are read-only *internal* options that are in
//!   `esock_getopt_otp`'s switch and not in `esock_setopt_otp`'s -- so a write
//!   falls through to `esock_raise_invalid` and **raises**, carrying the
//!   numeric option `enc_sockopt` substituted rather than the name.
//!
//! A closed descriptor answers `{error, closed}` for every one of them except
//! `{otp, use_registry}`, whose reader is the single one in that switch with no
//! open check.
//!
//! The `debug` probe makes OTP print esock trace lines; [`result_lines`] drops
//! them, because a trace line can never look like a `tag|value` result row.

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript, tempdir,
};

const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell +S 2
main(_) ->
    p("debug", fun debug/0),
    p("iow", fun iow/0),
    p("select_read", fun select_read/0),
    p("select_read_delivery", fun select_read_delivery/0),
    p("select_read_dgram", fun select_read_dgram/0),
    p("meta", fun meta/0),
    p("meta_survives_bind", fun meta_survives_bind/0),
    p("rcvbuf_default", fun rcvbuf_default/0),
    p("rcvbuf_int", fun rcvbuf_int/0),
    p("rcvbuf_tuple", fun rcvbuf_tuple/0),
    p("rcvbuf_rejects", fun rcvbuf_rejects/0),
    p("rcvctrlbuf", fun rcvctrlbuf/0),
    p("sndctrlbuf", fun sndctrlbuf/0),
    p("ctrl_proc", fun ctrl_proc/0),
    p("ctrl_proc_not_owner", fun ctrl_proc_not_owner/0),
    p("meta_not_owner", fun meta_not_owner/0),
    p("meta_follows_owner", fun meta_follows_owner/0),
    p("owner_transfer_outlives_opener", fun owner_transfer_outlives_opener/0),
    p("owner_death_closes", fun owner_death_closes/0),
    p("dead_target_closes", fun dead_target_closes/0),
    p("unknown_option", fun unknown_option/0),
    p("setopt_domain_raises", fun setopt_domain_raises/0),
    p("setopt_fd_raises", fun setopt_fd_raises/0),
    p("closed_getopt", fun closed_getopt/0),
    p("closed_setopt", fun closed_setopt/0),
    p("zero_len_dgram", fun zero_len_dgram/0),
    p("zero_len_stream", fun zero_len_stream/0),
    p("zero_len_recvfrom", fun zero_len_recvfrom/0),
    p("zero_len_recvmsg", fun zero_len_recvmsg/0),
    p("rcvbuf_truncates_dgram", fun rcvbuf_truncates_dgram/0),
    p("rcvbuf_truncates_stream", fun rcvbuf_truncates_stream/0),
    p("rcvbuf_reads_stream", fun rcvbuf_reads_stream/0),
    p("rcvbuf_reads_dgram", fun rcvbuf_reads_dgram/0),
    p("ctrl_buffer_truncation", fun ctrl_buffer_truncation/0),
    halt(0).

%% --- helpers ---------------------------------------------------------------

open() ->
    {ok, S} = socket:open(inet, dgram, udp),
    S.

big() -> binary:copy(<<"z">>, 20000).

udp_pair() ->
    {ok, R} = socket:open(inet, dgram, udp),
    ok = socket:setopt(R, {socket, rcvbuf}, 262144),
    ok = socket:bind(R, #{family => inet, addr => loopback, port => 0}),
    {ok, Addr} = socket:sockname(R),
    {ok, S} = socket:open(inet, dgram, udp),
    ok = socket:setopt(S, {socket, sndbuf}, 262144),
    {R, S, Addr}.

tcp_pair() ->
    {ok, L} = socket:open(inet, stream, tcp),
    ok = socket:bind(L, #{family => inet, addr => loopback, port => 0}),
    ok = socket:listen(L),
    {ok, #{port := Port}} = socket:sockname(L),
    {ok, C} = socket:open(inet, stream, tcp),
    ok = socket:connect(C, #{family => inet, addr => loopback, port => Port}),
    {ok, A} = socket:accept(L, 2000),
    ok = socket:close(L),
    ok = socket:setopt(A, {socket, rcvbuf}, 262144),
    {A, C}.

sized({ok, B}) -> {ok, byte_size(B)};
sized(Other) -> Other.

%% --- stored and read back --------------------------------------------------

debug() ->
    S = open(),
    A = socket:getopt(S, {otp, debug}),
    B = socket:setopt(S, {otp, debug}, true),
    C = socket:getopt(S, {otp, debug}),
    D = socket:setopt(S, {otp, debug}, false),
    E = socket:setopt(S, {otp, debug}, notabool),
    F = socket:setopt(S, {otp, debug}, 1),
    socket:close(S),
    {A, B, C, D, E, F}.

iow() ->
    S = open(),
    A = socket:getopt(S, {otp, iow}),
    B = socket:setopt(S, {otp, iow}, true),
    C = socket:getopt(S, {otp, iow}),
    D = socket:setopt(S, {otp, iow}, 1),
    socket:close(S),
    {A, B, C, D}.

select_read() ->
    S = open(),
    A = socket:getopt(S, {otp, select_read}),
    B = socket:setopt(S, {otp, select_read}, true),
    C = socket:getopt(S, {otp, select_read}),
    D = socket:setopt(S, {otp, select_read}, yes),
    socket:close(S),
    {A, B, C, D}.

%% A completed handled receive keeps the reader's select active. A poll-only
%% receive after the next readiness notification must not arm another one.
select_read_delivery() ->
    {A, C} = tcp_pair(),
    ok = socket:setopt(A, {otp, select_read}, true),
    Handle = make_ref(),
    ok = socket:send(C, <<"a">>),
    First = recv_select_read(A, Handle),
    ok = socket:send(C, <<"b">>),
    Woke = receive
        {'$socket', A, select, Handle} -> true
    after 2000 -> false
    end,
    Next = socket:recv(A, 1, [], 0),
    _ = socket:cancel(A, {select_info, recv, Handle}),
    socket:close(C), socket:close(A),
    {First, Woke, Next}.

%% recvfrom and recvmsg deliver ready data as `select_read` too.
select_read_dgram() ->
    {R, S, Addr} = udp_pair(),
    ok = socket:setopt(R, {otp, select_read}, true),
    H1 = make_ref(),
    ok = socket:sendto(S, <<"from">>, Addr),
    timer:sleep(100),
    From = case socket:recvfrom(R, 0, [], H1) of
               {select_read, {{select_info, recvfrom, H1}, {_, D1}}} -> {select_read, D1};
               O1 -> O1
           end,
    _ = socket:cancel(R, {select_info, recvfrom, H1}),
    H2 = make_ref(),
    ok = socket:sendto(S, <<"msg">>, Addr),
    timer:sleep(100),
    Msg = case socket:recvmsg(R, 0, 0, [], H2) of
              {select_read, {{select_info, recvmsg, H2}, #{iov := D2}}} -> {select_read, D2};
              O2 -> O2
          end,
    _ = socket:cancel(R, {select_info, recvmsg, H2}),
    socket:close(S), socket:close(R),
    {From, Msg}.

recv_select_read(Socket, Handle) ->
    case socket:recv(Socket, 1, [], Handle) of
        {select, {select_info, recv, Handle}} ->
            receive
                {'$socket', Socket, select, Handle} ->
                    recv_select_read(Socket, Handle)
            after 2000 -> timeout
            end;
        {select_read, {{select_info, recv, Handle}, Data}} ->
            {select_read, Data};
        Other -> Other
    end.

meta() ->
    S = open(),
    A = socket:getopt(S, {otp, meta}),
    B = socket:setopt(S, {otp, meta}, {tagged, "list", <<"binary">>, 42}),
    C = socket:getopt(S, {otp, meta}),
    D = socket:setopt(S, {otp, meta}, undefined),
    E = socket:getopt(S, {otp, meta}),
    socket:close(S),
    {A, B, C, D, E}.

meta_survives_bind() ->
    S = open(),
    ok = socket:setopt(S, {otp, meta}, [an, improper | tail]),
    A = socket:getopt(S, {otp, meta}),
    ok = socket:bind(S, #{family => inet, addr => loopback, port => 0}),
    B = socket:getopt(S, {otp, meta}),
    socket:close(S),
    {A, B}.

rcvbuf_default() ->
    S = open(),
    A = socket:getopt(S, {otp, rcvbuf}),
    B = socket:setopt(S, {otp, rcvbuf}, default),
    C = socket:getopt(S, {otp, rcvbuf}),
    socket:close(S),
    {A, B, C}.

rcvbuf_int() ->
    S = open(),
    A = socket:setopt(S, {otp, rcvbuf}, 4096),
    B = socket:getopt(S, {otp, rcvbuf}),
    socket:close(S),
    {A, B}.

rcvbuf_tuple() ->
    S = open(),
    A = socket:setopt(S, {otp, rcvbuf}, {3, 1024}),
    B = socket:getopt(S, {otp, rcvbuf}),
    C = socket:setopt(S, {otp, rcvbuf}, {2, default}),
    D = socket:getopt(S, {otp, rcvbuf}),
    E = socket:setopt(S, {otp, rcvbuf}, 512),
    F = socket:getopt(S, {otp, rcvbuf}),
    socket:close(S),
    {A, B, C, D, E, F}.

rcvbuf_rejects() ->
    S = open(),
    R = [socket:setopt(S, {otp, rcvbuf}, V)
         || V <- [0, -1, {0, 1024}, {1, 0}, {-1, 1024}, bogus, {1, 2, 3},
                  {default, 1024}, <<"4096">>]],
    Kept = socket:getopt(S, {otp, rcvbuf}),
    socket:close(S),
    {R, Kept}.

rcvctrlbuf() ->
    S = open(),
    A = socket:getopt(S, {otp, rcvctrlbuf}),
    B = socket:setopt(S, {otp, rcvctrlbuf}, 2048),
    C = socket:getopt(S, {otp, rcvctrlbuf}),
    D = socket:setopt(S, {otp, rcvctrlbuf}, default),
    E = socket:getopt(S, {otp, rcvctrlbuf}),
    F = socket:setopt(S, {otp, rcvctrlbuf}, 0),
    socket:close(S),
    {A, B, C, D, E, F}.

sndctrlbuf() ->
    S = open(),
    A = socket:getopt(S, {otp, sndctrlbuf}),
    B = socket:setopt(S, {otp, sndctrlbuf}, 2048),
    C = socket:getopt(S, {otp, sndctrlbuf}),
    D = socket:setopt(S, {otp, sndctrlbuf}, -1),
    socket:close(S),
    {A, B, C, D}.

%% --- ownership -------------------------------------------------------------

ctrl_proc() ->
    S = open(),
    Self = self(),
    A = socket:getopt(S, {otp, controlling_process}) =:= {ok, Self},
    #{owner := Owner0} = socket:info(S),
    B = Owner0 =:= Self,
    Pid = spawn(fun() -> receive stop -> ok end end),
    C = socket:setopt(S, {otp, controlling_process}, Pid),
    D = socket:getopt(S, {otp, controlling_process}) =:= {ok, Pid},
    #{owner := Owner1} = socket:info(S),
    E = Owner1 =:= Pid,
    F = socket:setopt(S, {otp, controlling_process}, Self),
    G = socket:setopt(S, {otp, controlling_process}, not_a_pid),
    Pid ! stop,
    socket:close(S),
    {A, B, C, D, E, F, G}.

ctrl_proc_not_owner() ->
    S = open(),
    Parent = self(),
    spawn(fun() -> Parent ! {r, socket:setopt(S, {otp, controlling_process}, self())} end),
    R = receive {r, X} -> X after 2000 -> timeout end,
    socket:close(S),
    R.

meta_not_owner() ->
    S = open(),
    Parent = self(),
    spawn(fun() -> Parent ! {r, socket:setopt(S, {otp, meta}, hello)} end),
    R = receive {r, X} -> X after 2000 -> timeout end,
    socket:close(S),
    R.

meta_follows_owner() ->
    S = open(),
    Parent = self(),
    ok = socket:setopt(S, {otp, meta}, first),
    %% The child acts only once it controls the socket: OTP's meta setter
    %% admits the controlling process alone, so acting earlier would race.
    Pid = spawn(fun() ->
                    receive go -> ok end,
                    Parent ! {r1, socket:getopt(S, {otp, meta})},
                    Parent ! {r2, socket:setopt(S, {otp, meta}, second)},
                    receive never -> ok after 1000 -> ok end
                end),
    ok = socket:setopt(S, {otp, controlling_process}, Pid),
    Pid ! go,
    R1 = receive {r1, X} -> X after 2000 -> timeout end,
    R2 = receive {r2, Y} -> Y after 2000 -> timeout end,
    R3 = socket:getopt(S, {otp, meta}),
    {R1, R2, R3}.

owner_transfer_outlives_opener() ->
    Parent = self(),
    spawn(fun() ->
              {ok, S} = socket:open(inet, dgram, udp),
              ok = socket:setopt(S, {otp, controlling_process}, Parent),
              Parent ! {sock, S}
          end),
    S = receive {sock, X} -> X after 2000 -> timeout end,
    timer:sleep(300),
    A = socket:getopt(S, {otp, controlling_process}) =:= {ok, self()},
    B = socket:bind(S, #{family => inet, addr => loopback, port => 0}),
    socket:close(S),
    {A, B}.

owner_death_closes() ->
    S = open(),
    Parent = self(),
    Pid = spawn(fun() -> Parent ! up, receive never -> ok end end),
    receive up -> ok end,
    ok = socket:setopt(S, {otp, controlling_process}, Pid),
    exit(Pid, kill),
    timer:sleep(300),
    socket:bind(S, #{family => inet, addr => loopback, port => 0}).

dead_target_closes() ->
    {Pid, Monitor} = spawn_monitor(fun() -> ok end),
    receive {'DOWN', Monitor, process, Pid, _} -> ok after 2000 -> timeout end,
    S = open(),
    A = socket:setopt(S, {otp, controlling_process}, Pid),
    B = socket:bind(S, #{family => inet, addr => loopback, port => 0}),
    {A, B}.

%% --- refused ---------------------------------------------------------------

unknown_option() ->
    S = open(),
    A = socket:setopt(S, {otp, no_such_opt}, 1),
    B = socket:getopt(S, {otp, no_such_opt}),
    socket:close(S),
    {A, B}.

setopt_domain_raises() ->
    S = open(),
    R = try socket:setopt(S, {otp, domain}, inet)
        catch Class:Reason -> {caught, Class, Reason}
        end,
    G = socket:getopt(S, {otp, domain}),
    socket:close(S),
    {R, G}.

setopt_fd_raises() ->
    S = open(),
    R = try socket:setopt(S, {otp, fd}, 3)
        catch Class:Reason -> {caught, Class, Reason}
        end,
    G = case socket:getopt(S, {otp, fd}) of
            {ok, N} when is_integer(N), N > 0 -> {ok, live_descriptor};
            Other -> Other
        end,
    socket:close(S),
    {R, G}.

closed_getopt() ->
    S = open(),
    ok = socket:close(S),
    [{O, socket:getopt(S, {otp, O})}
     || O <- [debug, iow, select_read, meta, rcvbuf, rcvctrlbuf, sndctrlbuf,
              controlling_process, fd, domain, use_registry]].

closed_setopt() ->
    S = open(),
    ok = socket:close(S),
    [{debug, socket:setopt(S, {otp, debug}, false)},
     {iow, socket:setopt(S, {otp, iow}, false)},
     {select_read, socket:setopt(S, {otp, select_read}, true)},
     {meta, socket:setopt(S, {otp, meta}, x)},
     {rcvbuf, socket:setopt(S, {otp, rcvbuf}, 1024)},
     {rcvctrlbuf, socket:setopt(S, {otp, rcvctrlbuf}, 1024)},
     {sndctrlbuf, socket:setopt(S, {otp, sndctrlbuf}, 1024)},
     {controlling_process, socket:setopt(S, {otp, controlling_process}, self())},
     {use_registry, socket:setopt(S, {otp, use_registry}, true)}].

%% --- really applied --------------------------------------------------------

zero_len_dgram() ->
    {R, S, Addr} = udp_pair(),
    ok = socket:sendto(S, big(), Addr),
    G = sized(socket:recv(R, 0, [], 2000)),
    socket:close(S), socket:close(R),
    G.

zero_len_recvfrom() ->
    {R, S, Addr} = udp_pair(),
    ok = socket:sendto(S, big(), Addr),
    G = case socket:recvfrom(R, 0, [], 2000) of
            {ok, {_From, B}} -> {ok, byte_size(B)};
            Other -> Other
        end,
    socket:close(S), socket:close(R),
    G.

zero_len_recvmsg() ->
    {R, S, Addr} = udp_pair(),
    ok = socket:sendto(S, big(), Addr),
    G = case socket:recvmsg(R, 2000) of
            {ok, #{iov := [B], flags := F}} -> {ok, byte_size(B), lists:sort(F)};
            Other -> Other
        end,
    socket:close(S), socket:close(R),
    G.

zero_len_stream() ->
    {A, C} = tcp_pair(),
    ok = socket:send(C, big()),
    timer:sleep(200),
    G = sized(socket:recv(A, 0, [], 2000)),
    socket:close(C), socket:close(A),
    G.

rcvbuf_truncates_dgram() ->
    {R, S, Addr} = udp_pair(),
    ok = socket:setopt(R, {otp, rcvbuf}, 4),
    ok = socket:sendto(S, <<"abcdefghij">>, Addr),
    G = socket:recv(R, 0, [], 2000),
    socket:close(S), socket:close(R),
    G.

rcvbuf_truncates_stream() ->
    {A, C} = tcp_pair(),
    ok = socket:setopt(A, {otp, rcvbuf}, 4),
    ok = socket:send(C, <<"abcdefghij">>),
    timer:sleep(200),
    G = socket:recv(A, 0, [], 2000),
    socket:close(C), socket:close(A),
    G.

rcvbuf_reads_stream() ->
    [begin
         {A, C} = tcp_pair(),
         ok = socket:setopt(A, {otp, rcvbuf}, Spec),
         ok = socket:send(C, <<"abcdefghijklmnopqrst">>),
         timer:sleep(200),
         G = socket:recv(A, 0, [], 2000),
         socket:close(C), socket:close(A),
         {Spec, G}
     end || Spec <- [{1, 4}, {2, 4}, {4, 4}, {8, 4}, 4]].

rcvbuf_reads_dgram() ->
    {R, S, Addr} = udp_pair(),
    ok = socket:setopt(R, {otp, rcvbuf}, {4, 4}),
    ok = socket:sendto(S, <<"abcdefghij">>, Addr),
    G = socket:recv(R, 0, [], 2000),
    socket:close(S), socket:close(R),
    G.

%% A control buffer too small for the ancillary data is a truncated *success*
%% with the `ctrunc` flag, never an error. `1` fits no complete header on any
%% supported host, and the default fits both, so both ends are exact.
ctrl_buffer_truncation() ->
    [begin
         {R, S, Addr} = udp_pair(),
         ok = socket:setopt(R, {ip, recvtos}, true),
         ok = socket:setopt(R, {ip, recvttl}, true),
         ok = socket:sendto(S, <<"hello">>, Addr),
         G = case socket:recvmsg(R, 0, CtrlSz, [], 2000) of
                 {ok, #{iov := I, ctrl := Ctrl, flags := F}} ->
                     {ok, I, length(Ctrl), lists:sort(F)};
                 Other -> Other
             end,
         socket:close(S), socket:close(R),
         {CtrlSz, G}
     end || CtrlSz <- [1, 1024]].

p(Tag, Fun) ->
    Result = try Fun() catch Class:Reason -> {caught, Class, Reason} end,
    io:format("~s|~0p~n", [Tag, Result]).
"#;

#[test]
fn dream_socket_otp_option_level_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("socket-otp-option-level");
    let script = dir.join("driver.escript");
    std::fs::write(&script, DRIVER).expect("write otp option level driver");

    let otp = run_otp_escript(&otp_root, &script, &[]);
    let dream = run_dream_escript(&otp_root, &script, &[]);
    let otp_lines = result_lines(&otp);
    let dream_lines = result_lines(&dream);
    assert_eq!(otp_lines.len(), 34, "OTP probe did not complete:\n{otp}");
    assert_result_lines_match(
        &dream_lines,
        &otp_lines,
        &dream,
        "modern socket `otp` option level",
    );
}
