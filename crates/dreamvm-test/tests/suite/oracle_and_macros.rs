use dreamvm_test::{EvalError, LiveVm, OwnedTerm, SimVm, TestVmError, Vm};

#[dreamvm_test::test]
fn macro_default_live_vm_delivers_sink_message(vm: &mut LiveVm) -> Result<(), TestVmError> {
    vm.node()
        .send_blocking(vm.sink(), 123_i64)
        .expect("send to sink");
    assert_eq!(vm.assert_received::<i64>(), 123);
    Ok(())
}

#[dreamvm_test::test(sim, schedulers = 2, seeds = 3)]
fn macro_sim_unit_return_runs_across_seeds(sim: &mut SimVm) {
    sim.load_beam(dreamvm_test_support::fixtures::fixture_bytes("arith"))
        .expect("load arith");
    let sum: i64 = sim.call("arith", "add", [20_i64, 22_i64], 500).unwrap();
    assert_eq!(sum, 42);
}

#[dreamvm_test::test(sim, value, schedulers = 4, seeds = 4)]
fn macro_sim_value_return_checks_cross_seed_equality(sim: &mut SimVm) -> i64 {
    let loaded = sim
        .load_beam(dreamvm_test_support::fixtures::fixture_bytes("factorial"))
        .expect("load factorial");
    assert_eq!(loaded.as_str(), "factorial");
    sim.call("factorial", "fact", (10_i64,), 500).unwrap()
}

#[dreamvm_test::test(sim, value, schedulers = 1, seeds = 2)]
fn macro_sim_value_may_return_a_nested_opaque_type(
    sim: &mut SimVm,
) -> Option<impl PartialEq + std::fmt::Debug + use<>> {
    let _ = sim;
    Some(7_i64)
}

#[dreamvm_test::test(schedulers = 2, seeds = 3)]
fn macro_sim_result_return_propagates_err_and_checks_ok(
    sim: &mut SimVm,
) -> Result<i64, TestVmError> {
    sim.load_beam(dreamvm_test_support::fixtures::fixture_bytes("factorial"))?;
    sim.call_typed("factorial", "fact", (8_i64,), 500)
}

#[test]
fn boot_many_creates_independent_vm_configurations() {
    let vms = Vm::boot_many(3, |idx| {
        let mut vm = Vm::new();
        if idx % 2 == 0 {
            vm.load_beam(dreamvm_test_support::fixtures::fixture_bytes("factorial"))
                .expect("load factorial");
        } else {
            vm.load_beam(dreamvm_test_support::fixtures::fixture_bytes("arith"))
                .expect("load arith");
        }
        vm
    });
    assert_eq!(vms.len(), 3);
    let f5 = vms[0]
        .call("factorial", "fact", &[OwnedTerm::from_i64(5)])
        .expect("vm[0] has factorial");
    assert_eq!(vms[0].decode::<i64>(&f5).unwrap(), 120);
    assert!(matches!(
        vms[1].call("factorial", "fact", &[OwnedTerm::from_i64(5)]),
        Err(TestVmError::Eval(EvalError::Undef { .. }))
    ));
    let sum = vms[1]
        .call(
            "arith",
            "add",
            &[OwnedTerm::from_i64(20), OwnedTerm::from_i64(22)],
        )
        .expect("vm[1] has arith");
    assert_eq!(vms[1].decode::<i64>(&sum).unwrap(), 42);
}

#[test]
fn with_embedded_archives_resolves_modules_in_stateless_and_live_vms() {
    use std::io::Write;
    use std::time::Duration;

    let beam = dreamvm_test_support::fixtures::fixture_bytes("arith");
    let mut zip_bytes = Vec::new();
    {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut zip_bytes));
        zip.start_file(
            "lib/demo-1.0/ebin/arith.beam",
            zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Stored),
        )
        .expect("start zip entry");
        zip.write_all(beam).expect("write beam bytes");
        zip.finish().expect("finish zip");
    }
    let archive = dreamvm_test::EmbeddedArchive::from_zip_bytes(zip_bytes, "/dreamvm/embedded/otp");

    let vm = Vm::with_embedded_archives([archive]);
    let out = vm
        .call(
            "arith",
            "add",
            &[OwnedTerm::from_i64(19), OwnedTerm::from_i64(23)],
        )
        .expect("stateless Vm::call resolves from EmbeddedArchive");
    assert_eq!(vm.decode::<i64>(&out).unwrap(), 42);

    let live = LiveVm::start(vm).expect("LiveVm::start with EmbeddedArchive");
    let live_sum: i64 = live
        .node()
        .eval_blocking("arith", "add", &[40_i64, 2_i64], Duration::from_secs(5))
        .expect("LiveVm resolves from EmbeddedArchive");
    assert_eq!(live_sum, 42);
}
