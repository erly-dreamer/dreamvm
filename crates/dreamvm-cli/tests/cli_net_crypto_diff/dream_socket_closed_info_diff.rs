//! Differential coverage of `socket:info/1` on a CLOSED modern socket handle vs
//! The pinned OTP.
//!
//! OTP keeps a socket's NIF resource -- and its final metadata -- reachable until
//! the `{'$socket', Ref}` term is garbage-collected, so `socket:info/1` on a
//! just-closed handle returns the closed-state map (`owner => undefined`,
//! read/write states ending in `[closing, closed]`, the frozen counters) rather
//! than raising. DREAM previously removed the handle from its registry on close,
//! so `socket:info/1` raised `badarg`.
//!
//! The fix retains a lightweight closed-socket snapshot, held out of the live
//! registry (so every other operation still sees the handle as closed and the
//! `socket:info/0` live-descriptor counts are unaffected) and reclaimed when the
//! owning process exits. A pure-BEAM program observes the same `info/1` map; the
//! only divergence is the internal retention duration (retain-until-owner-exit
//! vs OTP's term-GC reclaim), recorded as an additive difference in
//! `dreamvm-bif-io` and `docs/reference/known-limitations.md`.
//!
//! BEAM-compat (ADR 0008): the closed map is compared through `canon/1` (recursive
//! key sort) because DREAM and OTP print map keys in different orders; the
//! canonicalized content must match exactly. OTP runs live as the oracle.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;

use support::{TempFile, dream_bin, executable_tempfile, otp_root, tool_bin};

/// The closed-info driver. `canon/1` recursively sorts map keys (including the
/// nested `counters` map) so a key-ordering difference cannot mask a real
/// content divergence.
const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    p("tcp_closed_info", fun() -> closed_info(inet, stream, tcp) end),
    p("udp_closed_info", fun() -> closed_info(inet, dgram, udp) end),
    %% A second close does not lose the retained snapshot.
    p("tcp_reclosed_info",
      fun() ->
        {ok, S} = socket:open(inet, stream, tcp),
        ok = socket:close(S),
        _ = socket:close(S),
        canon(socket:info(S))
      end),
    halt(0).

closed_info(Dom, Type, Proto) ->
    {ok, S} = socket:open(Dom, Type, Proto),
    ok = socket:close(S),
    canon(socket:info(S)).

canon(M) when is_map(M) -> lists:sort([{K, canon(V)} || {K, V} <- maps:to_list(M)]);
canon(L) when is_list(L) -> [canon(E) || E <- L];
canon(X) -> X.

p(Tag, F) ->
    R = try F() catch Cl:E -> {caught, Cl, E} end,
    io:format("~s|~0p~n", [Tag, R]).
"#;

/// Write the driver to a temp `.escript` and `chmod +x` it.
fn write_driver() -> TempFile {
    executable_tempfile("socket-closed-info", ".escript", DRIVER)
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
        .expect("spawn socket closed-info driver");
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

/// `socket:info/1` on a just-closed modern socket produces the same
/// canonicalized closed-state map on DREAM (`dreamvm escript`) and the pinned OTP
/// (`escript`), for both TCP and UDP, including after a redundant second close.
#[test]
fn dream_socket_closed_info_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_driver();

    let otp_lines = run_driver(&tool_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert!(
        otp_lines.len() >= 3,
        "sanity: pinned OTP closed-info driver emitted too few lines ({}); the \
         driver likely failed before completing -- output:\n{}",
        otp_lines.len(),
        otp_lines.join("\n")
    );

    let dream_lines = run_driver(&dream_bin(), &["escript"], &script, &otp_root);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM socket:info/1 on a closed handle diverged from the pinned OTP (a \
         divergence means DREAM raised where OTP returns the closed-state map, or \
         the retained snapshot's fields do not match OTP's closed socket)"
    );
}
