//! Structural guards for the VM-private on-load coordinator authority.

use std::fs;
use std::path::{Path, PathBuf};

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path.as_ref())
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.as_ref().display()))
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm-sched remains under the workspace crates directory")
        .to_path_buf()
}

#[test]
fn hidden_coordinator_has_one_install_and_one_recovery_admission() {
    let root = workspace_root();
    let hidden = read(root.join("crates/dreamvm-sched/src/on_load.rs"));
    let run_loop = read(root.join("crates/dreamvm-sched/src/run_loop/mod.rs"));

    assert_eq!(
        hidden
            .matches(".complete_activated_direct(candidate)")
            .count(),
        1
    );
    assert_eq!(
        hidden
            .matches(".install_on_load_coordinator_module(activated)")
            .count(),
        1
    );
    assert!(!hidden.contains("register_batch"));
    assert!(!hidden.contains("publish_module_registration"));
    assert_eq!(
        run_loop
            .matches(".try_spawn_failed_on_load_coordinator(effect)")
            .count(),
        1,
    );
    assert!(run_loop.contains("self.on_load_terminal_effects.push_back(effect);"));
    assert!(
        run_loop
            .contains("if let Err(mut effect) = self.try_spawn_failed_on_load_coordinator(effect)")
    );
    assert!(!run_loop.contains("for_recovery_admission"));
}

#[test]
fn shutdown_extracts_once_before_resident_destruction_and_settles_after() {
    let root = workspace_root();
    let scheduler = read(root.join("crates/dreamvm-sched/src/beam.rs"));
    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let drop_body = scheduler
        .split_once("impl Drop for Scheduler {")
        .expect("Scheduler retains a higher-layer destructor")
        .1
        .split_once("unsafe impl Send for Scheduler")
        .expect("Scheduler destructor remains bounded")
        .0;

    let consume = drop_body
        .find("self.kernel.consume_embedded_shutdown_authority()")
        .expect("scheduler consumes embedded shutdown authority");
    let reserve = drop_body
        .find("effects.reserve(pids.len())")
        .expect("shutdown pre-reserves the root-free journal");
    let extraction = drop_body
        .find("shutdown.take_on_load_terminal_effect(&pid)")
        .expect("shutdown extracts coordinator effects");
    let resident_close = drop_body
        .find("shutdown.halt_resident(&pid)")
        .expect("shutdown closes each exact resident");
    let code_seal = drop_body
        .find("self.env.begin_vm_shutdown();")
        .expect("shutdown seals code admission after resident owners close");
    let settlement = drop_body
        .find("self.settle_on_load_terminal_effect(effect);")
        .expect("shutdown settles retained typed routes");
    assert!(consume < reserve);
    assert!(reserve < extraction);
    assert!(extraction < resident_close);
    assert!(resident_close < code_seal);
    assert!(code_seal < settlement);
    assert_eq!(
        drop_body
            .matches("consume_embedded_shutdown_authority")
            .count(),
        1
    );
    assert!(drop_body.contains("std::panic::catch_unwind"));
    assert!(drop_body.contains("shutdown.is_empty()"));
    assert!(kernel.contains("KernelShutdownAuthority::Standalone"));
    assert!(kernel.contains("KernelShutdownAuthority::EmbeddedActive"));
    assert!(kernel.contains("KernelShutdownAuthority::EmbeddedConsumed"));
    assert!(kernel.contains("an embedded ProcessKernel reached Drop without scheduler shutdown"));
}

#[test]
fn capacity_retry_uses_shared_epoch_and_existing_scheduler_wake() {
    let root = workspace_root();
    let process_limit = read(root.join("crates/dreamvm-process/src/process_limit.rs"));
    let run_loop = read(root.join("crates/dreamvm-sched/src/run_loop/mod.rs"));
    let scheduler = read(root.join("crates/dreamvm-sched/src/beam.rs"));
    let scheduler_set = read(root.join("crates/dreamvm-sched/src/scheduler_set.rs"));

    assert!(process_limit.contains("capacity_epoch: AtomicU64"));
    assert!(process_limit.contains("epoch.checked_add(1)"));
    assert!(run_loop.contains("effect.retry_after_capacity_epoch == Some(epoch)"));
    assert!(run_loop.contains("if self.has_runnable_on_load_terminal_effect()"));
    assert!(run_loop.contains("RunResult::ProcessCapacityWait"));
    assert!(run_loop.contains("notified.as_mut().enable();"));
    assert!(run_loop.contains("fan_out_process_capacity_epoch"));
    assert!(scheduler.contains("Arc::clone(&io.sched_inbox_notify)"));
    assert!(
        scheduler_set.contains("scheduler.install_process_capacity_notifies(notifies.clone())")
    );
    assert!(!run_loop.contains("std::sync::mpsc::channel"));
}

#[test]
fn every_production_capacity_wait_driver_parks_and_public_reaper_fans_out() {
    let root = workspace_root();
    let run_loop = read(root.join("crates/dreamvm-sched/src/run_loop/mod.rs"));
    let scheduler = read(root.join("crates/dreamvm-sched/src/beam.rs"));
    let boot = read(root.join("crates/dreamvm-sched/src/controllers/boot_executor.rs"));
    let node = read(root.join("crates/dreamvm-node/src/driver.rs"));
    let host = read(root.join("crates/dreamvm-host-runtime/src/scheduler_runtime.rs"));
    let daemon = read(root.join("crates/dreamvm-cli/src/daemon_cmd.rs"));

    let run = run_loop
        .split_once("pub fn run(&mut self) -> RunResult {")
        .expect("the public run driver remains present")
        .1
        .split_once("pub fn run_entry(")
        .expect("the run driver remains bounded before run_entry")
        .0;
    let run_entry = run_loop
        .split_once("pub fn run_entry(")
        .expect("the public run_entry driver remains present")
        .1;
    for driver in [run, run_entry] {
        assert!(driver.contains("RunResult::ProcessCapacityWait(wait)"));
        assert!(driver.contains("self.park_for_process_capacity(wait);"));
    }

    let boot_driver = boot
        .split_once("fn drive_until_exit(")
        .expect("the boot driver remains present")
        .1
        .split_once("fn boot_failed_to_error(")
        .expect("the boot driver remains bounded")
        .0;
    assert!(boot_driver.contains("RunResult::ProcessCapacityWait(wait)"));
    assert!(boot_driver.contains("scheduler.park_for_process_capacity(wait);"));

    let node_driver = node
        .split_once("async fn pump_scheduler_until")
        .expect("the node callback pump remains present")
        .1;
    assert!(node_driver.contains("RunResult::ProcessCapacityWait(wait)"));
    assert!(node_driver.contains("scheduler.park_for_process_capacity(wait);"));

    assert!(host.contains("park_for_process_capacity_if_needed(&result, &mut sibling)"));
    assert!(host.contains("park_for_process_capacity_if_needed(&result, &mut scheduler)"));
    assert!(host.contains("let RunResult::ProcessCapacityWait(wait) = result else"));
    assert!(host.contains("scheduler.park_for_process_capacity(*wait);"));

    let callback_pump = daemon
        .split_once("async fn pump_scheduler_until<F>")
        .expect("the custom-EPMD callback pump remains present")
        .1
        .split_once("enum ServeRunObservation")
        .expect("the custom-EPMD callback pump remains bounded")
        .0;
    assert!(callback_pump.contains("RunResult::ProcessCapacityWait(wait)"));
    assert!(callback_pump.contains("scheduler.park_for_process_capacity(wait);"));

    let tracked_callback_pump = daemon
        .split_once("async fn pump_scheduler_until_tracked<F>")
        .expect("the tracked custom-EPMD callback pump remains present")
        .1
        .split_once("/// Wrap an outbound-dial future")
        .expect("the tracked custom-EPMD callback pump remains bounded")
        .0;
    let tracked_wait = tracked_callback_pump
        .find("ServeRunObservation::ProcessCapacityWait(wait)")
        .expect("the tracked callback pump observes capacity wait");
    let tracked_park = tracked_callback_pump
        .find("scheduler.park_for_process_capacity(wait);")
        .expect("the tracked callback pump parks for capacity");
    assert!(tracked_wait < tracked_park);

    let dist_quiescence = daemon
        .split_once("fn finish_on_demand_dist(")
        .expect("the on-demand distribution quiescence driver remains present")
        .1
        .split_once("fn stop_on_demand_dist(")
        .expect("the on-demand distribution quiescence driver remains bounded")
        .0;
    assert!(dist_quiescence.contains("RunResult::ProcessCapacityWait(wait)"));
    assert!(dist_quiescence.contains("scheduler.park_for_process_capacity(wait);"));
    assert!(dist_quiescence.contains("RunResult::Drained => std::thread::yield_now()"));

    let dist_stop = daemon
        .split_once("fn stop_on_demand_dist(")
        .expect("the on-demand distribution stop driver remains present")
        .1
        .split_once("/// Resolve the cookie for an on-demand `net_kernel:start`")
        .expect("the on-demand distribution stop driver remains bounded")
        .0;
    let stop_wait = dist_stop
        .find("RunResult::ProcessCapacityWait(wait)")
        .expect("the distribution stop driver observes capacity wait");
    let stop_park = dist_stop
        .find("scheduler.park_for_process_capacity(wait);")
        .expect("the distribution stop driver parks for capacity");
    assert!(stop_wait < stop_park);
    assert!(dist_stop.contains("RunResult::Drained => std::thread::yield_now()"));

    let shutdown_hook = scheduler
        .split_once("fn apply_kernel_shutdown_hooks_inner(")
        .expect("the shutdown-hook driver remains present")
        .1
        .split_once("/// Enqueue `exit(Master, shutdown)`")
        .expect("the shutdown-hook driver remains bounded")
        .0;
    let shutdown_wait = shutdown_hook
        .find("RunResult::ProcessCapacityWait(wait)")
        .expect("the shutdown-hook driver observes capacity wait");
    let shutdown_park = shutdown_hook
        .find("self.park_for_process_capacity(wait);")
        .expect("the shutdown-hook driver parks for capacity");
    assert!(shutdown_wait < shutdown_park);

    let process_home_reaper = scheduler
        .split_once("pub fn reap_failed_process_home_spawn")
        .expect("the public failed process-home reaper remains present")
        .1
        .split_once("/// Terminate a process through the scheduler's complete lifecycle policy.")
        .expect("the public failed process-home reaper remains bounded")
        .0;
    let process_home_guard = process_home_reaper
        .find("let _capacity_release_wake_guard = self.process_capacity_release_wake_guard();")
        .expect("the process-home release boundary arms capacity wake fanout");
    let process_home_close = process_home_reaper
        .find("self.kernel.reap_failed_process_home_spawn(pid);")
        .expect("the process-home release boundary retains the exact kernel close");
    assert!(process_home_guard < process_home_close);

    let reaper = scheduler
        .split_once("pub fn reap_failed_hosted_service_start")
        .expect("the public failed-host reaper remains present")
        .1
        .split_once("/// Set this VM's process-admission limit.")
        .expect("the public failed-host reaper remains bounded")
        .0;
    let guard = reaper
        .find("let _capacity_release_wake_guard = self.process_capacity_release_wake_guard();")
        .expect("the public release boundary arms capacity wake fanout");
    let close = reaper
        .find("self.kernel.reap_failed_hosted_service_start_with_placement(")
        .expect("the public release boundary retains the exact kernel close");
    assert!(guard < close);
}

#[test]
fn every_beam_terminal_detaches_the_typed_effect() {
    let root = workspace_root();
    let run_loop = read(root.join("crates/dreamvm-sched/src/run_loop/mod.rs"));
    let exit_policy = read(root.join("crates/dreamvm-sched/src/run_loop/exit_policy.rs"));

    assert_eq!(
        run_loop
            .matches("task.take_on_load_terminal_effect(")
            .count(),
        6
    );
    assert_eq!(
        exit_policy
            .matches("task.take_on_load_terminal_effect(")
            .count(),
        1,
    );
    assert!(exit_policy.contains("self.kernel.finish_selected_resident_terminal(selected);"));
    let journal = exit_policy
        .find("self.on_load_terminal_effects.push_back(effect);")
        .expect("immediate terminal journals before cleanup");
    let cleanup = exit_policy
        .find("let cleanup = std::panic::catch_unwind")
        .expect("immediate cleanup remains panic-contained");
    assert!(journal < cleanup);
}

#[test]
fn publication_seals_fail_as_locked_invariants() {
    let root = workspace_root();
    let service = read(root.join("crates/dreamvm-sched/src/code_service.rs"));
    assert_eq!(
        service.matches(".finish_generation_publication(").count(),
        2
    );
    assert!(service.contains("committed code-service generation must seal under its lock"));
    assert!(service.contains("committed on-load generation must seal under its lock"));
    assert!(!service.contains("publication could not retain native generation seals"));
}

#[test]
fn retained_effect_inventory_cannot_hold_process_or_code_authority() {
    let root = workspace_root();
    let task = read(root.join("crates/dreamvm-sched/src/task.rs"));
    let effect = task
        .split_once("pub(crate) struct OnLoadCoordinatorTerminalEffect {")
        .expect("typed terminal effect remains declared")
        .1
        .split_once("\n}")
        .expect("typed terminal effect remains closed")
        .0;

    for forbidden in [
        "dreamvm_term",
        "ActivatedExecutionModule",
        "PendingOnLoadExecutionLease",
        "CallablePurgeToken",
        "Task<",
        "ProcessImpl",
        "Resident",
    ] {
        assert!(
            !effect.contains(forbidden),
            "terminal effect regained forbidden authority: {forbidden}"
        );
    }
}
