//! Differential coverage of classic `gen_udp` over Unix-domain (`{local, Path}`)
//! datagram sockets vs the pinned OTP.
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
//! shapes. Fixed paths (not PID-derived) keep the printed terms identical
//! across the two sequential runs (both delete the paths first).
//!
//! BEAM-compat (ADR 0008): the pinned OTP runs live as the oracle on the same
//! kernel. The comparison covers the selected `tag|term` rows, decoded from
//! each engine's stdout, so a differing row is a real divergence and a
//! baseline drift fails loudly.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;

use support::{TempFile, dream_bin, executable_tempfile, otp_root, result_lines, tool_bin};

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
    ok = gen_udp:close(SA),
    ok = gen_udp:close(SB),
    ok = file:delete(PA), ok = file:delete(PB),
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
/// return the `tag|term` result lines, in driver order. The child must exit
/// successfully: a transcript from a crashed run (for example a cleanup
/// badmatch after the verdicts) is a failure, not a comparison input.
fn run_driver(bin: &Path, prefix_args: &[&str], script: &Path, otp_root: &Path) -> Vec<String> {
    let out = Command::new(bin)
        .args(prefix_args)
        .arg(script)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .env("LANG", "C.UTF-8")
        .output()
        .expect("spawn uds datagram driver");
    assert!(
        out.status.success(),
        "uds datagram driver exited {:?}:\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    result_lines(&String::from_utf8_lossy(&out.stdout))
}

/// The exact rows the pinned OTP emits, in driver order: both socket opens
/// succeed, both sends are accepted, and each recv carries the sender's
/// abstract-free `{local, Path}` peer address and the sent payload. Pinned
/// literally so an OTP-side shift fails the sanity gate loudly instead of
/// silently moving the baseline the DREAM comparison targets.
const OTP_ROWS: [&str; 6] = [
    "sockname_a|{ok,{local,<<\"/tmp/dream_uds_dgram_a.sock\">>}}",
    "sockname_b|{ok,{local,<<\"/tmp/dream_uds_dgram_b.sock\">>}}",
    "send_a_to_b|ok",
    "recv_b|{ok,{{local,<<\"/tmp/dream_uds_dgram_a.sock\">>},0,<<\"hello-dgram\">>}}",
    "send_b_to_a|ok",
    "recv_a|{ok,{{local,<<\"/tmp/dream_uds_dgram_b.sock\">>},0,<<\"reply-dgram\">>}}",
];

/// Classic `gen_udp` over a `{local, Path}` Unix-domain datagram socket produces
/// the same selected rows on DREAM (`dreamvm escript`) and the pinned OTP
/// (`escript`): the same `sockname` shape (`{ok, {local, <<Path>>}}`), the same
/// `send/3` to a peer path, and the same `recv` peer-address shape
/// (`{ok, {{local, <<Path>>}, 0, Data}}`). A divergence means DREAM either fails
/// to bind/send/recv the Unix datagram socket or reports a different local/peer
/// address shape.
#[test]
fn dream_uds_datagram_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_driver();

    let otp_lines = run_driver(&tool_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert_eq!(
        otp_lines,
        OTP_ROWS,
        "sanity: pinned OTP uds-datagram driver emitted {} of {} expected rows; \
         the driver likely failed before completing or the pinned OTP \
         shifted; output:\n{}",
        otp_lines.len(),
        OTP_ROWS.len(),
        otp_lines.join("\n")
    );

    let dream_lines = run_driver(&dream_bin(), &["escript"], &script, &otp_root);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM classic gen_udp over {{local, Path}} diverged from the pinned OTP (a \
         divergence means the Unix-domain datagram bind/send/recv, the sockname \
         address shape, or the recv peer-address shape did not match)"
    );
}
