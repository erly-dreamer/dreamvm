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

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::{CodeServer, LoadResult};
use dreamvm_ir::{AtomLowerer, DreamModule, FunctionIr, Label, lower};
use dreamvm_loader::{BeamSourceIdentity, ModuleRepr, parse_beam};
use dreamvm_term::AtomIndex;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn make_atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid ascii atom")
}

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &Atom) -> AtomIndex {
        self.0.intern(atom.as_str()).expect("test atom table cap")
    }
}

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

fn lower_fixture(bytes: &[u8]) -> (Arc<DreamModule>, Arc<ModuleRepr>) {
    let repr = Arc::new(parse_beam(bytes).expect("fixture variant parses"));
    let atoms = AtomTable::default();
    let module = Arc::new(
        lower(&repr, &TableLowerer(&atoms), &BifTable::new()).expect("fixture variant lowers"),
    );
    (module, repr)
}

/// Build a minimal but distinguishable `DreamModule` + `ModuleRepr` pair.
///
/// `version` is used to give different arities to the stub function, making
/// the two modules distinguishable by `Arc` pointer identity as well as by
/// the `arity` field. Two calls with different `version` values produce
/// modules that are not pointer-equal.
fn make_versioned_module(name: &str, version: u32) -> (Arc<DreamModule>, Arc<ModuleRepr>) {
    let atom = make_atom(name);
    let at = AtomTable::default();
    let idx = at.intern(name).expect("intern");
    let dm = Arc::new(DreamModule::with_defaults(
        idx.clone(),
        vec![FunctionIr {
            name: idx,
            arity: version, // version distinguishes the two modules
            entry: Label(1),
        }],
        vec![],
        dreamvm_ir::LabelOffsets::new(),
    ));
    let repr = Arc::new(ModuleRepr {
        source_identity: dreamvm_loader::BeamSourceIdentity::Synthetic,
        name: atom,
        atoms: vec![],
        exports: vec![],
        imports: vec![],
        locals: vec![],
        functions: vec![],
        type_chunk_version: None,
        literals: vec![],
        line_table: None,
        attributes: None,
        compile_info: None,
        md5: [0u8; 16],
        records: vec![],
    });
    (dm, repr)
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
    let mut cs = CodeServer::new();

    // --- First load (v1) ---
    let (dm_v1, repr_v1) = make_versioned_module("hot_module", 1);
    let dm_v1_ptr = Arc::as_ptr(&dm_v1);
    let r1 = cs.load_module(dm_v1, repr_v1);
    assert_eq!(
        r1,
        LoadResult::Loaded,
        "first load must return LoadResult::Loaded"
    );

    // --- Second load (v2, different content) ---
    let (dm_v2, repr_v2) = make_versioned_module("hot_module", 2);
    let dm_v2_ptr = Arc::as_ptr(&dm_v2);
    let r2 = cs.load_module(dm_v2, repr_v2);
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
    let name_atom = make_atom("hot_module");
    let current = cs
        .lookup_current(&name_atom)
        .expect("hot_module must be registered as curr after second load");
    assert_eq!(
        Arc::as_ptr(&current),
        dm_v2_ptr,
        "lookup_current must return v2 (the new version), not v1 (the old version)"
    );

    // --- Invariant 3: old retains v1 ---
    let entry = cs
        .entry(&name_atom)
        .expect("hot_module entry must exist in registry");
    let old = entry
        .old
        .as_ref()
        .expect("old slot must hold v1 after upgrade (single-generation model)");
    assert_eq!(
        Arc::as_ptr(old),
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
fn raw_source_identity_moves_with_pending_current_and_old_generations() {
    let source = dreamvm_test_fixtures::fixture_bytes("factorial");
    let variant = with_ignored_chunk(source, *b"DvID", b"generation-two");
    let (first_module, first_repr) = lower_fixture(source);
    let (second_module, second_repr) = lower_fixture(&variant);

    assert_eq!(first_repr.md5, second_repr.md5);
    assert_ne!(first_repr.source_identity, second_repr.source_identity);
    assert!(matches!(
        first_repr.source_identity,
        BeamSourceIdentity::RawBeam(_)
    ));

    let name = first_repr.name.clone();
    let first_identity = first_repr.source_identity;
    let second_identity = second_repr.source_identity;
    let mut server = CodeServer::new();
    assert_eq!(
        server.load_module(first_module, first_repr),
        LoadResult::Loaded
    );

    let token = server
        .stage_module(second_module, second_repr, None)
        .expect("upgrade candidate stages");
    let pending = server
        .pending_module(&name)
        .expect("candidate remains pending");
    assert_eq!(pending.repr().source_identity, second_identity);
    assert_eq!(pending.module().metadata.source_identity, second_identity);
    assert_eq!(
        server
            .lookup_current(&name)
            .expect("first generation remains current")
            .metadata
            .source_identity,
        first_identity
    );

    assert_eq!(server.commit_staged_module(token), Ok(LoadResult::Upgraded));
    let entry = server
        .entry(&name)
        .expect("committed generations remain paired");
    assert_eq!(
        entry.repr.as_ref().unwrap().source_identity,
        second_identity
    );
    assert_eq!(
        entry.curr.as_ref().unwrap().metadata.source_identity,
        second_identity
    );
    assert_eq!(
        entry.repr_old.as_ref().unwrap().source_identity,
        first_identity
    );
    assert_eq!(
        entry.old.as_ref().unwrap().metadata.source_identity,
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
    let mut cs = CodeServer::new();

    for v in 1..=2 {
        let (dm, repr) = make_versioned_module("hot_module", v);
        cs.load_module(dm, repr);
    }

    // third load: both slots occupied
    let (dm_v3, repr_v3) = make_versioned_module("hot_module", 3);
    let r3 = cs.load_module(dm_v3, repr_v3);
    assert_eq!(
        r3,
        LoadResult::NotPurged,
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
    let mut cs = CodeServer::new();

    let (dm_a, repr_a) = make_versioned_module("module_alpha", 1);
    let (dm_b, repr_b) = make_versioned_module("module_beta", 1);
    cs.load_module(dm_a, repr_a);
    cs.load_module(dm_b, repr_b);

    assert_eq!(
        cs.len(),
        2,
        "two distinct module names must occupy two separate registry entries"
    );

    assert!(
        cs.lookup_current(&make_atom("module_alpha")).is_some(),
        "module_alpha must be present"
    );
    assert!(
        cs.lookup_current(&make_atom("module_beta")).is_some(),
        "module_beta must be present"
    );
}
