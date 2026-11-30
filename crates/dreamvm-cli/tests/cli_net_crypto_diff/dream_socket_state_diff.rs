//! Differential coverage of observable `socket` state against pinned OTP:
//! the protocol a default-protocol socket reports, the `socket:info/0`
//! protocol counts, `socket:info/1` packet and failure counters, the error
//! shape of a get for an option the socket does not serve, native get sizes,
//! `net:getnameinfo/2` flags, `socket:cancel/2` results, port truncation,
//! `socket:open/3` argument errors, and the `socket_debug` flag.
//!
//! The driver prints one `tag|term` line per probe and both runs must print
//! the same lines. A probe whose setup fails prints `setup_failed` and fails
//! the test, so two runs that both cannot open sockets do not pass. Maps are
//! printed as sorted key lists and references as the atom `ref`, since map
//! print order and reference text are unspecified. Name lookups stay off
//! DNS: hosts are numeric, and a service name comes from the local services
//! table. Probes OTP itself cannot run safely, such as a negative native get
//! size, which it allocates as about 4 GiB, are covered by `dreamvm-bif-io`'s
//! own tests instead.

#[allow(unused_imports)]
use crate::support;

use std::process::Command;
use std::time::Duration;

const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    p("protocol", fun() ->
        {ok, T} = socket:open(inet, stream, default),
        {ok, L} = socket:open(local, stream, default),
        R = {socket:getopt(T, {socket, protocol}),
             socket:getopt(L, {socket, protocol}),
             maps:get(protocol, socket:info(T))},
        close([T, L]),
        R
      end),
    %% Where the host has no MPTCP, both sides see the same open error.
    p("mptcp_counts", fun() ->
        Before = maps:get(counters, socket:info()),
        case socket:open(inet, stream, mptcp) of
            {ok, M} ->
                After = maps:get(counters, socket:info()),
                R = {socket:getopt(M, {socket, protocol}),
                     maps:get(num_ptcp, After) - maps:get(num_ptcp, Before)},
                close([M]),
                R;
            {error, Reason} ->
                {unsupported, Reason}
        end
      end),
    p("global_counts", fun() ->
        Before = maps:get(counters, socket:info()),
        {ok, T} = socket:open(inet, stream, default),
        {ok, L} = socket:open(local, stream, default),
        After = maps:get(counters, socket:info()),
        close([T, L]),
        [{K, maps:get(K, After) - maps:get(K, Before)}
         || K <- [num_sockets, num_ptcp, num_pip, num_dinet, num_dinet6]]
      end),
    %% The pinned OTP build has no SCTP, so neither side serves this option.
    p("unserved_option", fun() ->
        {ok, T} = socket:open(inet, stream, tcp),
        R = socket:getopt(T, {sctp, status}, #{assoc_id => 0}),
        close([T]),
        R
      end),
    p("traffic_counters", fun traffic/0),
    p("split_read", fun split_read/0),
    p("native_sizes", fun() ->
        {ok, T} = socket:open(inet, stream, tcp),
        R = [size_of(socket:getopt_native(T, {socket, 7}, N)) || N <- [0, 2, 8]],
        close([T]),
        R
      end),
    p("nameinfo_numeric", fun() ->
        net:getnameinfo(loopback(22), [numerichost, numericserv])
      end),
    p("nameinfo_service", fun() ->
        net:getnameinfo(loopback(7), [numerichost, dgram])
      end),
    p("nameinfo_improper_flags", fun() ->
        net:getnameinfo(loopback(22), [numerichost, numericserv | ignored])
      end),
    p("nameinfo_bad_flag", fun() ->
        catch_all(fun() -> net:getnameinfo(loopback(22), [numerichost, bogus]) end)
      end),
    p("native_integer_range", fun() ->
        {ok, T} = socket:open(inet, stream, tcp),
        R = [catch_all(fun() -> socket:getopt_native(T, {socket, 1 bsl 40}, integer) end),
             catch_all(fun() -> socket:setopt_native(T, {socket, 1 bsl 40}, 1) end)],
        close([T]),
        R
      end),
    %% Only the process that started a receive can cancel it.
    p("foreign_cancel", fun() ->
        {ok, S} = socket:open(local, dgram, default),
        {select, Info} = socket:recv(S, 0, nowait),
        Me = self(),
        spawn(fun() -> Me ! {foreign, socket:cancel(S, Info)} end),
        Foreign = receive {foreign, F} -> F after 5000 -> no_reply end,
        R = {Foreign, socket:cancel(S, Info)},
        close([S]),
        R
      end),
    %% A receive's handle cancelled as a send leaves the receive armed.
    p("wrong_class_cancel", fun() ->
        {ok, S} = socket:open(local, dgram, default),
        {select, {select_info, recv, Handle}} = socket:recv(S, 0, nowait),
        R = {socket:cancel(S, {select_info, send, Handle}),
             socket:cancel(S, {select_info, recv, Handle})},
        close([S]),
        R
      end),
    %% Finalizing a connect that was never started is a bad call sequence.
    p("connect_without_pending", fun() ->
        {ok, T} = socket:open(inet, stream, tcp),
        R = catch_all(fun() -> socket:connect(T) end),
        close([T]),
        R
      end),
    %% A port keeps the low 16 bits of its C int, as OTP's `htons` does.
    p("port_truncation", fun() ->
        {ok, T} = socket:open(inet, stream, tcp),
        Bound = socket:bind(T, loopback(70000)),
        Port = case socket:sockname(T) of
                   {ok, #{port := P}} -> P;
                   Other -> Other
               end,
        close([T]),
        {Bound, Port}
      end),
    %% A native type number without a name stays a number: on Linux 2049 is
    %% SOCK_STREAM with SOCK_NONBLOCK.
    p("numeric_type_info", fun() ->
        {ok, T} = socket:open(local, 2049, default),
        R = maps:with([domain, type], socket:info(T)),
        close([T]),
        R
      end),
    p("recvfrom_eof", fun() ->
        {LS, C, A} = tcp_pair(),
        ok = socket:shutdown(C, write),
        R = {socket:recvfrom(A, 0, [], 5000),
             maps:get(read_fails, maps:get(counters, socket:info(A)))},
        close([A, C, LS]),
        R
      end),
    %% Bytes a receive read before the peer closed are counted. A
    %% fixed-length receive also records them as a packet maximum; a
    %% zero-length one that filled its first `{otp, rcvbuf}` buffer does not.
    p("recv_closed_after_partial", fun() ->
        {LS, C, A} = tcp_pair(),
        ok = socket:send(C, <<"abc">>),
        ok = socket:close(C),
        R = {socket:recv(A, 10, 5000), read_counters(A)},
        close([A, LS]),
        R
      end),
    p("recv_zero_closed_after_full_buffer", fun() ->
        {LS, C, A} = tcp_pair(),
        ok = socket:setopt(A, {otp, rcvbuf}, {2, 8192}),
        ok = socket:send(C, binary:copy(<<"z">>, 8192)),
        ok = socket:shutdown(C, write),
        timer:sleep(20),
        {Result, Counters} = {socket:recv(A, 0, 5000), read_counters(A)},
        close([A, C, LS]),
        {size_of_error(Result), Counters}
      end),
    p("open_invalid", fun() ->
        [socket:open(bogus, stream, tcp), socket:open(inet, bogus, tcp)]
      end),
    p("socket_debug_flag", fun() ->
        ok = socket:socket_debug(true),
        On = maps:get(socket_debug, socket:info()),
        ok = socket:socket_debug(false),
        {On, maps:get(socket_debug, socket:info())}
      end),
    p("nameinfo_default_port", fun() ->
        net:getnameinfo(#{family => inet, addr => {127, 0, 0, 1}}, [numerichost, numericserv])
      end),
    p("cancel", fun() ->
        {ok, T} = socket:open(inet, stream, tcp),
        R = [catch_all(fun() -> socket:cancel(T, {select_info, Op, make_ref()}) end)
             || Op <- [bogus, recv, accept, connect]],
        close([T]),
        R
      end),
    halt(0).

tcp_pair() ->
    {ok, LS} = socket:open(inet, stream, tcp),
    ok = socket:bind(LS, loopback(0)),
    ok = socket:listen(LS),
    {ok, #{port := Port}} = socket:sockname(LS),
    {ok, C} = socket:open(inet, stream, tcp),
    ok = socket:connect(C, loopback(Port)),
    {ok, A} = socket:accept(LS),
    {LS, C, A}.

%% Three bytes, a five-byte receive that waits for the rest, then two more.
%% Another process samples the counters while the receive waits.
split_read() ->
    {LS, C, A} = tcp_pair(),
    ok = socket:send(C, <<"abc">>),
    {ok, <<"abc">>} = socket:recv(A, 3, [peek], 5000),
    Me = self(),
    spawn(fun() ->
        Me ! {pending, await_reader(A, 500)},
        ok = socket:send(C, <<"de">>)
    end),
    {ok, <<"abcde">>} = socket:recv(A, 5, 5000),
    Pending = receive {pending, P} -> P after 5000 -> no_sample end,
    Keys = [read_byte, read_pkg, read_pkg_max, read_waits],
    R = {Pending, maps:with(Keys, maps:get(counters, socket:info(A)))},
    close([A, C, LS]),
    R.

await_reader(_A, 0) ->
    no_waiting_reader;
await_reader(A, Tries) ->
    Info = socket:info(A),
    case maps:get(num_readers, Info) of
        1 ->
            Keys = [read_pkg, read_pkg_max, read_waits],
            {waiting, maps:with(Keys, maps:get(counters, Info))};
        _ ->
            timer:sleep(10),
            await_reader(A, Tries - 1)
    end.

traffic() ->
    {LS, C, A} = tcp_pair(),
    [ok = socket:send(C, binary:copy(<<7>>, N)) || N <- [3, 10, 1]],
    {ok, <<_:3/binary>>} = socket:recv(A, 3),
    {ok, <<_:11/binary>>} = socket:recv(A, 11),
    %% A polling receive that times out with some bytes counts them.
    ok = socket:send(C, <<"abc">>),
    {ok, <<"abc">>} = socket:recv(A, 3, [peek], 5000),
    {error, {timeout, <<"abc">>}} = socket:recv(A, 5, [], 0),
    ok = socket:shutdown(C, write),
    {error, closed} = socket:recv(A, 0),
    Counters = fun(S, Keys) -> maps:with(Keys, maps:get(counters, socket:info(S))) end,
    R = {Counters(C, [write_byte, write_pkg, write_pkg_max, write_fails]),
         Counters(A, [read_byte, read_pkg, read_pkg_max, read_fails, read_waits]),
         Counters(LS, [acc_success, acc_fails, acc_tries])},
    close([A, C, LS]),
    R.

loopback(Port) -> #{family => inet, addr => {127, 0, 0, 1}, port => Port}.

read_counters(S) ->
    maps:with([read_byte, read_pkg, read_pkg_max, read_fails],
              maps:get(counters, socket:info(S))).

size_of_error({error, {Reason, B}}) when is_binary(B) -> {error, {Reason, byte_size(B)}};
size_of_error(Other) -> Other.

size_of({ok, B}) when is_binary(B) -> {ok, byte_size(B)};
size_of(Other) -> Other.

close(Socks) -> [socket:close(S) || S <- Socks].

catch_all(F) -> try F() catch Cl:E -> {caught, Cl, E} end.

canon(M) when is_map(M) -> lists:sort([{K, canon(V)} || {K, V} <- maps:to_list(M)]);
canon(L) when is_list(L) -> [canon(E) || E <- L];
canon(T) when is_tuple(T) -> list_to_tuple(canon(tuple_to_list(T)));
canon(R) when is_reference(R) -> ref;
canon(X) -> X.

p(Tag, F) ->
    try F() of
        R -> io:format("~s|~0p~n", [Tag, canon(R)])
    catch Cl:E ->
        io:format("~s|setup_failed|~0p~n", [Tag, canon({Cl, E})])
    end.
"#;

/// Runs the driver under `dreamvm escript` or pinned OTP's `escript` and
/// returns its `tag|term` lines.
fn run(dream: bool, script: &std::path::Path, otp: &std::path::Path) -> Vec<String> {
    let mut command = if dream {
        let mut command = Command::new(support::dream_bin());
        command.arg("escript");
        command
    } else {
        Command::new(support::tool_bin(otp, "escript"))
    };
    command
        .arg(script)
        .env("DREAMVM_OTP_ROOT", otp)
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
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|l| l.contains('|'))
        .map(str::to_owned)
        .collect()
}

/// Socket protocol identity, counters, option errors, name info, and cancel
/// results match pinned OTP.
#[test]
fn dream_socket_state_matches_otp() {
    let Some(otp) = support::otp_root() else {
        return;
    };
    let script = support::executable_tempfile("socket-state", ".escript", DRIVER);
    let stock = run(false, &script, &otp);
    assert_eq!(stock.len(), 24, "OTP driver output:\n{}", stock.join("\n"));
    assert!(
        !stock.iter().any(|l| l.contains("|setup_failed|")),
        "a probe could not set up its sockets on OTP:\n{}",
        stock.join("\n")
    );
    assert_eq!(run(true, &script, &otp), stock);
}
