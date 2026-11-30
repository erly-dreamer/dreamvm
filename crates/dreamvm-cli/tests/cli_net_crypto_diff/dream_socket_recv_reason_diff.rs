//! Differential coverage of modern `socket:recv/3` failure *reasons* vs
//! The pinned OTP.
//!
//! OTP's `socket` NIF distinguishes the ways a stream receive can fail: an
//! orderly peer shutdown (`recv(2)` returns 0) is `{error, closed}`, while a
//! genuine read error (`recv(2)` returns -1) carries the mapped errno atom --
//! `{error, econnreset}` for a peer RST, `{error, etimedout}` for a dead peer,
//! and so on (`recv_check_result` / `recv_check_fail` in
//! `erts/emulator/nifs/unix/unix_socket_syncio.c`). When some data arrived
//! before the terminal condition on a `Length > 0` receive, OTP reports the
//! partial-data shape `{error, {Reason, Data}}` (`socket.erl` `recv_error/2`).
//!
//! Before this lane DREAM collapsed *every* stream read failure to
//! `{error, closed}` (`try_read_now` returned a single `Closed` variant),
//! discarding both the errno and any partial bytes -- a silent divergence that
//! breaks user error handling that switches on `econnreset` vs a clean close.
//! The errno-preserving fix's distinct-reason mapping (`econnreset` from a real
//! peer RST) is locked by an in-crate unit test that induces a genuine kernel
//! RST from a non-tokio `socket2` peer (`socket_nif.rs`
//! `try_read_now_maps_peer_reset_to_econnreset`); a DREAM-to-DREAM escript
//! cannot force a client RST because tokio's split write half sends a graceful
//! FIN on drop (a separate `close`/`SO_LINGER` gap, reported as a follow-on).
//! This differential locks the two failure shapes DREAM *can* drive
//! deterministically end to end, each `<tag>|<term>`:
//!   * `fin_recv`     -- peer closes orderly (FIN) with no data; the receive
//!     reports `{error, closed}` (regression guard for the clean-close path).
//!   * `partial_fin`  -- peer sends two bytes then closes orderly; a `recv/3`
//!     asking for more than arrived reports `{error, {closed, <<"ab">>}}`. An
//!     orderly FIN preserves already-buffered data, so this exercises the new
//!     partial-data path deterministically (a RST-after-data race is not); it
//!     failed as a bare `{error, closed}` before the fix.
//!
//! BEAM-compat (ADR 0008): the pinned OTP runs live as the oracle on the same
//! kernel, so a byte difference is a real divergence and a baseline drift fails
//! loudly.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;

use support::{TempFile, dream_bin, executable_tempfile, otp_root, tool_bin};

/// Drives the modern-`socket` receive-failure scenarios. Each opens a fresh
/// loopback listener on an ephemeral port, so the two sequential runs (OTP then
/// DREAM) never collide, and the printed terms carry no port/pid.
const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    p("fin_recv", fun fin_recv/0),
    p("partial_fin", fun partial_fin/0),
    halt(0).

%% Open a connected client/server stream pair over loopback and hand back both
%% ends. The server end is the accepted socket; the client end is the connector.
pair() ->
    {ok, L} = socket:open(inet, stream),
    ok = socket:bind(L, #{family => inet, addr => loopback, port => 0}),
    {ok, #{port := Port}} = socket:sockname(L),
    ok = socket:listen(L),
    {ok, C} = socket:open(inet, stream),
    ok = socket:connect(C, #{family => inet, addr => loopback, port => Port}),
    {ok, A} = socket:accept(L, 2000),
    ok = socket:close(L),
    {A, C}.

%% Peer closes orderly (FIN), no data -> {error, closed}.
fin_recv() ->
    {A, C} = pair(),
    ok = socket:close(C),
    timer:sleep(300),
    R = socket:recv(A, 0, 3000),
    socket:close(A),
    R.

%% Peer sends two bytes then closes orderly; asking for five bytes drains the
%% two buffered bytes and then hits EOF -> {error, {closed, <<"ab">>}}.
partial_fin() ->
    {A, C} = pair(),
    ok = socket:send(C, <<"ab">>),
    ok = socket:close(C),
    timer:sleep(300),
    R = socket:recv(A, 5, 3000),
    socket:close(A),
    R.

p(Tag, F) ->
    R = try F() catch Cl:E -> {caught, Cl, E} end,
    io:format("~s|~0p~n", [Tag, R]).
"#;

/// Write the driver to a temp `.escript` and `chmod +x` it.
fn write_driver() -> TempFile {
    executable_tempfile("socket-recv-reason", ".escript", DRIVER)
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
        .expect("spawn socket-recv-reason driver");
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

/// Modern `socket:recv/3` reports the same failure *reason* on DREAM
/// (`dreamvm escript`) and the pinned OTP (`escript`): `closed` for an orderly FIN,
/// and the `{closed, Data}` partial-data shape when bytes arrived before the
/// FIN. A divergence means DREAM collapsed a partial receive back to a bare
/// `closed`. (The distinct-errno case -- `econnreset` -- is locked by the
/// in-crate `try_read_now_maps_peer_reset_to_econnreset` unit test, which drives
/// a real kernel RST that a DREAM-to-DREAM escript cannot.)
#[test]
fn dream_socket_recv_reason_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_driver();

    let otp_lines = run_driver(&tool_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert_eq!(
        otp_lines.len(),
        2,
        "sanity: pinned OTP socket-recv-reason driver emitted {} lines (want 2); \
         the driver likely failed before completing -- output:\n{}",
        otp_lines.len(),
        otp_lines.join("\n")
    );

    let dream_lines = run_driver(&dream_bin(), &["escript"], &script, &otp_root);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM modern socket:recv/3 failure reasons diverged from the pinned OTP (a \
         divergence means DREAM collapsed a distinct receive errno -- econnreset \
         -- or a partial-data receive back to a bare `closed`)"
    );
}
