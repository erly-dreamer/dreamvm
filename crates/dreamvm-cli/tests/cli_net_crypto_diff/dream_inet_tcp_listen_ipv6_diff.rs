//! Differential coverage for classic TCP listen address-family selection.
//!
//! The public `gen_tcp` and `inet` wrappers run unchanged on both runtimes.
//! This pins the ordering split between `inet:tcp_module/1` (first explicit
//! family wins) and `inet:listen_options/2` (last `{ip, _}` wins), including
//! the wrapper's `exit(badarg)` for a family/address mismatch.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;

use support::{TempFile, dream_bin, executable_tempfile, otp_root, tool_bin};

const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    probe("inet6_any", [inet6, {active, false}]),
    probe("ipv6_ip_infers", [{ip, {0,0,0,0,0,0,0,1}}, {active, false}]),
    probe("inet6_loopback", [inet6, {ip, loopback}, {active, false}]),
    probe("first_inet6", [inet6, inet, {active, false}]),
    probe("first_inet", [inet, inet6, {active, false}]),
    probe("last_ip_any", [inet6, {ip, {0,0,0,0,0,0,0,1}}, {ip, any},
                           {active, false}]),
    probe("last_ip_loopback", [inet6, {ip, any},
                                {ip, {0,0,0,0,0,0,0,1}}, {active, false}]),
    probe("mismatch_ipv6", [inet, {ip, {0,0,0,0,0,0,0,1}}, {active, false}]),
    probe("mismatch_ipv4", [inet6, {ip, {127,0,0,1}}, {active, false}]),
    p("ipv6_roundtrip", fun ipv6_roundtrip/0),
    halt(0).

probe(Tag, Opts) ->
    p(Tag,
      fun() ->
          {ok, L} = gen_tcp:listen(0, Opts),
          {ok, {Address, _Port}} = inet:sockname(L),
          ok = gen_tcp:close(L),
          {ok, Address}
      end).

ipv6_roundtrip() ->
    {ok, L} = gen_tcp:listen(0, [inet6, binary, {ip, loopback}, {active, false}]),
    {ok, {{0,0,0,0,0,0,0,1}, Port}} = inet:sockname(L),
    {ok, C} = gen_tcp:connect({0,0,0,0,0,0,0,1}, Port,
                              [inet6, binary, {active, false}], 2000),
    {ok, A} = gen_tcp:accept(L, 2000),
    ok = gen_tcp:send(C, <<"dream">>),
    {ok, <<"dream">>} = gen_tcp:recv(A, 5, 2000),
    ok = gen_tcp:close(C),
    ok = gen_tcp:close(A),
    ok = gen_tcp:close(L),
    ok.

p(Tag, F) ->
    Result = try F() catch Class:Reason -> {caught, Class, Reason} end,
    io:format("~s|~0p~n", [Tag, Result]).
"#;

fn write_driver() -> TempFile {
    executable_tempfile("inet-tcp-listen-ipv6", ".escript", DRIVER)
}

fn run_driver(bin: &Path, prefix_args: &[&str], script: &Path, otp_root: &Path) -> Vec<String> {
    let output = Command::new(bin)
        .args(prefix_args)
        .arg(script)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn TCP listen IPv6 driver");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| line.contains('|'))
        .map(str::to_owned)
        .collect()
}

#[test]
fn dream_tcp_listen_address_family_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_driver();
    let otp_lines = run_driver(&tool_bin(&otp_root, "escript"), &[], &script, &otp_root);
    let expected = vec![
        "inet6_any|{ok,{0,0,0,0,0,0,0,0}}",
        "ipv6_ip_infers|{ok,{0,0,0,0,0,0,0,1}}",
        "inet6_loopback|{ok,{0,0,0,0,0,0,0,1}}",
        "first_inet6|{ok,{0,0,0,0,0,0,0,0}}",
        "first_inet|{ok,{0,0,0,0}}",
        "last_ip_any|{ok,{0,0,0,0,0,0,0,0}}",
        "last_ip_loopback|{ok,{0,0,0,0,0,0,0,1}}",
        "mismatch_ipv6|{caught,exit,badarg}",
        "mismatch_ipv4|{caught,exit,badarg}",
        "ipv6_roundtrip|ok",
    ];
    assert_eq!(otp_lines, expected, "the pinned OTP oracle changed");

    let dream_lines = run_driver(&dream_bin(), &["escript"], &script, &otp_root);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM TCP listen family/address selection diverged from OTP"
    );
}
