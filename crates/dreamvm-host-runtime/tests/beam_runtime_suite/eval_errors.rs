//! Eval failures keep the exact exception and name the right cause.

use std::time::Duration;

use dreamvm_host_runtime::{EvalError, ShutdownOutcome, Vm, VmConfig, atom};
use dreamvm_nif::core_codec::OwnedTerm;
use erly_symbols::Atom;

const TIMEOUT: Duration = Duration::from_secs(10);

#[test]
fn eval_errors_follow_the_raised_exception() {
    let otp = dreamvm_test::toolchain::OtpInstallation::discover().expect("pinned OTP");
    let vm =
        Vm::start_blocking(VmConfig::new().library_dir(otp.root().join("lib"))).expect("VM boots");
    let node = vm.node();

    // A raised reason arrives as the exact term.
    let reason = OwnedTerm::encode(&(atom("bad"), 1_i64)).expect("reason");
    let raised = node.eval_blocking::<_, OwnedTerm>("erlang", "error", &[reason], TIMEOUT);
    let Err(EvalError::Raised { class, reason }) = raised else {
        panic!("expected a raise, got {raised:?}");
    };
    assert_eq!(class.as_str(), "error");
    assert_eq!(reason.decode::<(Atom, i64)>().unwrap(), (atom("bad"), 1));

    // exit(timeout) from the callee is a raise, not an eval deadline.
    let exited = node.eval_blocking::<_, OwnedTerm>("erlang", "exit", &[atom("timeout")], TIMEOUT);
    assert!(
        matches!(&exited, Err(EvalError::Raised { class, reason })
            if class.as_str() == "exit" && reason.as_atom() == Some(atom("timeout"))),
        "{exited:?}"
    );

    // Only a missing evaluated function is Undef; an undef deeper down is a raise.
    let missing = node.eval_blocking::<OwnedTerm, OwnedTerm>("no_such_mod", "f", &[], TIMEOUT);
    assert!(
        matches!(missing, Err(EvalError::Undef { .. })),
        "{missing:?}"
    );
    let nested = node.eval_blocking::<_, OwnedTerm>(
        "erlang",
        "apply",
        &[
            OwnedTerm::from_atom(atom("no_such_mod")),
            OwnedTerm::from_atom(atom("f")),
            OwnedTerm::encode(&Vec::<i64>::new()).expect("[]"),
        ],
        TIMEOUT,
    );
    assert!(
        matches!(&nested, Err(EvalError::Raised { reason, .. })
            if reason.as_atom() == Some(atom("undef"))),
        "{nested:?}"
    );

    // The eval deadline itself is Timeout.
    let slow = node.eval_blocking::<_, OwnedTerm>(
        "timer",
        "sleep",
        &[5_000_i64],
        Duration::from_millis(50),
    );
    assert!(matches!(slow, Err(EvalError::Timeout)), "{slow:?}");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn an_undef_inside_an_autoloaded_module_is_a_raise() {
    let otp = dreamvm_test::toolchain::OtpInstallation::discover().expect("pinned OTP");
    let apps = tempfile::tempdir().expect("application directory");
    let ebin = apps.path().join("undef_inside-0/ebin");
    std::fs::create_dir_all(&ebin).expect("create code path");
    std::fs::write(
        ebin.join("undef_inside.beam"),
        include_bytes!("../../fixtures/undef_inside.beam"),
    )
    .expect("stage the module");
    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .library_dir(apps.path()),
    )
    .expect("VM boots");

    // The evaluated function exists once autoloaded; its own call is what fails.
    let raised =
        vm.node()
            .eval_blocking::<OwnedTerm, OwnedTerm>("undef_inside", "call", &[], TIMEOUT);
    assert!(
        matches!(&raised, Err(EvalError::Raised { reason, .. })
            if reason.as_atom() == Some(atom("undef"))),
        "{raised:?}"
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn safe_binary_to_term_requires_an_active_export() {
    let otp = dreamvm_test::toolchain::OtpInstallation::discover().expect("pinned OTP");
    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(include_bytes!("../../fixtures/safe_export_probe.beam").to_vec()),
    )
    .expect("VM boots");
    let result = vm
        .node()
        .eval_blocking::<OwnedTerm, OwnedTerm>("safe_export_probe", "run", &[], TIMEOUT)
        .expect("probe runs");
    assert_eq!(
        result.decode::<(Atom, bool, bool)>().unwrap(),
        (atom("badarg"), true, true)
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn fiber_apply_eval_and_imports_preserve_in_body_undef_origin() {
    use dreamvm_host_runtime::{FiberApplyError, ProcessSpec};
    use dreamvm_nif::imports::{
        BeamImportRegistration, FiberImportHost, FiberProcessImportHost, ImportArgPack, ImportError,
    };
    use std::sync::mpsc;

    static UNDEF_INSIDE_REG: BeamImportRegistration = BeamImportRegistration {
        module: "undef_inside",
        function: "call",
        arity: 0,
    };
    static MISSING_REG: BeamImportRegistration = BeamImportRegistration {
        module: "dream_no_such_fiber_mod",
        function: "missing",
        arity: 0,
    };

    let otp = dreamvm_test::toolchain::OtpInstallation::discover().expect("pinned OTP");
    let apps = tempfile::tempdir().expect("application directory");
    let ebin = apps.path().join("undef_inside-0/ebin");
    std::fs::create_dir_all(&ebin).expect("create code path");
    std::fs::write(
        ebin.join("undef_inside.beam"),
        include_bytes!("../../fixtures/undef_inside.beam"),
    )
    .expect("stage the module");
    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .library_dir(apps.path()),
    )
    .expect("VM boots");

    let (tx, rx) = mpsc::channel();
    vm.node()
        .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            let eval_inside =
                fiber.eval::<OwnedTerm, OwnedTerm>("undef_inside", "call", &[], TIMEOUT);
            let apply_inside =
                fiber.apply_caught::<OwnedTerm, OwnedTerm>("undef_inside", "call", &[]);
            let eval_missing = fiber.eval::<OwnedTerm, OwnedTerm>(
                "dream_no_such_fiber_mod",
                "missing",
                &[],
                TIMEOUT,
            );
            let apply_missing = fiber.apply_caught::<OwnedTerm, OwnedTerm>(
                "dream_no_such_fiber_mod",
                "missing",
                &[],
            );
            let imp_eval_inside =
                fiber.invoke_import_fiber(&UNDEF_INSIDE_REG, ImportArgPack::empty(), TIMEOUT);
            let imp_proc_inside =
                fiber.invoke_process_import(&UNDEF_INSIDE_REG, ImportArgPack::empty());
            let imp_eval_missing =
                fiber.invoke_import_fiber(&MISSING_REG, ImportArgPack::empty(), TIMEOUT);
            let imp_proc_missing =
                fiber.invoke_process_import(&MISSING_REG, ImportArgPack::empty());
            let _ = tx.send((
                eval_inside,
                apply_inside,
                eval_missing,
                apply_missing,
                imp_eval_inside,
                imp_proc_inside,
                imp_eval_missing,
                imp_proc_missing,
            ));
            Ok(())
        }))
        .expect("fiber starts");

    let (
        eval_inside,
        apply_inside,
        eval_missing,
        apply_missing,
        imp_eval_inside,
        imp_proc_inside,
        imp_eval_missing,
        imp_proc_missing,
    ) = rx.recv_timeout(TIMEOUT).expect("fiber reports");

    assert!(
        matches!(&eval_inside, Err(FiberApplyError::Caught { reason, .. }) if reason.as_atom() == Some(atom("undef"))),
        "eval of exported target raising undef must stay Caught: {eval_inside:?}"
    );
    assert!(
        matches!(&apply_inside, Err(FiberApplyError::Caught { reason, .. }) if reason.as_atom() == Some(atom("undef"))),
        "apply_caught of exported target raising undef must stay Caught: {apply_inside:?}"
    );
    assert!(
        matches!(&eval_missing, Err(FiberApplyError::Undef { module, function, arity: 0 }) if module == "dream_no_such_fiber_mod" && function == "missing"),
        "eval of missing target must report Undef: {eval_missing:?}"
    );
    assert!(
        matches!(&apply_missing, Err(FiberApplyError::Undef { module, function, arity: 0 }) if module == "dream_no_such_fiber_mod" && function == "missing"),
        "apply_caught of missing target must report Undef: {apply_missing:?}"
    );
    assert!(
        matches!(&imp_eval_inside, Err(ImportError::Raised(ex)) if ex.reason.as_atom() == Some(atom("undef"))),
        "fiber import eval of exported target raising undef must be Raised: {imp_eval_inside:?}"
    );
    assert!(
        matches!(&imp_proc_inside, Err(ImportError::Raised(ex)) if ex.reason.as_atom() == Some(atom("undef"))),
        "fiber process import of exported target raising undef must be Raised: {imp_proc_inside:?}"
    );
    assert!(
        matches!(&imp_eval_missing, Err(ImportError::Undef { module, function, arity: 0 }) if module == "dream_no_such_fiber_mod" && function == "missing"),
        "fiber import eval of missing target must be Undef: {imp_eval_missing:?}"
    );
    assert!(
        matches!(&imp_proc_missing, Err(ImportError::Undef { module, function, arity: 0 }) if module == "dream_no_such_fiber_mod" && function == "missing"),
        "fiber process import of missing target must be Undef: {imp_proc_missing:?}"
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn fiber_and_eval_attribute_body_undef_after_self_delete_as_caught() {
    use dreamvm_host_runtime::{FiberApplyError, ProcessSpec};
    use dreamvm_nif::imports::{
        BeamImportRegistration, FiberImportHost, FiberProcessImportHost, ImportArgPack, ImportError,
    };
    use std::sync::mpsc;

    static SELF_DELETE_REG: BeamImportRegistration = BeamImportRegistration {
        module: "self_delete_undef_probe",
        function: "call",
        arity: 0,
    };

    let otp = dreamvm_test::toolchain::OtpInstallation::discover().expect("pinned OTP");
    let src_dir = tempfile::tempdir().expect("tempdir for erl source");
    let erl_path = src_dir.path().join("self_delete_undef_probe.erl");
    std::fs::write(
        &erl_path,
        "-module(self_delete_undef_probe).\n\
         -export([call/0]).\n\
         call() ->\n\
             erlang:delete_module(?MODULE),\n\
             erlang:error(undef).\n",
    )
    .expect("write erl source");
    let erlc = otp.executable("erlc").expect("pinned erlc");
    let compile = std::process::Command::new(erlc)
        .arg("-o")
        .arg(src_dir.path())
        .arg(&erl_path)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run erlc");
    assert!(
        compile.status.success(),
        "erlc failed: {}",
        String::from_utf8_lossy(&compile.stderr)
    );
    let beam_bytes =
        std::fs::read(src_dir.path().join("self_delete_undef_probe.beam")).expect("read beam");

    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(beam_bytes.clone()),
    )
    .expect("VM boots");
    let node = vm.node();

    // Node::eval_blocking on an exported function that deletes its own module before raising undef.
    let node_res =
        node.eval_blocking::<OwnedTerm, OwnedTerm>("self_delete_undef_probe", "call", &[], TIMEOUT);
    assert!(
        matches!(&node_res, Err(EvalError::Raised { reason, .. }) if reason.as_atom() == Some(atom("undef"))),
        "node eval of self-deleting module raising undef must stay Raised: {node_res:?}"
    );

    // Reload before each fiber invocation because the body deletes the module.
    let run_in_fiber = |beam: &[u8],
                        body: Box<
        dyn FnOnce(&mut dreamvm_host_runtime::Fiber<'_>) -> bool + Send + 'static,
    >| {
        node.load_beam_bytes(beam).expect("reload probe module");
        let (tx, rx) = mpsc::channel();
        node.spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            let _ = tx.send(body(fiber));
            Ok(())
        }))
        .expect("fiber starts");
        rx.recv_timeout(TIMEOUT).expect("fiber reports")
    };

    assert!(
        run_in_fiber(
            &beam_bytes,
            Box::new(|fiber| matches!(
                fiber.eval::<OwnedTerm, OwnedTerm>("self_delete_undef_probe", "call", &[], TIMEOUT),
                Err(FiberApplyError::Caught { reason, .. }) if reason.as_atom() == Some(atom("undef"))
            ))
        ),
        "fiber.eval of self-deleting module raising undef must stay Caught"
    );
    assert!(
        run_in_fiber(
            &beam_bytes,
            Box::new(|fiber| matches!(
                fiber.apply_caught::<OwnedTerm, OwnedTerm>("self_delete_undef_probe", "call", &[]),
                Err(FiberApplyError::Caught { reason, .. }) if reason.as_atom() == Some(atom("undef"))
            ))
        ),
        "fiber.apply_caught of self-deleting module raising undef must stay Caught"
    );
    assert!(
        run_in_fiber(
            &beam_bytes,
            Box::new(|fiber| matches!(
                fiber.invoke_import_fiber(&SELF_DELETE_REG, ImportArgPack::empty(), TIMEOUT),
                Err(ImportError::Raised(ex)) if ex.reason.as_atom() == Some(atom("undef"))
            ))
        ),
        "fiber import eval of self-deleting module raising undef must stay Raised"
    );
    assert!(
        run_in_fiber(
            &beam_bytes,
            Box::new(|fiber| matches!(
                fiber.invoke_process_import(&SELF_DELETE_REG, ImportArgPack::empty()),
                Err(ImportError::Raised(ex)) if ex.reason.as_atom() == Some(atom("undef"))
            ))
        ),
        "fiber process import of self-deleting module raising undef must stay Raised"
    );

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
