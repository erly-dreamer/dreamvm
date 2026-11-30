//! Differential coverage of the classic inet option surface vs the pinned OTP:
//! every `setopts` name read back through `getopts`, on a listen socket, a
//! connected socket, and a UDP socket, plus the `{netns, Path}` open option.
//!
//! The register recorded "remaining options" as a list of names. Sweeping the
//! whole surface against OTP found the shape behind it, which is the one this
//! program keeps meeting: nine driver-local options (`low_msgq_watermark`,
//! `high_msgq_watermark`, `read_packets`, `show_econnreset`, `read_ahead`,
//! `non_block_send`, `user_timeout`, `debug`, `nopush`) were accepted by
//! `setopts` and then answered `{error, einval}` by `getopts` -- accepted and
//! ignored. Three more (`reuseaddr`, `keepalive`, `linger`) were accepted on a
//! UDP descriptor without reaching the kernel, so the next `getopts`, which
//! reads the live fd, reported the old value.
//!
//! Two further findings the register did not record:
//!
//! - OTP answers a *different set of names* per descriptor kind. The send-queue
//!   watermarks, `send_timeout`, `delay_send`, `show_econnreset`, `read_ahead`,
//!   `user_timeout`, and `nopush` are omitted on a UDP descriptor, and
//!   `read_packets` is omitted on a stream one. DREAM reported defaults for all
//!   of them.
//! - `inet:getopts(L, [reuseaddr])` on a plain `gen_tcp:listen/2` answered
//!   `true` where OTP answers `false`, because `std::net::TcpListener::bind`
//!   sets `SO_REUSEADDR` before binding and OTP does not. That is observable
//!   twice: through `getopts`, and through a bind that succeeds against a port
//!   in `TIME_WAIT` where OTP reports `eaddrinuse`.
//!
//! `netns` was the clearest accept-and-ignore of all: a valid namespace path
//! was accepted and the socket was then created in the *default* namespace, so
//! a caller asking for an isolated network silently got the host's.
//!
//! BEAM-compat (ADR 0008): the pinned OTP runs live as the oracle on the same
//! kernel, so a byte difference is a real divergence and a baseline drift fails
//! loudly.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;

use support::{TempFile, dream_bin, executable_tempfile, otp_root, tool_bin};

/// The option-sweep driver. Every value is deliberately non-default so a
/// store-and-report that silently drops the write shows up as the old value.
const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Opts = [{reuseaddr,true},{keepalive,true},{dontroute,true},{linger,{true,3}},
            {broadcast,true},{sndbuf,8192},{recbuf,8192},{priority,3},{tos,8},
            {recvtos,true},{recvttl,true},{ttl,33},{nodelay,true},
            {header,2},{buffer,4096},{packet,4},{line_delimiter,$;},{mode,binary},
            {deliver,port},{exit_on_close,false},{low_watermark,1024},
            {high_watermark,16384},{low_msgq_watermark,1024},
            {high_msgq_watermark,16384},{send_timeout,500},
            {send_timeout_close,true},{delay_send,true},{packet_size,1024},
            {read_packets,7},{show_econnreset,true},{read_ahead,false},
            {non_block_send,true},{keepcnt,4},{keepidle,42},{keepintvl,11},
            {user_timeout,3000},{debug,false},{nopush,true},
            {bind_to_device,<<>>},{reuseport_lb,true},{exclusiveaddruse,false}],

    %% A plain listener does not carry SO_REUSEADDR unless asked.
    {ok, L} = gen_tcp:listen(0, [binary]),
    p("listen_reuseaddr_default", fun() -> inet:getopts(L, [reuseaddr]) end),
    [p("lst_" ++ atom_to_list(element(1, O)), fun() -> inet:getopts(L, [element(1, O)]) end)
     || O <- Opts],
    p("listen_extended_opts", fun() -> inet:getopts(L, [bind_to_device, reuseport_lb, exclusiveaddruse]) end),
    p("listen_extended_opts_undef", fun() -> inet:getopts(L, [{bind_to_device, undefined}, {reuseport_lb, undefined}, {exclusiveaddruse, undefined}]) end),

    {ok, P} = inet:port(L),
    {ok, C} = gen_tcp:connect({127,0,0,1}, P, [binary, {active,false}], 1000),
    {ok, S} = gen_tcp:accept(L, 1000),
    p("accepted_reuseaddr_default", fun() -> inet:getopts(S, [reuseaddr]) end),
    [probe("con", S, O) || O <- Opts],
    p("connected_extended_opts", fun() -> inet:getopts(S, [bind_to_device, reuseport_lb, exclusiveaddruse]) end),
    p("connected_extended_opts_undef", fun() -> inet:getopts(S, [{bind_to_device, undefined}, {reuseport_lb, undefined}, {exclusiveaddruse, undefined}]) end),
    gen_tcp:close(C), gen_tcp:close(S), gen_tcp:close(L),

    {ok, U} = gen_udp:open(0, [binary]),
    [probe("udp", U, O) || O <- Opts],
    p("udp_extended_opts", fun() -> inet:getopts(U, [bind_to_device, reuseport_lb, exclusiveaddruse]) end),
    p("udp_extended_opts_undef", fun() -> inet:getopts(U, [{bind_to_device, undefined}, {reuseport_lb, undefined}, {exclusiveaddruse, undefined}]) end),
    gen_udp:close(U),

    %% A listener stores what setopts leaves, and every socket it accepts
    %% inherits it. `exit_on_close`, `send_timeout`, and `send_timeout_close`
    %% each also drive live behaviour on the accepted socket, so they are read
    %% back on both ends.
    Inherited = [exit_on_close, high_watermark, show_econnreset, read_ahead,
                 send_timeout, send_timeout_close],
    {ok, L2} = gen_tcp:listen(0, [binary]),
    p("listener_set_inherited", fun() ->
        inet:setopts(L2, [{exit_on_close, false}, {high_watermark, 16384},
                          {show_econnreset, true}, {read_ahead, false},
                          {send_timeout, 500}, {send_timeout_close, true}]) end),
    p("listener_get_inherited", fun() -> inet:getopts(L2, Inherited) end),
    {ok, P2} = inet:port(L2),
    {ok, C2} = gen_tcp:connect({127,0,0,1}, P2, [binary, {active,false}], 1000),
    {ok, S2} = gen_tcp:accept(L2, 1000),
    p("accepted_get_inherited", fun() -> inet:getopts(S2, Inherited) end),
    gen_tcp:close(C2), gen_tcp:close(S2), gen_tcp:close(L2),

    %% netns: creation-time only. Entering a network namespace needs
    %% CAP_SYS_ADMIN, so an ordinary run gets the host's own refusal, and a
    %% path that names no namespace file gets the open's.
    p("listen_netns_valid",
      fun() -> socket_result(gen_tcp:listen(0, [{netns, "/proc/self/ns/net"}])) end),
    p("listen_netns_missing",
      fun() -> socket_result(gen_tcp:listen(0, [{netns, "/no/such/netns"}])) end),
    p("udp_netns_valid",
      fun() -> socket_result(gen_udp:open(0, [{netns, "/proc/self/ns/net"}])) end),
    p("connect_netns_valid",
      fun() -> socket_result(
                 gen_tcp:connect({127,0,0,1}, 9, [{netns, "/proc/self/ns/net"}], 500)) end),
    p("getopts_netns", fun() ->
        {ok, X} = gen_tcp:listen(0, []),
        R = inet:getopts(X, [netns]),
        gen_tcp:close(X), R end),
    p("setopts_netns", fun() ->
        {ok, X} = gen_tcp:listen(0, []),
        R = inet:setopts(X, [{netns, "/proc/self/ns/net"}]),
        gen_tcp:close(X), R end),
    halt(0).

%% Set a non-default value, then read the same name back.
probe(Tag, Sock, {K, V}) ->
    Set = try inet:setopts(Sock, [{K, V}]) catch C1:E1 -> {caught, C1, E1} end,
    Get = try inet:getopts(Sock, [K]) catch C2:E2 -> {caught, C2, E2} end,
    io:format("~s_~s|~0p|~0p~n", [Tag, atom_to_list(K), Set, Get]).

%% Collapse a successful open to a stable atom: the handle prints differently
%% on the two runtimes by design.
socket_result({ok, S}) ->
    catch gen_tcp:close(S),
    catch gen_udp:close(S),
    opened;
socket_result(Other) -> Other.

p(Tag, F) ->
    R = try F() catch Cl:E -> {caught, Cl, E} end,
    io:format("~s|~0p~n", [Tag, R]).
"#;

/// Write the driver to a temp `.escript` and `chmod +x` it.
fn write_driver() -> TempFile {
    executable_tempfile("inet-option-sweep", ".escript", DRIVER)
}

/// Run the driver under `bin` (prefixing `escript` for the dream subcommand) and
/// return the `tag|...` result lines, in driver order.
fn run_driver(bin: &Path, prefix_args: &[&str], script: &Path, otp_root: &Path) -> Vec<String> {
    let out = Command::new(bin)
        .args(prefix_args)
        .arg(script)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .env("LANG", "C.UTF-8")
        .output()
        .expect("spawn inet option sweep driver");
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

/// The 41 option names are swept three times (listener read-only, connected
/// set+read, UDP set+read), plus the six extended multi/undefined option probes,
/// the two `reuseaddr` defaults, the three listener-inheritance probes, and the
/// six `netns` probes.
const PROBE_LINES: usize = 41 * 3 + 6 + 2 + 3 + 6;

/// The classic inet option surface -- every `setopts` name read back through
/// `getopts`, on all three descriptor kinds, plus the `{netns, Path}` open
/// option -- produces byte-identical results on DREAM (`dreamvm escript`) and
/// The pinned OTP (`escript`). A divergence means DREAM accepts an option it does
/// not honour, reports a name OTP omits for that descriptor kind (or omits one
/// OTP reports), or creates a socket in a different network namespace from the
/// one the caller named.
#[test]
fn dream_inet_option_sweep_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_driver();

    let otp_lines = run_driver(&tool_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert_eq!(
        otp_lines.len(),
        PROBE_LINES,
        "sanity: pinned OTP option-sweep driver emitted {} lines (want \
         {PROBE_LINES}); the driver likely failed before completing -- \
         output:\n{}",
        otp_lines.len(),
        otp_lines.join("\n")
    );

    let dream_lines = run_driver(&dream_bin(), &["escript"], &script, &otp_root);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM's classic inet option surface diverged from the pinned OTP (an \
         option accepted but not honoured, a name reported for the wrong \
         descriptor kind, or a netns open that did not enter the namespace)"
    );
}
