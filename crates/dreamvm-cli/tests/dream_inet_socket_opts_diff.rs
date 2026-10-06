//! Differential sweep of `inet:getopts` / `inet:setopts` kernel-option reads vs
//! OTP 29.0.5, across connected-TCP, TCP-listen, and UDP sockets.
//!
//! A prior `gen_tcp`/`inet` lane fixed `{packet,N}` send-framing, `inet:getstat`,
//! and open-option inheritance, and filed three lower-yield residuals (backlog
//! "inet getopts/setopts residuals on listen sockets + buffer sizes"):
//!
//!   1. Listen-socket `SO_*` reads returned DREAM's cached defaults, not the
//!      live kernel values (listeners had no fd plumbed into `getopts`).
//!   2. `getopts([buffer|recbuf|sndbuf])` returned hardcoded defaults
//!      (1460 / 4096) instead of the live OS-negotiated sizes, on listen and UDP
//!      sockets and for `buffer` everywhere.
//!   3. `getopts([priority])` / `getopts([tos])` dropped the key, and unknown
//!      `setopts` entries were silently accepted (`ok`) instead of OTP's
//!      `{error, einval}`.
//!
//! The fix routes the buffer/`SO_*` reads through a live `getsockopt` on the
//! `std::net`/socket2 handle for *all three* socket kinds (a sync syscall, used
//! directly per the resilience doc -- no `Handle::block_on` in a BIF body),
//! models `buffer` per the inet driver (default 9216; `recbuf` bumps it when
//! buffer was not set explicitly), verifies `priority` and `tos` against the
//! live host descriptor, and validates the `setopts` name set against OTP's
//! `type_opt` table. A genuinely unknown option rejects with `einval` while
//! unmodelled-but-valid options still pass.
//!
//! BEAM-compat (ADR 0008): both VMs run on the SAME kernel in this test, so the
//! kernel-adjusted values (Linux doubles `SO_RCVBUF`/`SO_SNDBUF`) MUST match
//! byte-for-byte; a divergence means DREAM read a cached default instead of the
//! live socket option. OTP runs live as the oracle so a baseline drift fails
//! loudly.

mod support;

use std::path::Path;
use std::process::Command;

use support::{TempFile, dream_bin, executable_tempfile, otp_root, tool_bin};

/// The socket-option driver. Each probe prints one `<tag>|<term>` line via
/// `p/2`. All sockets are loopback + ephemeral; every op closes its sockets so
/// nothing leaks. Buffer sizes that the kernel rounds/doubles are reported
/// verbatim: both VMs share the kernel, so the values must agree.
const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    tcp_connected(),
    udp(),
    tcp_listen(),
    halt(0).

tcp_connected() ->
    {ok, L} = gen_tcp:listen(0, [binary, {active, false}]),
    {ok, Port} = inet:port(L),
    {ok, C} = gen_tcp:connect({127,0,0,1}, Port,
                              [binary, {active, false}, {priority, 3}], 2000),
    {ok, A} = gen_tcp:accept(L, 2000),
    p("tcp_open_priority_raw", fun() -> raw_priority(C) end),
    raw_encoding(C),
    %% buffer default (driver default 9216, independent of kernel)
    p("tcp_buffer_default", fun() -> inet:getopts(C, [buffer]) end),
    %% recbuf round-trip: set N, read back kernel-adjusted value + buffer tracking
    p("tcp_set_recbuf", fun() -> inet:setopts(C, [{recbuf, 65536}]) end),
    p("tcp_get_recbuf_buffer", fun() -> inet:getopts(C, [recbuf, buffer]) end),
    p("tcp_set_sndbuf", fun() -> inet:setopts(C, [{sndbuf, 65536}]) end),
    p("tcp_get_sndbuf_buffer", fun() -> inet:getopts(C, [sndbuf, buffer]) end),
    %% explicit buffer set pins it (recbuf no longer bumps it)
    p("tcp_set_buffer", fun() -> inet:setopts(C, [{buffer, 8192}]) end),
    p("tcp_get_buffer", fun() -> inet:getopts(C, [buffer]) end),
    %% priority / tos round-trip (previously dropped)
    p("tcp_set_priority", fun() -> inet:setopts(C, [{priority, 6}]) end),
    p("tcp_get_priority", fun() -> inet:getopts(C, [priority]) end),
    p("tcp_priority_raw", fun() -> raw_priority(C) end),
    p("tcp_set_tos", fun() -> inet:setopts(C, [{tos, 8}]) end),
    p("tcp_get_tos", fun() -> inet:getopts(C, [tos]) end),
    p("tcp_priority_after_tos", fun() -> raw_priority(C) end),
    p("tcp_reject_negative_priority", fun() -> inet:setopts(C, [{priority, -1}]) end),
    p("tcp_priority_after_reject",
      fun() -> {inet:getopts(C, [priority]), raw_priority(C)} end),
    %% accept/reject set: unknown name rejects; valid-but-unmodelled accepts
    p("tcp_set_bogus", fun() -> inet:setopts(C, [{some_bogus_opt, 1}]) end),
    p("tcp_set_reuseaddr", fun() -> inet:setopts(C, [{reuseaddr, true}]) end),
    catch gen_tcp:close(C),
    catch gen_tcp:close(A),
    catch gen_tcp:close(L),
    ok.

udp() ->
    {ok, U} = gen_udp:open(0, [binary, {active, false}, {priority, 2}]),
    p("udp_open_priority_raw", fun() -> raw_priority(U) end),
    p("udp_buffer_default", fun() -> inet:getopts(U, [buffer]) end),
    p("udp_set_recbuf", fun() -> inet:setopts(U, [{recbuf, 65536}]) end),
    p("udp_get_recbuf_buffer", fun() -> inet:getopts(U, [recbuf, buffer]) end),
    p("udp_set_sndbuf", fun() -> inet:setopts(U, [{sndbuf, 65536}]) end),
    p("udp_get_sndbuf", fun() -> inet:getopts(U, [sndbuf]) end),
    p("udp_set_priority", fun() -> inet:setopts(U, [{priority, 3}]) end),
    p("udp_get_priority", fun() -> inet:getopts(U, [priority]) end),
    p("udp_priority_raw", fun() -> raw_priority(U) end),
    p("udp_set_tos", fun() -> inet:setopts(U, [{tos, 4}]) end),
    p("udp_get_tos", fun() -> inet:getopts(U, [tos]) end),
    p("udp_priority_after_tos", fun() -> raw_priority(U) end),
    p("udp_reject_negative_priority", fun() -> inet:setopts(U, [{priority, -1}]) end),
    p("udp_priority_after_reject",
      fun() -> {inet:getopts(U, [priority]), raw_priority(U)} end),
    catch gen_udp:close(U),
    ok.

tcp_listen() ->
    {ok, L} = gen_tcp:listen(0, [binary, {active, false},
                                 {recbuf, 65536}, {sndbuf, 65536},
                                 {nodelay, true}, {keepalive, true},
                                 {reuseaddr, true}, {priority, 5}]),
    %% listen-time kernel opts read back live (previously stale defaults)
    p("listen_kernel_opts",
      fun() -> inet:getopts(L, [recbuf, sndbuf, buffer, nodelay, keepalive,
                                reuseaddr, priority]) end),
    p("listen_priority_raw", fun() -> raw_priority(L) end),
    p("listen_set_recbuf", fun() -> inet:setopts(L, [{recbuf, 131072}]) end),
    p("listen_get_recbuf", fun() -> inet:getopts(L, [recbuf]) end),
    {ok, Port} = inet:port(L),
    {ok, C} = gen_tcp:connect({127,0,0,1}, Port, [binary, {active, false}], 2000),
    {ok, A} = gen_tcp:accept(L, 2000),
    %% accepted socket inherits the listen-time kernel opts
    p("accepted_inherited",
      fun() -> inet:getopts(A, [nodelay, keepalive, reuseaddr, priority]) end),
    p("accepted_priority_raw", fun() -> raw_priority(A) end),
    catch gen_tcp:close(C),
    catch gen_tcp:close(A),
    catch gen_tcp:close(L),
    ok.

%% Exercise encoding before the raw driver's size check. Preserve the exact
%% source-defined exception prefix while omitting the driver script callers.
raw_encoding(S) ->
    case os:type() of
        {unix, linux} ->
            Large = <<0:(65537*8)>>,
            p("raw_binary_query", fun() -> inet:getopts(S, [{raw, 1, 3, <<0:32>>}]) end),
            p("raw_uint_overflow", fun() -> inet:getopts(S, [{raw, 1, 3, (1 bsl 32)+4}]) end),
            p("raw_large_uint", fun() -> inet:getopts(S, [{raw, 1, 3, 65537}]) end),
            p("raw_large_binary", fun() -> inet:getopts(S, [{raw, 1, 3, Large}]) end),
            p("raw_large_uint_tail", fun() -> getopts_frames(S, [{raw, 1, 3, 65537}|bad_tail]) end),
            p("raw_large_binary_tail", fun() -> getopts_frames(S, [{raw, 1, 3, Large}|bad_tail]) end),
            p("raw_invalid_socket_guard", fun() -> getopts_frames(invalid_socket, bad_tail) end);
        _ -> ok
    end.

getopts_frames(S, Options) ->
    try inet:getopts(S, Options)
    catch Class:Reason:Stack ->
        {caught, Class, Reason,
         [Frame || Frame = {Module, _, _, _} <- Stack,
                   Module =:= prim_inet orelse Module =:= inet]}
    end.

raw_priority(S) ->
    case os:type() of
        {unix, linux} -> inet:getopts(S, [{raw, 1, 12, 4}]);
        _ -> not_linux
    end.

p(Tag, F) ->
    R = try F() catch C:E -> {caught, C, E} end,
    io:format("~s|~0p~n", [Tag, R]).
"#;

/// Write the driver to a temp `.escript` and `chmod +x` it.
fn write_driver() -> TempFile {
    executable_tempfile("inet-sockopts", ".escript", DRIVER)
}

/// Run the driver under `bin` (prefixing `escript` for the dream subcommand) and
/// return the `tag|term` result lines, in driver order.
fn run_driver(bin: &Path, prefix_args: &[&str], script: &Path, otp_root: &Path) -> Vec<String> {
    let out = Command::new(bin)
        .args(prefix_args)
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn inet socket-opts driver");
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

/// The `inet:getopts`/`setopts` kernel-option surface produces byte-identical
/// results on DREAM (`dreamvm escript`) and OTP 29.0.5 (`escript`) across
/// connected-TCP, TCP-listen, and UDP sockets. Both VMs share the kernel, so the
/// OS-adjusted buffer sizes must agree exactly.
#[test]
fn dream_inet_socket_opts_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_driver();

    let otp_lines = run_driver(&tool_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert!(
        otp_lines.len() >= 20,
        "sanity: OTP 29.0.5 socket-opts driver emitted too few lines ({}); the \
         driver likely failed before completing -- output:\n{}",
        otp_lines.len(),
        otp_lines.join("\n")
    );

    let dream_lines = run_driver(&dream_bin(), &["escript"], &script, &otp_root);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM inet socket-option reads diverged from OTP 29.0.5 \
         (a divergence routes into the DREAM inet BIF layer: a cached default \
         instead of a live getsockopt, or a dropped/mis-validated option)"
    );
}
