//! Differential tests for the two `net_adm:names/0` residuals (traced
//! 2026-06-20), driving the real bytecode dispatch path in `dream escript` and
//! byte-comparing against OTP 29.0.1.
//!
//! ## Residual 1: `gen_tcp:connect` default-`{active, true}` delivery
//!
//! OTP's `inet:connect_options/2` (`inet.erl:3087`) seeds a connected socket
//! with `[{active, true}]` when the caller passes no explicit `{active, _}`. So
//! a `gen_tcp:connect(_, _, [inet])` socket delivers `{tcp, S, Data}` /
//! `{tcp_closed, S}` to the connecting process WITHOUT any `setopts` or
//! `controlling_process` hop. DREAM recorded the owner at connect but never
//! armed the active-mode reader, so a `receive {tcp, S, _}` on the connecting
//! process blocked forever -- wedging `erl_epmd:names/1`'s NAMES round-trip
//! (`net_adm:names/0` -> `erl_epmd:names/1` -> `get_names/1` connects to epmd
//! with the default active mode and `receive`s the reply).
//!
//! The deterministic regression here is a same-VM loopback round-trip that does
//! NOT depend on a running epmd: a listener accepts and sends bytes, and the
//! connecting process must receive them via the default active mode. Before the
//! fix the `receive` timed out (`no_active_data`); after, the bytes arrive.
//!
//! ## Residual 2: boot-probe resolver domain default
//!
//! `inet_config:set_hostname/0` (`inet_config.erl:226`) opens a probe UDP socket
//! via `inet_udp:open(0, [])`, reads the OS hostname, and -- on a dotless host
//! -- leaves the resolver domain `[]`. The probe routed through the permanent
//! `prim_inet:open` stub and failed, so DREAM took the `{ok, []}` fallback ->
//! `set_search_dom("nodomain")`, leaving `inet_db:res_option(domain)` as
//! `"nodomain"` (OTP: `[]`) and `net_adm:localhost/0` appending a spurious
//! `.nodomain`. The `inet_udp:open`/`close` boot intercept routes the probe to
//! DREAM's native UDP socket so the boot takes the OTP-correct clause.
//!
//! Both are deterministic on any box (loopback + a dotless or dotted local
//! hostname behave identically in DREAM and OTP), so the comparison is exact.
//! Skips when the mise-pinned OTP is not installed (CI without `mise install`).

use std::path::{Path, PathBuf};
use std::process::Command;

/// The `mise`-pinned OTP install root. `None` when not installed.
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_bin(otp_root: &Path, name: &str) -> PathBuf {
    otp_root.join("bin").join(name)
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

/// Probe for residual 1: a self-contained loopback round-trip exercising the
/// `gen_tcp:connect` default `{active, true}` delivery (no epmd needed).
///
/// A server process listens, accepts, and sends 4 bytes; the main process
/// `connect`s with `[inet]` (NO `{active, _}`, so OTP defaults to active true)
/// and must receive `{tcp, S, Data}` via its mailbox. A 4s `after` turns a
/// regression's hang into a deterministic `no_active_data` line in stdout
/// rather than a wall-clock-dependent timeout.
const PROBE_ACTIVE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok, L} = gen_tcp:listen(0, [binary, {active, false}]),
    {ok, Port} = inet:port(L),
    Self = self(),
    spawn(fun() ->
        {ok, S} = gen_tcp:accept(L),
        ok = gen_tcp:send(S, <<1,2,3,4>>),
        Self ! server_sent,
        timer:sleep(200),
        gen_tcp:close(S)
    end),
    {ok, C} = gen_tcp:connect({127,0,0,1}, Port, [binary]),
    R = receive
            {tcp, C, Data} -> {got, Data}
        after 4000 -> no_active_data
        end,
    io:format("connect_active=~p~n", [R]),
    receive server_sent -> ok after 4000 -> ok end,
    halt(0).
"#;

/// Probe for the accepted-socket default `{active, true}` (task #43).
///
/// OTP's `inet:listen_options/2` (`inet.erl:3187`) seeds a listen socket with
/// `[{active, true}]` when the caller passes no explicit `{active, _}` -- and
/// the default `{active, true}` "cannot be changed" (`inet.erl:65`). An accepted
/// socket inherits the listen descriptor's options (the driver copies them at
/// accept), so a socket `gen_tcp:accept`ed from a listener opened with NO
/// `{active, _}` is `{active, true}` and delivers `{tcp, S, Data}` to the
/// accepting process WITHOUT any `setopts`. DREAM defaulted accepted sockets to
/// `{active, false}` (passive), so the `receive {tcp, S, _}` hung.
///
/// The main process listens `[binary]` (no active), a spawned client connects
/// `{active, false}` and sends 4 bytes, and the main process accepts and must
/// receive them via the default active mode. A 4 s `after` turns a regression's
/// hang into a deterministic `no_active_data` line.
const PROBE_ACCEPT_ACTIVE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok, L} = gen_tcp:listen(0, [binary]),
    {ok, Port} = inet:port(L),
    spawn(fun() ->
        {ok, C} = gen_tcp:connect({127,0,0,1}, Port, [binary, {active, false}]),
        ok = gen_tcp:send(C, <<1,2,3,4>>),
        timer:sleep(200),
        gen_tcp:close(C)
    end),
    {ok, S} = gen_tcp:accept(L),
    R = receive
            {tcp, S, Data} -> {got, Data}
        after 4000 -> no_active_data
        end,
    io:format("accept_active=~p~n", [R]),
    gen_tcp:close(L),
    halt(0).
"#;

/// Probe for the recv-on-active-socket error parity (task #43 follow-up). OTP
/// rejects `gen_tcp:recv` on an `{active, _}` socket with `{error, einval}`
/// (`prim_inet:recv0` -> `ctl_error(EINVAL)`). Post-#43 a bare `accept` yields an
/// active socket, so `accept` + `recv` reaches this; DREAM must return the SAME
/// reason atom (it surfaced `{error, enotconn}` before the guard, because the
/// active reader owns the read half).
const PROBE_RECV_ON_ACTIVE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok, L} = gen_tcp:listen(0, [binary]),
    {ok, Port} = inet:port(L),
    spawn(fun() ->
        {ok, C} = gen_tcp:connect({127,0,0,1}, Port, [binary, {active, false}]),
        gen_tcp:send(C, <<9,9>>),
        timer:sleep(300),
        gen_tcp:close(C)
    end),
    {ok, S} = gen_tcp:accept(L),
    io:format("recv_on_active=~p~n", [gen_tcp:recv(S, 0)]),
    gen_tcp:close(L),
    halt(0).
"#;

/// Probe for residual 2: the resolver domain default + localhost suffix the boot
/// UDP probe controls. `inet_udp:open(0, [])` must succeed (returning `{ok, _}`)
/// so the boot takes the OTP-correct hostname clause.
const PROBE_BOOT: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    p("udpopen_ok", fun() -> case inet_udp:open(0, []) of
                                  {ok, U} -> inet_udp:close(U), ok;
                                  Other -> Other
                              end end),
    p("domain", fun() -> inet_db:res_option(domain) end),
    halt(0).
p(Label, F) ->
    R = try F() catch C:E -> {caught, C, E} end,
    io:format("~s=~p~n", [Label, R]).
"#;

fn write_probe(name: &str, body: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!(
        "dream-{name}-{}-{nanos}.escript",
        std::process::id()
    ));
    std::fs::write(&p, body).expect("write probe escript");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = std::fs::metadata(&p).expect("stat probe").permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&p, perm).expect("chmod probe");
    }
    p
}

/// Extract the `Label=Result` line for `label`, or `None` if absent.
fn result_line<'a>(stdout: &'a str, label: &str) -> Option<&'a str> {
    stdout.lines().find(|l| l.starts_with(&format!("{label}=")))
}

/// Run `script` under both OTP `escript` and `dream escript`, returning
/// `(otp_stdout, dream_stdout)`.
fn run_both(otp_root: &Path, script: &Path) -> (String, String) {
    let otp_out = Command::new(otp_bin(otp_root, "escript"))
        .arg(script)
        .output()
        .expect("spawn OTP escript");
    let dream_out = Command::new(dream_bin())
        .arg("escript")
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dream escript");
    (
        String::from_utf8_lossy(&otp_out.stdout).into_owned(),
        String::from_utf8_lossy(&dream_out.stdout).into_owned(),
    )
}

/// Residual 1: a `gen_tcp:connect` socket opened with no explicit `{active, _}`
/// defaults to `{active, true}` and delivers `{tcp, S, Data}` to the connecting
/// process. DREAM must match OTP byte-for-byte (`connect_active={got,<<1,2,3,4>>}`)
/// -- before the fix DREAM printed `connect_active=no_active_data` (the receive
/// hung) where OTP delivered the bytes.
#[test]
fn connect_default_active_delivers_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: connect_default_active_* requires mise OTP 29.0.1");
        return;
    };
    let script = write_probe("inet-connect-active", PROBE_ACTIVE);
    let (otp_stdout, dream_stdout) = run_both(&otp_root, &script);
    let _ = std::fs::remove_file(&script);

    let otp_line = result_line(&otp_stdout, "connect_active")
        .unwrap_or_else(|| panic!("OTP did not emit connect_active:\n{otp_stdout}"));
    let dream_line = result_line(&dream_stdout, "connect_active")
        .unwrap_or_else(|| panic!("DREAM did not emit connect_active:\n{dream_stdout}"));

    // Sanity: OTP delivers the bytes via the default active mode.
    assert_eq!(
        otp_line, "connect_active={got,<<1,2,3,4>>}",
        "sanity: OTP 29.0.1 connect default-active baseline changed"
    );
    assert_eq!(
        dream_line, otp_line,
        "gen_tcp:connect default {{active,true}} delivery diverged from OTP:\n  \
         dream={dream_line}\n  otp={otp_line}\n\
         (a connected socket with no explicit {{active,_}} must deliver \
          {{tcp,S,Data}} to the connecting process; a regression hangs the \
          receive -> connect_active=no_active_data)"
    );
}

/// Task #43: a socket `gen_tcp:accept`ed from a listener opened with no explicit
/// `{active, _}` defaults to `{active, true}` and delivers `{tcp, S, Data}` to
/// the accepting process. DREAM must match OTP byte-for-byte
/// (`accept_active={got,<<1,2,3,4>>}`) -- before the fix DREAM printed
/// `accept_active=no_active_data` (the accepted socket defaulted passive, so the
/// receive hung) where OTP delivered the bytes.
#[test]
fn accept_default_active_delivers_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: accept_default_active_* requires mise OTP 29.0.1");
        return;
    };
    let script = write_probe("inet-accept-active", PROBE_ACCEPT_ACTIVE);
    let (otp_stdout, dream_stdout) = run_both(&otp_root, &script);
    let _ = std::fs::remove_file(&script);

    let otp_line = result_line(&otp_stdout, "accept_active")
        .unwrap_or_else(|| panic!("OTP did not emit accept_active:\n{otp_stdout}"));
    let dream_line = result_line(&dream_stdout, "accept_active")
        .unwrap_or_else(|| panic!("DREAM did not emit accept_active:\n{dream_stdout}"));

    // Sanity: OTP delivers the bytes via the accepted socket's default active mode.
    assert_eq!(
        otp_line, "accept_active={got,<<1,2,3,4>>}",
        "sanity: OTP 29.0.1 accept default-active baseline changed"
    );
    assert_eq!(
        dream_line, otp_line,
        "gen_tcp:accept default {{active,true}} delivery diverged from OTP:\n  \
         dream={dream_line}\n  otp={otp_line}\n\
         (a socket accepted from a listener with no explicit {{active,_}} must \
          deliver {{tcp,S,Data}} to the accepting process; a regression hangs the \
          receive -> accept_active=no_active_data)"
    );
}

/// Task #43 follow-up: `gen_tcp:recv` on an active socket returns `{error,
/// einval}` on both VMs. Post-#43 a bare `accept` yields an active socket, so
/// `accept` + `recv` reaches this; DREAM must return OTP's reason atom
/// (`einval`), not `enotconn`.
#[test]
fn recv_on_active_socket_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: recv_on_active_socket_* requires mise OTP 29.0.1");
        return;
    };
    let script = write_probe("inet-recv-active", PROBE_RECV_ON_ACTIVE);
    let (otp_stdout, dream_stdout) = run_both(&otp_root, &script);
    let _ = std::fs::remove_file(&script);

    let otp_line = result_line(&otp_stdout, "recv_on_active")
        .unwrap_or_else(|| panic!("OTP did not emit recv_on_active:\n{otp_stdout}"));
    let dream_line = result_line(&dream_stdout, "recv_on_active")
        .unwrap_or_else(|| panic!("DREAM did not emit recv_on_active:\n{dream_stdout}"));

    assert_eq!(
        otp_line, "recv_on_active={error,einval}",
        "sanity: OTP 29.0.1 recv-on-active baseline changed"
    );
    assert_eq!(
        dream_line, otp_line,
        "gen_tcp:recv on an active socket diverged from OTP:\n  \
         dream={dream_line}\n  otp={otp_line}\n\
         (OTP rejects recv on an active descriptor with einval; DREAM surfaced \
          enotconn before the active-mode guard)"
    );
}

/// Residual 2: the boot UDP probe (`inet_udp:open(0, [])`) must succeed so the
/// resolver domain default matches OTP. Both the `udpopen_ok` probe result and
/// the resulting `inet_db:res_option(domain)` are byte-compared. Before the
/// `inet_udp:open` boot intercept, DREAM printed `udpopen_ok={error,eafnosupport}`
/// and `domain="nodomain"` where OTP gives `ok` and `[]`.
#[test]
fn boot_udp_probe_sets_otp_correct_domain() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: boot_udp_probe_* requires mise OTP 29.0.1");
        return;
    };
    let script = write_probe("inet-boot-probe", PROBE_BOOT);
    let (otp_stdout, dream_stdout) = run_both(&otp_root, &script);
    let _ = std::fs::remove_file(&script);

    for label in ["udpopen_ok", "domain"] {
        let otp_line = result_line(&otp_stdout, label)
            .unwrap_or_else(|| panic!("OTP did not emit {label}:\n{otp_stdout}"));
        let dream_line = result_line(&dream_stdout, label)
            .unwrap_or_else(|| panic!("DREAM did not emit {label}:\n{dream_stdout}"));
        assert_eq!(
            dream_line, otp_line,
            "boot UDP probe / resolver domain diverged from OTP 29.0.1 for {label}:\n  \
             dream={dream_line}\n  otp={otp_line}\n\
             (the inet_udp:open boot intercept must let the probe succeed so the \
              resolver domain default is OTP-correct -- [] on a dotless hostname, \
              not \"nodomain\")"
        );
    }

    // Sanity: OTP's boot probe succeeds.
    assert_eq!(
        result_line(&otp_stdout, "udpopen_ok"),
        Some("udpopen_ok=ok"),
        "sanity: OTP 29.0.1 inet_udp:open(0,[]) boot-probe baseline changed"
    );
}
