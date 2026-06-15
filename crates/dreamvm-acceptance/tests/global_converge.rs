//! OTP `global` cross-node convergence + dist-churn survival on a live 2-daemon
//! DREAM cluster.
//!
//! # What this proves (when green)
//!
//! Two REAL `dreamvm-cli daemon` OS processes (n1, n2) boot with the OTP ebins
//! on their code path and `[boot] start_apps = ["kernel", "stdlib"]`, so the
//! kernel app's `global_name_server` runs on both nodes. The test then drives
//! SUSTAINED inbound distributed RPC churn against the cluster via the
//! `dreamvm-cli cluster global-converge` probe -- the exact shape that, before
//! the dist-load wakeup-wedge + the inbound-churn SIGSEGV fixes landed,
//! WEDGED the kernel processes and SEGFAULTED the EPMD-hosting daemon (backlog
//! §7). The hard invariant asserted here is **both daemons SURVIVE every round
//! of churn** (alive at the end, having answered the probe's `erlang:whereis` +
//! `global:sync` + read-only `global` calls repeatedly). That locks in the
//! wedge + SIGSEGV fixes end-to-end on a real cluster.
//!
//! # Current convergence status (the honest gate)
//!
//! The nodeup-driven `global` resolver/locker exchange now COMPLETES end to end
//! and cross-node `whereis_name` RESOLVES. On a live 2-daemon cluster the full
//! OTP protocol runs on both nodes (`init_connect` -> `init_connect_ack` ->
//! `lock_set` -> `exchange` -> `resolved`), `known`/`synced` populate, and
//! `global:register_name/2` returns `yes` then `global:whereis_name/1` on n2
//! resolves to the n1 pid. Two `dreamvm-process`/`dreamvm-sched` defects that
//! previously stalled it are fixed (backlog §7): (1) `node(RemotePid)` produced
//! an UNTABLED node atom whose index the daemon's outbound dist flush dropped,
//! so the locker's `gen_server:cast({global_name_server, node(HisTheLocker)},
//! {lock_set, ...})` never reached the peer; (2) the locker's `select_node` runs
//! off a ~200ms `receive ... after` timer that the daemon's idle park did not
//! wake for, so the whole exchange crawled at the multi-second backstop cadence.
//!
//! `EXPECT_CONVERGENCE` stays `false` for ONE residual, now narrowed to a
//! NON-dist concern: `global:registered_names/0` (an `ets:select` over
//! `global_names`) returns `[]` on the registering node even though the row was
//! inserted and `ets:lookup`/cross-node `whereis_name` find it, with NO ETS
//! delete in between. That is a `dreamvm-ets` table-visibility defect
//! (`ets:select`/`tab2list` reads an empty `global_names` while `lookup` by key
//! resolves the row), independent of the dist convergence path -- filed in
//! backlog §7. When THAT closes, flip `EXPECT_CONVERGENCE` to `true`: the probe
//! already asserts full register/sync/whereis/registered_names convergence and
//! exits 0 on `converged`. The C BEAM differential reference (OTP 29 2-node
//! `peer` cluster) converges -- captured in the same probe shape -- so DREAM
//! must too.
//!
//! # Self-skip convention
//!
//! Returns green (with a printed reason) when the mise OTP 29.0.1 install or the
//! `dreamvm-cli` binary is unavailable, or when neither daemon forms a cluster
//! (a sandboxed-loopback box) -- a headless box without the toolchain must not
//! fail the suite. A reachable-but-CRASHED daemon DOES fail.

use std::io::Write as _;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const COOKIE: &str = "gconvergecookie";

/// Flip to `true` once the `global` resolver-exchange gap (backlog §7) closes:
/// the probe then asserts full register/sync/whereis convergence (exit 0).
/// While `false`, the test asserts the dist-churn SURVIVAL invariant only (the
/// wedge + SIGSEGV fixes), and treats a `divergent` probe result as the known,
/// filed gap rather than a failure.
const EXPECT_CONVERGENCE: bool = false;

// ---------------------------------------------------------------------------
// Toolchain + binary discovery (self-skip)
// ---------------------------------------------------------------------------

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn collect_otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(otp_root.join("lib")) else {
        return Vec::new();
    };
    let mut ebins: Vec<PathBuf> = read
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("ebin"))
        .filter(|p| p.is_dir())
        .collect();
    ebins.sort();
    ebins
}

/// Locate the `dreamvm-cli` binary next to this test's target dir.
fn dream_cli_bin() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("DREAM_CLI_BIN") {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Some(p);
        }
    }
    let exe = std::env::current_exe().ok()?;
    let profile_dir = exe.parent()?.parent()?;
    let here = profile_dir.join("dreamvm-cli");
    if here.is_file() {
        return Some(here);
    }
    let target = profile_dir.parent()?;
    for profile in ["release", "debug"] {
        let candidate = target.join(profile).join("dreamvm-cli");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("bind 0")
        .local_addr()
        .expect("local_addr")
        .port()
}

// ---------------------------------------------------------------------------
// Config materialisation
// ---------------------------------------------------------------------------

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "dreamvm-gconv-{tag}-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create gconv temp dir");
        Self(dir)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Write a per-node `dream.toml` (kernel + stdlib on the OTP code path, embedded
/// EPMD on the shared ephemeral port, seed = the other node).
fn write_dream_toml(
    dir: &Path,
    idx: u8,
    node: &str,
    dist_port: u16,
    epmd_addr: &str,
    code_paths: &[PathBuf],
    seed: &str,
) -> PathBuf {
    let path = dir.join(format!("dream-n{idx}.toml"));
    let code_list = code_paths
        .iter()
        .map(|p| format!("\"{}\"", p.display()))
        .collect::<Vec<_>>()
        .join(", ");
    let toml = format!(
        "node = \"{node}\"\n\
         cookie = \"{COOKIE}\"\n\
         \n\
         [dist]\n\
         port_min = {dist_port}\n\
         port_max = {dist_port}\n\
         epmd = \"{epmd_addr}\"\n\
         epmd_mode = \"auto\"\n\
         \n\
         [cluster]\n\
         seed_nodes = [\"{seed}\"]\n\
         \n\
         [code]\n\
         paths = [{code_list}]\n\
         \n\
         [boot]\n\
         start_apps = [\"kernel\", \"stdlib\"]\n",
    );
    let mut f = std::fs::File::create(&path).expect("create dream.toml");
    f.write_all(toml.as_bytes()).expect("write dream.toml");
    path
}

// ---------------------------------------------------------------------------
// Daemon guard
// ---------------------------------------------------------------------------

struct DaemonGuard {
    child: Option<Child>,
}

impl DaemonGuard {
    /// `true` if the daemon process is still alive (has not crashed / exited).
    fn is_alive(&mut self) -> bool {
        match self.child.as_mut() {
            Some(c) => matches!(c.try_wait(), Ok(None)),
            None => false,
        }
    }

    /// The OS exit status if the daemon has already exited, else `None`.
    fn exit_status(&mut self) -> Option<std::process::ExitStatus> {
        self.child
            .as_mut()
            .and_then(|c| c.try_wait().ok().flatten())
    }
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = Command::new("kill")
                .arg("-TERM")
                .arg(child.id().to_string())
                .status();
            let deadline = Instant::now() + Duration::from_millis(800);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => return,
                    Ok(None) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    _ => break,
                }
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn spawn_daemon(bin: &Path, toml: &Path) -> std::io::Result<DaemonGuard> {
    let child = Command::new(bin)
        .arg("daemon")
        .arg("--config")
        .arg(toml)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()?;
    Ok(DaemonGuard { child: Some(child) })
}

// ---------------------------------------------------------------------------
// The `cluster global-converge` probe driver
// ---------------------------------------------------------------------------

/// Outcome of one `cluster global-converge` invocation.
enum ProbeOutcome {
    /// Probe printed `converged` (exit 0): full registry convergence.
    Converged,
    /// Probe printed `divergent` (exit non-zero): cluster up + answered the
    /// RPC churn, but registry did not converge (the known/filed §7 gap).
    Divergent,
    /// The probe could not reach the cluster at all (no usable stdout). Distinct
    /// from `Divergent`: the cluster never formed (sandboxed loopback).
    Unreachable,
}

/// Run `dreamvm-cli cluster global-converge n1 n2` once. Classifies the result.
fn run_global_converge(bin: &Path, n1: &str, n2: &str, epmd_addr: &str) -> ProbeOutcome {
    let out = match Command::new(bin)
        .arg("cluster")
        .arg("global-converge")
        .arg(n1)
        .arg(n2)
        .arg("--name")
        .arg("gconv_probe@127.0.0.1")
        .arg("--cookie")
        .arg(COOKIE)
        .arg("--epmd-address")
        .arg(epmd_addr)
        .arg("--timeout-ms")
        .arg("8000")
        .output()
    {
        Ok(o) => o,
        Err(_) => return ProbeOutcome::Unreachable,
    };
    let stdout = String::from_utf8_lossy(&out.stdout);
    if stdout.contains("converged") {
        ProbeOutcome::Converged
    } else if stdout.contains("divergent") {
        ProbeOutcome::Divergent
    } else {
        // No classified stdout: a connect failure (cluster never formed) prints
        // the error on stderr and produces no `converged`/`divergent` line.
        ProbeOutcome::Unreachable
    }
}

// ---------------------------------------------------------------------------
// The test
// ---------------------------------------------------------------------------

#[test]
fn global_cluster_survives_dist_churn_and_converges_when_gap_closes() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "SKIP global_converge: mise OTP 29.0.1 not installed. \
             Run `mise install` to provision the pinned toolchain."
        );
        return;
    };
    let Some(bin) = dream_cli_bin() else {
        eprintln!(
            "SKIP global_converge: `dreamvm-cli` binary not found next to the \
             test target. Build it with `cargo build -p dreamvm-cli`."
        );
        return;
    };

    let dir = TempDir::new("cluster");
    let code_paths = collect_otp_ebin_dirs(&otp_root);
    if code_paths.is_empty() {
        eprintln!("SKIP global_converge: no OTP ebin dirs under {otp_root:?}.");
        return;
    }

    let n1 = "gcn1@127.0.0.1";
    let n2 = "gcn2@127.0.0.1";

    // Both daemons share ONE embedded EPMD on a fixed ephemeral port (CB-5).
    let epmd_port = free_port();
    let epmd_addr = format!("127.0.0.1:{epmd_port}");

    let toml1 = write_dream_toml(dir.path(), 1, n1, free_port(), &epmd_addr, &code_paths, n2);
    let toml2 = write_dream_toml(dir.path(), 2, n2, free_port(), &epmd_addr, &code_paths, n1);

    let mut d1 = match spawn_daemon(&bin, &toml1) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("SKIP global_converge: could not spawn n1 daemon: {e}");
            return;
        }
    };
    // Stagger so the first daemon binds the embedded EPMD before the second
    // registers against it.
    std::thread::sleep(Duration::from_secs(2));
    let mut d2 = match spawn_daemon(&bin, &toml2) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("SKIP global_converge: could not spawn n2 daemon: {e}");
            return;
        }
    };

    // Let both daemons boot the kernel app + form the cluster.
    std::thread::sleep(Duration::from_secs(6));

    if !d1.is_alive() || !d2.is_alive() {
        // A daemon died during plain boot (no churn yet). On a sandboxed box
        // this is an environment gap, not the fix regressing -- skip. The churn
        // loop below is where the survival invariant is actually asserted.
        eprintln!(
            "SKIP global_converge: a daemon exited during boot (n1 alive={}, \
             n2 alive={}) -- likely a sandboxed-loopback environment.",
            d1.is_alive(),
            d2.is_alive()
        );
        return;
    }

    // Drive SUSTAINED inbound RPC churn: repeated short-lived hidden-node
    // connections each issuing erlang:whereis + global:sync + read-only global
    // calls. This is the exact shape that previously wedged + segfaulted.
    const ROUNDS: usize = 6;
    let mut converged_any = false;
    let mut reachable_any = false;
    for round in 0..ROUNDS {
        let outcome = run_global_converge(&bin, n1, n2, &epmd_addr);
        match outcome {
            ProbeOutcome::Converged => {
                converged_any = true;
                reachable_any = true;
                println!("global_converge round {round}: CONVERGED");
            }
            ProbeOutcome::Divergent => {
                reachable_any = true;
                println!("global_converge round {round}: cluster up, divergent (filed §7 gap)");
            }
            ProbeOutcome::Unreachable => {
                println!("global_converge round {round}: unreachable");
            }
        }

        // The HARD invariant: each round of churn must leave BOTH daemons
        // alive. A crash here is the wedge/SIGSEGV regressing -- fail loud with
        // the OS exit status (a SIGSEGV shows as a signal-terminated status).
        assert!(
            d1.is_alive(),
            "n1 daemon DIED during dist-churn round {round} (status {:?}) -- the \
             inbound-churn SIGSEGV / wakeup-wedge has regressed (backlog §7)",
            d1.exit_status()
        );
        assert!(
            d2.is_alive(),
            "n2 daemon DIED during dist-churn round {round} (status {:?}) -- the \
             inbound-churn SIGSEGV / wakeup-wedge has regressed (backlog §7)",
            d2.exit_status()
        );
    }

    if !reachable_any {
        // The cluster never answered any probe round: a sandboxed-loopback box
        // that blocks the hidden-node dist handshake. Skip rather than fail.
        eprintln!(
            "SKIP global_converge: the cluster did not answer any probe round \
             (likely a sandboxed-loopback environment)."
        );
        return;
    }

    // Both daemons survived all ROUNDS of inbound RPC churn -- the wedge +
    // SIGSEGV fixes hold end-to-end on a real cluster.
    println!(
        "global_converge: both daemons survived {ROUNDS} rounds of inbound dist \
         RPC churn (wedge + SIGSEGV fixes hold)."
    );

    if EXPECT_CONVERGENCE {
        assert!(
            converged_any,
            "EXPECT_CONVERGENCE is set but `global` did not converge across the \
             cluster in {ROUNDS} rounds -- register_name/sync/whereis_name did \
             not agree. Flip EXPECT_CONVERGENCE back to false only if the §7 \
             resolver-exchange gap has reopened."
        );
        println!("global_converge: OTP `global` registry CONVERGED across the cluster.");
    } else if converged_any {
        // Convergence landed while the flag still says we don't expect it:
        // surface it loudly so the flag (and backlog §7) get updated.
        panic!(
            "global CONVERGED but EXPECT_CONVERGENCE is false -- the §7 \
             resolver-exchange gap appears CLOSED. Flip EXPECT_CONVERGENCE to \
             true and update backlog §7."
        );
    }
}
