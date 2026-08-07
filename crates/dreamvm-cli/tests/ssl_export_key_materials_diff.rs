//! Cross-implementation differential: `ssl:export_key_materials/4` (RFC 5705
//! keying-material exporter, OTP 27+) and its `prf/5` canonical alias.
//!
//! An RFC 5705 exporter is *symmetric*: both ends of a TLS connection, given the
//! same label, context, and length, derive byte-identical keying material from
//! the shared session secrets. So the strongest proof that DREAM's exporter
//! matches OTP's is a cross-implementation handshake -- DREAM on one end, OTP on
//! the other -- where both ends export and the two outputs must be equal to the
//! byte. If DREAM's TLS-1.2 or TLS-1.3 exporter derivation diverged from OTP's,
//! the shared material would differ and the assertion would fail.
//!
//! This exercises the reader-mediated control substrate (Design A): after the
//! `tokio::io::split`, DREAM reaches the live rustls `Connection` again through
//! `resource::tls_socket_control` to run `export_keying_material`. Both roles
//! (DREAM-as-client against OTP-server, and DREAM-as-server against OTP-client)
//! and both TLS versions are covered; the TLS-1.2 path is the one Design B
//! (KeyLog + hand-rolled exporter) could not have served (its `server_random`
//! export gap), so proving TLS-1.2 byte-identity here is load-bearing.
//!
//! `prf/5` (deprecated, canonical `master_secret + [client_random,
//! server_random | Context]` form) delegates to the same exporter; the second
//! test proves DREAM's `prf/5` output equals an OTP peer's `export_key_materials`.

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
        .push(DnType::CommonName, "dreamvm ssl exporter parity probe");
    params
        .subject_alt_names
        .push(SanType::IpAddress("127.0.0.1".parse().expect("valid ip")));
    let cert = params.self_signed(&key).expect("self-sign");
    (
        tempfile("ssl-ekm-cert", ".cert.pem", cert.pem()),
        tempfile("ssl-ekm-key", ".key.pem", key.serialize_pem()),
    )
}

/// Which VM runs one end of the differential connection.
#[derive(Clone, Copy)]
enum Vm {
    Otp,
    Dream,
}

impl Vm {
    /// Build the `escript`-running command for this VM, with the shared script
    /// as its first argument.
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

/// Run a child to completion (or a hard timeout), returning `(stdout, stderr)`.
/// Reader threads drain the pipes so a full buffer never deadlocks; a watchdog
/// kills the child if it overruns.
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

/// Poll `path` until it holds a parseable port, or the deadline passes.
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

fn labelled<'a>(stdout: &'a str, tag: &str) -> Option<&'a str> {
    stdout
        .lines()
        .find_map(|l| l.strip_prefix(&format!("{tag}=")))
}

/// Run one cross-implementation exporter exchange: `server_vm` accepts,
/// `client_vm` connects, both export with the same `(label, context, length)`,
/// and this returns `(server_material_hex, client_material_hex)`.
#[allow(clippy::too_many_arguments)]
fn run_exchange(
    otp_root: &Path,
    script: &Path,
    cert: &Path,
    key: &Path,
    server_vm: Vm,
    client_vm: Vm,
    version: &str,
    label: &str,
    context: &str,
    len: u32,
) -> Exchange {
    let port_file = tempfile("ssl-ekm-port", ".port", "");
    let len_s = len.to_string();

    let server = server_vm
        .escript_cmd(otp_root, script)
        .args([
            "server",
            version,
            &cert.to_string_lossy(),
            &key.to_string_lossy(),
            &port_file.to_string_lossy(),
            label,
            context,
            &len_s,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn server escript");

    let port = read_port_file(&port_file, Duration::from_secs(20))
        .unwrap_or_else(|| panic!("server ({version}) never published a port"));

    let client_out = client_vm
        .escript_cmd(otp_root, script)
        .args(["client", version, &port.to_string(), label, context, &len_s])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn client escript");

    let (client_stdout, client_stderr) = wait_capture(client_out, Duration::from_secs(20));
    let (server_stdout, server_stderr) = wait_capture(server, Duration::from_secs(20));

    let server_ekm = labelled(&server_stdout, "server_EKM")
        .unwrap_or_else(|| {
            panic!(
                "server ({version}) emitted no server_EKM:\n\
                 stdout:\n{server_stdout}\nstderr:\n{server_stderr}"
            )
        })
        .to_owned();
    let client_ekm = labelled(&client_stdout, "client_EKM")
        .unwrap_or_else(|| {
            panic!(
                "client ({version}) emitted no client_EKM:\n\
                 stdout:\n{client_stdout}\nstderr:\n{client_stderr}"
            )
        })
        .to_owned();
    Exchange {
        server_hex: server_ekm,
        client_hex: client_ekm,
        server_shape: labelled(&server_stdout, "server_EKM_shape").map(str::to_owned),
        client_shape: labelled(&client_stdout, "client_EKM_shape").map(str::to_owned),
    }
}

/// The material (as hex) and reported return-shape from each end of one
/// exchange. Shapes are `None` for the `prf` probe, which does not report them.
struct Exchange {
    server_hex: String,
    client_hex: String,
    server_shape: Option<String>,
    client_shape: Option<String>,
}

/// escript usable as either the exporter server or client. Both ends export the
/// same keying material; symmetric RFC 5705 exporters must agree.
const EKM_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(["server", Version, Cert, Key, PortFile, Label, Ctx, LenS]) ->
    _ = ssl:start(),
    Vsn = list_to_atom(Version),
    Len = list_to_integer(LenS),
    {ok, LSock} = ssl:listen(0, [binary, {active, false}, {reuseaddr, true},
                                 {versions, [Vsn]},
                                 {certfile, Cert}, {keyfile, Key}]),
    {ok, {_Addr, Port}} = ssl:sockname(LSock),
    ok = file:write_file(PortFile, integer_to_list(Port)),
    {ok, TSock} = ssl:transport_accept(LSock),
    {ok, ASock} = ssl:handshake(TSock),
    emit("server_EKM", ASock, Label, Ctx, Len),
    timer:sleep(500),
    catch ssl:close(ASock),
    catch ssl:close(LSock),
    halt(0);
main(["client", Version, PortS, Label, Ctx, LenS]) ->
    _ = ssl:start(),
    Vsn = list_to_atom(Version),
    Port = list_to_integer(PortS),
    Len = list_to_integer(LenS),
    {ok, Sock} = ssl:connect("127.0.0.1", Port,
                             [binary, {active, false}, {verify, verify_none},
                              {versions, [Vsn]}], 10000),
    emit("client_EKM", Sock, Label, Ctx, Len),
    timer:sleep(200),
    catch ssl:close(Sock),
    halt(0).

emit(Tag, Sock, Label, CtxArg, Len) ->
    Ctx = case CtxArg of "nocontext" -> no_context; _ -> list_to_binary(CtxArg) end,
    R = ssl:export_key_materials(Sock, [list_to_binary(Label)], [Ctx], [Len]),
    %% OTP returns {ok, [Binary]} on TLS-1.3 and {ok, Binary} (bare) on TLS-1.2;
    %% DREAM matches that version-dependent shape. Report both the material and
    %% the shape so the differential can assert byte- AND shape-parity.
    {Shape, Out} = case R of
              {ok, [Km]} when is_binary(Km) -> {list, bin_to_hex(Km)};
              {ok, Km} when is_binary(Km) -> {bare, bin_to_hex(Km)};
              Other -> {err, lists:flatten(io_lib:format("ERR:~p", [Other]))}
          end,
    io:format("~s=~s~n", [Tag, Out]),
    io:format("~s_shape=~p~n", [Tag, Shape]).

bin_to_hex(Bin) ->
    lists:flatten([io_lib:format("~2.16.0b", [B]) || <<B>> <= Bin]).
"#;

/// escript exercising `prf/5`'s canonical form on the client, `export_key_materials`
/// on the server. OTP's `prf(Socket, master_secret, Label, [client_random,
/// server_random], N)` is equivalent to `export_key_materials(Socket, [Label],
/// [no_context], [N])`, so the two ends must still agree byte-for-byte.
const PRF_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(["server", Version, Cert, Key, PortFile, Label, _Ctx, LenS]) ->
    _ = ssl:start(),
    Vsn = list_to_atom(Version),
    Len = list_to_integer(LenS),
    {ok, LSock} = ssl:listen(0, [binary, {active, false}, {reuseaddr, true},
                                 {versions, [Vsn]},
                                 {certfile, Cert}, {keyfile, Key}]),
    {ok, {_Addr, Port}} = ssl:sockname(LSock),
    ok = file:write_file(PortFile, integer_to_list(Port)),
    {ok, TSock} = ssl:transport_accept(LSock),
    {ok, ASock} = ssl:handshake(TSock),
    R = ssl:export_key_materials(ASock, [list_to_binary(Label)], [no_context], [Len]),
    emit("server_EKM", R),
    timer:sleep(500),
    catch ssl:close(ASock),
    catch ssl:close(LSock),
    halt(0);
main(["client", Version, PortS, Label, _Ctx, LenS]) ->
    _ = ssl:start(),
    Vsn = list_to_atom(Version),
    Port = list_to_integer(PortS),
    Len = list_to_integer(LenS),
    {ok, Sock} = ssl:connect("127.0.0.1", Port,
                             [binary, {active, false}, {verify, verify_none},
                              {versions, [Vsn]}], 10000),
    R = ssl:prf(Sock, master_secret, list_to_binary(Label),
                [client_random, server_random], Len),
    %% prf/5 returns {ok, Bytes}; export_key_materials/4 returns {ok, [Bytes]}.
    emit("client_EKM", case R of {ok, B} -> {ok, [B]}; E -> E end),
    timer:sleep(200),
    catch ssl:close(Sock),
    halt(0).

emit(Tag, R) ->
    Out = case R of
              {ok, [Km]} when is_binary(Km) -> bin_to_hex(Km);
              {ok, Km} when is_binary(Km) -> bin_to_hex(Km);
              Other -> lists:flatten(io_lib:format("ERR:~p", [Other]))
          end,
    io:format("~s=~s~n", [Tag, Out]).

bin_to_hex(Bin) ->
    lists:flatten([io_lib:format("~2.16.0b", [B]) || <<B>> <= Bin]).
"#;

/// `ssl:export_key_materials/4`: DREAM's exporter must derive byte-identical
/// keying material to an OTP peer on the same connection, for BOTH TLS-1.3 and
/// TLS-1.2, in BOTH roles (DREAM client / DREAM server), with and without an
/// RFC 5705 context.
#[test]
#[ignore = "OTP-oracle subprocesses + cross-impl TLS handshake; run via `cargo test -- --ignored`"]
fn export_key_materials_byte_identical_to_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: export_key_materials_byte_identical_to_otp requires mise OTP 29.0.5");
        return;
    };
    let (cert, key) = mint_self_signed();
    let script = executable_tempfile("ssl-ekm-probe", ".escript", EKM_PROBE);

    // (server_vm, client_vm, version, context) matrix. Each row exercises a
    // DREAM end against an OTP peer; both TLS versions and both roles appear, as
    // do the no_context and explicit-context RFC 5705 paths.
    let cases = [
        (Vm::Otp, Vm::Dream, "tlsv1.3", "nocontext"),
        (Vm::Dream, Vm::Otp, "tlsv1.3", "shared-ctx"),
        (Vm::Otp, Vm::Dream, "tlsv1.2", "nocontext"),
        (Vm::Dream, Vm::Otp, "tlsv1.2", "shared-ctx"),
    ];

    for (server_vm, client_vm, version, context) in cases {
        let ex = run_exchange(
            &otp_root,
            &script,
            &cert,
            &key,
            server_vm,
            client_vm,
            version,
            "EXPORTER-dreamvm-test",
            context,
            32,
        );
        assert!(
            !ex.server_hex.starts_with("ERR:") && !ex.client_hex.starts_with("ERR:"),
            "exporter errored ({version}, ctx={context}):\n  server={}\n  client={}",
            ex.server_hex,
            ex.client_hex
        );
        assert_eq!(
            ex.server_hex.len(),
            64,
            "32-byte material must render as 64 hex chars ({version})"
        );
        assert_eq!(
            ex.client_hex, ex.server_hex,
            "export_key_materials diverged across the {version} connection \
             (ctx={context}): the DREAM end derived different keying material \
             than its OTP peer\n  server={}\n  client={}",
            ex.server_hex, ex.client_hex
        );
        // Return-shape parity: TLS-1.3 -> `list`, TLS-1.2 -> `bare`. Both ends
        // (DREAM and OTP) must report the same shape, and it must match the
        // version. This locks the OTP-quirk parity, not just the bytes.
        let expect_shape = if version == "tlsv1.2" { "bare" } else { "list" };
        assert_eq!(
            ex.server_shape.as_deref(),
            Some(expect_shape),
            "server ({version}) export shape"
        );
        assert_eq!(
            ex.client_shape.as_deref(),
            Some(expect_shape),
            "client ({version}) export shape -- DREAM must match OTP's \
             version-dependent {{ok, [Bin]}} vs {{ok, Bin}} return"
        );
    }
}

/// `ssl:prf/5` canonical form: DREAM's `prf/5` output must equal an OTP peer's
/// `export_key_materials/4` on the same connection (the two are documented
/// equivalents), on both TLS-1.3 and TLS-1.2.
#[test]
#[ignore = "OTP-oracle subprocesses + cross-impl TLS handshake; run via `cargo test -- --ignored`"]
fn prf_canonical_matches_otp_exporter() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: prf_canonical_matches_otp_exporter requires mise OTP 29.0.5");
        return;
    };
    let (cert, key) = mint_self_signed();
    let script = executable_tempfile("ssl-prf-probe", ".escript", PRF_PROBE);

    for version in ["tlsv1.3", "tlsv1.2"] {
        // DREAM is the client (running prf/5) against an OTP server (running the
        // exporter). Context is irrelevant to the canonical prf form (no_context).
        let ex = run_exchange(
            &otp_root,
            &script,
            &cert,
            &key,
            Vm::Otp,
            Vm::Dream,
            version,
            "EXPORTER-dreamvm-prf",
            "nocontext",
            48,
        );
        assert!(
            !ex.server_hex.starts_with("ERR:") && !ex.client_hex.starts_with("ERR:"),
            "prf/exporter errored ({version}):\n  server={}\n  client={}",
            ex.server_hex,
            ex.client_hex
        );
        assert_eq!(
            ex.client_hex, ex.server_hex,
            "prf/5 (DREAM client) diverged from export_key_materials (OTP server) \
             on the {version} connection\n  server={}\n  client={}",
            ex.server_hex, ex.client_hex
        );
    }
}
