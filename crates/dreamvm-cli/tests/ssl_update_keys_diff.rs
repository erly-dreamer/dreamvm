//! Cross-implementation differential: `ssl:update_keys/2` (TLS-1.3 explicit key
//! update, OTP 22.3+).
//!
//! `ssl:update_keys(Socket, write | read_write)` drives rustls
//! `refresh_traffic_keys` through the reader-mediated control substrate (Design
//! A): the BIF traps, the read-half owner reaches the live `Connection`, queues
//! the `KeyUpdate`, and flushes it onto the wire. The proof that this works
//! end-to-end is a cross-implementation connection: a DREAM client rekeys, then
//! sends a payload that an OTP server must decrypt with its refreshed keys and
//! echo back byte-for-byte. If the `KeyUpdate` never reached the wire, or the
//! post-rekey send used stale keys, the OTP peer would fail to decrypt and the
//! round-trip would break.
//!
//! Both `write` (update our send keys) and `read_write` (also request the peer
//! to rotate) are exercised; the Erlang-observable result is `ok` and data keeps
//! flowing for both. TLS-1.2 is covered too: neither DREAM nor OTP supports a
//! KeyUpdate before TLS-1.3, so both must return `{error, not_supported}` and
//! leave the connection usable.

mod support;

use support::{TempFile, executable_tempfile, tempfile};

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use rcgen::{CertificateParams, DnType, KeyPair, PKCS_ECDSA_P256_SHA256, SanType};

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.5");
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
    let mut params = CertificateParams::new(vec!["localhost".to_owned()]).expect("params");
    params
        .distinguished_name
        .push(DnType::CommonName, "dreamvm ssl update_keys parity probe");
    params
        .subject_alt_names
        .push(SanType::IpAddress("127.0.0.1".parse().expect("valid ip")));
    let cert = params.self_signed(&key).expect("self-sign");
    (
        tempfile("ssl-uk-cert", ".cert.pem", cert.pem()),
        tempfile("ssl-uk-key", ".key.pem", key.serialize_pem()),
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

const PAYLOAD: &str = "dreamvm-post-rekey-roundtrip-payload";

/// Result of one rekey exchange: the client's `update_keys` return and whether
/// the post-rekey payload round-tripped through the echo server.
struct Rekey {
    update: String,
    flow: String,
}

#[allow(clippy::too_many_arguments)]
fn run_rekey(
    otp_root: &Path,
    script: &Path,
    cert: &Path,
    key: &Path,
    server_vm: Vm,
    client_vm: Vm,
    version: &str,
    ty: &str,
) -> Rekey {
    let port_file = tempfile("ssl-uk-port", ".port", "");
    let len_s = PAYLOAD.len().to_string();

    let server = server_vm
        .escript_cmd(otp_root, script)
        .args([
            "server",
            version,
            &cert.to_string_lossy(),
            &key.to_string_lossy(),
            &port_file.to_string_lossy(),
            &len_s,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn server escript");

    let port = read_port_file(&port_file, Duration::from_secs(20))
        .unwrap_or_else(|| panic!("server ({version}) never published a port"));

    let client = client_vm
        .escript_cmd(otp_root, script)
        .args(["client", version, &port.to_string(), ty, PAYLOAD])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn client escript");

    let (client_stdout, client_stderr) = wait_capture(client, Duration::from_secs(20));
    let (_server_stdout, _server_stderr) = wait_capture(server, Duration::from_secs(20));

    let update = line(&client_stdout, "update")
        .unwrap_or_else(|| {
            panic!("client ({version},{ty}) emitted no update line:\nstdout:\n{client_stdout}\nstderr:\n{client_stderr}")
        })
        .to_owned();
    let flow = line(&client_stdout, "flow")
        .unwrap_or_else(|| {
            panic!("client ({version},{ty}) emitted no flow line:\nstdout:\n{client_stdout}\nstderr:\n{client_stderr}")
        })
        .to_owned();
    Rekey { update, flow }
}

/// echo server + rekeying client. The server accepts, reads exactly `N` bytes,
/// echoes them, and closes. The client connects, calls `update_keys(Type)`,
/// then sends the payload and asserts the echo round-trips through the
/// (possibly rekeyed) connection.
const UK_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(["server", Version, Cert, Key, PortFile, NS]) ->
    _ = ssl:start(),
    Vsn = list_to_atom(Version),
    N = list_to_integer(NS),
    {ok, LSock} = ssl:listen(0, [binary, {active, false}, {reuseaddr, true},
                                 {versions, [Vsn]},
                                 {certfile, Cert}, {keyfile, Key}]),
    {ok, {_Addr, Port}} = ssl:sockname(LSock),
    ok = file:write_file(PortFile, integer_to_list(Port)),
    {ok, TSock} = ssl:transport_accept(LSock),
    {ok, ASock} = ssl:handshake(TSock),
    case ssl:recv(ASock, N, 10000) of
        {ok, Data} -> catch ssl:send(ASock, Data);
        _ -> ok
    end,
    timer:sleep(300),
    catch ssl:close(ASock),
    catch ssl:close(LSock),
    halt(0);
main(["client", Version, PortS, Type, Payload]) ->
    _ = ssl:start(),
    Vsn = list_to_atom(Version),
    Port = list_to_integer(PortS),
    {ok, Sock} = ssl:connect("127.0.0.1", Port,
                             [binary, {active, false}, {verify, verify_none},
                              {versions, [Vsn]}], 10000),
    U = ssl:update_keys(Sock, list_to_atom(Type)),
    Bin = list_to_binary(Payload),
    Flow = case ssl:send(Sock, Bin) of
               ok ->
                   case ssl:recv(Sock, byte_size(Bin), 10000) of
                       {ok, Bin} -> ok;
                       Other -> {bad, Other}
                   end;
               SendErr -> {send_failed, SendErr}
           end,
    io:format("update=~p~n", [U]),
    io:format("flow=~p~n", [Flow]),
    timer:sleep(200),
    catch ssl:close(Sock),
    halt(0).
"#;

fn script() -> TempFile {
    executable_tempfile("ssl-uk-probe", ".escript", UK_PROBE)
}

/// A DREAM client's `ssl:update_keys(Socket, write | read_write)` on a TLS-1.3
/// connection to an OTP server must return `ok` and leave data flowing: the
/// post-rekey payload must round-trip through the OTP peer, proving the
/// `KeyUpdate` reached the wire and the refreshed send keys interoperate.
#[test]
#[ignore = "OTP-oracle subprocesses + cross-impl TLS handshake; run via `cargo test -- --ignored`"]
fn update_keys_tls13_rekeys_and_data_flows() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: update_keys_tls13_rekeys_and_data_flows requires mise OTP 29.0.5");
        return;
    };
    let (cert, key) = mint_self_signed();
    let script = script();

    // Sanity baseline: OTP client -> OTP server must be ok/ok, confirming the
    // echo-rekey escript logic itself before comparing the DREAM end.
    for ty in ["write", "read_write"] {
        let base = run_rekey(
            &otp_root,
            &script,
            &cert,
            &key,
            Vm::Otp,
            Vm::Otp,
            "tlsv1.3",
            ty,
        );
        assert_eq!(base.update, "ok", "OTP/OTP baseline update ({ty})");
        assert_eq!(base.flow, "ok", "OTP/OTP baseline flow ({ty})");
    }

    // The real proof: DREAM client rekeys against an OTP server.
    for ty in ["write", "read_write"] {
        let rk = run_rekey(
            &otp_root,
            &script,
            &cert,
            &key,
            Vm::Otp,
            Vm::Dream,
            "tlsv1.3",
            ty,
        );
        assert_eq!(
            rk.update, "ok",
            "DREAM ssl:update_keys(Socket, {ty}) on TLS-1.3 must return ok"
        );
        assert_eq!(
            rk.flow, "ok",
            "data must keep flowing after a DREAM ssl:update_keys(Socket, {ty}); \
             the KeyUpdate must reach the OTP peer and the post-rekey send must \
             decrypt on the peer"
        );
    }
}

/// `ssl:update_keys/2` before TLS-1.3 has no KeyUpdate message. This is a
/// DELIBERATE, DOCUMENTED deviation from OTP, justified by DREAM's resilience
/// discipline (a clean typed error beats crashing the caller):
///
/// - **OTP 29.0.5** does not version-guard `update_keys/2` (its docs call it a
///   "TLS-1.3 Only API" but the code matches `connection_cb = tls_gen_connection`,
///   which TLS-1.2 also uses). On a TLS-1.2 socket it forwards
///   `{key_update, update_not_requested}` to `tls_sender`, which rejects it and
///   **exits the calling process** (`gen_statem:call` crash). Worth an upstream
///   report.
/// - **DREAM** returns a clean `{error, not_supported}` (rustls
///   `refresh_traffic_keys` refuses a pre-1.3 KeyUpdate) and leaves the
///   connection fully usable -- the post-"rekey" payload still round-trips.
///
/// The test asserts DREAM's graceful contract, and documents (does not require)
/// OTP's crash.
#[test]
#[ignore = "OTP-oracle subprocesses + cross-impl TLS handshake; run via `cargo test -- --ignored`"]
fn update_keys_tls12_dream_declines_gracefully_where_otp_crashes() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: update_keys_tls12_dream_declines_gracefully_where_otp_crashes requires mise OTP 29.0.5"
        );
        return;
    };
    let (cert, key) = mint_self_signed();
    let script = script();

    // DREAM client (calls update_keys) against an OTP echo server. DREAM must
    // decline the pre-1.3 KeyUpdate with a typed error -- never crash -- and the
    // connection must stay usable.
    let dream = run_rekey(
        &otp_root,
        &script,
        &cert,
        &key,
        Vm::Otp,
        Vm::Dream,
        "tlsv1.2",
        "write",
    );
    assert!(
        dream.update.contains("not_supported"),
        "DREAM ssl:update_keys on TLS-1.2 must return a typed {{error, not_supported}}, \
         not crash the caller\n  update={}",
        dream.update
    );
    assert_eq!(
        dream.flow, "ok",
        "the TLS-1.2 connection must stay usable after DREAM declines update_keys"
    );
}
