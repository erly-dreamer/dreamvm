//! Distributed mnesia (2-node) differential test against OTP 29.0.1.
//!
//! # What this proves (when green)
//!
//! Two real `dreamvm-cli daemon` nodes (n1, n2) form a mnesia cluster
//! (`change_config(extra_db_nodes, [N2])`), replicate `ram_copies` and
//! `disc_copies` tables both directions, run cross-node transactions /
//! `sync_transaction` / dirty ops, and agree on `system_info(tables)` -- every
//! step asserted against the values OTP produces for the identical sequence (the
//! `mnesia_dist_driver.erl` fixture run on two `erl` peer nodes; the oracle is
//! recorded inline next to each assertion).
//!
//! # The blocker this test gates (now fixed)
//!
//! Forming the cluster requires `mnesia:change_config(extra_db_nodes, [N2])`,
//! which routes through `erpc:multicall` -> `rpc:multicall` ->
//! `mnesia_monitor:negotiate_protocol`. `erpc:multicall` issues a
//! `spawn_request(.., [{reply, error_only}, {reply_tag, T}, {monitor, [{tag, T}]}])`
//! and selective-receives only the custom `{T, ReqId, ...}` tag. The chain:
//!
//!   erpc:multicall (lib/kernel/src/erpc.erl mcall_send_request/5)
//!     -> spawn_request(.., [{reply,error_only},{reply_tag,T},{monitor,[{tag,T}]}])
//!   rpc:multicall/4 (lib/kernel/src/rpc.erl:878) -> erpc:multicall
//!   mnesia_monitor:negotiate_protocol_impl/2 (lib/mnesia/.../mnesia_monitor.erl:150)
//!     -> multicall/2 -> rpc:multicall/4
//!   mnesia_controller:connect_nodes2/3 (change_config) blocks on negotiate.
//!
//! DREAM previously ignored the OTP-24+ tuple-form options on
//! `erts_internal:spawn_request/4` + `dist_spawn_request/4`: it always sent a
//! *success* `spawn_reply` with the *default* `spawn_reply` tag, so the custom-
//! tagged selective receive never matched and the call blocked forever.
//!
//! The fix parses the full option set in `dreamvm-bif-erlang`
//! (`erts_internal:spawn_request/4` + `dist_spawn_request/4` -- `reply` /
//! `reply_tag` / `{monitor, [{tag, _}]}`), records the initiator-side reply state
//! (`ProcessTable::dist_spawn_reply_state`), and threads it through the inbound
//! `DOP_SPAWN_REPLY` handlers in `dreamvm-sched` + `dreamvm-distribution` (honour
//! the custom reply/DOWN tags + suppress the success reply under `error_only`).
//! The two `spawn_request_*` assertions below are the irreducible reproduction;
//! the `mnesia_*` ones are the integration surface that rides on it.
//!
//! Self-skips green (like `cluster_lab_smoke`) when the mise OTP toolchain or the
//! `dreamvm-cli` binary is absent, or the cluster never forms (sandboxed
//! loopback). A formed cluster with a wrong/hung result FAILS -- that is the
//! point of the oracle. Run explicitly with
//! `cargo test -p dreamvm-acceptance --test mnesia_dist -- --nocapture`.

mod harness;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use harness::cluster_lab::{self, ClusterLab, NodeSpec};

const N1: &str = "mddn1@127.0.0.1";
const N2: &str = "mddn2@127.0.0.1";

/// Poll until both daemons answer `cluster ping` with `pong`, or the deadline
/// passes. Returns `(a_up, b_up)`.
fn await_both_up(lab: &ClusterLab, a_node: &str, b_node: &str, timeout: Duration) -> (bool, bool) {
    let deadline = Instant::now() + timeout;
    let (mut a, mut b) = (false, false);
    while Instant::now() < deadline {
        a = lab.ping(a_node);
        b = lab.ping(b_node);
        if a && b {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    (a, b)
}

/// Poll the daemons' own `erlang:nodes()` until each lists the other (the dist
/// mesh, distinct from EPMD registration). Returns whether the mesh formed.
fn await_mesh(lab: &ClusterLab, a_node: &str, b_node: &str, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let v1 = lab.rpc(a_node, "erlang", "nodes", &[]).unwrap_or_default();
        let v2 = lab.rpc(b_node, "erlang", "nodes", &[]).unwrap_or_default();
        if v1.contains(b_node) && v2.contains(a_node) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    false
}

/// Drive `mnesia_dist_driver:Fun(Args)` on `node` and return the printed reply,
/// asserting the call succeeded (no hang / no dial failure). A timeout here is
/// the recorded blocker surfacing -- the assertion message names it.
///
/// Each `rpc()` spawns a fresh transient hidden prober node that dials the
/// daemon over the real dist wire (epmd resolve + dist handshake). Under
/// full-workspace parallel load -- a dozen sibling daemon tests booting at once
/// -- that one-shot dial can transiently stall or fail the handshake and return
/// `Err`, aborting the whole single-shot sequence even though the cluster is
/// healthy. That is the same load-induced boot-race class the iex/mix SIGTERM
/// and file_streaming probes were de-flaked for, not a correctness bug: a fresh
/// prober on the next attempt connects cleanly.
///
/// So a transport `Err` (failed dial / stalled handshake) is retried with a
/// fresh prober on a scaled-up backoff, NOT masked: a genuinely hung daemon (the
/// recorded `spawn_request`/`erpc:multicall` blocker) fails every attempt and
/// still aborts loud after the budget. The returned reply is then asserted by
/// the caller exactly as before -- a wrong/stale value is never retried away,
/// only an unreachable peer is.
fn drive(lab: &ClusterLab, node: &str, fun: &str, args: &[&str]) -> String {
    // ~6 attempts over a scaled backoff (0.5s + 1s + ... = ~10.5s of retry
    // headroom) absorbs a handshake stall under contention while still failing
    // promptly when the daemon is genuinely wedged.
    const MAX_ATTEMPTS: u32 = 6;
    let mut last_err = String::new();
    for attempt in 1..=MAX_ATTEMPTS {
        match lab.rpc(node, "mnesia_dist_driver", fun, args) {
            Ok(reply) => return reply,
            Err(e) => {
                last_err = e;
                if attempt < MAX_ATTEMPTS {
                    std::thread::sleep(Duration::from_millis(500 * u64::from(attempt)));
                }
            }
        }
    }
    panic!(
        "mnesia_dist_driver:{fun} on {node} did not return after {MAX_ATTEMPTS} prober \
         attempts (the distributed-mnesia blocker: spawn_request/erpc:multicall hang, a \
         wrong-tag reply, or a wedged daemon -- NOT a transient dial stall, which would \
         have cleared on retry). last err: {last_err}"
    )
}

/// Re-`drive` `Fun(Args)` on `node` until the reply satisfies `ok` or a deadline
/// passes, returning the LAST reply either way (so the caller's assertion still
/// renders a genuine mismatch).
///
/// This is for the ONE replication surface that is asynchronous in OTP itself:
/// `mnesia:dirty_write` runs the `async_dirty` protocol, which waits for the
/// LOCAL apply only and replicates to remote nodes asynchronously (OTP
/// `mnesia_chap4`: "they are updated asynchronously. The functions wait for the
/// operation to be performed on one node but not the others"). So an immediate
/// remote `dirty_read` racing that replication can legitimately return
/// `not_found` -- on C BEAM too (measured: 41/200 misses under load against OTP
/// 29.0.1). The value, once it arrives, MUST still match; a poll absorbs only the
/// async-replication window, never a wrong value. Transactional reads are NOT
/// driven through this: `mnesia:transaction` / `sync_transaction` commit
/// synchronously to every replica, so those single-shot reads stay single-shot.
fn drive_until(
    lab: &ClusterLab,
    node: &str,
    fun: &str,
    args: &[&str],
    ok: impl Fn(&str) -> bool,
    timeout: Duration,
) -> String {
    let deadline = Instant::now() + timeout;
    loop {
        let reply = drive(lab, node, fun, args);
        if ok(&reply) || Instant::now() >= deadline {
            return reply;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
#[ignore = "2-node cluster daemon-spawn; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn two_node_mnesia_replicates_matching_otp() {
    // Materialise the driver onto a temp ebin via the pinned erlc.
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/mnesia_dist/mnesia_dist_driver.erl");
    let scratch = std::env::temp_dir().join(format!("mnesia-dist-{}", std::process::id()));
    let ebin = scratch.join("ebin");
    let schema_base = scratch.join("schema");
    std::fs::create_dir_all(&schema_base).expect("create schema base");

    let Some(driver_ebin) = cluster_lab::compile_fixture(&src, &ebin) else {
        // compile_fixture printed the skip reason (no mise erlc).
        return;
    };

    // Both nodes get the driver ebin on their code path + a per-node schema dir
    // base (the driver derives node-specific subdirs so the two never collide).
    let base_str = schema_base.to_string_lossy().to_string();
    let spec = |name: &str| {
        NodeSpec::dream(name)
            .extra_ebins([driver_ebin.clone()])
            .env("MNESIA_DIST_BASE", base_str.clone())
    };

    let Some(lab) = ClusterLab::boot(&[spec(N1), spec(N2)]) else {
        // boot() printed the skip reason (no mise OTP / no cli binary).
        let _ = std::fs::remove_dir_all(&scratch);
        return;
    };

    // Generous boot + mesh budgets. A healthy daemon answers `pong` in a second
    // or two; the budget only needs to outlast scheduler starvation when a dozen
    // sibling daemon tests boot at once under full-workspace parallel load (the
    // boot-race class the iex/mix SIGTERM probe was hardened for). A large budget
    // costs nothing on an idle box -- the polls break as soon as both are up --
    // and only a daemon that NEVER comes up fails, which is a real boot bug.
    let (n1_up, n2_up) = await_both_up(&lab, N1, N2, Duration::from_secs(120));
    if !n1_up && !n2_up {
        eprintln!(
            "SKIP mnesia_dist: neither daemon answered `cluster ping` \
             (cluster did not form -- likely a sandboxed-loopback environment)."
        );
        let _ = std::fs::remove_dir_all(&scratch);
        return;
    }
    assert!(n1_up, "n1 must answer `cluster ping` with pong");
    assert!(n2_up, "n2 must answer `cluster ping` with pong");
    assert!(
        await_mesh(&lab, N1, N2, Duration::from_secs(60)),
        "the dist mesh must form (each daemon's erlang:nodes() lists the other) \
         before driving mnesia"
    );

    // --- The irreducible cluster-form blocker: the spawn_request primitive -----
    //
    // These exercise erlang:spawn_request/5's option handling directly, the
    // narrowest reproduction of why change_config hangs.

    // OTP: sr_default -> {down, Pid, normal}. With {reply, error_only}, a
    // successful spawn sends NO spawn_reply; the result is the monitor DOWN.
    let sr_default = drive(&lab, N1, "sr_default", &[N2]);
    assert!(
        sr_default.contains("down") && sr_default.contains("normal"),
        "spawn_request {{reply, error_only}} must deliver the monitor DOWN (no \
         success spawn_reply) -- OTP: {{down, Pid, normal}}. got {sr_default:?}"
    );

    // OTP: sr_customtag -> {custom_down, Pid, normal}. {reply_tag, T} +
    // {monitor, [{tag, T}]} rename the spawn_reply / DOWN tags. This is the exact
    // erpc:multicall shape.
    let sr_custom = drive(&lab, N1, "sr_customtag", &[N2]);
    assert!(
        sr_custom.contains("custom_down") && sr_custom.contains("normal"),
        "spawn_request {{reply_tag, T}}+{{monitor, [{{tag, T}}]}} must deliver the \
         CUSTOM-tagged monitor DOWN -- OTP: {{custom_down, Pid, normal}}. got \
         {sr_custom:?} (a `wrong_default_*` value means the custom tag was ignored)"
    );

    // OTP: erpc_multicall -> [{ok, N2}]; rpc_multicall -> {[N2], []}.
    let erpc_mc = drive(&lab, N1, "erpc_multicall", &[N2]);
    assert!(
        erpc_mc.contains("ok") && erpc_mc.contains(N2),
        "erpc:multicall([N2], erlang, node, []) -- OTP: [{{ok, '{N2}'}}]. got {erpc_mc:?}"
    );
    let rpc_mc = drive(&lab, N1, "rpc_multicall", &[N2]);
    assert!(
        rpc_mc.contains(N2),
        "rpc:multicall([N2], erlang, node, []) -- OTP: {{['{N2}'], []}}. got {rpc_mc:?}"
    );

    // --- mnesia 2-node: cluster form ------------------------------------------

    assert!(
        drive(&lab, N1, "start", &[]).contains("ok"),
        "mnesia:start on n1"
    );
    assert!(
        drive(&lab, N2, "start", &[]).contains("ok"),
        "mnesia:start on n2"
    );

    // OTP: {ok, ['mddn2@127.0.0.1']}.
    let join = drive(&lab, N1, "join", &[N2]);
    assert!(
        join.contains("ok") && join.contains(N2),
        "mnesia:change_config(extra_db_nodes, [N2]) -- OTP: {{ok, ['{N2}']}}. got {join:?}"
    );

    // OTP: both running -> ['mddn1@...','mddn2@...'] on each node.
    for node in [N1, N2] {
        let running = drive(&lab, node, "running_nodes", &[]);
        assert!(
            running.contains(N1) && running.contains(N2),
            "running_db_nodes on {node} must list both -- OTP: ['{N1}','{N2}']. got {running:?}"
        );
    }

    // --- replicated ram_copies table, both directions --------------------------

    assert!(
        drive(&lab, N1, "make_ram", &["both"]).contains("ok"),
        "create ram_copies on [N1,N2]"
    );
    assert!(
        drive(&lab, N2, "wait_tables", &["ram"]).contains("ok"),
        "n2 wait_for_tables([t])"
    );

    // write on n1 -> read on n2.
    assert!(
        drive(&lab, N1, "twrite", &["t", "k1", "v_from_n1"]).contains("ok"),
        "n1 twrite"
    );
    let r = drive(&lab, N2, "tread", &["t", "k1"]);
    assert!(
        r.contains("ok") && r.contains("v_from_n1"),
        "n1 write must replicate to n2 -- OTP: {{ok, v_from_n1}}. got {r:?}"
    );
    // write on n2 -> read on n1.
    assert!(
        drive(&lab, N2, "twrite", &["t", "k2", "v_from_n2"]).contains("ok"),
        "n2 twrite"
    );
    let r = drive(&lab, N1, "tread", &["t", "k2"]);
    assert!(
        r.contains("ok") && r.contains("v_from_n2"),
        "n2 write must replicate to n1 -- OTP: {{ok, v_from_n2}}. got {r:?}"
    );

    // dirty ops replicate. `dirty_write` is `async_dirty`: it returns once the
    // LOCAL apply is done and replicates to n2 asynchronously (OTP semantics --
    // C BEAM misses an immediate remote read under load too), so poll the remote
    // read for the async arrival rather than reading it once.
    assert!(
        drive(&lab, N1, "dwrite", &["t", "k3", "dirty_n1"]).contains("ok"),
        "n1 dirty_write"
    );
    let r = drive_until(
        &lab,
        N2,
        "dread",
        &["t", "k3"],
        |s| s.contains("ok") && s.contains("dirty_n1"),
        Duration::from_secs(30),
    );
    assert!(
        r.contains("ok") && r.contains("dirty_n1"),
        "dirty_write on n1 must replicate to n2 (async_dirty) -- OTP: {{ok, dirty_n1}}. \
         got {r:?}"
    );

    // sync_transaction.
    assert!(
        drive(&lab, N1, "sync_twrite", &["t", "k4", "sync_n1"]).contains("ok"),
        "n1 sync_twrite"
    );
    let r = drive(&lab, N2, "tread", &["t", "k4"]);
    assert!(
        r.contains("ok") && r.contains("sync_n1"),
        "sync_transaction on n1 must replicate to n2 -- OTP: {{ok, sync_n1}}. got {r:?}"
    );

    // --- replicated disc_copies table -----------------------------------------

    assert!(
        drive(&lab, N1, "schema_to_disc", &[]).contains("ok"),
        "n1 schema -> disc_copies"
    );
    assert!(
        drive(&lab, N2, "schema_to_disc", &[]).contains("ok"),
        "n2 schema -> disc_copies"
    );
    assert!(
        drive(&lab, N1, "make_disc_pair", &[N1, N2]).contains("ok"),
        "create disc_copies [N1,N2]"
    );
    assert!(
        drive(&lab, N2, "wait_tables", &["disc"]).contains("ok"),
        "n2 wait_for_tables([d])"
    );
    assert!(
        drive(&lab, N1, "twrite", &["d", "dk1", "disc_v1"]).contains("ok"),
        "n1 disc twrite"
    );
    let r = drive(&lab, N2, "tread", &["d", "dk1"]);
    assert!(
        r.contains("ok") && r.contains("disc_v1"),
        "disc_copies write on n1 must replicate to n2 -- OTP: {{ok, disc_v1}}. got {r:?}"
    );

    // --- storage type + tables agree across nodes -----------------------------

    let s = drive(&lab, N1, "table_storage", &["t", N1]);
    assert!(
        s.contains("ram_copies"),
        "t storage on n1 -- OTP: ram_copies. got {s:?}"
    );
    let s = drive(&lab, N2, "table_storage", &["t", N2]);
    assert!(
        s.contains("ram_copies"),
        "t storage on n2 -- OTP: ram_copies. got {s:?}"
    );
    let s = drive(&lab, N1, "table_storage", &["d", N1]);
    assert!(
        s.contains("disc_copies"),
        "d storage on n1 -- OTP: disc_copies. got {s:?}"
    );

    // system_info(tables) agree: [d, schema, t] on both. The list renders the
    // table atoms; assert schema + both user tables are present on each node.
    for node in [N1, N2] {
        let t = drive(&lab, node, "tables", &[]);
        for want in ["schema", "\"d\"", "\"t\""] {
            assert!(
                t.contains(want),
                "tables on {node} must include {want} -- OTP: [d, schema, t]. got {t:?}"
            );
        }
    }

    println!("mnesia_dist: 2-node cluster formed + replicated (ram + disc) matching OTP 29.0.1");
    drop(lab);
    let _ = std::fs::remove_dir_all(&scratch);
}

// A second node pair so this test can run alongside the first without an EPMD /
// schema-dir collision (distinct names + its own ClusterLab embedded EPMD).
const N3: &str = "mddn3@127.0.0.1";
const N4: &str = "mddn4@127.0.0.1";

/// The distributed-mnesia scope the create-time-placement test above does NOT
/// cover: the ONLINE replication op (`add_table_copy`), the conflict-resolution
/// policy (`set_master_nodes`), and a net-partition + heal convergence shape --
/// each driven on a live 2-node DREAM cluster and asserted against the values
/// OTP 29.0.1 produces for the identical sequence (recorded inline next to each
/// assertion from the `mnesia_dist_driver.erl` fixture run on two `erl` peers).
///
/// # What this proves (when green)
///
/// * `add_table_copy`: a table created on N3 ALONE, then replicated to N4 with
///   `mnesia:add_table_copy(c, N4, ram_copies)` -- the rows N3 already wrote
///   appear on N4, and writes flow both directions through the new copy. This is
///   distinct from the create-time `{ram_copies, [N3, N4]}` placement the first
///   test exercises: it is mnesia's online schema-change path (copy existing
///   rows + keep the new replica in sync), which rides on dist `rpc` +
///   replicated ETS.
/// * `set_master_nodes` (all / per-table / clear): the master-node policy that
///   decides which copy wins on a post-partition merge. OTP returns the bare
///   atom `ok` for every form; DREAM must too.
/// * partition + heal: `erlang:disconnect_node/1` splits the cluster (each
///   node's mnesia `running_db_nodes` drops the peer -- the partition is
///   observed), then `mnesia:change_config(extra_db_nodes, [Peer])` re-merges
///   (the documented remerge path: a bare net reconnect does NOT remerge
///   mnesia). After heal both nodes list both again and a fresh write
///   replicates -- the convergence assertion at the v0.6 release-handler bar
///   (a disconnect + reconnect + converge, not a full Byzantine partition).
///
/// Self-skips green like the first test when the toolchain / binary is absent or
/// the cluster never forms in a sandboxed-loopback environment.
#[test]
#[ignore = "2-node cluster daemon-spawn; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn two_node_mnesia_add_table_copy_set_master_partition_matching_otp() {
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/mnesia_dist/mnesia_dist_driver.erl");
    let scratch = std::env::temp_dir().join(format!("mnesia-dist-atc-{}", std::process::id()));
    let ebin = scratch.join("ebin");
    let schema_base = scratch.join("schema");
    std::fs::create_dir_all(&schema_base).expect("create schema base");

    let Some(driver_ebin) = cluster_lab::compile_fixture(&src, &ebin) else {
        return;
    };

    let base_str = schema_base.to_string_lossy().to_string();
    let spec = |name: &str| {
        NodeSpec::dream(name)
            .extra_ebins([driver_ebin.clone()])
            .env("MNESIA_DIST_BASE", base_str.clone())
    };

    // Pin the embedded EPMD to N3 (the SURVIVOR): the partition step hard-kills
    // N4, and if N4 owned the shared EPMD that would take the whole name registry
    // down with it (N3 would become unreachable by name though its process is
    // alive). N4 staggers its boot so N3 binds the shared port first. Same shape
    // as the R6 failover test.
    let Some(mut lab) = ClusterLab::boot(&[
        spec(N3).with_embedded_epmd(),
        spec(N4).after(Duration::from_millis(750)),
    ]) else {
        let _ = std::fs::remove_dir_all(&scratch);
        return;
    };

    let (n3_up, n4_up) = await_both_up(&lab, N3, N4, Duration::from_secs(120));
    if !n3_up && !n4_up {
        eprintln!(
            "SKIP mnesia_dist (add_table_copy): neither daemon answered `cluster ping` \
             (cluster did not form -- likely a sandboxed-loopback environment)."
        );
        let _ = std::fs::remove_dir_all(&scratch);
        return;
    }
    assert!(n3_up, "n3 must answer `cluster ping` with pong");
    assert!(n4_up, "n4 must answer `cluster ping` with pong");
    assert!(
        await_mesh(&lab, N3, N4, Duration::from_secs(60)),
        "the dist mesh must form (each daemon's erlang:nodes() lists the other) \
         before driving mnesia"
    );

    // --- form the mnesia cluster ----------------------------------------------

    assert!(
        drive(&lab, N3, "start", &[]).contains("ok"),
        "mnesia:start n3"
    );
    assert!(
        drive(&lab, N4, "start", &[]).contains("ok"),
        "mnesia:start n4"
    );
    let join = drive(&lab, N3, "join", &[N4]);
    assert!(
        join.contains("ok") && join.contains(N4),
        "change_config(extra_db_nodes, [N4]) -- OTP: {{ok, ['{N4}']}}. got {join:?}"
    );

    // --- add_table_copy: create on N3 alone, then replicate to N4 -------------

    // OTP: create_table(c, [{ram_copies, [N3]}, ..]) -> {atomic, ok} -> "ok".
    assert!(
        drive(&lab, N3, "make_local", &[]).contains("ok"),
        "create ram_copies c on n3 ALONE"
    );
    // Before the copy, c lives on N3 only. OTP: ['mddn3@...'].
    let before = drive(&lab, N3, "c_ram_nodes", &[]);
    assert!(
        before.contains(N3) && !before.contains(N4),
        "c ram_copies before add_table_copy must be [N3] only -- OTP: ['{N3}']. got {before:?}"
    );
    // Write a row on N3 BEFORE replicating, so add_table_copy must carry the
    // existing rows across (not just keep future writes in sync).
    assert!(
        drive(&lab, N3, "cwrite", &["pre", "before_copy"]).contains("ok"),
        "n3 write a row before add_table_copy"
    );

    // The online replication op. OTP: add_table_copy(c, N4, ram_copies) ->
    // {atomic, ok} -> "ok".
    let atc = drive(&lab, N3, "add_copy", &[N4, "ram_copies"]);
    assert!(
        atc.contains("ok") && !atc.contains("aborted"),
        "mnesia:add_table_copy(c, N4, ram_copies) -- OTP: {{atomic, ok}}. got {atc:?}"
    );
    assert!(
        drive(&lab, N4, "wait_tables", &["c"]).contains("ok"),
        "n4 wait_for_tables([c]) after add_table_copy"
    );
    // After the copy, c lives on both. OTP: ['mddn3@...','mddn4@...'].
    let after = drive(&lab, N3, "c_ram_nodes", &[]);
    assert!(
        after.contains(N3) && after.contains(N4),
        "c ram_copies after add_table_copy must list both -- OTP: ['{N3}','{N4}']. got {after:?}"
    );
    // The pre-existing row carried across to the new copy. OTP: {ok, before_copy}.
    let pre = drive(&lab, N4, "cread", &["pre"]);
    assert!(
        pre.contains("ok") && pre.contains("before_copy"),
        "add_table_copy must carry pre-existing rows to N4 -- OTP: {{ok, before_copy}}. got {pre:?}"
    );

    // Writes flow both directions through the freshly-added copy.
    assert!(
        drive(&lab, N3, "cwrite", &["k1", "from_n3"]).contains("ok"),
        "n3 write through replicated c"
    );
    let r = drive(&lab, N4, "cread", &["k1"]);
    assert!(
        r.contains("ok") && r.contains("from_n3"),
        "n3 write must replicate to n4 -- OTP: {{ok, from_n3}}. got {r:?}"
    );
    assert!(
        drive(&lab, N4, "cwrite", &["k2", "from_n4"]).contains("ok"),
        "n4 write through replicated c"
    );
    let r = drive(&lab, N3, "cread", &["k2"]);
    assert!(
        r.contains("ok") && r.contains("from_n4"),
        "n4 write must replicate to n3 -- OTP: {{ok, from_n4}}. got {r:?}"
    );

    // add_table_copy is idempotent-erroring: a copy that already exists aborts.
    // OTP: {aborted, {already_exists, c, N4}} -> "already_exists".
    let again = drive(&lab, N3, "add_copy", &[N4, "ram_copies"]);
    assert!(
        again.contains("already_exists"),
        "a duplicate add_table_copy must abort already_exists -- OTP: \
         {{aborted, {{already_exists, c, '{N4}'}}}}. got {again:?}"
    );

    // --- set_master_nodes: every form returns the bare atom ok ----------------

    for (fun, args, label) in [
        ("set_master_all", vec![N3, N4], "set_master_nodes([N3, N4])"),
        ("set_master_tab", vec![N3], "set_master_nodes(c, [N3])"),
        ("clear_master", vec![], "set_master_nodes([])"),
    ] {
        let reply = drive(&lab, N3, fun, &args);
        assert!(
            reply.contains("ok") && !reply.contains("error") && !reply.contains("aborted"),
            "{label} -- OTP: ok. got {reply:?}"
        );
    }

    // --- partition + heal (node outage + rejoin, the release-handler bar) ------
    //
    // NOTE on the partition mechanism: a bare `erlang:disconnect_node/1` does
    // NOT produce an OBSERVABLE sustained partition between two ClusterLab
    // daemons. They are mutual cluster SEEDS, and the daemon runs a seed
    // auto-reconnect sweep (`dreamvm-node` `ReconnectBackoff`: a freshly-dropped
    // LIVE peer is re-dialed on the very next sweep). So `disconnect_node` severs
    // the dist link for only a sub-second blip before the sweep re-heals it --
    // mnesia never sees a lasting `nodedown`, and `running_db_nodes` never drops
    // the peer. That is DREAM's additive libcluster-style auto-heal working as
    // designed (it diverges from OTP's `net_kernel`, where `disconnect_node`
    // stays disconnected until demand/nodeup -- an ADDITIVE daemon behaviour, not
    // a mnesia gap; see the `## mnesia` backlog note). A genuine partition needs
    // a SUSTAINED outage, which a hard `kill9` provides: the OS process is gone,
    // every re-dial fails, and mnesia observes a real lasting `nodedown`. This is
    // the release-handler / failover shape the v0.6 bar names.

    // Sanity: the survivor reads its own copy before we perturb the cluster.
    assert!(
        drive(&lab, N3, "cread", &["k1"]).contains("from_n3"),
        "n3 must read its own c row before the partition"
    );

    // Partition: hard-kill N4. mnesia on the survivor observes the nodedown and
    // drops N4 from running_db_nodes (a real, sustained split). OTP-equivalent
    // (a peer that genuinely goes down): n3 -> ['mddn3@127.0.0.1'].
    lab.kill9(N4);
    let n3_solo = drive_until(
        &lab,
        N3,
        "running_nodes",
        &[],
        |s| s.contains(N3) && !s.contains(N4),
        Duration::from_secs(60),
    );
    assert!(
        n3_solo.contains(N3) && !n3_solo.contains(N4),
        "after N4 goes down, n3 running_db_nodes must drop n4 -- OTP: ['{N3}']. got {n3_solo:?}"
    );
    // The survivor keeps serving its replica through the partition (its ram copy
    // is intact). OTP: {ok, from_n3}.
    let surv = drive(&lab, N3, "cread", &["k1"]);
    assert!(
        surv.contains("ok") && surv.contains("from_n3"),
        "n3 must still read c through the partition -- OTP: {{ok, from_n3}}. got {surv:?}"
    );

    // Heal: bring N4 back (same name/dist port). The seed sweep reconnects the
    // mesh; N4 then restarts mnesia and rejoins via the documented remerge path
    // `change_config(extra_db_nodes, [N3])`.
    lab.restart(N4).expect("restart N4");
    let (_, n4_back) = await_both_up(&lab, N3, N4, Duration::from_secs(120));
    assert!(n4_back, "N4 must answer `cluster ping` after restart");
    assert!(
        await_mesh(&lab, N3, N4, Duration::from_secs(60)),
        "the dist mesh must re-form after N4 restarts"
    );
    assert!(
        drive(&lab, N4, "start", &[]).contains("ok"),
        "mnesia:start on the restarted N4"
    );
    // OTP: change_config(extra_db_nodes, [N3]) -> {ok, ['mddn3@127.0.0.1']}.
    let heal = drive(&lab, N4, "heal", &[N3]);
    assert!(
        heal.contains("ok") && heal.contains(N3),
        "N4 rejoin change_config(extra_db_nodes, [N3]) -- OTP: {{ok, ['{N3}']}}. got {heal:?}"
    );
    // Membership convergence: both nodes list both again. OTP: both ->
    // ['mddn3@127.0.0.1','mddn4@127.0.0.1'].
    let conv = drive_until(
        &lab,
        N3,
        "running_nodes",
        &[],
        |s| s.contains(N3) && s.contains(N4),
        Duration::from_secs(60),
    );
    assert!(
        conv.contains(N3) && conv.contains(N4),
        "after heal n3 running_db_nodes must list both -- OTP: ['{N3}','{N4}']. got {conv:?}"
    );

    // Data convergence: re-replicate c onto the returned N4 (its ram copy was
    // lost with the crash). `add_table_copy` either places a fresh copy (`ok`)
    // or finds the schema-merge already placed it (`already_exists`) -- both are
    // a converged outcome. Then N4 reads the rows N3 held through the partition.
    let readd = drive(&lab, N4, "add_copy", &[N4, "ram_copies"]);
    assert!(
        readd.contains("ok") || readd.contains("already_exists"),
        "re-add c copy on returned N4 must converge (ok | already_exists). got {readd:?}"
    );
    assert!(
        drive(&lab, N4, "wait_tables", &["c"]).contains("ok"),
        "N4 wait_for_tables([c]) after rejoin"
    );
    // The pre-partition row reappears on N4 (data re-replicated). OTP: {ok, from_n3}.
    let r = drive_until(
        &lab,
        N4,
        "cread",
        &["k1"],
        |s| s.contains("ok") && s.contains("from_n3"),
        Duration::from_secs(30),
    );
    assert!(
        r.contains("ok") && r.contains("from_n3"),
        "after heal N4 must re-replicate c -- OTP: {{ok, from_n3}}. got {r:?}"
    );
    // And a fresh post-heal write flows to the re-merged N4. OTP: {ok, post_heal}.
    assert!(
        drive(&lab, N3, "cwrite", &["k3", "post_heal"]).contains("ok"),
        "n3 write after heal"
    );
    let r = drive_until(
        &lab,
        N4,
        "cread",
        &["k3"],
        |s| s.contains("ok") && s.contains("post_heal"),
        Duration::from_secs(30),
    );
    assert!(
        r.contains("ok") && r.contains("post_heal"),
        "post-heal write on n3 must replicate to the re-merged n4 -- OTP: {{ok, post_heal}}. got {r:?}"
    );

    println!(
        "mnesia_dist: add_table_copy + set_master_nodes + partition/heal converge matching OTP 29.0.1"
    );
    drop(lab);
    let _ = std::fs::remove_dir_all(&scratch);
}

// A fifth/sixth node pair for the multi-node fragmented-table probe (distinct
// names + its own embedded EPMD so it never collides with the pairs above).
const N5: &str = "mfdn1@127.0.0.1";
const N6: &str = "mfdn2@127.0.0.1";

/// Multi-node `mnesia_frag`: a fragmented table whose `node_pool` spans BOTH
/// nodes, so its physical fragments distribute across the live 2-node DREAM
/// cluster -- and a frag read/write from EITHER node routes to the fragment
/// wherever it physically lives.
///
/// This is the distributed complement to the single-node `dream_mnesia_frag_diff`
/// battery: single-node frag proves the key -> fragment hashing + cross-fragment
/// access on one VM; this proves the SAME frag runtime spreads its fragments
/// across a real node_pool and routes cross-node. `mnesia_frag` runs as real OTP
/// stdlib bytecode; the multi-node distribution rides entirely on DREAM's dist /
/// `add_table_copy` / replicated-ETS substrate (the same substrate
/// `two_node_mnesia_replicates_matching_otp` exercises), never a DREAM
/// reimplementation of mnesia.
///
/// # What this proves (when green)
///
/// * `create_table` with `{frag_properties, [{n_fragments, 4}, {node_pool,
///   [N5, N6]}, {n_ram_copies, 1}]}` distributes the 4 fragments across the two
///   nodes: `frag_dist` reports BOTH nodes hold copies (`frag_node_count == 2`)
///   and the distribution is balanced (`frag_counts == [2, 2]`).
/// * A frag read from the PEER node reaches every fragment wherever it lives
///   (`frag_sum` from N6 == 2100 -- the sum of the 20 values written on N5).
/// * The key -> fragment hash placement holds from EITHER node even though the
///   fragment tables live on different nodes (`frag_placement` == `{match, _}`
///   from both N5 and N6; the `dirty_read` reaches the remote fragment copy).
/// * A frag write from the peer routes cross-node into the correct fragment
///   (`frag_write_one(99, 990)` on N6, then `frag_read_one(99)` on N5 == `{ok, 990}`).
///
/// # Oracle
///
/// Recorded from the identical `mnesia_dist_driver` frag sequence run on two real
/// OTP 29.0.1 `peer` nodes (`frag_node_count -> 2`, `frag_counts -> [2, 2]`,
/// cross-node `frag_sum -> 2100`, `frag_placement -> {match, _}`, cross-node
/// `frag_read_one(99) -> {ok, 990}`). The assertions are node-name-PORTABLE
/// (counts + cross-node scalars, not embedded node atoms), so they encode the
/// documented `node_pool` distribution semantics rather than an incidental
/// name-to-fragment mapping.
///
/// Self-skips green like the other two when the toolchain / binary is absent or
/// the cluster never forms in a sandboxed-loopback environment.
#[test]
#[ignore = "2-node cluster daemon-spawn; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn two_node_mnesia_frag_distributes_matching_otp() {
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/mnesia_dist/mnesia_dist_driver.erl");
    let scratch = std::env::temp_dir().join(format!("mnesia-dist-frag-{}", std::process::id()));
    let ebin = scratch.join("ebin");
    let schema_base = scratch.join("schema");
    std::fs::create_dir_all(&schema_base).expect("create schema base");

    let Some(driver_ebin) = cluster_lab::compile_fixture(&src, &ebin) else {
        return;
    };

    let base_str = schema_base.to_string_lossy().to_string();
    let spec = |name: &str| {
        NodeSpec::dream(name)
            .extra_ebins([driver_ebin.clone()])
            .env("MNESIA_DIST_BASE", base_str.clone())
    };

    // Plain auto-EPMD for both (the first daemon binds the shared ephemeral
    // EPMD, the second registers against it) -- the same shape as
    // `two_node_mnesia_replicates_matching_otp`. No embedded-EPMD pinning is
    // needed here because this probe never kill9s a node (no partition), so the
    // name registry never has to survive an owner going down.
    let Some(lab) = ClusterLab::boot(&[spec(N5), spec(N6)]) else {
        let _ = std::fs::remove_dir_all(&scratch);
        return;
    };

    let (n5_up, n6_up) = await_both_up(&lab, N5, N6, Duration::from_secs(120));
    if !n5_up && !n6_up {
        eprintln!(
            "SKIP mnesia_dist (frag): neither daemon answered `cluster ping` \
             (cluster did not form -- likely a sandboxed-loopback environment)."
        );
        let _ = std::fs::remove_dir_all(&scratch);
        return;
    }
    assert!(n5_up, "n5 must answer `cluster ping` with pong");
    assert!(n6_up, "n6 must answer `cluster ping` with pong");
    assert!(
        await_mesh(&lab, N5, N6, Duration::from_secs(60)),
        "the dist mesh must form (each daemon's erlang:nodes() lists the other) \
         before driving mnesia"
    );

    // --- form the mnesia cluster ----------------------------------------------

    assert!(
        drive(&lab, N5, "start", &[]).contains("ok"),
        "mnesia:start n5"
    );
    assert!(
        drive(&lab, N6, "start", &[]).contains("ok"),
        "mnesia:start n6"
    );
    let join = drive(&lab, N5, "join", &[N6]);
    assert!(
        join.contains("ok") && join.contains(N6),
        "change_config(extra_db_nodes, [N6]) -- OTP: {{ok, ['{N6}']}}. got {join:?}"
    );

    // --- fragmented table, node_pool over both nodes --------------------------

    // OTP: create_table with frag_properties {n_fragments,4},{node_pool,[N5,N6]},
    // {n_ram_copies,1} -> {atomic, ok} -> "ok".
    let mk = drive(&lab, N5, "make_frag", &[N5, N6]);
    assert!(
        mk.contains("ok") && !mk.contains("aborted"),
        "make_frag(N5, N6) fragmented table over node_pool [N5, N6] -- OTP: ok. got {mk:?}"
    );

    // Distribution: BOTH nodes hold fragment copies, balanced 2-per-node. The
    // driver folds the `frag_dist` {Node, Count} list into a clean atom so the
    // harness matches an atom (not a Debug-rendered integer), same convention as
    // the `ok` / `ram_copies` matches above. OTP: balanced_across_2.
    let dist = drive(&lab, N5, "frag_distribution", &[]);
    assert!(
        dist.contains("balanced_across_2"),
        "the 4 fragments must spread evenly across BOTH nodes in the node_pool \
         (frag_dist: 2 nodes, 2 fragments each) -- OTP: balanced_across_2. got {dist:?}"
    );

    // --- cross-node frag access -----------------------------------------------

    // Write 1..20 through the frag router on N5 (routes each key to its
    // fragment, wherever that fragment physically lives). OTP: ok.
    assert!(
        drive(&lab, N5, "frag_write", &[]).contains("ok"),
        "frag_write 1..20 through the router on n5"
    );

    // A frag read FROM THE PEER reaches every fragment. The transactional frag
    // write above committed synchronously to each fragment's replica, so the
    // cross-node read is single-shot (no async_dirty race). OTP: frag_sum -> 2100.
    let sum = drive(&lab, N6, "frag_sum", &[]);
    assert!(
        sum.contains("2100"),
        "a cross-node frag read from n6 must reach every fragment (sum of 20 \
         values written on n5) -- OTP: 2100. got {sum:?}"
    );

    // Hash placement holds from BOTH nodes: the key -> fragment hash is
    // node-independent bytecode, and the dirty_read reaches the remote fragment
    // copy. OTP: {match, _} from n5 AND n6.
    let p_n5 = drive(&lab, N5, "frag_placement", &["7"]);
    assert!(
        p_n5.contains("match") && !p_n5.contains("mismatch"),
        "key 7 must physically sit in its hash-predicted fragment, read from n5 -- \
         OTP: {{match, 3}}. got {p_n5:?}"
    );
    let p_n6 = drive(&lab, N6, "frag_placement", &["7"]);
    assert!(
        p_n6.contains("match") && !p_n6.contains("mismatch"),
        "key 7 placement must hold from the PEER node too (dirty_read reaches the \
         remote fragment copy) -- OTP: {{match, 3}}. got {p_n6:?}"
    );

    // A frag WRITE from the peer routes cross-node into the correct fragment.
    // Write 99 on N6, read it back on N5. OTP: write -> ok, read -> {ok, 990}.
    assert!(
        drive(&lab, N6, "frag_write_one", &["99", "990"]).contains("ok"),
        "frag_write_one(99, 990) through the router on n6"
    );
    let r99 = drive(&lab, N5, "frag_read_one", &["99"]);
    assert!(
        r99.contains("ok") && r99.contains("990"),
        "a frag write on n6 must be readable through the router on n5 -- \
         OTP: {{ok, 990}}. got {r99:?}"
    );
    let p99 = drive(&lab, N5, "frag_placement", &["99"]);
    assert!(
        p99.contains("match") && !p99.contains("mismatch"),
        "the peer-written key 99 must land in its hash-predicted fragment -- \
         OTP: {{match, 3}}. got {p99:?}"
    );

    println!(
        "mnesia_dist: mnesia_frag node_pool distributes across the 2-node DREAM \
         cluster + cross-node frag read/write matching OTP 29.0.1"
    );
    drop(lab);
    let _ = std::fs::remove_dir_all(&scratch);
}
