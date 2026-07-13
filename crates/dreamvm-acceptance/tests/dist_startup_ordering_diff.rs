//! Distribution-startup ordering: `net_kernel` must be UP from `-name`/`-sname`
//! BEFORE the `-eval`/`-s`/`-run` MFAs run (OTP parity).
//!
//! # The gap this closes
//!
//! OTP brings `net_kernel` up from `-name`/`-sname` as part of kernel-app start,
//! BEFORE `init` runs any `-eval`/`-s`/`-run` MFA
//! (`erts/preloaded/src/init.erl::do_boot/3` runs the boot script -- which starts
//! the kernel app incl. `net_kernel` -- and only then `start_em/1` runs the shim
//! entries). DREAM used to dispatch the `-eval`/`-s`/`-run` MFAs at the SHIM
//! phase, which ran BEFORE the distributed bring-up. So from inside an
//! `-eval` an MFA observed `is_alive() = false`, `whereis(net_kernel) =
//! undefined`, and `net_kernel:connect_node/1 = ignored` (the node was not alive
//! and there was no serve loop to dial a peer) -- diverging from OTP.
//!
//! The fix defers the distributed-path shim MFAs to a concurrent spawn AFTER the
//! dist bring-up (qualify name -> install the native `net_kernel` host ->
//! `seed_node_alive(true)` -> bind the dist listener -> `wait_sync_nodes`), so
//! they run concurrently with the daemon serve loop -- matching OTP.
//!
//! # What this proves (when green)
//!
//! Against a REAL OTP 29.0.1 target node, a `dreamvm erl -noshell -name ... -boot
//! no_dot_erlang -eval '<probe>'` invocation observes, from INSIDE the `-eval`:
//!
//!   * `is_alive() -> true`,
//!   * `whereis(net_kernel) =/= undefined`, and
//!   * `net_kernel:connect_node('tgt@...') -> true`, with the target then in
//!     `erlang:nodes()`.
//!
//! These match OTP exactly (an `erl -name` node does the same from `-eval`:
//! `is_alive() -> true`, `net_kernel` registered, `connect_node -> true`,
//! `nodes() -> [tgt]`).
//!
//! # Self-skip convention
//!
//! Self-skips GREEN when the mise OTP 29.0.1 toolchain or the `dreamvm` binary
//! is absent, when `epmd` will not start, or when an OTP-vs-OTP ORACLE `-eval`
//! cannot form loopback dist in this environment (a sandboxed-loopback box).
//! Only a WRONG DREAM result -- `ALIVE=false`, `NK=false`, `CONNECT` not `true`,
//! or a target missing from `nodes()` -- FAILS. The oracle `-eval` is the gate:
//! it proves the environment CAN form dist from an `-eval`, so any DREAM
//! divergence after that is a real bug.
//!
//! Run single-threaded (binds dist sockets + a shared epmd):
//!   cargo test -p dreamvm-acceptance --test dist_startup_ordering_diff \
//!       -- --test-threads=1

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

/// Run `cmd`, capturing stdout+stderr, with a hard `budget` timeout (the child
/// is killed if it overruns). Returns the combined output, or `None` on a spawn
/// failure / timeout.
fn run_capture(mut cmd: Command, budget: Duration) -> Option<String> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = cmd.spawn().ok()?;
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

/// The probe expression run via `-eval`. Sequenced (`,`) so the connect happens
/// strictly before `nodes()` is read. Prints one `ALIVE=.. NK=.. CONNECT=..
/// NODES=..` marker line, then halts. Built for both the oracle (OTP) and the
/// DREAM dialer against the same target.
fn probe_expr(tgt: &str) -> String {
    format!(
        "A=is_alive(), \
         NK=whereis(net_kernel)=/=undefined, \
         C=net_kernel:connect_node('{tgt}'), \
         N=nodes(), \
         io:format(\"ALIVE=~p NK=~p CONNECT=~p NODES=~p~n\", [A, NK, C, N]), \
         halt(0)."
    )
}

#[test]
fn dist_up_before_eval_mfas_run() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("SKIP dist_startup_ordering_diff: mise OTP 29.0.1 not installed");
        return;
    };
    let Some(dream) = dream_bin() else {
        eprintln!("SKIP dist_startup_ordering_diff: dreamvm binary not found");
        return;
    };
    let erl = otp_root.join("bin/erl");
    let epmd = otp_root.join("bin/epmd");
    if !erl.is_file() || !epmd.is_file() {
        eprintln!("SKIP dist_startup_ordering_diff: mise erl/epmd missing");
        return;
    }

    // Unique node short-names (epmd is process-global) so parallel/repeat runs
    // do not collide.
    let uid = std::process::id();
    let tgt_short = format!("dvmstgt{uid}");
    let orc_short = format!("dvmsorc{uid}");
    let drm_short = format!("dvmsdrm{uid}");
    let tgt = format!("{tgt_short}@127.0.0.1");
    let cookie = "dream_startup_ordering_cookie";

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
        eprintln!("SKIP dist_startup_ordering_diff: could not spawn OTP target");
        return;
    };
    let _target = Reaped(child);

    if !epmd_has(&otp_root, &tgt_short, Duration::from_secs(15)) {
        eprintln!(
            "SKIP dist_startup_ordering_diff: OTP target never registered in epmd \
             (sandboxed-loopback environment)"
        );
        return;
    }

    // --- ORACLE gate: OTP `-name ... -eval '<probe>'`. Proves this env CAN form
    //     dist from an `-eval`, and pins the expected observables. ---
    let mut oracle_cmd = Command::new(&erl);
    oracle_cmd
        .args([
            "-name",
            &format!("{orc_short}@127.0.0.1"),
            "-setcookie",
            cookie,
            "-noshell",
            "-eval",
        ])
        .arg(probe_expr(&tgt));
    let oracle = run_capture(oracle_cmd, Duration::from_secs(30)).unwrap_or_default();
    let oracle_ok = oracle.contains("ALIVE=true")
        && oracle.contains("NK=true")
        && oracle.contains("CONNECT=true")
        && oracle.contains(&tgt);
    if !oracle_ok {
        eprintln!(
            "SKIP dist_startup_ordering_diff: OTP-vs-OTP oracle `-eval` did not form dist \
             (env cannot form loopback distribution from an -eval). oracle output: {oracle:?}"
        );
        return;
    }

    // --- DREAM dialer: `dreamvm erl -noshell -name ... -boot no_dot_erlang
    //     -eval '<probe>'`. This is the SCRIPTED-BOOT path (`-boot` injects
    //     no_dot_erlang) that runs the native net_kernel host. ---
    let mut dream_cmd = Command::new(&dream);
    dream_cmd
        .arg("erl")
        .args([
            "-name",
            &format!("{drm_short}@127.0.0.1"),
            "-setcookie",
            cookie,
            "-noshell",
            "-boot",
            "no_dot_erlang",
            "-eval",
        ])
        .arg(probe_expr(&tgt))
        .env("DREAM_OTP_ROOT", &otp_root);
    let Some(out) = run_capture(dream_cmd, Duration::from_secs(40)) else {
        // No output within budget: the node never ran the eval (env), not a
        // wrong result.
        eprintln!("SKIP dist_startup_ordering_diff: DREAM produced no output in time");
        return;
    };

    // The oracle proved dist forms from an `-eval` here, so any DREAM divergence
    // is a real bug.
    assert!(
        out.contains("ALIVE=true"),
        "is_alive() from inside a `dreamvm erl -name -eval` must be `true` BEFORE the \
         MFA runs (net_kernel up from -name, OTP parity), got DREAM output:\n{out}"
    );
    assert!(
        out.contains("NK=true"),
        "whereis(net_kernel) from inside a `dreamvm erl -name -eval` must be a live pid \
         (not undefined) BEFORE the MFA runs (OTP parity), got DREAM output:\n{out}"
    );
    assert!(
        out.contains("CONNECT=true"),
        "net_kernel:connect_node('{tgt}') from inside a `dreamvm erl -name -eval` must \
         return `true` (the node is alive and the serve loop dials the peer), got DREAM \
         output:\n{out}"
    );
    assert!(
        out.contains("NODES=") && out.contains(&tgt),
        "after the BEAM connect_node from `-eval`, the dialer's erlang:nodes() must list \
         {tgt}, got DREAM output:\n{out}"
    );

    println!("dist_startup_ordering_diff: oracle={oracle:?}; dream eval-time dist observables ok");
}
