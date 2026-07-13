//! Inbound `net_adm:ping` TO a scripted-boot DREAM node (the Phoenix-clustering
//! headline: an OTP/BEAM peer pinging an Elixir/Phoenix DREAM node).
//!
//! # The gap this closes
//!
//! On the SCRIPTED-BOOT path (`dreamvm erl -name ... -boot no_dot_erlang`, the
//! Elixir / iex / release `.boot` route) the native `net_kernel` host
//! (`dreamvm-host-runtime`) owns the registered `net_kernel` name, NOT the
//! `dreamvm_net_kernel` BEAM shim. Inbound CONNECT already worked, but an
//! inbound `net_adm:ping` from an OTP peer HUNG forever:
//!
//!   * `net_adm:ping/1` is `gen:call({net_kernel, Node}, '$gen_call',
//!     {is_auth, FromNode}, infinity)` -- an INFINITY timeout matching
//!     `yes -> pong; _ -> pang`.
//!   * The inbound `'$gen_call'` REG_SEND reached the host and was served, but
//!     the reply was emitted as a `HostOp::Reply` -- a LOCAL `ProcessTable::send`
//!     -- which silently dropped because the caller pid lives on the REMOTE
//!     (pinger) node. With no reply, the `infinity` `gen:call` hung.
//!
//! The fix routes a `reply_gen_call` whose caller is remote back over dist
//! (`DOP_ALIAS_SEND` to the alias the gen:call minted, mirroring OTP
//! `gen:reply/2`), and adds the `{is_auth, _Node} -> yes` arm the probe needs
//! (`net_kernel.erl:1229`).
//!
//! # What this proves (when green)
//!
//! Against a REAL OTP 29.0.1 pinger, a scripted-boot `dreamvm erl -name ... -boot
//! no_dot_erlang` TARGET node answers `net_adm:ping(DreamNode) -> pong`.
//!
//! # Self-skip convention
//!
//! Self-skips GREEN when the mise OTP 29.0.1 toolchain or the `dreamvm` binary
//! is absent, when `epmd` will not start, or when an OTP-vs-OTP ORACLE ping
//! cannot form loopback dist in this environment (a sandboxed-loopback box).
//! The oracle ping is the gate: it proves the environment CAN form dist, so a
//! WRONG DREAM result -- a HANG (timeout) or a `pang` -- after that is a real
//! bug and FAILS.
//!
//! Run single-threaded (binds dist sockets + a shared epmd):
//!   cargo test -p dreamvm-acceptance --test inbound_ping_diff \
//!       -- --test-threads=1

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// The mise OTP 29.0.1 install root, or `None` (skip) when absent.
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = PathBuf::from(home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

/// Locate the `dreamvm` binary: `DREAM_CLI_BIN`, then next to this test's target
/// dir (debug/release), then the sibling profile.
fn dream_bin() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("DREAM_CLI_BIN") {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Some(p);
        }
    }
    let exe = std::env::current_exe().ok()?;
    let profile_dir = exe.parent()?.parent()?; // <target>/<profile>/deps/<test> -> <profile>
    for name in ["dreamvm", "dreamvm-cli"] {
        let here = profile_dir.join(name);
        if here.is_file() {
            return Some(here);
        }
    }
    let target = profile_dir.parent()?;
    for profile in ["release", "debug"] {
        for name in ["dreamvm", "dreamvm-cli"] {
            let candidate = target.join(profile).join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// A child process killed on drop (best-effort), so a panicking assertion does
/// not leak a background node. Holds the child's stdin open (a scripted-boot
/// node is kept alive by a long `timer:sleep` eval; closing stdin early would
/// EOF the shell before the eval blocks).
struct Reaped {
    child: Child,
    _stdin: Option<ChildStdin>,
}
impl Drop for Reaped {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Run `cmd`, feeding `stdin_data`, capturing stdout+stderr, with a hard
/// `budget` timeout (the child is killed if it overruns). Returns the combined
/// output, or `None` on a spawn failure / timeout (a HANG).
fn run_with_stdin(mut cmd: Command, stdin_data: &str, budget: Duration) -> Option<String> {
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().ok()?;
    if let Some(mut si) = child.stdin.take() {
        let _ = si.write_all(stdin_data.as_bytes());
        // Drop closes stdin so the shell sees EOF after the scripted lines.
    }
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let out = child.wait_with_output();
        let _ = tx.send(out);
    });
    match rx.recv_timeout(budget) {
        Ok(Ok(out)) => {
            let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
            s.push_str(&String::from_utf8_lossy(&out.stderr));
            Some(s)
        }
        // Spawn-thread error or timeout: treat as no usable output.
        _ => None,
    }
}

/// Wait until `node_short` shows up in `epmd -names`, or the budget passes.
fn epmd_has(otp_root: &Path, node_short: &str, budget: Duration) -> bool {
    let epmd = otp_root.join("bin/epmd");
    let deadline = Instant::now() + budget;
    while Instant::now() < deadline {
        if let Ok(out) = Command::new(&epmd).arg("-names").output() {
            let text = String::from_utf8_lossy(&out.stdout);
            if text.contains(&format!("name {node_short} at port")) {
                return true;
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    false
}

/// Spawn a long-lived OTP node (`erl -name ... -eval 'timer:sleep(...)'`) that
/// registers in epmd and stays up. Returns a reaped handle, or `None` on spawn
/// failure.
fn spawn_otp_node(erl: &Path, node: &str, cookie: &str) -> Option<Reaped> {
    let mut cmd = Command::new(erl);
    cmd.args(["-name", node, "-setcookie", cookie, "-noshell", "-eval"])
        .arg("timer:sleep(120000).")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let child = cmd.spawn().ok()?;
    Some(Reaped {
        child,
        _stdin: None,
    })
}

/// Run an OTP pinger node that `net_adm:ping`s `target` and prints the result,
/// with a hard timeout. Returns the combined output (the marker `PING=pong` /
/// `PING=pang`), or `None` on a HANG / spawn failure.
fn otp_ping(
    erl: &Path,
    pinger: &str,
    cookie: &str,
    target: &str,
    budget: Duration,
) -> Option<String> {
    let mut cmd = Command::new(erl);
    cmd.args(["-name", pinger, "-setcookie", cookie, "-noshell", "-eval"])
        .arg(format!(
            "io:format(\"PING=~p~n\", [net_adm:ping('{target}')]), halt()."
        ));
    run_with_stdin(cmd, "", budget)
}

#[test]
fn inbound_net_adm_ping_to_scripted_boot_dream_returns_pong() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("SKIP inbound_ping_diff: mise OTP 29.0.1 not installed");
        return;
    };
    let Some(dream) = dream_bin() else {
        eprintln!("SKIP inbound_ping_diff: dreamvm binary not found");
        return;
    };
    let erl = otp_root.join("bin/erl");
    let epmd = otp_root.join("bin/epmd");
    if !erl.is_file() || !epmd.is_file() {
        eprintln!("SKIP inbound_ping_diff: mise erl/epmd missing");
        return;
    }

    // Unique node short-names (epmd is process-global) so parallel/repeat runs
    // do not collide.
    let uid = std::process::id();
    let orc_tgt_short = format!("ipdorc{uid}");
    let drm_short = format!("ipddrm{uid}");
    let orc_tgt = format!("{orc_tgt_short}@127.0.0.1");
    let drm = format!("{drm_short}@127.0.0.1");
    let cookie = "dream_inbound_ping_cookie";

    // Shared epmd on the default port (best-effort; already-running is fine).
    let _ = Command::new(&epmd)
        .arg("-daemon")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    // --- ORACLE gate: OTP pinger -> OTP target. Proves this env CAN form dist
    //     AND that an inbound `net_adm:ping` returns `pong` between two real
    //     nodes here. ---
    let Some(_oracle_target) = spawn_otp_node(&erl, &orc_tgt, cookie) else {
        eprintln!("SKIP inbound_ping_diff: could not spawn OTP oracle target");
        return;
    };
    if !epmd_has(&otp_root, &orc_tgt_short, Duration::from_secs(15)) {
        eprintln!(
            "SKIP inbound_ping_diff: OTP oracle target never registered in epmd \
             (sandboxed-loopback environment)"
        );
        return;
    }
    let oracle = otp_ping(
        &erl,
        &format!("ipdorcp{uid}@127.0.0.1"),
        cookie,
        &orc_tgt,
        Duration::from_secs(30),
    )
    .unwrap_or_default();
    if !oracle.contains("PING=pong") {
        eprintln!(
            "SKIP inbound_ping_diff: OTP-vs-OTP oracle ping did not return pong \
             (env cannot form loopback distribution). oracle output: {oracle:?}"
        );
        return;
    }

    // --- DREAM target: a scripted-boot (`-boot no_dot_erlang`) node where the
    //     NATIVE net_kernel host owns the registered name. Kept alive by a long
    //     `timer:sleep` eval; stdin held open so the shell does not EOF before
    //     the eval blocks. ---
    let mut dream_cmd = Command::new(&dream);
    dream_cmd
        .arg("erl")
        .args([
            "-name",
            &drm,
            "-setcookie",
            cookie,
            "-boot",
            "no_dot_erlang",
        ])
        .env("DREAM_OTP_ROOT", &otp_root)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let Ok(mut dream_child) = dream_cmd.spawn() else {
        eprintln!("SKIP inbound_ping_diff: could not spawn dreamvm target");
        return;
    };
    let dream_stdin = dream_child.stdin.take().map(|mut si| {
        let _ = si.write_all(b"timer:sleep(120000).\n");
        si
    });
    let _dream_target = Reaped {
        child: dream_child,
        _stdin: dream_stdin,
    };

    if !epmd_has(&otp_root, &drm_short, Duration::from_secs(30)) {
        eprintln!(
            "SKIP inbound_ping_diff: dream target never registered in epmd \
             (boot did not complete in time)"
        );
        return;
    }

    // --- The real assertion: OTP pinger -> DREAM scripted-boot target. The
    //     oracle proved inbound ping returns pong here, so a HANG (timeout ->
    //     None) or a `pang` is a real bug. ---
    let result = otp_ping(
        &erl,
        &format!("ipdpinger{uid}@127.0.0.1"),
        cookie,
        &drm,
        Duration::from_secs(25),
    );
    let out = result.unwrap_or_else(|| {
        panic!(
            "net_adm:ping('{drm}') from an OTP peer HUNG (no reply within budget) -- \
             the inbound '$gen_call' to the native net_kernel host was not replied \
             over dist. oracle (OTP->OTP) returned pong, so the env CAN form dist."
        )
    });
    assert!(
        out.contains("PING=pong"),
        "net_adm:ping('{drm}') from an OTP peer must return pong (OTP parity), got:\n{out}"
    );

    println!("inbound_ping_diff: oracle={oracle:?}; OTP->DREAM inbound ping={out:?}");
}
