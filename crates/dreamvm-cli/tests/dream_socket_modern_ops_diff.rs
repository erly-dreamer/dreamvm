//! Differential coverage of the modern `socket` module's *operation* surface
//! against the pinned OTP: the `prim_socket` entry points that are not options.
//!
//! The parity register recorded these as "absent on the modern socket host".
//! Driving them against the live OTP host first showed what absent meant in
//! practice: a `prim_socket` function DREAM did not intercept fell through to
//! `prim_socket.erl`, whose `nif_*` stub raises `error:notsup` -- loud, but not
//! an OTP-shaped answer -- while `ioctl` was refused one layer earlier because
//! DREAM advertised an empty `ioctl_requests` table.
//!
//! Two findings the register did not name:
//!
//! - Every host error DREAM could not name was reported as `einval`. The
//!   crate's errno mapping was a curated subset of `io::ErrorKind`, so
//!   `socket:ioctl(S, gifmtu, "nosuchif0")` answered `einval` where OTP
//!   answers `enodev`, and `atmark` on a datagram socket answered `einval`
//!   where OTP answers `enotty`. A wrong POSIX name is worse than a missing
//!   feature: it is indistinguishable from a real `einval`.
//! - `{socket, rcvtimeo}` and `{socket, sndtimeo}` -- the register's "timeouts"
//!   entry -- are refused by OTP itself. `esock` does its own timing, reports
//!   both unsupported, and answers `{error, {invalid, {socket_option, _}}}`.
//!   DREAM already matched exactly, so there was no gap to close.
//!
//! BEAM-compat (ADR 0008): the pinned OTP runs live as the oracle on the same
//! kernel, so a byte difference is a real divergence.
//!
//! Two normalisations are applied inside the driver, both for reasons that are
//! not behaviour:
//!
//! - Maps are printed as sorted key/value lists. `io_lib`'s `~p` walks a map in
//!   internal storage order, which the two runtimes do not share.
//! - `gifhwaddr` keeps only the leading six address bytes. OTP's
//!   `IOCTL_GET_REQUEST3_DECL` does not zero the `ifreq` before the call, so
//!   the trailing `sa_data` padding is whatever was on the C stack.

mod support;

use std::path::Path;
use std::process::Command;

use support::{TempFile, dream_bin, executable_tempfile, otp_root, tool_bin};

/// The modern-operations driver.
const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    ioctl_requests(),
    ioctl_capabilities(),
    fd_adoption(),
    vectored_sends(),
    stream_messages(),
    ipv4_ancillary(),
    ipv6_toggles(),
    timeouts(),
    halt(0).

%% ---- IPv4 receive-ancillary --------------------------------------------
%% Enabling one of these is the only way the matching control message reaches
%% `recvmsg`, so the probe reads the live control list rather than just the
%% option: an enable that is stored but never written to the descriptor looks
%% identical through `getopt` and produces nothing on the wire.
ipv4_ancillary() ->
    [p("ip_" ++ atom_to_list(N),
       fun() -> {ok, S} = socket:open(inet, dgram, udp),
                R = {socket:setopt(S, ip, N, true), socket:getopt(S, ip, N),
                     socket:is_supported(options, {ip, N})},
                socket:close(S), R end)
     || N <- [recvtos, recvttl, pktinfo, recvorigdstaddr, recvopts, retopts]],
    {ok, R} = socket:open(inet, dgram, udp),
    ok = socket:bind(R, #{family => inet, addr => loopback, port => 0}),
    {ok, #{port := P}} = socket:sockname(R),
    [socket:setopt(R, ip, N, true)
     || N <- [recvtos, recvttl, pktinfo, recvorigdstaddr]],
    {ok, W} = socket:open(inet, dgram, udp),
    Dest = #{family => inet, addr => loopback, port => P},
    ok = socket:sendto(W, <<"anc">>, Dest),
    p("ip_ctrl_delivered",
      fun() -> case socket:recvmsg(R, 2000) of
                   {ok, #{ctrl := C}} -> bytype(C);
                   O -> O end end),
    %% The send side: a per-datagram tos and ttl the receiver reads back.
    p("ip_sendmsg_tos",
      fun() -> socket:sendmsg(W, #{addr => Dest, iov => [<<"t">>],
                                   ctrl => [#{level => ip, type => tos,
                                              value => 8}]}) end),
    p("ip_sendmsg_tos_arrives",
      fun() -> case socket:recvmsg(R, 2000) of
                   {ok, #{ctrl := C}} -> bytype([X || X = #{type := tos} <- C]);
                   O -> O end end),
    p("ip_sendmsg_ttl",
      fun() -> socket:sendmsg(W, #{addr => Dest, iov => [<<"u">>],
                                   ctrl => [#{level => ip, type => ttl,
                                              value => 33}]}) end),
    p("ip_sendmsg_ttl_arrives",
      fun() -> case socket:recvmsg(R, 2000) of
                   {ok, #{ctrl := C}} -> bytype([X || X = #{type := ttl} <- C]);
                   O -> O end end),
    p("ip_sendmsg_unknown_type",
      fun() -> socket:sendmsg(W, #{addr => Dest, iov => [<<"v">>],
                                   ctrl => [#{level => ip, type => nosuch,
                                              value => 1}]}) end),
    socket:close(R), socket:close(W).

%% ---- IPv6 protocol toggles ----------------------------------------------
%% Several of these are refused by the kernel on an ordinary socket. That is
%% the point: the refusal is the host's, so DREAM reports `eperm`, `einval` or
%% `enoprotoopt` where OTP does rather than inventing a success.
ipv6_toggles() ->
    [p("v6_" ++ atom_to_list(N),
       fun() -> {ok, S} = socket:open(inet6, dgram, udp),
                ok = socket:bind(S, #{family => inet6, addr => loopback,
                                      port => 0}),
                R = {socket:setopt(S, ipv6, N, V), socket:getopt(S, ipv6, N),
                     socket:is_supported(options, {ipv6, N})},
                socket:close(S), R end)
     || {N, V} <- [{authhdr, true}, {dstopts, true}, {hopopts, true},
                   {mtu_discover, want}, {recverr, true}, {router_alert, 0},
                   {rthdr, true}, {mtu, 1280}, {addrform, inet}]],
    p("v6_mtu_discover_modes",
      fun() -> {ok, S} = socket:open(inet6, dgram, udp),
               R = [{V, socket:setopt(S, ipv6, mtu_discover, V),
                     socket:getopt(S, ipv6, mtu_discover)}
                    || V <- [want, dont, do, probe]],
               socket:close(S), R end),
    p("v6_mtu_connected",
      fun() -> {ok, S} = socket:open(inet6, dgram, udp),
               ok = socket:connect(S, #{family => inet6, addr => loopback,
                                        port => 9}),
               R = {socket:setopt(S, ipv6, mtu, 1280),
                    socket:getopt(S, ipv6, mtu)},
               socket:close(S), R end),
    p("v6_addrform_unconnected",
      fun() -> {ok, S} = socket:open(inet6, stream, tcp),
               R = socket:setopt(S, ipv6, addrform, inet),
               socket:close(S), R end),
    p("v6_bad_mtu_discover",
      fun() -> {ok, S} = socket:open(inet6, dgram, udp),
               R = socket:setopt(S, ipv6, mtu_discover, nosuchmode),
               socket:close(S), R end).

%% Order control messages by their type rather than by the maps themselves:
%% `lists:sort/1` on maps depends on map term ordering, which the two runtimes
%% do not currently agree on (see `docs/reference/otp-parity-gaps.md`). The
%% `origdstaddr` port is the receiver's own ephemeral port, so it is dropped.
bytype(C) ->
    [norm(M) || {_, M} <- lists:sort([{maps:get(type, M), scrub(M)} || M <- C])].

scrub(#{type := origdstaddr, value := V} = M) ->
    M#{data => scrubbed, value => maps:remove(port, V)};
scrub(M) -> M.

%% ---- sendv / sendmmsg ---------------------------------------------------
%% Malformed input is where these two differ most from their neighbours: OTP
%% raises rather than returning, and the exact class and reason are part of the
%% contract callers already depend on.
vectored_sends() ->
    {C, A} = pair(),
    p("sendv_two_parts", fun() -> socket:sendv(C, [<<"he">>, <<"llo">>]) end),
    p("sendv_arrives", fun() -> socket:recv(A, 5, 2000) end),
    p("sendv_empty", fun() -> socket:sendv(C, []) end),
    p("sendv_not_a_list", fun() -> socket:sendv(C, <<"x">>) end),
    p("sendv_atom_element", fun() -> socket:sendv(C, [foo]) end),
    p("sendv_improper_list", fun() -> socket:sendv(C, [<<"a">> | bad]) end),
    p("sendv_nested_iolist", fun() -> socket:sendv(C, [[<<"a">>]]) end),
    p("sendv_nowait", fun() -> socket:sendv(C, [<<"q">>], nowait) end),
    p("sendv_nowait_arrives", fun() -> socket:recv(A, 1, 2000) end),
    socket:close(C),
    p("sendv_closed", fun() -> socket:sendv(C, [<<"z">>]) end),
    socket:close(A),
    U = udp(),
    {ok, #{port := UPort}} = socket:sockname(U),
    D = #{family => inet, addr => loopback, port => UPort},
    p("sendmmsg_two", fun() -> socket:sendmmsg(U, [#{addr => D, iov => [<<"m1">>]},
                                                   #{addr => D, iov => [<<"m2">>]}],
                                               [], 2000) end),
    p("sendmmsg_first", fun() -> socket:recv(U, 2, 2000) end),
    p("sendmmsg_second", fun() -> socket:recv(U, 2, 2000) end),
    p("sendmmsg_empty", fun() -> socket:sendmmsg(U, [], [], 2000) end),
    p("sendmmsg_not_a_list", fun() -> socket:sendmmsg(U, notalist, [], 2000) end),
    p("sendmmsg_msg_not_a_map", fun() -> socket:sendmmsg(U, [notamap], [], 2000) end),
    p("sendmmsg_addr_not_a_map",
      fun() -> socket:sendmmsg(U, [#{addr => bad, iov => [<<"x">>]}], [], 2000) end),
    p("sendmmsg_addr_without_family",
      fun() -> socket:sendmmsg(U, [#{addr => #{}, iov => [<<"x">>]}], [], 2000) end),
    p("sendmmsg_addr_bogus_family",
      fun() -> socket:sendmmsg(U, [#{addr => #{family => bogus}, iov => [<<"x">>]}],
                               [], 2000) end),
    p("sendmmsg_addr_defaults_to_any",
      fun() -> socket:sendmmsg(U, [#{addr => #{family => inet}, iov => [<<"x">>]}],
                               [], 2000) end),
    p("sendmmsg_unknown_flag",
      fun() -> socket:sendmmsg(U, [#{addr => D, iov => [<<"x">>]}], [nosuchflag], 2000) end),
    p("sendmmsg_no_addr_unconnected",
      fun() -> socket:sendmmsg(U, [#{iov => [<<"x">>]}], [], 2000) end),
    %% One call submits at most 1024 messages; entries past that batch are
    %% only checked to be maps.
    Batch = [#{addr => D, iov => [<<"b">>]} || _ <- lists:seq(1, 1024)],
    p("sendmmsg_bad_iov_past_batch",
      fun() -> socket:sendmmsg(U, Batch ++ [#{addr => D, iov => bad}], [], 2000) end),
    p("sendmmsg_no_iov_past_batch",
      fun() -> socket:sendmmsg(U, Batch ++ [#{addr => D}], [], 2000) end),
    socket:close(U),
    p("sendmmsg_closed",
      fun() -> socket:sendmmsg(U, [#{addr => D, iov => [<<"x">>]}], [], 2000) end).

%% ---- stream sendmsg / recvmsg -------------------------------------------
%% A stream's message map carries no `addr`: the peer is fixed. End of stream
%% is `{error, closed}`, as it is for `recv/3`.
stream_messages() ->
    {C, A} = pair(),
    p("stream_sendmsg", fun() -> socket:sendmsg(C, #{iov => [<<"ab">>, <<"cd">>]}) end),
    p("stream_recvmsg",
      fun() -> case socket:recvmsg(A, 2000) of
                   {ok, M} -> {ok, maps:get(iov, M), maps:get(ctrl, M),
                               maps:get(flags, M), maps:is_key(addr, M)};
                   O -> O end end),
    %% A connected stream ignores a destination rather than rejecting it.
    p("stream_sendmsg_with_addr",
      fun() -> socket:sendmsg(C, #{addr => #{family => inet, addr => loopback,
                                             port => 9},
                                   iov => [<<"z">>]}) end),
    p("stream_recvmsg_after_addr",
      fun() -> case socket:recvmsg(A, 2000) of
                   {ok, M} -> {ok, maps:get(iov, M)};
                   O -> O end end),
    p("stream_sendmsg_empty_iov", fun() -> socket:sendmsg(C, #{iov => []}) end),
    p("stream_sendmsg_no_iov", fun() -> socket:sendmsg(C, #{}) end),
    p("stream_sendmsg_unknown_ctrl_level",
      fun() -> socket:sendmsg(C, #{iov => [<<"q">>],
                                   ctrl => [#{level => nosuch, type => 1,
                                              data => <<0>>}]}) end),
    p("stream_recvmsg_nowait",
      fun() -> case socket:recvmsg(A, 0, 0, [], nowait) of
                   {select, {select_info, Tag, Ref}} -> {select, Tag, is_reference(Ref)};
                   O -> O end end),
    socket:close(A),
    p("stream_recvmsg_closed", fun() -> socket:recvmsg(A, 100) end),
    socket:close(C).

pair() ->
    {ok, L} = socket:open(inet, stream, tcp),
    ok = socket:bind(L, #{family => inet, addr => loopback, port => 0}),
    ok = socket:listen(L),
    {ok, #{port := P}} = socket:sockname(L),
    {ok, C} = socket:open(inet, stream, tcp),
    ok = socket:connect(C, #{family => inet, addr => loopback, port => P}),
    {ok, A} = socket:accept(L),
    socket:close(L),
    {C, A}.

udp() ->
    {ok, U} = socket:open(inet, dgram, udp),
    ok = socket:bind(U, #{family => inet, addr => loopback, port => 0}),
    U.

%% ---- opening an existing descriptor -------------------------------------
%% `socket:open(FD, Opts)` adopts a descriptor the caller already owns. The
%% domain, type and protocol come from the descriptor itself; the options map
%% is only the fallback for a host that cannot report one. Raw descriptor
%% numbers are never compared -- the two runtimes allocate their own -- only
%% the relations between them.
fd_adoption() ->
    {ok, S} = socket:open(inet, stream, tcp),
    ok = socket:bind(S, #{family => inet, addr => loopback, port => 0}),
    {ok, F} = socket:getopt(S, otp, fd),
    p("otp_fd_is_int", fun() -> is_integer(F) end),
    p("socket_domain", fun() -> socket:getopt(S, socket, domain) end),
    p("socket_type", fun() -> socket:getopt(S, socket, type) end),
    p("socket_acceptconn_fresh", fun() -> socket:getopt(S, socket, acceptconn) end),
    p("socket_domain_is_readonly",
      fun() -> socket:setopt(S, socket, domain, inet) end),
    p("socket_acceptconn_is_readonly",
      fun() -> socket:setopt(S, socket, acceptconn, true) end),
    {ok, A} = socket:open(F, #{}),
    p("dup_gets_own_fd", fun() -> {ok, F2} = socket:getopt(A, otp, fd), F2 =/= F end),
    p("dup_shares_binding", fun() -> socket:sockname(A) =:= socket:sockname(S) end),
    FdCountBeforeNodup = proc_fd_count(),
    {ok, B} = socket:open(F, #{dup => false}),
    FdCountAfterNodup = proc_fd_count(),
    p("nodup_zero_extra_fds",
      fun() -> case {FdCountBeforeNodup, FdCountAfterNodup} of
                   {N0, N1} when is_integer(N0), is_integer(N1) -> N1 - N0;
                   _ -> unsupported
               end end),
    p("nodup_reports_callers_fd", fun() -> {ok, F} =:= socket:getopt(B, otp, fd) end),
    p("nodup_meta", fun() -> {socket:getopt(B, socket, domain),
                             socket:getopt(B, socket, type),
                             socket:getopt(B, socket, protocol)} end),
    ok = socket:close(B),
    p("nodup_close_leaves_original",
      fun() -> socket:sockname(S) =/= {error, closed} end),
    ok = socket:close(A),
    p("dup_close_leaves_original",
      fun() -> socket:sockname(S) =/= {error, closed} end),
    %% Domain and type are resolved before the descriptor is touched, so a bad
    %% fd whose options name neither reports the missing option, not `ebadf`.
    p("adopt_negative_with_hints",
      fun() -> opened(socket:open(-1, #{domain => inet, type => stream})) end),
    p("adopt_negative_nodup_with_hints",
      fun() ->
          case socket:open(-1, #{dup => false, domain => inet, type => dgram}) of
              {ok, SNeg} ->
                  OptFd = socket:getopt(SNeg, otp, fd),
                  Ctype = maps:get(ctype, socket:info(SNeg)),
                  SockName = socket:sockname(SNeg),
                  CloseRes = socket:close(SNeg),
                  {opened, OptFd, Ctype, SockName, CloseRes};
              Other -> Other
          end
      end),
    p("adopt_unused_with_hints",
      fun() -> opened(socket:open(99999, #{domain => inet, type => stream})) end),
    p("adopt_unused_nodup_with_hints",
      fun() ->
          case socket:open(99999, #{dup => false, domain => inet, type => stream}) of
              {ok, SClosed} ->
                  OptFd = socket:getopt(SClosed, otp, fd),
                  Ctype = maps:get(ctype, socket:info(SClosed)),
                  SockName = socket:sockname(SClosed),
                  CloseRes = socket:close(SClosed),
                  {opened, OptFd, Ctype, SockName, CloseRes};
              Other -> Other
          end
      end),
    p("adopt_unused_no_hints", fun() -> opened(socket:open(99999, #{})) end),
    p("adopt_unused_type_only",
      fun() -> opened(socket:open(99999, #{type => stream})) end),
    p("adopt_unused_domain_only",
      fun() -> opened(socket:open(99999, #{domain => inet})) end),
    p("adopt_non_socket_fd", fun() -> opened(socket:open(0, #{})) end),
    p("adopt_non_socket_fd_hints",
      fun() -> opened(socket:open(0, #{domain => inet, type => stream})) end),
    p("adopt_bad_protocol",
      fun() -> opened(socket:open(99999, #{domain => inet, type => stream,
                                           protocol => nosuchproto})) end),
    %% An adopted descriptor must be usable, not merely registered: a listener
    %% accepts, a connected stream sends and receives, a datagram socket
    %% round-trips.
    ok = socket:listen(S),
    p("acceptconn_after_listen", fun() -> socket:getopt(S, socket, acceptconn) end),
    {ok, #{port := Port}} = socket:sockname(S),
    {ok, LFD} = socket:getopt(S, otp, fd),
    {ok, AL} = socket:open(LFD, #{}),
    p("adopted_listener_acceptconn", fun() -> socket:getopt(AL, socket, acceptconn) end),
    {ok, C} = socket:open(inet, stream, tcp),
    ok = socket:connect(C, #{family => inet, addr => loopback, port => Port}),
    {ok, Acc} = socket:accept(AL, 2000),
    {ok, CFD} = socket:getopt(C, otp, fd),
    {ok, AC} = socket:open(CFD, #{}),
    p("adopted_stream_peername", fun() -> socket:peername(AC) =:= socket:peername(C) end),
    ok = socket:send(AC, <<"hey">>),
    p("adopted_stream_sends", fun() -> socket:recv(Acc, 3, 2000) end),
    ok = socket:send(Acc, <<"yo">>),
    p("adopted_stream_receives", fun() -> socket:recv(AC, 2, 2000) end),
    socket:close(AC), socket:close(Acc), socket:close(C),
    socket:close(AL), socket:close(S),
    {ok, U} = socket:open(inet, dgram, udp),
    ok = socket:bind(U, #{family => inet, addr => loopback, port => 0}),
    {ok, UFD} = socket:getopt(U, otp, fd),
    {ok, AU} = socket:open(UFD, #{}),
    {ok, #{port := UPort}} = socket:sockname(AU),
    ok = socket:sendto(AU, <<"dg">>, #{family => inet, addr => loopback,
                                       port => UPort}),
    p("adopted_dgram_roundtrip",
      fun() -> {ok, {_, <<"dg">>}} = socket:recvfrom(AU, 2, 2000), true end),
    p("adopted_dgram_type", fun() -> socket:getopt(AU, socket, type) end),
    {ok, WU} = socket:open(UFD, #{dup => false}),
    {ok, SenderU} = socket:open(inet, dgram, udp),
    DestU = #{family => inet, addr => loopback, port => UPort},
    p("nodup_steals_select_from_orig",
      fun() ->
          {select, IU1} = socket:recvfrom(U, 0, [], nowait),
          {select, IW1} = socket:recvfrom(WU, 0, [], nowait),
          ok = socket:sendto(SenderU, <<"s1">>, DestU),
          Winners1 = collect_select_tags(U, IU1, WU, IW1),
          {ok, {_, <<"s1">>}} = socket:recvfrom(WU, 0, [], 1000),
          _ = socket:cancel(U, IU1),
          Winners1
      end),
    p("orig_reclaims_select_from_nodup",
      fun() ->
          {select, IW2} = socket:recvfrom(WU, 0, [], nowait),
          {select, IU2} = socket:recvfrom(U, 0, [], nowait),
          ok = socket:sendto(SenderU, <<"s2">>, DestU),
          Winners2 = collect_select_tags(U, IU2, WU, IW2),
          {ok, {_, <<"s2">>}} = socket:recvfrom(U, 0, [], 1000),
          _ = socket:cancel(WU, IW2),
          Winners2
      end),
    %% Cancelling or closing the handle whose select was stolen takes the
    %% descriptor back (`enif_select` CANCEL and STOP steal too), so the newer
    %% select on the other handle never fires. `prim_socket` reports both
    %% stolen selects as already sent.
    p("cancel_superseded_nodup_drops_newer_select",
      fun() ->
          {ok, WA} = socket:open(UFD, #{dup => false}),
          {ok, WB} = socket:open(UFD, #{dup => false}),
          {select, IA} = socket:recvfrom(WA, 0, [], nowait),
          {select, IB} = socket:recvfrom(WB, 0, [], nowait),
          CancelA = prim_cancel(WA, recvfrom, IA),
          ok = socket:sendto(SenderU, <<"c1">>, DestU),
          Winners = collect_select_tags(WA, IA, WB, IB),
          CancelB = prim_cancel(WB, recvfrom, IB),
          {ok, {_, <<"c1">>}} = socket:recvfrom(U, 0, [], 1000),
          socket:close(WA), socket:close(WB),
          {CancelA, Winners, CancelB}
      end),
    p("close_superseded_nodup_drops_newer_select",
      fun() ->
          {ok, WC} = socket:open(UFD, #{dup => false}),
          {ok, WD} = socket:open(UFD, #{dup => false}),
          {select, IC} = socket:recvfrom(WC, 0, [], nowait),
          {select, ID} = socket:recvfrom(WD, 0, [], nowait),
          ok = socket:close(WC),
          ok = socket:sendto(SenderU, <<"c2">>, DestU),
          Winners = collect_select_tags(WC, IC, WD, ID),
          CancelD = prim_cancel(WD, recvfrom, ID),
          {ok, {_, <<"c2">>}} = socket:recvfrom(U, 0, [], 1000),
          socket:close(WD),
          {Winners, CancelD}
      end),
    socket:close(SenderU),
    socket:close(WU),
    socket:close(AU), socket:close(U).

%% `socket:cancel/2` folds `select_sent` into `ok`; the NIF result tells the
%% two apart.
prim_cancel({'$socket', SockRef}, Op, {select_info, _, Handle}) ->
    prim_socket:cancel(SockRef, Op, Handle).

collect_select_tags(Orig, {select_info, _, OrigH}, Wrap, {select_info, _, WrapH}) ->
    collect_select_tags(Orig, OrigH, Wrap, WrapH, []).

collect_select_tags(Orig, OrigH, Wrap, WrapH, Acc) ->
    Timeout = case Acc of [] -> 1000; _ -> 30 end,
    receive
        {'$socket', Orig, select, OrigH} ->
            collect_select_tags(Orig, OrigH, Wrap, WrapH, [orig | Acc]);
        {'$socket', Wrap, select, WrapH} ->
            collect_select_tags(Orig, OrigH, Wrap, WrapH, [wrap | Acc])
    after Timeout ->
        lists:reverse(Acc)
    end.

%% Collapse a successful open: the handle prints differently by design.
opened({ok, S}) -> catch socket:close(S), opened;
opened(Other) -> Other.

proc_fd_count() ->
    case file:list_dir("/proc/self/fd") of
        {ok, Entries} -> length(Entries);
        _ -> unsupported
    end.

%% ---- ioctl --------------------------------------------------------------
ioctl_requests() ->
    {ok, U} = socket:open(inet, dgram, udp),
    p("gifconf_shape", fun() ->
        {ok, L} = socket:ioctl(U, gifconf),
        {is_list(L), length(L) > 0,
         lists:all(fun(#{name := N, addr := #{family := inet}}) ->
                       is_list(N);
                      (_) -> false
                   end, L)}
      end),
    p("udp_nread", fun() -> socket:ioctl(U, nread) end),
    %% `atmark` is a stream notion; a datagram socket reports the host's
    %% `enotty`, which is precisely the name a partial errno table loses.
    p("udp_atmark", fun() -> socket:ioctl(U, atmark) end),
    [p("get_" ++ atom_to_list(R),
       fun() -> hw(socket:ioctl(U, R, "lo")) end)
     || R <- [gifindex, gifflags, gifaddr, gifdstaddr, gifbrdaddr,
              gifnetmask, gifmtu, gifhwaddr, gifmap, giftxqlen]],
    p("gifname_1", fun() -> socket:ioctl(U, gifname, 1) end),
    p("gifname_0", fun() -> socket:ioctl(U, gifname, 0) end),
    p("gifname_missing", fun() -> socket:ioctl(U, gifname, 424242) end),
    p("gifmtu_missing", fun() -> socket:ioctl(U, gifmtu, "nosuchif0") end),
    p("gifindex_missing", fun() -> socket:ioctl(U, gifindex, "nosuchif0") end),
    p("ioctl_unknown_request", fun() -> socket:ioctl(U, no_such_request) end),
    p("ioctl_wrong_arity", fun() -> socket:ioctl(U, gifconf, "lo") end),
    p("ioctl_name_not_string", fun() -> socket:ioctl(U, gifmtu, <<"lo">>) end),
    %% Set requests reach the kernel, so an unprivileged process sees `eperm`
    %% rather than a fabricated success.
    p("sifmtu", fun() -> socket:ioctl(U, sifmtu, "lo", 65000) end),
    p("siftxqlen", fun() -> socket:ioctl(U, siftxqlen, "lo", 900) end),
    p("sifflags", fun() -> socket:ioctl(U, sifflags, "lo", #{up => true}) end),
    p("sifaddr", fun() -> socket:ioctl(U, sifaddr, "lo",
                                       #{family => inet, addr => {127,0,0,2},
                                         port => 0}) end),
    %% `socket.erl` has clauses for these two, but the NIF never registers
    %% them, so OTP rejects both as unknown requests.
    p("sifnetmask_unregistered",
      fun() -> socket:ioctl(U, sifnetmask, "lo",
                            #{family => inet, addr => {255,0,0,0}, port => 0}) end),
    p("sifhwaddr_unregistered",
      fun() -> socket:ioctl(U, sifhwaddr, "lo",
                            #{family => ether, addr => <<1,2,3,4,5,6>>}) end),
    socket:close(U),
    p("ioctl_closed", fun() -> socket:ioctl(U, nread) end),
    p("ioctl3_closed", fun() -> socket:ioctl(U, gifmtu, "lo") end),
    {ok, T} = socket:open(inet, stream, tcp),
    p("tcp_atmark", fun() -> socket:ioctl(T, atmark) end),
    p("tcp_nread", fun() -> socket:ioctl(T, nread) end),
    socket:close(T),
    {ok, L} = socket:open(local, dgram),
    p("local_nread", fun() -> socket:ioctl(L, nread) end),
    p("local_gifmtu", fun() -> socket:ioctl(L, gifmtu, "lo") end),
    socket:close(L).

%% The capability tables are a promise: every name reported here has a working
%% call behind it.
ioctl_capabilities() ->
    p("supports_ioctl_requests",
      fun() -> lists:sort(socket:supports(ioctl_requests)) end),
    p("supports_ioctl_flags",
      fun() -> lists:sort(socket:supports(ioctl_flags)) end),
    p("is_supported_requests", fun() -> socket:is_supported(ioctl_requests) end),
    p("is_supported_flags", fun() -> socket:is_supported(ioctl_flags) end),
    [p("is_supported_request_" ++ atom_to_list(R),
       fun() -> socket:is_supported(ioctl_requests, R) end)
     || R <- [gifconf, nread, sifmtu, no_such_request]],
    [p("is_supported_flag_" ++ atom_to_list(F),
       fun() -> socket:is_supported(ioctl_flags, F) end)
     || F <- [up, loopback, simplex, no_such_flag]].

%% ---- timeouts -----------------------------------------------------------
%% The register listed these as missing. OTP refuses them too: esock owns its
%% own timing and never installs SO_RCVTIMEO/SO_SNDTIMEO.
timeouts() ->
    {ok, S} = socket:open(inet, stream, tcp),
    [p("timeo_" ++ atom_to_list(N) ++ "_set",
       fun() -> socket:setopt(S, socket, N, #{sec => 1, usec => 0}) end)
     || N <- [rcvtimeo, sndtimeo]],
    [p("timeo_" ++ atom_to_list(N) ++ "_get",
       fun() -> socket:getopt(S, socket, N) end)
     || N <- [rcvtimeo, sndtimeo]],
    [p("timeo_" ++ atom_to_list(N) ++ "_sup",
       fun() -> socket:is_supported(options, {socket, N}) end)
     || N <- [rcvtimeo, sndtimeo]],
    socket:close(S).

%% Drop the uninitialised `sa_data` padding OTP's `ifreq` leaves behind.
hw({ok, #{family := F, addr := <<A:6/binary, _/binary>>}}) ->
    {ok, #{family => F, addr => A}};
hw(Other) -> Other.

p(Tag, F) ->
    R = try F() catch Cl:E -> {caught, Cl, E} end,
    io:format("~s|~0p~n", [Tag, norm(R)]).

%% Print maps as sorted pair lists: `~p` follows internal map order, which the
%% two runtimes do not share.
norm(M) when is_map(M) ->
    {'$map', [{K, norm(V)} || {K, V} <- lists:sort(maps:to_list(M))]};
norm(L) when is_list(L) -> [norm(E) || E <- L];
norm(T) when is_tuple(T) -> list_to_tuple(norm(tuple_to_list(T)));
norm(X) -> X.
"#;

fn write_driver() -> TempFile {
    executable_tempfile("socket-modern-ops", ".escript", DRIVER)
}

/// Run the driver under `bin` (prefixing `escript` for the dream subcommand)
/// and return the `tag|...` result lines, in driver order.
fn run_driver(bin: &Path, prefix_args: &[&str], script: &Path, otp_root: &Path) -> Vec<String> {
    let out = Command::new(bin)
        .args(prefix_args)
        .arg(script)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .env("LANG", "C.UTF-8")
        .output()
        .expect("spawn modern socket operations driver");
    assert!(
        out.status.success(),
        "{} modern socket driver failed: stdout:{} stderr:{}",
        bin.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|line| {
            line.split_once('|').is_some_and(|(tag, _)| {
                !tag.is_empty()
                    && tag
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            })
        })
        .map(str::to_string)
        .collect()
}

/// 23 ioctl probes, 10 more from the get-request sweep, 12 capability probes,
/// 34 fd-adoption probes, 25 vectored-send probes, 9 stream-message probes,
/// 12 IPv4-ancillary probes, 13 IPv6-toggle probes, and 6 timeout probes.
const PROBE_LINES: usize = 23 + 10 + 12 + 34 + 25 + 9 + 12 + 13 + 6;

/// The modern `socket` operation surface produces byte-identical results on
/// DREAM (`dreamvm escript`) and OTP 29.1.2 (`escript`).
#[test]
fn dream_socket_modern_operations_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_driver();

    let otp_lines = run_driver(&tool_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert_eq!(
        otp_lines.len(),
        PROBE_LINES,
        "sanity: OTP 29.1.2 modern-operations driver emitted {} lines (want \
         {PROBE_LINES}); the driver likely failed before completing -- \
         output:\n{}",
        otp_lines.len(),
        otp_lines.join("\n")
    );

    let dream_lines = run_driver(&dream_bin(), &["escript"], &script, &otp_root);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM's modern socket operation surface diverged from OTP 29.1.2"
    );
}

/// A `sifflags` request whose flag map OTP cannot encode.
///
/// `prim_socket:ioctl/4` calls `enc_ioctl_flags/1`, which answers
/// `{error, {invalid, {ioctl_flag, _}}}` for an unknown flag name or a
/// non-boolean value -- and then passes that *error tuple* straight on as the
/// `nif_ioctl/4` flags argument instead of returning it. The NIF decodes it as
/// a flag map and the emulator segfaults, so there is no oracle to diff
/// against: the pinned OTP dies on both inputs.
///
/// DREAM returns the error `enc_ioctl_flags` built and stays up. A crashing VM
/// is worse than a typed error, so this divergence is deliberate (noted
/// upstream OTP 29 `prim_socket_nif.c` segfault).
const SIFFLAGS_DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok, U} = socket:open(inet, dgram, udp),
    p("unknown_flag",
      fun() -> socket:ioctl(U, sifflags, "lo", #{no_such_flag => true}) end),
    p("bad_flag_value",
      fun() -> socket:ioctl(U, sifflags, "lo", #{up => yes}) end),
    p("survived", fun() -> true end),
    socket:close(U),
    halt(0).

p(Tag, F) ->
    R = try F() catch Cl:E -> {caught, Cl, E} end,
    io:format("~s|~0p~n", [Tag, R]).
"#;

/// DREAM answers an unencodable `sifflags` flag map with OTP's own structured
/// error and keeps running, where the pinned OTP segfaults.
#[test]
fn dream_rejects_unencodable_sifflags_where_otp_crashes() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = executable_tempfile("socket-sifflags", ".escript", SIFFLAGS_DRIVER);
    let lines = run_driver(&dream_bin(), &["escript"], &script, &otp_root);
    assert_eq!(
        lines,
        vec![
            "unknown_flag|{error,{invalid,{ioctl_flag,no_such_flag}}}",
            "bad_flag_value|{error,{invalid,{ioctl_flag,{up,yes}}}}",
            "survived|true",
        ],
        "DREAM must reject an unencodable sifflags map with OTP's \
         `enc_ioctl_flags` error and survive the call"
    );
}

/// Independent TCP and native-options behavior.
const NATIVE_OPS_DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok, S} = socket:open(inet, stream, tcp),
    p("setopt_reuseaddr", fun() -> socket:setopt_native(S, {socket, reuseaddr}, 1) end),
    p("getopt_reuseaddr", fun() -> socket:getopt_native(S, {socket, reuseaddr}, boolean) end),
    p("setopt_nodelay", fun() -> socket:setopt_native(S, {tcp, nodelay}, 1) end),
    p("getopt_nodelay", fun() -> socket:getopt_native(S, {tcp, nodelay}, boolean) end),
    p("setopt_raw", fun() -> socket:setopt_native(S, {6, 1}, 1) end),
    p("getopt_raw", fun() -> socket:getopt_native(S, {6, 1}, integer) end),
    p("setopt_bad_opt", fun() -> socket:setopt_native(S, {bad_level, bad_opt}, 1) end),
    p("getopt_bad_opt", fun() -> socket:getopt_native(S, {bad_level, bad_opt}, boolean) end),
    p("setopt_bad_val", fun() -> socket:setopt_native(S, {socket, reuseaddr}, bad_val) end),
    p("getopt_bad_spec", fun() -> socket:getopt_native(S, {socket, reuseaddr}, bad_spec) end),
    p("bind_not_list", fun() -> socket:bind(S, not_a_list, add) end),
    p("bind_bad_action", fun() -> socket:bind(S, [#{family => inet, addr => any, port => 0}], bad_action) end),
    p("bind_bad_elem_not_map", fun() -> socket:bind(S, [not_a_map], add) end),
    p("bind_improper", fun() -> socket:bind(S, [#{family => inet, addr => loopback, port => 0} | improper], add) end),
    p("peeloff_bad_assoc", fun() -> socket:peeloff(S, bad_assoc) end),
    p("socknames_bad_assoc", fun() -> socket:socknames(S, bad_assoc) end),
    p("peernames_bad_assoc", fun() -> socket:peernames(S, bad_assoc) end),
    socket:close(S),
    p("setopt_closed", fun() -> socket:setopt_native(S, {socket, reuseaddr}, 1) end),
    p("getopt_closed", fun() -> socket:getopt_native(S, {socket, reuseaddr}, boolean) end),
    halt(0).

p(Tag, F) ->
    R = try F() catch Cl:E -> {caught, Cl, E} end,
    io:format("~s|~0p~n", [Tag, R]).
"#;

/// SCTP-provider helpers exercised on TCP and closed descriptors.
/// OTP compiles their NIF bodies only with HAVE_SCTP, before socket-kind checks.
const SCTP_HELPER_DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok, S} = socket:open(inet, stream, tcp),
    p("bind_tcp", fun() -> socket:bind(S, [#{family => inet, addr => any, port => 0}], add) end),
    p("bind_tcp_rem", fun() -> socket:bind(S, [#{family => inet, addr => any, port => 0}], remove) end),
    p("bind_empty", fun() -> socket:bind(S, [], add) end),
    p("bind_bad_elem_map", fun() -> socket:bind(S, [#{family => inet, addr => {999,999,999,999}, port => 0}], add) end),
    p("bind_bad_elem_fam", fun() -> socket:bind(S, [#{family => inet6, addr => loopback, port => 0}], add) end),
    p("bind_bad_elem_local", fun() -> socket:bind(S, [#{family => local, path => "/tmp/x"}], add) end),
    p("peeloff_tcp", fun() -> socket:peeloff(S, 0) end),
    p("socknames_tcp", fun() -> socket:socknames(S, 0) end),
    p("socknames_tcp_1", fun() -> socket:socknames(S, 1) end),
    p("peernames_tcp", fun() -> socket:peernames(S, 0) end),
    p("peernames_tcp_1", fun() -> socket:peernames(S, 1) end),
    socket:close(S),
    p("bind_closed", fun() -> socket:bind(S, [#{family => inet, addr => any, port => 0}], add) end),
    p("peeloff_closed", fun() -> socket:peeloff(S, 0) end),
    p("socknames_closed", fun() -> socket:socknames(S, 0) end),
    p("peernames_closed", fun() -> socket:peernames(S, 0) end),
    halt(0).

p(Tag, F) ->
    R = try F() catch Cl:E -> {caught, Cl, E} end,
    io:format("~s|~0p~n", [Tag, R]).
"#;

/// SCTP-only multihoming behavior.
const MULTIHOMING_DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok, SCTP} = socket:open(inet, seqpacket, sctp),
    p("bind_sctp_add", fun() -> socket:bind(SCTP, [#{family => inet, addr => loopback, port => 0}], add) end),
    p("socknames_sctp", fun() ->
        case socket:socknames(SCTP, 0) of
            {ok, L} -> [{maps:get(family, A), maps:get(addr, A), is_integer(maps:get(port, A))} || A <- L];
            Other -> Other
        end
    end),
    p("peernames_sctp", fun() -> socket:peernames(SCTP, 0) end),
    p("peeloff_sctp_zero", fun() -> socket:peeloff(SCTP, 0) end),
    p("peeloff_sctp_invalid", fun() -> socket:peeloff(SCTP, 99999) end),
    socket:close(SCTP),
    p("socknames_sctp_closed", fun() -> socket:socknames(SCTP, 0) end),
    p("peernames_sctp_closed", fun() -> socket:peernames(SCTP, 0) end),
    p("peeloff_sctp_closed", fun() -> socket:peeloff(SCTP, 0) end),
    p("bind_sctp_closed", fun() -> socket:bind(SCTP, [#{family => inet, addr => loopback, port => 0}], add) end),
    halt(0).

p(Tag, F) ->
    R = try F() catch Cl:E -> {caught, Cl, E} end,
    io:format("~s|~0p~n", [Tag, R]).
"#;

const NATIVE_OPS_PROBE_LINES: usize = 19;
const SCTP_HELPER_PROBE_LINES: usize = 15;
const MULTIHOMING_PROBE_LINES: usize = 9;

/// Native options and malformed wrapper arguments run even without SCTP.
#[test]
fn dream_socket_modern_native_ops_match_otp() {
    let otp_root =
        otp_root().expect("native socket differentials require the pinned canonical OTP");
    let script = executable_tempfile("socket-native-ops", ".escript", NATIVE_OPS_DRIVER);
    let otp_lines = run_driver(&tool_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert_eq!(
        otp_lines.len(),
        NATIVE_OPS_PROBE_LINES,
        "OTP native-options driver must emit every row: {}",
        otp_lines.join("\n")
    );
    let dream_lines = run_driver(&dream_bin(), &["escript"], &script, &otp_root);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM native socket options diverged from the pinned OTP"
    );
}

/// Compare SCTP helper bodies on TCP even when the kernel cannot open SCTP.
#[test]
fn dream_socket_modern_sctp_helpers_on_tcp_match_otp() {
    let otp_root = otp_root().expect("SCTP helper differentials require the pinned canonical OTP");
    if !support::sctp_host_supported(
        &otp_root,
        support::SctpOracleApi::ModernProvider,
        "dream_socket_modern_sctp_helpers_on_tcp_match_otp",
    ) {
        return;
    }
    let script = executable_tempfile("socket-sctp-helpers", ".escript", SCTP_HELPER_DRIVER);
    let otp_lines = run_driver(&tool_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert_eq!(
        otp_lines.len(),
        SCTP_HELPER_PROBE_LINES,
        "OTP SCTP helper driver must emit every row: {}",
        otp_lines.join("\n")
    );
    let dream_lines = run_driver(&dream_bin(), &["escript"], &script, &otp_root);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM SCTP helper behavior on TCP diverged from the pinned OTP"
    );
}

/// Modern `socket` multihoming entry points (`bind/3`, `peeloff/2`, `socknames/2`,
/// `peernames/2`) produce
/// byte-identical results on DREAM (`dreamvm escript`) and the pinned OTP (`escript`).
#[test]
fn dream_socket_modern_sctp_multihoming_matches_otp() {
    let otp_root = otp_root().expect("SCTP differentials require the pinned canonical OTP");
    if !support::sctp_host_supported(
        &otp_root,
        support::SctpOracleApi::Modern,
        "dream_socket_modern_sctp_multihoming_matches_otp",
    ) {
        return;
    }
    let script = executable_tempfile("socket-sctp-multihoming", ".escript", MULTIHOMING_DRIVER);

    let otp_lines = run_driver(&tool_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert_eq!(
        otp_lines.len(),
        MULTIHOMING_PROBE_LINES,
        "sanity: pinned OTP SCTP multihoming driver emitted {} lines (want \
         {MULTIHOMING_PROBE_LINES}); output:\n{}",
        otp_lines.len(),
        otp_lines.join("\n")
    );

    let dream_lines = run_driver(&dream_bin(), &["escript"], &script, &otp_root);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM's modern socket SCTP multihoming diverged from the pinned OTP"
    );
}

/// The modern `{sctp, ...}` socket options driver.
const SCTP_OPTIONS_DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    p("supports_options_sctp", fun() -> lists:sort(socket:supports(options, sctp)) end),
    {ok, S} = socket:open(inet, seqpacket, sctp),
    p("nodelay_default", fun() -> socket:getopt(S, sctp, nodelay) end),
    p("nodelay_set_true", fun() -> socket:setopt(S, sctp, nodelay, true) end),
    p("nodelay_get_true", fun() -> socket:getopt(S, sctp, nodelay) end),
    p("nodelay_set_false", fun() -> socket:setopt(S, sctp, nodelay, false) end),
    p("nodelay_set_invalid", fun() -> socket:setopt(S, sctp, nodelay, invalid) end),
    p("autoclose_get", fun() -> socket:getopt(S, sctp, autoclose) end),
    p("autoclose_set", fun() -> socket:setopt(S, sctp, autoclose, 10) end),
    p("autoclose_get_set", fun() -> socket:getopt(S, sctp, autoclose) end),
    p("autoclose_reset", fun() -> socket:setopt(S, sctp, autoclose, 0) end),
    p("autoclose_invalid", fun() -> socket:setopt(S, sctp, autoclose, invalid) end),
    p("disable_fragments_get", fun() -> socket:getopt(S, sctp, disable_fragments) end),
    p("disable_fragments_set", fun() -> socket:setopt(S, sctp, disable_fragments, true) end),
    p("disable_fragments_get_set", fun() -> socket:getopt(S, sctp, disable_fragments) end),
    p("disable_fragments_reset", fun() -> socket:setopt(S, sctp, disable_fragments, false) end),
    p("i_want_mapped_v4_addr_get", fun() -> socket:getopt(S, sctp, i_want_mapped_v4_addr) end),
    p("i_want_mapped_v4_addr_set", fun() -> socket:setopt(S, sctp, i_want_mapped_v4_addr, true) end),
    p("i_want_mapped_v4_addr_reset", fun() -> socket:setopt(S, sctp, i_want_mapped_v4_addr, false) end),
    p("initmsg_get", fun() -> canon(socket:getopt(S, sctp, initmsg)) end),
    p("initmsg_set", fun() -> socket:setopt(S, sctp, initmsg, #{num_outstreams => 10, max_instreams => 10, max_attempts => 4, max_init_timeo => 1000}) end),
    p("initmsg_get_set", fun() -> canon(socket:getopt(S, sctp, initmsg)) end),
    p("initmsg_invalid_key", fun() -> socket:setopt(S, sctp, initmsg, #{bad => 1}) end),
    p("initmsg_not_a_map", fun() -> socket:setopt(S, sctp, initmsg, not_a_map) end),
    p("events_get", fun() -> canon(socket:getopt(S, sctp, events)) end),
    p("events_set", fun() -> socket:setopt(S, sctp, events, #{data_io => true, association => true, address => false}) end),
    p("events_get_set", fun() -> canon(socket:getopt(S, sctp, events)) end),
    p("adaptation_layer_get", fun() -> canon(socket:getopt(S, sctp, adaptation_layer)) end),
    p("adaptation_layer_set", fun() -> socket:setopt(S, sctp, adaptation_layer, #{indication => 42}) end),
    p("adaptation_layer_get_set", fun() -> canon(socket:getopt(S, sctp, adaptation_layer)) end),
    p("default_send_param_get", fun() -> canon(socket:getopt(S, sctp, default_send_param)) end),
    p("default_send_param_set", fun() -> socket:setopt(S, sctp, default_send_param, #{stream => 1, flags => [], ppid => 123, context => 456, time_to_live => 1000, assoc_id => 0}) end),
    p("default_send_param_get_set", fun() -> canon(socket:getopt(S, sctp, default_send_param)) end),
    p("status_set", fun() -> socket:setopt(S, sctp, status, #{}) end),
    p("status_get", fun() -> socket:getopt(S, sctp, status) end),
    p("get_assoc_stats_set", fun() -> socket:setopt(S, sctp, get_assoc_stats, #{}) end),
    p("get_assoc_stats_get", fun() -> socket:getopt(S, sctp, get_assoc_stats) end),
    p("get_peer_addr_info_set", fun() -> socket:setopt(S, sctp, get_peer_addr_info, #{}) end),
    p("get_peer_addr_info_get", fun() -> socket:getopt(S, sctp, get_peer_addr_info) end),
    p("primary_addr_get", fun() -> socket:getopt(S, sctp, primary_addr) end),
    p("primary_addr_set", fun() -> socket:setopt(S, sctp, primary_addr, #{assoc_id => 0, addr => #{family => inet, addr => loopback, port => 0}}) end),
    p("set_peer_primary_addr_get", fun() -> socket:getopt(S, sctp, set_peer_primary_addr) end),
    p("set_peer_primary_addr_set", fun() -> socket:setopt(S, sctp, set_peer_primary_addr, #{assoc_id => 0, addr => #{family => inet, addr => loopback, port => 0}}) end),
    p("rtoinfo_get", fun() -> socket:getopt(S, sctp, rtoinfo) end),
    p("rtoinfo_set", fun() -> socket:setopt(S, sctp, rtoinfo, #{}) end),
    p("peer_addr_params_get", fun() -> socket:getopt(S, sctp, peer_addr_params) end),
    p("peer_addr_params_set", fun() -> socket:setopt(S, sctp, peer_addr_params, #{}) end),
    p("bogus_opt_get", fun() -> socket:getopt(S, sctp, bogus_opt) end),
    p("bogus_opt_set", fun() -> socket:setopt(S, sctp, bogus_opt, 1) end),
    socket:close(S),
    p("closed_nodelay_get", fun() -> socket:getopt(S, sctp, nodelay) end),
    p("closed_nodelay_set", fun() -> socket:setopt(S, sctp, nodelay, true) end),
    p("closed_initmsg_get", fun() -> socket:getopt(S, sctp, initmsg) end),
    p("closed_initmsg_set", fun() -> socket:setopt(S, sctp, initmsg, #{num_outstreams => 1, max_instreams => 1, max_attempts => 1, max_init_timeo => 1}) end),
    p("closed_events_get", fun() -> socket:getopt(S, sctp, events) end),
    p("closed_events_set", fun() -> socket:setopt(S, sctp, events, #{}) end),
    p("closed_adaptation_layer_get", fun() -> socket:getopt(S, sctp, adaptation_layer) end),
    p("closed_adaptation_layer_set", fun() -> socket:setopt(S, sctp, adaptation_layer, #{indication => 1}) end),
    p("closed_default_send_param_get", fun() -> socket:getopt(S, sctp, default_send_param) end),
    p("closed_default_send_param_set", fun() -> socket:setopt(S, sctp, default_send_param, #{stream => 0, flags => [], ppid => 0, context => 0, time_to_live => 0}) end),
    p("closed_status_get", fun() -> socket:getopt(S, sctp, status) end),
    p("closed_get_assoc_stats_get", fun() -> socket:getopt(S, sctp, get_assoc_stats) end),
    p("closed_get_peer_addr_info_get", fun() -> socket:getopt(S, sctp, get_peer_addr_info) end),
    p("closed_primary_addr_set", fun() -> socket:setopt(S, sctp, primary_addr, #{assoc_id => 0, addr => #{family => inet, addr => loopback, port => 0}}) end),
    p("closed_bogus_opt_get", fun() -> socket:getopt(S, sctp, bogus_opt) end),
    halt(0).

canon(M) when is_map(M) ->
    lists:sort([{K, canon(V)} || {K, V} <- maps:to_list(M)]);
canon(L) when is_list(L) ->
    [canon(X) || X <- L];
canon(T) when is_tuple(T) ->
    list_to_tuple([canon(X) || X <- tuple_to_list(T)]);
canon(Other) ->
    Other.

p(Tag, F) ->
    R = try F() catch Cl:E -> {caught, Cl, E} end,
    io:format("~s|~0p~n", [Tag, R]).
"#;

const SCTP_OPTIONS_PROBE_LINES: usize = 63;

/// Modern `socket` SCTP option level (`{sctp, ...}`) produces byte-identical
/// results on DREAM (`dreamvm escript`) and the pinned OTP (`escript`).
#[test]
fn dream_socket_modern_sctp_options_match_otp() {
    let otp_root = otp_root().expect("SCTP differentials require the pinned canonical OTP");
    if !support::sctp_host_supported(
        &otp_root,
        support::SctpOracleApi::Modern,
        "dream_socket_modern_sctp_options_match_otp",
    ) {
        return;
    }
    let script = executable_tempfile("socket-sctp-options", ".escript", SCTP_OPTIONS_DRIVER);

    let otp_lines = run_driver(&tool_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert_eq!(
        otp_lines.len(),
        SCTP_OPTIONS_PROBE_LINES,
        "sanity: pinned OTP SCTP options driver emitted {} lines (want \
         {SCTP_OPTIONS_PROBE_LINES}); output:\n{}",
        otp_lines.len(),
        otp_lines.join("\n")
    );

    let dream_lines = run_driver(&dream_bin(), &["escript"], &script, &otp_root);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM's modern socket SCTP options diverged from the pinned OTP"
    );
}
