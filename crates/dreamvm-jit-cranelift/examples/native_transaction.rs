//! Complete request/reply consumer using the ordinary runtime factory.
//!
//! Run with `native` or `interpreter`, then the transaction count. The native
//! composition needs the direct owning-crate `scoped-term-control-jit` feature.
//! Preparation and warmup precede the reported interval. Whole-process counters
//! additionally include startup, module loading, warmup and shutdown.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Instant;

use dreamvm_native_code::{Fingerprint, RuntimeIdentity, VmNativeTextPlanExpectation};
use erly_etf::Term;
use linked_rustler_consumer as _;

fn main() {
    let mut args = std::env::args().skip(1);
    let native = match args.next().as_deref() {
        Some("native") => true,
        Some("interpreter") => false,
        _ => panic!("usage: native_transaction native|interpreter COUNT"),
    };
    let count: i32 = args.next().expect("transaction count").parse().unwrap();
    assert!(count > 0);
    assert!(args.next().is_none());
    assert!(!native || cfg!(feature = "scoped-term-control-jit"));
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let bifs = dreamvm::build_bif_table();
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
        "native_gen_server_transaction",
    ))
    .unwrap();
    let module = Arc::new(dreamvm_ir::lower(&repr, &bifs).unwrap());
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
            dreamvm_jit_cranelift::runtime_native_code_service_factory(),
        );
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let _entered = runtime.enter();
    let mut scheduler = vm.build_persistent_scheduler().unwrap();
    let activated = scheduler.activate_portable_module(module).unwrap();
    let payload = Term::Tuple(vec![
        Term::List {
            elements: (0..4096)
                .map(|value| match u8::try_from(value) {
                    Ok(byte) => Term::SmallInteger(byte),
                    Err(_) => Term::Integer(value),
                })
                .collect(),
            tail: Box::new(Term::Nil),
        },
        Term::Binary(vec![0x5a; 192]),
    ]);
    let warm = scheduler.atom_table().intern("load_and_repeat").unwrap();
    let invocation = scheduler
        .prepare_selected_direct_entry(
            warm,
            &[
                Term::Binary(
                    include_bytes!(
                        "../../dreamvm-test-fixtures/fixtures/linked_rustler_probe.beam"
                    )
                    .to_vec(),
                ),
                payload.clone(),
                Term::SmallInteger(32),
            ],
        )
        .unwrap();
    let pid = scheduler
        .try_spawn_activated_boot_driver(activated.clone(), invocation)
        .unwrap();
    assert_eq!(
        dreamvm_etf::owned_to_etf(scheduler.run_entry(&pid).unwrap()).unwrap(),
        Term::SmallInteger(32)
    );
    let repeat = scheduler.atom_table().intern("repeat").unwrap();
    let invocation = scheduler
        .prepare_selected_direct_entry(repeat, &[payload, Term::Integer(count)])
        .unwrap();
    let pid = scheduler
        .try_spawn_activated_boot_driver(activated, invocation)
        .unwrap();
    let started = Instant::now();
    let result = scheduler.run_entry(&pid).unwrap();
    let elapsed = started.elapsed();
    let expected = match u8::try_from(count) {
        Ok(byte) => Term::SmallInteger(byte),
        Err(_) => Term::Integer(count),
    };
    assert_eq!(dreamvm_etf::owned_to_etf(result).unwrap(), expected);
    println!(
        "transactions={count} native={native} elapsed_ns={}",
        elapsed.as_nanos()
    );
}
