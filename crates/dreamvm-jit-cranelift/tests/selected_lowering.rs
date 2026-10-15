//! Real BEAM object lowering and selected execution retain their actual consumers.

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

// Full facade linkage owns a different BIF inventory from the object-only
// unit-test executable. Keep this actual runtime consumer in its own target.
#[cfg(all(
    feature = "execution-word-jit",
    target_arch = "x86_64",
    target_os = "linux",
    not(miri)
))]
#[test]
fn original_gen_server_client_matches_interpreter_with_selected_service() {
    use dreamvm_native_code::{Fingerprint, VmNativeTextPlanExpectation};
    use std::sync::Arc;
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let bifs = dreamvm::build_bif_table();
    let load = |name| {
        Arc::new(
            lower(
                &parse_beam(dreamvm_test_fixtures::fixture_bytes(name)).unwrap(),
                &bifs,
            )
            .unwrap(),
        )
    };
    for native in [false, true] {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let _entered = runtime.enter();
        let mut vm = dreamvm::Vm::new();
        vm.configure_code_path(dreamvm_code_server::CodePath::from_dirs(
            otp.ebin_dirs().unwrap(),
        ));
        if native {
            let identity = RuntimeIdentity {
                otp_release: dreamvm_interp::pinned_otp_version().to_owned(),
                runtime_profile: "minimal".to_owned(),
                runtime_archives: BTreeMap::new(),
                features: BTreeSet::new(),
                capabilities: BTreeSet::new(),
                helper_abi: dreamvm_native_code::helper_abi_fingerprint(),
                bif_abi: Fingerprint::new(*bifs.abi_fingerprint().unwrap().as_bytes()),
            };
            vm.configure_native_code_service(
                VmNativeTextPlanExpectation::new(identity, BTreeSet::new()).bind_runtime(
                    dreamvm_interp::pinned_otp_version(),
                    "minimal",
                    BTreeMap::new(),
                ),
                dreamvm_jit_cranelift::selected_native_code_service_factory(),
            );
        }
        let mut scheduler = vm.build_persistent_scheduler().unwrap();
        scheduler
            .activate_portable_module(load("g1_counter"))
            .unwrap();
        let module = scheduler
            .activate_portable_module(load("ping_pong_bench"))
            .unwrap();
        let entry = scheduler
            .prepare_selected_direct_entry(
                scheduler.atom_table().intern("run").unwrap(),
                &[erly_etf::Term::Integer(5000)],
            )
            .unwrap();
        let pid = scheduler
            .try_spawn_activated_boot_driver(module, entry)
            .unwrap();
        let result = scheduler
            .run_entry(&pid)
            .expect("complete original gen_server client");
        assert_eq!(
            dreamvm_etf::owned_to_etf(result).unwrap(),
            erly_etf::Term::Integer(5000)
        );
    }
}
