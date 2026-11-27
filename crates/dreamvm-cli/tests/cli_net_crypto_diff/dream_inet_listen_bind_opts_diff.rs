//! Differential: what `gen_tcp:listen/2`'s OPTION LIST decides about `bind(2)`,
//! DREAM vs the pinned OTP 29 -- which address and port it selects, and which
//! options must have reached the descriptor before the bind happens.
//!
//! `inet_tcp:listen(Port, Opts)` folds `[{port, Port} | Opts]` through
//! `inet:list_opt/3`, so the positional `Port` is only the first entry of a
//! last-wins fold and any `{port, _}` in the option list overrides it. The same
//! fold writes `{ip, _}` and `{ifaddr, _}` into one field, so the last of
//! either kind chooses the bind address and an IPv6 `{ifaddr, _}` infers
//! `inet6` just as an IPv6 `{ip, _}` does.
//!
//! DREAM read the positional argument only and ignored both option keys.
//!
//! ## What that cost
//!
//! **Ranch never passes a port positionally.** `ranch_tcp:listen/1` calls
//! `gen_tcp:listen(0, SocketOpts)` with the configured port inside
//! `SocketOpts` as `{port, P}`, so every Cowboy acceptor pool -- and therefore
//! every Phoenix endpoint on `Phoenix.Endpoint.Cowboy2Adapter` -- bound an
//! ephemeral port instead of its configured one. Nothing reported an error:
//! `Plug.Cowboy.http/3` returned `{:ok, pid}`, `:ranch.info/0` listed the
//! listener as `running`, and every connection to the configured port answered
//! `econnrefused`. That is the whole of Phoenix's
//! `test/phoenix/integration/endpoint_test.exs` failure and the reason it
//! looked like a teardown or acceptor-lifecycle defect rather than a bind one.
//!
//! `{ifaddr, _}` is the same defect on the address: a listener asked for
//! loopback silently bound `0.0.0.0` instead, which is a wider exposure than
//! the caller asked for rather than a narrower one.
//!
//! ## And the order the options are applied in
//!
//! `inet:open_setopts/5` runs `prim_inet:setopts(S, Opts)` and only then
//! `bind/3`. DREAM bound first and applied the option list to the already-bound
//! listener, which silently drops every option the kernel only reads at bind
//! time. `{reuseaddr, true}` is the one that bites: a Cowboy or Bandit acceptor
//! pool that has served a connection leaves it in `TIME_WAIT` on the listen
//! port, so restarting the endpoint on the same port failed `eaddrinuse` where
//! OTP succeeds -- intermittently, because it depends on whether that port has
//! served anything yet. `{ipv6_v6only, true}` is the same shape and read back
//! as `false`.
//!
//! A wall bound because a listen that never returns would otherwise hang the
//! run instead of naming the variant.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use support::{TempFile, dream_bin, executable_tempfile, otp_root, tool_bin};

/// Generous next to the well under a second the battery needs on either
/// engine, and far under nextest's slow-timeout.
const WALL: Duration = Duration::from_secs(60);

/// Every verdict is a boolean or a fixed term rather than a port number, so
/// the two engines can each pick their own free port and still be compared.
const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Chosen = free_port(),
    Other = free_port(),

    %% The Ranch shape: port 0 positionally, the real port as an option.
    p("port_opt", fun() -> bound(Chosen, [{port, Chosen}], 0) end),
    %% The option overrides a non-zero positional argument.
    p("port_overrides", fun() -> bound(Chosen, [{port, Chosen}], Other) end),
    %% Last {port, _} wins over an earlier one.
    p("port_last_wins", fun() -> bound(Chosen, [{port, Other}, {port, Chosen}], 0) end),
    %% ... including when the last one is 0, which asks for a dynamic port.
    p("port_zero_last",
      fun() ->
          {ok, L} = gen_tcp:listen(Other, [{port, Chosen}, {port, 0}, {active, false}]),
          {ok, P} = inet:port(L),
          ok = gen_tcp:close(L),
          P =/= Chosen andalso P =/= Other andalso P =/= 0
      end),
    %% The listener is actually reachable on the option's port.
    p("reachable",
      fun() ->
          {ok, L} = gen_tcp:listen(0, [binary, {active, false}, {port, Chosen}]),
          R = case gen_tcp:connect("127.0.0.1", Chosen, [binary, {active, false}], 2000) of
                  {ok, S} -> gen_tcp:close(S), ok;
                  E -> E
              end,
          ok = gen_tcp:close(L),
          R
      end),

    %% A {port, _} the ?port/1 guard on inet_tcp:listen/2 rejects. A service
    %% name is resolved by getserv/1 BEFORE the fold, so it is not accepted
    %% here even though the positional argument accepts it.
    p("port_atom", fun() -> addr([{port, http}]) end),
    p("port_big", fun() -> addr([{port, 70000}]) end),
    p("port_neg", fun() -> addr([{port, -1}]) end),

    %% {ifaddr, _} is the same field as {ip, _}.
    p("ifaddr_any", fun() -> addr([{ifaddr, any}]) end),
    p("ifaddr_loopback", fun() -> addr([{ifaddr, loopback}]) end),
    p("ifaddr_address", fun() -> addr([{ifaddr, {127,0,0,1}}]) end),
    p("ifaddr_bad", fun() -> addr([{ifaddr, notanaddress}]) end),
    p("ip_then_ifaddr", fun() -> addr([{ip, any}, {ifaddr, {127,0,0,1}}]) end),
    p("ifaddr_then_ip", fun() -> addr([{ifaddr, {127,0,0,1}}, {ip, any}]) end),
    p("ifaddr_v6_infers", fun() -> addr([{ifaddr, {0,0,0,0,0,0,0,1}}]) end),
    p("ifaddr_mismatch", fun() -> addr([inet, {ifaddr, {0,0,0,0,0,0,0,1}}]) end),

    %% Options that only mean something BEFORE bind(2). Both directions, so an
    %% implementation that ignores the option cannot pass by accident.
    p("rebind_reuseaddr_true", fun() -> rebind(true) end),
    p("rebind_reuseaddr_false", fun() -> rebind(false) end),
    p("v6only_true", fun() -> v6only(true) end),
    p("v6only_false", fun() -> v6only(false) end),
    halt(0).

%% Serve one connection, close it from the server side so the listen port is
%% left in TIME_WAIT, then bind that port again. SO_REUSEADDR is what decides
%% whether the second bind is allowed, and only if it reached the descriptor
%% before bind(2) -- which is why this restarts a listener rather than reading
%% the option back.
rebind(Reuse) ->
    Port = free_port(),
    {ok, L} = gen_tcp:listen(Port, [{active,false}, {reuseaddr, Reuse}]),
    {ok, C} = gen_tcp:connect("127.0.0.1", Port, [{active,false}], 2000),
    {ok, A} = gen_tcp:accept(L, 2000),
    ok = gen_tcp:close(A),
    ok = gen_tcp:close(C),
    ok = gen_tcp:close(L),
    case gen_tcp:listen(Port, [{active,false}, {reuseaddr, Reuse}]) of
        {ok, L2} -> gen_tcp:close(L2), ok;
        Error -> Error
    end.

%% Linux only honours IPV6_V6ONLY before bind(2), so a post-bind write reads
%% back as the kernel default rather than what was asked for.
v6only(V) ->
    {ok, L} = gen_tcp:listen(0, [inet6, {active,false}, {ipv6_v6only, V}]),
    R = inet:getopts(L, [ipv6_v6only]),
    ok = gen_tcp:close(L),
    R.

%% A port number nothing is listening on: bind 0, read it back, release it.
free_port() ->
    {ok, L} = gen_tcp:listen(0, [{active, false}]),
    {ok, P} = inet:port(L),
    ok = gen_tcp:close(L),
    P.

bound(Want, Opts, Positional) ->
    {ok, L} = gen_tcp:listen(Positional, [{active, false} | Opts]),
    {ok, P} = inet:port(L),
    ok = gen_tcp:close(L),
    P =:= Want.

addr(Opts) ->
    {ok, L} = gen_tcp:listen(0, [{active, false} | Opts]),
    {ok, {Address, _Port}} = inet:sockname(L),
    ok = gen_tcp:close(L),
    {ok, Address}.

p(Tag, F) ->
    Result = try F() catch Class:Reason -> {caught, Class, Reason} end,
    io:format("~s|~0p~n", [Tag, Result]).
"#;

fn write_driver() -> TempFile {
    executable_tempfile("inet-listen-bind-opts", ".escript", DRIVER)
}

fn run_driver(bin: &Path, prefix_args: &[&str], script: &Path, otp_root: &Path) -> Vec<String> {
    let started = Instant::now();
    let mut child = Command::new(bin)
        .args(prefix_args)
        .arg(script)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn listen bind-option driver");
    loop {
        match child.try_wait().expect("poll driver") {
            Some(_) => break,
            None if started.elapsed() >= WALL => {
                let _ = child.kill();
                panic!("the listen bind-option driver hung past {WALL:?}");
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    let output = child.wait_with_output().expect("collect driver output");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| line.contains('|'))
        .map(str::to_owned)
        .collect()
}

#[test]
fn dream_tcp_listen_bind_options_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_driver();
    let otp_lines = run_driver(&tool_bin(&otp_root, "escript"), &[], &script, &otp_root);

    // State the oracle's claim explicitly. Without this the comparison below
    // would still pass if a future OTP stopped honouring the option at all.
    let expected = vec![
        "port_opt|true",
        "port_overrides|true",
        "port_last_wins|true",
        "port_zero_last|true",
        "reachable|ok",
        "port_atom|{caught,exit,badarg}",
        "port_big|{caught,exit,badarg}",
        "port_neg|{caught,exit,badarg}",
        "ifaddr_any|{ok,{0,0,0,0}}",
        "ifaddr_loopback|{ok,{127,0,0,1}}",
        "ifaddr_address|{ok,{127,0,0,1}}",
        "ifaddr_bad|{caught,exit,badarg}",
        "ip_then_ifaddr|{ok,{127,0,0,1}}",
        "ifaddr_then_ip|{ok,{0,0,0,0}}",
        "ifaddr_v6_infers|{ok,{0,0,0,0,0,0,0,1}}",
        "ifaddr_mismatch|{caught,exit,badarg}",
        "rebind_reuseaddr_true|ok",
        "rebind_reuseaddr_false|{error,eaddrinuse}",
        "v6only_true|{ok,[{ipv6_v6only,true}]}",
        "v6only_false|{ok,[{ipv6_v6only,false}]}",
    ];
    assert_eq!(otp_lines, expected, "the pinned OTP oracle changed");

    let dream_lines = run_driver(&dream_bin(), &["escript"], &script, &otp_root);
    assert_eq!(
        dream_lines, otp_lines,
        "`gen_tcp:listen/2` must fold `{{port, _}}` and `{{ifaddr, _}}` out of \
         its option list exactly as OTP does -- Ranch, and therefore every \
         Cowboy acceptor pool, passes its port only that way"
    );
}
