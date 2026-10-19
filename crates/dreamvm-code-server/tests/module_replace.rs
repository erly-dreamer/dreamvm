//! E.4: module-table replace-vs-duplicate on re-load.
//!
//! Verifies that loading a module twice with DIFFERENT bytes/content for the
//! SAME module name results in exactly ONE entry in the code-server registry,
//! with `curr` pointing to the NEW version and `old` retaining the prior one.
//!
//! The risk being tested: if re-load silently DUPLICATED entries (two HashMap
//! keys for the same name) then parallel tests reusing a module name could
//! collide or dispatch to a stale version. The single-entry invariant is
//! ensured by `HashMap::entry(...).or_insert_with(...)` in `CodeServer::load_module`.
//!
//! OTP reference: `code_server.erl::load_code/4` -- single-generation replace
//! (curr/old, never a third slot). OTP never duplicates module entries.
//!
//! # Single-generation behaviour at v0.4
//!
//! DREAM at v0.4 is single-generation in the sense that the registry holds at
//! most one HashMap entry per module name. That entry has up to two version
//! slots (`curr` and `old`). Loading the same name twice:
//!   load 1: curr = v1, old = None  => LoadResult::Loaded
//!   load 2: curr = v2, old = v1    => LoadResult::Upgraded
//!
//! `cs.len()` must remain 1 after both loads (one HashMap entry, two slots).
//! `lookup_current` must return v2. `entry.old` must hold v1 (not lost).
//! There must be NO duplication of the HashMap key.

use std::sync::Arc;

use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::{LoadResult, StageModuleError};
use dreamvm_ir::{DreamModule, lower};
use dreamvm_loader::{BeamSourceIdentity, LoadedModuleInfo, parse_beam};

mod support;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn with_ignored_chunk(source: &[u8], id: [u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = source.to_vec();
    out.extend_from_slice(&id);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out.extend(std::iter::repeat_n(0, (4 - payload.len() % 4) % 4));
    let form_size = u32::try_from(out.len() - 8).expect("test BEAM fits IFF length");
    out[4..8].copy_from_slice(&form_size.to_be_bytes());
    out
}

fn lower_fixture(bytes: &[u8]) -> (Arc<DreamModule>, LoadedModuleInfo) {
    let repr = parse_beam(bytes).expect("fixture variant parses");
    let info = repr.loaded_info();
    let module = Arc::new(lower(&repr, &BifTable::new()).expect("fixture variant lowers"));
    (module, info)
}

/// Build a minimal but distinguishable executable + loaded-info pair.
///
/// `version` is used to give different arities to the stub function, making
/// the two modules distinguishable by `Arc` pointer identity as well as by
/// the `arity` field. Two calls with different `version` values produce
/// modules that are not pointer-equal.
fn make_versioned_module(name: &str, version: u32) -> (Arc<DreamModule>, LoadedModuleInfo) {
    support::synthetic_module(name, version)
}

// ---------------------------------------------------------------------------
// E.4 core test
// ---------------------------------------------------------------------------

/// Load the same module name twice with different content (different arity as
/// a version marker). Assert:
///
/// 1. First load returns `LoadResult::Loaded`.
/// 2. Second load returns `LoadResult::Upgraded` (not `Loaded`; not duplicated).
/// 3. `cs.len() == 1`: exactly ONE registry entry -- no duplication.
/// 4. `lookup_current` returns the NEW (v2) module pointer.
/// 5. `entry.old` holds the OLD (v1) module pointer (single-generation
///    replace; prior curr is not lost, just demoted to `old`).
///
/// OTP contract: `code_server.erl::load_code/4` -- a second load promotes
/// the previous curr to old; the module name has exactly one entry with two
/// generation slots.
#[test]
fn reload_same_module_replaces_curr_no_duplication() {
    let mut cs = support::code_server();

    // --- First load (v1) ---
    let (dm_v1, repr_v1) = make_versioned_module("hot_module", 1);
    let r1 = support::publish_module(&mut cs, dm_v1, repr_v1);
    assert_eq!(
        r1,
        LoadResult::Loaded,
        "first load must return LoadResult::Loaded"
    );

    // --- Second load (v2, different content) ---
    let (dm_v2, repr_v2) = make_versioned_module("hot_module", 2);
    let name_atom = support::atom("hot_module");
    let dm_v1_ptr = std::ptr::from_ref(support::current_module(&cs, &name_atom));
    let r2 = support::publish_module(&mut cs, dm_v2, repr_v2);
    assert_eq!(
        r2,
        LoadResult::Upgraded,
        "second load of same module must return LoadResult::Upgraded, not Loaded"
    );

    // --- Invariant 1: single registry entry ---
    assert_eq!(
        cs.len(),
        1,
        "code server must have exactly ONE entry after two loads of the same module name; \
         duplicate entries would cause non-deterministic dispatch"
    );

    // --- Invariant 2: curr resolves to v2 ---
    let current = support::current_module(&cs, &name_atom);
    let dm_v2_ptr = std::ptr::from_ref(current);
    assert_eq!(current.module().functions[0].arity, 2);

    // --- Invariant 3: old retains v1 ---
    let entry = cs
        .entry(&name_atom)
        .expect("hot_module entry must exist in registry");
    let old = entry
        .old_module()
        .expect("old slot must hold v1 after upgrade (single-generation model)");
    assert_eq!(
        std::ptr::from_ref(old),
        dm_v1_ptr,
        "old slot must hold v1 (the prior curr), not be lost or point to v2"
    );

    // --- Invariant 4: v1 and v2 are distinct (the version marker worked) ---
    assert_ne!(
        dm_v1_ptr, dm_v2_ptr,
        "v1 and v2 must be distinct Arc allocations (test setup invariant)"
    );
}

#[test]
fn raw_source_identity_stays_with_pending_current_and_old_executable_generations() {
    let source = dreamvm_test_fixtures::fixture_bytes("factorial");
    let variant = with_ignored_chunk(source, *b"DvID", b"generation-two");
    let (first_module, first_info) = lower_fixture(source);
    let (second_module, second_info) = lower_fixture(&variant);

    assert_eq!(first_info.md5, second_info.md5);
    assert_ne!(
        first_module.metadata.source_identity,
        second_module.metadata.source_identity
    );
    assert!(matches!(
        first_module.metadata.source_identity,
        BeamSourceIdentity::RawBeam(_)
    ));

    let name = first_info.name.clone();
    let first_identity = first_module.metadata.source_identity;
    let second_identity = second_module.metadata.source_identity;
    let mut server = support::code_server();
    assert_eq!(
        support::publish_module(&mut server, first_module, first_info),
        LoadResult::Loaded
    );

    let token = server
        .stage_module(second_module, second_info, None)
        .expect("upgrade candidate stages");
    let pending = server
        .pending_module(&name)
        .expect("candidate remains pending");
    assert_eq!(
        pending.module().module().metadata.source_identity,
        second_identity
    );
    assert_eq!(
        server
            .current_module(&name)
            .expect("first generation remains current")
            .module()
            .metadata
            .source_identity,
        first_identity
    );

    assert_eq!(
        support::commit_fixture_module(&mut server, token),
        Ok(LoadResult::Upgraded)
    );
    let entry = server
        .entry(&name)
        .expect("committed generations remain paired");
    assert_eq!(
        entry
            .current_module()
            .unwrap()
            .module()
            .metadata
            .source_identity,
        second_identity
    );
    assert_eq!(
        entry
            .old_module()
            .unwrap()
            .module()
            .metadata
            .source_identity,
        first_identity
    );
}

/// A third load without purging old must be blocked with `NotPurged`.
///
/// This is the complement of the replace test: DREAM does not silently
/// accumulate three generations. The caller must purge old before loading
/// again.
///
/// OTP: `code_server.erl` returns `{error, not_purged}` when both `curr` and
/// `old` slots are occupied.
#[test]
fn third_load_without_purge_is_rejected_not_duplicated() {
    let mut cs = support::code_server();

    for v in 1..=2 {
        let (dm, repr) = make_versioned_module("hot_module", v);
        support::publish_module(&mut cs, dm, repr);
    }

    // third load: both slots occupied
    let (dm_v3, repr_v3) = make_versioned_module("hot_module", 3);
    let r3 = support::stage_module(&mut cs, dm_v3, repr_v3, None)
        .expect_err("a third generation is rejected before staging");
    assert_eq!(
        r3,
        StageModuleError::NotPurged {
            module: support::atom("hot_module")
        },
        "third load must return NotPurged; old must be purged before another upgrade"
    );

    // Still exactly one registry entry -- no duplication on rejected load.
    assert_eq!(
        cs.len(),
        1,
        "rejected load must not create a second registry entry"
    );
}

/// Independent modules loaded under distinct names must each occupy their
/// own entry (no cross-contamination from the replace logic).
#[test]
fn distinct_module_names_each_get_their_own_entry() {
    let mut cs = support::code_server();

    let (dm_a, repr_a) = make_versioned_module("module_alpha", 1);
    let (dm_b, repr_b) = make_versioned_module("module_beta", 1);
    support::publish_module(&mut cs, dm_a, repr_a);
    support::publish_module(&mut cs, dm_b, repr_b);

    assert_eq!(
        cs.len(),
        2,
        "two distinct module names must occupy two separate registry entries"
    );

    assert!(
        cs.current_module(&support::atom("module_alpha")).is_some(),
        "module_alpha must be present"
    );
    assert!(
        cs.current_module(&support::atom("module_beta")).is_some(),
        "module_beta must be present"
    );
}

/// Rolling back re-promotes the deleted-over generation whole: its code, its
/// callable identity, and the filename it was loaded from.
#[test]
fn rollback_restores_the_old_generation_source_path_and_identity() {
    use dreamvm_code_server::{LoadedFilename, ModuleGeneration, RollbackResult};

    let mut cs = support::code_server();
    let name = support::atom("factorial");
    let source = dreamvm_test_fixtures::fixture_bytes("factorial");
    let publish = |cs: &mut support::TestCodeServer, path: &str| {
        let (module, info) = lower_fixture(source);
        let token =
            support::stage_module(cs, module, info, Some(LoadedFilename::Path(path.into())))
                .expect("generation stages");
        support::commit_fixture_module(cs, token).expect("generation publishes");
    };

    publish(&mut cs, "/old/factorial.beam");
    let first = std::ptr::from_ref(support::current_module(&cs, &name));
    let first_generation = cs
        .callable_generation_snapshot(&name, ModuleGeneration::Current)
        .expect("first generation is current")
        .generation;
    publish(&mut cs, "/new/factorial.beam");
    assert!(matches!(
        cs.source_path(&name),
        Some(LoadedFilename::Path(path)) if path.as_os_str() == "/new/factorial.beam"
    ));

    assert_eq!(
        support::rollback_fixture_module(&mut cs, &name),
        RollbackResult::RolledBack
    );

    assert_eq!(
        std::ptr::from_ref(support::current_module(&cs, &name)),
        first
    );
    assert_eq!(
        cs.callable_generation_snapshot(&name, ModuleGeneration::Current)
            .expect("restored generation is current")
            .generation,
        first_generation
    );
    assert!(matches!(
        cs.source_path(&name),
        Some(LoadedFilename::Path(path)) if path.as_os_str() == "/old/factorial.beam"
    ));
    assert!(!cs.has_old_code(&name));
}

#[test]
fn first_load_on_load_retry_lifecycle() {
    let mut cs = support::code_server();
    let name_str = "on_load_first_probe";
    let (dm, mut info) = make_versioned_module(name_str, 1);
    let name = support::atom(name_str);
    info.on_load = Some(erly_symbols::Mfa {
        module: name.clone(),
        function: support::atom("init"),
        arity: 0,
    });

    // Before staging: no retry handle.
    assert!(cs.first_load_on_load_retry(&name).is_none());

    // Stage candidate with on_load.
    let token = support::stage_module(&mut cs, dm, info, None).expect("candidate stages");

    // While pending and awaiting result on first load: retry handle is available and not ready.
    let retry = cs
        .first_load_on_load_retry(&name)
        .expect("retry available during first-load on_load");
    assert!(!retry.is_ready());

    // When candidate commits:
    support::commit_fixture_module(&mut cs, token).expect("publishes");
    assert!(retry.is_ready());
    // Once published as current: no longer returns first_load_on_load_retry.
    assert!(cs.first_load_on_load_retry(&name).is_none());
}

#[test]
fn first_load_on_load_retry_completes_on_failure() {
    let mut cs = support::code_server();
    let name_str = "on_load_fail_probe";
    let (dm, mut info) = make_versioned_module(name_str, 1);
    let name = support::atom(name_str);
    info.on_load = Some(erly_symbols::Mfa {
        module: name.clone(),
        function: support::atom("init"),
        arity: 0,
    });

    let _token = support::stage_module(&mut cs, dm, info, None).expect("candidate stages");

    let retry = cs
        .first_load_on_load_retry(&name)
        .expect("retry available during first-load on_load");
    assert!(!retry.is_ready());

    // When hook fails:
    cs.mark_pending_on_load_failed(&name)
        .expect("failure recorded");
    assert!(retry.is_ready());
    assert!(cs.first_load_on_load_retry(&name).is_none());
}
