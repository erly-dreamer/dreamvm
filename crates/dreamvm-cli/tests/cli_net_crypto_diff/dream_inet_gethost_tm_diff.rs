//! Differential test for the timer-bearing `inet:*_tm` resolver entry points.
//!
//! ## The bug this guards (traced 2026-06-19)
//!
//! OTP's default resolver `lookup` is `[native]`, which routes name/address
//! resolution through the `inet_gethost_native` external port program. DREAM
//! ships no such port. The *exported* result-producing BIFs
//! (`inet:getaddr/2`, `getaddrs/2`, `gethostbyname/1,2`, `gethostbyaddr/1,2`)
//! were intercepted in pure Rust, but the *timer-bearing internal* entry
//! points were not:
//!
//! - `inet:getaddr_tm/3`, `inet:getaddrs_tm/3`
//! - `inet:gethostbyname_tm/3`
//! - `inet:gethostbyaddr_tm/2`
//!
//! These are exactly the functions `gen_tcp:connect1/4` ->
//! `inet_tcp:getaddrs/2` -> `inet:getaddrs_tm/3` reaches when resolving a
//! connect target -- so `ssh:connect("127.0.0.1", ...)` (even to a *literal*
//! IP string) bottomed out in `inet_gethost_native` and crashed
//! `{could_not_start_server,inet_gethost_native}` under the default `[native]`
//! lookup. The hermetic workaround was `inet_db:set_lookup([file])`; this test
//! exercises the DEFAULT `[native]` path with no workaround.
//! It also probes `gethostbyaddr/1,2`, because all three reverse entry points
//! share DREAM's scheduler-safe hosts-file implementation. The public timed
//! wrapper must reject a timeout beyond OTP's monotonic deadline range and
//! validate the timeout before it examines the address.
//!
//! ## Why an escript differential
//!
//! Unit tests in `dreamvm-bif-inet` call the BIF bodies directly and so bypass
//! the interpreter's BIF dispatch. This test drives the real bytecode path
//! (`inet.beam` -> the registered `_tm` intercept) inside `dreamvm escript` and
//! asserts the stdout matches the pinned OTP on the same script. The literal-IP and
//! loopback cases are deterministic on any box with the standard `/etc/hosts`
//! `127.0.0.1 localhost` line, so the comparison is exact. Skips when the
//! reference OTP installation is unavailable.

#[allow(unused_imports)]
use crate::support;

use std::process::Command;

use support::{TempFile, dream_bin, executable_tempfile, otp_root, tool_bin};

/// The probe script: each `_tm` entry point and the public reverse siblings on
/// a literal IP / loopback, plus the headline `ssh:connect` to a literal IP
/// under the DEFAULT `[native]` lookup (no `set_lookup([file])` workaround).
/// Wrapped in `try`/`catch` so a crash surfaces as a printed `{caught,...}`
/// line rather than a non-zero exit -- making any regression visible in the
/// byte-compared stdout.
const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    p("getaddr_tm", fun() -> inet:getaddr_tm("127.0.0.1", inet, infinity) end),
    p("getaddrs_tm", fun() -> inet:getaddrs_tm("127.0.0.1", inet, infinity) end),
    p("gethostbyname_tm", fun() -> inet:gethostbyname_tm("127.0.0.1", inet, infinity) end),
    p("gethostbyaddr_1", fun() -> inet:gethostbyaddr({127,0,0,1}) end),
    p("gethostbyaddr_2", fun() -> inet:gethostbyaddr({127,0,0,1}, infinity) end),
    p("gethostbyaddr_2_large_timeout", fun() -> inet:gethostbyaddr({127,0,0,1}, 9223372036854775807) end),
    p("gethostbyaddr_2_timeout_first", fun() -> inet:gethostbyaddr(42, -1) end),
    p("gethostbyaddr_tm", fun() -> inet:gethostbyaddr_tm({127,0,0,1}, infinity) end),
    application:ensure_all_started(ssh),
    p("ssh_connect_litip", fun() ->
        ssh:connect("127.0.0.1", 1, [{user,"x"},{password,"y"},
                                     {silently_accept_hosts,true},
                                     {user_interaction,false}], 2000)
    end),
    halt(0).
p(Label, F) ->
    R = try F() catch C:E -> {caught, C, E} end,
    io:format("~s=~p~n", [Label, R]).
"#;

fn write_probe() -> TempFile {
    executable_tempfile("inet-gethost-tm", ".escript", PROBE)
}

/// Keep only the `Label=...` result lines, dropping each VM's incidental
/// boot/diagnostic chatter so the resolver results compare cleanly.
fn result_lines(stdout: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(stdout)
        .lines()
        .filter(|l| {
            l.starts_with("getaddr_tm=")
                || l.starts_with("getaddrs_tm=")
                || l.starts_with("gethostbyname_tm=")
                || l.starts_with("gethostbyaddr_1=")
                || l.starts_with("gethostbyaddr_2=")
                || l.starts_with("gethostbyaddr_2_large_timeout=")
                || l.starts_with("gethostbyaddr_2_timeout_first=")
                || l.starts_with("gethostbyaddr_tm=")
                || l.starts_with("ssh_connect_litip=")
        })
        .map(|l| l.to_string())
        .collect()
}

/// The timer-bearing `inet:*_tm` resolver entry points -- and an `ssh:connect`
/// to a literal IP under the DEFAULT `[native]` lookup -- must behave
/// identically on DREAM and the pinned OTP. Before the `_tm` intercept landed,
/// every `_tm` call crashed `{could_not_start_server,inet_gethost_native}` and
/// `ssh:connect` to a literal IP crashed the same way instead of reaching TCP.
#[test]
fn dream_inet_gethost_tm_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_probe();

    let otp_out = Command::new(tool_bin(&otp_root, "escript"))
        .arg(&script)
        .output()
        .expect("spawn OTP escript");
    let otp_lines = result_lines(&otp_out.stdout);

    let dream_out = Command::new(dream_bin())
        .arg("escript")
        .arg(&script)
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dreamvm escript");
    let dream_lines = result_lines(&dream_out.stdout);

    // Sanity: OTP resolves all four `_tm` entry points, both public reverse
    // siblings, and reaches TCP for the literal-IP ssh:connect (econnrefused,
    // nothing listening on port 1).
    assert_eq!(
        otp_lines,
        vec![
            "getaddr_tm={ok,{127,0,0,1}}",
            "getaddrs_tm={ok,[{127,0,0,1}]}",
            "gethostbyname_tm={ok,{hostent,\"127.0.0.1\",[],inet,4,[{127,0,0,1}]}}",
            "gethostbyaddr_1={ok,{hostent,\"localhost\",[],inet,4,[{127,0,0,1}]}}",
            "gethostbyaddr_2={ok,{hostent,\"localhost\",[],inet,4,[{127,0,0,1}]}}",
            "gethostbyaddr_2_large_timeout={caught,error,badarg}",
            "gethostbyaddr_2_timeout_first={caught,error,badarg}",
            "gethostbyaddr_tm={ok,{hostent,\"localhost\",[],inet,4,[{127,0,0,1}]}}",
            "ssh_connect_litip={error,econnrefused}",
        ],
        "sanity: pinned OTP baseline changed"
    );

    assert_eq!(
        dream_lines, otp_lines,
        "DREAM inet *_tm resolver path diverged from the pinned OTP:\n  dream={dream_lines:#?}\n  \
         otp={otp_lines:#?}\n(the timer-bearing _tm entry points must resolve literals in \
         pure Rust, not crash inet_gethost_native under the default [native] lookup)"
    );
}
