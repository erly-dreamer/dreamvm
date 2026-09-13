//! Selected call-trace producer-to-consumer differential.
//!
//! The committed OTP 29.0.5 fixtures compile nonempty local match programs,
//! enable arity-only call tracing, and send a marker as each patterned body's
//! first observable action. Local, tail, fun, higher-order, apply, external
//! BEAM, static BIF, and process-intercept entries must all publish their call
//! event before the body under the exact activated execution owner.

#![cfg(feature = "term-heap-kernel-migration")]

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_bif_traits::{BifArgs, BifCostModel, BifRegistration, ExceptionSpec, NativeCall};
use dreamvm_error::BifVisibility;
use dreamvm_ir::{DreamModule, Instruction, lower};
use dreamvm_process::{GcRequest, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
use dreamvm_term::BifResolver;
use erly_symbols::Atom;

const FIXTURE: &str = "selected_call_trace";
const PEER_FIXTURE: &str = "selected_call_trace_peer";
const EXPECTED: &str = "all_call_entries_before_body";

fn selected_target_bif_table() -> BifTable {
    let mut table = BifTable::new();
    table.extend_process_bif_resolver();
    for (module, function, arity) in [("erlang", "self", 0), ("erlang", "process_info", 1)] {
        let module_atom =
            Atom::from_utf8(module.as_bytes()).expect("selected process BIF module atom");
        let function_atom =
            Atom::from_utf8(function.as_bytes()).expect("selected process BIF function atom");
        assert!(
            table
                .resolve_process_bif_index(&module_atom, &function_atom, arity)
                .is_some(),
            "{module}:{function}/{arity} must use its real selected process BIF row",
        );
    }
    let put = table
        .lookup("erlang", "put", 2)
        .expect("erlang:put/2 must use its real selected stateless row");
    assert!(
        table.is_pdict_bif(put),
        "erlang:put/2 must retain selected process-dictionary classification",
    );
    table
}

fn source_detach_bif_table() -> BifTable {
    fn unexpected_fixture_bif<'call>(
        call: &mut NativeCall<'call>,
        _args: BifArgs<'call>,
    ) -> dreamvm_bif_traits::NativeOutcome<'call> {
        call.raise(ExceptionSpec::Badarg)
            .expect("the fixture-only selected terminal installs")
    }

    let mut table = selected_target_bif_table();
    let missing = dreamvm_bif_erlang::CANONICAL_BIFS
        .iter()
        .copied()
        .filter(|&(module, function, arity)| {
            if matches!(
                (module, function, arity),
                ("erlang", "spawn", 3)
                    | ("erlang", "monitor", 2)
                    | ("erlang", "trace", 3)
                    | ("erlang", "trace_pattern", 3)
            ) {
                return false;
            }
            let module = Atom::from_utf8(module.as_bytes()).expect("canonical module atom");
            let function = Atom::from_utf8(function.as_bytes()).expect("canonical function atom");
            table.resolve_bif(&module, &function, arity).is_none()
        })
        .map(|(module, function, arity)| BifRegistration {
            module,
            function,
            arity,
            cost_model: BifCostModel::Constant(1),
            func: unexpected_fixture_bif,
            cost_metadata: dreamvm_error::BifCostMetadata::legacy(),
            capability: None,
            visibility: BifVisibility::Public,
            native_impl: env!("CARGO_PKG_NAME"),
            origin: module_path!(),
        })
        .collect::<Vec<_>>();
    table.extend_entries(missing);
    table
}

fn function_body<'module>(
    module: &'module DreamModule,
    name: &str,
    arity: u32,
) -> &'module [Instruction] {
    let name = Atom::from_utf8(name.as_bytes()).expect("fixture function name is a valid atom");
    let start = module
        .resolve_function(&name, arity)
        .unwrap_or_else(|| panic!("fixture must define {name}/{arity}"));
    let end = module.instructions[start..]
        .iter()
        .position(|instruction| matches!(instruction, Instruction::FuncInfo { .. }))
        .map_or(module.instructions.len(), |offset| start + offset);
    &module.instructions[start..end]
}

fn configured_source_detach_dream() -> (
    Scheduler,
    Arc<dreamvm_code_server::ActivatedExecutionModule>,
) {
    let table = source_detach_bif_table();
    let self_gc_index = table
        .resolve_process_bif_index(
            &Atom::known("erts_internal"),
            &Atom::known("garbage_collect"),
            1,
        )
        .expect("selected resolver links erts_internal:garbage_collect/1");
    let peer_repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(PEER_FIXTURE))
        .expect("parse selected call-trace peer fixture");
    let peer: DreamModule = lower(&peer_repr, &table).expect("lower peer fixture");
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("parse selected call-trace fixture");
    let module: DreamModule = lower(&repr, &table).expect("lower fixture");
    let body = function_body(&module, "install_one", 0);
    let self_gc = body
        .iter()
        .position(|instruction| {
            let dest = match instruction {
                Instruction::CallExt { arity: 1, dest }
                | Instruction::CallExtOnly { arity: 1, dest } => dest,
                _ => return false,
            };
            module
                .atom(dest.module)
                .is_some_and(|atom| atom.as_str() == "erts_internal")
                && module
                    .atom(dest.function)
                    .is_some_and(|atom| atom.as_str() == "garbage_collect")
                && dest.bif_ref().is_none()
                && dest.process_bif_index() == Some(self_gc_index)
        })
        .expect("install_one/0 retains its exact selected self-GC marker");
    let trace_pattern = body
        .iter()
        .position(|instruction| {
            let dest = match instruction {
                Instruction::CallExt { arity: 3, dest }
                | Instruction::CallExtOnly { arity: 3, dest } => dest,
                _ => return false,
            };
            module
                .atom(dest.module)
                .is_some_and(|atom| atom.as_str() == "erlang")
                && module
                    .atom(dest.function)
                    .is_some_and(|atom| atom.as_str() == "trace_pattern")
                && dest.bif_ref().is_none()
                && dest.process_bif_index().is_none()
        })
        .expect("install_one/0 retains its exact trace-pattern runtime intercept");
    assert!(self_gc < trace_pattern);
    assert!(
        body[self_gc + 1..trace_pattern]
            .iter()
            .all(|instruction| matches!(
                instruction,
                Instruction::Move { .. }
                    | Instruction::Line { .. }
                    | Instruction::Deallocate { n: 0 }
            )),
        "only register moves, line metadata, and zero-word tail teardown may separate the marker from trace_pattern/3: {:?}",
        &body[self_gc + 1..trace_pattern],
    );
    assert_eq!(
        body.iter()
            .filter(|instruction| matches!(
                instruction,
                Instruction::CallExt { .. } | Instruction::CallExtOnly { .. }
            ))
            .count(),
        2,
        "the selected source oracle has only its self-GC marker and trace_pattern/3",
    );
    let mut scheduler = Scheduler::new(AtomTable::default(), table);
    scheduler
        .activate_portable_module(Arc::new(peer))
        .expect("activate exact selected call-trace peer owner");
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate exact selected call-trace owner");
    (scheduler, owner)
}

fn configured_runtime_dream(function: &str) -> (Scheduler, dreamvm_term::Pid) {
    let target_table = selected_target_bif_table();
    let peer_repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(PEER_FIXTURE))
        .expect("parse selected call-trace peer fixture");
    let peer: DreamModule = lower(&peer_repr, &target_table).expect("lower peer fixture");
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("parse selected call-trace fixture");
    let module: DreamModule = lower(&repr, &target_table).expect("lower fixture");
    let mut scheduler = Scheduler::new(AtomTable::default(), source_detach_bif_table());
    scheduler
        .activate_portable_module(Arc::new(peer))
        .expect("activate exact selected call-trace peer owner");
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate exact selected call-trace owner");
    let function = scheduler
        .atom_table()
        .intern(function)
        .expect("intern selected call-trace entry");
    let entry = scheduler.spawn_activated_module(
        owner,
        EntryPoint {
            function,
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );
    assert_eq!(
        scheduler.test_resolve_resident_route(&entry),
        Err(dreamvm_process::PidMigrationError::RoutesDisabled),
        "the real worker/tracer graph starts without a shared arrival route",
    );

    (scheduler, entry)
}

fn run_dream() -> String {
    let (mut scheduler, entry) = configured_runtime_dream("run");
    for _ in 0..100_000 {
        match scheduler.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                return value
                    .as_portable_atom()
                    .map(|atom| atom.as_str().to_owned())
                    .expect("selected call-trace fixture returns an atom");
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("selected call-trace fixture exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("selected call-trace fixture raised: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving selected call tracing")
            }
            _ => {}
        }
    }
    panic!("selected call-trace fixture did not finish")
}

#[test]
fn owner_local_self_send_round_trips_without_installing_ingress() {
    let (mut scheduler, entry) = configured_runtime_dream("owner_local_self");
    assert!(
        !scheduler
            .test_with_resident(&entry, dreamvm_process::Process::has_staged_arrival)
            .expect("owner-local self sender starts resident"),
        "the routes-disabled resident starts without staged arrival authority",
    );
    assert!(
        matches!(scheduler.run_one(), RunResult::Yielded(pid) if pid == entry),
        "the first send drive retains exactly one BeamPreparing normalization stage",
    );
    assert_eq!(
        scheduler.test_resolve_resident_route(&entry),
        Err(dreamvm_process::PidMigrationError::RoutesDisabled),
        "owner-local self-send must not install a shared route or ingress",
    );

    let mut result = None;
    for _ in 0..100_000 {
        match scheduler.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                result = value
                    .as_portable_atom()
                    .map(|atom| atom.as_str().to_owned());
                break;
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("owner-local self sender exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("owner-local self sender raised: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving owner-local self-send")
            }
            _ => {}
        }
    }
    assert_eq!(result.as_deref(), Some("owner_local_self_round_trip"));

    let Some(otp) = run_pinned_otp("owner_local_self") else {
        eprintln!("skipping OTP leg: pinned OTP 29.0.5 is unavailable");
        return;
    };
    assert_eq!(otp.trim(), "owner_local_self_round_trip");
    assert_eq!(result.as_deref(), Some(otp.trim()));
}

fn run_pinned_otp(function: &str) -> Option<String> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    erl.is_file().then_some(())?;
    let fixture = dreamvm_test_fixtures::fixture_path(FIXTURE);
    let fixture_stem = fixture.with_extension("");
    let peer_fixture = dreamvm_test_fixtures::fixture_path(PEER_FIXTURE);
    let peer_stem = peer_fixture.with_extension("");
    let eval = format!(
        "{{module,selected_call_trace_peer}} = code:load_abs(\"{}\"), \
         {{module,selected_call_trace}} = code:load_abs(\"{}\"), \
         io:format(\"~0p~n\", [selected_call_trace:{function}()]), halt().",
        peer_stem.display(),
        fixture_stem.display()
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP selected call-trace oracle");
    assert!(
        output.status.success(),
        "OTP selected call-trace oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Some(String::from_utf8(output.stdout).expect("OTP output is UTF-8"))
}

#[test]
fn compiled_call_patterns_publish_before_every_accepted_callee_body() {
    let dream = run_dream();
    assert_eq!(dream, EXPECTED);

    let Some(otp) = run_pinned_otp("run") else {
        eprintln!("skipping OTP leg: pinned OTP 29.0.5 is unavailable");
        return;
    };
    assert_eq!(otp.trim(), EXPECTED);
    assert_eq!(dream, otp.trim());
}

#[test]
fn trace_pattern_source_survives_major_gc_before_publication() {
    let (mut scheduler, owner) = configured_source_detach_dream();
    let generation_before =
        dreamvm_bif_erlang::trace::selected_trace_pattern_generation(&scheduler.vm_registries());
    let function = scheduler
        .atom_table()
        .intern("install_one")
        .expect("intern install_one/0");
    let entry = scheduler.spawn_activated_module(
        owner,
        EntryPoint {
            function,
            args: Vec::new(),
        },
        SpawnOpts {
            min_heap_size: Some(100_000),
            ..SpawnOpts::default()
        },
    );

    let mut marker_seen = false;
    for _ in 0..100_000 {
        let collections_before = scheduler.vm_registries().gc_accounting.totals().0;
        let result = scheduler.run_one();
        let collections_after = scheduler.vm_registries().gc_accounting.totals().0;
        match result {
            RunResult::Yielded(pid)
                if pid == entry && collections_after == collections_before + 1 =>
            {
                marker_seen = true;
                break;
            }
            RunResult::Yielded(pid) | RunResult::Waiting(pid) if pid == entry => {
                assert_eq!(
                    collections_after, collections_before,
                    "no incidental collection may precede the explicit self-GC marker",
                );
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("trace-pattern source caller exited before its marker: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("trace-pattern source caller raised before its marker: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated before the trace-pattern source marker")
            }
            _ => {}
        }
    }
    assert!(
        marker_seen,
        "trace-pattern source marker exceeded its scheduler budget"
    );
    assert_eq!(
        dreamvm_bif_erlang::trace::selected_trace_pattern_generation(&scheduler.vm_registries()),
        generation_before,
        "the marker precedes trace-pattern publication",
    );
    let collections_before_detach = scheduler.vm_registries().gc_accounting.totals().0;
    assert!(
        matches!(scheduler.run_one(), RunResult::Yielded(pid) if pid == entry),
        "trace-pattern source session installation immediately follows the marker",
    );
    assert_eq!(
        scheduler.vm_registries().gc_accounting.totals().0,
        collections_before_detach,
        "source-session installation does not collect",
    );
    assert_eq!(
        dreamvm_bif_erlang::trace::selected_trace_pattern_generation(&scheduler.vm_registries()),
        generation_before,
        "source-session installation cannot publish the trace pattern",
    );
    scheduler
        .test_with_resident_mut_preserving_membership(&entry, |process| {
            process.request_gc(GcRequest::Major);
        })
        .expect("trace-pattern caller remains resident across source detachment");
    let collections_before = scheduler.vm_registries().gc_accounting.totals().0;
    let first_after_request = scheduler.run_one();
    assert_eq!(
        scheduler.vm_registries().gc_accounting.totals().0,
        collections_before + 1,
        "the requested major collection completes before detach resumes",
    );
    let mut result = match first_after_request {
        RunResult::Yielded(pid) | RunResult::Waiting(pid) if pid == entry => None,
        RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => Some(value),
        RunResult::Exited(pid, reason, _) if pid == entry => {
            panic!("trace-pattern source caller exited abnormally: {reason:?}")
        }
        RunResult::Exception(pid, error) if pid == entry => {
            panic!("trace-pattern source caller raised after GC: {error:?}")
        }
        other => panic!("unexpected result after trace-pattern source GC: {other:?}"),
    };

    for _ in 0..100_000 {
        if result.is_some() {
            break;
        }
        match scheduler.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                result = Some(value);
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("trace-pattern source caller exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("trace-pattern source caller raised: {error:?}")
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving trace-pattern source detach")
            }
            _ => {}
        }
    }
    let result = result.expect("trace-pattern source caller exceeded its scheduler budget");
    assert_eq!(result.as_portable_small(), Some(1));
    assert_eq!(
        dreamvm_bif_erlang::trace::selected_trace_pattern_generation(&scheduler.vm_registries()),
        generation_before + 1,
        "successful compilation publishes exactly one trace-pattern generation",
    );
    let Some(otp) = run_pinned_otp("install_one") else {
        eprintln!("skipping OTP leg: pinned OTP 29.0.5 is unavailable");
        return;
    };
    assert_eq!(otp.trim(), "1");
}
