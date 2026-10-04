//! Scenario 1 (DREAM 2PC path): cluster rolling-upgrade smoke test.
//!
//! Exercises the DREAM-native 2PC rolling-upgrade path described in
//! `docs/process/cluster-ops-smoke-plan.md`, Scenario 1 ("DREAM 2PC alternative
//! path, available today"). This is NOT the `release_handler` relup path; that is
//! gated on Chain A + erly-release and is explicitly out of scope here.
//!
//! ## Test shape
//!
//! Three `ClusterReload` state machines + three `CodeServer` two-version
//! registries stand in for the three cluster nodes. The coordinator submits a
//! 2PC forward reload; the test drives the protocol by hand (routing `Broadcast`
//! actions to the participant machines), mirroring what the G1 driver would do
//! over a live `DreamNode::broadcast` path. The live-network version is the
//! `rolling_upgrade_live_cluster` test below, which is `#[ignore]`d until the
//! required G1 driver wiring is present.
//!
//! ## Fixtures used
//!
//! - `dreamvm_rolling_sentinel.beam` (v1): module `dreamvm_rolling_sentinel`,
//!   exports `which/0 -> v1`. Pre-loaded on all three nodes.
//! - `dreamvm_rolling_sentinel_v2.beam` (v2): same module name, `which/0 -> v2`.
//!   The 2PC candidate bytecode the coordinator distributes.
//!
//! ## What each test proves
//!
//! - `three_node_2pc_happy_path_all_nodes_commit_atomically`:
//!   Before commit every node resolves `curr` to the v1 load; after commit every
//!   node resolves `curr` to the v2 load. Atomicity = all-or-nothing.
//!
//! - `three_node_2pc_prepare_failure_aborts_all_nodes`:
//!   One participant fails prepare (bad bytecode). The coordinator broadcasts
//!   abort; every node that staged a copy rolls back; no node commits.
//!
//! - `rolling_upgrade_live_cluster` (ignored):
//!   The live-mesh version using real `DreamNode` TLS dist connections.
//!   Blocked on G1 driver wiring; see the `#[ignore]` note inline.
//!
//! ## Live-cluster blocker (G1 driver gap)
//!
//! The G1 driver must wire `ClusterReload` into `DreamNode::broadcast`:
//!
//! 1. Register a process under `CODE_SERVER_CLUSTER_NAME` on each node's
//!    `ProcessTable` so `DreamNode::broadcast` has a delivery target.
//! 2. Drive the `ClusterReload::on_message` state machine with every inbound
//!    REG_SEND arriving at that registered name.
//! 3. Execute the emitted `ClusterReloadAction`s: `Broadcast` -> dist broadcast,
//!    `Commit` -> portable code-server activation batch, `Rollback` -> drop
//!    staged bytes.
//!
//! None of this wiring is present in the current codebase. The integration test
//! below is therefore `#[ignore]`d with an explicit BLOCKER note.

use std::sync::Arc;
use std::time::Instant;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::{ActivatedExecutionModule, CodeServer, LoadResult, ModuleGeneration};
use dreamvm_code_server_cluster::{
    ClusterReload, ClusterReloadAction, ClusterReloadConfig, ClusterReloadMsg, PrepareResult,
    SlotStatus, decode_message, encode_message,
};
use dreamvm_ir::{DreamModule, lower};
use dreamvm_loader::{LoadedModuleInfo, ModuleRepr};
use dreamvm_term::VmIdentityDomain;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Module names and fixture names
// ---------------------------------------------------------------------------

/// The module name shared by both v1 and v2 sentinel fixtures.
const MODULE: &str = "dreamvm_rolling_sentinel";

/// Fixture name for the v1 sentinel (pre-loaded on all nodes before the 2PC).
const FIXTURE_V1: &str = "dreamvm_rolling_sentinel";

/// Fixture name for the v2 sentinel (the 2PC candidate bytecode).
const FIXTURE_V2: &str = "dreamvm_rolling_sentinel_v2";

// ---------------------------------------------------------------------------
// Lowering harness (ModuleRepr -> DreamModule for code-server activation)
// ---------------------------------------------------------------------------

fn lower_repr(bif_table: &BifTable, repr: &ModuleRepr) -> DreamModule {
    lower(repr, bif_table).expect("fixture lowers to IR")
}

fn v1_bytecode() -> Vec<u8> {
    dreamvm_test_fixtures::fixture_bytes(FIXTURE_V1).to_vec()
}

fn v2_bytecode() -> Vec<u8> {
    dreamvm_test_fixtures::fixture_bytes(FIXTURE_V2).to_vec()
}

fn module_atom() -> Atom {
    Atom::from_utf8(MODULE.as_bytes()).expect("valid atom")
}

struct FixtureCodeServer {
    server: CodeServer,
    lease: dreamvm_term::SchedulerTermLease,
    _term_owner: dreamvm_term::TermDomainOwner,
    _runtime_owner: dreamvm_term::VmIdentityRuntimeOwner,
}

impl std::ops::Deref for FixtureCodeServer {
    type Target = CodeServer;

    fn deref(&self) -> &Self::Target {
        &self.server
    }
}

impl std::ops::DerefMut for FixtureCodeServer {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.server
    }
}

fn code_server() -> FixtureCodeServer {
    let vm = VmIdentityDomain::new();
    let runtime_owner = dreamvm_term::VmIdentityRuntimeOwner::new(vm.clone());
    let (term_owner, lease) = runtime_owner
        .claim_term_domain_owner()
        .expect("one fixture VM claims its exact term domain");
    FixtureCodeServer {
        server: CodeServer::new(vm, Arc::new(AtomTable::default())),
        lease,
        _term_owner: term_owner,
        _runtime_owner: runtime_owner,
    }
}

fn publish_portable_batch(
    cs: &mut FixtureCodeServer,
    module: Arc<DreamModule>,
    info: LoadedModuleInfo,
) -> LoadResult {
    let mut claim = cs
        .server
        .reserve_module_activation(module, info, None)
        .expect("the portable module reserves its mutation lane");
    claim
        .prepare_activation(&cs.lease)
        .expect("the reserved module activates under its exact VM lease");
    let candidate = claim
        .into_prepared()
        .expect("the module activation is complete");
    let token = cs
        .server
        .stage_activated(candidate)
        .expect("the prepared module stages under its exact reservation");
    let mut tokens = vec![token];
    let permission =
        match cs.try_code_permission(dreamvm_code_server::CodePermissionPurpose::Mutation) {
            dreamvm_code_server::CodePermissionAdmission::Acquired(permission) => permission,
            dreamvm_code_server::CodePermissionAdmission::Busy(_) => {
                panic!("isolated fixture publication has no concurrent mutation")
            }
            dreamvm_code_server::CodePermissionAdmission::Closed => {
                panic!("isolated fixture code server remains open")
            }
        };
    let (results, receipt) = cs
        .commit_staged_modules_for_publication(&permission, &mut tokens)
        .expect("portable activation batch publishes atomically");
    cs.finish_generation_publication(receipt)
        .expect("published generations seal");
    results
        .into_iter()
        .next()
        .expect("the one-module batch returns one load result")
}

/// Pre-load the v1 sentinel into `cs`, asserting it registers as a fresh load.
fn preload_v1(cs: &mut FixtureCodeServer) -> Arc<ActivatedExecutionModule> {
    let bytecode = v1_bytecode();
    let repr = dreamvm_loader::parse_beam(&bytecode).expect("v1 fixture parses");
    let bif_table = BifTable::new();
    let dm = lower_repr(&bif_table, &repr);
    let r = publish_portable_batch(cs, Arc::new(dm), repr.loaded_info());
    assert_eq!(r, LoadResult::Loaded, "v1 must preload as a fresh module");
    assert!(
        cs.callable_generation_snapshot(&module_atom(), ModuleGeneration::Current)
            .is_some(),
        "v1 publication records a current callable generation"
    );
    assert!(
        cs.callable_generation_snapshot(&module_atom(), ModuleGeneration::Old)
            .is_none(),
        "a fresh load has no old callable generation"
    );
    cs.acquire_current_for_dispatch(&module_atom())
        .expect("v1 publication grants current execution authority")
}

/// Execute a participant's `Commit` action against a real `CodeServer`.
fn apply_commit(action: &ClusterReloadAction, cs: &mut FixtureCodeServer) -> LoadResult {
    match action {
        ClusterReloadAction::Commit { repr, .. } => {
            let module = repr.loaded_info().name;
            let prior = cs
                .acquire_current_for_dispatch(&module)
                .expect("an upgrade retains its current execution authority");
            let prior_snapshot = cs
                .callable_generation_snapshot(&module, ModuleGeneration::Current)
                .expect("the current generation has a callable identity");
            let bif_table = BifTable::new();
            let dm = lower_repr(&bif_table, repr);
            let result = publish_portable_batch(cs, Arc::new(dm), repr.loaded_info());
            let current = cs
                .acquire_current_for_dispatch(&module)
                .expect("the upgrade publishes current execution authority");
            let entry = cs
                .entry(&module)
                .expect("the upgraded module is registered");
            assert!(
                !Arc::ptr_eq(&current, &prior),
                "the upgrade publishes a distinct activated generation"
            );
            assert!(
                entry
                    .old_module()
                    .is_some_and(|old| std::ptr::eq(old, prior.as_ref())),
                "the exact prior activated generation moves to the old slot"
            );
            let current_snapshot = cs
                .callable_generation_snapshot(&module, ModuleGeneration::Current)
                .expect("the new current generation has a callable identity");
            let old_snapshot = cs
                .callable_generation_snapshot(&module, ModuleGeneration::Old)
                .expect("the prior generation retains its callable identity");
            assert_eq!(old_snapshot.code_server, prior_snapshot.code_server);
            assert_eq!(old_snapshot.generation, prior_snapshot.generation);
            assert_eq!(current_snapshot.code_server, old_snapshot.code_server);
            assert_ne!(current_snapshot.generation, old_snapshot.generation);
            result
        }
        other => panic!("expected Commit action; got {other:?}"),
    }
}

/// Round-trip a 2PC message through the wire codec.
fn wire_roundtrip(msg: &ClusterReloadMsg, atom_table: &Arc<AtomTable>) -> ClusterReloadMsg {
    let term = encode_message(msg, atom_table).expect("the test table has room");
    decode_message(&term).expect("our own encoding must decode")
}

fn expect_single_broadcast(actions: &[ClusterReloadAction]) -> ClusterReloadMsg {
    match actions {
        [ClusterReloadAction::Broadcast { msg }] => msg.clone(),
        other => panic!("expected a single Broadcast action; got {other:?}"),
    }
}

fn expect_prepared_ok(actions: &[ClusterReloadAction], from: &str) -> ClusterReloadMsg {
    match actions {
        [ClusterReloadAction::ReplyToCoordinator { msg, .. }] => {
            assert!(
                matches!(
                    msg,
                    ClusterReloadMsg::Prepared {
                        result: PrepareResult::Prepared,
                        from_node,
                        ..
                    } if from_node == from
                ),
                "expected `prepared, ok` from {from}; got {msg:?}"
            );
            msg.clone()
        }
        other => panic!("expected a single ReplyToCoordinator; got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Test 1: happy path -- all three nodes prepare ok, then all commit atomically.
//
// Node topology (pure in-process):
//   coord_node = "a@h"  -- runs the coordinator + its own participant instance
//   part_b     = "b@h"  -- participant on the second node
//   part_c     = "c@h"  -- participant on the third node
//
// The coordinator broadcasts `prepare` to a@h + b@h + c@h (all three "peers").
// In-process, we hand the prepare to part_a (coord's own participant), part_b,
// and part_c directly -- the driver would call DreamNode::broadcast for the
// network legs.
//
// Pre-commit assertion: every CodeServer resolves `curr` to the v1 preload.
// Post-commit assertion: every CodeServer resolves `curr` to the v2 install.
// ---------------------------------------------------------------------------

#[test]
fn three_node_2pc_happy_path_all_nodes_commit_atomically() {
    let now = Instant::now();
    let atoms = Arc::new(AtomTable::default());

    // Three nodes, each with a CodeServer pre-loaded with v1.
    let mut coord = ClusterReload::new("a@h", ClusterReloadConfig::default());
    let mut part_a = ClusterReload::new("a@h", ClusterReloadConfig::default());
    let mut part_b = ClusterReload::new("b@h", ClusterReloadConfig::default());
    let mut part_c = ClusterReload::new("c@h", ClusterReloadConfig::default());

    let mut cs_a = code_server();
    let mut cs_b = code_server();
    let mut cs_c = code_server();

    let v1_a = preload_v1(&mut cs_a);
    let v1_b = preload_v1(&mut cs_b);
    let v1_c = preload_v1(&mut cs_c);

    // Pre-commit: all three nodes see v1 as curr, old is empty.
    let mod_atom = module_atom();
    for (node, cs, v1) in [
        ("a", &cs_a, &v1_a),
        ("b", &cs_b, &v1_b),
        ("c", &cs_c, &v1_c),
    ] {
        let entry = cs.entry(&mod_atom).expect("v1 registered on all nodes");
        assert!(
            entry
                .current_module()
                .is_some_and(|current| std::ptr::eq(current, v1.as_ref())),
            "pre-commit: node {node} must have v1 as curr"
        );
        assert!(
            entry.old_module().is_none(),
            "pre-commit: node {node} must have no old generation before the reload"
        );
    }

    // --- Submit: coordinator broadcasts prepare to all three peer participants.
    // In the driver, the `expected` list is the PEER set. Since the coordinator
    // instance for a@h never self-stages (no loopback), part_a is a SEPARATE
    // participant instance also on a@h, so all three are in `expected`.
    let v2 = v2_bytecode();
    let actions = coord
        .submit(
            1,
            MODULE,
            v2.clone(),
            None,
            vec!["a@h".to_string(), "b@h".to_string(), "c@h".to_string()],
        )
        .expect("submit must succeed when idle");
    let prepare_msg = expect_single_broadcast(&actions);

    // Wire-roundtrip the prepare (the driver would serialise it via DreamNode::broadcast).
    let prepare_msg = wire_roundtrip(&prepare_msg, &atoms);

    // --- Prepare phase: all three participants validate + stage the v2 candidate.

    // a@h (coordinator's own participant copy).
    let a_actions = part_a.on_message(prepare_msg.clone(), "a@h", now, SlotStatus::Ready);
    let a_reply = expect_prepared_ok(&a_actions, "a@h");

    // b@h.
    let b_actions = part_b.on_message(prepare_msg.clone(), "a@h", now, SlotStatus::Ready);
    let b_reply = expect_prepared_ok(&b_actions, "b@h");

    // c@h.
    let c_actions = part_c.on_message(prepare_msg, "a@h", now, SlotStatus::Ready);
    let c_reply = expect_prepared_ok(&c_actions, "c@h");

    // After prepare: still pre-commit -- no node has touched its CodeServer.
    for (node, cs, v1) in [
        ("a", &cs_a, &v1_a),
        ("b", &cs_b, &v1_b),
        ("c", &cs_c, &v1_c),
    ] {
        let entry = cs.entry(&mod_atom).expect("v1 still registered");
        assert!(
            entry
                .current_module()
                .is_some_and(|current| std::ptr::eq(current, v1.as_ref())),
            "post-prepare pre-commit: node {node} must still see v1 as curr"
        );
        assert!(
            entry.old_module().is_none(),
            "post-prepare pre-commit: node {node} must have no old yet"
        );
    }

    // --- Coordinator tallies replies.
    let a_reply_rt = wire_roundtrip(&a_reply, &atoms);
    let b_reply_rt = wire_roundtrip(&b_reply, &atoms);
    let c_reply_rt = wire_roundtrip(&c_reply, &atoms);

    // First two prepared: not all-prepared yet.
    assert!(
        coord
            .on_message(a_reply_rt, "a@h", now, SlotStatus::Ready)
            .is_empty(),
        "one of three prepared: coordinator must not commit yet"
    );
    assert!(
        coord
            .on_message(b_reply_rt, "b@h", now, SlotStatus::Ready)
            .is_empty(),
        "two of three prepared: coordinator must not commit yet"
    );

    // Third prepared -> all-prepared -> coordinator broadcasts commit.
    let commit_actions = coord.on_message(c_reply_rt, "c@h", now, SlotStatus::Ready);
    let commit_msg = expect_single_broadcast(&commit_actions);
    assert!(
        matches!(commit_msg, ClusterReloadMsg::Commit { update_id: 1 }),
        "all three prepared -> coordinator must broadcast Commit; got {commit_msg:?}"
    );
    assert!(
        coord.is_idle(),
        "coordinator returns idle after commit broadcast"
    );

    // --- Commit phase: all three participants install v2.
    let commit_msg = wire_roundtrip(&commit_msg, &atoms);

    // Every participant observes the coordinator as the broadcast sender.
    // a@h is the local-loopback case; b@h and c@h receive the same coordinator
    // identity over their distribution connections.
    let a_commit = part_a.on_message(commit_msg.clone(), "a@h", now, SlotStatus::Ready);
    let b_commit = part_b.on_message(commit_msg.clone(), "a@h", now, SlotStatus::Ready);
    let c_commit = part_c.on_message(commit_msg, "a@h", now, SlotStatus::Ready);

    // Each participant must emit [Commit, DriveCodeChange]; apply Commit to CodeServer.
    for (node, actions, cs) in [
        ("a", &a_commit, &mut cs_a),
        ("b", &b_commit, &mut cs_b),
        ("c", &c_commit, &mut cs_c),
    ] {
        match actions.as_slice() {
            [
                commit @ ClusterReloadAction::Commit { module, .. },
                ClusterReloadAction::DriveCodeChange { module: cc_mod, .. },
            ] => {
                assert_eq!(
                    module, MODULE,
                    "node {node}: Commit targets the reloaded module"
                );
                assert_eq!(
                    cc_mod, MODULE,
                    "node {node}: DriveCodeChange targets the same module"
                );
                let result = apply_commit(commit, cs);
                assert_eq!(
                    result,
                    LoadResult::Upgraded,
                    "node {node}: commit must Upgrade over the preloaded v1"
                );
            }
            other => panic!("node {node}: expected [Commit, DriveCodeChange]; got {other:?}"),
        }
    }

    assert!(
        part_a.is_idle() && part_b.is_idle() && part_c.is_idle(),
        "all participants must be idle after commit"
    );

    // --- Post-commit: all three nodes see v2 as curr and v1 as old.
    for (node, cs, v1) in [
        ("a", &cs_a, &v1_a),
        ("b", &cs_b, &v1_b),
        ("c", &cs_c, &v1_c),
    ] {
        let entry = cs
            .entry(&mod_atom)
            .expect("module must still be registered");
        let current = entry
            .current_module()
            .expect("the upgraded generation is current");
        assert!(
            !std::ptr::eq(current, v1.as_ref()),
            "post-commit: node {node} must have a distinct v2 current owner"
        );
        assert!(
            entry
                .old_module()
                .is_some_and(|old| std::ptr::eq(old, v1.as_ref())),
            "post-commit: node {node} must retain v1 as old (two-version registry)"
        );
    }
}

// ---------------------------------------------------------------------------
// Test 2: negative -- one participant fails prepare; NO node commits.
//
// Node b@h receives corrupted bytecode (not a valid .beam) and votes error.
// The coordinator broadcasts abort; parts a and c roll back any staging.
// Post-abort: all three CodeServers still hold v1 as curr; none holds v2.
// ---------------------------------------------------------------------------

#[test]
fn three_node_2pc_prepare_failure_aborts_all_nodes() {
    let now = Instant::now();
    let atoms = Arc::new(AtomTable::default());

    let mut coord = ClusterReload::new("a@h", ClusterReloadConfig::default());
    let mut part_a = ClusterReload::new("a@h", ClusterReloadConfig::default());
    let mut part_b = ClusterReload::new("b@h", ClusterReloadConfig::default());
    let mut part_c = ClusterReload::new("c@h", ClusterReloadConfig::default());

    let mut cs_a = code_server();
    let mut cs_b = code_server();
    let mut cs_c = code_server();

    let v1_a = preload_v1(&mut cs_a);
    let v1_b = preload_v1(&mut cs_b);
    let v1_c = preload_v1(&mut cs_c);

    // Submit: coordinator targets all three.
    let v2 = v2_bytecode();
    let actions = coord
        .submit(
            2,
            MODULE,
            v2.clone(),
            None,
            vec!["a@h".to_string(), "b@h".to_string(), "c@h".to_string()],
        )
        .expect("submit must succeed when idle");
    let prepare_msg = expect_single_broadcast(&actions);
    let prepare_msg = wire_roundtrip(&prepare_msg, &atoms);

    // a@h prepares ok.
    let a_actions = part_a.on_message(prepare_msg.clone(), "a@h", now, SlotStatus::Ready);
    let a_reply = expect_prepared_ok(&a_actions, "a@h");

    // b@h receives the same prepare but with CORRUPTED bytecode substituted
    // (simulating a corrupt wire delivery or a node with a bad disk read).
    // The state machine receives the original prepare (decodes ok), but we
    // override the bytecode to be invalid -- delivering the bad_prepare directly
    // so the participant's own decoder rejects it and votes error.
    let bad_prepare = ClusterReloadMsg::Prepare {
        update_id: 2,
        module: MODULE.to_string(),
        bytecode: vec![0xff, 0xde, 0xad, 0xbe], // not a valid .beam file
        migration_fn: None,
    };
    let b_actions = part_b.on_message(bad_prepare, "a@h", now, SlotStatus::Ready);
    let b_error_reply = match b_actions.as_slice() {
        [ClusterReloadAction::ReplyToCoordinator { msg, .. }] => {
            assert!(
                matches!(
                    msg,
                    ClusterReloadMsg::Prepared {
                        result: PrepareResult::Error(_),
                        ..
                    }
                ),
                "b@h: invalid bytecode must reply {{error, _}}; got {msg:?}"
            );
            msg.clone()
        }
        other => panic!("b@h: expected single ReplyToCoordinator; got {other:?}"),
    };
    assert!(part_b.is_idle(), "b@h: failed prepare stages nothing");

    // c@h prepares ok.
    let c_actions = part_c.on_message(prepare_msg.clone(), "a@h", now, SlotStatus::Ready);
    let c_reply = expect_prepared_ok(&c_actions, "c@h");

    // --- Coordinator tallies a@h ok, then b@h error -> abort.
    let a_reply_rt = wire_roundtrip(&a_reply, &atoms);
    let b_error_rt = wire_roundtrip(&b_error_reply, &atoms);
    let c_reply_rt = wire_roundtrip(&c_reply, &atoms);

    // Tally a@h first: not all prepared yet, coordinator still waiting.
    assert!(
        coord
            .on_message(a_reply_rt, "a@h", now, SlotStatus::Ready)
            .is_empty(),
        "a@h prepared ok: coordinator must keep waiting"
    );
    assert!(!coord.is_idle(), "coordinator must still be in-flight");

    // Now tally b@h error: coordinator aborts immediately.
    let abort_actions = coord.on_message(b_error_rt, "b@h", now, SlotStatus::Ready);
    match abort_actions.as_slice() {
        [
            ClusterReloadAction::Broadcast {
                msg: ClusterReloadMsg::Abort { update_id: 2 },
            },
            ClusterReloadAction::Rollback { update_id: 2 },
        ] => {
            // Correct: abort broadcast + coordinator's own rollback.
        }
        other => panic!("b@h error must trigger abort + rollback on coordinator; got {other:?}"),
    }
    assert!(coord.is_idle(), "coordinator idle after abort");

    // The c@h reply arrives late (abort already sent); coordinator ignores it.
    let late = coord.on_message(c_reply_rt, "c@h", now, SlotStatus::Ready);
    assert!(
        late.is_empty(),
        "late c@h prepared after coordinator aborted must be ignored"
    );

    // --- Deliver abort to a@h and c@h participants so they roll back their staging.
    let abort_msg = wire_roundtrip(&ClusterReloadMsg::Abort { update_id: 2 }, &atoms);
    let a_abort = part_a.on_message(abort_msg.clone(), "a@h", now, SlotStatus::Ready);
    let c_abort = part_c.on_message(abort_msg, "a@h", now, SlotStatus::Ready);

    assert!(
        matches!(
            a_abort.as_slice(),
            [ClusterReloadAction::Rollback { update_id: 2 }]
        ),
        "a@h abort must emit Rollback; got {a_abort:?}"
    );
    assert!(
        matches!(
            c_abort.as_slice(),
            [ClusterReloadAction::Rollback { update_id: 2 }]
        ),
        "c@h abort must emit Rollback; got {c_abort:?}"
    );

    assert!(
        part_a.is_idle() && part_b.is_idle() && part_c.is_idle(),
        "all participants must be idle after the abort"
    );

    // --- Post-abort: all nodes still hold v1 as curr; no v2 was installed.
    let mod_atom = module_atom();
    for (node, cs, v1) in [
        ("a", &cs_a, &v1_a),
        ("b", &cs_b, &v1_b),
        ("c", &cs_c, &v1_c),
    ] {
        let entry = cs.entry(&mod_atom).expect("v1 must still be registered");
        assert!(
            entry
                .current_module()
                .is_some_and(|current| std::ptr::eq(current, v1.as_ref())),
            "post-abort: node {node} must still have v1 as curr (no v2 installed)"
        );
        assert!(
            entry.old_module().is_none(),
            "post-abort: node {node} must have no old (no two-version swap occurred)"
        );
    }
}

// ---------------------------------------------------------------------------
// Test 3 (ignored): live 3-node TLS cluster version.
//
// BLOCKER: G1 driver wiring is not present.
//
// The live-cluster rolling upgrade requires the following to be wired before
// this test can run:
//
// 1. `DreamNode::broadcast` must be able to deliver to a registered name on
//    EACH PEER, not just those that have a process registered under the name.
//    Currently, `broadcast` delivers to processes registered via
//    `ProcessTable::register_name`. A code-server-cluster receiver process must
//    be spawned and registered under `CODE_SERVER_CLUSTER_NAME` on each node's
//    `ProcessTable` at boot, before the test submits the 2PC.
//
// 2. The inbound `DistInbox` drain (`apply_events_to_table`) must route
//    REG_SEND messages arriving at `CODE_SERVER_CLUSTER_NAME` to a
//    `ClusterReload::on_message` call. That routing does not exist: the current
//    `apply_events_to_table` delivers to process mailboxes, not to a Rust
//    state-machine callback.
//
// 3. The `ClusterReloadAction::Commit` leg must lower `ModuleRepr` to IR and
//    publish it through the portable activation batch, using the same logic as
//    `apply_commit` above in the daemon's event loop rather than a test helper.
//
// 4. "Which version does node X run?" requires a way to query the node's
//    `CodeServer` from the test. Currently there is no external RPC for this.
//    The test would need to either:
//    (a) export a diagnostic RPC from `dreamvm-cli daemon`, or
//    (b) keep a shared Arc<RwLock<CodeServer>> between the test driver and the
//        acceptance harness, which is incompatible with the OS-process daemon shape.
//
// Until these gaps are closed, this test documents the intended assertion
// structure as a design record.
// ---------------------------------------------------------------------------

#[test]
#[ignore = "NORTHSTAR feature gap -- DreamNode has no code-server-cluster receiver \
            wiring (4 pieces: CODE_SERVER_CLUSTER_NAME registration, v1 pre-load, \
            DistInbox drain -> ClusterReload::on_message routing + action execution, \
            version-query RPC). See docs/process/backlog.md [Cluster-2PC] entry + \
            the inline notes at rolling_upgrade_2pc.rs:41-48 + \
            docs/crates/dreamvm-code-server-cluster.md Deferred section. The pure \
            state machine ships; the live driver does not. Standard OTP does not do \
            cluster-wide 2PC (per-node code:load_file + sync_nodes barrier is the \
            OTP-parity path, covered by v0.7 [Hot-upgrade] release_handler work)."]
fn rolling_upgrade_live_cluster() {
    // When this runs: use the MeshNode pattern from partition_heal.rs to form a
    // 3-node TLS cluster, then:
    //
    // 1. Register a CODE_SERVER_CLUSTER_NAME process on each node's ProcessTable.
    // 2. Pre-load dreamvm_rolling_sentinel v1 on all three nodes' CodeServers.
    // 3. Submit the 2PC (coord.submit) from node 0.
    // 4. Route Broadcast actions through DreamNode::broadcast.
    // 5. Drain DistInbox on each node; feed inbound 2PC messages to ClusterReload::on_message.
    // 6. Assert: pre-commit all three return v1; post-commit all three return v2.
    //
    // Negative test extension: induce a prepare failure on node 2 by delivering
    // a bad prepare (corrupted bytecode); assert no node commits.
    //
    // The pure in-process version of these assertions lives in the two tests
    // above (`three_node_2pc_happy_path_all_nodes_commit_atomically` and
    // `three_node_2pc_prepare_failure_aborts_all_nodes`), which run today.
    unimplemented!("G1 driver wiring not present; see #[ignore] blocker note above");
}
