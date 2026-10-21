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
use dreamvm_code_server::nif_interception::by_module;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_loader::LoadedModuleInfo;
use dreamvm_term::{SchedulerTermLease, TermDomainOwner, VmIdentityDomain, VmIdentityRuntimeOwner};

struct ActivationHarness {
    server: CodeServer,
    lease: SchedulerTermLease,
    _term_owner: TermDomainOwner,
    _runtime_owner: VmIdentityRuntimeOwner,
}

impl ActivationHarness {
    fn new() -> Self {
        let vm = VmIdentityDomain::new();
        let runtime_owner = VmIdentityRuntimeOwner::new(vm.clone());
        let (term_owner, lease) = runtime_owner
            .claim_term_domain_owner()
            .expect("one test VM claims one term domain");
        let server = CodeServer::new(vm, Arc::new(AtomTable::default()));
        Self {
            server,
            lease,
            _term_owner: term_owner,
            _runtime_owner: runtime_owner,
        }
    }
}

fn lower_bytes(bytes: &[u8], bif_table: &BifTable) -> (Arc<DreamModule>, LoadedModuleInfo) {
    let repr = dreamvm_loader::parse_beam(bytes).expect("fixture parses");
    let dm = lower(&repr, bif_table).expect("fixture lowers");
    let info = repr.loaded_info();
    (Arc::new(dm), info)
}

fn activate_and_stage(
    harness: &mut ActivationHarness,
    module: Arc<DreamModule>,
    info: LoadedModuleInfo,
) -> dreamvm_code_server::StagedModuleToken {
    let mut claim = harness
        .server
        .reserve_module_activation(module, info, None)
        .expect("module activation reserves");
    claim
        .prepare_activation(&harness.lease)
        .expect("portable images activate in the destination VM");
    harness
        .server
        .stage_activated(claim.into_prepared().expect("activation is complete"))
        .expect("the exact activated candidate stages")
}

/// Committing an intercepted module records the collision for introspection.
#[test]
fn intercepted_module_load_records_collision_and_detects_drift() {
    let bif_table = BifTable::new();
    let mut harness = ActivationHarness::new();

    let bytes = include_bytes!("fixtures/nif_interception_drift_zstd.beam");
    let (dm, repr) = lower_bytes(bytes, &bif_table);
    assert_eq!(
        repr.name.as_str(),
        "zstd",
        "fixture module name must collide"
    );

    // The `zstd` interception exists and its validated version differs from
    // the source fixture's declared version. Private unit evidence covers portable
    // Attr extraction itself without publishing a compatibility parser.
    let entry = by_module("zstd").expect("zstd is an intercepted package");
    assert!(
        entry.verified_against.is_drift("0.0.1"),
        "0.0.1 is outside zstd's verified_against ({})",
        entry.verified_against.provenance
    );

    // Staging and aborting must not claim that native interception is active.
    assert!(
        harness.server.observed_nif_interceptions().is_empty(),
        "clean before load"
    );
    let mut claim = harness
        .server
        .reserve_module_activation(Arc::clone(&dm), repr.clone(), None)
        .expect("intercepted candidate reserves");
    assert!(
        harness.server.observed_nif_interceptions().is_empty(),
        "an invisible reservation is not an observed interception"
    );
    harness
        .server
        .abort_module_activation(&mut claim)
        .expect("intercepted reservation aborts");
    drop(claim);
    assert!(
        harness.server.observed_nif_interceptions().is_empty(),
        "an aborted candidate is not an observed interception"
    );

    let token = activate_and_stage(&mut harness, dm, repr);
    commit_fixture_module(&mut harness.server, token).expect("intercepted candidate commits");
    assert!(
        harness.server.observed_nif_interceptions().contains("zstd"),
        "the interception must be recorded once the module commits"
    );
}

/// A non-intercepted module load records nothing -- the hook is inert off the
/// registered set.
#[test]
fn non_intercepted_module_load_records_no_collision() {
    let bif_table = BifTable::new();
    let mut harness = ActivationHarness::new();

    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let (dm, repr) = lower_bytes(bytes, &bif_table);
    assert!(
        by_module(repr.name.as_str()).is_none(),
        "factorial is not intercepted"
    );

    let token = activate_and_stage(&mut harness, dm, repr);
    commit_fixture_module(&mut harness.server, token).expect("non-intercepted candidate commits");
    assert!(
        harness.server.observed_nif_interceptions().is_empty(),
        "a non-intercepted module must not be recorded"
    );
}

fn commit_fixture_module(
    server: &mut dreamvm_code_server::CodeServer,
    token: dreamvm_code_server::StagedModuleToken,
) -> Result<dreamvm_code_server::LoadResult, dreamvm_code_server::PendingModuleError> {
    let permission =
        match server.try_code_permission(dreamvm_code_server::CodePermissionPurpose::Mutation) {
            dreamvm_code_server::CodePermissionAdmission::Acquired(permission) => permission,
            dreamvm_code_server::CodePermissionAdmission::Busy(_) => {
                panic!("isolated fixture mutation is uncontended")
            }
            dreamvm_code_server::CodePermissionAdmission::Closed => {
                panic!("fixture code server remains open")
            }
        };
    let result = server.commit_staged_module(&permission, &mut Some(token));
    permission
        .release()
        .unwrap_or_else(|_| panic!("fixture code permission cleanup must not panic"));
    match result {
        Ok(result) => Ok(result),
        Err(dreamvm_code_server::GenerationCommitError::Pending(error)) => Err(error),
        Err(error) => panic!("exact fixture publication permission failed: {error}"),
    }
}
