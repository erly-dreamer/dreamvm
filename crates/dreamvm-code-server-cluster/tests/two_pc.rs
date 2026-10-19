//! End-to-end 2PC cluster-reload drive with a constructed second participant.
//!
//! The full live test -- 3 real DREAM OS processes, EPMD, a LiveView session
//! that survives the rolling reload -- is G1's acceptance harness. What D2 owns
//! and proves here is the 2PC *protocol* itself: drive the coordinator and a
//! constructed second participant through prepare -> commit, asserting that the
//! commit installs the new module version into a REAL `CodeServer` two-version
//! registry (not a mock), using a REAL `.beam` fixture as the candidate
//! bytecode. The constructed participant stands in for the second node's state
//! machine; the message hops are the term-encoded 2PC control messages the C3
//! broadcast / send path would carry.
//!
//! Coverage:
//! - `prepare -> all-prepared -> commit` installs the staged module on both
//!   participants' code servers + emits the cluster-wide `code_change` drive.
//! - `prepare -> error` aborts (a participant that fails validation drives the
//!   coordinator to broadcast abort + roll back).
//! - bounded-prepare self-abort: a prepared participant with no commit/abort
//!   rolls back when its deadline elapses.
//! - the wire codec round-trips through `encode_message` / `decode_message`
//!   (the REG_SEND broadcast payload), so the protocol survives serialisation.

use std::sync::Arc;
use std::time::{Duration, Instant};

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
// Lowering harness (the driver's Commit leg: ModuleRepr -> DreamModule).
// ---------------------------------------------------------------------------

fn lower_repr(bif_table: &BifTable, repr: &ModuleRepr) -> Result<DreamModule, dreamvm_ir::IrError> {
    lower(repr, bif_table)
}

/// The real candidate: the G3 code_change fixture. Its module name is
/// `g3_code_change_test`; it is a gen_server with a `code_change/3` callback,
/// so it is exactly the cluster-wide-code_change target the protocol exists for.
fn candidate_bytecode() -> Vec<u8> {
    dreamvm_test_fixtures::fixture_bytes("g3_code_change_test").to_vec()
}

const MODULE: &str = "g3_code_change_test";

/// Execute a participant's `Commit` action against a real `CodeServer`,
/// returning the registry load result. This is the driver's commit leg: lower
/// the staged `ModuleRepr` to IR, then call the two-version swap.
fn apply_commit(action: &ClusterReloadAction, cs: &mut FixtureCodeServer) -> Option<LoadResult> {
    if let ClusterReloadAction::Commit { repr, .. } = action {
        let module = repr.loaded_info().name;
        let prior = cs
            .acquire_current_for_dispatch(&module)
            .expect("an upgrade retains its current execution authority");
        let prior_snapshot = cs
            .callable_generation_snapshot(&module, ModuleGeneration::Current)
            .expect("the current generation has a callable identity");
        let bif_table = BifTable::new();
        let dream_module = lower_repr(&bif_table, repr).expect("fixture lowers to IR");
        let result = publish_portable_batch(cs, Arc::new(dream_module), repr.loaded_info());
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
        Some(result)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// The happy path: prepare -> all-prepared -> commit installs on both nodes.
// ---------------------------------------------------------------------------

#[test]
fn full_2pc_prepare_commit_installs_new_version_on_both_participants() {
    let now = Instant::now();
    let atom_table = Arc::new(AtomTable::default());

    // Two nodes: a@h is the coordinator (and a participant), b@h is the second
    // participant (the constructed second node). Each owns a CodeServer.
    let mut coord = ClusterReload::new("a@h", ClusterReloadConfig::default());
    let mut part_b = ClusterReload::new("b@h", ClusterReloadConfig::default());
    let mut cs_a = code_server();
    let mut cs_b = code_server();

    // Both nodes already run v1 of the module (so commit is an Upgrade, not a
    // fresh Loaded -- the realistic hot-reload case with an old generation).
    preload_v1(&mut cs_a);
    preload_v1(&mut cs_b);

    // --- Submit: coordinator broadcasts prepare to {a@h, b@h}. ---
    let bytecode = candidate_bytecode();
    let actions = coord
        .submit(
            1,
            MODULE,
            bytecode.clone(),
            None,
            vec!["a@h".to_string(), "b@h".to_string()],
        )
        .expect("submit");
    let prepare_msg = expect_single_broadcast(&actions);

    // The prepare rides the wire as a REG_SEND term; round-trip it.
    let prepare_msg = wire_roundtrip(&prepare_msg, &atom_table);

    // --- a@h (the coordinator's own participant copy) handles prepare. ---
    // The coordinator node is also a participant: it stages its own copy. We
    // model that with a separate participant machine for a@h.
    let mut part_a = ClusterReload::new("a@h", ClusterReloadConfig::default());
    let a_actions = part_a.on_message(prepare_msg.clone(), "a@h", now, SlotStatus::Ready);
    let a_reply = expect_prepared_ok(&a_actions, "a@h");

    // --- b@h handles prepare: validates the real .beam, stages, replies ok. ---
    let b_actions = part_b.on_message(prepare_msg, "a@h", now, SlotStatus::Ready);
    let b_reply = expect_prepared_ok(&b_actions, "b@h");

    // --- Coordinator tallies both prepared replies. ---
    assert!(
        coord
            .on_message(
                wire_roundtrip(&a_reply, &atom_table),
                "a@h",
                now,
                SlotStatus::Ready
            )
            .is_empty(),
        "one of two prepared: no commit yet"
    );
    let commit_actions = coord.on_message(
        wire_roundtrip(&b_reply, &atom_table),
        "b@h",
        now,
        SlotStatus::Ready,
    );
    let commit_msg = expect_single_broadcast(&commit_actions);
    assert!(
        matches!(commit_msg, ClusterReloadMsg::Commit { update_id: 1 }),
        "all prepared -> coordinator commits"
    );
    assert!(coord.is_idle(), "coordinator idle after commit broadcast");

    // --- Each participant handles commit: install + drive code_change. ---
    let commit_msg = wire_roundtrip(&commit_msg, &atom_table);

    let a_commit = part_a.on_message(commit_msg.clone(), "a@h", now, SlotStatus::Ready);
    assert_commit_then_code_change(&a_commit, &mut cs_a);

    let b_commit = part_b.on_message(commit_msg, "a@h", now, SlotStatus::Ready);
    assert_commit_then_code_change(&b_commit, &mut cs_b);

    // Both participants are idle and hold the new version as `curr` with v1 as
    // `old` (the two-version swap = the per-node atomic install).
    assert!(part_a.is_idle() && part_b.is_idle());
    for cs in [&cs_a, &cs_b] {
        let entry = cs.entry(&module_atom()).expect("module registered");
        assert!(
            entry.current_module().is_some(),
            "new version installed as current"
        );
        assert!(
            entry.old_module().is_some(),
            "v1 retained as old after the swap"
        );
    }
}

// ---------------------------------------------------------------------------
// Abort on a prepare error: a participant rejects, coordinator aborts.
// ---------------------------------------------------------------------------

#[test]
fn prepare_error_drives_coordinator_abort_and_participant_rollback() {
    let now = Instant::now();
    let mut coord = ClusterReload::new("a@h", ClusterReloadConfig::default());
    let mut part_b = ClusterReload::new("b@h", ClusterReloadConfig::default());

    coord
        .submit(
            2,
            MODULE,
            candidate_bytecode(),
            None,
            vec!["a@h".to_string(), "b@h".to_string()],
        )
        .expect("submit");

    // b@h receives a prepare carrying GARBAGE bytecode (not a valid .beam). It
    // must reply {error, decode_failed} and stage nothing.
    let bad_prepare = ClusterReloadMsg::Prepare {
        update_id: 2,
        module: MODULE.to_string(),
        bytecode: vec![0xff, 0x00, 0x13, 0x37], // not a BEAM file
        migration_fn: None,
    };
    let b_actions = part_b.on_message(bad_prepare, "a@h", now, SlotStatus::Ready);
    let reply = match &b_actions[..] {
        [ClusterReloadAction::ReplyToCoordinator { msg, .. }] => msg.clone(),
        other => panic!("expected a single prepared reply; got {other:?}"),
    };
    assert!(
        matches!(
            &reply,
            ClusterReloadMsg::Prepared {
                result: PrepareResult::Error(_),
                ..
            }
        ),
        "invalid bytecode must reply {{error, _}}"
    );
    assert!(part_b.is_idle(), "a failed prepare stages nothing");

    // Coordinator sees the error -> abort broadcast + own rollback, then idle.
    let coord_actions = coord.on_message(reply, "b@h", now, SlotStatus::Ready);
    assert!(
        matches!(
            coord_actions.as_slice(),
            [
                ClusterReloadAction::Broadcast {
                    msg: ClusterReloadMsg::Abort { update_id: 2 }
                },
                ClusterReloadAction::Rollback { update_id: 2 },
            ]
        ),
        "a prepare error aborts the whole update; got {coord_actions:?}"
    );
    assert!(coord.is_idle());
}

// ---------------------------------------------------------------------------
// Bounded-prepare self-abort: a prepared node with no commit/abort rolls back.
// ---------------------------------------------------------------------------

#[test]
fn bounded_prepare_self_aborts_after_timeout() {
    let start = Instant::now();
    // A short timeout so the test does not actually wait 60 s; we advance the
    // monotonic clock by passing a later `now` into `tick`.
    let config = ClusterReloadConfig {
        prepare_timeout: Duration::from_millis(50),
    };
    let mut part = ClusterReload::new("b@h", config);

    // Prepare with a real candidate -> staged, deadline armed at start+50ms.
    let prepare = ClusterReloadMsg::Prepare {
        update_id: 3,
        module: MODULE.to_string(),
        bytecode: candidate_bytecode(),
        migration_fn: None,
    };
    let actions = part.on_message(prepare, "a@h", start, SlotStatus::Ready);
    expect_prepared_ok(&actions, "b@h");
    assert!(!part.is_idle(), "participant is prepared, awaiting commit");

    // Tick before the deadline: no self-abort.
    let before = part.tick(start + Duration::from_millis(10));
    assert!(before.is_empty(), "must not self-abort before the deadline");
    assert!(!part.is_idle());

    // Tick after the deadline: self-abort (rollback) + back to idle.
    let after = part.tick(start + Duration::from_millis(100));
    assert!(
        matches!(
            after.as_slice(),
            [ClusterReloadAction::Rollback { update_id: 3 }]
        ),
        "deadline elapsed with no commit/abort must self-abort; got {after:?}"
    );
    assert!(part.is_idle(), "self-abort frees the slot");
}

// ---------------------------------------------------------------------------
// A late commit after self-abort raises a loud divergence action.
// ---------------------------------------------------------------------------

#[test]
fn commit_after_self_abort_raises_divergence() {
    let start = Instant::now();
    let config = ClusterReloadConfig {
        prepare_timeout: Duration::from_millis(10),
    };
    let mut part = ClusterReload::new("b@h", config);
    let cs = code_server();

    part.on_message(
        ClusterReloadMsg::Prepare {
            update_id: 4,
            module: MODULE.to_string(),
            bytecode: candidate_bytecode(),
            migration_fn: None,
        },
        "a@h",
        start,
        SlotStatus::Ready,
    );
    // Self-abort.
    let _ = part.tick(start + Duration::from_secs(1));
    assert!(part.is_idle());

    // A commit arriving late finds the self-aborted record -> emits Divergence.
    let late = part.on_message(
        ClusterReloadMsg::Commit { update_id: 4 },
        "a@h",
        start,
        SlotStatus::Ready,
    );
    assert!(
        matches!(
            late.as_slice(),
            [ClusterReloadAction::Divergence { update_id: 4 }]
        ),
        "late commit after self-abort must emit Divergence; got {late:?}"
    );
    assert!(
        cs.entry(&module_atom()).is_none(),
        "nothing installed by a diverged commit"
    );
}

// ---------------------------------------------------------------------------
// D3 canary routing: an in-flight process stays on OLD code across a reload.
// ---------------------------------------------------------------------------

/// Proves the canary-pin invariant at the registry + state-machine level: after
/// a hot reload commits, the prior generation is STILL present (`old`), so a
/// process mid-execution that is pinned to the old generation keeps resolving
/// against it -- it is not force-migrated. This is the per-node mechanic the
/// LiveView-sessions-survive bar rests on; the live 3-node session assertion is
/// G1's (it needs real OS processes + a real LiveView WebSocket).
#[test]
fn in_flight_process_stays_on_old_generation_across_a_reload() {
    use dreamvm_process::CodePin;

    let now = Instant::now();
    let mut part = ClusterReload::new("b@h", ClusterReloadConfig::default());
    let mut cs = code_server();
    let v1 = preload_v1(&mut cs); // v1 is current

    // Model a process that is mid-execution in v1 at reload time. The driver
    // pins it to the OLD generation; BEAM keeps it on old code until it makes a
    // fully-qualified call. We assert the pin names the module and the registry
    // retains old after the swap.
    let atom_table = AtomTable::default();
    let pin = CodePin {
        module: atom_table.intern(MODULE).expect("intern"),
    };
    assert_eq!(pin.module.atom().as_str(), MODULE, "pin names the module");

    // Prepare + commit a forward reload (slot is Ready: only curr, old is free).
    let prepare = ClusterReloadMsg::Prepare {
        update_id: 1,
        module: MODULE.to_string(),
        bytecode: candidate_bytecode(),
        migration_fn: None,
    };
    expect_prepared_ok(
        &part.on_message(prepare, "a@h", now, SlotStatus::Ready),
        "b@h",
    );
    let commit = part.on_message(
        ClusterReloadMsg::Commit { update_id: 1 },
        "a@h",
        now,
        SlotStatus::Ready,
    );
    assert_commit_then_code_change(&commit, &mut cs);

    // After commit: v2 is curr, v1 is retained as `old`. A process pinned to the
    // old generation can therefore still resolve its code -- it was NOT purged
    // out from under the in-flight process. This is the canary window.
    let entry = cs.entry(&module_atom()).expect("module registered");
    let current = entry
        .current_module()
        .expect("v2 is the new current generation");
    assert!(
        !std::ptr::eq(current, v1.as_ref()),
        "the reload publishes a distinct activated current generation"
    );
    assert!(
        entry
            .old_module()
            .is_some_and(|old| std::ptr::eq(old, v1.as_ref())),
        "v1 must remain as `old` so a pinned in-flight process keeps running it"
    );
}

// ---------------------------------------------------------------------------
// D3 rollback (reverse 2PC): re-promote the prior generation on a real registry.
// ---------------------------------------------------------------------------

/// Drives a forward reload to commit (v1->v2), then a rollback that re-promotes
/// v1 in a REAL `CodeServer`. Proves the reverse 2PC installs through the
/// two-version swap, not a re-distribution of bytecode.
#[test]
fn full_rollback_re_promotes_the_prior_generation() {
    use dreamvm_code_server::RollbackResult;

    let now = Instant::now();
    let atom_table = Arc::new(AtomTable::default());
    let mut coord = ClusterReload::new("a@h", ClusterReloadConfig::default());
    let mut part = ClusterReload::new("b@h", ClusterReloadConfig::default());
    let mut cs = code_server();
    let v1_curr = preload_v1(&mut cs);

    // --- Forward reload to commit so the node holds curr=v2, old=v1. ---
    let prepare = ClusterReloadMsg::Prepare {
        update_id: 1,
        module: MODULE.to_string(),
        bytecode: candidate_bytecode(),
        migration_fn: None,
    };
    expect_prepared_ok(
        &part.on_message(prepare, "a@h", now, SlotStatus::Ready),
        "b@h",
    );
    let commit = part.on_message(
        ClusterReloadMsg::Commit { update_id: 1 },
        "a@h",
        now,
        SlotStatus::Ready,
    );
    assert_commit_then_code_change(&commit, &mut cs);
    let v2_curr = cs
        .acquire_current_for_dispatch(&module_atom())
        .expect("v2 is current");

    // --- Rollback: coordinator submits a reverse 2PC. ---
    let rb_actions = coord
        .submit_rollback(2, MODULE, None, vec!["b@h".to_string()])
        .expect("submit_rollback");
    let rb_prepare = wire_roundtrip(&expect_single_broadcast(&rb_actions), &atom_table);

    // The participant has an `old` (v1) to revert to, so its slot is Ready.
    let rb_reply = expect_prepared_ok(
        &part.on_message(rb_prepare, "a@h", now, SlotStatus::Ready),
        "b@h",
    );
    let rb_commit_msg = expect_single_broadcast(&coord.on_message(
        wire_roundtrip(&rb_reply, &atom_table),
        "b@h",
        now,
        SlotStatus::Ready,
    ));
    assert!(
        matches!(
            rb_commit_msg,
            ClusterReloadMsg::RollbackCommit { update_id: 2 }
        ),
        "all prepared on a rollback -> rollback_commit; got {rb_commit_msg:?}"
    );

    // --- Participant applies the rollback commit against the real registry. ---
    let rb_commit = part.on_message(
        wire_roundtrip(&rb_commit_msg, &atom_table),
        "a@h",
        now,
        SlotStatus::Ready,
    );
    match rb_commit.as_slice() {
        [
            ClusterReloadAction::RollbackCommit { module, .. },
            ClusterReloadAction::DriveCodeChange {
                direction: dreamvm_code_server_cluster::CodeChangeDirection::Down,
                ..
            },
        ] => {
            assert_eq!(module, MODULE);
            // Driver leg: re-promote old -> curr.
            let permission = mutation_permission(&cs);
            assert_eq!(
                cs.rollback_to_old(&permission, &module_atom()).unwrap(),
                RollbackResult::RolledBack
            );
            permission.release().expect("retire rollback permission");
        }
        other => panic!("expected [RollbackCommit, DriveCodeChange(Down)]; got {other:?}"),
    }

    // curr is v1 again; old is empty.
    let restored = cs
        .acquire_current_for_dispatch(&module_atom())
        .expect("v1 restored as current");
    assert!(
        Arc::ptr_eq(&restored, &v1_curr),
        "rollback restores the exact prior activated generation"
    );
    assert!(
        !Arc::ptr_eq(&restored, &v2_curr),
        "after rollback, current is no longer v2"
    );
    assert!(
        cs.entry(&module_atom())
            .is_some_and(|entry| entry.old_module().is_none()),
        "old slot empty after re-promotion"
    );
}

// ---------------------------------------------------------------------------
// D3 reverse-migration enforcement: a downgrade with no prior generation fails
// loud rather than silently corrupting the cluster.
// ---------------------------------------------------------------------------

#[test]
fn rollback_with_no_prior_generation_fails_loud() {
    use dreamvm_code_server::RollbackResult;

    let now = Instant::now();
    let mut part = ClusterReload::new("b@h", ClusterReloadConfig::default());
    let mut cs = code_server();
    preload_v1(&mut cs); // only curr=v1, no old -- nothing to revert to

    // The driver computes the slot status from the registry: no `old`, so a
    // rollback's reverse migration is structurally impossible -> Blocked.
    let old_present = cs
        .entry(&module_atom())
        .is_some_and(|entry| entry.old_module().is_some());
    let slot = if old_present {
        SlotStatus::Ready
    } else {
        SlotStatus::Blocked
    };
    assert_eq!(slot, SlotStatus::Blocked, "no old generation to revert to");

    let actions = part.on_message(
        ClusterReloadMsg::RollbackPrepare {
            update_id: 9,
            module: MODULE.to_string(),
            migration_fn: None,
        },
        "a@h",
        now,
        slot,
    );
    // Must fail loud (ReverseMigrationFailed) AND vote error so the coordinator
    // aborts the whole rollback.
    assert!(
        matches!(
            actions.as_slice(),
            [
                ClusterReloadAction::ReverseMigrationFailed { reason, .. },
                ClusterReloadAction::ReplyToCoordinator {
                    msg: ClusterReloadMsg::Prepared { result: PrepareResult::Error(_), .. },
                    ..
                },
            ] if reason == "no_reverse_migration"
        ),
        "no prior generation must fail loud + vote error; got {actions:?}"
    );
    assert!(part.is_idle(), "a rejected rollback stages nothing");

    // Belt-and-braces: the registry itself reports nothing to roll back to.
    let permission = mutation_permission(&cs);
    assert_eq!(
        cs.rollback_to_old(&permission, &module_atom()).unwrap(),
        RollbackResult::NoPriorGeneration
    );
    permission
        .release()
        .expect("retire rejected rollback permission");
    assert!(
        cs.is_loaded(&module_atom()),
        "the broken state is left intact (curr untouched) -- not silently corrupted"
    );
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn mutation_permission(cs: &CodeServer) -> dreamvm_code_server::CodePermission {
    match cs.try_code_permission(dreamvm_code_server::CodePermissionPurpose::Mutation) {
        dreamvm_code_server::CodePermissionAdmission::Acquired(permission) => permission,
        dreamvm_code_server::CodePermissionAdmission::Busy(_) => {
            panic!("the isolated fixture has no concurrent code transaction")
        }
        dreamvm_code_server::CodePermissionAdmission::Closed => {
            panic!("the fixture code server remains open")
        }
    }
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

/// Preload a stand-in "v1" so commit is an Upgrade (curr=v2, old=v1).
fn preload_v1(cs: &mut FixtureCodeServer) -> Arc<ActivatedExecutionModule> {
    let bytecode = candidate_bytecode();
    let repr = dreamvm_loader::parse_beam(&bytecode).expect("fixture parses");
    let bif_table = BifTable::new();
    let dm = lower_repr(&bif_table, &repr).expect("fixture lowers");
    let r = publish_portable_batch(cs, Arc::new(dm), repr.loaded_info());
    assert_eq!(r, LoadResult::Loaded, "v1 preloads as a fresh module");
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

/// Round-trip a message through the wire codec to prove it survives the
/// REG_SEND broadcast serialisation that C3 carries.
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
                "expected a `prepared, ok` from {from}; got {msg:?}"
            );
            msg.clone()
        }
        other => panic!("expected a single ReplyToCoordinator; got {other:?}"),
    }
}

/// A participant's commit must emit exactly `[Commit, DriveCodeChange]`, and the
/// Commit must install the staged version into the code server (Upgrade, since
/// v1 was preloaded).
fn assert_commit_then_code_change(actions: &[ClusterReloadAction], cs: &mut FixtureCodeServer) {
    match actions {
        [
            commit @ ClusterReloadAction::Commit { module, .. },
            ClusterReloadAction::DriveCodeChange {
                module: cc_module, ..
            },
        ] => {
            assert_eq!(module, MODULE, "commit targets the reloaded module");
            assert_eq!(cc_module, MODULE, "code_change drives the same module");
            let result = apply_commit(commit, cs).expect("Commit action installs");
            assert_eq!(
                result,
                LoadResult::Upgraded,
                "commit upgrades over the preloaded v1 (two-version swap)"
            );
        }
        other => panic!("expected [Commit, DriveCodeChange]; got {other:?}"),
    }
}
