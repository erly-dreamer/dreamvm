//! Local slot custody does not reread the shared directory generation.
//!
//! Short and long runs keep the same live-process topology and birth/exit
//! work. Their difference isolates extra ring hops or gen_server calls;
//! destination routing remains independently observable as route resolution.
#![cfg(all(feature = "beam", feature = "test-observability"))]

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{RunResult, Scheduler, SchedulerSet};
use erly_etf::Term;

fn custody_counts(module_name: &str, rounds: i32) -> (u64, u64) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _entered = runtime.enter();
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
    let _ = dreamvm_bif_maps::selected_stateless_bif_link_anchor();
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let primary = Scheduler::new(AtomTable::default(), bifs).unwrap();
    // Scheduler-set wiring installs the shared route directory even with one
    // scheduler. Keep every spawned actor on this driven owner.
    let mut schedulers = SchedulerSet::build(primary, 1).into_schedulers();
    let scheduler = &mut schedulers[0];
    scheduler.init_otp_logger_ets();
    let mut entry_module = None;
    for name in [
        "otp/erlang",
        "otp/erts_internal",
        "otp/gen_server",
        "otp/gen",
        "otp/proc_lib",
        "otp/sys",
        "otp/logger",
        "otp/logger_config",
        "otp/logger_backend",
        "otp/logger_filters",
        "otp/error_logger",
        "otp/maps",
        "otp/lists",
        "g1_counter",
        module_name,
    ] {
        let parsed =
            dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name)).unwrap();
        let lowered =
            dreamvm_ir::lower(&parsed, scheduler.arc_environment().bifs.bif_table.as_ref())
                .unwrap();
        let activated = scheduler
            .activate_portable_module(Arc::new(lowered))
            .unwrap();
        if name == module_name {
            entry_module = Some(activated);
        }
    }
    let function = scheduler.atom_table().intern("run").unwrap();
    let args = if module_name == "ring" {
        vec![Term::Integer(4), Term::Integer(rounds)]
    } else {
        vec![Term::Integer(rounds)]
    };
    let entry = scheduler
        .prepare_selected_direct_entry(function, &args)
        .unwrap();
    let before = scheduler.test_generation_reads();
    let local_parts_before =
        dreamvm_term::storage_access_observation::snapshot().pid_local_parts_calls;
    let pid = scheduler.spawn_activated_module(entry_module.unwrap(), entry, SpawnOpts::default());
    for _ in 0..500_000 {
        match scheduler.run_one() {
            RunResult::Exited(exited, _, value) if exited == pid => {
                let expected = if module_name == "ring" {
                    rounds / 4
                } else {
                    rounds
                };
                let expected = match u8::try_from(expected) {
                    Ok(value) => Term::SmallInteger(value),
                    Err(_) => Term::Integer(expected),
                };
                assert_eq!(dreamvm_etf::owned_to_etf(value).unwrap(), expected);
                return (
                    scheduler.test_generation_reads() - before,
                    dreamvm_term::storage_access_observation::snapshot().pid_local_parts_calls
                        - local_parts_before,
                );
            }
            RunResult::Exception(
                exited,
                dreamvm_sched::InterpError::OwnedUncaughtException(exception),
            ) if exited == pid => {
                let (_, _, reason, stack) = exception.into_parts();
                panic!(
                    "{module_name} raised {:?} at {:?}",
                    dreamvm_etf::owned_to_etf(reason),
                    dreamvm_etf::owned_to_etf(stack)
                );
            }
            RunResult::Exception(exited, error) if exited == pid => {
                panic!("{module_name} raised {error:?}");
            }
            _ => {}
        }
    }
    panic!("{module_name} did not finish");
}

fn assert_zero_per_operation(module: &'static str) {
    std::thread::Builder::new()
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(move || {
            let (short, short_local_parts) = custody_counts(module, 80);
            let (long, long_local_parts) = custody_counts(module, 240);
            // Each run starts the same number of residents and performs the
            // same final read/stop protocol. Only loop operations increase.
            assert_eq!(long, short,
                "{module}: extra operations reread directory generations (short {short}, long {long})");
            // Debug custody assertions deliberately qualify identities again.
            // The production cost bound uses the optimized release profile;
            // directory-generation laws above apply in both profiles.
            if !cfg!(debug_assertions) && module == "ping_pong_bench" {
                // Both runs use the same birth, final get_count and stop
                // protocol. Each extra round performs one increment call.
                let calls = long_local_parts.checked_sub(short_local_parts)
                    .expect("additional gen_server calls do not reduce identity work");
                assert!(calls <= 70 * (240 - 80),
                    "{calls} full-lifecycle Pid::local_parts calls for 160 extra gen_server calls \
                     (short {short_local_parts}, long {long_local_parts})");
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn ring_hops_do_not_read_directory_generations() {
    assert_zero_per_operation("ring");
}

#[test]
fn gen_server_calls_do_not_read_directory_generations() {
    assert_zero_per_operation("ping_pong_bench");
}
