//! Cross-implementation differential: `ssl:update_keys/2` (TLS-1.3 explicit key
//! update, OTP 22.3+).
//!
//! DREAM runs OTP's own `ssl` application, so `ssl:update_keys(Socket, write |
//! read_write)` on a DREAM client is exercised against OTP's TLS stack. What
//! this probe pins is what it can observe: the call returns `ok` on both
//! engines, and a payload sent afterwards still round-trips byte-for-byte
//! through an OTP echo server. It does not distinguish a rekeyed connection
//! from an ordinary echo over the original keys; proving the `KeyUpdate`
//! reached the wire needs wire-level capture, which this transcript-level
//! differential does not do.
//!
//! Both `write` (update our send keys) and `read_write` (also request the peer
//! to rotate) are exercised. TLS-1.2 is covered too: OTP does not guard the
//! call by version, so `update_keys` there crashes the calling process, and
//! DREAM must crash it the same way.

#[allow(unused_imports)]
use crate::support;

use support::{TempFile, executable_tempfile, tempfile};

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use rcgen::{CertificateParams, DnType, KeyPair, PKCS_ECDSA_P256_SHA256, SanType};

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
                let mut c = Command::new(support::tool_bin(otp_root, "escript"));
                c.arg(script);
                c
            }
            Vm::Dream => {
                let mut c = Command::new(support::dream_bin());
                c.arg("escript")
                    .arg(script)
                    .env("DREAMVM_OTP_ROOT", otp_root)
                    .env("RUST_LOG", "off");
                c
            }
        }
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

/// One exchange; returns the client's stdout and stderr untouched.
#[allow(clippy::too_many_arguments)]
fn run_exchange(
    otp_root: &Path,
    script: &Path,
    cert: &Path,
    key: &Path,
    server_vm: Vm,
    client_vm: Vm,
    version: &str,
    ty: &str,
) -> (String, String) {
    let port_file = tempfile("ssl-uk-port", ".port", "");
    let len_s = PAYLOAD.len().to_string();

    let server = support::spawn_bounded(server_vm.escript_cmd(otp_root, script).args([
        "server",
        version,
        &cert.to_string_lossy(),
        &key.to_string_lossy(),
        &port_file.to_string_lossy(),
        &len_s,
    ]));

    let port = match support::wait_for_port_file(&port_file, Duration::from_secs(20)) {
        Some(port) => port,
        None => {
            let run = server.wait(Duration::from_secs(20));
            panic!(
                "server ({version}) never published a port\n\
                 code={:?} timed_out={} elapsed={:?}\n\
                 stdout:\n{}\nstderr:\n{}",
                run.status.code(),
                run.timed_out,
                run.elapsed,
                run.stdout,
                run.stderr
            );
        }
    };

    let client = support::spawn_bounded(client_vm.escript_cmd(otp_root, script).args([
        "client",
        version,
        &port.to_string(),
        ty,
        PAYLOAD,
    ]));

    let support::Run {
        stdout: client_stdout,
        stderr: client_stderr,
        ..
    } = client.wait(Duration::from_secs(20));
    let support::Run {
        stdout: _server_stdout,
        stderr: _server_stderr,
        ..
    } = server.wait(Duration::from_secs(20));
    (client_stdout, client_stderr)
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
    let (client_stdout, client_stderr) = run_exchange(
        otp_root, script, cert, key, server_vm, client_vm, version, ty,
    );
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
/// payload sent afterwards must round-trip through the OTP peer.
#[test]
#[ignore = "OTP-oracle subprocesses + cross-impl TLS handshake; run via `cargo test -- --ignored`"]
fn update_keys_tls13_returns_ok_and_data_flows() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: update_keys_tls13_returns_ok_and_data_flows requires mise-pinned OTP");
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

    // The differential: DREAM client against an OTP server.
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
            "data must keep flowing after a DREAM ssl:update_keys(Socket, {ty}) \
             returns ok; the payload sent afterwards must round-trip through the \
             OTP peer"
        );
    }
}

/// `ssl:update_keys/2` before TLS-1.3 has no KeyUpdate message.
///
/// The pinned OTP does not version-guard the call (its docs call it a "TLS-1.3 Only
/// API", but the code matches `connection_cb = tls_gen_connection`, which
/// TLS-1.2 also uses). On a TLS-1.2 socket it forwards
/// `{key_update, update_not_requested}` to `tls_sender`, which rejects it and
/// exits the calling process. DREAM runs the same `ssl` code, so the caller
/// must crash the same way: no `update` line, and the same `tls_sender`
/// termination report. (Known upstream OTP 29 TLS 1.2 KeyUpdate crash.)
#[test]
#[ignore = "OTP-oracle subprocesses + cross-impl TLS handshake; run via `cargo test -- --ignored`"]
fn update_keys_tls12_crashes_the_caller_like_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: update_keys_tls12_crashes_the_caller_like_otp requires the pinned OTP");
        return;
    };
    let (cert, key) = mint_self_signed();
    let script = script();
    const REJECTED_EVENT: &str = "{post_handshake_data,{key_update,update_not_requested}}";

    for (label, client_vm) in [("OTP", Vm::Otp), ("DREAM", Vm::Dream)] {
        let (stdout, stderr) = run_exchange(
            &otp_root,
            &script,
            &cert,
            &key,
            Vm::Otp,
            client_vm,
            "tlsv1.2",
            "write",
        );
        assert!(
            line(&stdout, "update").is_none(),
            "{label} ssl:update_keys on TLS-1.2 must crash the caller before it can report a \
             result\nstdout:\n{stdout}"
        );
        assert!(
            stderr.contains(REJECTED_EVENT),
            "{label} must terminate tls_sender on the rejected KeyUpdate request \
             ({REJECTED_EVENT})\nstderr:\n{stderr}"
        );
    }
}
