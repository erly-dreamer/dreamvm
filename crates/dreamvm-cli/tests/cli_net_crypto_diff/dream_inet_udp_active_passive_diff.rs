//! Differential coverage of `inet:setopts(S, [{active, _}])` transitions on a
//! classic `gen_udp` socket vs the pinned OTP.
//!
//! An `{active, false}` `setopts` must stop the socket consuming datagrams on
//! the owner's behalf: everything the kernel has queued, and everything that
//! arrives afterwards, belongs to the next `gen_udp:recv/2,3`. DREAM's
//! active-mode reader task used to keep draining the descriptor after the
//! transition, so a `recv` following `inet:setopts(S, [{active, false}])`
//! answered `{error, timeout}` on a datagram OTP returns -- silent user-data
//! loss, family-independent (a plain inet UDP socket reproduces it).
//!
//! The probe drives the whole active-mode ladder on one socket, because a fix
//! that merely parks the reader on the passive edge would break the other
//! direction:
//!
//! - `{active, once}` delivers exactly one datagram, and the *second* one --
//!   still in the kernel queue -- is returned by a passive `recv`;
//! - `{active, 2}` re-arms a socket that went passive, and must deliver both
//!   the datagram already queued from the passive window and a newly-arriving
//!   one, then emit `{udp_passive, S}` and read back `{active, false}`;
//! - a further datagram after the count is spent is again a passive `recv`.
//! - a final `{mode, list}, {active, 1}` re-arm publishes the byte list before
//!   its adjacent passive notice.
//!
//! The peer port is elided from every printed term: the two sequential runs
//! bind different ephemeral ports, so printing it would diverge for a reason
//! that is not about active-mode semantics.
//!
//! BEAM-compat (ADR 0008): the pinned OTP runs live as the oracle on the same
//! kernel, so a byte difference is a real divergence and a baseline drift fails
//! loudly.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;

use support::{TempFile, dream_bin, executable_tempfile, otp_root, tool_bin};

/// The active-mode ladder driver. `sleep/1` after each send lets the kernel
/// queue the datagram before the next control operation, which keeps the
/// printed sequence deterministic on both runtimes.
const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok, S} = gen_udp:open(0, [binary, {active, true}]),
    {ok, P} = inet:port(S),
    {ok, C} = gen_udp:open(0, [binary, {active, false}]),
    Send = fun(B) -> ok = gen_udp:send(C, {127,0,0,1}, P, B), timer:sleep(120) end,

    %% Active -> passive: the datagram that arrives afterwards is the passive
    %% recv's, not the reader's.
    p("setopts_false", fun() -> inet:setopts(S, [{active, false}]) end),
    p("getopts_false", fun() -> inet:getopts(S, [active]) end),
    Send(<<"one">>),
    p("recv_one", fun() -> recv(S) end),
    Send(<<"two">>),
    p("recv_two", fun() -> recv(S) end),
    p("mbox_after_passive", fun() -> mbox(100) end),

    %% {active, once}: one message, the queued remainder stays for recv.
    p("setopts_once", fun() -> inet:setopts(S, [{active, once}]) end),
    Send(<<"a">>), Send(<<"b">>),
    p("once_msg", fun() -> mbox(400) end),
    p("after_once_mbox", fun() -> mbox(200) end),
    p("recv_b", fun() -> recv(S) end),

    %% {active, 2} re-arm: one datagram already queued from the passive window
    %% plus one new, then the passive notification.
    Send(<<"c">>),
    p("setopts_2", fun() -> inet:setopts(S, [{active, 2}]) end),
    Send(<<"d">>),
    p("m1", fun() -> mbox(600) end),
    p("m2", fun() -> mbox(600) end),
    p("passive_note", fun() -> mbox(600) end),
    p("getopts_spent", fun() -> inet:getopts(S, [active]) end),

    %% Spent count behaves like any other passive socket.
    Send(<<"e">>),
    p("recv_e", fun() -> recv(S) end),
    p("mbox_end", fun() -> mbox(100) end),

    %% The selected destination builder must bound list construction without
    %% separating the active-count passive notice from this datagram.
    ok = inet:setopts(S, [{mode, list}, {active, 1}]),
    Send(<<"list">>),
    p("list_msg", fun() -> mbox(600) end),
    p("list_passive", fun() -> mbox(600) end),
    gen_udp:close(S), gen_udp:close(C),
    halt(0).

%% Passive receive with the ephemeral peer port elided.
recv(S) ->
    case gen_udp:recv(S, 0, 1500) of
        {ok, {Addr, _Port, Data}} -> {ok, {Addr, port, Data}};
        Other -> Other
    end.

%% One mailbox message with the ephemeral peer port and the socket handle
%% elided (the handle prints differently on the two runtimes by design).
mbox(Timeout) ->
    receive
        {udp, _S, Addr, _Port, Data} -> {udp, Addr, port, Data};
        {udp_passive, _S} -> udp_passive;
        Other -> {other, Other}
    after Timeout -> none
    end.

p(Tag, F) ->
    R = try F() catch Cl:E -> {caught, Cl, E} end,
    io:format("~s|~0p~n", [Tag, R]).
"#;

/// Write the driver to a temp `.escript` and `chmod +x` it.
fn write_driver() -> TempFile {
    executable_tempfile("udp-active-passive", ".escript", DRIVER)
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
        .expect("spawn udp active/passive driver");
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
const PROBE_LINES: usize = 18;

/// Classic `gen_udp` active-mode transitions produce byte-identical results on
/// DREAM (`dreamvm escript`) and the pinned OTP (`escript`). A divergence means
/// DREAM either loses a datagram across an `{active, false}` `setopts` (the
/// original defect: `recv_one` answered `{error, timeout}`), fails to hand a
/// kernel-queued datagram to a re-arm, or mis-counts the `{active, N}` budget.
#[test]
fn dream_udp_active_passive_transitions_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_driver();

    let otp_lines = run_driver(&tool_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert_eq!(
        otp_lines.len(),
        PROBE_LINES,
        "sanity: pinned OTP udp active/passive driver emitted {} lines (want \
         {PROBE_LINES}); the driver likely failed before completing -- \
         output:\n{}",
        otp_lines.len(),
        otp_lines.join("\n")
    );

    let dream_lines = run_driver(&dream_bin(), &["escript"], &script, &otp_root);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM classic gen_udp active-mode transitions diverged from the pinned OTP \
         (a datagram lost across setopts({{active, false}}), a queued \
         datagram not handed to a re-arm, or a mis-counted {{active, N}} \
         budget)"
    );
}
