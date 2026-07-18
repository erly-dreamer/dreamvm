//! Differential: the OTP-faithful two-step server accept --
//! `ssl:transport_accept/1,2` returns a socket whose TLS handshake has NOT yet
//! run, and `ssl:handshake/1,2` completes it.
//!
//! Before the un-fold, DREAM's `transport_accept` folded the TCP accept AND the
//! full TLS handshake into one call and `ssl:handshake/*` was a no-op. OTP splits
//! them: `transport_accept` is TCP-only, the TLS handshake happens in
//! `ssl:handshake`. This differential locks the split's OBSERVABLE contract: a
//! server that does `transport_accept` then `handshake(TSock)` accepts an OTP
//! client and round-trips a payload, byte-for-byte like an OTP server on the same
//! client. It is the un-fold's standalone parity proof, independent of the staged
//! `{handshake, hello}` pause (that lives in `ssl_staged_handshake_diff.rs`).

mod support;

use support::{TempFile, executable_tempfile, tempfile};

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use rcgen::{CertificateParams, DnType, KeyPair, PKCS_ECDSA_P256_SHA256, SanType};

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_escript(otp_root: &Path) -> PathBuf {
    otp_root.join("bin").join("escript")
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

fn mint_self_signed() -> (TempFile, TempFile) {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("leaf key");
    let mut params = CertificateParams::new(vec!["twostep.example".to_owned()]).expect("params");
    params
        .distinguished_name
        .push(DnType::CommonName, "dreamvm two-step handshake probe");
    params
        .subject_alt_names
        .push(SanType::IpAddress("127.0.0.1".parse().expect("valid ip")));
    let cert = params.self_signed(&key).expect("self-sign");
    (
        tempfile("ssl-twostep-cert", ".cert.pem", cert.pem()),
        tempfile("ssl-twostep-key", ".key.pem", key.serialize_pem()),
    )
}

#[derive(Clone, Copy)]
enum Vm {
    Otp,
    Dream,
}

impl Vm {
    fn escript_cmd(self, otp_root: &Path, script: &Path) -> Command {
        match self {
            Vm::Otp => {
                let mut c = Command::new(otp_escript(otp_root));
                c.arg(script);
                c
            }
            Vm::Dream => {
                let mut c = Command::new(dream_bin());
                c.arg("escript")
                    .arg(script)
                    .env("DREAM_OTP_ROOT", otp_root)
                    .env("RUST_LOG", "off");
                c
            }
        }
    }
}

fn wait_capture(mut child: Child, timeout: Duration) -> String {
    let mut out = child.stdout.take().expect("piped stdout");
    let oh = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        s
    });
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    break;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => break,
        }
    }
    let _ = child.wait();
    oh.join().unwrap_or_default()
}

fn read_port_file(path: &Path, timeout: Duration) -> Option<u16> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(s) = std::fs::read_to_string(path)
            && let Ok(port) = s.trim().parse::<u16>()
            && port > 0
        {
            return Some(port);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn line<'a>(stdout: &'a str, tag: &str) -> Option<&'a str> {
    stdout
        .lines()
        .find_map(|l| l.strip_prefix(&format!("{tag}=")))
}

/// The two-step server probe: `transport_accept` (TCP accept, no TLS yet) then
/// `handshake(TSock, Timeout)` (drive the TLS handshake), then echo a payload.
/// The `handshake` arity flexes over `1` (implicit infinity), `2` (timeout), and
/// `3` (options list + timeout) so the differential covers every completion
/// entry point.
const TWOSTEP_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(["server", HsArity, Cert, Key, PortFile]) ->
    _ = ssl:start(),
    {ok, LSock} = ssl:listen(0, [binary, {active, false}, {reuseaddr, true},
                                 {certfile, Cert}, {keyfile, Key}]),
    {ok, {_Addr, Port}} = ssl:sockname(LSock),
    ok = file:write_file(PortFile, integer_to_list(Port)),
    {ok, TSock} = ssl:transport_accept(LSock, 10000),
    HsRet = case HsArity of
                "1" -> ssl:handshake(TSock);
                "2" -> ssl:handshake(TSock, 10000);
                "3" -> ssl:handshake(TSock, [], 10000)
            end,
    {ok, ASock} = HsRet,
    io:format("server_handshake=ok~n", []),
    {ok, Data} = ssl:recv(ASock, 0, 10000),
    ok = ssl:send(ASock, Data),
    timer:sleep(300),
    catch ssl:close(ASock),
    catch ssl:close(LSock),
    io:format("server_done=ok~n", []),
    halt(0);
main(["client", PortS]) ->
    _ = ssl:start(),
    Port = list_to_integer(PortS),
    Conn = ssl:connect("127.0.0.1", Port,
                       [binary, {active, false}, {verify, verify_none},
                        {server_name_indication, "twostep.example"}], 10000),
    case Conn of
        {ok, Sock} ->
            Bin = list_to_binary("dreamvm-two-step-accept-handshake"),
            ok = ssl:send(Sock, Bin),
            Flow = case ssl:recv(Sock, byte_size(Bin), 10000) of
                       {ok, Bin} -> ok;
                       Other -> {bad, Other}
                   end,
            io:format("client_connect=ok~n", []),
            io:format("client_flow=~p~n", [Flow]),
            catch ssl:close(Sock);
        {error, Reason} ->
            io:format("client_connect=error~n", []),
            io:format("client_error=~p~n", [Reason])
    end,
    halt(0).
"#;

fn script() -> TempFile {
    executable_tempfile("ssl-twostep-probe", ".escript", TWOSTEP_PROBE)
}

/// Run the two-step exchange: `server_vm` accepts + completes the handshake with
/// `ssl:handshake/HsArity`, `client_vm` connects and round-trips a payload.
fn run_two_step(
    otp_root: &Path,
    script: &Path,
    cert: &Path,
    key: &Path,
    server_vm: Vm,
    client_vm: Vm,
    hs_arity: &str,
) -> (String, String) {
    let port_file = tempfile("ssl-twostep-port", ".port", "");

    let server = server_vm
        .escript_cmd(otp_root, script)
        .args([
            "server",
            hs_arity,
            &cert.to_string_lossy(),
            &key.to_string_lossy(),
            &port_file.to_string_lossy(),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn server escript");

    let port = read_port_file(&port_file, Duration::from_secs(20))
        .unwrap_or_else(|| panic!("two-step server never published a port"));

    let client = client_vm
        .escript_cmd(otp_root, script)
        .args(["client", &port.to_string()])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn client escript");

    let client_stdout = wait_capture(client, Duration::from_secs(20));
    let server_stdout = wait_capture(server, Duration::from_secs(20));
    (server_stdout, client_stdout)
}

/// For each `ssl:handshake` completion arity (1/2/3): a DREAM two-step server
/// accepts an OTP client and round-trips the payload, the same observable as an
/// OTP two-step server on the same client. Proves `transport_accept` +
/// `handshake` is OTP-faithful after the un-fold.
#[test]
#[ignore = "OTP-oracle subprocesses + cross-impl two-step TLS accept; run via `cargo test -- --ignored`"]
fn transport_accept_then_handshake_flows_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: transport_accept_then_handshake_* requires mise OTP 29.0.1");
        return;
    };
    let (cert, key) = mint_self_signed();
    let script = script();

    for hs_arity in ["1", "2", "3"] {
        // OTP/OTP baseline: the two-step accept works and the payload round-trips.
        let (base_server, base_client) =
            run_two_step(&otp_root, &script, &cert, &key, Vm::Otp, Vm::Otp, hs_arity);
        assert_eq!(
            line(&base_server, "server_handshake"),
            Some("ok"),
            "OTP baseline (handshake/{hs_arity}): server completes the handshake\n{base_server}"
        );
        assert_eq!(
            line(&base_client, "client_flow"),
            Some("ok"),
            "OTP baseline (handshake/{hs_arity}): payload round-trips\n{base_client}"
        );

        // DREAM two-step server against an OTP client.
        let (server, client) = run_two_step(
            &otp_root,
            &script,
            &cert,
            &key,
            Vm::Dream,
            Vm::Otp,
            hs_arity,
        );
        assert_eq!(
            line(&server, "server_handshake"),
            Some("ok"),
            "DREAM server: handshake/{hs_arity} completes the transport_accept socket\n{server}"
        );
        assert_eq!(
            line(&server, "server_done"),
            Some("ok"),
            "DREAM server: the echo completes cleanly\n{server}"
        );
        assert_eq!(
            line(&client, "client_connect"),
            Some("ok"),
            "OTP client completes the handshake against DREAM's two-step server\n{client}"
        );
        assert_eq!(
            line(&client, "client_flow"),
            Some("ok"),
            "payload round-trips through the DREAM two-step connection\n{client}"
        );
    }
}
