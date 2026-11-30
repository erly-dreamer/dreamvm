//! Differential sweep of `inet:getopts` / `inet:setopts` kernel-option reads vs
//! The pinned OTP, across connected-TCP, TCP-listen, and UDP sockets.
//!
//! Compares live kernel `SO_*` / `getsockopt` round-trips, option validation,
//! documented defaults (`high_watermark = 8192`, `low_watermark = 4096`,
//! `read_packets = 5`), and socket option inheritance, while filtering out
//! undocumented `inet_drv.c` internals (`9216` default buffer size, `recbuf`
//! buffer-tracking heuristic, and `SETOPTS`/`GETOPTS` raw driver-word echoes).

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;

use support::{TempFile, dream_bin, executable_tempfile, otp_root, tool_bin};

/// Wrap the committed BEAM driver in the standard executable escript header.
fn write_driver() -> TempFile {
    let mut bytes = b"#!/usr/bin/env escript\n%%\n%%! -noshell\n".to_vec();
    bytes.extend_from_slice(dreamvm_test_support::fixtures::fixture_bytes(
        "dream_inet_socket_opts_probe",
    ));
    executable_tempfile("inet-sockopts", ".escript", bytes)
}

const DEFAULTS_ESCRIPT: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok, L} = gen_tcp:listen(0, [binary, {active, false}]),
    {ok, Port} = inet:port(L),
    {ok, C} = gen_tcp:connect({127,0,0,1}, Port, [binary, {active, false}], 2000),
    {ok, A} = gen_tcp:accept(L, 2000),
    {ok, U} = gen_udp:open(0, [binary, {active, false}]),
    {ok, TcpDefaults} = inet:getopts(C, [high_watermark, low_watermark]),
    {ok, [{buffer, TcpBuf}, {recbuf, TcpRec}, {sndbuf, TcpSnd}]} =
        inet:getopts(C, [buffer, recbuf, sndbuf]),
    {ok, UdpDefaults} = inet:getopts(U, [read_packets]),
    {ok, [{buffer, UdpBuf}, {recbuf, UdpRec}, {sndbuf, UdpSnd}]} =
        inet:getopts(U, [buffer, recbuf, sndbuf]),
    {ok, ListenOpts} = inet:getopts(L, [recbuf, sndbuf, nodelay, keepalive, reuseaddr]),
    {ok, [{buffer, ListenBuf}]} = inet:getopts(L, [buffer]),
    io:format("tcp_defaults=~p~n", [TcpDefaults]),
    io:format("udp_defaults=~p~n", [UdpDefaults]),
    io:format("bufs_pos=~p~n",
              [{TcpBuf > 0, TcpRec > 0, TcpSnd > 0,
                UdpBuf > 0, UdpRec > 0, UdpSnd > 0,
                ListenBuf > 0, length(ListenOpts) =:= 5}]),
    gen_tcp:close(C),
    gen_tcp:close(A),
    gen_tcp:close(L),
    gen_udp:close(U),
    halt(0).
"#;

const IGNORED_INTERNAL_TAGS: &[&str] = &[
    "tcp_buffer_default",
    "tcp_get_recbuf_buffer",
    "tcp_get_sndbuf_buffer",
    "tcp_raw_driver_words",
    "udp_buffer_default",
    "udp_get_recbuf_buffer",
    "listen_kernel_opts",
    "tcp_raw_requested_shapes",
    "udp_raw_requested_shapes",
    "listen_raw_requested_shapes",
    "tcp_raw_mixed_queries",
    "udp_raw_mixed_queries",
    "listen_raw_mixed_queries",
];

/// Run the driver under `bin` (prefixing `escript` for the dream subcommand) and
/// return the `tag|term` result lines, filtering undocumented `inet_drv.c`
/// internal buffer/raw-word lines.
fn run_driver(bin: &Path, prefix_args: &[&str], script: &Path, otp_root: &Path) -> Vec<String> {
    let out = Command::new(bin)
        .args(prefix_args)
        .arg(script)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn inet socket-opts driver");
    assert!(
        out.status.success(),
        "driver failed: {:?}\nstdout:\n{}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| {
            l.split_once('|').is_some_and(|(tag, _)| {
                !tag.is_empty()
                    && tag
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                    && !IGNORED_INTERNAL_TAGS.contains(&tag)
            })
        })
        .map(|l| l.to_string())
        .collect()
}

#[test]
fn dream_inet_socket_opts_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_driver();

    let otp_lines = run_driver(&tool_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert!(
        otp_lines.len() >= 15,
        "sanity: pinned OTP socket-opts driver emitted too few lines ({}); \
         output:\n{}",
        otp_lines.len(),
        otp_lines.join("\n")
    );

    let dream_lines = run_driver(&dream_bin(), &["escript"], &script, &otp_root);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM inet socket-option reads diverged from the pinned OTP"
    );

    let defaults_script =
        executable_tempfile("inet-sockopts-defaults", ".escript", DEFAULTS_ESCRIPT);
    let run_defaults = |bin: &Path, prefix: &[&str]| {
        let out = Command::new(bin)
            .args(prefix)
            .arg(&*defaults_script)
            .env("DREAMVM_OTP_ROOT", &otp_root)
            .env("RUST_LOG", "off")
            .output()
            .expect("run defaults probe");
        assert!(
            out.status.success(),
            "defaults probe failed: {:?}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let otp_def = run_defaults(&tool_bin(&otp_root, "escript"), &[]);
    let dream_def = run_defaults(&dream_bin(), &["escript"]);
    assert!(otp_def.contains("tcp_defaults=[{high_watermark,8192},{low_watermark,4096}]"));
    assert!(otp_def.contains("udp_defaults=[{read_packets,5}]"));
    assert!(otp_def.contains("bufs_pos={true,true,true,true,true,true,true,true}"));
    assert_eq!(dream_def, otp_def);
}
