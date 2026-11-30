//! Differential coverage of `inet:getopts/2` on listen sockets vs the pinned OTP,
//! over both the inet and the Unix-domain family.
//!
//! Two defects lived here, and the probe separates them because they turned out
//! not to share a root cause.
//!
//! **Socket-level options on a Unix-domain listener.**
//! `ListenerState::kernel_opts()` short-circuited to `None` for an `AF_UNIX`
//! listener, so `getopts` omitted `broadcast` and `dontroute` entirely and
//! reported fallback `recbuf`/`sndbuf` values where OTP reports the live
//! `SOL_SOCKET` ones. An `AF_UNIX` descriptor is not an inet descriptor, but it
//! is a socket: the `SOL_SOCKET` options answer on it, and the kernel-option
//! reader already leaves the `IPPROTO_IP` / `IPPROTO_TCP` names it cannot
//! answer as omitted, which is what OTP's `inet_fill_opts` does.
//!
//! **`{active, _}` on any listener.** This is *not* Unix-domain-specific: a
//! plain `gen_tcp:listen/2` reproduced it. A listen socket has no delivery
//! registration -- nothing is ever delivered on it -- so the getopts path read
//! `passive`, while OTP reports the stored setting that every accepted socket
//! inherits (default `{active, true}`, and whatever a later `setopts` left).
//!
//! The probe reads every option name OTP answers on a listener, over a
//! Unix-domain listener, a plain inet listener, and an accepted Unix-domain
//! socket, then re-reads `active` after a `setopts`.
//!
//! BEAM-compat (ADR 0008): the pinned OTP runs live as the oracle on the same
//! kernel, so a byte difference is a real divergence and a baseline drift fails
//! loudly.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;

use support::{TempFile, dream_bin, executable_tempfile, otp_root, tool_bin};

/// The listener-getopts driver. The Unix-domain path is fixed (both runs delete
/// it first) so the printed terms are byte-identical across the two sequential
/// runs.
const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    P = "/tmp/dream_listener_getopts.sock",
    file:delete(P),
    A = {local, list_to_binary(P)},
    Names = [active, mode, packet, header, deliver, buffer, recbuf, sndbuf,
             broadcast, reuseaddr, priority, dontroute, linger, keepalive,
             nodelay, send_timeout, send_timeout_close, exit_on_close,
             high_watermark, low_watermark, tos, ttl, delay_send, packet_size],

    {ok, L} = gen_tcp:listen(0, [{ifaddr, A}, binary]),
    [p("uds_" ++ atom_to_list(N), fun() -> inet:getopts(L, [N]) end) || N <- Names],
    p("uds_all_names", fun() -> names(inet:getopts(L, Names)) end),
    p("uds_setopts_once", fun() -> inet:setopts(L, [{active, once}]) end),
    p("uds_active_after_once", fun() -> inet:getopts(L, [active]) end),
    p("uds_setopts_false", fun() -> inet:setopts(L, [{active, false}]) end),
    p("uds_active_after_false", fun() -> inet:getopts(L, [active]) end),

    %% An accepted Unix-domain socket answers the same set.
    p("uds_setopts_back", fun() -> inet:setopts(L, [{active, true}]) end),
    {ok, C} = gen_tcp:connect(A, 0, [binary, {active, false}], 1000),
    {ok, S} = gen_tcp:accept(L, 1000),
    [p("acc_" ++ atom_to_list(N), fun() -> inet:getopts(S, [N]) end) || N <- Names],
    gen_tcp:close(C), gen_tcp:close(S), gen_tcp:close(L), file:delete(P),

    %% The `{active, _}` half is family-independent.
    {ok, L2} = gen_tcp:listen(0, [binary]),
    p("inet_active_default", fun() -> inet:getopts(L2, [active]) end),
    p("inet_setopts_5", fun() -> inet:setopts(L2, [{active, 5}]) end),
    p("inet_active_after_5", fun() -> inet:getopts(L2, [active]) end),
    p("inet_all_names", fun() -> names(inet:getopts(L2, Names)) end),
    gen_tcp:close(L2),
    halt(0).

%% Just the names present in a getopts reply, sorted: which options a socket
%% answers at all is the half that regressed, and the live buffer sizes differ
%% between kernels.
names({ok, Opts}) -> {ok, lists:sort([K || {K, _} <- Opts])};
names(Other) -> Other.

p(Tag, F) ->
    R = try F() catch Cl:E -> {caught, Cl, E} end,
    io:format("~s|~0p~n", [Tag, R]).
"#;

/// Write the driver to a temp `.escript` and `chmod +x` it.
fn write_driver() -> TempFile {
    executable_tempfile("listener-getopts", ".escript", DRIVER)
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
        .expect("spawn listener getopts driver");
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

/// The number of `p/2` probes the driver prints: two sweeps of the 24 names
/// plus the ten scalar probes around them.
const PROBE_LINES: usize = 24 * 2 + 10;

/// `inet:getopts/2` on a listen socket -- Unix-domain and inet -- and on an
/// accepted Unix-domain socket is byte-identical on DREAM (`dreamvm escript`)
/// and the pinned OTP (`escript`). A divergence means DREAM omits a socket-level
/// option an `AF_UNIX` descriptor does answer, reports a fallback buffer size
/// instead of the negotiated one, or reports a listener's `{active, _}` as
/// something other than the setting its accepted sockets inherit.
#[test]
fn dream_listener_getopts_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_driver();

    let otp_lines = run_driver(&tool_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert_eq!(
        otp_lines.len(),
        PROBE_LINES,
        "sanity: pinned OTP listener-getopts driver emitted {} lines (want \
         {PROBE_LINES}); the driver likely failed before completing -- \
         output:\n{}",
        otp_lines.len(),
        otp_lines.join("\n")
    );

    let dream_lines = run_driver(&dream_bin(), &["escript"], &script, &otp_root);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM inet:getopts on a listen socket diverged from the pinned OTP (a \
         socket-level option omitted on an AF_UNIX descriptor, a fallback \
         buffer size, or a listener {{active, _}} that does not match what its \
         accepted sockets inherit)"
    );
}
