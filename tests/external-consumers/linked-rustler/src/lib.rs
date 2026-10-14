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
