//! Differential coverage of the modern `socket` module over message-oriented
//! Unix-domain descriptors, and over connected datagram descriptors of either
//! family, vs the pinned OTP.
//!
//! `socket:open(local, dgram | seqpacket | raw)` answered `{error,
//! eafnosupport}` from a domain/type cross-check in DREAM's `prim_socket` host,
//! which had no Unix-domain datagram state to hang the descriptor on. OTP opens
//! all three. The classic half (`gen_udp` over `{local, Path}`) already worked;
//! this is the modern half.
//!
//! Driving the surface turned up a second gap the register did not record, and
//! it is *not* Unix-domain-specific: a `connect(2)` on any datagram descriptor
//! answered `{error, einval}`, because `prim_socket:connect/3` only knew how to
//! turn a descriptor into a stream. So `socket:connect/2` on a plain
//! `inet`/`dgram` socket failed too, and `peername`, `send`, `recv`, and the
//! `connected` write state failed after it. The probe covers both families for
//! that reason.
//!
//! The printed terms elide the address maps' shape where the two runtimes order
//! map keys differently, and compare the fields instead: map key order is not
//! what this row is about.
//!
//! BEAM-compat (ADR 0008): the pinned OTP runs live as the oracle on the same
//! kernel, so a byte difference is a real divergence and a baseline drift fails
//! loudly.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;

use support::{TempFile, dream_bin, executable_tempfile, otp_root, tool_bin};

/// The modern local-datagram driver. Fixed socket paths keep the printed terms
/// identical across the two sequential runs (both delete them first).
const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    PA = "/tmp/dream_mod_local_dgram_a.sock",
    PB = "/tmp/dream_mod_local_dgram_b.sock",
    file:delete(PA), file:delete(PB),
    AA = #{family => local, path => list_to_binary(PA)},
    AB = #{family => local, path => list_to_binary(PB)},

    %% Every message-oriented type opens on the local domain.
    [p("open_" ++ atom_to_list(T), fun() -> open_close(T) end)
     || T <- [dgram, seqpacket, raw]],

    {ok, A} = socket:open(local, dgram),
    {ok, B} = socket:open(local, dgram),
    p("bind_a", fun() -> socket:bind(A, AA) end),
    p("bind_b", fun() -> socket:bind(B, AB) end),
    p("sockname_a", fun() -> addr(socket:sockname(A)) end),
    p("listen_on_dgram", fun() -> socket:listen(A) end),

    %% Unconnected: sendto / recvfrom carry the peer address per message.
    p("sendto", fun() -> socket:sendto(A, <<"mod-dgram">>, AB) end),
    p("recvfrom", fun() ->
        case socket:recvfrom(B, 0, 2000) of
            {ok, {Source, Data}} -> {ok, {addr({ok, Source}), Data}};
            Other -> Other
        end end),
    p("sendmsg", fun() -> socket:sendmsg(A, #{addr => AB, iov => [<<"via-msg">>]}) end),
    p("recvmsg", fun() ->
        case socket:recvmsg(B, 2000, 0, [], 2000) of
            {ok, #{addr := Source, iov := Iov}} -> {ok, {addr({ok, Source}), Iov}};
            Other -> Other
        end end),

    %% Connected: connect records the peer, then send/recv address it.
    p("peername_unconnected", fun() -> socket:peername(A) end),
    p("connect", fun() -> socket:connect(A, AB) end),
    p("peername", fun() -> addr(socket:peername(A)) end),
    p("send", fun() -> socket:send(A, <<"connected">>) end),
    p("recv", fun() -> socket:recv(B, 0, 2000) end),
    p("info", fun() -> states(A) end),
    socket:close(A), socket:close(B), file:delete(PA), file:delete(PB),

    %% A Linux abstract address, which has no filesystem entry at all.
    p("abstract", fun() ->
        {ok, X} = socket:open(local, dgram),
        Bind = socket:bind(X, #{family => local, path => <<0, "dream-mod-dgram-abs">>}),
        Name = addr(socket:sockname(X)),
        socket:close(X),
        {Bind, Name} end),

    %% The connected-datagram half is family-independent: same ladder on inet.
    {ok, C} = socket:open(inet, dgram),
    {ok, D} = socket:open(inet, dgram),
    Loopback = #{family => inet, port => 0, addr => {127, 0, 0, 1}},
    ok = socket:bind(C, Loopback),
    ok = socket:bind(D, Loopback),
    {ok, #{port := PD}} = socket:sockname(D),
    Dest = #{family => inet, port => PD, addr => {127, 0, 0, 1}},
    p("inet_connect", fun() -> socket:connect(C, Dest) end),
    p("inet_peername_is_dest", fun() ->
        case socket:peername(C) of
            {ok, #{port := P, addr := Addr}} -> {ok, P =:= PD, Addr};
            Other -> Other
        end end),
    p("inet_send", fun() -> socket:send(C, <<"conn">>) end),
    p("inet_recv", fun() -> socket:recv(D, 0, 2000) end),
    p("inet_info", fun() -> states(C) end),
    socket:close(C), socket:close(D),
    halt(0).

open_close(Type) ->
    case socket:open(local, Type) of
        {ok, S} -> socket:close(S), ok;
        Other -> Other
    end.

%% A sockaddr map as a sorted key/value list: the two runtimes order map keys
%% differently when printing, which is not what this row is about.
addr({ok, Map}) when is_map(Map) -> {ok, lists:sort(maps:to_list(Map))};
addr(Other) -> Other.

states(Socket) ->
    #{rstates := R, wstates := W} = socket:info(Socket),
    {lists:sort(R), lists:sort(W)}.

p(Tag, F) ->
    R = try F() catch Cl:E -> {caught, Cl, E} end,
    io:format("~s|~0p~n", [Tag, R]).
"#;

/// Write the driver to a temp `.escript` and `chmod +x` it.
fn write_driver() -> TempFile {
    executable_tempfile("modern-local-dgram", ".escript", DRIVER)
}

/// Run the driver under `bin` (prefixing `escript` for the dream subcommand) and
/// return the `tag|term` result lines, in driver order.
fn run_driver(bin: &Path, prefix_args: &[&str], script: &Path, otp_root: &Path) -> Vec<String> {
    let out = Command::new(bin)
        .args(prefix_args)
        .arg(script)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .env("LANG", "C.UTF-8")
        .output()
        .expect("spawn modern local datagram driver");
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

/// The number of `p/2` probes the driver prints.
const PROBE_LINES: usize = 23;

/// The modern `socket` module over Unix-domain message-oriented descriptors,
/// and over connected datagram descriptors of either family, produces
/// byte-identical results on DREAM (`dreamvm escript`) and the pinned OTP
/// (`escript`). A divergence means DREAM either refuses a local
/// `dgram`/`seqpacket`/`raw` open, cannot address a local peer, mis-reports a
/// local source address, or fails to record and report a datagram peer.
#[test]
fn dream_modern_local_datagram_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_driver();

    let otp_lines = run_driver(&tool_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert_eq!(
        otp_lines.len(),
        PROBE_LINES,
        "sanity: pinned OTP modern local-datagram driver emitted {} lines (want \
         {PROBE_LINES}); the driver likely failed before completing -- \
         output:\n{}",
        otp_lines.len(),
        otp_lines.join("\n")
    );

    let dream_lines = run_driver(&dream_bin(), &["escript"], &script, &otp_root);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM's modern socket host diverged from the pinned OTP on Unix-domain \
         message-oriented descriptors or on connected datagram descriptors"
    );
}
