//! Differential coverage of classic `gen_udp` over Unix-domain (`{local, Path}`)
//! datagram sockets vs OTP 29.0.5.
//!
//! OTP supports `gen_udp:open/1,2` over an `AF_UNIX` `SOCK_DGRAM` socket
//! addressed with `{ifaddr, {local, PathBinary}}` (or the `{ip, {local, _}}`
//! alias). A bound Unix datagram socket reports `inet:sockname/1` as
//! `{local, PathBinary}`, `gen_udp:send/3` targets a peer path with
//! `{local, PeerPathBinary}`, and `gen_udp:recv/2,3` returns
//! `{ok, {{local, PeerPathBinary}, 0, Data}}` (port is always 0 for a Unix
//! address). Real use: syslog writers to `/dev/log`, systemd `sd_notify`.
//!
//! Before this lane DREAM decoded only IP bind addresses for `gen_udp`, so a
//! `{local, Path}` bind fell through to `{error, eafnosupport}` -- a hard "fails
//! out of the box" gap. The classic stream half (`gen_tcp {local, Path}`)
//! already landed (`dream_uds_stream_diff`); this is the datagram half.
//!
//! The probe binds two Unix datagram sockets at fixed paths, sends a datagram
//! from A to B and reads it back, and checks the `sockname` / peer-address
//! shapes. Fixed paths (not PID-derived) keep the printed terms byte-identical
//! across the two sequential runs (both delete the paths first).
//!
//! BEAM-compat (ADR 0008): OTP 29.0.5 runs live as the oracle on the same
//! kernel, so a byte difference is a real divergence and a baseline drift fails
//! loudly.

mod support;

use std::path::Path;
use std::process::Command;

use support::{TempFile, dream_bin, executable_tempfile, otp_root, tool_bin};

/// The Unix-domain-datagram driver. Fixed socket paths keep the `sockname` /
/// peer-address terms identical across the OTP and DREAM runs (both delete them
/// first, so the two sequential runs do not collide).
const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    PA = "/tmp/dream_uds_dgram_a.sock",
    PB = "/tmp/dream_uds_dgram_b.sock",
    file:delete(PA), file:delete(PB),
    AA = {local, list_to_binary(PA)},
    AB = {local, list_to_binary(PB)},
    {ok, SA} = gen_udp:open(0, [{ifaddr, AA}, binary, {active, false}]),
    {ok, SB} = gen_udp:open(0, [{ifaddr, AB}, binary, {active, false}]),
    p("sockname_a", fun() -> inet:sockname(SA) end),
    p("sockname_b", fun() -> inet:sockname(SB) end),
    p("send_a_to_b", fun() -> gen_udp:send(SA, AB, <<"hello-dgram">>) end),
    p("recv_b", fun() -> gen_udp:recv(SB, 0, 2000) end),
    %% Reply B -> A to prove bidirectional peer addressing.
    p("send_b_to_a", fun() -> gen_udp:send(SB, AA, <<"reply-dgram">>) end),
    p("recv_a", fun() -> gen_udp:recv(SA, 0, 2000) end),
    gen_udp:close(SA),
    gen_udp:close(SB),
    file:delete(PA), file:delete(PB),
    halt(0).

p(Tag, F) ->
    R = try F() catch Cl:E -> {caught, Cl, E} end,
    io:format("~s|~0p~n", [Tag, R]).
"#;

/// Write the driver to a temp `.escript` and `chmod +x` it.
fn write_driver() -> TempFile {
    executable_tempfile("uds-datagram", ".escript", DRIVER)
}

/// Run the driver under `bin` (prefixing `escript` for the dream subcommand) and
/// return the `tag|term` result lines, in driver order.
fn run_driver(bin: &Path, prefix_args: &[&str], script: &Path, otp_root: &Path) -> Vec<String> {
    let out = Command::new(bin)
        .args(prefix_args)
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .env("LANG", "C.UTF-8")
        .output()
        .expect("spawn uds datagram driver");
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

/// Classic `gen_udp` over a `{local, Path}` Unix-domain datagram socket produces
/// byte-identical results on DREAM (`dreamvm escript`) and OTP 29.0.5
/// (`escript`): the same `sockname` shape (`{ok, {local, <<Path>>}}`), the same
/// `send/3` to a peer path, and the same `recv` peer-address shape
/// (`{ok, {{local, <<Path>>}, 0, Data}}`). A divergence means DREAM either fails
/// to bind/send/recv the Unix datagram socket or reports a different local/peer
/// address shape.
///
/// RED SPEC (`#[ignore]`d): this is the committed target contract for the
/// unix-datagram implementation lane. It fails today -- DREAM silently ignores
/// `{ifaddr, {local, Path}}` and binds an INET socket (`sockname` ->
/// `{ok, {{0,0,0,0}, Port}}`), and `gen_udp:send/3` to a `{local, _}` dest is
/// `badarg`. The implementation is a `UdpBacking{Inet|Unix}` / `DatagramPeer`
/// refactor of `udp.rs` (+ the `sockname`/`port` dispatch in `tcp.rs`); the
/// lane that lands it removes `#[ignore]` and makes this green. Ignored so it
/// does not red the gate before the impl exists.
#[test]
#[ignore = "RED spec for the unix-datagram lane; remove #[ignore] when UdpBacking/DatagramPeer lands"]
fn dream_uds_datagram_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_driver();

    let otp_lines = run_driver(&tool_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert_eq!(
        otp_lines.len(),
        6,
        "sanity: OTP 29.0.5 uds-datagram driver emitted {} lines (want 6); the \
         driver likely failed before completing -- output:\n{}",
        otp_lines.len(),
        otp_lines.join("\n")
    );

    let dream_lines = run_driver(&dream_bin(), &["escript"], &script, &otp_root);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM classic gen_udp over {{local, Path}} diverged from OTP 29.0.5 (a \
         divergence means the Unix-domain datagram bind/send/recv, the sockname \
         address shape, or the recv peer-address shape did not match)"
    );
}
