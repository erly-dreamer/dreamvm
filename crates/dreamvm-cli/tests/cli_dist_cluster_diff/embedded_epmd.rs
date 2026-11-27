//! CB-5: the production `dreamvm-cli daemon` self-hosts EPMD.
//!
//! These tests drive the *real* daemon binary with NO external `epmd` running
//! and assert the node is registered and discoverable over the real EPMD wire
//! (PORT_PLEASE2 / NAMES), using the same `erly_epmd::tokio::EpmdClient` an OTP
//! node uses for lookup. Nothing is mocked: the daemon binds the erly-owned
//! in-process EPMD daemon, registers itself against it, and the test queries
//! that daemon exactly as a peer would.
//!
//! The three paths the embed must not break are all covered:
//!   * embedded EPMD (default `auto`, no external epmd) -- the headline test.
//!   * external EPMD (`--epmd-mode external`) -- the daemon must FAIL to boot
//!     when told to use an external epmd that is not running (it does not
//!     silently embed one), proving the toggle is honoured.
//!   * `ERL_DIST_PORT` bypass -- no EPMD is bound at all; nothing answers on
//!     the would-be epmd port.

use std::io::Write as _;
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use dreamvm_test::toolchain::free_port;
use erly_epmd::tokio::EpmdClient;

/// Path to the built `dreamvm-cli` binary (assert_cmd resolves the target dir).
fn cli_bin() -> PathBuf {
    assert_cmd::cargo::cargo_bin("dreamvm")
}

/// Write a minimal plaintext-dist `dreamvm.toml` pinning the node name, cookie,
/// dist port, embedded-EPMD address, and epmd_mode. Returns its path.
fn write_toml(
    dir: &Path,
    node: &str,
    cookie: &str,
    dist_port: u16,
    epmd_addr: &str,
    epmd_mode: &str,
) -> PathBuf {
    let path = dir.join("dreamvm.toml");
    let toml = format!(
        "[node]\n\
         name = \"{node}\"\n\
         cookie = \"{cookie}\"\n\
         port_range = [{dist_port}, {dist_port}]\n\
         epmd = \"{epmd_addr}\"\n\
         epmd_mode = \"{epmd_mode}\"\n",
    );
    let mut f = std::fs::File::create(&path).expect("create dreamvm.toml");
    f.write_all(toml.as_bytes()).expect("write dreamvm.toml");
    path
}

/// A `dreamvm-cli daemon` child, SIGTERM'd (then killed) on drop so a panicking
/// assertion never leaks a daemon.
struct DaemonChild(Option<Child>);

impl DaemonChild {
    #[cfg(unix)]
    fn terminate(mut self, timeout: Duration) -> std::process::ExitStatus {
        let mut child = self.0.take().expect("daemon child is present");
        let sent = Command::new("kill")
            .arg("-TERM")
            .arg(child.id().to_string())
            .status()
            .expect("send SIGTERM to daemon");
        assert!(sent.success(), "kill -TERM must succeed");

        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = child.try_wait().expect("poll daemon status") {
                return status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("distributed daemon did not stop after SIGTERM");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for DaemonChild {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            #[cfg(unix)]
            {
                let _ = Command::new("kill")
                    .arg("-TERM")
                    .arg(child.id().to_string())
                    .status();
                let deadline = Instant::now() + Duration::from_millis(800);
                while Instant::now() < deadline {
                    match child.try_wait() {
                        Ok(Some(_)) => return,
                        Ok(None) => std::thread::sleep(Duration::from_millis(20)),
                        Err(_) => break,
                    }
                }
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// The short name of `name@host`.
fn short_name(node: &str) -> &str {
    node.split('@').next().unwrap_or(node)
}

/// Poll the EPMD daemon at `epmd_addr` via NAMES until `node`'s short name is
/// registered, or the deadline elapses. Returns `true` if it appeared.
fn wait_registered(epmd_addr: SocketAddr, node: &str, timeout: Duration) -> bool {
    let want = short_name(node).to_owned();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build probe runtime");
    let client = EpmdClient::new(epmd_addr);
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(resp) = rt.block_on(client.names())
            && resp.entries.iter().any(|e| e.name == want)
        {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Wait until `127.0.0.1:port` accepts a TCP connection (the daemon's embedded
/// epmd or dist listener is up), or the deadline elapses.
fn wait_tcp(port: u16, timeout: Duration) -> bool {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let deadline = Instant::now() + timeout;
    loop {
        if TcpStream::connect_timeout(&addr, Duration::from_millis(80)).is_ok() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

// ---------------------------------------------------------------------------
// The headline test: embedded EPMD, no external daemon.
// ---------------------------------------------------------------------------

/// Boot a DREAM daemon in the default `auto` EPMD mode with NO external epmd
/// running. The daemon must bind its own in-process EPMD, register, and be
/// discoverable over the real wire: PORT_PLEASE2 returns the node's dist port
/// and NAMES lists its short name. Once the daemon reports readiness, SIGTERM
/// must stop the idle listener and exit cleanly without waiting for an inbound
/// peer. Before readiness SIGTERM cancels the boot instead.
#[cfg(unix)]
#[test]
fn daemon_self_hosts_epmd_and_node_is_discoverable() {
    let dir = tempfile::tempdir().expect("tempdir");
    let node = "embed1@127.0.0.1";
    let cookie = "cb5embedcookie";
    // Pin BOTH the epmd port and the dist port so the test knows where to look.
    let epmd_port = free_port();
    let dist_port = free_port();
    let epmd_addr_str = format!("127.0.0.1:{epmd_port}");
    let epmd_addr: SocketAddr = epmd_addr_str.parse().unwrap();

    // Sanity: nothing is listening on the epmd port before we boot. If this
    // fails the machine has a real epmd / stray process on the port -- skip
    // rather than false-fail (the embed test needs a free port to embed on).
    if TcpStream::connect_timeout(&epmd_addr, Duration::from_millis(100)).is_ok() {
        eprintln!("SKIP: something already listening on {epmd_addr}; cannot test embed");
        return;
    }

    let toml = write_toml(dir.path(), node, cookie, dist_port, &epmd_addr_str, "auto");
    let readiness_path = dir.path().join("ready");
    let readiness =
        std::os::unix::net::UnixDatagram::bind(&readiness_path).expect("bind readiness socket");
    readiness
        .set_read_timeout(Some(Duration::from_secs(30)))
        .expect("bound the readiness wait");

    let child = Command::new(cli_bin())
        .arg("daemon")
        .arg("--config")
        .arg(&toml)
        .env("NOTIFY_SOCKET", &readiness_path)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn daemon");
    let guard = DaemonChild(Some(child));

    // The embedded epmd must come up and the node must register against it.
    assert!(
        wait_tcp(epmd_port, Duration::from_secs(10)),
        "embedded EPMD never started listening on {epmd_addr}"
    );
    assert!(
        wait_registered(epmd_addr, node, Duration::from_secs(15)),
        "node {node} never registered with the embedded EPMD at {epmd_addr}"
    );

    // PORT_PLEASE2 round-trip: a peer looking the node up gets its dist port,
    // exactly as an OTP node would when dialing.
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let client = EpmdClient::new(epmd_addr);
    let port_resp = rt
        .block_on(client.port_please(short_name(node)))
        .expect("PORT_PLEASE2 to embedded EPMD");
    match port_resp {
        erly_epmd::tokio::PortResponse::Found(reg) => assert_eq!(
            reg.port, dist_port,
            "embedded EPMD reported the wrong dist port for {node}"
        ),
        erly_epmd::tokio::PortResponse::NotFound { result } => {
            panic!("PORT_PLEASE2 returned NotFound (result={result}) for a registered node {node}")
        }
    }

    let mut notification = [0_u8; 64];
    let length = readiness
        .recv(&mut notification)
        .expect("daemon publishes READY=1");
    assert_eq!(&notification[..length], b"READY=1\n");

    let status = guard.terminate(Duration::from_secs(5));
    assert!(
        status.success(),
        "distributed daemon must shut down cleanly"
    );
}

// ---------------------------------------------------------------------------
// The external path still works: external mode with no epmd must FAIL.
// ---------------------------------------------------------------------------

/// `--epmd-mode external` must NOT silently embed an EPMD. With no external
/// epmd running, the daemon must fail to boot (the dist listen / EPMD register
/// step errors), proving the toggle is honoured and the historical
/// external-epmd contract is intact.
#[test]
fn external_mode_without_epmd_fails_to_boot() {
    let dir = tempfile::tempdir().expect("tempdir");
    let node = "ext1@127.0.0.1";
    let cookie = "cb5extcookie";
    let epmd_port = free_port();
    let dist_port = free_port();
    let epmd_addr_str = format!("127.0.0.1:{epmd_port}");
    let epmd_addr: SocketAddr = epmd_addr_str.parse().unwrap();

    if TcpStream::connect_timeout(&epmd_addr, Duration::from_millis(100)).is_ok() {
        eprintln!("SKIP: something already listening on {epmd_addr}");
        return;
    }

    let toml = write_toml(
        dir.path(),
        node,
        cookie,
        dist_port,
        &epmd_addr_str,
        "external",
    );

    // The daemon should exit non-zero quickly: with no epmd to register
    // against, `DreamNode::listen` (EPMD ALIVE2_REQ) fails. `assert_cmd` runs
    // it to completion; a long-running success would mean it embedded one
    // (the bug we are guarding against).
    let output = assert_cmd::Command::new(cli_bin())
        .arg("daemon")
        .arg("--config")
        .arg(&toml)
        .timeout(Duration::from_secs(20))
        .output()
        .expect("run daemon (external mode)");
    assert!(
        !output.status.success(),
        "daemon with --epmd-mode external and NO external epmd must fail to \
         boot, but it exited 0 (did it silently embed one?). stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    // And nothing should be listening on the epmd port -- external mode never
    // binds one.
    assert!(
        TcpStream::connect_timeout(&epmd_addr, Duration::from_millis(100)).is_err(),
        "external mode must not bind an EPMD daemon"
    );
}

// ---------------------------------------------------------------------------
// The bypass path still works: ERL_DIST_PORT skips EPMD entirely.
// ---------------------------------------------------------------------------

/// With `ERL_DIST_PORT` set, the daemon binds the fixed dist port and never
/// touches EPMD -- no embedded daemon, nothing listening on the epmd port.
#[test]
fn erl_dist_port_bypass_does_not_embed_epmd() {
    let dir = tempfile::tempdir().expect("tempdir");
    let node = "bypass1@127.0.0.1";
    let cookie = "cb5bypasscookie";
    let epmd_port = free_port();
    let dist_port = free_port();
    let epmd_addr_str = format!("127.0.0.1:{epmd_port}");
    let epmd_addr: SocketAddr = epmd_addr_str.parse().unwrap();

    if TcpStream::connect_timeout(&epmd_addr, Duration::from_millis(100)).is_ok() {
        eprintln!("SKIP: something already listening on {epmd_addr}");
        return;
    }

    // epmd_mode is "auto" but ERL_DIST_PORT must override it (bypass wins).
    let toml = write_toml(dir.path(), node, cookie, dist_port, &epmd_addr_str, "auto");

    let child = Command::new(cli_bin())
        .arg("daemon")
        .arg("--config")
        .arg(&toml)
        .env("ERL_DIST_PORT", dist_port.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn daemon (bypass)");
    let _guard = DaemonChild(Some(child));

    // The fixed dist port must come up...
    assert!(
        wait_tcp(dist_port, Duration::from_secs(10)),
        "ERL_DIST_PORT dist listener never started on {dist_port}"
    );
    // ...but NO embedded EPMD: nothing answers on the epmd port. Give the boot
    // a moment first so we are not racing the embed-that-should-never-happen.
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        TcpStream::connect_timeout(&epmd_addr, Duration::from_millis(150)).is_err(),
        "ERL_DIST_PORT bypass must not bind an embedded EPMD on {epmd_addr}"
    );
}
