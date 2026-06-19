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
//! # Why this is currently FAILING-FIRST (the recorded blocker)
//!
//! On DREAM today the cluster does NOT form: `mnesia:change_config(extra_db_nodes,
//! [N2])` hangs. Root-caused to a single broken primitive --
//! `erlang:spawn_request/5` ignores the `{reply, error_only}`, `{reply_tag, T}`,
//! and `{monitor, [{tag, T}]}` options (it always sends a *success* spawn_reply
//! with the *default* `spawn_reply` tag). The chain:
//!
//!   erpc:multicall (lib/kernel/src/erpc.erl mcall_send_request/5)
//!     -> spawn_request(.., [{reply,error_only},{reply_tag,T},{monitor,[{tag,T}]}])
//!   rpc:multicall/4 (lib/kernel/src/rpc.erl:878) -> erpc:multicall
//!   mnesia_monitor:negotiate_protocol_impl/2 (lib/mnesia/.../mnesia_monitor.erl:150)
//!     -> multicall/2 -> rpc:multicall/4
//!   mnesia_controller:connect_nodes2/3 (change_config) blocks on negotiate.
//!
//! `erpc:multicall`'s selective receive matches only the custom `{T, ReqId, ...}`
//! tags, so the default-tagged reply never matches and the call blocks forever
//! (infinity timeout) -> distributed mnesia never forms.
//!
//! The owning fix lives in `dreamvm-bif-erlang`
//! (`erts_internal:dist_spawn_request/4` -- parse `reply` / `reply_tag` /
//! `monitor` `{tag, _}`) and `dreamvm-distribution`'s spawn-reply + monitor-DOWN
//! delivery (honour the custom tags + suppress the success reply under
//! `error_only`). The two `spawn_request_*` assertions below are the irreducible
//! reproduction; the `mnesia_*` ones are the integration surface that rides on
//! it.
//!
//! Self-skips green (like `cluster_lab_smoke`) when the mise OTP toolchain or the
//! `dreamvm-cli` binary is absent, or the cluster never forms (sandboxed
//! loopback). A formed cluster with a wrong/hung result FAILS -- that is the
//! point of the oracle.
//!
//! # `#[ignore]` -- committed RED-when-run, not in the default suite
//!
//! The test is `#[ignore]`'d (same discipline as `dist_spawn_initiator` and
//! `dist_exit_link_e2e`'s reverse-link step): the blocker it captures is a real,
//! durably-recorded `src/` defect, so the test would fail if run by default. It
//! asserts the full OTP-faithful shape, so it passes the moment the
//! `spawn_request` option-handling fix lands. Reproduce it explicitly with
//! `cargo test -p dreamvm-acceptance --test mnesia_dist -- --ignored --nocapture`.
//! Filed in the backlog under "Distribution -> Dist `spawn_request` custom-tag +
//! reply-mode options (PROMOTED)".

mod harness;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use harness::cluster_lab::{self, ClusterLab, NodeSpec};

const N1: &str = "mddn1@127.0.0.1";
const N2: &str = "mddn2@127.0.0.1";

/// Poll until both daemons answer `cluster ping` with `pong`, or the deadline
/// passes. Returns `(n1_up, n2_up)`.
fn await_both_up(lab: &ClusterLab, timeout: Duration) -> (bool, bool) {
    let deadline = Instant::now() + timeout;
    let (mut a, mut b) = (false, false);
    while Instant::now() < deadline {
        a = lab.ping(N1);
        b = lab.ping(N2);
        if a && b {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    (a, b)
}

/// Poll the daemons' own `erlang:nodes()` until each lists the other (the dist
/// mesh, distinct from EPMD registration). Returns whether the mesh formed.
fn await_mesh(lab: &ClusterLab, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let v1 = lab.rpc(N1, "erlang", "nodes", &[]).unwrap_or_default();
        let v2 = lab.rpc(N2, "erlang", "nodes", &[]).unwrap_or_default();
        if v1.contains(N2) && v2.contains(N1) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    false
}

/// Drive `mnesia_dist_driver:Fun(Args)` on `node` and return the printed reply,
/// asserting the call succeeded (no hang / no dial failure). A timeout here is
/// the recorded blocker surfacing -- the assertion message names it.
fn drive(lab: &ClusterLab, node: &str, fun: &str, args: &[&str]) -> String {
    lab.rpc(node, "mnesia_dist_driver", fun, args)
        .unwrap_or_else(|e| {
            panic!(
                "mnesia_dist_driver:{fun} on {node} did not return (the distributed-\
                 mnesia blocker: spawn_request/erpc:multicall hang, or a wrong-tag \
                 reply). err: {e}"
            )
        })
}

#[test]
#[ignore = "FAILING-FIRST: distributed mnesia cannot form a 2-node cluster on \
            DREAM -- erts_internal:dist_spawn_request/4 ignores the {reply, \
            error_only}/{reply_tag, T}/{monitor, [{tag, T}]} options, so \
            erpc:multicall (and thus rpc:multicall -> \
            mnesia_monitor:negotiate_protocol -> change_config) hangs. See the \
            backlog 'Distribution -> Dist spawn_request custom-tag + reply-mode \
            options (PROMOTED)'. Run with `-- --ignored` to reproduce."]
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

    let (n1_up, n2_up) = await_both_up(&lab, Duration::from_secs(60));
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
        await_mesh(&lab, Duration::from_secs(30)),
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

    // dirty ops replicate.
    assert!(
        drive(&lab, N1, "dwrite", &["t", "k3", "dirty_n1"]).contains("ok"),
        "n1 dirty_write"
    );
    let r = drive(&lab, N2, "dread", &["t", "k3"]);
    assert!(
        r.contains("ok") && r.contains("dirty_n1"),
        "dirty_write on n1 must replicate to n2 -- OTP: {{ok, dirty_n1}}. got {r:?}"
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
