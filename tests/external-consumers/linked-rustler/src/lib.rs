//! A linked application crate uses only Rustler's public source surface.

#[rustler::nif]
fn increment(value: i64) -> i64 {
    value + 1
}

#[rustler::nif]
fn consume_quarter(env: rustler::Env<'_>) -> bool {
    rustler::schedule::consume_timeslice(env, 25)
}

#[rustler::nif]
fn fail() -> rustler::NifResult<i64> {
    Err(rustler::Error::BadArg)
}

#[rustler::nif]
fn contained_panic() -> i64 {
    panic!("application callback panic")
}

struct Counter(i64);

#[rustler::resource_impl]
impl rustler::Resource for Counter {}

#[rustler::nif]
fn new_counter(value: i64) -> rustler::ResourceArc<Counter> {
    rustler::ResourceArc::new(Counter(value))
}

#[rustler::nif(schedule = "DirtyCpu")]
fn read_counter(counter: rustler::ResourceArc<Counter>) -> i64 {
    counter.0
}

#[rustler::nif(schedule = "DirtyIo")]
fn echo_counter(counter: rustler::ResourceArc<Counter>) -> rustler::ResourceArc<Counter> {
    counter
}

rustler::atoms! {
    linked_resource_down,
    linked_resource_closed,
    linked_held_entered,
    linked_held_closed,
    linked_load_entered,
}

struct Watcher {
    receiver: rustler::LocalPid,
    id: u64,
    monitors: std::sync::Mutex<Vec<(rustler::Monitor, u64)>>,
    down_count: std::sync::atomic::AtomicUsize,
}

#[rustler::resource_impl]
impl rustler::Resource for Watcher {
    fn down<'a>(
        &'a self,
        env: rustler::Env<'a>,
        pid: rustler::LocalPid,
        monitor: rustler::Monitor,
    ) {
        let tag = {
            let mut monitors = self.monitors.lock().expect("linked resource monitors");
            let index = monitors
                .iter()
                .position(|(active, _)| *active == monitor)
                .expect("down carries this allocation's exact monitor");
            monitors.swap_remove(index).1
        };
        self.down_count
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let _ = env.send(
            &self.receiver,
            (
                linked_resource_down(),
                self.id,
                pid,
                tag,
                rustler::thread::is_scheduler_thread(),
            ),
        );
    }

    fn destructor(self, env: rustler::Env<'_>) {
        let _ = env.send(
            &self.receiver,
            (
                linked_resource_closed(),
                self.id,
                self.down_count.load(std::sync::atomic::Ordering::SeqCst),
                rustler::thread::is_scheduler_thread(),
            ),
        );
    }
}

#[rustler::nif]
fn new_watcher(receiver: rustler::LocalPid, id: u64) -> rustler::ResourceArc<Watcher> {
    rustler::ResourceArc::new(Watcher {
        receiver,
        id,
        monitors: std::sync::Mutex::new(Vec::new()),
        down_count: std::sync::atomic::AtomicUsize::new(0),
    })
}

#[rustler::nif]
fn watch(
    env: rustler::Env<'_>,
    resource: rustler::ResourceArc<Watcher>,
    target: rustler::LocalPid,
    tag: u64,
) -> bool {
    let mut monitors = resource.monitors.lock().expect("linked resource monitors");
    assert!(monitors.iter().all(|(_, existing)| *existing != tag));
    let Some(monitor) = env.monitor(&resource, &target) else {
        return false;
    };
    monitors.push((monitor, tag));
    true
}

#[rustler::nif]
fn unwatch(env: rustler::Env<'_>, resource: rustler::ResourceArc<Watcher>, tag: u64) -> bool {
    let mut monitors = resource.monitors.lock().expect("linked resource monitors");
    let Some(index) = monitors.iter().position(|(_, existing)| *existing == tag) else {
        return false;
    };
    if !env.demonitor(&resource, &monitors[index].0) {
        return false;
    }
    monitors.swap_remove(index);
    true
}

#[rustler::nif(schedule = "DirtyCpu")]
fn watcher_state(resource: rustler::ResourceArc<Watcher>) -> (usize, usize) {
    (
        resource
            .monitors
            .lock()
            .expect("linked resource monitors")
            .len(),
        resource
            .down_count
            .load(std::sync::atomic::Ordering::SeqCst),
    )
}

// The resource is the original body's gate and retained binary backing. No
// Rustler Env or borrowed Term escapes any call.
struct HeldBody {
    receiver: rustler::LocalPid,
    id: u64,
    progress: std::sync::Mutex<HeldProgress>,
    release: std::sync::Condvar,
    bytes: [u8; 128],
}

#[derive(Default)]
struct HeldProgress {
    entered: usize,
    finished: usize,
    released: bool,
}

#[rustler::resource_impl]
impl rustler::Resource for HeldBody {
    fn destructor(self, env: rustler::Env<'_>) {
        let progress = self.progress.lock().expect("held body progress");
        let (entered, finished) = (progress.entered, progress.finished);
        drop(progress);
        let _ = env.send(
            &self.receiver,
            (linked_held_closed(), self.id, entered, finished),
        );
    }
}

#[rustler::nif]
fn new_held_body(receiver: rustler::LocalPid, id: u64) -> rustler::ResourceArc<HeldBody> {
    rustler::ResourceArc::new(HeldBody {
        receiver,
        id,
        progress: std::sync::Mutex::new(HeldProgress::default()),
        release: std::sync::Condvar::new(),
        bytes: [90; 128],
    })
}

#[rustler::nif(schedule = "DirtyIo")]
fn held_dirty_body(
    env: rustler::Env<'_>,
    resource: rustler::ResourceArc<HeldBody>,
) -> rustler::ResourceArc<HeldBody> {
    {
        let mut progress = resource.progress.lock().expect("held body progress");
        progress.entered += 1;
    }
    let _ = env.send(
        &resource.receiver,
        (linked_held_entered(), resource.id, env.pid()),
    );
    let mut progress = resource.progress.lock().expect("held body progress");
    while !progress.released {
        progress = resource.release.wait(progress).expect("held body release");
    }
    progress.finished += 1;
    drop(progress);
    resource
}

#[rustler::nif]
fn release_held_body(resource: rustler::ResourceArc<HeldBody>) -> bool {
    resource
        .progress
        .lock()
        .expect("held body progress")
        .released = true;
    resource.release.notify_all();
    true
}

#[rustler::nif]
fn held_body_state(resource: rustler::ResourceArc<HeldBody>) -> (usize, usize) {
    let progress = resource.progress.lock().expect("held body progress");
    (progress.entered, progress.finished)
}

#[rustler::nif]
fn held_body_binary<'a>(
    env: rustler::Env<'a>,
    resource: rustler::ResourceArc<HeldBody>,
) -> rustler::Binary<'a> {
    resource.make_binary(env, |resource| &resource.bytes)
}

fn load(env: rustler::Env<'_>, info: rustler::Term<'_>) -> bool {
    let mode = if let Ok((mode, receiver)) = info.decode::<(i64, rustler::LocalPid)>() {
        let _ = env.send(&receiver, (linked_load_entered(), mode));
        mode
    } else {
        info.decode::<i64>().unwrap_or(-1)
    };
    match mode {
        0 => true,
        2 => panic!("application load callback panic"),
        _ => false,
    }
}

rustler::init!("linked_rustler_probe", load = load);

#[cfg(test)]
mod tests {
    use std::time::Duration;

    const WRAPPER: &[u8] = include_bytes!(
        "../../../../crates/dreamvm-test-support/fixtures/linked_rustler_probe.beam"
    );

    fn vm() -> dreamvm_test::LiveVm {
        let mut configured = dreamvm_test::Vm::with_otp().expect("pinned OTP dependencies");
        configured
            .load_beam(include_bytes!(
                "../../../../crates/dreamvm-test-support/fixtures/linked_rustler_loader.beam"
            ))
            .expect("load independent wrapper loader");
        let vm = dreamvm_test::LiveVm::start(configured).expect("start ordinary assembled runtime");
        let loaded: bool = vm
            .node()
            .eval_blocking(
                "linked_rustler_loader",
                "load",
                &[WRAPPER.to_vec()],
                Duration::from_secs(10),
            )
            .expect("commit real wrapper through code-server on_load");
        assert!(loaded);
        vm
    }

    #[test]
    fn uninitialized_local_callbacks_execute_the_wrapper_stub() {
        let mut configured = dreamvm_test::Vm::with_otp().expect("pinned OTP dependencies");
        configured
            .load_beam(WRAPPER)
            .expect("seed bytecode without on_load");
        let vm = dreamvm_test::LiveVm::start(configured).expect("start uninitialized wrapper");
        let result: bool = vm
            .node()
            .eval_blocking(
                "linked_rustler_probe",
                "before_load",
                &[] as &[i64],
                Duration::from_secs(5),
            )
            .expect("uninitialized callbacks raise catchable wrapper exceptions");
        assert!(result);
    }

    #[test]
    fn retained_local_calls_and_external_current_calls_use_distinct_generations() {
        let vm = vm();
        let replacement = include_bytes!(
            "../../../../crates/dreamvm-test-support/fixtures/linked_rustler_probe_unloaded.beam"
        );
        let result: bool = vm
            .node()
            .eval_blocking(
                "linked_rustler_loader",
                "generation",
                &[replacement.to_vec()],
                Duration::from_secs(5),
            )
            .expect("old local callback and current wrapper fallback retain their own authority");
        assert!(result);
    }

    #[test]
    fn resource_monitors_keep_exact_old_generation_and_final_owner() {
        let vm = vm();
        let result: bool = vm.node().eval_blocking(
            "linked_rustler_loader", "resource_generation",
            &[include_bytes!("../../../../crates/dreamvm-test-support/fixtures/linked_rustler_probe_unloaded.beam").to_vec()],
            Duration::from_secs(10),
        ).expect("independent resource monitors and callbacks retain old activation");
        assert!(result);
    }

    #[test]
    fn final_resource_owner_cancels_remaining_monitors_in_each_vm() {
        let first = vm();
        let second = vm();
        for vm in [&first, &second] {
            let result: bool = vm
                .node()
                .eval_blocking(
                    "linked_rustler_loader",
                    "resource_release",
                    &[] as &[i64],
                    Duration::from_secs(10),
                )
                .expect("final resource owner cancels monitors in its exact VM");
            assert!(result);
        }
    }

    #[test]
    fn linked_callbacks_load_and_dispatch_in_each_vm() {
        let first = vm();
        let second = vm();
        for vm in [&first, &second] {
            let result: bool = vm
                .node()
                .eval_blocking(
                    "linked_rustler_probe",
                    "run",
                    &[] as &[i64],
                    Duration::from_secs(5),
                )
                .expect("normal and dirty Rustler callbacks through real BEAM code");
            assert!(result);
        }
    }
    #[test]
    fn killed_dirty_caller_preserves_old_resource_body_and_binary_until_final_owner() {
        let vm = vm();
        let result: bool = vm.node().eval_blocking(
            "linked_rustler_loader", "caller_death",
            &[include_bytes!("../../../../crates/dreamvm-test-support/fixtures/linked_rustler_probe_unloaded.beam").to_vec()],
            Duration::from_secs(15),
        ).expect("killed original dirty caller retains its admitted body and final binary owner");
        assert!(result);
    }
    #[test]
    fn failed_wrapper_load_callbacks_preserve_fallback_and_allow_retry() {
        let mut configured = dreamvm_test::Vm::with_otp().expect("pinned OTP dependencies");
        configured
            .load_beam(include_bytes!(
                "../../../../crates/dreamvm-test-support/fixtures/linked_rustler_loader.beam"
            ))
            .expect("load independent wrapper loader");
        let vm = dreamvm_test::LiveVm::start(configured).expect("start ordinary runtime");
        let result: bool = vm.node().eval_blocking(
            "linked_rustler_loader", "load_rollback",
            &[WRAPPER.to_vec(), include_bytes!(
                "../../../../crates/dreamvm-test-support/fixtures/linked_rustler_probe_unloaded.beam"
            ).to_vec()],
            Duration::from_secs(10),
        ).expect("actual load callback veto preserves original fallback and allows retry");
        assert!(result);
    }

    #[test]
    fn normal_nif_consume_timeslice_observes_partly_spent_beam_turn() {
        struct ScratchGuard(std::path::PathBuf);
        impl Drop for ScratchGuard {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let scratch =
            std::env::temp_dir().join(format!("dreamvm_linked_rustler_ts_{}", std::process::id()));
        std::fs::create_dir(&scratch).expect("create exclusive erlc scratch");
        let _guard = ScratchGuard(scratch.clone());

        let probe_src = r#"-module(linked_rustler_probe).
-on_load(init/0).
-export([probe/0, consume_quarter/0]).

init() ->
    erlang:load_nif("./linked_rustler_probe", 0).

consume_quarter() -> erlang:nif_error(nif_not_loaded).

burn(0) -> ok;
burn(N) -> burn(N - 1).

probe() ->
    %% Spawn a fresh process for each check so both start from a crisp 4,000-red slice.
    Parent = self(),
    {P1, M1} = spawn_monitor(fun() -> Parent ! {fresh, consume_quarter()} end),
    Fresh = receive
        {fresh, F} -> F;
        {'DOWN', M1, process, P1, R1} -> error({fresh_crashed, R1})
    after 5000 -> error(fresh_timeout)
    end,
    {P2, M2} = spawn_monitor(fun() -> burn(3500), Parent ! {spent, consume_quarter()} end),
    Spent = receive
        {spent, S} -> S;
        {'DOWN', M2, process, P2, R2} -> error({spent_crashed, R2})
    after 5000 -> error(spent_timeout)
    end,
    {Fresh, Spent} =:= {false, true}.
"#;
        let probe_path = scratch.join("linked_rustler_probe.erl");
        std::fs::write(&probe_path, probe_src).expect("write probe source");
        let otp = dreamvm_test::toolchain::OtpInstallation::discover()
            .expect("pinned OTP installation required");
        let erlc = otp.executable("erlc").expect("erlc executable");
        let status = std::process::Command::new(erlc)
            .args([
                "-o",
                scratch.to_str().unwrap(),
                probe_path.to_str().unwrap(),
            ])
            .status()
            .expect("invoke erlc");
        assert!(status.success(), "erlc must compile timeslice probe");
        let probe_beam = std::fs::read(scratch.join("linked_rustler_probe.beam"))
            .expect("read compiled timeslice probe");
        drop(_guard);

        let mut configured = dreamvm_test::Vm::with_otp().expect("pinned OTP dependencies");
        configured
            .load_beam(include_bytes!(
                "../../../../crates/dreamvm-test-support/fixtures/linked_rustler_loader.beam"
            ))
            .expect("load independent wrapper loader");
        let vm = dreamvm_test::LiveVm::start(configured).expect("start runtime");
        let loaded: bool = vm
            .node()
            .eval_blocking(
                "linked_rustler_loader",
                "load",
                &[probe_beam],
                Duration::from_secs(10),
            )
            .expect("load timeslice probe through code_server on_load");
        assert!(loaded);
        let ok: bool = vm
            .node()
            .eval_blocking(
                "linked_rustler_probe",
                "probe",
                &[] as &[i64],
                Duration::from_secs(10),
            )
            .expect("run partly-spent turn timeslice probe");
        assert!(
            ok,
            "fresh slice must report false and 3500-red spent slice must report true"
        );
    }
}
