//! Construction wiring for the `dream_extensions` capability (ADR 0037).
//!
//! Proves the default-off invariant at the VM-construction boundary: a default
//! `Vm` builds a persistent scheduler whose `VmSettings` has extensions OFF (so
//! the VM is OTP-faithful), and `Vm::enable_dream_extensions` threads the flag
//! all the way to that scheduler's `VmSettings` -- the runtime slot the crypto
//! extension paths read. The behavioural half (that the flag gates `aes_ofb`) is
//! proven in `dreamvm-bif-crypto`'s `aes_ofb_dream_extension.rs`.

use dreamvm::Vm;

#[test]
fn default_vm_builds_scheduler_with_extensions_off() {
    let vm = Vm::new();
    let scheduler = vm
        .build_persistent_scheduler()
        .expect("scheduler seed activation");
    assert!(
        !scheduler
            .vm_registries()
            .settings
            .dream_extensions_enabled(),
        "a default VM must build a scheduler with dream_extensions OFF (OTP-faithful)"
    );
}

#[test]
fn enable_dream_extensions_threads_to_scheduler_settings() {
    let mut vm = Vm::new();
    vm.enable_dream_extensions();
    let scheduler = vm
        .build_persistent_scheduler()
        .expect("scheduler seed activation");
    assert!(
        scheduler
            .vm_registries()
            .settings
            .dream_extensions_enabled(),
        "Vm::enable_dream_extensions must set the built scheduler's VmSettings flag"
    );
}

#[test]
fn explicit_etf_size_bounds_wire_bytes_before_atom_resolution() {
    use erly_etf::Term;
    use erly_symbols::Atom;

    let mut vm = Vm::new();
    vm.enable_dream_extensions();
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
        "counters_magic_ref_etf",
    ))
    .expect("real binary_to_term call wrapper loads");
    let mut bytes = vec![131, 115, 8];
    bytes.extend_from_slice(&[255; 8]);
    let option = |limit| Term::List {
        elements: vec![Term::Tuple(vec![
            Term::Atom(Atom::known("max_term_size")),
            Term::SmallInteger(limit),
        ])],
        tail: Box::new(Term::Nil),
    };
    let expected = "\u{ff}".repeat(8);
    let index = dreamvm_term::atom_registry::intern(&expected).index();
    let mut referenced = vec![131, 75];
    referenced.extend_from_slice(&index.to_be_bytes()[1..]);
    for bytes in [bytes, referenced] {
        let wire_size = u8::try_from(bytes.len()).unwrap();
        let result = vm
            .run_scheduled_etf(
                "counters_magic_ref_etf",
                "decode2_tail",
                &[Term::Binary(bytes.clone()), option(wire_size)],
            )
            .expect("the exact wire bound permits the longer canonical UTF-8 atom");
        assert_eq!(result.as_portable_atom().unwrap().as_str(), expected);
        let failure = vm
            .run_scheduled_etf(
                "counters_magic_ref_etf",
                "decode2_tail",
                &[Term::Binary(bytes), option(wire_size - 1)],
            )
            .expect_err("canonical scalar expansion must not relax the original wire limit");
        let dreamvm::VmError::CallError(failure) = failure else {
            panic!("unexpected non-interpreter failure: {failure:?}");
        };
        let dreamvm_interp::InterpError::OwnedUncaughtException(exception) = *failure else {
            panic!("unexpected non-exception failure: {failure:?}");
        };
        let (class, _, reason, _) = exception.into_parts();
        assert_eq!(class, dreamvm::Class::Error);
        assert_eq!(reason.as_portable_atom().unwrap().as_str(), "badarg");
    }
}
