//! `dreamvm escript` ssh CLIENT <-> OTP `ssh:daemon` SERVER integration probe.
//!
//! The prior ssh lane root-caused the DREAM-client <-> OTP-server handshake
//! blocker as a scheduler / socket-delivery wakeup race (NOT crypto, NOT
//! algorithm negotiation: the kex bytes are byte-identical to OTP, and any
//! scheduler-hot perturbation completed the handshake). The socket-race fix
//! wired the active-mode gen_tcp reader
//! (`dreamvm_bif_inet::resource::spawn_socket_reader`) to fire
//! `socket_delivery::waker()` on every buffered read so a parked scheduler
//! drains the delivery promptly. This test is the integration gate the prior
//! lanes could not commit: it proves -- hermetically, with a deterministic
//! readiness gate (the daemon-bound port, NO timing sleeps) -- whether a real
//! DREAM ssh client now handshakes against a real OTP `ssh:daemon`.
//!
//! ## Negotiated algorithm (UPDATED -- the kex is now PQ-hybrid, not curve25519)
//!
//! An earlier note here said the negotiated kex against an OTP daemon was
//! `curve25519-sha256` (mlkem pruned because DREAM's `crypto:supports(kems)`
//! returned `[]`). That is stale. ML-KEM-768 (FIPS 203) has since landed in
//! `dreamvm-bif-crypto` (`crypto:supports(kems)` now returns
//! `[mlkem512, mlkem768, mlkem1024]`, byte-identical to OTP 29.0.1), so DREAM's
//! ssh client now advertises `mlkem768x25519-sha256` as its TOP kex preference
//! -- exactly as OTP does. The OTP daemon also prefers it, so the negotiated kex
//! against a foreign OTP `ssh:daemon` is `mlkem768x25519-sha256` (post-quantum
//! hybrid) + `rsa-sha2-512` host key + `AEAD_AES_256_GCM`. When the handshake
//! lands (it is non-deterministic -- see residual #1), `ssh:connection_info/2`
//! on the DREAM client reports byte-for-byte the same algorithm proplist the OTP
//! baseline client reports. The deterministic
//! `dream_ssh_client_offers_pq_hybrid_kex` test below pins this offer.
//!
//! ## Shape
//!
//! 1. An OTP `ssh:daemon` (mise-pinned OTP-29 `erl`) runs in its OWN OS process:
//!    it generates an RSA host key with `public_key:generate_key/1`, starts the
//!    daemon on an ephemeral port with password auth and a `{exec, {direct, F}}`
//!    handler, and writes its bound port to a file via a rename (atomic publish).
//!    The Rust harness polls for that port file -- the OS-bound readiness gate
//!    (the daemon is listening the instant the file exists). No sleeps.
//! 2. The SAME `ssh_client_probe` escript -- `ssh:connect` + `session_channel` +
//!    `exec("hello-world")` + collect the channel reply -- runs on TWO clients:
//!    OTP `escript` (the baseline) and `dreamvm escript` (DREAM consuming OTP's
//!    own ssh `.beam` from the install tree, ADR 0012). Both target the same
//!    daemon. Their stdout is diffed.
//!
//! ## Current state (the finding): DETERMINISTIC -- the gate is live.
//!
//! The deterministic OTP<->OTP baseline passes (`baseline_otp_client_matches`),
//! and the DREAM<->OTP handshake is now ALSO deterministic. The assertion below
//! is un-ignored: 19/19 fresh-daemon runs against a foreign OTP `ssh:daemon`,
//! including under 40-way CPU saturation on 32 cores, with zero timeouts and zero
//! strict-kex desyncs.
//!
//! Three causes were named over this test's life; all three are now closed:
//!
//! 1. **The TIMER-park socket-delivery gap** (CLOSED, `dreamvm-sched`):
//!    `do_park_until_next_timer` used to select only on `port_table.data_notify()`
//!    under a `!port_table.is_empty()` gate -- deaf to `socket_delivery_notify`,
//!    and gen_tcp sockets are resource-based, not ports, so a pure-socket client
//!    slept to the timer deadline. It now mirrors `do_park_for_io` (gate widened
//!    to `has_sockets`, a `socket_delivery_notify` select arm added), and the
//!    daemon's primary drive loop parks on `Drained` instead of busy-respinning at
//!    100% CPU (the spin starved the reader tasks that deliver socket bytes).
//!
//! 2. **The "strict-kex packet-sequencing" defect** (CLOSED -- a crypto NIF-load
//!    rollback, not framing). Non-timeout failures showed `KEX strict violation:
//!    send_sequence = 1 recv_sequence = 2` / `Bad packet: Couldn't decrypt`,
//!    always preceded by `Unable to load crypto library ... "load, not_supported"`
//!    on the DREAM client. `crypto:on_load/0` returns the result of
//!    `erlang:load_nif("<priv>/lib/crypto", _)`; DREAM's intercept answered
//!    `{error,{load,not_supported}}`, so `on_load` returned non-`ok` and the
//!    loader rolled the `crypto` module back (`OnLoadOutcome::Fail`, OTP
//!    `Keep=false`). A kex that briefly saw the unloaded module produced wrong
//!    MAC/cipher bytes. Fix: `dreamvm-interp`'s `load_nif/2` intercept reports
//!    `ok` ("already loaded") for `crypto`, like the `bcrypt_nif`/`argon2_nif`
//!    precedent (DREAM ships native crypto BIFs).
//!
//! 3. **The active-mode EAGER-framing bug** (CLOSED by #150, `dreamvm-bif-inet`)
//!    -- this was the LAST residual, and it had been MISDIAGNOSED as a
//!    "single-scheduler gen_tcp reader-task starvation dispatch-cliff." The
//!    active-mode reader framed eagerly on every read, committing every complete
//!    frame the buffer held pre-framed, so a later `setopts({packet,_}|{mode,_})`
//!    could never re-frame them. The ssh client coalesces its version line and its
//!    first binary KEXINIT into one TCP segment; the server reads the version line
//!    under `{packet,line}` list mode, then switches to `{packet,0},{mode,binary}`
//!    -- but the KEXINIT bytes (containing a `\n`) had already been chopped into a
//!    bogus list "line" instead of held raw and re-framed as one binary packet,
//!    so the server hit `error:badarg` on `<<Buffer/binary, NewData/binary>>` and
//!    disconnected "Bad packet: Couldn't decrypt". The first connection in a VM
//!    often escaped it (un-coalesced arrival); every subsequent one failed -- which
//!    read as "passes idle / starves under load" but was a deterministic framing
//!    defect. #150 budget-gates the reader so a mode switch re-frames the raw
//!    remainder (OTP's lazy `tcp_deliver`, `inet_drv.c`). With #150 the handshake
//!    is deterministic; the reader-starvation cliff did not reproduce under
//!    deliberate 40-way core saturation.
//!
//! OTP ssh source authority (OTP 29.0.1 / ssh-6.0): `lib/ssh/src/ssh.erl`
//! (`connect/4`, `daemon/2`), `lib/ssh/src/ssh_connection.erl`
//! (`session_channel/2`, `exec/4`), `lib/ssh/src/ssh_connection_handler.erl`
//! (the `gen_statem` handshake + state timeouts).

use std::path::{Path, PathBuf};
use std::process::{Child, Command};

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

/// The DREAM binary under test, invoked as the `escript` subcommand.
fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

fn tempdir(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let p = std::env::temp_dir().join(format!("dream-ssh-{tag}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&p).expect("create tempdir");
    p
}

/// The OTP daemon launcher escript. Generates an RSA host key, starts an
/// `ssh:daemon` with password auth and a deterministic `{exec, {direct, F}}`
/// (echoes "echoed:<Cmd>"), writes the bound port atomically, then idles long
/// enough for both clients to connect. The port-file publish is the readiness
/// gate; the idle window is generous (clients connect in well under a second).
const DAEMON_ESCRIPT: &str = r##"#!/usr/bin/env escript
%%!
main([SysDir, UserDir, PortFile]) ->
    ok = filelib:ensure_dir(filename:join(SysDir, "x")),
    ok = filelib:ensure_dir(filename:join(UserDir, "x")),
    Key = public_key:generate_key({rsa, 2048, 65537}),
    Pem = public_key:pem_encode([public_key:pem_entry_encode('RSAPrivateKey', Key)]),
    ok = file:write_file(filename:join(SysDir, "ssh_host_rsa_key"), Pem),
    ok = ssh:start(),
    {ok, Daemon} = ssh:daemon(0, [
        {system_dir, SysDir},
        {user_dir, UserDir},
        {auth_methods, "password"},
        {user_passwords, [{"bob", "secret"}]},
        {exec, {direct, fun(Cmd) -> {ok, list_to_binary(["echoed:", Cmd])} end}}
    ]),
    {ok, DInfo} = ssh:daemon_info(Daemon),
    Port = proplists:get_value(port, DInfo),
    Tmp = PortFile ++ ".tmp",
    ok = file:write_file(Tmp, integer_to_list(Port)),
    ok = file:rename(Tmp, PortFile),
    receive stop -> ok after 120000 -> ok end,
    halt(0).
"##;

/// The ssh-client probe escript -- the same module on both VMs. Connects,
/// opens a session channel, runs `exec`, collects the channel reply, and prints
/// a single normalized result line. The result is the daemon-side echo, so it
/// is deterministic and identical regardless of which VM ran the client.
const CLIENT_ESCRIPT: &str = r##"#!/usr/bin/env escript
%%!
main([PortStr, UserDir]) ->
    Port = list_to_integer(PortStr),
    ok = ssh:start(),
    {ok, Conn} = ssh:connect("127.0.0.1", Port, [
        {user, "bob"},
        {password, "secret"},
        {user_dir, UserDir},
        {silently_accept_hosts, true},
        {user_interaction, false}
    ], 15000),
    {ok, Ch} = ssh_connection:session_channel(Conn, 15000),
    success = ssh_connection:exec(Conn, Ch, "hello-world", 15000),
    Reply = collect(Conn, Ch, []),
    ssh:close(Conn),
    io:format("SSH_RESULT=~p~n", [Reply]),
    halt(0).

collect(Conn, Ch, Acc) ->
    receive
        {ssh_cm, Conn, {data, Ch, 0, Data}} -> collect(Conn, Ch, [{data, Data} | Acc]);
        {ssh_cm, Conn, {eof, Ch}} -> collect(Conn, Ch, Acc);
        {ssh_cm, Conn, {exit_status, Ch, S}} -> collect(Conn, Ch, [{exit_status, S} | Acc]);
        {ssh_cm, Conn, {closed, Ch}} -> lists:reverse(Acc);
        _Other -> collect(Conn, Ch, Acc)
    after 15000 -> {timeout, lists:reverse(Acc)}
    end.
"##;

/// A standing OTP `ssh:daemon`, listening on a known loopback port. The port is
/// read back from the file the daemon publishes (the deterministic readiness
/// gate). The child is killed on drop so a panicking test never leaks it.
struct OtpDaemon {
    child: Child,
    port: u16,
    user_dir: PathBuf,
}

impl OtpDaemon {
    /// Start the daemon and block (polling the port file, not the handshake)
    /// until it has published its bound port. No timing sleep gates the
    /// handshake itself -- only the OS-bound "the daemon is listening" event.
    fn start(otp_root: &Path) -> OtpDaemon {
        let work = tempdir("daemon");
        let sys_dir = work.join("sys");
        let user_dir = work.join("user");
        let port_file = work.join("port.txt");
        let script = work.join("daemon.escript");
        std::fs::write(&script, DAEMON_ESCRIPT).expect("write daemon escript");

        let child = Command::new(otp_bin(otp_root, "escript"))
            .arg(&script)
            .arg(&sys_dir)
            .arg(&user_dir)
            .arg(&port_file)
            .spawn()
            .expect("spawn OTP ssh:daemon");

        // Readiness gate: poll for the atomically-published port file. This is
        // a bounded wait on the daemon BINDING its listen socket, not a sleep
        // tuned to the handshake -- the file exists the instant the port is
        // bound. Bound generously (daemon boot + key-gen is sub-second); a CI
        // box that cannot start an `erl` in 30s has bigger problems.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let port = loop {
            if let Ok(s) = std::fs::read_to_string(&port_file)
                && let Ok(p) = s.trim().parse::<u16>()
                && p > 0
            {
                break p;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "OTP ssh:daemon did not publish its port within 30s"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        };

        OtpDaemon {
            child,
            port,
            user_dir,
        }
    }
}

impl Drop for OtpDaemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Run the client probe under OTP's own `escript` (the baseline client).
fn run_otp_client(otp_root: &Path, script: &Path, port: u16, user_dir: &Path) -> (String, i32) {
    let out = Command::new(otp_bin(otp_root, "escript"))
        .arg(script)
        .arg(port.to_string())
        .arg(user_dir)
        .output()
        .expect("spawn OTP ssh client escript");
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        out.status.code().unwrap_or(-1),
    )
}

/// Run the client probe under `dreamvm escript` (the DREAM ssh client, consuming
/// OTP's ssh `.beam` from the install tree).
fn run_dream_client(otp_root: &Path, script: &Path, port: u16, user_dir: &Path) -> (String, i32) {
    let out = Command::new(dream_bin())
        .arg("escript")
        .arg(script)
        .arg(port.to_string())
        .arg(user_dir)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dreamvm ssh client escript");
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        out.status.code().unwrap_or(-1),
    )
}

/// Write the shared client probe into a tempdir and return its path.
fn write_client_probe() -> PathBuf {
    let dir = tempdir("client");
    let script = dir.join("ssh_client_probe.escript");
    std::fs::write(&script, CLIENT_ESCRIPT).expect("write client escript");
    script
}

/// Baseline: OTP ssh CLIENT <-> OTP ssh DAEMON over the same hermetic loopback
/// path the DREAM client uses. This proves the daemon + probe + readiness gate
/// are sound and gives the exact bytes the DREAM client must reproduce. Fully
/// deterministic -- both ends are C BEAM.
#[test]
fn baseline_otp_client_matches() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: baseline_otp_client_matches requires mise OTP 29.0.1 (run `mise install`)"
        );
        return;
    };

    let daemon = OtpDaemon::start(&otp_root);
    let probe = write_client_probe();

    let (stdout, code) = run_otp_client(&otp_root, &probe, daemon.port, &daemon.user_dir);
    assert_eq!(code, 0, "OTP ssh client must exit 0; stdout={stdout:?}");
    assert_eq!(
        stdout, "SSH_RESULT=[{data,<<\"echoed:hello-world\">>},{exit_status,0}]\n",
        "OTP ssh client must complete the exec channel and echo the command"
    );
}

/// Probe escript: prints DREAM's ssh kex offer and `crypto:supports(kems)` as a
/// single normalized line each. Deterministic -- no socket, no daemon, no
/// handshake; purely the local algorithm/primitive surface.
const OFFER_ESCRIPT: &str = r##"#!/usr/bin/env escript
%%!
main(_) ->
    ok = ssh:start(),
    Kex = proplists:get_value(kex, ssh:default_algorithms()),
    io:format("TOP_KEX=~p~n", [hd(Kex)]),
    io:format("HAS_MLKEM768=~p~n", [lists:member(mlkem768, crypto:supports(kems))]),
    halt(0).
"##;

/// Deterministic negotiation-progress gate: DREAM's ssh client must advertise
/// the post-quantum hybrid `mlkem768x25519-sha256` as its TOP kex preference,
/// backed by `crypto:supports(kems)` carrying `mlkem768`. This is the algorithm
/// an OTP 29.0.1 `ssh:daemon` negotiates against DREAM's client (verified on the
/// wire: a landed handshake reports `{kex,'mlkem768x25519-sha256'}` from
/// `ssh:connection_info/2`, byte-identical to the OTP baseline client). Pinning
/// the OFFER is fully deterministic -- it has no dependence on the socket-
/// delivery timing that makes the full round-trip (the `#[ignore]`d test below)
/// non-deterministic. It is the assertable proof that the foreign-peer
/// negotiation reaches the right algorithm (the original `error:badarg`
/// KEXINIT/negotiation hypothesis is closed: there is no negotiation or crypto
/// gap, only the single-scheduler reader-starvation cliff).
///
/// Self-skips cleanly when the mise-pinned OTP 29.0.1 is absent.
#[test]
fn dream_ssh_client_offers_pq_hybrid_kex() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_ssh_client_offers_pq_hybrid_kex requires mise OTP 29.0.1 \
             (run `mise install`)"
        );
        return;
    };

    let dir = tempdir("offer");
    let script = dir.join("offer.escript");
    std::fs::write(&script, OFFER_ESCRIPT).expect("write offer escript");

    let out = Command::new(dream_bin())
        .arg("escript")
        .arg(&script)
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dreamvm offer escript");
    let stdout = String::from_utf8_lossy(&out.stdout);

    assert!(
        stdout.contains("TOP_KEX='mlkem768x25519-sha256'"),
        "DREAM ssh client must offer 'mlkem768x25519-sha256' as its top kex \
         preference (the algorithm an OTP daemon negotiates); got stdout={stdout:?}"
    );
    assert!(
        stdout.contains("HAS_MLKEM768=true"),
        "DREAM crypto:supports(kems) must include mlkem768 (the primitive backing \
         the hybrid kex); got stdout={stdout:?}"
    );
}

/// The integration gate: DREAM ssh CLIENT <-> OTP ssh DAEMON. DREAM's client
/// must produce the SAME channel result the OTP baseline client does against
/// the same daemon -- a full handshake + auth + session channel + exec.
///
/// ## Status: DETERMINISTIC -- un-ignored. The last residual was the #150 framing
/// bug, and it is fixed.
///
/// The history of this test named an escalating chain of causes -- a timer-park
/// socket-delivery gap, a crypto NIF-load rollback, and finally a "gen_tcp
/// reader-task starvation under load" dispatch-cliff -- and kept the assertion
/// `#[ignore]`d on that last one. That residual was a MISDIAGNOSIS. The true
/// remaining cause was the active-mode framing bug fixed in #150
/// (`dreamvm-bif-inet`): the active-mode socket reader framed EAGERLY on every
/// read, extracting every complete frame the read buffer happened to hold and
/// committing them pre-framed with no regard for the active-mode credit. A later
/// `setopts({packet,_} | {mode,_})` could then never re-frame those already-
/// committed frames -- diverging from OTP's inet driver, which frames lazily at
/// delivery.
///
/// That is exactly what broke this handshake. The ssh client coalesces its
/// version line and its first (binary) KEXINIT into one TCP segment. The server
/// reads the version line under `{packet, line}` list mode, then switches to
/// `{packet,0},{mode,binary}` (`ssh_connection_handler.erl:660`). Under the eager
/// reader the KEXINIT bytes (which contain a `\n`) had already been chopped into
/// a bogus list "line" instead of held raw and re-framed as one binary packet;
/// the server then hit `error:badarg` building `<<Buffer/binary, NewData/binary>>`
/// from that list and disconnected "Bad packet: Couldn't decrypt". The FIRST
/// connection in a VM often escaped it (version + KEXINIT arrived un-coalesced);
/// every subsequent connection failed -- which read on an idle box as "passes
/// sometimes" and under load as "reader starvation," but was in fact a
/// deterministic framing defect. #150 budget-gates the reader so a mode switch
/// re-frames the raw remainder, matching the inet driver's lazy `tcp_deliver`.
///
/// Verified against a FOREIGN OTP 29.0.1 `ssh:daemon` (foreign-peer ssh-client
/// lane, 2026-07-05): the full PQ-hybrid kex, password auth, session channel and
/// exec round-trip complete deterministically -- 19/19 fresh-daemon runs (3 idle,
/// 6 under 40-way CPU saturation on 32 cores, 10 under 24-way load), ZERO
/// timeouts, ZERO strict-kex desyncs. `ssh:connection_info/2` reports
/// `{kex,'mlkem768x25519-sha256'}` and `AEAD_AES_256_GCM` byte-identical to the
/// OTP baseline client. The "single-scheduler reader-starvation dispatch-cliff"
/// residual did NOT reproduce even under deliberate core saturation; the earlier
/// non-determinism was the #150 framing bug, not a scheduler-I/O cliff.
///
/// Self-skips cleanly (no failure) when the `mise`-pinned OTP 29.0.1 is not
/// installed, so a box without `mise install` does not red the suite.
#[test]
fn dream_ssh_client_handshakes_against_otp_daemon() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_ssh_client_handshakes_against_otp_daemon requires mise OTP 29.0.1 \
             (run `mise install`)"
        );
        return;
    };

    let daemon = OtpDaemon::start(&otp_root);
    let probe = write_client_probe();

    // Baseline first: the exact bytes DREAM must match.
    let (otp_stdout, otp_code) = run_otp_client(&otp_root, &probe, daemon.port, &daemon.user_dir);
    assert_eq!(otp_code, 0, "baseline OTP client must exit 0");

    // DREAM ssh client against the SAME OTP daemon.
    let (dream_stdout, dream_code) =
        run_dream_client(&otp_root, &probe, daemon.port, &daemon.user_dir);
    assert_eq!(
        dream_code, otp_code,
        "DREAM ssh client exit code diverged: dream={dream_code} otp={otp_code} \
         (dream stdout={dream_stdout:?})"
    );
    assert_eq!(
        dream_stdout, otp_stdout,
        "DREAM ssh client result diverged from the OTP baseline: dream={dream_stdout:?} \
         otp={otp_stdout:?} -- a divergence here is a handshake / channel bug, a timeout is the \
         socket-delivery wakeup race"
    );
}
