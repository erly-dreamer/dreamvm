//! Differential: `ssl:listen` / `ssl:connect` honor `{recbuf, N}` / `{sndbuf, N}`
//! on the underlying TCP socket the way OTP's ssl does (task #62 half 1).
//!
//! OTP's `tls_socket:listen` opens the transport with the user's inet options
//! (`Transport:listen(Port, Options ++ internal_inet_values(Transport))`,
//! `lib/ssl/src/tls_socket.erl:90`), so a `{recbuf, N}` / `{sndbuf, N}` passed to
//! `ssl:listen` / `ssl:connect` reaches `setsockopt(SO_RCVBUF/SO_SNDBUF)` on the
//! fd (and `accept(2)` copies the listen socket's buffer sizes onto each accepted
//! socket). DREAM applied these only via a later `ssl:setopts`, so an open-time
//! `{recbuf, N}` was dropped and the fd kept the OS default -- `ssl:getopts`
//! reported ~131072 where OTP reported the requested value (Linux doubles it).
//!
//! The test compares DREAM's `ssl:getopts` recbuf/sndbuf against OTP's on the
//! SAME box (so the kernel's SO_*BUF doubling is identical on both sides): the
//! connect-side socket and the accepted server socket must each report the same
//! recbuf/sndbuf OTP does. Keys are queried one at a time so the comparison does
//! not depend on `ssl:getopts` multi-key ordering (a separate parity nit).
//!
//! The second test is a regression lock for task #62 half 2 (`ssl:send`
//! backpressure). `ssl:send` traps (`NativeOutcome::Trap`) rather than
//! `block_on`-ing the write, so a caller blocked on a stalled receiver's closed
//! window parks WITHOUT wedging the scheduler -- other processes keep running.
//! It asserts DREAM matches OTP's `alive` (a `block_on` regression would starve
//! the ticker -> `{starved, _}`). See `docs/perf/runs/ssl-option-parity-2026-07-11.md`
//! for why the "unbounded rustls buffering" premise did not reproduce: DREAM's
//! `ssl:send` is already bounded (tokio-rustls backpressure) and, once
//! `{recbuf, N}` is honored (half 1), the receiver's window closes so the sender
//! backpressures through the trap.

use std::path::{Path, PathBuf};
use std::process::Command;

use rcgen::{CertificateParams, DnType, KeyPair, PKCS_ECDSA_P256_SHA256, SanType};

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

fn mint_self_signed(dir: &Path) -> (PathBuf, PathBuf) {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("leaf key");
    let mut params = CertificateParams::new(vec!["localhost".to_owned()]).expect("params");
    params
        .distinguished_name
        .push(DnType::CommonName, "dreamvm ssl bufopts parity probe");
    params
        .subject_alt_names
        .push(SanType::IpAddress("127.0.0.1".parse().expect("valid ip")));
    let cert = params.self_signed(&key).expect("self-sign");
    let cert_path = dir.join("ssl_bufopts.cert.pem");
    let key_path = dir.join("ssl_bufopts.key.pem");
    std::fs::write(&cert_path, cert.pem()).expect("write cert pem");
    std::fs::write(&key_path, key.serialize_pem()).expect("write key pem");
    (cert_path, key_path)
}

/// The listener opens with `{recbuf, 8192}, {sndbuf, 8192}`; the client connects
/// with `{recbuf, 8192}, {sndbuf, 8192}`. The escript prints, one key per line,
/// the connect-side and accepted-side recbuf/sndbuf so each can be compared
/// against OTP without depending on multi-key getopts ordering.
const BUFOPTS_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([Cert, Key]) ->
    _ = ssl:start(),
    Parent = self(),
    {ok, LSock} = ssl:listen(0, [binary, {active, false}, {reuseaddr, true},
                                 {recbuf, 8192}, {sndbuf, 8192},
                                 {certfile, Cert}, {keyfile, Key}]),
    {ok, {_Addr, Port}} = ssl:sockname(LSock),
    spawn_link(fun() ->
        {ok, TSock} = ssl:transport_accept(LSock),
        {ok, ASock} = ssl:handshake(TSock),
        p("accept_recbuf", ASock, recbuf),
        p("accept_sndbuf", ASock, sndbuf),
        Parent ! done,
        timer:sleep(1500)
    end),
    {ok, Sock} = ssl:connect("127.0.0.1", Port,
                             [binary, {active, false}, {verify, verify_none},
                              {recbuf, 8192}, {sndbuf, 8192}]),
    p("connect_recbuf", Sock, recbuf),
    p("connect_sndbuf", Sock, sndbuf),
    receive done -> ok after 2000 -> ok end,
    ssl:close(Sock), ssl:close(LSock),
    halt(0).
p(Label, Sock, Opt) ->
    R = case ssl:getopts(Sock, [Opt]) of
            {ok, [{Opt, V}]} -> V;
            Other -> Other
        end,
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

fn result_line<'a>(stdout: &'a str, label: &str) -> Option<&'a str> {
    stdout.lines().find(|l| l.starts_with(&format!("{label}=")))
}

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

/// Each of the four recbuf/sndbuf readings (connect-side + accepted-side) must
/// equal OTP's on the same box. Before the fix DREAM reported the OS default
/// (~131072 recbuf, a large sndbuf) instead of the requested 8192-derived value.
#[test]
#[ignore = "OTP-oracle subprocess + TLS handshake; run via `cargo test -- --ignored`"]
fn ssl_recbuf_sndbuf_honored_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: ssl_recbuf_sndbuf_honored_like_otp requires mise OTP 29.0.1");
        return;
    };
    let dir = std::env::temp_dir();
    let (cert, key) = mint_self_signed(&dir);
    let script = write_probe("ssl-bufopts", BUFOPTS_PROBE);
    let (otp_stdout, dream_stdout) = run_both(&otp_root, &script, &cert, &key);
    let _ = std::fs::remove_file(&script);

    for label in [
        "connect_recbuf",
        "connect_sndbuf",
        "accept_recbuf",
        "accept_sndbuf",
    ] {
        let otp_line = result_line(&otp_stdout, label)
            .unwrap_or_else(|| panic!("OTP did not emit {label}:\n{otp_stdout}"));
        let dream_line = result_line(&dream_stdout, label)
            .unwrap_or_else(|| panic!("DREAM did not emit {label}:\n{dream_stdout}"));
        assert_eq!(
            dream_line, otp_line,
            "ssl {label} diverged from OTP:\n  dream={dream_line}\n  otp={otp_line}\n\
             (ssl:listen/connect must apply {{recbuf,N}}/{{sndbuf,N}} to the fd; a \
              regression drops the open-time value and reports the OS default)"
        );
    }
}

/// The receiver stalls behind a small (`{recbuf, 4096}`) window; a spawned
/// process fills the pipe and blocks in `ssl:send`. Meanwhile the main process
/// spins a cheap loop and reports whether it kept running. Because `ssl:send`
/// traps (parks the caller) rather than `block_on`-ing the write, the scheduler
/// stays live and the loop advances -- `alive` on both VMs. A regression to a
/// synchronous blocking write in the BIF body would starve the loop
/// (`{starved, N}`), so this locks the trap-based backpressure the stewardship
/// docs require (no `block_on` in a BIF body).
const SEND_LIVENESS_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([Cert, Key]) ->
    _ = ssl:start(),
    Parent = self(),
    {ok, LSock} = ssl:listen(0, [binary, {active, false}, {reuseaddr, true},
                                 {recbuf, 4096}, {sndbuf, 4096},
                                 {certfile, Cert}, {keyfile, Key}]),
    {ok, {_Addr, Port}} = ssl:sockname(LSock),
    spawn_link(fun() ->
        {ok, TSock} = ssl:transport_accept(LSock),
        {ok, _} = ssl:handshake(TSock),
        Parent ! accepted,
        timer:sleep(3000)
    end),
    {ok, Sock} = ssl:connect("127.0.0.1", Port,
                             [binary, {active, false}, {verify, verify_none},
                              {recbuf, 4096}, {sndbuf, 4096}]),
    receive accepted -> ok after 2000 -> ok end,
    spawn(fun() ->
        Big = binary:copy(<<0>>, 2*1024*1024),
        ssl:send(Sock, Big),
        ssl:send(Sock, Big)
    end),
    timer:sleep(1200),
    T0 = erlang:monotonic_time(millisecond),
    N = count_ticks(0, T0, 600),
    R = case N > 100 of true -> alive; false -> {starved, N} end,
    io:format("ssl_send_liveness=~p~n", [R]),
    ssl:close(LSock),
    halt(0).
count_ticks(N, T0, Budget) ->
    case erlang:monotonic_time(millisecond) - T0 > Budget of
        true -> N;
        false -> _ = erlang:phash2(N), count_ticks(N + 1, T0, Budget)
    end.
"#;

/// A caller blocked in `ssl:send` on a stalled receiver must not wedge the
/// scheduler: `ssl:send` traps, so other processes keep running. DREAM must
/// match OTP's `alive` -- a `block_on`-in-the-BIF regression would starve the
/// ticker loop.
#[test]
#[ignore = "OTP-oracle subprocess + TLS handshake timing; run via `cargo test -- --ignored`"]
fn ssl_send_backpressure_keeps_scheduler_live_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: ssl_send_backpressure_* requires mise OTP 29.0.1");
        return;
    };
    let dir = std::env::temp_dir();
    let (cert, key) = mint_self_signed(&dir);
    let script = write_probe("ssl-send-liveness", SEND_LIVENESS_PROBE);
    let (otp_stdout, dream_stdout) = run_both(&otp_root, &script, &cert, &key);
    let _ = std::fs::remove_file(&script);

    let otp_line = result_line(&otp_stdout, "ssl_send_liveness")
        .unwrap_or_else(|| panic!("OTP did not emit ssl_send_liveness:\n{otp_stdout}"));
    let dream_line = result_line(&dream_stdout, "ssl_send_liveness")
        .unwrap_or_else(|| panic!("DREAM did not emit ssl_send_liveness:\n{dream_stdout}"));

    assert_eq!(
        otp_line, "ssl_send_liveness=alive",
        "sanity: OTP 29.0.1 kept the scheduler live under ssl:send backpressure"
    );
    assert_eq!(
        dream_line, otp_line,
        "ssl:send backpressure wedged the DREAM scheduler:\n  \
         dream={dream_line}\n  otp={otp_line}\n\
         (ssl:send must trap, not block_on, so a caller parked on a closed \
          window does not starve other processes)"
    );
}
