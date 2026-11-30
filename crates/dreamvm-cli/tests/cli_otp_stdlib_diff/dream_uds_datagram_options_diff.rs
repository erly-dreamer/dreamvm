//! Differential coverage of the Unix-domain (`{local, Path}`) `gen_udp`
//! surface *around* the send/receive core: address queries, active-mode and
//! `{deliver, port}` delivery, the unnamed-sender address, and the IP-level
//! options an `AF_UNIX` descriptor cannot answer.
//!
//! `dream_uds_datagram_diff` pins the core contract (open, `sockname`, send to
//! a peer path, `recv`). This file pins everything an implementation is likely
//! to get subtly wrong once that core works:
//!
//! * `inet:port/1` on a Unix-domain socket. OTP implements it as a destructure
//!   of `prim_inet:sockname/1`'s `{ok, {_, Port}}`, and a Unix `sockname` is
//!   `{local, PathBinary}` -- so the "port" it returns is the *path binary*,
//!   not `0`.
//! * `gen_udp:connect/3` to a `{local, Path}` peer, after which `send/2` works
//!   and `inet:peername/1` reports the peer.
//! * The active-mode message `{udp, S, {local, Path}, 0, Data}` and the
//!   `{deliver, port}` raw payload, whose peer prefix is `inet_drv.c`'s
//!   `INET_AF_LOCAL` (5), one length byte, then the path bytes -- a completely
//!   different encoding from the inet family/port/address prefix.
//! * A datagram from a socket that never bound a path. Linux hands `recvfrom`
//!   a zero-length address for it, which `inet_get_address` resolves through
//!   its `AF_UNSPEC` arm: the peer reads `{unspec, <<>>}`, *not*
//!   `{local, <<>>}` (which is what the same socket's own `sockname` says).
//! * The IP-level option verdicts. `tos`, `ttl`, `multicast_if`, the
//!   membership options, and the `recvtos`/`recvttl`/`recvtclass` enables are
//!   `{error, einval}` because `inet_drv.c:inet_set_opts` propagates their
//!   `setsockopt` failure; `multicast_ttl` and `multicast_loop` still answer
//!   `ok` because the same function deliberately does *not* propagate theirs.
//!   `getopts` omits every name the descriptor cannot report rather than
//!   inventing a value. The `SOL_SOCKET` flags (`broadcast`, `dontroute`) do
//!   reach the descriptor and round-trip through `getopts` -- the UDP setopts
//!   path was dropping both on the floor, on inet sockets too.
//! * Open-time rejections: a non-zero port (OTP's `local_udp:getserv/1` has
//!   only a `getserv(0)` clause), `inet6` together with a local address, and a
//!   bind onto an existing socket file (`eaddrinuse` -- neither runtime
//!   unlinks it first).
//!
//! The active receiver is opened separately from the passive one on purpose:
//! DREAM currently loses datagrams across an active->passive `setopts`
//! transition on *any* `gen_udp` socket, inet included (the reader task keeps
//! draining the descriptor), and that is a distinct defect this file must not
//! entangle itself with (documented in `docs/reference/otp-parity-gaps.md`).
//!
//! BEAM-compat (ADR 0008): the pinned OTP runs live as the oracle on the same
//! kernel, so a byte difference is a real divergence.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;

use support::{TempFile, dream_bin, executable_tempfile, otp_root, tool_bin};

/// The probe. Every printed term is address- and option-shaped only: socket
/// handles are never printed, because OTP's classic sockets are ports
/// (`#Port<0.3>`) while DREAM's are resources (`#Ref<...>`) -- a representation
/// difference tracked separately from this lane. Socket paths are fixed so the
/// two sequential runs print identical terms; both runs delete them first.
const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    PA = "/tmp/dream_uds_dgopt_a.sock",
    PB = "/tmp/dream_uds_dgopt_b.sock",
    PC = "/tmp/dream_uds_dgopt_c.sock",
    [file:delete(X) || X <- [PA, PB, PC]],
    AA = {local, list_to_binary(PA)},
    AB = {local, list_to_binary(PB)},
    {ok, SA} = gen_udp:open(0, [{ifaddr, AA}, binary, {active, false}]),
    %% `{ip, _}` is the documented alias of `{ifaddr, _}`.
    {ok, SB} = gen_udp:open(0, [{ip, AB}, binary, {active, false}]),

    %% -- address queries -------------------------------------------------
    p("port_a", fun() -> inet:port(SA) end),
    p("socknames_a", fun() -> inet:socknames(SA) end),
    p("peername_unconnected", fun() -> inet:peername(SA) end),

    %% -- connect / send-2 / peername -------------------------------------
    p("connect_a_to_b", fun() -> gen_udp:connect(SA, AB, 0) end),
    p("peername_connected", fun() -> inet:peername(SA) end),
    p("peernames_connected", fun() -> inet:peernames(SA) end),
    p("send_connected", fun() -> gen_udp:send(SA, <<"connected">>) end),
    p("recv_connected", fun() -> gen_udp:recv(SB, 0, 2000) end),

    %% -- option verdicts -------------------------------------------------
    p("setopts_tos", fun() -> inet:setopts(SA, [{tos, 8}]) end),
    p("setopts_ttl", fun() -> inet:setopts(SA, [{ttl, 5}]) end),
    p("setopts_recvtos", fun() -> inet:setopts(SA, [{recvtos, true}]) end),
    p("setopts_recvttl", fun() -> inet:setopts(SA, [{recvttl, true}]) end),
    p("setopts_multicast_if", fun() -> inet:setopts(SA, [{multicast_if, {0,0,0,0}}]) end),
    p("setopts_add_membership",
      fun() -> inet:setopts(SA, [{add_membership, {{224,0,0,1}, {0,0,0,0}}}]) end),
    p("setopts_multicast_ttl", fun() -> inet:setopts(SA, [{multicast_ttl, 3}]) end),
    p("setopts_multicast_loop", fun() -> inet:setopts(SA, [{multicast_loop, false}]) end),
    p("setopts_broadcast", fun() -> inet:setopts(SA, [{broadcast, true}]) end),
    p("setopts_dontroute", fun() -> inet:setopts(SA, [{dontroute, true}]) end),
    p("setopts_recbuf", fun() -> inet:setopts(SA, [{recbuf, 8192}]) end),
    p("getopts_ip_level",
      fun() -> inet:getopts(SA, [tos, ttl, nodelay, multicast_ttl, multicast_loop]) end),
    p("getopts_sol_socket",
      fun() -> inet:getopts(SA, [broadcast, dontroute, reuseaddr, priority, keepalive]) end),
    p("getopts_soft", fun() -> inet:getopts(SA, [mode, active, buffer, header, deliver, packet]) end),

    %% -- open-time rejections --------------------------------------------
    p("open_nonzero_port", fun() -> gen_udp:open(1234, [{ifaddr, {local, <<"/tmp/dream_uds_dgopt_z.sock">>}}]) end),
    p("open_inet6_local", fun() -> gen_udp:open(0, [inet6, {ifaddr, {local, <<"/tmp/dream_uds_dgopt_z.sock">>}}]) end),
    p("open_tos_local", fun() -> gen_udp:open(0, [{ifaddr, {local, <<"/tmp/dream_uds_dgopt_z.sock">>}}, {tos, 8}]) end),
    p("open_existing_path", fun() -> gen_udp:open(0, [{ifaddr, AA}]) end),

    gen_udp:close(SA),
    gen_udp:close(SB),
    [file:delete(X) || X <- [PA, PB]],

    %% -- the unnamed sender, read passively ------------------------------
    %% A bare `local` option with no address: OTP's unnamed `local_udp` end.
    {ok, SU} = gen_udp:open(0, [local, binary, {active, false}]),
    p("sockname_unbound", fun() -> inet:sockname(SU) end),
    {ok, RP} = gen_udp:open(0, [{ifaddr, {local, list_to_binary(PC)}}, binary, {active, false}]),
    gen_udp:send(SU, {local, list_to_binary(PC)}, <<"unnamed">>),
    p("recv_from_unnamed", fun() -> gen_udp:recv(RP, 0, 2000) end),
    gen_udp:close(RP),
    file:delete(PC),

    %% -- active mode and {deliver, port} ---------------------------------
    %% A separate receiver, opened active, so this never depends on an
    %% active->passive transition.
    {ok, RC} = gen_udp:open(0, [{ifaddr, {local, list_to_binary(PC)}}, binary]),
    p("active_default", fun() -> inet:getopts(RC, [active]) end),
    gen_udp:send(SU, {local, list_to_binary(PC)}, <<"active">>),
    p("active_msg", fun() -> strip_socket(recv_msg()) end),
    p("setopts_port_deliver", fun() -> inet:setopts(RC, [{active, once}, {deliver, port}]) end),
    gen_udp:send(SU, {local, list_to_binary(PC)}, <<"portmode">>),
    p("port_msg", fun() -> strip_socket(recv_msg()) end),

    gen_udp:close(RC),
    gen_udp:close(SU),
    [file:delete(X) || X <- [PC, "/tmp/dream_uds_dgopt_z.sock"]],
    halt(0).

%% Wait for one socket message.
recv_msg() ->
    receive M -> M after 2000 -> timeout end.

%% Replace the socket handle (a port under OTP, a resource under DREAM) with a
%% fixed atom so the message SHAPE compares while the handle representation --
%% a separately tracked difference -- does not.
strip_socket(M) when is_tuple(M) ->
    list_to_tuple([mask(E) || E <- tuple_to_list(M)]);
strip_socket(M) -> M.

mask(E) when is_port(E) -> socket;
mask(E) when is_reference(E) -> socket;
mask(E) -> E.

p(Tag, F) ->
    R = try F() catch Cl:E -> {caught, Cl, E} end,
    io:format("~s|~0p~n", [Tag, R]).
"#;

/// Write the driver to a temp `.escript` and `chmod +x` it.
fn write_driver() -> TempFile {
    executable_tempfile("uds-datagram-options", ".escript", DRIVER)
}

/// Run the driver under `bin` (prefixing `escript` for the dream subcommand)
/// and return the `tag|term` result lines, in driver order.
fn run_driver(bin: &Path, prefix_args: &[&str], script: &Path, otp_root: &Path) -> Vec<String> {
    let out = Command::new(bin)
        .args(prefix_args)
        .arg(script)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .env("LANG", "C.UTF-8")
        .output()
        .expect("spawn uds datagram options driver");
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

/// The number of `p/2` probes in `DRIVER`. A short run means the driver died
/// partway and the comparison below would be vacuous.
const EXPECTED_LINES: usize = 32;

/// The wider Unix-domain `gen_udp` surface produces byte-identical results on
/// DREAM (`dreamvm escript`) and the pinned OTP (`escript`): the same `port` /
/// `peername` / `socknames` shapes, the same connected send/receive, the same
/// active and `{deliver, port}` message payloads, the same `{unspec, <<>>}`
/// unnamed-sender address, the same accept/reject verdict for every IP-level
/// option, and the same open-time rejections.
#[test]
fn dream_uds_datagram_options_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_driver();

    let otp_lines = run_driver(&tool_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert_eq!(
        otp_lines.len(),
        EXPECTED_LINES,
        "sanity: pinned OTP uds-datagram-options driver emitted {} lines (want \
         {EXPECTED_LINES}); the driver likely failed before completing -- \
         output:\n{}",
        otp_lines.len(),
        otp_lines.join("\n")
    );

    let dream_lines = run_driver(&dream_bin(), &["escript"], &script, &otp_root);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM's Unix-domain gen_udp option/address surface diverged from the pinned OTP \
         (a divergence means an endpoint query, the connected-peer \
         state, an active or port-protocol delivery shape, the unnamed-sender \
         address, an IP-level option verdict, or an open-time rejection did \
         not match)"
    );
}
