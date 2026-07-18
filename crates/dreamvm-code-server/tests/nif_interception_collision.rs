//! Tier-0 NIF-package interception at load: collision recording + version-drift
//! detection, driven by a real OTP-compiled `.beam` (ADR 0008 -- no hand-built
//! module mock for the attribute extraction).
//!
//! `fixtures/nif_interception_drift_zstd.beam` is a SYNTHESIZED drift fixture: a
//! module whose name (`zstd`) collides with the shipped `zstd` interception,
//! compiled with an out-of-range `-vsn("0.0.1")` (source alongside as
//! `nif_interception_drift_zstd.erl`). It is not the real zstd module; it exists
//! only to prove that loading an intercepted module (a) records the collision
//! for introspection and (b) drives the version-drift path off the loaded
//! module's real lowered `vsn` attribute.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::CodeServer;
use dreamvm_code_server::nif_interception::{by_module, vsn_from_attributes};
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_loader::LoadedModuleInfo;
use erly_symbols::Atom;

/// Production-path atom lowerer over a real `AtomTable`.
struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

fn lower_bytes(
    bytes: &[u8],
    atom_table: &AtomTable,
    bif_table: &BifTable,
) -> (Arc<DreamModule>, LoadedModuleInfo) {
    let repr = dreamvm_loader::parse_beam(bytes).expect("fixture parses");
    let dm = lower(&repr, &TableLowerer(atom_table), bif_table).expect("fixture lowers");
    let info = repr.loaded_info();
    (Arc::new(dm), info)
}

/// Committing an intercepted module records the collision for introspection
/// and the loaded module's out-of-range `-vsn` is recognised as drift.
#[test]
fn intercepted_module_load_records_collision_and_detects_drift() {
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let mut cs = CodeServer::new();

    let bytes = include_bytes!("fixtures/nif_interception_drift_zstd.beam");
    let (dm, repr) = lower_bytes(bytes, &atom_table, &bif_table);
    assert_eq!(
        repr.name.as_str(),
        "zstd",
        "fixture module name must collide"
    );

    // The `zstd` interception exists and the loaded module's vsn is outside it.
    let entry = by_module("zstd").expect("zstd is an intercepted package");
    let loaded_vsn =
        vsn_from_attributes(dm.metadata.attributes.as_ref().map(|term| term.as_term()))
            .expect("fixture carries a -vsn");
    assert_eq!(
        loaded_vsn, "0.0.1",
        "extracted from the real lowered Attr chunk"
    );
    assert!(
        entry.verified_against.is_drift(&loaded_vsn),
        "0.0.1 is outside zstd's verified_against ({})",
        entry.verified_against.provenance
    );

    // Staging and aborting must not claim that native interception is active.
    assert!(
        cs.observed_nif_interceptions().is_empty(),
        "clean before load"
    );
    let token = cs
        .stage_module(Arc::clone(&dm), repr.clone(), None)
        .expect("intercepted candidate stages");
    assert!(
        cs.observed_nif_interceptions().is_empty(),
        "a non-callable candidate is not an observed interception"
    );
    cs.abort_staged_module(token)
        .expect("intercepted candidate aborts");
    assert!(
        cs.observed_nif_interceptions().is_empty(),
        "an aborted candidate is not an observed interception"
    );

    let token = cs
        .stage_module(dm, repr, None)
        .expect("intercepted candidate can be staged again");
    cs.commit_staged_module(token)
        .expect("intercepted candidate commits");
    assert!(
        cs.observed_nif_interceptions().contains("zstd"),
        "the interception must be recorded once the module commits"
    );
}

/// A non-intercepted module load records nothing -- the hook is inert off the
/// registered set.
#[test]
fn non_intercepted_module_load_records_no_collision() {
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let mut cs = CodeServer::new();

    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let (dm, repr) = lower_bytes(bytes, &atom_table, &bif_table);
    assert!(
        by_module(repr.name.as_str()).is_none(),
        "factorial is not intercepted"
    );

    cs.load_module(dm, repr);
    assert!(
        cs.observed_nif_interceptions().is_empty(),
        "a non-intercepted module must not be recorded"
    );
}
