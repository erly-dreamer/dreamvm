//! `dream escript` ssh CLIENT <-> OTP `ssh:daemon` SERVER integration probe.
//!
//! The prior ssh lane root-caused the DREAM-client <-> OTP-server handshake
//! blocker as a scheduler / socket-delivery wakeup race (NOT crypto, NOT
//! algorithm negotiation: the curve25519-sha256 kex bytes are byte-identical to
//! OTP, and any scheduler-hot perturbation completed the handshake). The
//! socket-race fix wired the active-mode gen_tcp reader
//! (`dreamvm_bif_inet::resource::spawn_socket_reader`) to fire
//! `socket_delivery::waker()` on every buffered read so a parked scheduler
//! drains the delivery promptly. This test is the integration gate the prior
//! lanes could not commit: it proves -- hermetically, with a deterministic
//! readiness gate (the daemon-bound port, NO timing sleeps) -- whether a real
//! DREAM ssh client now handshakes against a real OTP `ssh:daemon`.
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
//!    OTP `escript` (the baseline) and `dream escript` (DREAM consuming OTP's
//!    own ssh `.beam` from the install tree, ADR 0012). Both target the same
//!    daemon. Their stdout is diffed.
//!
//! ## Current state (the finding)
//!
//! The deterministic OTP<->OTP baseline passes (`baseline_otp_client_matches`).
//! The DREAM<->OTP handshake is NOT yet deterministic.
//!
//! The originally-named TIMER-park gap was real and is now CLOSED:
//! `dreamvm_sched::run_loop::do_park_until_next_timer` (entered when the ssh
//! `gen_statem` parks in `receive ... after <state-timeout>` and a timer is
//! pending) used to select only on `port_table.data_notify()` under a
//! `!port_table.is_empty()` gate -- deaf to `socket_delivery_notify`, and gen_tcp
//! sockets are resource-based (`socket_delivery`), not ports, so for a pure-socket
//! client it slept to the timer deadline. It now mirrors `do_park_for_io`: the
//! gate widened to `has_sockets` and a `socket_delivery_notify` arm was added to
//! its `select!`. Additionally the daemon's primary drive loop
//! (`drive_scheduler_until_signal`) now PARKS on `Drained` instead of
//! busy-respinning at 100% CPU -- the spin was starving the very reader tasks that
//! deliver socket bytes.
//!
//! Those fixes help (0/12 -> ~5/12 under heavy load; passes when idle) but do not
//! make the handshake deterministic. Two residuals remain, both outside the sched
//! timer-park lane: (1) gen_tcp reader-task starvation under CPU contention times
//! out `ssh:connect` (the single-scheduler I/O / dispatch-cliff class, see
//! `docs/crates/dreamvm-sched.md`); and (2) an intermittent strict-kex
//! packet-sequencing defect -- the OTP server disconnects with
//! `KEX strict violation: send_sequence = 1 recv_sequence = 2` and the client
//! reports `Bad packet: Couldn't decrypt`, an off-by-one in the SSH record stream
//! that points at the `dreamvm-bif-inet` active-mode reader splitting/merging a
//! record boundary, not at the scheduler. The strict-kex defect reproduces on
//! classical `curve25519-sha256` as well as the PQ-hybrid `mlkem768x25519-sha256`
//! both VMs now prefer, so it is kex-algorithm-independent.
//!
//! The assertion below stays `#[ignore]` with that two-part root cause. Un-ignore
//! once both residuals are closed -- it is the standing DREAM-ssh-client <->
//! OTP-server integration gate.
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
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm-cli missing: {bin:?}");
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

/// Run the client probe under `dream escript` (the DREAM ssh client, consuming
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
        .expect("spawn dream ssh client escript");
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

/// The integration gate: DREAM ssh CLIENT <-> OTP ssh DAEMON. DREAM's client
/// must produce the SAME channel result the OTP baseline client does against
/// the same daemon -- a full handshake + auth + session channel + exec.
///
/// ## Status: still `#[ignore]` -- the timer-park gap was real but is NOT the
/// whole story.
///
/// The timer-park socket-delivery gap this test's module doc named WAS closed in
/// `dreamvm-sched`: `do_park_until_next_timer` now mirrors `do_park_for_io`'s
/// socket-notify select (gate widened to `has_sockets`, a `socket_delivery_notify`
/// arm added to its `tokio::select!`), and the daemon's primary drive loop now
/// PARKS on `Drained` (`park_for_io_public(10)`) instead of busy-respinning at
/// 100% CPU. The latter mattered: the primary thread pegging its core starved the
/// tokio reader tasks that pull bytes off the socket and push them into the
/// socket-delivery channel, so kex packets never reached the drain. Together these
/// moved the handshake from 0/12 to ~5/12 under heavy CPU load and let it pass
/// when the box is idle -- a real robustness gain.
///
/// But the handshake is STILL NOT deterministic, so un-ignoring would make this a
/// flaky test (forbidden). Two residuals remain, both OUTSIDE the sched timer-park
/// lane:
///
/// 1. **Reader-task starvation under load.** DREAM's single scheduler drives the
///    interpreter on one thread; the gen_tcp reader is a tokio task. When cores
///    are contended (the cargo harness running other tests, or any CPU load), the
///    reader does not get scheduled to drain the kernel socket buffer between the
///    scheduler's park trips, so the round-trip stalls until `ssh:connect`'s 15 s
///    timeout (`{error,timeout}`). This is the documented single-scheduler I/O /
///    dispatch-cliff class (see `docs/crates/dreamvm-sched.md` Gate-2 + the R6
///    socket-resource-migration plan), not a timer-park bug.
///
/// 2. **An intermittent strict-kex packet-sequencing defect.** Some failing runs
///    are NOT timeouts: the OTP server disconnects with `KEX strict violation:
///    send_sequence = 1 recv_sequence = 2` (RFC 9142 strict kex), and the client
///    reports `Bad packet: Couldn't decrypt`. The SSH sequence numbers being off
///    by one points at the socket-delivery / framing path splitting or merging a
///    record boundary (or a duplicate delivery), i.e. `dreamvm-bif-inet`'s
///    active-mode reader, NOT the scheduler. That is a separate correctness lane.
///
/// Both DREAM and OTP now prefer the PQ-hybrid `mlkem768x25519-sha256` kex
/// (ML-KEM wired into `crypto:supports(kems)`); the strict-kex sequence violation
/// reproduces on classical `curve25519-sha256` too, so it is a transport-framing
/// defect independent of the kex algorithm.
///
/// Un-ignore once BOTH residuals are closed: the reader-starvation lane (sched I/O
/// scheduling / R6) and the strict-kex framing defect (`dreamvm-bif-inet`). This
/// stays the standing DREAM-ssh-client <-> OTP-server gate.
///
/// Self-skips cleanly (no failure) when the `mise`-pinned OTP 29.0.1 is not
/// installed, so a box without `mise install` does not red the suite.
#[test]
#[ignore = "DREAM ssh client handshake is non-deterministic: (1) gen_tcp reader-task \
            starvation under load times out ssh:connect, (2) an intermittent strict-kex \
            packet-sequencing defect (send_seq=1 recv_seq=2 / Couldn't decrypt) in the \
            socket-delivery framing path (dreamvm-bif-inet). The sched timer-park + \
            primary-loop-park fixes landed but do not fully close it."]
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
