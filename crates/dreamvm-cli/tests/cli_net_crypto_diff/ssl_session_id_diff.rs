//! Cross-implementation differential: the `session_id` entry of
//! `ssl:connection_information/1,2`.
//!
//! OTP's default is `middlebox_comp_mode = true`
//! (`lib/ssl/src/ssl_session.erl:legacy_session_id/1`), under which
//! `legacy_session_id/0` is `crypto:strong_rand_bytes(32)` and
//! `ssl_gen_statem:connection_info/1` reports that 32-byte value as
//! `{session_id, SessionId}` -- on TLS 1.3 as well, which keeps the legacy id
//! for middlebox compatibility (RFC 8446 appendix D.4).
//!
//! DREAM runs OTP's own `ssl` application bytecode, so the id is the same
//! kind of value OTP reports. The probe compares only its shape
//! (`{present, ByteSize}`), since the bytes are random per connection.

#[allow(unused_imports)]
use crate::support;

use support::{TempFile, executable_tempfile, otp_root, tempfile};

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use rcgen::{CertificateParams, DnType, KeyPair, PKCS_ECDSA_P256_SHA256, SanType};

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

    let server = support::spawn_bounded(server_vm.escript_cmd(otp_root, script).args([
        "server",
        version,
        &cert.to_string_lossy(),
        &key.to_string_lossy(),
        &port_file.to_string_lossy(),
    ]));

    let port = support::wait_for_port_file(&port_file, Duration::from_secs(20))
        .unwrap_or_else(|| panic!("server ({version}) never published a port"));

    let client = support::spawn_bounded(client_vm.escript_cmd(otp_root, script).args([
        "client",
        version,
        &port.to_string(),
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

/// DREAM must report the same `session_id` shape as OTP: a 32-byte binary for
/// both versions. Under TLS 1.3 the value comes from the default
/// `middlebox_comp_mode = true` substitution; under TLS 1.2 the session id is
/// inherent to the protocol handshake.
#[test]
#[ignore = "OTP-oracle subprocesses + cross-impl TLS handshake; run via `cargo test -- --ignored`"]
fn session_id_matches_otp_shape() {
    let Some(otp_root) = otp_root() else {
        eprintln!("skip: session_id_matches_otp_shape requires mise OTP");
        return;
    };
    let (cert, key) = mint_self_signed();
    let script = executable_tempfile("ssl-sid-probe", ".escript", SID_PROBE);

    for version in ["tlsv1.3", "tlsv1.2"] {
        let otp = run_probe(&otp_root, &script, &cert, &key, Vm::Otp, Vm::Otp, version);
        let dream = run_probe(&otp_root, &script, &cert, &key, Vm::Otp, Vm::Dream, version);
        assert_eq!(
            otp.all, "{present,32}",
            "OTP/OTP baseline ({version}): connection_information/1 must carry a \
             32-byte session_id"
        );
        assert_eq!(
            otp.selected, "{present,32}",
            "OTP/OTP baseline ({version}): connection_information/2 with \
             [session_id] must carry the same 32-byte value"
        );
        assert_eq!(dream.all, otp.all, "connection_information/1 ({version})");
        assert_eq!(
            dream.selected, otp.selected,
            "connection_information/2 ({version})"
        );
    }
}
