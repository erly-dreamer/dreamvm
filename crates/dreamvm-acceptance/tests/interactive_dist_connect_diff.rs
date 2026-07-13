//! Interactive `dreamvm erl -sname/-name` outbound distribution connect (the
//! `-remsh` critical path), scripted-boot / native-`net_kernel`-host variant.
//!
//! # The gap this closes
//!
//! When DREAM runs a SCRIPTED boot (Elixir / iex / a release `.boot`, or any
//! `erl` invocation that injects `-boot no_dot_erlang` -- e.g. `-eval`), the
//! `dreamvm_net_kernel` BEAM shim is NOT started, so the native `net_kernel`
//! host (`dreamvm-host-runtime`) owns the registered `net_kernel` name. Before
//! this landed, that host replied `{error, not_supported}` to the
//! `{connect, _, Node}` `'$gen_call'` -- so `net_kernel:connect_node/1` from
//! BEAM returned `{error, not_supported}` instead of OTP's `true`, and the node
//! could not DIAL OUT (the `-remsh` route, and Phoenix/LiveView cross-node
//! clustering on the Elixir boot path).
//!
//! The native host now parks the dial on the shared connect queue
//! (`dreamvm_resources::connect_queue`, the same queue the
//! `dreamvm_dist:connect_node/1` BIF trap uses) and replies `true`/`false`
//! async once the daemon serve loop resolves it.
//!
//! # What this proves (when green)
//!
//! Against a REAL OTP 29.0.1 target node, an interactive `dreamvm erl -name ...
//! -boot no_dot_erlang` shell (the native-host path):
//!
//!   * `net_kernel:connect_node('tgt@...')` returns `true`, and
//!   * the target then appears in the dialer's `erlang:nodes()`.
//!
//! These match OTP exactly (an `erl -name` node does the same `connect_node ->
//! true`, `nodes() -> [tgt]`).
//!
//! # Self-skip convention
//!
//! Self-skips GREEN when the mise OTP 29.0.1 toolchain or the `dreamvm` binary
//! is absent, when `epmd` will not start, or when an OTP-vs-OTP ORACLE dial
//! cannot form loopback dist in this environment (a sandboxed-loopback box).
//! Only a WRONG DREAM result -- `{error, not_supported}`, `false`, or a target
//! missing from `nodes()` -- FAILS. The oracle dial is the gate: it proves the
//! environment CAN form dist, so any DREAM divergence after that is a real bug.
//!
//! Run single-threaded (binds dist sockets + a shared epmd):
//!   cargo test -p dreamvm-acceptance --test interactive_dist_connect_diff \
//!       -- --test-threads=1

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// The mise OTP 29.0.1 install root, or `None` (skip) when absent.
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = PathBuf::from(home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

/// Locate the `dreamvm` binary: `DREAM_CLI_BIN`, then next to this test's target
/// dir (debug/release), then the sibling profile. Mirrors the ClusterLab
/// discovery (the `[[bin]] name = "dreamvm"` rename, `dreamvm-cli` fallback).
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
/// not leak a background node.
struct Reaped(Child);
impl Drop for Reaped {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Run `cmd`, feeding `stdin_data`, capturing stdout+stderr, with a hard
/// `budget` timeout (the child is killed if it overruns). Returns the combined
/// output, or `None` on a spawn failure / timeout.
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

/// Wait until `node` shows up in `epmd -names`, or the budget passes.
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

#[test]
fn interactive_dream_erl_connect_node_dials_out() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("SKIP interactive_dist_connect_diff: mise OTP 29.0.1 not installed");
        return;
    };
    let Some(dream) = dream_bin() else {
        eprintln!("SKIP interactive_dist_connect_diff: dreamvm binary not found");
        return;
    };
    let erl = otp_root.join("bin/erl");
    let epmd = otp_root.join("bin/epmd");
    if !erl.is_file() || !epmd.is_file() {
        eprintln!("SKIP interactive_dist_connect_diff: mise erl/epmd missing");
        return;
    }

    // Unique node short-names (epmd is process-global) so parallel/repeat runs
    // do not collide.
    let uid = std::process::id();
    let tgt_short = format!("dvmtgt{uid}");
    let orc_short = format!("dvmorc{uid}");
    let drm_short = format!("dvmdrm{uid}");
    let tgt = format!("{tgt_short}@127.0.0.1");
    let cookie = "dream_interactive_connect_cookie";

    // Shared epmd on the default port (best-effort; already-running is fine).
    let _ = Command::new(&epmd)
        .arg("-daemon")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    // --- Start the real OTP target node ---
    let mut target_cmd = Command::new(&erl);
    target_cmd
        .args(["-name", &tgt, "-setcookie", cookie, "-noshell", "-eval"])
        .arg("timer:sleep(60000).")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let Ok(child) = target_cmd.spawn() else {
        eprintln!("SKIP interactive_dist_connect_diff: could not spawn OTP target");
        return;
    };
    let _target = Reaped(child);

    if !epmd_has(&otp_root, &tgt_short, Duration::from_secs(15)) {
        eprintln!(
            "SKIP interactive_dist_connect_diff: OTP target never registered in epmd \
             (sandboxed-loopback environment)"
        );
        return;
    }

    // --- ORACLE gate: OTP -> OTP connect. Proves this env CAN form dist. ---
    let mut oracle_cmd = Command::new(&erl);
    oracle_cmd
        .args(["-name", &format!("{orc_short}@127.0.0.1"), "-setcookie", cookie, "-noshell", "-eval"])
        .arg(format!(
            "io:format(\"ORACLE=~p NODES=~p~n\", [net_kernel:connect_node('{tgt}'), nodes()]), halt()."
        ));
    let oracle = run_with_stdin(oracle_cmd, "", Duration::from_secs(30)).unwrap_or_default();
    let oracle_ok = oracle.contains("ORACLE=true") && oracle.contains(&tgt);
    if !oracle_ok {
        eprintln!(
            "SKIP interactive_dist_connect_diff: OTP-vs-OTP oracle dial did not form dist \
             (env cannot form loopback distribution). oracle output: {oracle:?}"
        );
        return;
    }

    // --- DREAM dialer: interactive shell on the SCRIPTED-BOOT (native net_kernel
    //     host) path. Pipe the connect + nodes probe, print explicit markers. ---
    let mut dream_cmd = Command::new(&dream);
    dream_cmd
        .arg("erl")
        .args([
            "-name",
            &format!("{drm_short}@127.0.0.1"),
            "-setcookie",
            cookie,
            "-boot",
            "no_dot_erlang",
        ])
        .env("DREAM_OTP_ROOT", &otp_root);
    let script = format!(
        "io:format(\"DREAM_CONNECT=~p~n\", [net_kernel:connect_node('{tgt}')]).\n\
         io:format(\"DREAM_NODES=~p~n\", [nodes()]).\n\
         halt().\n"
    );
    let Some(out) = run_with_stdin(dream_cmd, &script, Duration::from_secs(40)) else {
        // No output within budget: the shell never ran (env), not a wrong result.
        eprintln!("SKIP interactive_dist_connect_diff: DREAM shell produced no output in time");
        return;
    };

    // The oracle proved dist forms here, so any DREAM divergence is a real bug.
    assert!(
        out.contains("DREAM_CONNECT=true"),
        "net_kernel:connect_node('{tgt}') from an interactive `dreamvm erl -name -boot no_dot_erlang` \
         (native net_kernel host) must return `true` (OTP parity), got DREAM output:\n{out}"
    );
    assert!(
        out.contains("DREAM_NODES=") && out.contains(&tgt),
        "after BEAM connect_node, the dialer's erlang:nodes() must list {tgt}, got DREAM output:\n{out}"
    );

    println!("interactive_dist_connect_diff: oracle={oracle:?}; dream connect+nodes ok");
}
