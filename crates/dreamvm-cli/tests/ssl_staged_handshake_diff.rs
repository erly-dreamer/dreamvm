//! Differential: server-side staged TLS handshake -- `ssl:handshake(TSock,
//! [{handshake, hello}])` pauses at the ClientHello, `ssl:handshake_continue/2,3`
//! resumes, `ssl:handshake_cancel/1` aborts with a fatal `USER_CANCELED` alert.
//!
//! OTP contract, ground-truthed against 29.0.1 (`ssl_api_SUITE.erl:1108-1120` +
//! probes): on a `transport_accept` socket, `ssl:handshake(TSock, [{handshake,
//! hello}])` returns the 2-tuple `{ok, Ext}` (the OTP spec's `{ok, Sock, Ext}`
//! is a doc bug for this path) and the SAME socket handle is continued.
//!
//! `Ext` is OTP's internal extension-record map, which rustls's `ClientHello`
//! view cannot reproduce byte-for-byte (a documented bounded partial: DREAM
//! provides the load-bearing `sni => {sni, Host}` and `alpn`, omits the rest).
//! So this differential asserts the OBSERVABLE OUTCOME, not `Ext` byte-equality:
//! the server reads the SNI it was sent, the continued handshake completes, and
//! a payload round-trips byte-correct; cancel makes the client's connect fail.
//! DREAM's staged server must behave like OTP's on the same client.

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
    let mut params = CertificateParams::new(vec!["staged.example".to_owned()]).expect("params");
    params
        .distinguished_name
        .push(DnType::CommonName, "dreamvm staged handshake probe");
    // `new(vec!["staged.example"])` already registers the DNS SAN; add the IP SAN.
    params
        .subject_alt_names
        .push(SanType::IpAddress("127.0.0.1".parse().expect("valid ip")));
    let cert = params.self_signed(&key).expect("self-sign");
    (
        tempfile("ssl-staged-cert", ".cert.pem", cert.pem()),
        tempfile("ssl-staged-key", ".key.pem", key.serialize_pem()),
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

fn wait_capture(mut child: Child, timeout: Duration) -> (String, String) {
    let mut out = child.stdout.take().expect("piped stdout");
    let mut err = child.stderr.take().expect("piped stderr");
    let oh = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        s
    });
    let eh = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err.read_to_string(&mut s);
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
    (oh.join().unwrap_or_default(), eh.join().unwrap_or_default())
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

const SNI: &str = "staged.example";

/// One staged exchange: the DREAM/OTP `server_vm` runs the staged accept
/// (pause -> read SNI -> continue), the `client_vm` connects with SNI + a
/// payload round-trip. Returns the server's reported lines and the client's.
#[allow(clippy::too_many_arguments)]
fn run_staged(
    otp_root: &Path,
    script: &Path,
    cert: &Path,
    key: &Path,
    server_vm: Vm,
    client_vm: Vm,
    mode: &str, // "continue" | "cancel"
) -> (String, String) {
    let port_file = tempfile("ssl-staged-port", ".port", "");

    let server = server_vm
        .escript_cmd(otp_root, script)
        .args([
            "server",
            mode,
            &cert.to_string_lossy(),
            &key.to_string_lossy(),
            &port_file.to_string_lossy(),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn server escript");

    let port = read_port_file(&port_file, Duration::from_secs(20))
        .unwrap_or_else(|| panic!("staged server never published a port"));

    let client = client_vm
        .escript_cmd(otp_root, script)
        .args(["client", &port.to_string()])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn client escript");

    let (client_stdout, _ce) = wait_capture(client, Duration::from_secs(20));
    let (server_stdout, _se) = wait_capture(server, Duration::from_secs(20));
    (server_stdout, client_stdout)
}

/// Staged-handshake probe. `server continue` pauses at hello, prints the SNI it
/// read from `Ext`, continues, and echoes a payload. `server cancel` pauses then
/// cancels. `client` connects with SNI and round-trips the payload.
const STAGED_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(["server", Mode, Cert, Key, PortFile]) ->
    _ = ssl:start(),
    {ok, LSock} = ssl:listen(0, [binary, {active, false}, {reuseaddr, true},
                                 {certfile, Cert}, {keyfile, Key}]),
    {ok, {_Addr, Port}} = ssl:sockname(LSock),
    ok = file:write_file(PortFile, integer_to_list(Port)),
    {ok, TSock} = ssl:transport_accept(LSock, 10000),
    %% Staged pause at the ClientHello. OTP returns the 2-tuple {ok, Ext}.
    HsRet = ssl:handshake(TSock, [{handshake, hello}], 10000),
    {ok, Ext} = HsRet,
    Sni = case maps:get(sni, Ext, undefined) of
              {sni, Host} -> Host;
              undefined -> undefined;
              Other -> Other
          end,
    io:format("server_sni=~s~n", [case Sni of undefined -> "undefined"; _ -> Sni end]),
    case Mode of
        "continue" ->
            {ok, ASock} = ssl:handshake_continue(TSock, [], 10000),
            io:format("server_continue=ok~n", []),
            {ok, Data} = ssl:recv(ASock, 0, 10000),
            ok = ssl:send(ASock, Data),
            timer:sleep(300),
            catch ssl:close(ASock);
        "cancel" ->
            R = ssl:handshake_cancel(TSock),
            io:format("server_cancel=~p~n", [R]),
            timer:sleep(300)
    end,
    catch ssl:close(LSock),
    halt(0);
main(["client", PortS]) ->
    _ = ssl:start(),
    Port = list_to_integer(PortS),
    Conn = ssl:connect("127.0.0.1", Port,
                       [binary, {active, false}, {verify, verify_none},
                        {server_name_indication, "staged.example"}], 10000),
    case Conn of
        {ok, Sock} ->
            Bin = list_to_binary("dreamvm-staged-handshake-payload"),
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
    executable_tempfile("ssl-staged-probe", ".escript", STAGED_PROBE)
}

/// Server-side `{handshake, hello}` -> read SNI -> `handshake_continue` -> data
/// flows. DREAM's staged server must observe the same outcome as OTP's: the SNI
/// the client sent is read from `Ext`, the continued handshake completes, and
/// the payload round-trips.
#[test]
#[ignore = "OTP-oracle subprocesses + cross-impl staged TLS handshake; run via `cargo test -- --ignored`"]
fn staged_handshake_continue_reads_sni_and_flows_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: staged_handshake_continue_* requires mise OTP 29.0.1");
        return;
    };
    let (cert, key) = mint_self_signed();
    let script = script();

    // OTP/OTP baseline confirms the probe's staged flow itself.
    let (base_server, base_client) = run_staged(
        &otp_root,
        &script,
        &cert,
        &key,
        Vm::Otp,
        Vm::Otp,
        "continue",
    );
    assert_eq!(
        line(&base_server, "server_sni"),
        Some(SNI),
        "OTP baseline: server must read the SNI from Ext\n{base_server}"
    );
    assert_eq!(
        line(&base_client, "client_flow"),
        Some("ok"),
        "OTP baseline: payload round-trips\n{base_client}"
    );

    // DREAM server (staged) against an OTP client.
    let (server, client) = run_staged(
        &otp_root,
        &script,
        &cert,
        &key,
        Vm::Dream,
        Vm::Otp,
        "continue",
    );
    assert_eq!(
        line(&server, "server_sni"),
        Some(SNI),
        "DREAM staged server must read {SNI} from Ext (the load-bearing field)\n{server}"
    );
    assert_eq!(
        line(&server, "server_continue"),
        Some("ok"),
        "DREAM handshake_continue must complete\n{server}"
    );
    assert_eq!(
        line(&client, "client_connect"),
        Some("ok"),
        "OTP client must complete the handshake against DREAM's staged server\n{client}"
    );
    assert_eq!(
        line(&client, "client_flow"),
        Some("ok"),
        "payload must round-trip through the DREAM-continued connection\n{client}"
    );
}

/// `ssl:handshake_cancel/1` after a staged pause aborts with a fatal
/// `USER_CANCELED` alert: the peer's connect fails. DREAM's staged server must
/// make the OTP client's connect fail, the same observable as OTP's.
#[test]
#[ignore = "OTP-oracle subprocesses + cross-impl staged TLS handshake; run via `cargo test -- --ignored`"]
fn staged_handshake_cancel_fails_peer_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: staged_handshake_cancel_* requires mise OTP 29.0.1");
        return;
    };
    let (cert, key) = mint_self_signed();
    let script = script();

    // OTP baseline: a cancel makes the client connect fail.
    let (_bs, base_client) =
        run_staged(&otp_root, &script, &cert, &key, Vm::Otp, Vm::Otp, "cancel");
    assert_eq!(
        line(&base_client, "client_connect"),
        Some("error"),
        "OTP baseline: handshake_cancel must fail the client's connect\n{base_client}"
    );

    // DREAM server cancels after the staged pause -> OTP client connect fails.
    let (_server, client) = run_staged(
        &otp_root,
        &script,
        &cert,
        &key,
        Vm::Dream,
        Vm::Otp,
        "cancel",
    );
    assert_eq!(
        line(&client, "client_connect"),
        Some("error"),
        "DREAM handshake_cancel must fail the OTP client's connect (USER_CANCELED)\n{client}"
    );
}
