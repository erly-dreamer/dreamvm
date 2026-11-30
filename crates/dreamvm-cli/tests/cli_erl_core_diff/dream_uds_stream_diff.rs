//! Differential coverage of classic `gen_tcp` over Unix-domain (`{local, Path}`)
//! sockets vs the pinned OTP.
//!
//! OTP supports `gen_tcp:listen/2` + `gen_tcp:connect/3` over an `AF_UNIX`
//! stream socket addressed with `{local, PathBinary}` (the address the caller
//! passes as `connect/3`'s `Host`, and as the `{ifaddr, _}` listen option).
//! Real Erlang/Elixir database clients reach a local Postgres/Redis/containerd
//! this way. Before this lane DREAM's `dreamvm-bif-inet` decoded only IP
//! addresses, so `{local, Path}` fell through to `badarg` on both `connect` and
//! `listen` -- a hard "fails out of the box" gap.
//!
//! The probe exercises the whole lifecycle over a Unix socket: `listen`,
//! `accept`, `connect`, `sockname`/`peername` (which return `{local, Path}` for
//! the bound end and `{local, <<>>}` for the unnamed autobind end), a raw-mode
//! echo, and a `{packet, 2}`-framed exchange to prove the userspace framing
//! machinery drives the Unix stream just like a TCP stream. Every result line is
//! `<tag>|<term>`; the socket path is fixed (not PID-derived) so the
//! `sockname`/`peername` terms are byte-identical across the two VMs.
//!
//! BEAM-compat (ADR 0008): the pinned OTP runs live as the oracle on the same
//! kernel, so a tag/value byte difference is a real divergence, and a baseline
//! drift fails loudly. The acceptor and connector are separate processes, so
//! their output can interleave in either order; the harness canonicalizes that
//! non-semantic ordering before comparison.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;

use support::{TempFile, dream_bin, executable_tempfile, otp_root, tool_bin};

/// The Unix-domain-socket driver. A fixed socket path keeps the `sockname` /
/// `peername` terms identical across the OTP and DREAM runs (both delete it
/// first, so the two sequential runs do not collide).
const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Path = "/tmp/dream_uds_stream_diff.sock",
    file:delete(Path),
    Addr = {local, list_to_binary(Path)},
    raw_roundtrip(Addr),
    file:delete(Path),
    framed_roundtrip(Addr),
    file:delete(Path),
    halt(0).

%% Raw-mode listen/accept/connect with the sockname/peername shapes.
raw_roundtrip(Addr) ->
    {ok, L} = gen_tcp:listen(0, [{ifaddr, Addr}, binary, {active, false}, {packet, raw}]),
    p("listen_sockname", fun() -> inet:sockname(L) end),
    Parent = self(),
    spawn(fun() ->
        {ok, S} = gen_tcp:accept(L, 2000),
        p("accept_sockname", fun() -> inet:sockname(S) end),
        p("accept_peername", fun() -> inet:peername(S) end),
        {ok, D} = gen_tcp:recv(S, 0, 2000),
        ok = gen_tcp:send(S, <<"echo:", D/binary>>),
        gen_tcp:close(S),
        Parent ! {done, self()}
    end),
    {ok, C} = gen_tcp:connect(Addr, 0, [binary, {active, false}, {packet, raw}]),
    p("conn_sockname", fun() -> inet:sockname(C) end),
    p("conn_peername", fun() -> inet:peername(C) end),
    ok = gen_tcp:send(C, <<"hello">>),
    p("raw_recv", fun() -> gen_tcp:recv(C, 0, 2000) end),
    receive {done, _} -> ok after 2000 -> p("raw_timeout", fun() -> timeout end) end,
    gen_tcp:close(C),
    gen_tcp:close(L),
    ok.

%% {packet, 2}-framed exchange: proves userspace framing drives the Unix stream.
framed_roundtrip(Addr) ->
    {ok, L} = gen_tcp:listen(0, [{ifaddr, Addr}, binary, {active, false}, {packet, 2}]),
    Parent = self(),
    spawn(fun() ->
        {ok, S} = gen_tcp:accept(L, 2000),
        {ok, Msg} = gen_tcp:recv(S, 0, 2000),
        ok = gen_tcp:send(S, <<"reply-to:", Msg/binary>>),
        gen_tcp:close(S),
        Parent ! {done, self()}
    end),
    {ok, C} = gen_tcp:connect(Addr, 0, [binary, {active, false}, {packet, 2}]),
    ok = gen_tcp:send(C, <<"framed-request">>),
    p("framed_recv", fun() -> gen_tcp:recv(C, 0, 2000) end),
    receive {done, _} -> ok after 2000 -> p("framed_timeout", fun() -> timeout end) end,
    gen_tcp:close(C),
    gen_tcp:close(L),
    ok.

p(Tag, F) ->
    R = try F() catch Cl:E -> {caught, Cl, E} end,
    io:format("~s|~0p~n", [Tag, R]).
"#;

/// Write the driver to a temp `.escript` and `chmod +x` it.
fn write_driver() -> TempFile {
    executable_tempfile("uds-stream", ".escript", DRIVER)
}

/// Run the driver under `bin` (prefixing `escript` for the dream subcommand) and
/// return every `tag|term` result line in canonical byte order.
///
/// The acceptor and connector issue their `io:format/2` calls from separate
/// processes. OTP does not define an order between those senders, so sorting
/// preserves the duplicate-sensitive observation multiset without mistaking a
/// scheduler interleaving for a socket-semantic difference.
fn run_driver(bin: &Path, prefix_args: &[&str], script: &Path, otp_root: &Path) -> Vec<String> {
    let out = Command::new(bin)
        .args(prefix_args)
        .arg(script)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn uds stream driver");
    let mut lines = String::from_utf8_lossy(&out.stdout)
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
        .collect::<Vec<_>>();
    lines.sort_unstable();
    lines
}

/// Classic `gen_tcp` over a `{local, Path}` Unix-domain socket produces the same
/// duplicate-sensitive tag/value observations on DREAM (`dreamvm escript`) and
/// The pinned OTP (`escript`): the same `sockname`/`peername` shapes, the same raw
/// echo, and the same `{packet, 2}`-framed reply. A divergence means DREAM either
/// fails to bind/connect the Unix socket, reports a different local/peer address
/// shape, or fails to frame over the Unix stream.
#[test]
fn dream_uds_stream_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_driver();

    let otp_lines = run_driver(&tool_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert!(
        otp_lines.len() >= 7,
        "sanity: pinned OTP uds-stream driver emitted too few lines ({}); the \
         driver likely failed before completing -- output:\n{}",
        otp_lines.len(),
        otp_lines.join("\n")
    );

    let dream_lines = run_driver(&dream_bin(), &["escript"], &script, &otp_root);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM classic gen_tcp over {{local, Path}} diverged from the pinned OTP \
         (a divergence means the Unix-domain listen/connect/accept, the \
         sockname/peername address shape, or the packet framing over the Unix \
         stream did not match)"
    );
}
