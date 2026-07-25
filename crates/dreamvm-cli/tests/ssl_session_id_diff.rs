//! Cross-implementation differential: the `session_id` entry of
//! `ssl:connection_information/1,2`.
//!
//! OTP's default is `middlebox_comp_mode = true`
//! (`lib/ssl/src/ssl_session.erl:legacy_session_id/1`), under which
//! `legacy_session_id/0` is `crypto:strong_rand_bytes(32)` and
//! `ssl_gen_statem:connection_info/1` reports that 32-byte value as
//! `{session_id, SessionId}` -- on TLS 1.3 as well, which keeps the legacy id
//! for middlebox compatibility (RFC 8446 appendix D.4). Only
//! `middlebox_comp_mode => false` produces an empty id.
//!
//! rustls 0.23 keeps the negotiated legacy session id in private handshake
//! state and exposes no public accessor, so DREAM cannot report the real value.
//! The one thing DREAM must NOT do is answer `<<>>`: a zero-length binary is a
//! fabricated value dressed as a real one, and a caller comparing session ids
//! across connections would see every DREAM connection as identical to every
//! other. DREAM therefore omits the key entirely -- the same shape `peer_cert`
//! already uses -- so `connection_information(S, [session_id])` returns
//! `{ok, []}` and the `/1` list simply has no `session_id` tuple.
//!
//! This test pins both halves: the OTP oracle must produce 32 bytes (proving
//! the probe really does reach a middlebox-compat handshake), and DREAM must
//! report the key as absent rather than present-and-empty.

mod support;

use support::{TempFile, executable_tempfile, otp_root, tempfile};

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use rcgen::{CertificateParams, DnType, KeyPair, PKCS_ECDSA_P256_SHA256, SanType};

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
        .push(DnType::CommonName, "dreamvm ssl session_id parity probe");
    params
        .subject_alt_names
        .push(SanType::IpAddress("127.0.0.1".parse().expect("valid ip")));
    let cert = params.self_signed(&key).expect("self-sign");
    (
        tempfile("ssl-sid-cert", ".cert.pem", cert.pem()),
        tempfile("ssl-sid-key", ".key.pem", key.serialize_pem()),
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
                let mut c = Command::new(otp_root.join("bin").join("escript"));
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
        .find_map(|l| l.strip_prefix(&format!("{tag}|")))
}

/// How the client's VM reported `session_id`, via both the full `/1` list and
/// an explicit `/2` key request.
struct SessionId {
    all: String,
    selected: String,
}

/// The probe reports `{present, ByteSize}` or `absent` rather than the id bytes
/// themselves -- the value is random per connection, so only its shape can be
/// compared across implementations.
const SID_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(["server", Version, Cert, Key, PortFile]) ->
    _ = ssl:start(),
    Vsn = list_to_atom(Version),
    {ok, LSock} = ssl:listen(0, [binary, {active, false}, {reuseaddr, true},
                                 {versions, [Vsn]},
                                 {certfile, Cert}, {keyfile, Key}]),
    {ok, {_Addr, Port}} = ssl:sockname(LSock),
    ok = file:write_file(PortFile, integer_to_list(Port)),
    {ok, TSock} = ssl:transport_accept(LSock),
    {ok, ASock} = ssl:handshake(TSock),
    timer:sleep(500),
    shut(ASock),
    shut(LSock),
    halt(0);
main(["client", Version, PortS]) ->
    _ = ssl:start(),
    Vsn = list_to_atom(Version),
    Port = list_to_integer(PortS),
    {ok, Sock} = ssl:connect("127.0.0.1", Port,
                             [binary, {active, false}, {verify, verify_none},
                              {versions, [Vsn]}], 10000),
    {ok, Info} = ssl:connection_information(Sock),
    io:format("all|~p~n", [shape(lists:keyfind(session_id, 1, Info))]),
    Selected = case ssl:connection_information(Sock, [session_id]) of
                   {ok, [Entry]} -> shape(Entry);
                   {ok, []} -> absent;
                   Other -> {odd, Other}
               end,
    io:format("sel|~p~n", [Selected]),
    shut(Sock),
    halt(0).

shut(Sock) ->
    try ssl:close(Sock) of _ -> ok catch _:_ -> ok end.

shape(false) -> absent;
shape({session_id, S}) when is_binary(S) -> {present, byte_size(S)};
shape(Other) -> {odd, Other}.
"#;

fn run_probe(
    otp_root: &Path,
    script: &Path,
    cert: &Path,
    key: &Path,
    server_vm: Vm,
    client_vm: Vm,
    version: &str,
) -> SessionId {
    let port_file = tempfile("ssl-sid-port", ".port", "");

    let server = server_vm
        .escript_cmd(otp_root, script)
        .args([
            "server",
            version,
            &cert.to_string_lossy(),
            &key.to_string_lossy(),
            &port_file.to_string_lossy(),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn server escript");

    let port = read_port_file(&port_file, Duration::from_secs(20))
        .unwrap_or_else(|| panic!("server ({version}) never published a port"));

    let client = client_vm
        .escript_cmd(otp_root, script)
        .args(["client", version, &port.to_string()])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn client escript");

    let (client_stdout, client_stderr) = wait_capture(client, Duration::from_secs(20));
    let (_server_stdout, _server_stderr) = wait_capture(server, Duration::from_secs(20));

    let grab = |tag: &str| {
        line(&client_stdout, tag)
            .unwrap_or_else(|| {
                panic!(
                    "client ({version}) emitted no {tag} line:\nstdout:\n{client_stdout}\nstderr:\n{client_stderr}"
                )
            })
            .to_owned()
    };
    SessionId {
        all: grab("all"),
        selected: grab("sel"),
    }
}

/// DREAM must never report a zero-length `session_id`. OTP (default
/// `middlebox_comp_mode = true`) answers a 32-byte binary on both TLS 1.3 and
/// TLS 1.2; DREAM cannot read the real id out of rustls, so it must omit the
/// key rather than fabricate `<<>>`.
#[test]
#[ignore = "OTP-oracle subprocesses + cross-impl TLS handshake; run via `cargo test -- --ignored`"]
fn session_id_is_omitted_by_dream_never_reported_as_an_empty_binary() {
    let Some(otp_root) = otp_root() else {
        eprintln!(
            "skip: session_id_is_omitted_by_dream_never_reported_as_an_empty_binary requires mise OTP"
        );
        return;
    };
    let (cert, key) = mint_self_signed();
    let script = executable_tempfile("ssl-sid-probe", ".escript", SID_PROBE);

    for version in ["tlsv1.3", "tlsv1.2"] {
        // Oracle: an OTP client against an OTP server must see 32 bytes. This
        // proves the probe reaches a real middlebox-compat handshake, so a
        // DREAM `absent` below is DREAM's choice and not an artefact of the
        // probe never negotiating a session id at all.
        let base = run_probe(&otp_root, &script, &cert, &key, Vm::Otp, Vm::Otp, version);
        assert_eq!(
            base.all, "{present,32}",
            "OTP/OTP baseline ({version}): connection_information/1 must carry a \
             32-byte session_id under the default middlebox_comp_mode=true"
        );
        assert_eq!(
            base.selected, "{present,32}",
            "OTP/OTP baseline ({version}): connection_information/2 with \
             [session_id] must carry the same 32-byte value"
        );

        // The real assertion: a DREAM client against an OTP server.
        let dream = run_probe(&otp_root, &script, &cert, &key, Vm::Otp, Vm::Dream, version);
        for (label, got) in [
            ("connection_information/1", &dream.all),
            ("connection_information/2", &dream.selected),
        ] {
            assert_ne!(
                got, "{present,0}",
                "DREAM {label} ({version}) reported a zero-length session_id. \
                 An empty binary is a fabricated value: OTP answers 32 random \
                 bytes here, so a caller comparing session ids would see every \
                 DREAM connection as identical."
            );
            assert_eq!(
                got, "absent",
                "DREAM {label} ({version}) must omit session_id entirely \
                 (rustls exposes no accessor for the negotiated legacy session \
                 id), the same shape peer_cert already uses"
            );
        }
    }
}
