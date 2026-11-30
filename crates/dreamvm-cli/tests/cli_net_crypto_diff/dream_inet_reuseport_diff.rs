//! Differential coverage of `SO_REUSEPORT` (`{reuseport, _}`) on classic TCP and
//! UDP sockets vs the pinned OTP.
//!
//! Before this lane, `{reuseport, true}` was accepted on the classic setopts and
//! open paths but never reached the kernel: `inet:setopts` returned `ok`, and
//! `gen_tcp:listen` / `gen_udp:open` bound without ever calling
//! `setsockopt(SO_REUSEPORT)`. Consequences observable here:
//!
//!   1. `inet:getopts([reuseport])` read the live descriptor and returned
//!      `false` where OTP returns `true` -- a silent option-without-effect
//!      divergence (a `setopt` reporting success while the kernel state never
//!      changed is a BEAM-compat violation).
//!   2. A second listener / datagram socket on the same port failed with
//!      `eaddrinuse` where OTP's before-bind `SO_REUSEPORT` lets both bind.
//!
//! The fix writes `SO_REUSEPORT` to the live fd on the setopts path and, at open,
//! sets it on a `socket2` socket *before* `bind` (the default no-reuseport open
//! keeps the untouched std fast bind).
//!
//! BEAM-compat (ADR 0008): both VMs run on the SAME kernel here, so the live
//! `getsockopt` reads and the two-socket bind outcomes MUST match exactly. The
//! raw `{raw, 1, 15, _}` read is `SOL_SOCKET / SO_REUSEPORT` on Linux and proves
//! the byte reached the descriptor; it is guarded to Linux like the sibling
//! socket-option differential's raw priority read. OTP runs live as the oracle
//! so a baseline drift fails loudly.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;

use support::{TempFile, dream_bin, executable_tempfile, otp_root, tool_bin};

/// The `SO_REUSEPORT` driver. Each probe prints one `<tag>|<term>` line via
/// `p/2`. All sockets are loopback + ephemeral and every op closes its sockets.
const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    tcp_connected_setopts(),
    tcp_listen_reuseport(),
    udp_open_reuseport(),
    udp_setopts_reuseport(),
    halt(0).

%% setopts on a live connected TCP socket: reuseport reaches the kernel and the
%% live getopts/raw reads round-trip it.
tcp_connected_setopts() ->
    {ok, L} = gen_tcp:listen(0, [binary, {active, false}]),
    {ok, Port} = inet:port(L),
    {ok, C} = gen_tcp:connect({127,0,0,1}, Port, [binary, {active, false}], 2000),
    {ok, A} = gen_tcp:accept(L, 2000),
    p("tcp_default_reuseport", fun() -> inet:getopts(C, [reuseport]) end),
    p("tcp_set_reuseport", fun() -> inet:setopts(C, [{reuseport, true}]) end),
    p("tcp_get_reuseport", fun() -> inet:getopts(C, [reuseport]) end),
    p("tcp_raw_reuseport", fun() -> raw_reuseport(C) end),
    ok = gen_tcp:close(C),
    ok = gen_tcp:close(A),
    ok = gen_tcp:close(L),
    ok.

%% listen with {reuseport, true}: the flag is set before bind, so getopts reads
%% true and a second listener on the same port also binds.
tcp_listen_reuseport() ->
    {ok, L1} = gen_tcp:listen(0, [binary, {active, false}, {reuseport, true}]),
    {ok, P1} = inet:port(L1),
    p("listen_get_reuseport", fun() -> inet:getopts(L1, [reuseport]) end),
    p("listen_raw_reuseport", fun() -> raw_reuseport(L1) end),
    p("listen_second_same_port",
      fun() ->
        case gen_tcp:listen(P1, [binary, {active, false}, {reuseport, true}]) of
            {ok, L2} -> ok = gen_tcp:close(L2), ok_second;
            {error, R} -> {error, R}
        end
      end),
    ok = gen_tcp:close(L1),
    ok.

%% open with {reuseport, true}: same before-bind semantics for datagram sockets.
udp_open_reuseport() ->
    {ok, U} = gen_udp:open(0, [binary, {active, false}, {reuseport, true}]),
    {ok, P} = inet:port(U),
    p("udp_open_get_reuseport", fun() -> inet:getopts(U, [reuseport]) end),
    p("udp_open_raw_reuseport", fun() -> raw_reuseport(U) end),
    p("udp_second_same_port",
      fun() ->
        case gen_udp:open(P, [binary, {active, false}, {reuseport, true}]) of
            {ok, U2} -> ok = gen_udp:close(U2), ok_second;
            {error, R} -> {error, R}
        end
      end),
    ok = gen_udp:close(U),
    ok.

%% setopts on a live UDP socket: reuseport reaches the kernel and round-trips.
udp_setopts_reuseport() ->
    {ok, U} = gen_udp:open(0, [binary, {active, false}]),
    p("udp_default_reuseport", fun() -> inet:getopts(U, [reuseport]) end),
    p("udp_set_reuseport", fun() -> inet:setopts(U, [{reuseport, true}]) end),
    p("udp_get_reuseport", fun() -> inet:getopts(U, [reuseport]) end),
    p("udp_raw_reuseport", fun() -> raw_reuseport(U) end),
    ok = gen_udp:close(U),
    ok.

raw_reuseport(S) ->
    %% SOL_SOCKET (1) / SO_REUSEPORT (15) on Linux. Both VMs share the kernel.
    case os:type() of
        {unix, linux} -> inet:getopts(S, [{raw, 1, 15, 4}]);
        _ -> not_linux
    end.

p(Tag, F) ->
    R = try F() catch Cl:E -> {caught, Cl, E} end,
    io:format("~s|~0p~n", [Tag, R]).
"#;

/// Write the driver to a temp `.escript` and `chmod +x` it.
fn write_driver() -> TempFile {
    executable_tempfile("inet-reuseport", ".escript", DRIVER)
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
        .expect("spawn inet reuseport driver");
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

/// `SO_REUSEPORT` handling produces byte-identical results on DREAM
/// (`dreamvm escript`) and the pinned OTP (`escript`) across connected-TCP,
/// TCP-listen, and UDP sockets, on both the setopts and open paths. Both VMs
/// share the kernel, so the live getsockopt reads and the two-socket bind
/// outcomes must agree exactly.
#[test]
fn dream_inet_reuseport_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_driver();

    let otp_lines = run_driver(&tool_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert!(
        otp_lines.len() >= 12,
        "sanity: pinned OTP reuseport driver emitted too few lines ({}); the \
         driver likely failed before completing -- output:\n{}",
        otp_lines.len(),
        otp_lines.join("\n")
    );

    let dream_lines = run_driver(&dream_bin(), &["escript"], &script, &otp_root);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM SO_REUSEPORT handling diverged from the pinned OTP (a divergence means \
         {{reuseport, _}} was accepted but never reached the kernel: the live \
         getsockopt read a stale value, or the before-bind write was skipped so a \
         second socket could not share the port)"
    );
}
