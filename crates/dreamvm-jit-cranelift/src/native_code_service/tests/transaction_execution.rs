//! Real transaction control under the direct scoped backend feature.

use super::*;
use dreamvm_sched::{
    RunResult, SchedulerExitReason, SelectedNativeServiceBackendFactory,
    SelectedNativeServiceConstruction, SelectedNativeServiceFactory,
};
use erly_etf::Term;

struct ObservedFactory;
impl SelectedNativeServiceBackendFactory for ObservedFactory {
    fn build(&self, plan: VmNativeTextPlan) -> SelectedNativeServiceConstruction {
        execution_word_invocation::build_selected(plan).0
    }
}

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
        .expect("real transaction function");
    *dreamvm_native_statepoint::prepare_transaction_plan(module, function)
        .expect("original transaction source plan")
        .fingerprint()
}

#[test]
fn real_gen_server_transaction_enters_client_server_and_callback() {
    use crate::execution_word_lowering::term_invocation::transaction_observation;
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let mut paths = otp.ebin_dirs().expect("pinned OTP ebin directories");
    let fixture = dreamvm_test_fixtures::fixture_path("ring");
    paths.insert(0, fixture.parent().expect("fixture directory").to_owned());
    let oracle = std::process::Command::new("timeout")
        .arg("30s")
        .arg(otp.root().join("bin/erl"))
        .args(["+S", "1:1", "-noshell", "-pz"])
        .arg(fixture.parent().expect("fixture directory"))
        .args([
            "-eval",
            "io:format(\"~p\", [ping_pong_bench:run(1024)]), halt().",
        ])
        .output()
        .expect("pinned OTP oracle starts");
    assert!(
        oracle.status.success(),
        "OTP oracle failed: {}",
        String::from_utf8_lossy(&oracle.stderr)
    );
    assert_eq!(
        oracle.stdout, b"1024",
        "pinned OTP original workload output"
    );

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let _entered = runtime.enter();
    let bifs = dreamvm::build_bif_table();
    let counter = lowered_fixture_module("g1_counter", &bifs);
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
    let client_plan = plan_fingerprint(&gen_module, "do_call", 4);
    let reply_plan = plan_fingerprint(&gen_module, "reply", 2);
    dreamvm_interp::observe_transaction_reference(reply_plan);
    let server_plans = [
        plan_fingerprint(&server, "loop", 4),
        plan_fingerprint(&server, "loop", 5),
    ];
    let callback_plan = plan_fingerprint(&counter, "handle_call", 3);
    let call_function = server
        .functions
        .iter()
        .find(|function| {
            function.arity == 2
                && server
                    .atom(function.name)
                    .is_some_and(|name| name.as_str() == "call")
        })
        .expect("real gen_server:call/2");
    let call_plan = dreamvm_native_statepoint::prepare_transaction_plan(&server, call_function)
        .expect("call source plan");
    dreamvm_interp::observe_transaction_return_catch(*call_plan.fingerprint());
    let identity = RuntimeIdentity {
        otp_release: dreamvm_interp::pinned_otp_version().to_owned(),
        runtime_profile: "minimal".to_owned(),
        runtime_archives: BTreeMap::new(),
        features: BTreeSet::new(),
        capabilities: BTreeSet::new(),
        helper_abi: dreamvm_native_code::helper_abi_fingerprint(),
        bif_abi: Fingerprint::new(*bifs.abi_fingerprint().unwrap().as_bytes()),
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
                SelectedNativeServiceFactory::new(ObservedFactory),
            );
        }
        let mut scheduler = vm.build_persistent_scheduler().expect("real scheduler");
        let driver = scheduler
            .activate_portable_module(lowered_fixture_module("ping_pong_bench", &bifs))
            .unwrap();
        let run = scheduler.atom_table().intern("run").unwrap();
        let entry = scheduler
            .prepare_selected_direct_entry(run, &[Term::Integer(1024)])
            .unwrap();
        let pid = scheduler
            .try_spawn_activated_boot_driver(driver, entry)
            .unwrap();
        for _ in 0..1_000_000 {
            match scheduler.run_one() {
                RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == pid => {
                    return dreamvm_etf::owned_to_etf(value).unwrap();
                }
                RunResult::Exception(owner, error) => panic!("{owner:?}: {error:?}"),
                RunResult::Drained => std::thread::yield_now(),
                _ => {}
            }
        }
        panic!("original request workload did not complete (native={native})")
    };
    if dreamvm_interp::TRANSACTION_ADVANCES_ADJACENT_PROJECTIONS {
        let function = server
            .functions
            .iter()
            .find(|function| {
                function.arity == 6
                    && server
                        .atom(function.name)
                        .is_some_and(|name| name.as_str() == "decode_msg")
            })
            .expect("real decode_msg/6");
        let plan = dreamvm_native_statepoint::prepare_transaction_plan(&server, function)
            .expect("decode source plan");
        let (start, terminal) = plan
            .sites()
            .iter()
            .enumerate()
            .find_map(|(ordinal, site)| {
                let terminal = plan.adjacent_tuple_projection_terminal(ordinal as u32)?;
                (terminal - ordinal as u32 == 3).then_some((
                    site.source,
                    plan.sites()[terminal as usize].source.offset.index(),
                ))
            })
            .expect("real three-field decode projection");
        dreamvm_interp::observe_adjacent_projection(start, terminal);
    }
    let interpreted = run_workload(false);
    transaction_observation::clear();
    let callback_function = counter
        .functions
        .iter()
        .find(|function| {
            function.arity == 3
                && counter
                    .atom(function.name)
                    .is_some_and(|name| name.as_str() == "handle_call")
        })
        .expect("real callback");
    let callback_source =
        dreamvm_native_statepoint::prepare_transaction_plan(&counter, callback_function)
            .expect("callback source plan");
    let callback_binding = callback_source
        .execution()
        .bind(&counter)
        .expect("callback binding");
    let fused_source = callback_source
        .sites()
        .iter()
        .enumerate()
        .find_map(|(ordinal, _)| {
            let interval = callback_source.scalar_interval(&callback_binding, ordinal as u32)?;
            let frontier = interval.successors().1;
            let site = callback_source.sites().get(frontier as usize)?;
            matches!(
                site.kind,
                dreamvm_native_statepoint::TransactionSiteKind::Frontier(_)
            )
            .then_some(site.source)
        })
        .expect("callback scalar interval reaches a real frontier");
    dreamvm_interp::observe_fused_scalar_frontier(fused_source);
    let refusal_source = callback_source
        .sites()
        .iter()
        .enumerate()
        .find_map(|(ordinal, site)| {
            if site.kind
                != dreamvm_native_statepoint::TransactionSiteKind::Frontier(
                    dreamvm_native_statepoint::TransactionFrontier::PutTuple,
                )
            {
                return None;
            }
            callback_source.successors(ordinal as u32).find_map(|edge| {
                let target = edge.ordinal?;
                let source = callback_source.sites().get(target as usize)?.source;
                (callback_source.source_entry(source) == Some(target)).then_some(source)
            })
        })
        .expect("callback tuple has a qualified original successor");
    dreamvm_interp::refuse_transaction_successor_once(refusal_source);
    let actual = run_workload(true);
    assert_eq!(
        actual, interpreted,
        "native and interpreter transaction outputs agree"
    );
    assert!(
        matches!(actual, Term::Integer(1024)),
        "original request workload output: {actual:?}"
    );
    if dreamvm_interp::TRANSACTION_ADVANCES_ADJACENT_PROJECTIONS {
        let (ordinary_fields, native_fields, terminals, stops, handoffs) =
            dreamvm_interp::adjacent_projection_counts();
        assert!(
            ordinary_fields >= 3
                && native_fields >= 3
                && terminals > 0
                && stops == 1
                && handoffs == 1,
            "original decode projection must complete in both consumers and preserve a stopped prefix: {:?}",
            (ordinary_fields, native_fields, terminals, stops, handoffs)
        );
    }
    assert!(
        dreamvm_interp::transaction_successor_was_refused(),
        "the completed callback tuple handed off at its exact refused successor"
    );
    assert!(
        dreamvm_interp::fused_scalar_qualifications() > 0,
        "the different original frontier is qualified after fused scalar publication"
    );
    assert!(
        dreamvm_interp::transaction_reference_completions() > 0,
        "the real gen:reply/2 reference guard completes in generated execution"
    );
    let counts = transaction_observation::snapshot();
    let client = counts.get(&client_plan).copied().unwrap_or_default();
    let callback = counts.get(&callback_plan).copied().unwrap_or_default();
    let server_entered = server_plans.iter().any(|plan| {
        counts
            .get(plan)
            .is_some_and(|count| count.entries > 0 && count.frontiers > 0)
    });
    let server_counts = server_plans.map(|plan| counts.get(&plan).copied().unwrap_or_default());
    eprintln!(
        "transaction helper crossings: client {client:?}, server {server_counts:?}, callback {callback:?}"
    );
    assert!(
        client.entries > 0 && client.frontiers > 0,
        "client runs generated transaction work: {client:?}"
    );
    assert!(
        server_entered,
        "server loop runs generated transaction work: {counts:?}"
    );
    assert!(
        callback.entries > 0 && callback.frontiers > 0 && callback.scalar_publications > 0,
        "callback completes generated scalar work: {callback:?}"
    );
    let (call, landing, catch) = dreamvm_interp::transaction_return_catch_completion()
        .expect("gen_server:call/2 completes conditional CatchEnd under a return proof");
    let binding = call_plan.execution().bind(&server).expect("call binding");
    let mut work = dreamvm_native_statepoint::TRANSACTION_RETURN_PATH_WORK_LIMIT;
    let path = call_plan
        .normal_return_path(&binding, call, &mut work)
        .expect("original call return proof");
    assert_eq!(path.endpoints(), (call, landing));
    assert_eq!(
        path.site_kind(&call_plan, &binding, catch),
        Some(dreamvm_native_statepoint::TransactionSiteKind::ConditionalCatchEnd)
    );
}
