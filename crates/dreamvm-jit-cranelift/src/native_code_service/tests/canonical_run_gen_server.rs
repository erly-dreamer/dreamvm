//! Original request workload and semantic debit control for canonical execution.

use super::*;
use crate::execution_word_lowering::canonical_run_invocation::observation;
use dreamvm_sched::{RunResult, SchedulerExitReason};
use erly_etf::Term;

fn plan_fingerprint(module: &DreamModule, name: &str, arity: u32) -> [u8; 32] {
    let function = module
        .functions
        .iter()
        .find(|function| {
            function.arity == arity
                && module
                    .atom(function.name)
                    .is_some_and(|atom| atom.as_str() == name)
        })
        .expect("original workload function");
    *dreamvm_native_statepoint::prepare_transaction_plan(module, function)
        .expect("original source plan")
        .fingerprint()
}

#[derive(Debug)]
struct WorkloadResult {
    value: Term,
    reductions: u64,
    gc_invoices: Vec<dreamvm_gc::GcObservationSnapshot>,
    collections: u64,
}

impl WorkloadResult {
    fn semantic_reductions(&self) -> u64 {
        let mut passes = 0;
        let mut reductions = 0;
        for invoice in &self.gc_invoices {
            let completed = invoice.minor_passes + invoice.major_full_sweep_passes;
            assert_eq!(completed, 1, "one collector invoice per slot: {invoice:?}");
            assert_eq!(invoice.hibernate_requests, 0, "{invoice:?}");
            assert!(invoice.ordinary_reductions > 0, "{invoice:?}");
            passes += completed;
            reductions += invoice.ordinary_reductions;
        }
        assert_eq!(passes, self.collections, "all collector invoices: {self:?}");
        self.reductions
            .checked_sub(reductions)
            .expect("collector debit belongs to total")
    }
}

#[test]
fn original_gen_server_executes_native_request_and_preserves_semantic_debits() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let mut paths = otp.ebin_dirs().expect("pinned OTP ebin directories");
    let fixture = dreamvm_test_fixtures::fixture_path("ring");
    let fixture_dir = fixture.parent().expect("fixture directory");
    paths.insert(0, fixture_dir.to_owned());
    let oracle = std::process::Command::new("timeout")
        .arg("30s")
        .arg(otp.root().join("bin/erl"))
        .args(["+S", "1:1", "-noshell", "-pz"])
        .arg(fixture_dir)
        .args([
            "-eval",
            "io:format(\"~w\", [ping_pong_bench:run(300000)]), halt().",
        ])
        .output()
        .expect("pinned OTP oracle starts");
    assert!(
        oracle.status.success(),
        "OTP oracle failed: {}",
        String::from_utf8_lossy(&oracle.stderr)
    );
    assert_eq!(oracle.stdout, b"300000");

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("runtime");
    let _entered = runtime.enter();
    let bifs = dreamvm::build_bif_table();
    let load_otp = |name: &str| {
        let path = paths
            .iter()
            .map(|dir| dir.join(format!("{name}.beam")))
            .find(|path| path.is_file())
            .expect("pinned OTP module");
        let bytes = std::fs::read(path).expect("OTP module bytes");
        let beam = parse_beam(&bytes).expect("OTP module parses");
        lower(&beam, &bifs).expect("OTP module lowers")
    };
    let gen_module = load_otp("gen");
    let server = load_otp("gen_server");
    let counter = lowered_fixture_module("g1_counter", &bifs);
    let client_plan = plan_fingerprint(&gen_module, "do_call", 4);
    let reply_plan = plan_fingerprint(&gen_module, "reply", 2);
    let server_plans = [
        plan_fingerprint(&server, "loop", 4),
        plan_fingerprint(&server, "loop", 5),
    ];
    let callback_plan = plan_fingerprint(&counter, "handle_call", 3);
    let identity = RuntimeIdentity {
        otp_release: dreamvm_interp::pinned_otp_version().to_owned(),
        runtime_profile: "minimal".to_owned(),
        runtime_archives: BTreeMap::new(),
        features: BTreeSet::new(),
        capabilities: BTreeSet::new(),
        helper_abi: dreamvm_native_code::helper_abi_fingerprint(),
        bif_abi: Fingerprint::new(*bifs.abi_fingerprint().expect("BIF ABI").as_bytes()),
    };
    let run_workload = |native: bool| {
        let mut vm = dreamvm::Vm::new();
        vm.configure_code_path(dreamvm_code_server::CodePath::from_dirs(paths.clone()));
        if native {
            let input = VmNativeTextPlanExpectation::new(identity.clone(), BTreeSet::new())
                .bind_runtime(
                    dreamvm_interp::pinned_otp_version(),
                    "minimal",
                    BTreeMap::new(),
                );
            vm.configure_native_code_service(
                input,
                execution_word_invocation::selected_native_code_service_factory(),
            );
        }
        let mut scheduler = vm.build_persistent_scheduler().expect("real scheduler");
        let driver = scheduler
            .activate_portable_module(lowered_fixture_module("ping_pong_bench", &bifs))
            .expect("driver module");
        let run = scheduler.atom_table().intern("run").expect("run atom");
        let entry = scheduler
            .prepare_selected_direct_entry(run, &[Term::Integer(300000)])
            .expect("entry");
        let pid = scheduler
            .try_spawn_activated_boot_driver(driver, entry)
            .expect("driver");
        let reductions_before = scheduler.vm_registries().runtime_metrics.reductions_total();
        let collections_before = scheduler.vm_registries().gc_accounting.totals().0;
        dreamvm_gc::reset_gc_observation();
        let mut gc_invoices = Vec::new();
        let value = (0..10_000_000)
            .find_map(|_| {
                let result = scheduler.run_one();
                let invoice = dreamvm_gc::take_gc_observation();
                if invoice.minor_passes + invoice.major_full_sweep_passes != 0 {
                    gc_invoices.push(invoice);
                }
                match result {
                    RunResult::Exited(owner, SchedulerExitReason::Normal, value)
                        if owner == pid =>
                    {
                        Some(dreamvm_etf::owned_to_etf(value).expect("result"))
                    }
                    RunResult::Exception(owner, error) => panic!("{owner:?}: {error:?}"),
                    RunResult::Drained => {
                        std::thread::yield_now();
                        None
                    }
                    _ => None,
                }
            })
            .expect("original workload completes");
        WorkloadResult {
            value,
            reductions: scheduler.vm_registries().runtime_metrics.reductions_total()
                - reductions_before,
            gc_invoices,
            collections: scheduler.vm_registries().gc_accounting.totals().0 - collections_before,
        }
    };
    let ordinary = run_workload(false);
    observation::begin_gen_server(client_plan, reply_plan, server_plans, callback_plan);
    let native = run_workload(true);
    assert_eq!(ordinary.value, Term::Integer(300000));
    assert_eq!(
        native.value, ordinary.value,
        "complete original workload result"
    );
    assert_eq!(
        native.semantic_reductions(),
        ordinary.semantic_reductions(),
        "original semantic debits: native={native:?}, ordinary={ordinary:?}"
    );
    let counts = observation::snapshot();
    assert!(
        counts.gen_client_steps > 0,
        "client performs native work: {counts:?}"
    );
    assert!(
        counts.gen_server_steps > 0,
        "server performs native work: {counts:?}"
    );
    assert!(
        counts.gen_callback_steps > 0 && counts.gen_callback_scalar_publications > 0,
        "callback publishes native arithmetic: {counts:?}"
    );
    assert!(
        counts.gen_reply_steps > 0,
        "reply performs native work: {counts:?}"
    );
}
