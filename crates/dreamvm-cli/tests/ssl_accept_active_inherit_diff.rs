//! Differential: an `ssl:transport_accept` + `ssl:handshake` socket inherits its
//! listener's `{active, _}` mode the way OTP's `ssl` does (task #49, the ssl
//! mirror of the gen_tcp accept-active inheritance fix #43).
//!
//! OTP's `ssl` keeps the listen socket's *emulated options*
//! (`[mode, packet, active, header, packet_size]`) in an option tracker
//! (`tls_socket:inherit_tracker/3`, `lib/ssl/src/tls_socket.erl:299`). Each
//! `tls_socket:accept/3` reads them back (`get_emulated_opts(Tracker)`,
//! `tls_socket.erl:123`) and starts the accepted connection with them, so a
//! socket accepted from a listener opened `{active, true}` -- or with NO
//! `{active, _}` at all, since `default_inet_values(tls_socket_tcp)` seeds
//! `{active, true}` (`tls_socket.erl:293`) -- delivers `{ssl, S, Data}` to the
//! accepting process WITHOUT a post-accept `setopts`. DREAM inherited only the
//! payload `{mode, _}`; the accepted socket defaulted passive, so the
//! `receive {ssl, S, _}` never fired.
//!
//! Each probe listens (with the given `active` clause), a spawned client
//! connects `{active, false}` and sends 5 x 10 bytes, and the server
//! `transport_accept`s, `handshake/1`s (NO options), and folds the bytes it
//! receives via active-mode messages. A 3 s guard turns a regression's hang into
//! a deterministic `{ok, 0}`.

use std::path::{Path, PathBuf};
use std::process::Command;

use rcgen::{CertificateParams, DnType, KeyPair, PKCS_ECDSA_P256_SHA256, SanType};

/// The `mise`-pinned OTP install root. `None` when not installed (CI without
/// `mise install` skips rather than fails).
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

/// A self-signed `localhost` / `127.0.0.1` leaf cert + key written to PEM files
/// in `dir`, returned as `(cert_path, key_path)`. The client connects
/// `{verify, verify_none}`, so a self-signed leaf is enough.
fn mint_self_signed(dir: &Path) -> (PathBuf, PathBuf) {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("leaf key");
    let mut params = CertificateParams::new(vec!["localhost".to_owned()]).expect("params");
    params.distinguished_name.push(
        DnType::CommonName,
        "dreamvm ssl accept-active inherit probe",
    );
    params
        .subject_alt_names
        .push(SanType::IpAddress("127.0.0.1".parse().expect("valid ip")));
    let cert = params.self_signed(&key).expect("self-sign");

    let cert_path = dir.join("ssl_accept_active.cert.pem");
    let key_path = dir.join("ssl_accept_active.key.pem");
    std::fs::write(&cert_path, cert.pem()).expect("write cert pem");
    std::fs::write(&key_path, key.serialize_pem()).expect("write key pem");
    (cert_path, key_path)
}

/// An escript whose server opens a listener with the given `active_clause`
/// (e.g. `", {active, true}"` or `""`), `transport_accept`s, `handshake/1`s with
/// NO options, and folds the bytes delivered via `{ssl, S, Data}` messages. It
/// prints `ssl_accept_active={ok, N}` (N bytes received) or `{ok, 0}` on a hang.
fn accept_active_probe(active_clause: &str) -> String {
    format!(
        "#!/usr/bin/env escript\n\
         %%! -noshell\n\
         main([Cert, Key]) ->\n\
         \x20   _ = ssl:start(),\n\
         \x20   Parent = self(),\n\
         \x20   Expected = 50,\n\
         \x20   {{ok, LSock}} = ssl:listen(0, [binary{active_clause}, {{reuseaddr, true}},\n\
         \x20                                {{certfile, Cert}}, {{keyfile, Key}}]),\n\
         \x20   {{ok, {{_Addr, Port}}}} = ssl:sockname(LSock),\n\
         \x20   Server = spawn_link(fun() -> server(Parent, LSock, Expected) end),\n\
         \x20   _Client = spawn_link(fun() -> client(Port) end),\n\
         \x20   R = receive\n\
         \x20           {{Server, done, Bytes}} -> {{ok, Bytes}}\n\
         \x20       after 3000 -> hang\n\
         \x20       end,\n\
         \x20   ssl:close(LSock),\n\
         \x20   io:format(\"ssl_accept_active=~p~n\", [R]),\n\
         \x20   halt(0).\n\
         server(Parent, LSock, Expected) ->\n\
         \x20   {{ok, TSock}} = ssl:transport_accept(LSock),\n\
         \x20   {{ok, Sock}} = ssl:handshake(TSock),\n\
         \x20   Bytes = active_loop(Sock, Expected, 0),\n\
         \x20   ssl:close(Sock),\n\
         \x20   Parent ! {{self(), done, Bytes}}.\n\
         active_loop(_Sock, Expected, Bytes) when Bytes >= Expected -> Bytes;\n\
         active_loop(Sock, Expected, Bytes) ->\n\
         \x20   receive\n\
         \x20       {{ssl, Sock, Data}} ->\n\
         \x20           active_loop(Sock, Expected, Bytes + byte_size(Data));\n\
         \x20       {{ssl_closed, Sock}} -> Bytes\n\
         \x20   after 2500 -> Bytes\n\
         \x20   end.\n\
         client(Port) ->\n\
         \x20   {{ok, Sock}} = ssl:connect(\"127.0.0.1\", Port,\n\
         \x20                            [binary, {{active, false}}, {{verify, verify_none}}]),\n\
         \x20   [ ok = ssl:send(Sock, binary:copy(<<(I band 255)>>, 10))\n\
         \x20     || I <- lists:seq(1, 5) ],\n\
         \x20   timer:sleep(500),\n\
         \x20   ssl:close(Sock).\n"
    )
}

/// An escript that opens a `{active, true}` listener, accepts+handshakes, and
/// calls `ssl:recv/2` on the (now-active) accepted socket. OTP rejects recv on
/// an active descriptor with `{error, einval}`; DREAM must match once accept
/// inherits the active mode.
fn recv_on_active_probe() -> String {
    "#!/usr/bin/env escript\n\
     %%! -noshell\n\
     main([Cert, Key]) ->\n\
     \x20   _ = ssl:start(),\n\
     \x20   {ok, LSock} = ssl:listen(0, [binary, {active, true}, {reuseaddr, true},\n\
     \x20                                {certfile, Cert}, {keyfile, Key}]),\n\
     \x20   {ok, {_Addr, Port}} = ssl:sockname(LSock),\n\
     \x20   _Client = spawn_link(fun() -> client(Port) end),\n\
     \x20   {ok, TSock} = ssl:transport_accept(LSock),\n\
     \x20   {ok, Sock} = ssl:handshake(TSock),\n\
     \x20   timer:sleep(300),\n\
     \x20   io:format(\"ssl_recv_on_active=~p~n\", [ssl:recv(Sock, 0)]),\n\
     \x20   ssl:close(LSock),\n\
     \x20   halt(0).\n\
     client(Port) ->\n\
     \x20   {ok, Sock} = ssl:connect(\"127.0.0.1\", Port,\n\
     \x20                            [binary, {active, false}, {verify, verify_none}]),\n\
     \x20   ssl:send(Sock, <<9,9>>),\n\
     \x20   timer:sleep(600),\n\
     \x20   ssl:close(Sock).\n"
        .to_string()
}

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

fn result_line<'a>(stdout: &'a str, label: &str) -> Option<&'a str> {
    stdout.lines().find(|l| l.starts_with(&format!("{label}=")))
}

/// Run `script` (with `cert`/`key` as ARGV) under both OTP `escript` and
/// `dreamvm escript`, returning `(otp_stdout, dream_stdout)`.
fn run_both(otp_root: &Path, script: &Path, cert: &Path, key: &Path) -> (String, String) {
    let otp_out = Command::new(otp_bin(otp_root, "escript"))
        .arg(script)
        .arg(cert)
        .arg(key)
        .output()
        .expect("spawn OTP escript");
    let dream_out = Command::new(dream_bin())
        .arg("escript")
        .arg(script)
        .arg(cert)
        .arg(key)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dreamvm escript");
    (
        String::from_utf8_lossy(&otp_out.stdout).into_owned(),
        String::from_utf8_lossy(&dream_out.stdout).into_owned(),
    )
}

/// A socket accepted from a listener opened `{active, true}` inherits the active
/// mode and delivers `{ssl, S, Data}` without a post-accept `setopts`; DREAM
/// must match OTP (`ssl_accept_active={ok,50}`). Before the fix DREAM printed
/// `ssl_accept_active={ok,0}` (the accepted socket stayed passive, so the active
/// loop timed out having received nothing).
#[test]
#[ignore = "OTP-oracle subprocess + TLS handshake timing; run via `cargo test -- --ignored`"]
fn ssl_accept_explicit_active_delivers_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: ssl_accept_explicit_active_* requires mise OTP 29.0.1");
        return;
    };
    let dir = std::env::temp_dir();
    let (cert, key) = mint_self_signed(&dir);
    let script = write_probe(
        "ssl-accept-active-explicit",
        &accept_active_probe(", {active, true}"),
    );
    let (otp_stdout, dream_stdout) = run_both(&otp_root, &script, &cert, &key);
    let _ = std::fs::remove_file(&script);

    let otp_line = result_line(&otp_stdout, "ssl_accept_active")
        .unwrap_or_else(|| panic!("OTP did not emit ssl_accept_active:\n{otp_stdout}"));
    let dream_line = result_line(&dream_stdout, "ssl_accept_active")
        .unwrap_or_else(|| panic!("DREAM did not emit ssl_accept_active:\n{dream_stdout}"));

    assert_eq!(
        otp_line, "ssl_accept_active={ok,50}",
        "sanity: OTP 29.0.1 ssl accept explicit-active baseline changed"
    );
    assert_eq!(
        dream_line, otp_line,
        "ssl:accept {{active,true}} inheritance diverged from OTP:\n  \
         dream={dream_line}\n  otp={otp_line}\n\
         (a socket accepted from an `{{active,true}}` listener must deliver \
          {{ssl,S,Data}} to the accepting process; a regression leaves it passive \
          -> {{ok,0}})"
    );
}

/// A socket accepted from a listener opened with NO `{active, _}` still inherits
/// `{active, true}` (OTP's `default_inet_values(tls_socket_tcp)` default) and
/// delivers `{ssl, S, Data}`. DREAM must match (`ssl_accept_active={ok,50}`).
#[test]
#[ignore = "OTP-oracle subprocess + TLS handshake timing; run via `cargo test -- --ignored`"]
fn ssl_accept_default_active_delivers_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: ssl_accept_default_active_* requires mise OTP 29.0.1");
        return;
    };
    let dir = std::env::temp_dir();
    let (cert, key) = mint_self_signed(&dir);
    let script = write_probe("ssl-accept-active-default", &accept_active_probe(""));
    let (otp_stdout, dream_stdout) = run_both(&otp_root, &script, &cert, &key);
    let _ = std::fs::remove_file(&script);

    let otp_line = result_line(&otp_stdout, "ssl_accept_active")
        .unwrap_or_else(|| panic!("OTP did not emit ssl_accept_active:\n{otp_stdout}"));
    let dream_line = result_line(&dream_stdout, "ssl_accept_active")
        .unwrap_or_else(|| panic!("DREAM did not emit ssl_accept_active:\n{dream_stdout}"));

    assert_eq!(
        otp_line, "ssl_accept_active={ok,50}",
        "sanity: OTP 29.0.1 ssl accept default-active baseline changed"
    );
    assert_eq!(
        dream_line, otp_line,
        "ssl:accept default {{active,true}} inheritance diverged from OTP:\n  \
         dream={dream_line}\n  otp={otp_line}\n\
         (an accepted ssl socket defaults to {{active,true}} like OTP; a \
          regression leaves it passive -> {{ok,0}})"
    );
}

/// `ssl:recv` on an accepted (now-active) socket returns `{error, einval}` on
/// both VMs -- the recv-on-active parity that comes with inheriting the active
/// mode.
#[test]
#[ignore = "OTP-oracle subprocess + TLS handshake timing; run via `cargo test -- --ignored`"]
fn ssl_recv_on_active_socket_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: ssl_recv_on_active_* requires mise OTP 29.0.1");
        return;
    };
    let dir = std::env::temp_dir();
    let (cert, key) = mint_self_signed(&dir);
    let script = write_probe("ssl-recv-on-active", &recv_on_active_probe());
    let (otp_stdout, dream_stdout) = run_both(&otp_root, &script, &cert, &key);
    let _ = std::fs::remove_file(&script);

    let otp_line = result_line(&otp_stdout, "ssl_recv_on_active")
        .unwrap_or_else(|| panic!("OTP did not emit ssl_recv_on_active:\n{otp_stdout}"));
    let dream_line = result_line(&dream_stdout, "ssl_recv_on_active")
        .unwrap_or_else(|| panic!("DREAM did not emit ssl_recv_on_active:\n{dream_stdout}"));

    assert_eq!(
        otp_line, "ssl_recv_on_active={error,einval}",
        "sanity: OTP 29.0.1 ssl recv-on-active baseline changed"
    );
    assert_eq!(
        dream_line, otp_line,
        "ssl:recv on an active socket diverged from OTP:\n  \
         dream={dream_line}\n  otp={otp_line}"
    );
}
