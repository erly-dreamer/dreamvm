//! Cross-node `global` name-conflict differential: DREAM 2-daemon cluster vs
//! C BEAM (OTP 29.0.1, mise-pinned).
//!
//! # What this proves (when green)
//!
//! When two ALREADY-CONNECTED nodes both try to `global:register_name/2` the
//! same name (each bound to a distinct local pid), OTP resolves the conflict at
//! the `global:trans` (cluster-wide lock) level: the FIRST register wins (`yes`),
//! the second is rejected (`no`), and after `global:sync/0` the registry
//! converges to exactly ONE owner that BOTH nodes resolve to identically. DREAM
//! must match this byte-for-byte.
//!
//! This is the cross-node `global` conflict surface the existing `global_converge`
//! e2e does NOT cover: `global_converge` drives the no-conflict register / sync /
//! whereis path (one name, one owner). The CONFLICT path -- two nodes racing the
//! same name on a connected cluster, the loser getting `no`, and the registry
//! still converging to a single consistent owner -- is a distinct behaviour real
//! clustered apps depend on (a `{global, Name}`-registered singleton started on
//! two nodes must not end up split-brained). It had no daemon-level differential
//! before this test.
//!
//! # Method (mirrors `rpc_erpc_surface_diff`)
//!
//! One test-local driver module (`gconf_battery`, compiled at TEST TIME -- NOT a
//! committed fixture) runs the WHOLE conflict sequence from inside node n1 toward
//! peer n2 and emits a STABLE, pid/timing-free token (`k=v|k=v|...`). The same
//! module is run two ways and the tokens are diffed:
//!
//!   * **OTP oracle** -- a real `erl` master node (n1) + a `peer`-spawned `erl`
//!     node (n2), the canonical C-BEAM reference (ADR 0008). The driver is loaded
//!     on the peer via `code:get_object_code` + `erpc:call(N2, code,
//!     load_binary, ...)` (the same load path `rpc_erpc_surface_diff` uses; the
//!     master/peer round-trip rides `erpc` over real dist).
//!   * **DREAM** -- two real `dreamvm-cli daemon` OS processes over the embedded
//!     EPMD, driven via the `cluster rpc` control plane (`rpc:call`).
//!
//! The battery token carries: `reg_local` (`yes`), `reg_peer` (`no`),
//! `resolved_one_owner` (`true` -- both nodes resolve the name to the same
//! non-`undefined` node), `consistent` (`true`), and `names_local` / `names_peer`
//! (`1` each -- exactly one registry entry, no duplication).
//!
//! # Self-skip convention
//!
//! Returns green (printing why) when the mise OTP 29.0.1 toolchain or the
//! `dreamvm-cli` binary is absent, the OTP oracle cannot boot a peer node, or the
//! 2-daemon cluster never forms (a sandboxed-loopback environment). Same pattern
//! as `rpc_erpc_surface_diff` and `cluster_lab_smoke`.
//!
//! # Run
//!
//!   cargo test -p dreamvm-acceptance --test global_conflict_diff

mod harness;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use harness::cluster_lab::{ClusterLab, NodeSpec};

/// The test-time driver module name.
const DRIVER_MODULE: &str = "gconf_battery";

/// The driver source. Runs the whole global name-conflict battery from THIS node
/// toward `Peer` and returns a stable pid/timing-free token string. The
/// `peer_register` / `resolve_node` / `count_name` helpers are exported because
/// they are invoked on the peer via `erpc:call(Peer, ?MODULE, F, A)`.
const DRIVER_SOURCE: &str = r#"-module(gconf_battery).
-export([run/1, ping/0, peer_register/1, resolve_node/1, count_name/1]).

%% Liveness probe (the harness pings this before driving the battery).
ping() -> pong.

%% Run the cross-node global name-conflict battery from THIS node toward Peer.
%% Returns a stable `k=v|...` token. Run via rpc:call(N1, gconf_battery, run, [N2]).
run(Peer) ->
    %% A fresh unique name per run so repeat invocations never collide.
    Name = list_to_atom("gconf_" ++ integer_to_list(erlang:unique_integer([positive]))),
    Self = node(),
    %% Register the name on the local node bound to a fresh long-lived proc.
    P1 = spawn(fun hold/0),
    Reg1 = global:register_name(Name, P1),
    %% Register the SAME name on the peer bound to its own fresh proc.
    Reg2 = erpc:call(Peer, ?MODULE, peer_register, [Name]),
    %% Force both registries to settle (the conflict resolves under global:trans).
    ok = global:sync(),
    ok = erpc:call(Peer, global, sync, []),
    %% Resolve on both nodes: the node hosting the surviving pid.
    Res1 = resolve_node(Name),
    Res2 = erpc:call(Peer, ?MODULE, resolve_node, [Name]),
    Names1 = count_name(Name),
    Names2 = erpc:call(Peer, ?MODULE, count_name, [Name]),
    Consistent = Res1 =:= Res2,
    OneOwner = (Res1 =/= undefined) andalso Consistent,
    %% Clean up so a re-run does not accumulate registry residue.
    _ = (catch global:unregister_name(Name)),
    _ = global:sync(),
    _ = erpc:call(Peer, global, sync, []),
    lists:flatten(io_lib:format(
      "reg_local=~p|reg_peer=~p|resolved_one_owner=~p|consistent=~p|"
      "names_local=~p|names_peer=~p|self=~p|peer=~p",
      [reg_tok(Reg1), reg_tok(Reg2), OneOwner, Consistent,
       Names1, Names2, Self, Peer])).

hold() -> receive stop -> ok after 60000 -> ok end.

peer_register(Name) ->
    P = spawn(fun hold/0),
    global:register_name(Name, P).

reg_tok(yes) -> yes;
reg_tok(no) -> no;
reg_tok(Other) -> Other.

resolve_node(Name) ->
    case global:whereis_name(Name) of
        undefined -> undefined;
        Pid -> node(Pid)
    end.

count_name(Name) ->
    length([N || N <- global:registered_names(), N =:= Name]).
"#;

// ---------------------------------------------------------------------------
// Toolchain discovery (self-skip) -- shared shape with cluster_lab /
// rpc_erpc_surface_diff.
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
// Throwaway temp dir (driver source + compiled ebin + oracle escript), removed
// on drop. Must outlive the ClusterLab (the daemons keep the ebin on their code
// path).
// ---------------------------------------------------------------------------

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "dreamvm-gconfdiff-{tag}-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create gconfdiff temp dir");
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

/// Write + compile the driver `.erl` into an `ebin` dir. Returns the ebin dir,
/// or `None` (caller self-skips) if the compile fails for an environment reason.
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
            "SKIP global_conflict_diff: erlc failed to compile the driver: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
        return None;
    }
    if !ebin.join(format!("{DRIVER_MODULE}.beam")).is_file() {
        eprintln!("SKIP global_conflict_diff: erlc produced no .beam");
        return None;
    }
    Some(ebin)
}

/// Generate the OTP oracle: a real `erl` master node (n1) spawns a `peer` node
/// (n2), loads the driver on the peer over real dist (`erpc` + `code:load_binary`),
/// runs `run/1` on n1 toward n2, and prints the canonical battery token. This IS
/// the ADR-0008 C-BEAM reference. Returns the parsed `key -> value` map, or `None`
/// if the oracle could not run (no peer node -- a sandbox gap; the caller
/// self-skips).
fn otp_oracle(dir: &Path, erl: &Path, ebin: &Path) -> Option<BTreeMap<String, String>> {
    let escript = dir.join("oracle.escript");
    // The escript boots a `peer` n2, loads the driver binary on it from the
    // master's code server over dist, syncs the two registries, then runs the
    // conflict battery on the master toward n2. `peer:call` is unreliable in
    // sandboxed environments (its control channel can stall) -- the driver rides
    // `erpc` over the real dist connection instead, the path the DREAM side
    // exercises too.
    let body = format!(
        r#"#!/usr/bin/env escript
%%! -name gconf_oracle@127.0.0.1 -setcookie gconforacle -pa {ebin}
main(_) ->
    case peer:start(#{{name => gconf_oracle_n2, host => "127.0.0.1",
                       longnames => true,
                       args => ["-setcookie", "gconforacle", "-pa", "{ebin}"]}}) of
        {{ok, Peer, N2}} ->
            {{Mod, Bin, File}} = code:get_object_code({DRIVER_MODULE}),
            {{module, {DRIVER_MODULE}}} = erpc:call(N2, code, load_binary, [Mod, File, Bin]),
            ok = global:sync(),
            ok = erpc:call(N2, global, sync, []),
            Out = {DRIVER_MODULE}:run(N2),
            io:format("~s~n", [Out]),
            peer:stop(Peer),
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
            "SKIP global_conflict_diff: OTP oracle failed (no peer node?): {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
        return None;
    }
    let line = String::from_utf8_lossy(&out.stdout);
    let oracle = parse_battery(line.trim());
    // The oracle must carry every key the diff checks; a short map means the
    // battery did not run to completion (treat as a skip, not a false pass).
    (oracle.len() >= 6).then_some(oracle)
}

/// Parse a `k1=v1|k2=v2|...` battery string into a `key -> value` map.
fn parse_battery(s: &str) -> BTreeMap<String, String> {
    s.split('|')
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

/// Decode a `cluster rpc`-rendered charlist (a `List` of `SmallInteger`s) back to
/// its string. The driver's `run/1` returns an Erlang string (charlist); the
/// `cluster rpc` verb prints the reply with the `erly_etf::Term` Debug formatter,
/// so a charlist renders as `List { elements: [SmallInteger(NN), ...] }`. Pull the
/// integers and map to chars.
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

// Daemon-heavy 2-node-plus-OTP-oracle differential: spins up multiple DREAM
// daemons + OTP nodes over EPMD. Run via the heavy acceptance path (`just
// acceptance`), NOT the default `cargo test --workspace` sweep -- under that
// sweep it contends with the other daemon acceptance tests (EPMD seed races)
// and flakes sibling cluster tests. The in-process substrate paths already
// cover nodeup/nodedown/global convergence in the default sweep.
#[ignore = "daemon-heavy cluster differential; run via just acceptance"]
#[test]
fn global_name_conflict_matches_c_beam() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("SKIP global_conflict_diff: mise OTP 29.0.1 not installed.");
        return;
    };
    let (Some(erlc), Some(erl)) = (erlc_bin(&otp_root), erl_bin(&otp_root)) else {
        eprintln!("SKIP global_conflict_diff: erlc/erl not found in the OTP root.");
        return;
    };

    let dir = TempDir::new("cluster");
    let Some(driver_ebin) = build_driver_ebin(dir.path(), &erlc) else {
        return; // build_driver_ebin logged the skip reason
    };

    // 1. The OTP oracle (the C-BEAM reference). Boots its own n1 master + n2 peer;
    //    independent of the DREAM cluster.
    let Some(oracle) = otp_oracle(dir.path(), &erl, &driver_ebin) else {
        return; // otp_oracle logged the skip reason
    };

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
        return; // boot() logged the skip reason
    };

    // Wait for the mesh to form (n1's erlang:nodes() lists n2) and the driver to
    // load on both (liveness via a trivial rpc:call into the driver's ping/0).
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut formed = false;
    while Instant::now() < deadline {
        let p1 = lab.rpc(n1, DRIVER_MODULE, "ping", &[]);
        let p2 = lab.rpc(n2, DRIVER_MODULE, "ping", &[]);
        let mesh = lab
            .rpc(n1, "erlang", "nodes", &[])
            .map(|v| v.contains(n2))
            .unwrap_or(false);
        if matches!(&p1, Ok(r) if r.contains("pong"))
            && matches!(&p2, Ok(r) if r.contains("pong"))
            && mesh
        {
            formed = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    if !formed {
        eprintln!(
            "SKIP global_conflict_diff: the 2-daemon cluster never formed / answered RPC \
             (likely a sandboxed-loopback environment)."
        );
        return;
    }

    // 3. Run the conflict battery on DREAM n1 toward n2 over the real dist wire.
    let rendered = lab
        .rpc(n1, DRIVER_MODULE, "run", &[n2])
        .expect("gconf_battery:run/1 on n1 must round-trip over the cluster rpc control plane");
    let dream_str = decode_charlist(&rendered)
        .unwrap_or_else(|| panic!("DREAM run/1 reply was not a decodable charlist: {rendered}"));
    let dream = parse_battery(&dream_str);

    // 4. Diff the conflict-shape keys (the node-name keys `self` / `peer` are
    //    cluster-specific identifiers, not behaviour -- excluded from the diff).
    let checked = [
        "reg_local",
        "reg_peer",
        "resolved_one_owner",
        "consistent",
        "names_local",
        "names_peer",
    ];
    let mut mismatches: Vec<String> = Vec::new();
    for key in checked {
        let want = oracle
            .get(key)
            .unwrap_or_else(|| panic!("OTP oracle missing conflict key {key}: {oracle:?}"));
        match dream.get(key) {
            Some(got) if got == want => {}
            Some(got) => mismatches.push(format!("  {key}: OTP={want:?}  DREAM={got:?}")),
            None => mismatches.push(format!("  {key}: OTP={want:?}  DREAM=<absent>")),
        }
    }

    assert!(
        mismatches.is_empty(),
        "cross-node global name-conflict diverged from C BEAM on {} key(s):\n{}\n\
         (OTP token: {oracle:?}\n DREAM token: {dream:?})",
        mismatches.len(),
        mismatches.join("\n"),
    );

    // Pin the canonical contract explicitly (so a future battery edit that drops a
    // key still fails loudly rather than silently passing on an empty diff).
    assert_eq!(oracle.get("reg_local").map(String::as_str), Some("yes"));
    assert_eq!(oracle.get("reg_peer").map(String::as_str), Some("no"));
    assert_eq!(
        oracle.get("resolved_one_owner").map(String::as_str),
        Some("true")
    );

    println!(
        "global name-conflict diff: DREAM matches C BEAM (OTP 29.0.1) on {} keys -- \
         first register wins (yes), second rejected (no), registry converges to one \
         consistent owner. token: {dream_str}",
        checked.len(),
    );
}
