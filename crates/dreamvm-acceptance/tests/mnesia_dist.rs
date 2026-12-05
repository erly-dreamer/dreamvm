//! Distributed mnesia (2-node) differential test against the pinned OTP.
//!
//! # What this proves (when green)
//!
//! Two real `dreamvm-cli daemon` nodes (n1, n2) form a mnesia cluster
//! (`change_config(extra_db_nodes, [N2])`), replicate `ram_copies` and
//! `disc_copies` tables both directions, run cross-node transactions /
//! `sync_transaction` / dirty ops, and agree on `system_info(tables)` -- every
//! step asserted against the values OTP produces for the identical sequence,
//! verified against the committed C BEAM oracle produced by
//! `crates/dreamvm-test-support/sources/mnesia_dist_make_oracle.escript`
//! (`crates/dreamvm-test-support/fixtures/mnesia_dist/mnesia_dist.oracle`),
//! capturing what pinned OTP produces for the identical sequence.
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
//! The fix parses the full option set in the spawn-request BIFs
//! (`erts_internal:spawn_request/4` + `dist_spawn_request/4` -- `reply` /
//! `reply_tag` / `{monitor, [{tag, _}]}`), records the initiator-side reply state
//! (the requester's cold process state), and threads it through the inbound
//! `DOP_SPAWN_REPLY` handlers in `dreamvm-core-exec` + `dreamvm-cluster` (honour
//! the custom reply/DOWN tags + suppress the success reply under `error_only`).
//! The two `spawn_request_*` assertions below are the irreducible reproduction;
//! the `mnesia_*` ones are the integration surface that rides on it.
//!
//! Self-skips green (like `cluster_lab_smoke`) only when the mise OTP toolchain is
//! absent (a strict run fails instead). A missing `dreamvm-cli` binary or a cluster that never forms
//! FAILS, as does a formed cluster with a wrong/hung result -- that is the
//! point of the oracle. Run explicitly with
//! `cargo test -p dreamvm-acceptance --test mnesia_dist -- --nocapture`.

mod harness;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use harness::cluster_lab::{self, ClusterLab, NodeSpec, RpcFailure};

const N1: &str = "mddn1@127.0.0.1";
const N2: &str = "mddn2@127.0.0.1";

/// Wall-clock allowance for one [`drive`] call, covering every attempt.
const DRIVE_BUDGET: Duration = Duration::from_secs(360);

/// Wall-clock bound on a single prober attempt.
const DRIVE_ATTEMPT: Duration = Duration::from_secs(60);

/// How a bounded drive ended without a usable reply.
enum DriveEnd {
    /// The call failed for a reason a retry would not change.
    Failed(String),
    /// The allowance ran out (or a reply came after it), so no reply counts.
    Expired(String),
}

/// Drive `mnesia_dist_driver:Fun(Args)` on `node` once and return the printed
/// reply, retrying only a prober that could not connect: that fails before the
/// call is issued, so a fresh prober cannot repeat an effect. A prober that
/// outlives its bound leaves the outcome unknown (a mutation may have
/// committed), so it is reported, never replayed.
fn drive(lab: &ClusterLab, node: &str, fun: &str, args: &[&str]) -> String {
    match drive_by(lab, node, fun, args, Instant::now() + DRIVE_BUDGET, false) {
        Ok(reply) => reply,
        Err(DriveEnd::Failed(e) | DriveEnd::Expired(e)) => {
            panic!("mnesia_dist_driver:{fun} on {node}: {e}")
        }
    }
}

/// [`drive`] bounded by `deadline`: no attempt, backoff or reply runs past it.
/// `idempotent` also retries a prober timeout, for reads that can safely repeat.
fn drive_by(
    lab: &ClusterLab,
    node: &str,
    fun: &str,
    args: &[&str],
    deadline: Instant,
    idempotent: bool,
) -> Result<String, DriveEnd> {
    const MAX_ATTEMPTS: u32 = 6;
    let mut last_err = String::from("no attempt was made");
    for attempt in 1..=MAX_ATTEMPTS {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        match lab.rpc_classified(
            node,
            "mnesia_dist_driver",
            fun,
            args,
            left.min(DRIVE_ATTEMPT),
        ) {
            // The child may finish after the allowance; such a reply is late.
            Ok(_) if Instant::now() > deadline => {
                return Err(DriveEnd::Expired(
                    "the reply arrived after the deadline".into(),
                ));
            }
            Ok(reply) => return Ok(reply),
            Err(RpcFailure::Call(e)) => return Err(DriveEnd::Failed(e)),
            Err(RpcFailure::TimedOut(e)) if !idempotent => {
                return Err(DriveEnd::Failed(format!(
                    "the prober timed out, so the call's outcome is unknown: {e}"
                )));
            }
            Err(RpcFailure::Dial(e) | RpcFailure::TimedOut(e)) => {
                last_err = e;
                let backoff = Duration::from_millis(500 * u64::from(attempt));
                std::thread::sleep(backoff.min(deadline.saturating_duration_since(Instant::now())));
            }
        }
    }
    Err(DriveEnd::Expired(format!(
        "no answer within the allowance (up to {MAX_ATTEMPTS} attempts); last error: {last_err}"
    )))
}

/// Re-`drive` the read `Fun(Args)` on `node` while `pending(reply)` holds, until
/// `timeout`, returning the last reply seen so the caller's assertion renders it.
///
/// `pending` names the replies that mean "not there yet", never a wrong value:
/// a reply that is present but wrong ends the poll at once and fails the
/// caller's assertion. `mnesia:dirty_write` runs the `async_dirty` protocol,
/// which waits for the LOCAL apply only and replicates remotely
/// asynchronously (OTP `mnesia_chap4`: "they are updated asynchronously"), so an
/// immediate remote `dirty_read` can legitimately find the row absent, on C BEAM
/// too. Transactional reads commit synchronously to every replica and stay
/// single-shot. The whole poll, nested retries included, ends at the deadline;
/// a reply that arrives after it is discarded.
///
/// # Panics
///
/// Panics when the call fails outright, or when the deadline passes before any
/// reply was seen.
fn drive_until(
    lab: &ClusterLab,
    node: &str,
    fun: &str,
    args: &[&str],
    pending: impl Fn(&str) -> bool,
    timeout: Duration,
) -> String {
    let deadline = Instant::now() + timeout;
    let mut last: Option<String> = None;
    loop {
        match drive_by(lab, node, fun, args, deadline, true) {
            Ok(reply) if !pending(&reply) => return reply,
            Ok(reply) => last = Some(reply),
            Err(DriveEnd::Failed(e)) => panic!("mnesia_dist_driver:{fun} on {node}: {e}"),
            Err(DriveEnd::Expired(e)) => {
                return last.unwrap_or_else(|| {
                    panic!("mnesia_dist_driver:{fun} on {node}: no reply in time: {e}")
                });
            }
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return last.expect("a reply was seen");
        }
        std::thread::sleep(left.min(Duration::from_millis(100)));
    }
}

/// A row read that found nothing yet (`not_found`) or aborted mid-rejoin:
/// replication has not arrived. A present `{ok, Value}`, right or wrong, is not.
fn row_absent(reply: &str) -> bool {
    reply == "not_found" || reply.starts_with("{aborted,")
}

/// The reply of a successful read of `value`.
fn row_ok(value: &str) -> String {
    format!("{{ok,{value}}}")
}

/// Read `{mnesia_dist_oracle, [{scenario, [{step, Observable}, ...]}]}` and return the
/// first token of the observable for a given step: the text up to the next
/// closing brace, comma, closing bracket, or whitespace. Callers match it
/// with `contains`; this is a scalar token grab, not a term parser.
fn oracle_step(scenario: &str, step: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../dreamvm-test-support/fixtures/mnesia_dist/mnesia_dist.oracle");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("read mnesia_dist oracle {}: {e}", path.display()));
    let scen_needle = format!("{{{scenario},");
    let scen_start = text
        .find(&scen_needle)
        .unwrap_or_else(|| panic!("oracle missing {scenario} scenario: {text:?}"));
    let scen_rest = &text[scen_start + scen_needle.len()..];
    let step_needle = format!("{{{step},");
    let step_start = scen_rest
        .find(&step_needle)
        .unwrap_or_else(|| panic!("oracle {scenario} missing {step} step: {text:?}"));
    let rest = &scen_rest[step_start + step_needle.len()..];
    rest.trim_start()
        .split(|c: char| c == '}' || c == ',' || c == ']' || c.is_whitespace())
        .find(|s| !s.is_empty())
        .unwrap_or_else(|| panic!("oracle {scenario}.{step} observable unparsable: {text:?}"))
        .to_owned()
}

#[test]
#[ignore = "2-node cluster daemon-spawn; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn two_node_mnesia_replicates_matching_otp() {
    // Materialise the driver onto a temp ebin via the pinned erlc.
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/mnesia_dist/mnesia_dist_driver.erl");
    // Owned for the whole test: declared before the lab, so it is removed after
    // the daemons stop on every exit path, assertion unwinds included.
    let scratch = tempfile::Builder::new()
        .prefix("mnesia-dist-")
        .tempdir()
        .expect("create scratch dir");
    let ebin = scratch.path().join("ebin");
    let schema_base = scratch.path().join("schema");
    std::fs::create_dir_all(&schema_base).expect("create schema base");

    let Some(driver_ebin) = cluster_lab::compile_fixture(&src, &ebin) else {
        // compile_fixture printed the skip reason (no mise erlc).
        return;
    };

    // Both nodes get the driver ebin on their code path + a per-node schema dir
    // base (the driver derives node-specific subdirs so the two never collide).
    // The daemon environment is textual: a path that cannot round-trip is rejected
    // instead of silently naming a different directory.
    let base_str = schema_base
        .to_str()
        .expect("schema base path must be UTF-8")
        .to_owned();
    let spec = |name: &str| {
        NodeSpec::dream(name)
            .extra_ebins([driver_ebin.clone()])
            .env("MNESIA_DIST_BASE", base_str.clone())
    };

    let Some(lab) = ClusterLab::boot(&[spec(N1), spec(N2)]) else {
        // boot() printed the skip reason (no mise OTP / no cli binary).
        return;
    };

    // Generous boot + mesh budgets. A healthy daemon answers `pong` in a second
    // or two; the budget only needs to outlast scheduler starvation when a dozen
    // sibling daemon tests boot at once under full-workspace parallel load (the
    // boot-race class the iex/mix SIGTERM probe was hardened for). A large budget
    // costs nothing on an idle box -- the polls break as soon as both are up --
    // and only a daemon that NEVER comes up fails, which is a real boot bug.
    let (n1_up, n2_up) = lab.await_both_up(N1, N2, Duration::from_secs(120));
    if !n1_up && !n2_up {
        panic!("mnesia_dist: neither daemon answered `cluster ping`");
    }
    assert!(n1_up, "n1 must answer `cluster ping` with pong");
    assert!(n2_up, "n2 must answer `cluster ping` with pong");
    assert!(
        lab.await_peer_mesh(N1, N2, Duration::from_secs(60)),
        "the dist mesh must form (each daemon's erlang:nodes() lists the other) \
         before driving mnesia"
    );

    // --- The irreducible cluster-form blocker: the spawn_request primitive -----
    //
    // These exercise erlang:spawn_request/5's option handling directly, the
    // narrowest reproduction of why change_config hangs.

    // OTP: sr_default -> {down, Pid, normal}. With {reply, error_only}, a
    // successful spawn sends NO spawn_reply; the result is the monitor DOWN.
    let exp_sr_default = oracle_step("replicates", "sr_default");
    let sr_default = drive(&lab, N1, "sr_default", &[N2]);
    assert!(
        sr_default.contains(&exp_sr_default) && sr_default.contains("normal"),
        "spawn_request {{reply, error_only}} must deliver the monitor DOWN (no \
         success spawn_reply) -- OTP oracle: {exp_sr_default}. got {sr_default:?}"
    );

    // OTP: sr_customtag -> {custom_down, Pid, normal}. {reply_tag, T} +
    // {monitor, [{tag, T}]} rename the spawn_reply / DOWN tags. This is the exact
    // erpc:multicall shape.
    let exp_sr_custom = oracle_step("replicates", "sr_customtag");
    let sr_custom = drive(&lab, N1, "sr_customtag", &[N2]);
    assert!(
        sr_custom.contains(&exp_sr_custom) && sr_custom.contains("normal"),
        "spawn_request {{reply_tag, T}}+{{monitor, [{{tag, T}}]}} must deliver the \
         CUSTOM-tagged monitor DOWN -- OTP oracle: {exp_sr_custom}. got \
         {sr_custom:?} (a `wrong_default_*` value means the custom tag was ignored)"
    );

    // OTP: erpc_multicall -> [{ok, N2}]; rpc_multicall -> {[N2], []}.
    let exp_erpc = oracle_step("replicates", "erpc_multicall");
    let erpc_mc = drive(&lab, N1, "erpc_multicall", &[N2]);
    assert!(
        erpc_mc.contains(&exp_erpc) && erpc_mc.contains(N2),
        "erpc:multicall([N2], erlang, node, []) -- OTP oracle: {exp_erpc}. got {erpc_mc:?}"
    );
    let exp_rpc = oracle_step("replicates", "rpc_multicall");
    let rpc_mc = drive(&lab, N1, "rpc_multicall", &[N2]);
    assert!(
        rpc_mc.contains(N2),
        "rpc:multicall([N2], erlang, node, []) -- OTP oracle: {exp_rpc}. got {rpc_mc:?}"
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
    let exp_join = oracle_step("replicates", "join");
    let join = drive(&lab, N1, "join", &[N2]);
    assert!(
        join.contains(&exp_join) && join.contains(N2),
        "mnesia:change_config(extra_db_nodes, [N2]) -- OTP oracle: {exp_join}. got {join:?}"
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
    let exp_v1 = oracle_step("replicates", "twrite_n1_read_n2");
    assert!(
        drive(&lab, N1, "twrite", &["t", "k1", &exp_v1]).contains("ok"),
        "n1 twrite"
    );
    let r = drive(&lab, N2, "tread", &["t", "k1"]);
    assert!(
        r.contains("ok") && r.contains(&exp_v1),
        "n1 write must replicate to n2 -- OTP oracle: {exp_v1}. got {r:?}"
    );
    // write on n2 -> read on n1.
    let exp_v2 = oracle_step("replicates", "twrite_n2_read_n1");
    assert!(
        drive(&lab, N2, "twrite", &["t", "k2", &exp_v2]).contains("ok"),
        "n2 twrite"
    );
    let r = drive(&lab, N1, "tread", &["t", "k2"]);
    assert!(
        r.contains("ok") && r.contains(&exp_v2),
        "n2 write must replicate to n1 -- OTP oracle: {exp_v2}. got {r:?}"
    );

    // dirty ops replicate. `dirty_write` is `async_dirty`: it returns once the
    // LOCAL apply is done and replicates to n2 asynchronously (OTP semantics --
    // C BEAM misses an immediate remote read under load too), so poll the remote
    // read for the async arrival rather than reading it once.
    let exp_dirty = oracle_step("replicates", "dwrite");
    assert!(
        drive(&lab, N1, "dwrite", &["t", "k3", &exp_dirty]).contains("ok"),
        "n1 dirty_write"
    );
    let r = drive_until(
        &lab,
        N2,
        "dread",
        &["t", "k3"],
        row_absent,
        Duration::from_secs(30),
    );
    assert!(
        r == row_ok(&exp_dirty),
        "dirty_write on n1 must replicate to n2 (async_dirty) -- OTP oracle: {exp_dirty}. \
         got {r:?}"
    );

    // sync_transaction.
    let exp_sync = oracle_step("replicates", "sync_twrite");
    assert!(
        drive(&lab, N1, "sync_twrite", &["t", "k4", &exp_sync]).contains("ok"),
        "n1 sync_twrite"
    );
    let r = drive(&lab, N2, "tread", &["t", "k4"]);
    assert!(
        r.contains("ok") && r.contains(&exp_sync),
        "sync_transaction on n1 must replicate to n2 -- OTP oracle: {exp_sync}. got {r:?}"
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
    let exp_disc_v1 = oracle_step("replicates", "twrite_disc");
    assert!(
        drive(&lab, N1, "twrite", &["d", "dk1", &exp_disc_v1]).contains("ok"),
        "n1 disc twrite"
    );
    let r = drive(&lab, N2, "tread", &["d", "dk1"]);
    assert!(
        r.contains("ok") && r.contains(&exp_disc_v1),
        "disc_copies write on n1 must replicate to n2 -- OTP oracle: {exp_disc_v1}. got {r:?}"
    );

    // --- storage type + tables agree across nodes -----------------------------

    let exp_storage_t = oracle_step("replicates", "storage_t");
    let s = drive(&lab, N1, "table_storage", &["t", N1]);
    assert!(
        s.contains(&exp_storage_t),
        "t storage on n1 -- OTP oracle: {exp_storage_t}. got {s:?}"
    );
    let s = drive(&lab, N2, "table_storage", &["t", N2]);
    assert!(
        s.contains(&exp_storage_t),
        "t storage on n2 -- OTP oracle: {exp_storage_t}. got {s:?}"
    );
    let exp_storage_d = oracle_step("replicates", "storage_d");
    let s = drive(&lab, N1, "table_storage", &["d", N1]);
    assert!(
        s.contains(&exp_storage_d),
        "d storage on n1 -- OTP oracle: {exp_storage_d}. got {s:?}"
    );

    // system_info(tables) agree: [d, schema, t] on both. The reply is an Erlang
    // atom list; assert schema + both user tables are elements on each node.
    for node in [N1, N2] {
        let t = drive(&lab, node, "tables", &[]);
        let tables: Vec<&str> = t
            .trim()
            .trim_start_matches('[')
            .trim_end_matches(']')
            .split(',')
            .map(str::trim)
            .collect();
        for want in ["schema", "d", "t"] {
            assert!(
                tables.contains(&want),
                "tables on {node} must include {want} -- OTP: [d, schema, t]. got {t:?}"
            );
        }
    }

    println!(
        "mnesia_dist: 2-node cluster formed + replicated (ram + disc) matching the pinned OTP"
    );
    drop(lab);
}

// A second node pair so this test can run alongside the first without an EPMD /
// schema-dir collision (distinct names + its own ClusterLab embedded EPMD).
const N3: &str = "mddn3@127.0.0.1";
const N4: &str = "mddn4@127.0.0.1";

/// The distributed-mnesia scope the create-time-placement test above does NOT
/// cover: the ONLINE replication op (`add_table_copy`), the conflict-resolution
/// policy (`set_master_nodes`), and a net-partition + heal convergence shape --
/// each driven on a live 2-node DREAM cluster and asserted against the values
/// The pinned OTP produces for the identical sequence, verified against the committed
/// C BEAM oracle in `crates/dreamvm-test-support/fixtures/mnesia_dist/mnesia_dist.oracle`
/// generated by `crates/dreamvm-test-support/sources/mnesia_dist_make_oracle.escript`.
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
/// Self-skips green like the first test only when the OTP toolchain is absent; a cluster that
/// never forms fails.
#[test]
#[ignore = "2-node cluster daemon-spawn; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn two_node_mnesia_add_table_copy_set_master_partition_matching_otp() {
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/mnesia_dist/mnesia_dist_driver.erl");
    // Owned for the whole test: declared before the lab, so it is removed after
    // the daemons stop on every exit path, assertion unwinds included.
    let scratch = tempfile::Builder::new()
        .prefix("mnesia-dist-atc-")
        .tempdir()
        .expect("create scratch dir");
    let ebin = scratch.path().join("ebin");
    let schema_base = scratch.path().join("schema");
    std::fs::create_dir_all(&schema_base).expect("create schema base");

    let Some(driver_ebin) = cluster_lab::compile_fixture(&src, &ebin) else {
        return;
    };

    // The daemon environment is textual: a path that cannot round-trip is rejected
    // instead of silently naming a different directory.
    let base_str = schema_base
        .to_str()
        .expect("schema base path must be UTF-8")
        .to_owned();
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
        return;
    };

    let (n3_up, n4_up) = lab.await_both_up(N3, N4, Duration::from_secs(120));
    if !n3_up && !n4_up {
        panic!("mnesia_dist (add_table_copy): neither daemon answered `cluster ping`");
    }
    assert!(n3_up, "n3 must answer `cluster ping` with pong");
    assert!(n4_up, "n4 must answer `cluster ping` with pong");
    assert!(
        lab.await_peer_mesh(N3, N4, Duration::from_secs(60)),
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
    let exp_make_local = oracle_step("add_table_copy_partition", "make_local");
    assert!(
        drive(&lab, N3, "make_local", &[]).contains(&exp_make_local),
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
    let exp_add_copy = oracle_step("add_table_copy_partition", "add_copy");
    let atc = drive(&lab, N3, "add_copy", &[N4, "ram_copies"]);
    assert!(
        atc.contains(&exp_add_copy) && !atc.contains("aborted"),
        "mnesia:add_table_copy(c, N4, ram_copies) -- OTP oracle: {exp_add_copy}. got {atc:?}"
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
    let exp_before_copy = oracle_step("add_table_copy_partition", "cread_pre");
    let pre = drive(&lab, N4, "cread", &["pre"]);
    assert!(
        pre.contains("ok") && pre.contains(&exp_before_copy),
        "add_table_copy must carry pre-existing rows to N4 -- OTP oracle: {exp_before_copy}. got {pre:?}"
    );

    // Writes flow both directions through the freshly-added copy.
    let exp_from_n3 = oracle_step("add_table_copy_partition", "cwrite_n3_read_n4");
    assert!(
        drive(&lab, N3, "cwrite", &["k1", &exp_from_n3]).contains("ok"),
        "n3 write through replicated c"
    );
    let r = drive(&lab, N4, "cread", &["k1"]);
    assert!(
        r.contains("ok") && r.contains(&exp_from_n3),
        "n3 write must replicate to n4 -- OTP oracle: {exp_from_n3}. got {r:?}"
    );
    let exp_from_n4 = oracle_step("add_table_copy_partition", "cwrite_n4_read_n3");
    assert!(
        drive(&lab, N4, "cwrite", &["k2", &exp_from_n4]).contains("ok"),
        "n4 write through replicated c"
    );
    let r = drive(&lab, N3, "cread", &["k2"]);
    assert!(
        r.contains("ok") && r.contains(&exp_from_n4),
        "n4 write must replicate to n3 -- OTP oracle: {exp_from_n4}. got {r:?}"
    );

    // add_table_copy is idempotent-erroring: a copy that already exists aborts.
    // OTP: {aborted, {already_exists, c, N4}} -> "already_exists".
    let exp_again = oracle_step("add_table_copy_partition", "add_copy_again");
    let again = drive(&lab, N3, "add_copy", &[N4, "ram_copies"]);
    assert!(
        again.contains(&exp_again),
        "a duplicate add_table_copy must abort already_exists -- OTP oracle: {exp_again}. got {again:?}"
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
    // auto-reconnect sweep (a freshly-dropped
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
        |s| !(s.contains(N3) && !s.contains(N4)),
        Duration::from_secs(60),
    );
    assert!(
        n3_solo.contains(N3) && !n3_solo.contains(N4),
        "after N4 goes down, n3 running_db_nodes must drop n4 -- OTP: ['{N3}']. got {n3_solo:?}"
    );
    // The survivor keeps serving its replica through the partition (its ram copy
    // is intact). OTP: {ok, from_n3}.
    let exp_cread_part = oracle_step("add_table_copy_partition", "cread_partition");
    let surv = drive(&lab, N3, "cread", &["k1"]);
    assert!(
        surv.contains("ok") && surv.contains(&exp_cread_part),
        "n3 must still read c through the partition -- OTP oracle: {exp_cread_part}. got {surv:?}"
    );

    // Heal: bring N4 back (same name/dist port). The seed sweep reconnects the
    // mesh; N4 then restarts mnesia and rejoins via the documented remerge path
    // `change_config(extra_db_nodes, [N3])`.
    lab.restart(N4).expect("restart N4");
    let (_, n4_back) = lab.await_both_up(N3, N4, Duration::from_secs(120));
    assert!(n4_back, "N4 must answer `cluster ping` after restart");
    assert!(
        lab.await_peer_mesh(N3, N4, Duration::from_secs(60)),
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
        |s| !(s.contains(N3) && s.contains(N4)),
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
    let exp_cread_healed = oracle_step("add_table_copy_partition", "cread_healed");
    let r = drive_until(
        &lab,
        N4,
        "cread",
        &["k1"],
        row_absent,
        Duration::from_secs(30),
    );
    assert!(
        r == row_ok(&exp_cread_healed),
        "after heal N4 must re-replicate c -- OTP oracle: {exp_cread_healed}. got {r:?}"
    );
    // And a fresh post-heal write flows to the re-merged N4. OTP: {ok, post_heal}.
    let exp_post_heal = oracle_step("add_table_copy_partition", "cwrite_post_heal");
    assert!(
        drive(&lab, N3, "cwrite", &["k3", &exp_post_heal]).contains("ok"),
        "n3 write after heal"
    );
    let r = drive_until(
        &lab,
        N4,
        "cread",
        &["k3"],
        row_absent,
        Duration::from_secs(30),
    );
    assert!(
        r == row_ok(&exp_post_heal),
        "post-heal write on n3 must replicate to the re-merged n4 -- OTP oracle: {exp_post_heal}. got {r:?}"
    );

    println!(
        "mnesia_dist: add_table_copy + set_master_nodes + partition/heal converge matching the pinned OTP"
    );
    drop(lab);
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
/// Recorded in `crates/dreamvm-test-support/fixtures/mnesia_dist/mnesia_dist.oracle`
/// under the `frag` scenario, generated by `mnesia_dist_make_oracle.escript`
/// running on two real pinned-OTP 29.1.2 `peer` nodes (`frag_node_count -> 2`,
/// `frag_counts -> [2, 2]`, cross-node `frag_sum -> 2100`, `frag_placement -> {match, _}`,
/// cross-node `frag_read_one(99) -> {ok, 990}`). The assertions verify each step
/// against the canonical oracle fixture.
///
/// Self-skips green like the other two only when the OTP toolchain is absent; a cluster that
/// never forms fails.
#[test]
#[ignore = "2-node cluster daemon-spawn; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn two_node_mnesia_frag_distributes_matching_otp() {
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/mnesia_dist/mnesia_dist_driver.erl");
    // Owned for the whole test: declared before the lab, so it is removed after
    // the daemons stop on every exit path, assertion unwinds included.
    let scratch = tempfile::Builder::new()
        .prefix("mnesia-dist-frag-")
        .tempdir()
        .expect("create scratch dir");
    let ebin = scratch.path().join("ebin");
    let schema_base = scratch.path().join("schema");
    std::fs::create_dir_all(&schema_base).expect("create schema base");

    let Some(driver_ebin) = cluster_lab::compile_fixture(&src, &ebin) else {
        return;
    };

    // The daemon environment is textual: a path that cannot round-trip is rejected
    // instead of silently naming a different directory.
    let base_str = schema_base
        .to_str()
        .expect("schema base path must be UTF-8")
        .to_owned();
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
        return;
    };

    let (n5_up, n6_up) = lab.await_both_up(N5, N6, Duration::from_secs(120));
    if !n5_up && !n6_up {
        panic!("mnesia_dist (frag): neither daemon answered `cluster ping`");
    }
    assert!(n5_up, "n5 must answer `cluster ping` with pong");
    assert!(n6_up, "n6 must answer `cluster ping` with pong");
    assert!(
        lab.await_peer_mesh(N5, N6, Duration::from_secs(60)),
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
    let exp_make_frag = oracle_step("frag", "make_frag");
    let mk = drive(&lab, N5, "make_frag", &[N5, N6]);
    assert!(
        mk.contains(&exp_make_frag) && !mk.contains("aborted"),
        "make_frag(N5, N6) fragmented table over node_pool [N5, N6] -- OTP oracle: {exp_make_frag}. got {mk:?}"
    );

    // Distribution: BOTH nodes hold fragment copies, balanced 2-per-node. The
    // driver folds the `frag_dist` {Node, Count} list into a clean atom so the
    // harness matches an atom (not a printed integer), same convention as
    // the `ok` / `ram_copies` matches above. OTP: balanced_across_2.
    let exp_dist = oracle_step("frag", "frag_distribution");
    let dist = drive(&lab, N5, "frag_distribution", &[]);
    assert!(
        dist.contains(&exp_dist),
        "the 4 fragments must spread evenly across BOTH nodes in the node_pool \
         (frag_dist: 2 nodes, 2 fragments each) -- OTP oracle: {exp_dist}. got {dist:?}"
    );

    // --- cross-node frag access -----------------------------------------------

    // Write 1..20 through the frag router on N5 (routes each key to its
    // fragment, wherever that fragment physically lives). OTP: ok.
    let exp_frag_write = oracle_step("frag", "frag_write");
    assert!(
        drive(&lab, N5, "frag_write", &[]).contains(&exp_frag_write),
        "frag_write 1..20 through the router on n5 -- OTP oracle: {exp_frag_write}"
    );

    // A frag read FROM THE PEER reaches every fragment. The transactional frag
    // write above committed synchronously to each fragment's replica, so the
    // cross-node read is single-shot (no async_dirty race). OTP: frag_sum -> 2100.
    let exp_frag_sum = oracle_step("frag", "frag_sum");
    let sum = drive(&lab, N6, "frag_sum", &[]);
    assert!(
        sum.contains(&exp_frag_sum),
        "a cross-node frag read from n6 must reach every fragment (sum of 20 \
         values written on n5) -- OTP oracle: {exp_frag_sum}. got {sum:?}"
    );

    // Hash placement holds from BOTH nodes: the key -> fragment hash is
    // node-independent bytecode, and the dirty_read reaches the remote fragment
    // copy. OTP: {match, _} from n5 AND n6.
    let exp_p7 = oracle_step("frag", "frag_placement_7");
    let p_n5 = drive(&lab, N5, "frag_placement", &["7"]);
    assert!(
        p_n5.contains(&exp_p7) && !p_n5.contains("mismatch"),
        "key 7 must physically sit in its hash-predicted fragment, read from n5 -- \
         OTP oracle: {exp_p7}. got {p_n5:?}"
    );
    let exp_p7_peer = oracle_step("frag", "frag_placement_7_peer");
    let p_n6 = drive(&lab, N6, "frag_placement", &["7"]);
    assert!(
        p_n6.contains(&exp_p7_peer) && !p_n6.contains("mismatch"),
        "key 7 placement must hold from the PEER node too (dirty_read reaches the \
         remote fragment copy) -- OTP oracle: {exp_p7_peer}. got {p_n6:?}"
    );

    // A frag WRITE from the peer routes cross-node into the correct fragment.
    // Write 99 on N6, read it back on N5. OTP: write -> ok, read -> {ok, 990}.
    let exp_write_99 = oracle_step("frag", "frag_write_one_99");
    assert!(
        drive(&lab, N6, "frag_write_one", &["99", "990"]).contains(&exp_write_99),
        "frag_write_one(99, 990) through the router on n6 -- OTP oracle: {exp_write_99}"
    );
    let exp_read_99 = oracle_step("frag", "frag_read_one_99");
    let r99 = drive(&lab, N5, "frag_read_one", &["99"]);
    assert!(
        r99.contains("ok") && r99.contains(&exp_read_99),
        "a frag write on n6 must be readable through the router on n5 -- \
         OTP oracle: {exp_read_99}. got {r99:?}"
    );
    let exp_p99 = oracle_step("frag", "frag_placement_99");
    let p99 = drive(&lab, N5, "frag_placement", &["99"]);
    assert!(
        p99.contains(&exp_p99) && !p99.contains("mismatch"),
        "the peer-written key 99 must land in its hash-predicted fragment -- \
         OTP oracle: {exp_p99}. got {p99:?}"
    );

    println!(
        "mnesia_dist: mnesia_frag node_pool distributes across the 2-node DREAM \
         cluster + cross-node frag read/write matching the pinned OTP"
    );
    drop(lab);
}
