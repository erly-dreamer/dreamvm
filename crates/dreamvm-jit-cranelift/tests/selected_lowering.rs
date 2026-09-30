//! Real BEAM object lowering remains available without generated execution.

#![cfg(feature = "term-heap-kernel-migration")]

use std::collections::{BTreeMap, BTreeSet};

use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::lower;
use dreamvm_jit_cranelift::{
    emit_static_module_artifact, static_artifact_key, static_bif_abi_fingerprint,
};
use dreamvm_loader::parse_beam;
use dreamvm_native_code::{NativeFunctionIdentity, NativeFunctionRole, RuntimeIdentity};

#[test]
fn arith_add_lowers_without_a_generated_execution_entry() {
    let bif_table = BifTable::new();
    let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes("arith"))
        .expect("pinned arith BEAM fixture parses");
    let module = lower(&repr, &bif_table).expect("arith BEAM fixture lowers");
    let add = module
        .functions
        .iter()
        .find(|function| {
            function.arity == 2
                && module
                    .atom(function.name)
                    .is_some_and(|name| name.as_str() == "add")
        })
        .expect("real fixture exports add/2");
    let key = static_artifact_key(
        module.metadata.source_identity,
        RuntimeIdentity {
            otp_release: "fixture".to_owned(),
            runtime_profile: "object-inspection".to_owned(),
            runtime_archives: BTreeMap::new(),
            features: BTreeSet::new(),
            capabilities: BTreeSet::new(),
            helper_abi: dreamvm_native_code::helper_abi_fingerprint(),
            bif_abi: static_bif_abi_fingerprint(&bif_table)
                .expect("fixture BIF inventory is dense"),
        },
    )
    .expect("real fixture admits an artifact key");
    let artifact = emit_static_module_artifact(&module, &key, &bif_table)
        .expect("real fixture emits a closed object")
        .expect("arith has supported definitions");
    assert!(artifact.manifest().definitions().iter().any(|definition| {
        definition.identity() == NativeFunctionIdentity::new(add.entry.0, NativeFunctionRole::Entry)
    }));
    artifact
        .manifest()
        .validate_object(artifact.object())
        .expect("object agrees with its manifest");
}
