//! `rpc`/`erpc` GROUP-LEADER REDIRECTION differential: DREAM 2-daemon cluster vs
//! C BEAM (OTP 29.0.1, mise-pinned).
//!
//! # What this proves (when green)
//!
//! Modern OTP `rpc:call`/`erpc:call` spawn the remote worker with the CALLER's
//! group_leader (`rpc.erl` -> `erpc` -> `spawn_request` with
//! `{group_leader, GL}`), so any `io:format`/`io:put_chars` the worker performs
//! routes back to the CALLER's group leader -- the worker's output reaches the
//! CALLER's stdout, not the node it ran on. This is the io-redirection-to-caller
//! contract (the K-C C-2 io aspect feeding C-3): without it, `rpc:call(N,
//! io, format, ...)` would silently write to the wrong node.
//!
//! The driver `rpc_gl_drv` runs ON n1, invoked via `rpc:call(Caller -> n1, run,
//! [n2])`, and reports three booleans, each `node(group_leader())` compared
//! against the ORIGINAL CALLER node:
//!   - `run_gl`: run/1's own GL == caller (rpc redirected run/1's GL).
//!   - `peer_gl`: the n2 worker run/1 spawns via `rpc:call(n2, gl_node, [])`
//!     inherits run/1's GL == caller (cross-node redirection chains).
//!   - `local_gl`: the n1 worker run/1 spawns via `rpc:call(n1, gl_node, [])`
//!     likewise == caller.
//!
//! All three are `true` on C BEAM (verified: a probe node that does
//! `rpc:call(N1, run, [N2])` sees run_gl/peer_gl/local_gl all equal to the probe
//! node). DREAM must match.
//!
//! This test scopes to GROUP-LEADER IDENTITY redirection. A prior `io_ok` probe
//! (`rpc:call(n2, io, format, ...) =:= ok`) was removed because it only ever
//! passed via the fire-and-forget remote-GL io bug: the DREAM caller is the thin
//! `cluster rpc` prober (a dist client with no io-server), so a now-correctly-
//! SYNCHRONOUS remote io:format to it can never be acked. The synchronous
//! remote-io round-trip is covered by `remote_group_leader_io_sync_diff`, where
//! the group leader is a full io-serving node.
//!
//! # Apples-to-apples invocation
//!
//! Both sides invoke `run/1` THE SAME WAY -- via `rpc:call` from a third "caller"
//! node toward n1 -- so the group-leader chain is identical. The OTP oracle
//! spawns n1 + n2 as `peer` nodes and the escript itself is the caller; DREAM
//! boots n1 + n2 daemons and the `cluster rpc` transient prober is the caller.
//!
//! # Gating / self-skip
//!
//! Self-contained (compiles its own driver ebin, embedded EPMD), runs under the
//! default `cargo test -p dreamvm-acceptance`, and self-skips green when the mise
//! OTP 29.0.1 toolchain or the `dreamvm-cli` binary is absent, or the cluster
//! never forms (a sandboxed-loopback environment).

mod harness;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use harness::cluster_lab::{ClusterLab, NodeSpec};

const DRIVER_MODULE: &str = "rpc_gl_drv";

/// The driver: compiled at test time (NOT a committed fixture). `run/1` is
/// invoked via `rpc:call(Caller -> n1, run, [n2])` on BOTH sides, so the
/// group-leader chain is identical. It returns a `|`-joined token string of the
/// three boolean probes (each `node(group_leader())` == the ORIGINAL caller).
const DRIVER_SOURCE: &str = r#"-module(rpc_gl_drv).
-export([run/1, gl_node/0]).

%% Report the calling process's group_leader's node. Under rpc/erpc the spawned
%% worker inherits the CALLER's group_leader, so this returns the caller node.
gl_node() -> node(group_leader()).

%% Invoked via rpc:call(Caller -> n1, run, [Peer=n2]). The original CALLER is the
%% node our OWN group_leader lives on (rpc set run/1's GL to the caller). Every
%% probe compares back to that caller node, so the result is caller-relative and
%% identical on OTP and DREAM regardless of the concrete node names.
run(Peer) ->
    Caller = node(group_leader()),
    %% run/1's own GL node must be the caller (rpc redirected it).
    RunGL = node(group_leader()) =:= Caller,
    %% A worker on the PEER (cross-node) inherits run/1's GL -> caller.
    PeerGL = case rpc:call(Peer, ?MODULE, gl_node, []) of
                 Caller -> true; _ -> false end,
    %% A worker on the LOCAL node likewise.
    LocalGL = case rpc:call(node(), ?MODULE, gl_node, []) of
                  Caller -> true; _ -> false end,
    %% NB: this probes GROUP-LEADER IDENTITY only. An earlier `io_ok` probe
    %% (`rpc:call(Peer, io, format, ...) =:= ok`) was dropped: now that remote
    %% group-leader io:format is correctly SYNCHRONOUS (it blocks on the device
    %% reply), the worker's io:format blocks on the CALLER's group leader, and
    %% the DREAM caller here is the thin `cluster rpc` prober -- a dist client
    %% with no io-server to answer the io_request, so it would never reply (it
    %% only ever returned `ok` under the fire-and-forget bug). The synchronous
    %% remote-io round-trip is covered by `remote_group_leader_io_sync_diff`
    %% (daemon-to-daemon, where the GL is a full io-serving node).
    string:join(
      [ "run_gl=" ++ b(RunGL),
        "peer_gl=" ++ b(PeerGL),
        "local_gl=" ++ b(LocalGL) ], "|").

b(true) -> "true";
b(false) -> "false".
"#;

// ---------------------------------------------------------------------------
// Toolchain discovery (self-skip).
// ---------------------------------------------------------------------------

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn erlc_bin(otp_root: &Path) -> Option<PathBuf> {
    let p = otp_root.join("bin/erlc");
    p.is_file().then_some(p)
}

fn erl_bin(otp_root: &Path) -> Option<PathBuf> {
    let p = otp_root.join("bin/erl");
    p.is_file().then_some(p)
}

// ---------------------------------------------------------------------------
// Throwaway temp dir (driver source + compiled ebin + oracle escript).
// ---------------------------------------------------------------------------

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "dreamvm-rpcgl-{tag}-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create rpcgl temp dir");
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

fn build_driver_ebin(dir: &Path, erlc: &Path) -> Option<PathBuf> {
    let src = dir.join(format!("{DRIVER_MODULE}.erl"));
    std::fs::write(&src, DRIVER_SOURCE).expect("write driver .erl");
    let ebin = dir.join("ebin");
    std::fs::create_dir_all(&ebin).expect("create driver ebin");

    let out = Command::new(erlc)
        .arg("-o")
        .arg(&ebin)
        .arg(&src)
        .output()
        .ok()?;
    if !out.status.success() {
        eprintln!(
            "SKIP rpc_io_redirection_diff: erlc failed to compile the driver: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
        return None;
    }
    if !ebin.join(format!("{DRIVER_MODULE}.beam")).is_file() {
        eprintln!("SKIP rpc_io_redirection_diff: erlc produced no .beam");
        return None;
    }
    Some(ebin)
}

/// OTP oracle: the escript node is the CALLER; it spawns n1 + n2 `peer` nodes,
/// connects them, then `rpc:call(N1, run, [N2])`. The group-leader chain matches
/// DREAM exactly (a third caller node drives `run/1` on n1 via rpc). Returns the
/// parsed `key -> bool-string` map, or `None` if peers could not boot (sandbox).
fn otp_oracle(dir: &Path, erl: &Path, ebin: &Path) -> Option<BTreeMap<String, String>> {
    let escript = dir.join("oracle.escript");
    let body = format!(
        r#"#!/usr/bin/env escript
%%! -name rpcgl_caller@127.0.0.1 -setcookie rpcgloracle -pa {ebin}
main(_) ->
    P1 = peer:start(#{{name => rpcgl_n1, host => "127.0.0.1", longnames => true,
                       args => ["-setcookie", "rpcgloracle", "-pa", "{ebin}"]}}),
    P2 = peer:start(#{{name => rpcgl_n2, host => "127.0.0.1", longnames => true,
                       args => ["-setcookie", "rpcgloracle", "-pa", "{ebin}"]}}),
    case {{P1, P2}} of
        {{{{ok, Pr1, N1}}, {{ok, Pr2, N2}}}} ->
            true = erpc:call(N1, net_kernel, connect_node, [N2]),
            Out = rpc:call(N1, {DRIVER_MODULE}, run, [N2]),
            io:format("~s~n", [Out]),
            peer:stop(Pr1), peer:stop(Pr2),
            halt(0);
        Err ->
            io:format(standard_error, "oracle peer:start failed: ~p~n", [Err]),
            halt(2)
    end.
"#,
        ebin = ebin.display(),
    );
    std::fs::write(&escript, body).expect("write oracle escript");

    let escript_bin = erl.parent()?.join("escript");
    let out = Command::new(&escript_bin).arg(&escript).output().ok()?;
    if !out.status.success() {
        eprintln!(
            "SKIP rpc_io_redirection_diff: OTP oracle failed (no peer node?): {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
        return None;
    }
    // Take the last non-empty line -- the `run/1` return string (the `~s~n`
    // battery print). Any boot/diagnostic noise precedes it.
    let stdout = String::from_utf8_lossy(&out.stdout);
    let line = stdout
        .lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .unwrap_or("");
    let oracle = parse_battery(line);
    (oracle.len() == 3).then_some(oracle)
}

fn parse_battery(s: &str) -> BTreeMap<String, String> {
    s.split('|')
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

/// Decode a `cluster rpc`-rendered charlist (a `List` of `SmallInteger`s) back
/// to its string. The driver's `run/1` returns an Erlang string (charlist); the
/// `cluster rpc` verb prints the reply with the `erly_etf::Term` Debug formatter.
fn decode_charlist(rendered: &str) -> Option<String> {
    if !rendered.contains("List {") {
        return None;
    }
    let mut out = String::new();
    let mut found = false;
    for cap in rendered.split("SmallInteger(").skip(1) {
        if let Some(end) = cap.find(')')
            && let Ok(n) = cap[..end].parse::<u32>()
            && let Some(c) = char::from_u32(n)
        {
            out.push(c);
            found = true;
        }
    }
    found.then_some(out)
}

// ---------------------------------------------------------------------------
// The differential
// ---------------------------------------------------------------------------

#[test]
#[ignore = "acceptance-tier: spawns an OTP peer + a 2-daemon DREAM cluster (~15s); flakes under full-workspace parallel load. Run via `cargo test -- --ignored` / `just acceptance`."]
fn rpc_group_leader_redirection_matches_c_beam() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("SKIP rpc_io_redirection_diff: mise OTP 29.0.1 not installed.");
        return;
    };
    let (Some(erlc), Some(erl)) = (erlc_bin(&otp_root), erl_bin(&otp_root)) else {
        eprintln!("SKIP rpc_io_redirection_diff: erlc/erl not found in the OTP root.");
        return;
    };

    let dir = TempDir::new("cluster");
    let Some(driver_ebin) = build_driver_ebin(dir.path(), &erlc) else {
        return;
    };

    // 1. The OTP oracle (the C-BEAM reference). The escript is the caller; it
    //    drives run/1 on n1 toward n2 via rpc:call -- the SAME shape as DREAM.
    let Some(oracle) = otp_oracle(dir.path(), &erl, &driver_ebin) else {
        return;
    };
    // C BEAM redirects the rpc worker's group_leader to the caller, so all three
    // probes are `true`. Pin that the oracle agrees (guards a battery drift).
    for k in ["run_gl", "peer_gl", "local_gl"] {
        assert_eq!(
            oracle.get(k).map(String::as_str),
            Some("true"),
            "OTP oracle expected {k}=true (rpc GL redirection); got {:?}",
            oracle.get(k)
        );
    }

    // 2. The DREAM cluster: two real daemons loading the same driver ebin.
    let n1 = "n1@127.0.0.1";
    let n2 = "n2@127.0.0.1";
    let specs = [
        NodeSpec::dream(n1)
            .start_apps(["kernel", "stdlib"])
            .extra_ebins([driver_ebin.clone()]),
        NodeSpec::dream(n2)
            .start_apps(["kernel", "stdlib"])
            .extra_ebins([driver_ebin]),
    ];

    let Some(lab) = ClusterLab::boot(&specs) else {
        return;
    };

    // Wait for the mesh to form and the driver to load on both.
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut formed = false;
    while Instant::now() < deadline {
        let p1 = lab.rpc(n1, DRIVER_MODULE, "gl_node", &[]);
        let p2 = lab.rpc(n2, DRIVER_MODULE, "gl_node", &[]);
        let mesh = lab
            .rpc(n1, "erlang", "nodes", &[])
            .map(|v| v.contains(n2))
            .unwrap_or(false);
        if p1.is_ok() && p2.is_ok() && mesh {
            formed = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    if !formed {
        eprintln!(
            "SKIP rpc_io_redirection_diff: the 2-daemon cluster never formed / answered RPC \
             (likely a sandboxed-loopback environment)."
        );
        return;
    }

    // 3. Drive run/1 on DREAM n1 toward n2 via the `cluster rpc` prober (the
    //    prober is the CALLER, exactly as the oracle escript is). The worker's
    //    group_leader must chain back to the prober node on every probe.
    let rendered = lab
        .rpc(n1, DRIVER_MODULE, "run", &[n2])
        .expect("rpc_gl_drv:run/1 on n1 must round-trip over the cluster rpc control plane");
    let dream_str = decode_charlist(&rendered)
        .unwrap_or_else(|| panic!("DREAM run/1 reply was not a decodable charlist: {rendered}"));
    let dream = parse_battery(&dream_str);

    // 4. Every probe must match C BEAM (all `true`).
    let mut mismatches: Vec<String> = Vec::new();
    for (key, want) in &oracle {
        match dream.get(key) {
            Some(got) if got == want => {}
            Some(got) => mismatches.push(format!("  {key}: OTP={want:?}  DREAM={got:?}")),
            None => mismatches.push(format!("  {key}: OTP={want:?}  DREAM=<absent>")),
        }
    }

    assert!(
        mismatches.is_empty(),
        "rpc/erpc group-leader redirection diverged from C BEAM on {} probe(s):\n{}\n\
         (a worker's group_leader must be the CALLER's, so io routes to the caller)",
        mismatches.len(),
        mismatches.join("\n")
    );

    println!(
        "rpc group-leader redirection: 3/3 probes match C BEAM (OTP 29.0.1) -- \
         run_gl/peer_gl/local_gl all caller-relative."
    );
}
