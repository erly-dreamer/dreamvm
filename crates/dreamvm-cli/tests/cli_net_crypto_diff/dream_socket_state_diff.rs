//! Differential coverage of observable `socket` state against pinned OTP:
//! the protocol a default-protocol socket reports, the `socket:info/0`
//! protocol counts, `socket:info/1` packet and failure counters, the error
//! shape of a get for an option the socket does not serve, native get sizes,
//! `net:getnameinfo/2` flags, and `socket:cancel/2` results.
//!
//! The driver prints one `tag|term` line per probe and both runs must print
//! the same lines. Maps are printed as sorted key lists and references as the
//! atom `ref`, since map print order and reference text are unspecified.
//! Name lookups stay off DNS: hosts are numeric, and a service name comes
//! from the local services table.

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
    p("native_sizes", fun() ->
        {ok, T} = socket:open(inet, stream, tcp),
        R = [size_of(socket:getopt_native(T, {socket, 7}, N)) || N <- [0, 2, 8, -1]],
        close([T]),
        R
      end),
    p("nameinfo_numeric", fun() ->
        net:getnameinfo(loopback(22), [numerichost, numericserv])
      end),
    p("nameinfo_service", fun() ->
        net:getnameinfo(loopback(7), [numerichost, dgram])
      end),
    p("nameinfo_bad_flag", fun() ->
        net:getnameinfo(loopback(22), [numerichost, bogus])
      end),
    p("cancel", fun() ->
        {ok, T} = socket:open(inet, stream, tcp),
        R = [catch_all(fun() -> socket:cancel(T, {select_info, Op, make_ref()}) end)
             || Op <- [bogus, recv, accept, connect]],
        close([T]),
        R
      end),
    halt(0).

traffic() ->
    {ok, LS} = socket:open(inet, stream, tcp),
    ok = socket:bind(LS, loopback(0)),
    ok = socket:listen(LS),
    {ok, #{port := Port}} = socket:sockname(LS),
    {ok, C} = socket:open(inet, stream, tcp),
    ok = socket:connect(C, loopback(Port)),
    {ok, A} = socket:accept(LS),
    [ok = socket:send(C, binary:copy(<<7>>, N)) || N <- [3, 10, 1]],
    {ok, <<_:14/binary>>} = socket:recv(A, 14),
    ok = socket:shutdown(C, write),
    {error, closed} = socket:recv(A, 0),
    Counters = fun(S, Keys) -> maps:with(Keys, maps:get(counters, socket:info(S))) end,
    R = {Counters(C, [write_byte, write_pkg, write_pkg_max, write_fails]),
         Counters(A, [read_byte, read_pkg, read_pkg_max, read_fails]),
         Counters(LS, [acc_success, acc_fails, acc_tries])},
    close([A, C, LS]),
    R.

loopback(Port) -> #{family => inet, addr => {127, 0, 0, 1}, port => Port}.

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
    R = catch_all(F),
    io:format("~s|~0p~n", [Tag, canon(R)]).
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
    assert_eq!(stock.len(), 9, "OTP driver output:\n{}", stock.join("\n"));
    assert_eq!(run(true, &script, &otp), stock);
}
