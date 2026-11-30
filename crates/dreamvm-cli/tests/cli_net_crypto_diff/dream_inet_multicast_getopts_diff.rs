//! Differential coverage of `inet:getopts` for the IPv4 multicast controls
//! (`multicast_ttl`, `multicast_loop`) across classic TCP and UDP sockets vs
//! The pinned OTP.
//!
//! Root cause (verified against `inet_drv.c` + live OTP): OTP's inet driver
//! reads `multicast_ttl` / `multicast_loop` through `IPPROTO_IP /
//! IP_MULTICAST_{TTL,LOOP}` for EVERY socket, with no socket-type or family
//! branch (unlike `multicast_if`). So `getopts` returns the live value -- the
//! IPv4 default TTL 1 / loop on -- even on a TCP or IPv6 descriptor. On UDP the
//! value also tracks a preceding `setopts`. DREAM previously had no `getopts`
//! arm for these names and returned `{error, einval}` for the whole call.
//!
//! The setopts asymmetry is intentional and matches OTP: `setopts` on a UDP
//! socket reaches the kernel (`getopts` then reads the new value), while on a
//! TCP socket the kernel value does not change (the write is a no-op there), so
//! `getopts` keeps reading the default 1 -- OTP returns `ok` for the TCP set and
//! DREAM's existing accept-and-ignore does the same.
//!
//! BEAM-compat (ADR 0008): both VMs run on the SAME kernel here, so the live
//! `getsockopt` reads MUST match exactly. OTP runs live as the oracle so a
//! baseline drift fails loudly.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;

use support::{TempFile, dream_bin, executable_tempfile, otp_root, tool_bin};

/// The multicast-getopts driver. Each probe prints one `<tag>|<term>` line via
/// `p/2`. All sockets are loopback + ephemeral and every op closes its sockets.
const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    tcp_v4(),
    udp_v4(),
    v6(),
    halt(0).

%% Connected + listen TCP (IPv4): getopts returns the live IPv4 defaults, and a
%% TCP setopts is accepted but does not change the kernel value.
tcp_v4() ->
    {ok, L} = gen_tcp:listen(0, [binary, {active, false}]),
    {ok, Port} = inet:port(L),
    {ok, C} = gen_tcp:connect({127,0,0,1}, Port, [binary, {active, false}], 2000),
    {ok, A} = gen_tcp:accept(L, 2000),
    p("tcp_conn_get", fun() -> inet:getopts(C, [multicast_ttl, multicast_loop]) end),
    p("tcp_listen_get", fun() -> inet:getopts(L, [multicast_ttl, multicast_loop]) end),
    p("tcp_set_ttl", fun() -> inet:setopts(C, [{multicast_ttl, 9}]) end),
    p("tcp_get_after_set", fun() -> inet:getopts(C, [multicast_ttl]) end),
    ok = gen_tcp:close(C),
    ok = gen_tcp:close(A),
    ok = gen_tcp:close(L),
    ok.

%% UDP (IPv4): default reads, then a setopts that reaches the kernel and is read
%% back live.
udp_v4() ->
    {ok, U} = gen_udp:open(0, [binary, {active, false}]),
    p("udp_default_get", fun() -> inet:getopts(U, [multicast_ttl, multicast_loop]) end),
    p("udp_set", fun() -> inet:setopts(U, [{multicast_ttl, 7}, {multicast_loop, false}]) end),
    p("udp_get_after_set", fun() -> inet:getopts(U, [multicast_ttl, multicast_loop]) end),
    ok = gen_udp:close(U),
    ok.

%% IPv6 sockets: OTP still reads IP_MULTICAST_{TTL,LOOP} at IPPROTO_IP and
%% returns the IPv4 defaults, not an omitted/errored result.
v6() ->
    {ok, U6} = gen_udp:open(0, [binary, {active, false}, inet6]),
    p("udp6_get", fun() -> inet:getopts(U6, [multicast_ttl, multicast_loop]) end),
    ok = gen_udp:close(U6),
    {ok, L6} = gen_tcp:listen(0, [binary, {active, false}, inet6]),
    p("tcp6_get", fun() -> inet:getopts(L6, [multicast_ttl, multicast_loop]) end),
    ok = gen_tcp:close(L6),
    ok.

p(Tag, F) ->
    R = try F() catch Cl:E -> {caught, Cl, E} end,
    io:format("~s|~0p~n", [Tag, R]).
"#;

/// Write the driver to a temp `.escript` and `chmod +x` it.
fn write_driver() -> TempFile {
    executable_tempfile("inet-multicast-getopts", ".escript", DRIVER)
}

/// Run the driver under `bin` (prefixing `escript` for the dream subcommand) and
/// return the `tag|term` result lines, in driver order.
fn run_driver(bin: &Path, prefix_args: &[&str], script: &Path, otp_root: &Path) -> Vec<String> {
    let out = Command::new(bin)
        .args(prefix_args)
        .arg(script)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn inet multicast-getopts driver");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| {
            l.split_once('|').is_some_and(|(tag, _)| {
                !tag.is_empty()
                    && tag
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            })
        })
        .map(|l| l.to_string())
        .collect()
}

/// `inet:getopts([multicast_ttl | multicast_loop])` produces byte-identical
/// results on DREAM (`dreamvm escript`) and the pinned OTP (`escript`) across
/// connected-TCP, TCP-listen, UDP, and IPv6 sockets. Both VMs share the kernel,
/// so the live getsockopt reads must agree exactly.
#[test]
fn dream_inet_multicast_getopts_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_driver();

    let otp_lines = run_driver(&tool_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert!(
        otp_lines.len() >= 7,
        "sanity: pinned OTP multicast-getopts driver emitted too few lines ({}); \
         the driver likely failed before completing -- output:\n{}",
        otp_lines.len(),
        otp_lines.join("\n")
    );

    let dream_lines = run_driver(&dream_bin(), &["escript"], &script, &otp_root);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM inet multicast getopts diverged from the pinned OTP (a divergence means \
         DREAM returned {{error, einval}} or a stale value where OTP reads the live \
         IP_MULTICAST_TTL / IP_MULTICAST_LOOP)"
    );
}
