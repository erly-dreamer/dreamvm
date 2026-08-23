//! The `erts_internal:purge_module/2` two-phase contract over the real
//! two-version code-server state, driven by genuine OTP-compiled `.beam`
//! bytes (ADR 0008 -- no hand-built module mock).
//!
//! `erts_internal:purge_module(Mod, Op)`'s dispatch arm
//! (`dreamvm-interp::dispatch::runtime_erts_internal`) keys every op off the
//! code server's old-generation state -- exactly C BEAM's
//! `modp->old.code_hdr` check (`beam_bif_load.c::erts_internal_purge_module_2`):
//!
//! - `prepare` / `prepare_on_load` -> `CodeServer::has_old_code` (true iff an
//!   old generation exists to purge).
//! - `complete` -> `CodeServer::remove_old` (free it), then report whether
//!   there was one. After this, `check_old_code/1` (`has_old_code`) is false.
//! - `abort` -> leave the old generation in place; report `false`.
//!
//! This test exercises those primitives end-to-end against a real loaded
//! module so the two-version flow is proven against actual bytecode:
//!
//!   load v1 -> load v2 (v1 demoted to old) -> old generation exists ->
//!   prepare-equivalent reports `true` -> complete-equivalent removes it ->
//!   check_old_code reports `false`.
//!
//! The BIF arm's Op->action mapping (and its badarg boundary) is unit-tested
//! beside the arm in `runtime_erts_internal.rs`; here we prove the load-bearing
//! half -- that the code-server primitives the arm calls implement the real
//! two-version transition over a genuine `.beam`.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::{CodeServer, LoadResult, PrepareCallablePurge};
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_loader::LoadedModuleInfo;
use erly_symbols::Atom;

fn complete_old(server: &mut CodeServer, module: &Atom) {
    let PrepareCallablePurge::Prepared(token) = server.prepare_old_callable_purge(module) else {
        panic!("the test module must have one old generation to purge");
    };
    server
        .complete_old_callable_purge(token)
        .expect("the exact prepared purge completes");
}

/// Production-path atom lowerer over a real `AtomTable`.
struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

/// Parse + lower a committed real-`.beam` fixture into an executable and its
/// durable loaded metadata. `factorial` is the v0.1
/// success-criterion fixture: real OTP-compiled bytes that lower cleanly.
fn load_factorial(
    atom_table: &AtomTable,
    bif_table: &BifTable,
) -> (Arc<DreamModule>, LoadedModuleInfo) {
    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let repr = dreamvm_loader::parse_beam(bytes).expect("factorial fixture parses");
    let dm = lower(&repr, &TableLowerer(atom_table), bif_table).expect("factorial lowers");
    let info = repr.loaded_info();
    (Arc::new(dm), info)
}

#[test]
fn purge_module_prepare_complete_removes_old_generation_of_real_beam() {
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();

    let mut cs = CodeServer::new();

    // Load v1 of a real module: becomes the current generation.
    let (dm1, repr1) = load_factorial(&atom_table, &bif_table);
    let module = repr1.name.clone();
    assert_eq!(cs.load_module(dm1, repr1), LoadResult::Loaded);

    // No old generation yet: `prepare` would report `false` ("nothing to
    // purge"). This is C BEAM's `modp->old.code_hdr == NULL` branch.
    assert!(
        !cs.has_old_code(&module),
        "a freshly-loaded module has no old generation; prepare must report false"
    );

    // Load v2 (real bytes again): v1 is demoted to the old generation.
    let (dm2, repr2) = load_factorial(&atom_table, &bif_table);
    assert_eq!(cs.load_module(dm2, repr2), LoadResult::Upgraded);

    // Now there IS an old generation: `prepare`/`prepare_on_load` must report
    // `true` -- the value the BIF arm returns from `has_old_code`.
    assert!(
        cs.has_old_code(&module),
        "after an upgrade the old generation exists; prepare must report true"
    );

    // `complete`: free the old generation. The arm reports `true` because
    // there WAS an old generation to remove.
    let had_old = cs.has_old_code(&module);
    assert!(
        had_old,
        "complete is only called after prepare returned true"
    );
    complete_old(&mut cs, &module);

    // Post-condition: `check_old_code/1` (`has_old_code`) reports `false` --
    // the old generation is gone, the current generation is untouched.
    assert!(
        !cs.has_old_code(&module),
        "complete must remove the old generation; check_old_code is now false"
    );
    assert!(
        cs.is_loaded(&module),
        "complete must not touch the current generation"
    );
}

#[test]
fn purge_module_complete_on_clean_module_reports_no_old_generation() {
    // The C BIF returns `am_false` from `complete` when `modp->old.code_hdr`
    // is NULL. DREAM's arm reports `false` because `has_old_code` is false and
    // `remove_old` is a no-op.
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let mut cs = CodeServer::new();

    let (dm1, repr1) = load_factorial(&atom_table, &bif_table);
    let module = repr1.name.clone();
    cs.load_module(dm1, repr1);

    assert!(matches!(
        cs.prepare_old_callable_purge(&module),
        PrepareCallablePurge::NoOldGeneration,
    ));
    assert!(cs.is_loaded(&module), "the current generation survives");
}

#[test]
fn purge_module_abort_leaves_old_generation_in_place() {
    // The C `abort` arm returns `am_false` and does NOT drop the old code.
    // DREAM's arm mirrors this: `abort` is a no-op against the code server, so
    // the old generation remains until a later `complete` (or the interpreter
    // orchestrator's hard purge) removes it.
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let mut cs = CodeServer::new();

    let (dm1, repr1) = load_factorial(&atom_table, &bif_table);
    let module = repr1.name.clone();
    cs.load_module(dm1, repr1);
    let (dm2, repr2) = load_factorial(&atom_table, &bif_table);
    cs.load_module(dm2, repr2);
    assert!(
        cs.has_old_code(&module),
        "upgrade created an old generation"
    );

    let PrepareCallablePurge::Prepared(token) = cs.prepare_old_callable_purge(&module) else {
        panic!("the old generation must enter the prepared state");
    };
    cs.abort_old_callable_purge(token)
        .expect("the exact prepared purge aborts");

    assert!(
        cs.has_old_code(&module),
        "abort must leave the old generation in place (the C BIF does not drop it)"
    );
}
