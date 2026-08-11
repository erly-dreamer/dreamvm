//! Differential: a node made distributed at RUNTIME can start a `slave` node
//! and call it.
//!
//! # The gap this closes
//!
//! `slave:start/3,5` decides how to qualify the host part by asking
//! `net_kernel:longnames/0` (`lib/stdlib/src/slave.erl`, `start/5`):
//!
//! ```erlang
//! Host = case net_kernel:longnames() of
//!            true    -> dns(Host0);
//!            false   -> strip_host_name(to_list(Host0));
//!            ignored -> exit(not_alive)
//!        end,
//! ```
//!
//! DREAM answered `net_kernel:longnames/0` from the BOOT command line only, so
//! a node that became distributed through `net_kernel:start/1,2` rather than
//! through `-name`/`-sname` reported `ignored` while `erlang:is_alive/0` was
//! already `true`. `slave:start/5` then took the `ignored` arm and exited
//! `not_alive` in about a millisecond.
//!
//! That exit is not contained. `test_server_node:do_start_node_slave/6`
//! (`lib/common_test/src/test_server_node.erl`) calls `slave:start/5` with no
//! catch, and `test_server_ctrl` calls `test_server_node:start_node/5` INLINE
//! from its `handle_call({start_node, ...}, ...)` clause
//! (`lib/common_test/src/test_server_ctrl.erl`). The exit therefore kills
//! `test_server_ctrl` and takes the whole Common Test run down at the first
//! case that starts a node the legacy way, which is why five upstream kernel
//! suites recorded a single `init_per_suite` verdict and nothing after it.
//!
//! # What this proves (when green)
//!
//! From inside a node that started NON-distributed and then called
//! `net_kernel:start([Name, shortnames])`:
//!
//!   * `net_kernel:longnames/0` reports `false` (the name domain actually in
//!     force), not `ignored`;
//!   * `slave:start/5` returns `{ok, Node}`; and
//!   * `rpc:call(Node, erlang, node, [])` answers with that node's own name,
//!     so the child booted, connected back to the master, and serves calls.
//!
//! DREAM's three values must equal the pinned OTP's three values.
//!
//! # Self-skip convention
//!
//! The ORACLE gate runs first: if the pinned OTP cannot itself start a `slave`
//! node in this environment (no loopback distribution, no spawnable child), the
//! test skips rather than reporting a DREAM defect. Once the oracle is green a
//! DREAM divergence is a real bug and fails.
//!
//! Run single-threaded (binds dist sockets and a private epmd):
//!   cargo test -p dreamvm-acceptance --test slave_start_diff -- --test-threads=1

mod harness;

use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use harness::{EpmdGuard, otp_executable, require_otp, run_command_with_input};

/// Locate the `dreamvm` binary: `DREAM_CLI_BIN`, then this test's own profile
/// directory, then the sibling profile.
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

/// The probe run through `-eval` on a node that boots WITHOUT `-name`/`-sname`.
///
/// The sequence is the corpus harness's own: bring distribution up at runtime
/// with `net_kernel:start([Name, shortnames])`, then take the legacy path.
/// `slave:start/5` is the arity `test_server_node:do_start_node_slave/6` calls,
/// with the emulator named explicitly so both engines spawn the same child.
///
/// The cookie is passed through `Args`, which `slave:mk_cmd/5` appends to the
/// child's command line. Without it the child would fall back to
/// `$HOME/.erlang.cookie` and be rejected by a master using a test cookie.
fn probe_expr(master: &str, slave: &str, cookie: &str) -> String {
    format!(
        "{{ok,_}} = net_kernel:start(['{master}', shortnames]), \
         L = net_kernel:longnames(), \
         {{ok,H}} = inet:gethostname(), \
         S = (catch slave:start(H, '{slave}', \"-setcookie {cookie}\", no_link, \"erl\")), \
         R = case S of {{ok,N}} -> rpc:call(N, erlang, node, []); _ -> no_node end, \
         io:format(\"LONGNAMES=~p SLAVE_OK=~p RPC=~p~n\", \
                   [L, element(1, S) =:= ok, R]), \
         case S of {{ok,N2}} -> catch slave:stop(N2); _ -> ok end, \
         halt(0)."
    )
}

/// Extract the single marker line the probe prints.
fn marker(output: &str) -> Option<&str> {
    output.lines().find(|line| line.starts_with("LONGNAMES="))
}

#[test]
fn runtime_started_node_starts_and_calls_a_slave_node() {
    let Some(otp) = require_otp("slave_start_diff") else {
        return;
    };
    let Some(dream) = dream_bin() else {
        eprintln!("SKIP slave_start_diff: dreamvm binary not found");
        return;
    };
    let erl = otp_executable(&otp, "erl");
    let erl_dir = erl.parent().map(std::path::Path::to_path_buf);
    let Some(erl_dir) = erl_dir else {
        eprintln!("SKIP slave_start_diff: cannot resolve the pinned OTP bin directory");
        return;
    };

    let Some(epmd_guard) = EpmdGuard::start() else {
        eprintln!("SKIP slave_start_diff: could not start private epmd");
        return;
    };
    let epmd_port = epmd_guard.port().to_string();

    // epmd is process-global, so the names carry the pid.
    let uid = std::process::id();
    let cookie = "dream_slave_start_cookie";

    // `slave` builds the child command from the emulator name it was handed, and
    // resolves it on PATH. Both engines therefore spawn the SAME pinned `erl`
    // child: the comparison is about the master, not about two different
    // children. The pinned bin directory goes first so a stale `erl` elsewhere
    // on the developer's PATH cannot be picked up.
    let path = match std::env::var_os("PATH") {
        Some(existing) => {
            let mut entries = vec![erl_dir.clone()];
            entries.extend(std::env::split_paths(&existing));
            std::env::join_paths(entries).ok()
        }
        None => Some(erl_dir.clone().into_os_string()),
    };
    let Some(path) = path else {
        eprintln!("SKIP slave_start_diff: could not build a PATH containing the pinned erl");
        return;
    };

    // --- ORACLE gate: the pinned OTP running the same probe. ---
    let mut oracle_cmd = Command::new(&erl);
    oracle_cmd
        .env("ERL_EPMD_PORT", &epmd_port)
        .env("PATH", &path)
        .args(["-setcookie", cookie, "-noshell", "-eval"])
        .arg(probe_expr(
            &format!("slvorc{uid}"),
            &format!("slvorcs{uid}"),
            cookie,
        ));
    let oracle =
        run_command_with_input(oracle_cmd, &[], Duration::from_secs(90)).unwrap_or_default();
    let Some(oracle_marker) = marker(&oracle) else {
        eprintln!(
            "SKIP slave_start_diff: the pinned OTP printed no marker line \
             (environment cannot run the probe). Output: {oracle:?}"
        );
        return;
    };
    if !oracle_marker.starts_with("LONGNAMES=false SLAVE_OK=true RPC=")
        || !oracle_marker.contains('@')
    {
        eprintln!(
            "SKIP slave_start_diff: the pinned OTP could not start a slave node here \
             (no loopback distribution or no spawnable child). Oracle: {oracle_marker:?}"
        );
        return;
    }

    // --- DREAM running the identical probe. ---
    let mut dream_cmd = Command::new(&dream);
    dream_cmd
        .arg("erl")
        .env("ERL_EPMD_PORT", &epmd_port)
        .env("PATH", &path)
        .env("DREAM_OTP_ROOT", otp.root())
        .args([
            "-setcookie",
            cookie,
            "-noshell",
            "-boot",
            "no_dot_erlang",
            "-eval",
        ])
        .arg(probe_expr(
            &format!("slvdrm{uid}"),
            &format!("slvdrms{uid}"),
            cookie,
        ));
    let dream_out =
        run_command_with_input(dream_cmd, &[], Duration::from_secs(120)).unwrap_or_default();
    let dream_marker = marker(&dream_out).unwrap_or_else(|| {
        panic!(
            "DREAM printed no marker line: a runtime-distributed node must reach \
             `slave:start/5` and report, got:\n{dream_out}"
        )
    });

    // Both markers name their own slave node, so compare the two fields that are
    // engine-independent and then the RPC answer against each engine's own name.
    let oracle_fields = oracle_marker
        .rsplit_once(" RPC=")
        .expect("oracle RPC field");
    let dream_fields = dream_marker.rsplit_once(" RPC=").expect("DREAM RPC field");
    assert_eq!(
        dream_fields.0, oracle_fields.0,
        "net_kernel:longnames/0 and slave:start/5 on a node made distributed by \
         net_kernel:start/1 must match the pinned OTP.\n  OTP:   {oracle_marker}\n  DREAM: {dream_marker}"
    );
    assert_eq!(
        dream_fields.1.trim_matches('\''),
        format!("slvdrms{uid}@{}", host_of(oracle_fields.1)),
        "the slave node DREAM started must answer rpc:call(Node, erlang, node, []) \
         with its own name.\n  OTP:   {oracle_marker}\n  DREAM: {dream_marker}"
    );

    println!("slave_start_diff: OTP {oracle_marker} | DREAM {dream_marker}");
}

/// The host part of a printed node atom such as `name@host` or `'name@host'`.
fn host_of(node_atom: &str) -> String {
    node_atom
        .trim_matches('\'')
        .rsplit_once('@')
        .map(|(_, host)| host.to_owned())
        .unwrap_or_default()
}
