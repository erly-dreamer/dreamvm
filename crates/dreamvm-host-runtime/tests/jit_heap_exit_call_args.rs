//! Recursive calls preserve the original argument across resident construction
//! and collection, in the interpreter and with the tiered Cranelift backend
//! enabled.

#![cfg(all(feature = "beam-std", feature = "jit"))]

use dreamvm_host_runtime::core_vm::{CodePath, CoreJitBackend, VmIsolate};
use dreamvm_test_toolchain::OtpInstallation;
#[path = "support/selected_value.rs"]
mod selected_value;

/// Runs the cluster through a shared Cranelift engine, as the product's JIT does.
struct TestJitBackend {
    engine: dreamvm_core_jit::SharedJitEngine,
}

impl CoreJitBackend for TestJitBackend {
    fn run_cluster_until_quiescent(
        &mut self,
        cluster: &mut dreamvm_core_exec::SimCluster,
        reduction_budget: u32,
        max_turns: usize,
    ) -> Result<usize, String> {
        self.engine
            .run_sim_cluster_tiered_until_quiescent(cluster, reduction_budget, max_turns)
            .map_err(|e| e.to_string())
    }

    fn park_cluster_until_halt_or_stop(
        &mut self,
        cluster: &mut dreamvm_core_exec::SimCluster,
        reduction_budget: u32,
        stop_flag: &core::sync::atomic::AtomicBool,
    ) -> Result<Option<i32>, String> {
        Ok(self
            .engine
            .park_sim_cluster_until_halt_or_stop(cluster, reduction_budget, stop_flag))
    }

    fn multi_pool_beam_factory(
        &self,
        reduction_budget: u32,
    ) -> Option<dreamvm_core_exec::cluster::CustomBeamFactory> {
        Some(self.engine.custom_beam_factory(reduction_budget))
    }
}

/// Checks `len`-element passes, through the JIT when `jit` is set.
fn check(len: i64, jit: bool) {
    let mut vm = VmIsolate::new();
    let otp = OtpInstallation::discover().expect("pinned OTP must be installed");
    vm.configure_code_path(CodePath::from_dirs(
        otp.ebin_dirs().expect("pinned OTP code path"),
    ));
    let engine = jit.then(|| {
        let engine = dreamvm_core_jit::SharedJitEngine::new(false).expect("JIT engine");
        vm.set_jit_backend(Some(Box::new(TestJitBackend {
            engine: engine.clone(),
        })));
        engine
    });
    vm.load_bytes(
        dreamvm_test_support::fixtures::fixture_bytes("jit_heap_exit_call_args"),
        "jit_heap_exit_call_args",
    )
    .expect("jit_heap_exit_call_args.beam must load");

    // The lengths retain the original deep recursive construction shapes.
    // Their large passes build many tuples and cons cells beyond the ordinary
    // 233-word initial heap. Repeating a full pass makes its predecessor's
    // result collectible while calls still preserve their original arguments.
    // A second scheduled call also reuses the same loaded module literal owner
    // after the first process and its result roots have retired.
    for _ in 0..2 {
        let result =
            selected_value::run_i64(&mut vm, "jit_heap_exit_call_args", "check", &[2, len])
                .expect("check/2 must not fail");
        assert_eq!(
            selected_value::atom(&result),
            Some("ok"),
            "every element must remain exactly single-wrapped across recursive calls and collection"
        );
    }
    if let Some(engine) = engine {
        // Compilation evidence, not proof the hot builder itself ran as
        // compiled code: the count covers every module the tiered backend
        // compiled once its queue settles, OTP preloads included.
        assert!(
            engine.compiled_module_count() > 0,
            "the tiered backend must have compiled at least one module"
        );
    }
}

#[test]
fn recursive_heap_checks_preserve_call_arguments() {
    for jit in [false, true] {
        check(1023, jit);
    }
}

#[test]
fn recursive_heap_checks_preserve_call_arguments_at_varied_lengths() {
    // Retain the original short and deep list shapes at cons and tuple sites.
    for jit in [false, true] {
        for len in [3, 17, 255, 4097] {
            check(len, jit);
        }
    }
}
