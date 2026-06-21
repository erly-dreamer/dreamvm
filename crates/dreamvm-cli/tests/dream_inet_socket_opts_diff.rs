//! Differential sweep of `inet:getopts` / `inet:setopts` kernel-option reads vs
//! OTP 29.0.1, across connected-TCP, TCP-listen, and UDP sockets.
//!
//! A prior `gen_tcp`/`inet` lane fixed `{packet,N}` send-framing, `inet:getstat`,
//! and open-option inheritance, and filed three lower-yield residuals (backlog
//! "inet getopts/setopts residuals on listen sockets + buffer sizes"):
//!
//!   1. Listen-socket `SO_*` reads returned DREAM's cached defaults, not the
//!      live kernel values (listeners had no fd plumbed into `getopts`).
//!   2. `getopts([buffer|recbuf|sndbuf])` returned hardcoded defaults
//!      (1460 / 4096) instead of the live OS-negotiated sizes, on listen and UDP
//!      sockets and for `buffer` everywhere.
//!   3. `getopts([priority])` / `getopts([tos])` dropped the key, and unknown
//!      `setopts` entries were silently accepted (`ok`) instead of OTP's
//!      `{error, einval}`.
//!
//! The fix routes the buffer/`SO_*` reads through a live `getsockopt` on the
//! `std::net`/socket2 handle for *all three* socket kinds (a sync syscall, used
//! directly per the resilience doc -- no `Handle::block_on` in a BIF body),
//! models `buffer` per the inet driver (default 9216; `recbuf` bumps it when
//! buffer was not set explicitly), wires `priority`/`tos` getopts+setopts, and
//! validates the `setopts` name set against OTP's `type_opt` table so a genuinely
//! unknown option rejects with `einval` while unmodelled-but-valid options
//! (`tos`, `ipv6_v6only`, ...) still pass.
//!
//! BEAM-compat (ADR 0008): both VMs run on the SAME kernel in this test, so the
//! kernel-adjusted values (Linux doubles `SO_RCVBUF`/`SO_SNDBUF`) MUST match
//! byte-for-byte; a divergence means DREAM read a cached default instead of the
//! live socket option. OTP runs live as the oracle so a baseline drift fails
//! loudly.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The `mise`-pinned OTP install root. `None` when not installed (CI without
/// `mise install` skips rather than fails).
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_bin(otp_root: &Path, name: &str) -> PathBuf {
    otp_root.join("bin").join(name)
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm-cli missing: {bin:?}");
    bin
}

/// The socket-option driver. Each probe prints one `<tag>|<term>` line via
/// `p/2`. All sockets are loopback + ephemeral; every op closes its sockets so
/// nothing leaks. Buffer sizes that the kernel rounds/doubles are reported
/// verbatim: both VMs share the kernel, so the values must agree.
const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    tcp_connected(),
    udp(),
    tcp_listen(),
    halt(0).

tcp_connected() ->
    {ok, L} = gen_tcp:listen(0, [binary, {active, false}]),
    {ok, Port} = inet:port(L),
    {ok, C} = gen_tcp:connect({127,0,0,1}, Port, [binary, {active, false}], 2000),
    {ok, A} = gen_tcp:accept(L, 2000),
    %% buffer default (driver default 9216, independent of kernel)
    p("tcp_buffer_default", fun() -> inet:getopts(C, [buffer]) end),
    %% recbuf round-trip: set N, read back kernel-adjusted value + buffer tracking
    p("tcp_set_recbuf", fun() -> inet:setopts(C, [{recbuf, 65536}]) end),
    p("tcp_get_recbuf_buffer", fun() -> inet:getopts(C, [recbuf, buffer]) end),
    p("tcp_set_sndbuf", fun() -> inet:setopts(C, [{sndbuf, 65536}]) end),
    p("tcp_get_sndbuf_buffer", fun() -> inet:getopts(C, [sndbuf, buffer]) end),
    %% explicit buffer set pins it (recbuf no longer bumps it)
    p("tcp_set_buffer", fun() -> inet:setopts(C, [{buffer, 8192}]) end),
    p("tcp_get_buffer", fun() -> inet:getopts(C, [buffer]) end),
    %% priority / tos round-trip (previously dropped)
    p("tcp_set_priority", fun() -> inet:setopts(C, [{priority, 6}]) end),
    p("tcp_get_priority", fun() -> inet:getopts(C, [priority]) end),
    p("tcp_set_tos", fun() -> inet:setopts(C, [{tos, 8}]) end),
    p("tcp_get_tos", fun() -> inet:getopts(C, [tos]) end),
    %% accept/reject set: unknown name rejects; valid-but-unmodelled accepts
    p("tcp_set_bogus", fun() -> inet:setopts(C, [{some_bogus_opt, 1}]) end),
    p("tcp_set_reuseaddr", fun() -> inet:setopts(C, [{reuseaddr, true}]) end),
    catch gen_tcp:close(C),
    catch gen_tcp:close(A),
    catch gen_tcp:close(L),
    ok.

udp() ->
    {ok, U} = gen_udp:open(0, [binary, {active, false}]),
    p("udp_buffer_default", fun() -> inet:getopts(U, [buffer]) end),
    p("udp_set_recbuf", fun() -> inet:setopts(U, [{recbuf, 65536}]) end),
    p("udp_get_recbuf_buffer", fun() -> inet:getopts(U, [recbuf, buffer]) end),
    p("udp_set_sndbuf", fun() -> inet:setopts(U, [{sndbuf, 65536}]) end),
    p("udp_get_sndbuf", fun() -> inet:getopts(U, [sndbuf]) end),
    p("udp_set_priority", fun() -> inet:setopts(U, [{priority, 3}]) end),
    p("udp_get_priority", fun() -> inet:getopts(U, [priority]) end),
    p("udp_set_tos", fun() -> inet:setopts(U, [{tos, 4}]) end),
    p("udp_get_tos", fun() -> inet:getopts(U, [tos]) end),
    catch gen_udp:close(U),
    ok.

tcp_listen() ->
    {ok, L} = gen_tcp:listen(0, [binary, {active, false},
                                 {recbuf, 65536}, {sndbuf, 65536},
                                 {nodelay, true}, {keepalive, true},
                                 {reuseaddr, true}, {priority, 5}]),
    %% listen-time kernel opts read back live (previously stale defaults)
    p("listen_kernel_opts",
      fun() -> inet:getopts(L, [recbuf, sndbuf, buffer, nodelay, keepalive,
                                reuseaddr, priority]) end),
    p("listen_set_recbuf", fun() -> inet:setopts(L, [{recbuf, 131072}]) end),
    p("listen_get_recbuf", fun() -> inet:getopts(L, [recbuf]) end),
    {ok, Port} = inet:port(L),
    {ok, C} = gen_tcp:connect({127,0,0,1}, Port, [binary, {active, false}], 2000),
    {ok, A} = gen_tcp:accept(L, 2000),
    %% accepted socket inherits the listen-time kernel opts
    p("accepted_inherited",
      fun() -> inet:getopts(A, [nodelay, keepalive, reuseaddr, priority]) end),
    catch gen_tcp:close(C),
    catch gen_tcp:close(A),
    catch gen_tcp:close(L),
    ok.

p(Tag, F) ->
    R = try F() catch C:E -> {caught, C, E} end,
    io:format("~s|~0p~n", [Tag, R]).
"#;

/// Write the driver to a temp `.escript` and `chmod +x` it.
fn write_driver() -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!(
        "dream-inet-sockopts-{}-{nanos}.escript",
        std::process::id()
    ));
    std::fs::write(&p, DRIVER).expect("write driver escript");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = std::fs::metadata(&p).expect("stat driver").permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&p, perm).expect("chmod driver");
    }
    p
}

/// Run the driver under `bin` (prefixing `escript` for the dream subcommand) and
/// return the `tag|term` result lines, in driver order.
fn run_driver(bin: &Path, prefix_args: &[&str], script: &Path, otp_root: &Path) -> Vec<String> {
    let out = Command::new(bin)
        .args(prefix_args)
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn inet socket-opts driver");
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

/// The `inet:getopts`/`setopts` kernel-option surface produces byte-identical
/// results on DREAM (`dream escript`) and OTP 29.0.1 (`escript`) across
/// connected-TCP, TCP-listen, and UDP sockets. Both VMs share the kernel, so the
/// OS-adjusted buffer sizes must agree exactly.
#[test]
fn dream_inet_socket_opts_match_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_inet_socket_opts_match_otp requires mise OTP 29.0.1");
        return;
    };
    let script = write_driver();

    let otp_lines = run_driver(&otp_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert!(
        otp_lines.len() >= 20,
        "sanity: OTP 29.0.1 socket-opts driver emitted too few lines ({}); the \
         driver likely failed before completing -- output:\n{}",
        otp_lines.len(),
        otp_lines.join("\n")
    );

    let dream_lines = run_driver(&dream_bin(), &["escript"], &script, &otp_root);
    let _ = std::fs::remove_file(&script);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM inet socket-option reads diverged from OTP 29.0.1 \
         (a divergence routes into the DREAM inet BIF layer: a cached default \
         instead of a live getsockopt, or a dropped/mis-validated option)"
    );
}
