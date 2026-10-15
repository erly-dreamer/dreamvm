//! A linked application crate uses only Rustler's public source surface.

#[rustler::nif]
fn increment(value: i64) -> i64 {
    value + 1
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

rustler::init!("linked_rustler_probe");

#[cfg(test)]
mod tests {
    use std::time::Duration;

    const WRAPPER: &[u8] = include_bytes!(
        "../../../../crates/dreamvm-test-fixtures/fixtures/linked_rustler_probe.beam"
    );

    fn vm() -> dreamvm_test::LiveVm {
        let mut configured = dreamvm_test::Vm::with_otp().expect("pinned OTP dependencies");
        configured
            .load_beam(include_bytes!(
                "../../../../crates/dreamvm-test-fixtures/fixtures/linked_rustler_loader.beam"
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
            "../../../../crates/dreamvm-test-fixtures/fixtures/linked_rustler_probe_unloaded.beam"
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
            &[include_bytes!("../../../../crates/dreamvm-test-fixtures/fixtures/linked_rustler_probe_unloaded.beam").to_vec()],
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
}
