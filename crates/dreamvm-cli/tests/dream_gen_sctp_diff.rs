//! Differential coverage of the classic `gen_sctp` module against OTP 29.0.5.
//!
//! `gen_sctp` cannot auto-load on DREAM: `gen_sctp:open/1` reaches the inet
//! port driver through `inet_sctp:open/1 -> inet:open_bind/8 ->
//! prim_inet:open/3`, DREAM hosts no `inet_drv` protocol, and OTP 29.0.5 gives
//! `gen_sctp` no `inet_backend => socket` clause to route it onto the modern
//! host instead. The module is therefore intercepted natively, and this driver
//! is what holds that native host to OTP's behaviour.
//!
//! The driver runs a real association end to end -- bind, listen, connect,
//! send, receive, `eof`, `peeloff`, close -- plus the option round-trips and
//! the error shapes. It prints only comparable values: association ids, ports,
//! and socket handles differ between runs and between runtimes, so they are
//! reduced to `true` / a boolean relation before printing.
//!
//! BEAM-compat (ADR 0008): OTP 29.0.5 runs live as the oracle on the same
//! kernel, so both runtimes see the same host SCTP stack -- when that oracle
//! can speak at all. `gen_sctp` reaches the CLASSIC inet driver, whose SCTP
//! support is a configure-time decision about whether `netinet/sctp.h` was
//! present, so a pinned OTP built on a host without `lksctp-tools` answers
//! `{error, eprotonosupport}` to every open while the kernel underneath still
//! hosts SCTP and DREAM still uses it. The driver reports that first, and the
//! test skips with a notice rather than comparing against a runtime that
//! cannot open the socket.

mod support;

use std::path::Path;
use std::process::Command;

use support::{TempFile, dream_bin, executable_tempfile, otp_root, tool_bin};

/// Prints `gen_sctp` behaviour as `<tag>|<term>` lines.
const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
-mode(compile).
-include_lib("kernel/include/inet_sctp.hrl").

emit(Tag, Value) -> io:format("~s|~0p~n", [Tag, Value]).

try_(F) -> try F() catch C:E -> {C, E} end.

loopback() -> [{ip, {127,0,0,1}}].

%% Reduce a received message to something stable: association ids and ports are
%% assigned per run, so only their presence and type are comparable.
scrub(#sctp_sndrcvinfo{stream = S, flags = F, ppid = P, context = C,
                       timetolive = T, assoc_id = A}) ->
    {sndrcvinfo, S, F, P, C, T, is_integer(A)};
scrub(#sctp_assoc_change{state = St, error = E, outbound_streams = O,
                         inbound_streams = I, assoc_id = A}) ->
    {assoc_change, St, E, O > 0, I > 0, is_integer(A)};
scrub(#sctp_shutdown_event{assoc_id = A}) -> {shutdown_event, is_integer(A)};
scrub(#sctp_paddr_change{addr = {IP, Port}, state = St, error = E}) ->
    {paddr_change, {IP, is_integer(Port)}, St, E};
scrub(#sctp_paddr_change{addr = Ad, state = St, error = E}) ->
    {paddr_change, Ad, St, E};
scrub(Other) -> Other.

scrub_paddrinfo(#sctp_paddrinfo{assoc_id = A, address = {IP, Port}, state = St,
                                cwnd = Cw, srtt = Sr, rto = Rto, mtu = Mtu}) ->
    {paddrinfo, is_integer(A), IP, is_integer(Port), St, is_integer(Cw),
     is_integer(Sr), is_integer(Rto), is_integer(Mtu)};
scrub_paddrinfo(Other) -> Other.

scrub_status(#sctp_status{assoc_id = A, state = St, rwnd = R, unackdata = U,
                          penddata = P, instrms = I, outstrms = O,
                          fragmentation_point = F, primary = Prim}) ->
    {status, is_integer(A), St, is_integer(R), U, P, I > 0, O > 0,
     is_integer(F), scrub_paddrinfo(Prim)};
scrub_status(Other) -> Other.

scrub_prim(#sctp_prim{assoc_id = A, addr = {IP, Port}}) ->
    {prim, is_integer(A), IP, is_integer(Port)};
scrub_prim(Other) -> Other.

scrub_paddrparams(#sctp_paddrparams{assoc_id = A, address = {IP, Port},
                                    hbinterval = Hb, pathmaxrxt = Pmr,
                                    pathmtu = Pmtu, sackdelay = Sd, flags = Fl}) ->
    {paddrparams, is_integer(A), IP, is_integer(Port), is_integer(Hb),
     is_integer(Pmr), is_integer(Pmtu), is_integer(Sd), lists:sort(Fl)};
scrub_paddrparams(Other) -> Other.

strip({ok, {IP, Port, Anc, Data}}) ->
    {IP, is_integer(Port), [scrub(A) || A <- Anc], scrub(Data)};
strip(Other) -> Other.

%% Probe the classic stack before anything depends on it. Every function below
%% opens a socket in its first statement, so a runtime whose inet driver was
%% built without SCTP crashes in `defaults/0` and prints NOTHING, which reads as
%% a broken driver rather than an absent capability.
main(_) ->
    case gen_sctp:open() of
        {ok, Probe} ->
            ok = gen_sctp:close(Probe),
            emit("classic_sctp", true),
            defaults(),
            option_roundtrips(),
            argument_errors(),
            address_options(),
            association(),
            active_association(),
            list_mode(),
            abort_and_peeloff(),
            connectx_init_tests(),
            halt(0);
        {error, Reason} ->
            emit("classic_sctp", Reason),
            halt(0)
    end.

%% A freshly opened socket's defaults: `seqpacket`, binary, passive, bound on
%% every address at an ephemeral port, with OTP's default event subscription.
defaults() ->
    {ok, S} = gen_sctp:open(),
    emit("default_sockname_family", element(1, inet:sockname(S))),
    emit("default_port_is_integer",
         case inet:port(S) of {ok, P} -> is_integer(P) andalso P > 0; E -> E end),
    emit("default_mode", inet:getopts(S, [mode])),
    emit("default_active", inet:getopts(S, [active])),
    emit("default_buffer", inet:getopts(S, [buffer])),
    emit("default_events", inet:getopts(S, [sctp_events])),
    emit("default_nodelay", inet:getopts(S, [sctp_nodelay])),
    emit("default_initmsg", inet:getopts(S, [sctp_initmsg])),
    emit("default_rtoinfo", inet:getopts(S, [{sctp_rtoinfo, #sctp_rtoinfo{assoc_id = 0}}])),
    emit("default_associnfo",
         inet:getopts(S, [{sctp_associnfo, #sctp_assocparams{assoc_id = 0}}])),
    emit("default_getstat", inet:getstat(S)),
    emit("default_generic_opts",
         inet:getopts(S, [reuseaddr, dontroute, linger, priority, tos, ttl])),
    emit("default_extended_opts",
         inet:getopts(S, [bind_to_device, reuseport_lb, exclusiveaddruse])),
    emit("default_extended_opts_undefined",
         inet:getopts(S, [{bind_to_device, undefined}, {reuseport_lb, undefined}, {exclusiveaddruse, undefined}])),
    %% `type` is not a `prim_inet:dec_opt/1` name, so the whole call fails.
    emit("getopts_unknown_name", inet:getopts(S, [type])),
    ok = gen_sctp:close(S),
    emit("closed_getopts", inet:getopts(S, [mode])),
    emit("closed_recv", gen_sctp:recv(S, 100)),
    emit("closed_close", gen_sctp:close(S)).

%% Every `sctp_*` option DREAM hosts, written and read back.
option_roundtrips() ->
    {ok, S} = gen_sctp:open(),
    emit("set_nodelay", inet:setopts(S, [{sctp_nodelay, true}])),
    emit("get_nodelay", inet:getopts(S, [sctp_nodelay])),
    emit("set_initmsg",
         inet:setopts(S, [{sctp_initmsg, #sctp_initmsg{num_ostreams = 3,
                                                       max_instreams = 4}}])),
    emit("get_initmsg", inet:getopts(S, [sctp_initmsg])),
    emit("set_events",
         inet:setopts(S, [{sctp_events,
                           #sctp_event_subscribe{data_io_event = true,
                                                 association_event = true,
                                                 address_event = false,
                                                 send_failure_event = false,
                                                 peer_error_event = false,
                                                 shutdown_event = true,
                                                 partial_delivery_event = false,
                                                 adaptation_layer_event = true,
                                                 authentication_event = false}}])),
    emit("get_events", inet:getopts(S, [sctp_events])),
    emit("set_rtoinfo",
         inet:setopts(S, [{sctp_rtoinfo, #sctp_rtoinfo{assoc_id = 0, initial = 2500,
                                                       max = 50000, min = 900}}])),
    emit("get_rtoinfo", inet:getopts(S, [{sctp_rtoinfo, #sctp_rtoinfo{assoc_id = 0}}])),
    emit("set_associnfo",
         inet:setopts(S, [{sctp_associnfo,
                           #sctp_assocparams{assoc_id = 0, asocmaxrxt = 7,
                                             cookie_life = 45000}}])),
    emit("get_associnfo",
         inet:getopts(S, [{sctp_associnfo, #sctp_assocparams{assoc_id = 0}}])),
    emit("set_autoclose", inet:setopts(S, [{sctp_autoclose, 30}])),
    emit("get_autoclose", inet:getopts(S, [sctp_autoclose])),
    emit("set_disable_fragments", inet:setopts(S, [{sctp_disable_fragments, true}])),
    emit("get_disable_fragments", inet:getopts(S, [sctp_disable_fragments])),
    emit("set_maxseg", inet:setopts(S, [{sctp_maxseg, 1200}])),
    emit("get_maxseg", inet:getopts(S, [sctp_maxseg])),
    emit("set_adaptation",
         inet:setopts(S, [{sctp_adaptation_layer,
                           #sctp_setadaptation{adaptation_ind = 42}}])),
    emit("get_adaptation", inet:getopts(S, [sctp_adaptation_layer])),
    emit("set_delayed_ack",
         inet:setopts(S, [{sctp_delayed_ack_time,
                           #sctp_assoc_value{assoc_id = 0, assoc_value = 150}}])),
    emit("get_delayed_ack",
         inet:getopts(S, [{sctp_delayed_ack_time, #sctp_assoc_value{assoc_id = 0}}])),
    %% `sctp_default_send_param` reads back `tsn` and `cumtsn` straight out of
    %% uninitialised kernel memory on an endpoint with no association, so only
    %% the fields the option actually carries are comparable.
    emit("set_default_send_param",
         inet:setopts(S, [{sctp_default_send_param,
                           #sctp_sndrcvinfo{stream = 2, ppid = 7, context = 9,
                                            timetolive = 500, assoc_id = 0}}])),
    emit("get_default_send_param",
         case inet:getopts(S, [{sctp_default_send_param,
                                #sctp_sndrcvinfo{assoc_id = 0}}]) of
             {ok, [{sctp_default_send_param, SRI}]} -> scrub(SRI);
             Other -> Other
         end),
    %% Live mode and activity switches.
    emit("set_mode_list", inet:setopts(S, [{mode, list}])),
    emit("get_mode_list", inet:getopts(S, [mode])),
    emit("set_active_once", inet:setopts(S, [{active, once}])),
    emit("get_active_once", inet:getopts(S, [active])),
    emit("set_active_false", inet:setopts(S, [{active, false}])),
    emit("get_active_false", inet:getopts(S, [active])),
    ok = gen_sctp:close(S).

%% Argument and value rejections. `gen_sctp:open/1,2` raises rather than
%% returning, so the class is part of the comparison.
argument_errors() ->
    emit("open_unknown_option", try_(fun() -> gen_sctp:open([{nosuch, 1}]) end)),
    emit("open_non_list", try_(fun() -> gen_sctp:open(frobnicate) end)),
    emit("open_bad_active", try_(fun() -> gen_sctp:open([{active, bogus}]) end)),
    emit("open_bad_type", try_(fun() -> gen_sctp:open([{type, bogus}]) end)),
    emit("open_stream_type",
         try_(fun() -> {ok, S} = gen_sctp:open([{type, stream}]),
                       R = inet:getopts(S, [sctp_nodelay]),
                       gen_sctp:close(S), R end)),
    emit("open_with_port_arg",
         try_(fun() -> {ok, S} = gen_sctp:open(0),
                       R = element(1, inet:port(S)),
                       gen_sctp:close(S), R end)),
    emit("listen_true",
         try_(fun() -> {ok, S} = gen_sctp:open(), R = gen_sctp:listen(S, true),
                       gen_sctp:close(S), R end)),
    emit("listen_backlog",
         try_(fun() -> {ok, S} = gen_sctp:open(), R = gen_sctp:listen(S, 5),
                       gen_sctp:close(S), R end)),
    emit("listen_false",
         try_(fun() -> {ok, S} = gen_sctp:open(), R = gen_sctp:listen(S, false),
                       gen_sctp:close(S), R end)),
    emit("listen_bad_flag",
         try_(fun() -> {ok, S} = gen_sctp:open(), R = gen_sctp:listen(S, frob),
                       gen_sctp:close(S), R end)),
    {ok, C} = gen_sctp:open(loopback()),
    %% Port 1 has no SCTP listener, so the association cannot be established.
    emit("connect_refused", gen_sctp:connect(C, {127,0,0,1}, 1, [])),
    emit("connect_bad_opts", try_(fun() -> gen_sctp:connect(C, {127,0,0,1}, 1, frob) end)),
    emit("send_unknown_assoc", gen_sctp:send(C, 99999, 0, <<"x">>)),
    emit("recv_timeout", gen_sctp:recv(C, 100)),
    emit("recv_bad_timeout", gen_sctp:recv(C, -1)),
    ok = gen_sctp:close(C),
    emit("error_string",
         [gen_sctp:error_string(N) || N <- [0, 1, 2, 5, 12, 13, 14, 9999]]).

address_options() ->
    {ok, S} = gen_sctp:open(loopback()),
    emit("status_bare_atom", element(1, inet:getopts(S, [sctp_status]))),
    emit("prim_bare_atom", element(1, inet:getopts(S, [sctp_primary_addr]))),
    emit("peer_prim_bare_atom", element(1, inet:getopts(S, [sctp_set_peer_primary_addr]))),
    emit("get_paddrparams_bare", case inet:getopts(S, [sctp_peer_addr_params]) of
                                     {ok, [{sctp_peer_addr_params, P1}]} -> scrub_paddrparams(P1);
                                     O1 -> O1
                                 end),
    emit("set_paddrparams", inet:setopts(S, [{sctp_peer_addr_params,
                                              #sctp_paddrparams{assoc_id = 0,
                                                                hbinterval = 30000,
                                                                pathmaxrxt = 5,
                                                                flags = [hb_enable]}}])),
    emit("get_paddrparams_set", case inet:getopts(S, [{sctp_peer_addr_params, #sctp_paddrparams{assoc_id = 0}}]) of
                                    {ok, [{sctp_peer_addr_params, P2}]} -> scrub_paddrparams(P2);
                                    O2 -> O2
                                end),
    ok = gen_sctp:close(S).

%% A real passive association: connect, exchange in both directions, and shut
%% down gracefully. Every notification the exchange produces is compared.
association() ->
    {ok, Srv} = gen_sctp:open(loopback()),
    {ok, Port} = inet:port(Srv),
    ok = gen_sctp:listen(Srv, true),
    {ok, Cli} = gen_sctp:open(loopback()),
    Connect = gen_sctp:connect(Cli, {127,0,0,1}, Port, []),
    emit("assoc_connect", case Connect of
                              {ok, Ev} -> scrub(Ev);
                              Other -> Other
                          end),
    {ok, #sctp_assoc_change{assoc_id = CliAssoc}} = Connect,
    emit("assoc_status", case inet:getopts(Cli, [{sctp_status, #sctp_status{assoc_id = CliAssoc}}]) of
                             {ok, [{sctp_status, St}]} -> scrub_status(St);
                             Other1 -> Other1
                         end),
    emit("assoc_primary_addr", case inet:getopts(Cli, [{sctp_primary_addr, #sctp_prim{assoc_id = CliAssoc}}]) of
                                   {ok, [{sctp_primary_addr, Pr}]} -> scrub_prim(Pr);
                                   Other2 -> Other2
                               end),
    emit("assoc_peer_addr_info", case inet:getopts(Cli, [{sctp_get_peer_addr_info, #sctp_paddrinfo{assoc_id = CliAssoc, address = {{127,0,0,1}, Port}}}]) of
                                     {ok, [{sctp_get_peer_addr_info, Pai}]} -> scrub_paddrinfo(Pai);
                                     Other3 -> Other3
                                 end),
    emit("assoc_peer_addr_params", case inet:getopts(Cli, [{sctp_peer_addr_params, #sctp_paddrparams{assoc_id = CliAssoc, address = {{127,0,0,1}, Port}}}]) of
                                       {ok, [{sctp_peer_addr_params, Pap}]} -> scrub_paddrparams(Pap);
                                       Other4 -> Other4
                                   end),
    {ok, CliPort} = inet:port(Cli),
    emit("assoc_set_peer_prim", inet:setopts(Cli, [{sctp_set_peer_primary_addr, #sctp_setpeerprim{assoc_id = CliAssoc, addr = {{127,0,0,1}, CliPort}}}])),
    emit("assoc_set_primary", inet:setopts(Cli, [{sctp_primary_addr, #sctp_prim{assoc_id = CliAssoc, addr = {{127,0,0,1}, Port}}}])),
    emit("assoc_send", gen_sctp:send(Cli, CliAssoc, 0, <<"ping">>)),
    Ev1 = gen_sctp:recv(Srv, 5000),
    emit("assoc_srv_comm_up", strip(Ev1)),
    emit("assoc_srv_data", strip(gen_sctp:recv(Srv, 5000))),
    {ok, {_, _, _, #sctp_assoc_change{assoc_id = SrvAssoc}}} = Ev1,
    %% A full-featured send names the stream and the payload protocol id.
    emit("assoc_srv_send",
         gen_sctp:send(Srv, #sctp_sndrcvinfo{stream = 0, ppid = 1234,
                                             assoc_id = SrvAssoc}, <<"pong">>)),
    emit("assoc_cli_data", strip(gen_sctp:recv(Cli, 5000))),
    emit("assoc_eof", gen_sctp:eof(Cli, #sctp_assoc_change{assoc_id = CliAssoc})),
    emit("assoc_srv_shutdown", strip(gen_sctp:recv(Srv, 5000))),
    emit("assoc_srv_comm_lost", strip(gen_sctp:recv(Srv, 5000))),
    ok = gen_sctp:close(Cli),
    ok = gen_sctp:close(Srv).

%% The same association on an `{active, true}` server: the notifications and the
%% data arrive as `{sctp, S, IP, Port, {AncData, Data}}` mailbox messages.
active_association() ->
    {ok, Srv} = gen_sctp:open([{active, true} | loopback()]),
    {ok, Port} = inet:port(Srv),
    ok = gen_sctp:listen(Srv, true),
    {ok, Cli} = gen_sctp:open(loopback()),
    {ok, #sctp_assoc_change{assoc_id = A}} = gen_sctp:connect(Cli, {127,0,0,1}, Port, []),
    ok = gen_sctp:send(Cli, A, 0, <<"hello">>),
    emit("active_msg1", await(Srv)),
    emit("active_msg2", await(Srv)),
    %% An active-mode client observes its own `comm_up` through `connect/4`,
    %% which consumes it, so the client mailbox stays empty for the data.
    {ok, Cli2} = gen_sctp:open([{active, true} | loopback()]),
    {ok, #sctp_assoc_change{assoc_id = A2}} =
        gen_sctp:connect(Cli2, {127,0,0,1}, Port, []),
    ok = gen_sctp:send(Cli2, A2, 0, <<"again">>),
    emit("active_client_next", await(Srv)),
    emit("active_client_data", await(Srv)),
    ok = gen_sctp:close(Cli2),
    ok = gen_sctp:close(Cli),
    %% connect/4 consumes its own association notification. OTP re-arms
    %% active once, while an active-N budget spends one credit and emits the
    %% passive notice when that was the last credit.
    {ok, CliOnce} = gen_sctp:open([{active, once} | loopback()]),
    {ok, #sctp_assoc_change{state = comm_up}} =
        gen_sctp:connect(CliOnce, {127,0,0,1}, Port, []),
    emit("connect_once_active", inet:getopts(CliOnce, [active])),
    ok = gen_sctp:close(CliOnce),
    {ok, CliCount} = gen_sctp:open([{active, 1} | loopback()]),
    {ok, #sctp_assoc_change{state = comm_up}} =
        gen_sctp:connect(CliCount, {127,0,0,1}, Port, []),
    emit("connect_count_active", inet:getopts(CliCount, [active])),
    emit("connect_count_passive_notice",
         receive {sctp_passive, CliCount} -> true after 5000 -> timeout end),
    ok = gen_sctp:close(CliCount),
    ok = gen_sctp:close(Srv).

await(S) ->
    receive
        {sctp, S, IP, Port, {Anc, Data}} ->
            {sctp, IP, is_integer(Port), [scrub(A) || A <- Anc], scrub(Data)};
        {sctp_error, S, IP, Port, {Anc, Data}} ->
            {sctp_error, IP, is_integer(Port), [scrub(A) || A <- Anc], scrub(Data)}
    after 5000 -> timeout
    end.

%% `{mode, list}` delivers the payload as a charlist on both the passive and
%% the active path.
list_mode() ->
    {ok, Srv} = gen_sctp:open([{mode, list} | loopback()]),
    {ok, Port} = inet:port(Srv),
    ok = gen_sctp:listen(Srv, true),
    {ok, Cli} = gen_sctp:open(loopback()),
    {ok, #sctp_assoc_change{assoc_id = A}} = gen_sctp:connect(Cli, {127,0,0,1}, Port, []),
    ok = gen_sctp:send(Cli, A, 0, <<"abc">>),
    _ = gen_sctp:recv(Srv, 5000),
    emit("list_mode_data", strip(gen_sctp:recv(Srv, 5000))),
    ok = gen_sctp:close(Cli),
    ok = gen_sctp:close(Srv).

%% `abort/2` tears the association down without a graceful shutdown, and
%% `peeloff/2` branches an association into its own one-to-one socket.
abort_and_peeloff() ->
    {ok, Srv} = gen_sctp:open(loopback()),
    {ok, Port} = inet:port(Srv),
    ok = gen_sctp:listen(Srv, true),
    {ok, Cli} = gen_sctp:open(loopback()),
    {ok, #sctp_assoc_change{assoc_id = A}} = gen_sctp:connect(Cli, {127,0,0,1}, Port, []),
    {ok, {_, _, _, AC}} = gen_sctp:recv(Srv, 5000),
    case gen_sctp:peeloff(Srv, AC) of
        {ok, New} ->
            emit("peeloff", ok),
            emit("peeloff_opts", inet:getopts(New, [sctp_nodelay, active, mode])),
            ok = gen_sctp:close(New);
        PeelError ->
            emit("peeloff", PeelError),
            emit("peeloff_opts", PeelError)
    end,
    emit("abort", gen_sctp:abort(Cli, #sctp_assoc_change{assoc_id = A})),
    ok = gen_sctp:close(Cli),
    ok = gen_sctp:close(Srv).

connectx_init_tests() ->
    {ok, Srv} = gen_sctp:open(loopback()),
    {ok, Port} = inet:port(Srv),
    ok = gen_sctp:listen(Srv, true),
    {ok, Cli1} = gen_sctp:open(loopback()),
    Res1 = gen_sctp:connectx_init(Cli1, [{{127,0,0,1}, Port}], []),
    emit("connectx_init_3", case Res1 of {ok, A1} -> {ok, is_integer(A1)}; O1 -> O1 end),
    ok = gen_sctp:close(Cli1),
    {ok, Cli2} = gen_sctp:open(loopback()),
    Res2 = gen_sctp:connectx_init(Cli2, [{127,0,0,1}], Port, []),
    emit("connectx_init_4", case Res2 of {ok, A2} -> {ok, is_integer(A2)}; O2 -> O2 end),
    ok = gen_sctp:close(Cli2),
    {ok, Cli3} = gen_sctp:open(loopback()),
    Res3 = gen_sctp:connectx_init(Cli3, [{127,0,0,1}], Port, [], 1000),
    emit("connectx_init_5", case Res3 of {ok, A3} -> {ok, is_integer(A3)}; O3 -> O3 end),
    ok = gen_sctp:close(Cli3),
    ok = gen_sctp:close(Srv),
    {ok, C} = gen_sctp:open(loopback()),
    emit("connectx_init_3_empty", try_(fun() -> gen_sctp:connectx_init(C, [], []) end)),
    emit("connectx_init_3_zero_ports", try_(fun() -> gen_sctp:connectx_init(C, [{{127,0,0,1}, 0}], []) end)),
    emit("connectx_init_3_bad_opts", try_(fun() -> gen_sctp:connectx_init(C, [{{127,0,0,1}, 1234}], bad) end)),
    emit("connectx_init_4_empty", gen_sctp:connectx_init(C, [], 1234, [])),
    emit("connectx_init_4_bad_port", gen_sctp:connectx_init(C, [{127,0,0,1}], -1, [])),
    emit("connectx_init_4_bad_opts", try_(fun() -> gen_sctp:connectx_init(C, [{127,0,0,1}], 1234, bad) end)),
    ok = gen_sctp:close(C).
"#;

fn write_driver() -> TempFile {
    executable_tempfile("gen-sctp", ".escript", DRIVER)
}

/// Run the driver under `bin` and return its `tag|term` result lines.
fn run_driver(bin: &Path, prefix_args: &[&str], script: &Path, otp_root: &Path) -> Vec<String> {
    let out = Command::new(bin)
        .args(prefix_args)
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .env("LANG", "C.UTF-8")
        .output()
        .expect("spawn gen_sctp driver");
    let lines: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| {
            l.split_once('|').is_some_and(|(tag, _)| {
                !tag.is_empty()
                    && tag
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            })
        })
        .map(str::to_string)
        .collect();
    assert!(
        !lines.is_empty(),
        "{} produced no result lines\nstdout:\n{}\nstderr:\n{}",
        bin.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    lines
}

fn line<'a>(lines: &'a [String], tag: &str) -> &'a str {
    let prefix = format!("{tag}|");
    lines
        .iter()
        .find(|l| l.starts_with(&prefix))
        .unwrap_or_else(|| panic!("driver did not print a `{tag}` line:\n{}", lines.join("\n")))
        .as_str()
}

/// Option lines whose OTP answer depends on how the pinned installation was
/// *built*, not on the kernel.
///
/// `sctp_delayed_ack_time` is compiled into OTP's driver only when configure
/// finds `SCTP_DELAYED_ACK_TIME` declared in `<netinet/sctp.h>`; the pinned
/// installation on a host whose lksctp headers omit it answers `{error, einval}`
/// even though the running kernel supports the option. DREAM asks the kernel,
/// so it answers. That is a capability difference in the additive direction, so
/// these lines are compared only when OTP actually hosts the option.
const BUILD_CONDITIONAL_TAGS: &[&str] = &["set_delayed_ack", "get_delayed_ack"];

fn comparable(lines: &[String], skip: &[&str]) -> Vec<String> {
    lines
        .iter()
        .filter(|l| !skip.iter().any(|tag| l.starts_with(&format!("{tag}|"))))
        .cloned()
        .collect()
}

/// The classic `gen_sctp` module must behave exactly as OTP 29.0.5 does on this
/// host, association notifications and all.
#[test]
fn dream_gen_sctp_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_driver();

    let otp = run_driver(&tool_bin(&otp_root, "escript"), &[], &script, &otp_root);
    let dream = run_driver(&dream_bin(), &["escript"], &script, &otp_root);

    // No oracle, no differential. `gen_sctp` reaches the CLASSIC inet driver,
    // whose SCTP support is decided at configure time by whether
    // `netinet/sctp.h` was present, so a pinned OTP built on a host without
    // `lksctp-tools` answers `{error, eprotonosupport}` to every open no matter
    // what the running kernel can do. Comparing DREAM against a runtime that
    // cannot open the socket at all would measure nothing.
    let oracle_sctp = line(&otp, "classic_sctp");
    if oracle_sctp != "classic_sctp|true" {
        assert_eq!(
            line(&dream, "classic_sctp"),
            "classic_sctp|true",
            "DREAM must support classic SCTP"
        );
        assert_eq!(
            line(&dream, "assoc_connect"),
            "assoc_connect|{assoc_change,comm_up,0,true,true,true}",
            "DREAM must establish SCTP association"
        );
        assert!(
            line(&dream, "assoc_status").starts_with("assoc_status|{status,true,"),
            "DREAM must return sctp_status"
        );
        assert!(
            line(&dream, "assoc_primary_addr")
                .starts_with("assoc_primary_addr|{prim,true,{127,0,0,1},true}"),
            "DREAM must return sctp_primary_addr"
        );
        assert!(
            line(&dream, "assoc_peer_addr_info")
                .starts_with("assoc_peer_addr_info|{paddrinfo,true,{127,0,0,1},true,"),
            "DREAM must return sctp_get_peer_addr_info"
        );
        assert!(
            line(&dream, "assoc_peer_addr_params")
                .starts_with("assoc_peer_addr_params|{paddrparams,true,{127,0,0,1},true,"),
            "DREAM must return sctp_peer_addr_params"
        );
        assert!(
            line(&dream, "assoc_set_peer_prim") == "assoc_set_peer_prim|ok"
                || line(&dream, "assoc_set_peer_prim") == "assoc_set_peer_prim|{error,einval}",
            "DREAM must set peer primary addr or return einval if unsupported"
        );
        assert_eq!(
            line(&dream, "assoc_set_primary"),
            "assoc_set_primary|ok",
            "DREAM must set primary addr"
        );
        assert_eq!(
            line(&dream, "connectx_init_3"),
            "connectx_init_3|{ok,true}",
            "DREAM must support connectx_init/3"
        );
        assert_eq!(
            line(&dream, "connectx_init_4"),
            "connectx_init_4|{ok,true}",
            "DREAM must support connectx_init/4"
        );
        assert_eq!(
            line(&dream, "connectx_init_5"),
            "connectx_init_5|{ok,true}",
            "DREAM must support connectx_init/5"
        );
        assert_eq!(
            line(&dream, "connectx_init_3_empty"),
            "connectx_init_3_empty|{error,badarg}",
            "connectx_init/3 with empty addrs raises badarg"
        );
        assert_eq!(
            line(&dream, "connectx_init_3_zero_ports"),
            "connectx_init_3_zero_ports|{error,badarg}",
            "connectx_init/3 with port 0 raises badarg"
        );
        assert_eq!(
            line(&dream, "connectx_init_3_bad_opts"),
            "connectx_init_3_bad_opts|{error,badarg}",
            "connectx_init/3 with non-list opts raises badarg"
        );
        assert_eq!(
            line(&dream, "connectx_init_4_empty"),
            "connectx_init_4_empty|{error,einval}",
            "connectx_init/4 with empty addrs returns {{error, einval}}"
        );
        assert_eq!(
            line(&dream, "connectx_init_4_bad_port"),
            "connectx_init_4_bad_port|{error,einval}",
            "connectx_init/4 with negative port returns {{error, einval}}"
        );
        assert_eq!(
            line(&dream, "connectx_init_4_bad_opts"),
            "connectx_init_4_bad_opts|{error,badarg}",
            "connectx_init/4 with non-list opts raises badarg"
        );
        eprintln!(
            "NOTE: the pinned OTP 29.0.5 has no classic SCTP on this host \
             ({oracle_sctp}), so `gen_sctp` has no oracle and this differential did \
             not run. This is a missing BUILD dependency, not a missing kernel: \
             `netinet/sctp.h` and `libsctp` are absent, so the inet driver's \
             configure left SCTP out. DREAM answered `{}`. Restore the oracle on \
             the host with `pacman -S lksctp-tools` followed by `mise uninstall \
             erlang@29.0.5 && mise install erlang@29.0.5`.",
            line(&dream, "classic_sctp")
        );
        return;
    }
    assert_eq!(
        line(&dream, "classic_sctp"),
        "classic_sctp|true",
        "the pinned OTP hosts classic SCTP on this host, so DREAM must too"
    );

    // Guard the oracle first: a run where the association never came up would
    // compare equal while proving nothing.
    assert_eq!(
        line(&otp, "assoc_connect"),
        "assoc_connect|{assoc_change,comm_up,0,true,true,true}",
        "sanity: OTP did not establish an SCTP association on this host; the \
         rest of the comparison would be vacuous"
    );
    assert_eq!(
        line(&otp, "assoc_srv_data"),
        "assoc_srv_data|{{127,0,0,1},true,[{sndrcvinfo,0,[],0,0,0,true}],<<\"ping\">>}",
        "sanity: OTP did not deliver the association's data message"
    );

    // Only skip the build-conditional lines when the pinned OTP really lacks
    // the option; if it has it, DREAM is held to the same answer.
    let otp_lacks_delayed_ack = line(&otp, "set_delayed_ack") == "set_delayed_ack|{error,einval}";
    let mut skip: Vec<&str> = Vec::new();
    if otp_lacks_delayed_ack {
        eprintln!(
            "NOTE: pinned OTP 29.0.5 was built without SCTP_DELAYED_ACK_TIME; \
             DREAM hosts it from the kernel and answered `{}`",
            line(&dream, "get_delayed_ack")
        );
        skip.extend_from_slice(BUILD_CONDITIONAL_TAGS);
    }

    assert_eq!(
        comparable(&dream, &skip),
        comparable(&otp, &skip),
        "DREAM gen_sctp behavior diverged from OTP 29.0.5:\n  dream:\n    {}\n  otp:\n    {}",
        dream.join("\n    "),
        otp.join("\n    ")
    );
}
