//! Eval failures keep the exact exception and name the right cause.

use std::time::Duration;

use dreamvm_host_runtime::{EvalError, ShutdownOutcome, Vm, VmConfig, atom};
use dreamvm_nif::core_codec::OwnedTerm;
use erly_symbols::Atom;

const TIMEOUT: Duration = Duration::from_secs(10);

#[test]
fn eval_errors_follow_the_raised_exception() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let vm =
        Vm::start_blocking(VmConfig::new().library_dir(otp.root().join("lib"))).expect("VM boots");
    let node = vm.node();

    // A raised reason arrives as the exact term.
    let reason = OwnedTerm::encode(&(atom("bad"), 1_i64)).expect("reason");
    let raised = node.eval_blocking::<_, OwnedTerm>("erlang", "error", &[reason], TIMEOUT);
    let Err(EvalError::Raised { class, reason, .. }) = raised else {
        panic!("expected a raise, got {raised:?}");
    };
    assert_eq!(class.as_str(), "error");
    assert_eq!(reason.decode::<(Atom, i64)>().unwrap(), (atom("bad"), 1));

    // exit(timeout) from the callee is a raise, not an eval deadline.
    let exited = node.eval_blocking::<_, OwnedTerm>("erlang", "exit", &[atom("timeout")], TIMEOUT);
    assert!(
        matches!(&exited, Err(EvalError::Raised { class, reason, .. })
            if class.as_str() == "exit" && reason.as_atom() == Some(atom("timeout"))),
        "{exited:?}"
    );

    // Only a missing evaluated function is Undef; an undef deeper down is a raise.
    let missing = node.eval_blocking::<OwnedTerm, OwnedTerm>("no_such_mod", "f", &[], TIMEOUT);
    assert!(
        matches!(&missing, Err(EvalError::Undef { module, function, arity: 0, .. })
            if module == "no_such_mod" && function == "f"),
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
        matches!(&nested, Err(EvalError::Raised { class, reason, .. })
            if class.as_str() == "error" && reason.as_atom() == Some(atom("undef"))),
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
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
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
        matches!(&raised, Err(EvalError::Raised { class, reason, .. })
            if class.as_str() == "error" && reason.as_atom() == Some(atom("undef"))),
        "{raised:?}"
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn safe_binary_to_term_requires_an_active_export() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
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
    // Pinned OTP 29.1.2 returns {badarg, {m, f}, 1, true} for this probe:
    // the runtime-interned names match the decoded fun identity, the safe
    // decode rejects an inactive export even though both atoms are interned,
    // and an active export still decodes.
    let (safe, admitted, arity, active) = result
        .decode::<(Atom, (Atom, Atom), i64, bool)>()
        .expect("probe tuple");
    assert_eq!(
        safe,
        atom("badarg"),
        "inactive export must fail safe decode"
    );
    assert_eq!(
        admitted,
        (atom("m"), atom("f")),
        "runtime interning must yield exactly the encoded names"
    );
    assert_eq!(arity, 1, "ordinary decode must yield the encoded arity");
    assert!(active, "an active export decodes under safe");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
#[cfg(feature = "fiber")]
fn fiber_apply_eval_and_imports_preserve_in_body_undef_origin() {
    use dreamvm_host_runtime::{FiberApplyError, ProcessSpec};
    use dreamvm_nif::imports::{
        BeamModuleImportDeclaration, FiberImportHost, FiberProcessImportHost, ImportArgPack,
        ImportError,
    };
    use std::sync::mpsc;

    static UNDEF_INSIDE_REG: BeamModuleImportDeclaration = BeamModuleImportDeclaration {
        module: "undef_inside",
        function: "call",
        arity: 0,
    };
    static MISSING_REG: BeamModuleImportDeclaration = BeamModuleImportDeclaration {
        module: "dream_no_such_fiber_mod",
        function: "missing",
        arity: 0,
    };

    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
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
#[cfg(feature = "fiber")]
fn fiber_and_eval_attribute_body_undef_after_self_delete_as_caught() {
    use dreamvm_host_runtime::{FiberApplyError, ProcessSpec};
    use dreamvm_nif::imports::{
        BeamModuleImportDeclaration, FiberImportHost, FiberProcessImportHost, ImportArgPack,
        ImportError,
    };
    use std::sync::mpsc;

    static SELF_DELETE_REG: BeamModuleImportDeclaration = BeamModuleImportDeclaration {
        module: "self_delete_undef_probe",
        function: "call",
        arity: 0,
    };

    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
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
        node.load_beam_bytes_blocking(beam)
            .expect("reload probe module");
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

#[test]
fn autoloaded_self_deleting_module_undef_is_caught_not_missing_target() {
    use dreamvm_host_runtime::{BoundedEvalError, EntryBudget};
    #[cfg(feature = "fiber")]
    use dreamvm_host_runtime::{FiberApplyError, ProcessSpec};
    #[cfg(feature = "fiber")]
    use dreamvm_nif::imports::BeamModuleImportDeclaration;
    #[cfg(feature = "fiber")]
    use dreamvm_nif::imports::{
        FiberImportHost, FiberProcessImportHost, ImportArgPack, ImportError,
    };
    #[cfg(feature = "fiber")]
    use std::sync::mpsc;

    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let erlc = otp.executable("erlc").expect("pinned erlc");
    let apps = tempfile::tempdir().expect("tempdir for autoload ebin");
    let ebin = apps.path().join("autoload_self_del-0/ebin");
    std::fs::create_dir_all(&ebin).expect("create ebin");

    let stage_mod = |mod_name: &str| {
        let erl_path = ebin.join(format!("{mod_name}.erl"));
        std::fs::write(
            &erl_path,
            format!(
                "-module({mod_name}).\n\
                 -export([call/0]).\n\
                 call() ->\n\
                     erlang:delete_module(?MODULE),\n\
                     erlang:error(undef).\n"
            ),
        )
        .expect("write erl source");
        let compile = std::process::Command::new(&erlc)
            .arg("-o")
            .arg(&ebin)
            .arg(&erl_path)
            .stdin(std::process::Stdio::null())
            .output()
            .expect("run erlc");
        assert!(
            compile.status.success(),
            "erlc failed: {}",
            String::from_utf8_lossy(&compile.stderr)
        );
    };

    stage_mod("auto_sd_eval");
    stage_mod("auto_sd_bounded");
    stage_mod("auto_sd_fiber_eval");
    stage_mod("auto_sd_fiber_apply");
    stage_mod("auto_sd_imp_eval");
    stage_mod("auto_sd_imp_proc");

    // Stage only on the library code path (NEVER preloaded via with_beam_bytes).
    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .library_dir(apps.path()),
    )
    .expect("VM boots");
    let node = vm.node();

    // 1. Direct host eval on first-call autoloaded self-deleting module.
    let eval_res = node.eval_blocking::<OwnedTerm, OwnedTerm>("auto_sd_eval", "call", &[], TIMEOUT);
    assert!(
        matches!(&eval_res, Err(EvalError::Raised { class, reason, .. })
            if class.as_str() == "error" && reason.as_atom() == Some(atom("undef"))),
        "autoloaded self-deleting node eval must surface Raised error:undef, got {eval_res:?}"
    );

    // 2. Bounded host eval on first-call autoloaded self-deleting module.
    let bounded_res = node.eval_bounded_blocking::<OwnedTerm, OwnedTerm>(
        "auto_sd_bounded",
        "call",
        &[],
        EntryBudget {
            max_reductions: 100_000,
            max_idle: TIMEOUT,
        },
    );
    assert!(
        matches!(&bounded_res, Err(BoundedEvalError::Eval(EvalError::Raised { class, reason, .. }))
            if class.as_str() == "error" && reason.as_atom() == Some(atom("undef"))),
        "autoloaded self-deleting bounded eval must surface Raised error:undef, got {bounded_res:?}"
    );

    // 3. Direct built-in `erlang:error(undef)` must also remain Raised, never Undef.
    let direct_bif = node.eval_blocking::<_, OwnedTerm>(
        "erlang",
        "error",
        &[OwnedTerm::from_atom(atom("undef"))],
        TIMEOUT,
    );
    assert!(
        matches!(&direct_bif, Err(EvalError::Raised { class, reason, .. })
            if class.as_str() == "error" && reason.as_atom() == Some(atom("undef"))),
        "erlang:error(undef) must stay Raised, got {direct_bif:?}"
    );

    // 4. All Fiber apply/eval/import paths on first-call autoloaded self-deleting modules.
    #[cfg(feature = "fiber")]
    {
        static IMP_EVAL_REG: BeamModuleImportDeclaration = BeamModuleImportDeclaration {
            module: "auto_sd_imp_eval",
            function: "call",
            arity: 0,
        };
        static IMP_PROC_REG: BeamModuleImportDeclaration = BeamModuleImportDeclaration {
            module: "auto_sd_imp_proc",
            function: "call",
            arity: 0,
        };

        let (tx, rx) = mpsc::channel();
        node.spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            let f_eval =
                fiber.eval::<OwnedTerm, OwnedTerm>("auto_sd_fiber_eval", "call", &[], TIMEOUT);
            let f_apply =
                fiber.apply_caught::<OwnedTerm, OwnedTerm>("auto_sd_fiber_apply", "call", &[]);
            let f_imp_eval =
                fiber.invoke_import_fiber(&IMP_EVAL_REG, ImportArgPack::empty(), TIMEOUT);
            let f_imp_proc = fiber.invoke_process_import(&IMP_PROC_REG, ImportArgPack::empty());
            let f_direct_bif = fiber.apply_caught::<_, OwnedTerm>(
                "erlang",
                "error",
                &[OwnedTerm::from_atom(atom("undef"))],
            );
            let _ = tx.send((f_eval, f_apply, f_imp_eval, f_imp_proc, f_direct_bif));
            Ok(())
        }))
        .expect("fiber starts");

        let (f_eval, f_apply, f_imp_eval, f_imp_proc, f_direct_bif) =
            rx.recv_timeout(TIMEOUT).expect("fiber reports");
        assert!(
            matches!(&f_eval, Err(FiberApplyError::Caught { class, reason, .. })
                if class.as_str() == "error" && reason.as_atom() == Some(atom("undef"))),
            "autoloaded self-deleting fiber.eval must surface Caught error:undef, got {f_eval:?}"
        );
        assert!(
            matches!(&f_apply, Err(FiberApplyError::Caught { class, reason, .. })
                if class.as_str() == "error" && reason.as_atom() == Some(atom("undef"))),
            "autoloaded self-deleting fiber.apply_caught must surface Caught error:undef, got {f_apply:?}"
        );
        assert!(
            matches!(&f_imp_eval, Err(ImportError::Raised(ex))
                if ex.class.as_str() == "error" && ex.reason.as_atom() == Some(atom("undef"))),
            "autoloaded self-deleting invoke_import_fiber must surface Raised, got {f_imp_eval:?}"
        );
        assert!(
            matches!(&f_imp_proc, Err(ImportError::Raised(ex))
                if ex.class.as_str() == "error" && ex.reason.as_atom() == Some(atom("undef"))),
            "autoloaded self-deleting invoke_process_import must surface Raised, got {f_imp_proc:?}"
        );
        assert!(
            matches!(&f_direct_bif, Err(FiberApplyError::Caught { class, reason, .. })
                if class.as_str() == "error" && reason.as_atom() == Some(atom("undef"))),
            "fiber.apply_caught(erlang, error, [undef]) must stay Caught, got {f_direct_bif:?}"
        );
    }

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn spoofed_undef_stacktrace_and_backtrace_depth_one_classify_accurately() {
    use dreamvm_host_runtime::{BoundedEvalError, EntryBudget};
    #[cfg(feature = "fiber")]
    use dreamvm_host_runtime::{FiberApplyError, ProcessSpec};
    #[cfg(feature = "fiber")]
    use dreamvm_nif::imports::BeamModuleImportDeclaration;
    #[cfg(feature = "fiber")]
    use dreamvm_nif::imports::{
        FiberImportHost, FiberProcessImportHost, ImportArgPack, ImportError,
    };
    #[cfg(feature = "fiber")]
    use std::sync::mpsc;

    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let erlc = otp.executable("erlc").expect("pinned erlc");
    let src_dir = tempfile::tempdir().expect("tempdir for erl source");
    let erl_path = src_dir.path().join("spoofed_undef_probe.erl");
    std::fs::write(
        &erl_path,
        "-module(spoofed_undef_probe).\n\
         -export([f/0, set_bt_depth/1]).\n\
         f() ->\n\
             erlang:raise(error, undef, [{?MODULE, f, [], []}]).\n\
         set_bt_depth(N) ->\n\
             erlang:system_flag(backtrace_depth, N).\n",
    )
    .expect("write erl source");
    let compile = std::process::Command::new(&erlc)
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
        std::fs::read(src_dir.path().join("spoofed_undef_probe.beam")).expect("read beam");

    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(beam_bytes),
    )
    .expect("VM boots");
    let node = vm.node();

    // 1. Spoofed `erlang:raise(error, undef, [{?MODULE, f, [], []}])` from an
    //    existing exported function must always classify as Raised/Caught, never Undef.
    let eval_spoof =
        node.eval_blocking::<OwnedTerm, OwnedTerm>("spoofed_undef_probe", "f", &[], TIMEOUT);
    assert!(
        matches!(&eval_spoof, Err(EvalError::Raised { class, reason, .. })
            if class.as_str() == "error" && reason.as_atom() == Some(atom("undef"))),
        "spoofed undef stacktrace in eval_blocking must stay Raised, got {eval_spoof:?}"
    );
    let bounded_spoof = node.eval_bounded_blocking::<OwnedTerm, OwnedTerm>(
        "spoofed_undef_probe",
        "f",
        &[],
        EntryBudget {
            max_reductions: 100_000,
            max_idle: TIMEOUT,
        },
    );
    assert!(
        matches!(&bounded_spoof, Err(BoundedEvalError::Eval(EvalError::Raised { class, reason, .. }))
            if class.as_str() == "error" && reason.as_atom() == Some(atom("undef"))),
        "spoofed undef stacktrace in eval_bounded_blocking must stay Raised, got {bounded_spoof:?}"
    );

    // 2. Clamp `backtrace_depth` to 1 and verify missing targets still classify as Undef.
    let _prev: i64 = node
        .eval_blocking(
            "spoofed_undef_probe",
            "set_bt_depth",
            &[OwnedTerm::from_i64(1)],
            TIMEOUT,
        )
        .expect("set backtrace_depth = 1");

    let eval_missing = node.eval_blocking::<OwnedTerm, OwnedTerm>(
        "dream_missing_bt1_mod",
        "missing",
        &[],
        TIMEOUT,
    );
    assert!(
        matches!(&eval_missing, Err(EvalError::Undef { module, function, arity: 0, .. })
            if module == "dream_missing_bt1_mod" && function == "missing"),
        "missing target with backtrace_depth = 1 in eval_blocking must report Undef, got {eval_missing:?}"
    );
    let bounded_missing = node.eval_bounded_blocking::<OwnedTerm, OwnedTerm>(
        "dream_missing_bt1_mod",
        "missing",
        &[],
        EntryBudget {
            max_reductions: 100_000,
            max_idle: TIMEOUT,
        },
    );
    assert!(
        matches!(&bounded_missing, Err(BoundedEvalError::Eval(EvalError::Undef { module, function, arity: 0, .. }))
            if module == "dream_missing_bt1_mod" && function == "missing"),
        "missing target with backtrace_depth = 1 in eval_bounded_blocking must report Undef, got {bounded_missing:?}"
    );

    #[cfg(feature = "fiber")]
    {
        static SPOOF_REG: BeamModuleImportDeclaration = BeamModuleImportDeclaration {
            module: "spoofed_undef_probe",
            function: "f",
            arity: 0,
        };
        static MISSING_BT1_REG: BeamModuleImportDeclaration = BeamModuleImportDeclaration {
            module: "dream_missing_bt1_mod",
            function: "missing",
            arity: 0,
        };

        let (tx, rx) = mpsc::channel();
        node.spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            let f_eval_spoof =
                fiber.eval::<OwnedTerm, OwnedTerm>("spoofed_undef_probe", "f", &[], TIMEOUT);
            let f_apply_spoof =
                fiber.apply_caught::<OwnedTerm, OwnedTerm>("spoofed_undef_probe", "f", &[]);
            let f_imp_eval_spoof =
                fiber.invoke_import_fiber(&SPOOF_REG, ImportArgPack::empty(), TIMEOUT);
            let f_imp_proc_spoof = fiber.invoke_process_import(&SPOOF_REG, ImportArgPack::empty());
            let f_eval_missing = fiber.eval::<OwnedTerm, OwnedTerm>(
                "dream_missing_bt1_mod",
                "missing",
                &[],
                TIMEOUT,
            );
            let f_apply_missing =
                fiber.apply_caught::<OwnedTerm, OwnedTerm>("dream_missing_bt1_mod", "missing", &[]);
            let f_imp_eval_missing =
                fiber.invoke_import_fiber(&MISSING_BT1_REG, ImportArgPack::empty(), TIMEOUT);
            let f_imp_proc_missing =
                fiber.invoke_process_import(&MISSING_BT1_REG, ImportArgPack::empty());
            let _ = tx.send((
                f_eval_spoof,
                f_apply_spoof,
                f_imp_eval_spoof,
                f_imp_proc_spoof,
                f_eval_missing,
                f_apply_missing,
                f_imp_eval_missing,
                f_imp_proc_missing,
            ));
            Ok(())
        }))
        .expect("fiber starts");

        let (
            f_eval_spoof,
            f_apply_spoof,
            f_imp_eval_spoof,
            f_imp_proc_spoof,
            f_eval_missing,
            f_apply_missing,
            f_imp_eval_missing,
            f_imp_proc_missing,
        ) = rx.recv_timeout(TIMEOUT).expect("fiber reports");

        assert!(
            matches!(&f_eval_spoof, Err(FiberApplyError::Caught { class, reason, .. })
                if class.as_str() == "error" && reason.as_atom() == Some(atom("undef"))),
            "spoofed undef in fiber.eval must stay Caught, got {f_eval_spoof:?}"
        );
        assert!(
            matches!(&f_apply_spoof, Err(FiberApplyError::Caught { class, reason, .. })
                if class.as_str() == "error" && reason.as_atom() == Some(atom("undef"))),
            "spoofed undef in fiber.apply_caught must stay Caught, got {f_apply_spoof:?}"
        );
        assert!(
            matches!(&f_imp_eval_spoof, Err(ImportError::Raised(ex))
                if ex.class.as_str() == "error" && ex.reason.as_atom() == Some(atom("undef"))),
            "spoofed undef in invoke_import_fiber must stay Raised, got {f_imp_eval_spoof:?}"
        );
        assert!(
            matches!(&f_imp_proc_spoof, Err(ImportError::Raised(ex))
                if ex.class.as_str() == "error" && ex.reason.as_atom() == Some(atom("undef"))),
            "spoofed undef in invoke_process_import must stay Raised, got {f_imp_proc_spoof:?}"
        );
        assert!(
            matches!(&f_eval_missing, Err(FiberApplyError::Undef { module, function, arity: 0 })
                if module == "dream_missing_bt1_mod" && function == "missing"),
            "missing target with backtrace_depth = 1 in fiber.eval must report Undef, got {f_eval_missing:?}"
        );
        assert!(
            matches!(&f_apply_missing, Err(FiberApplyError::Undef { module, function, arity: 0 })
                if module == "dream_missing_bt1_mod" && function == "missing"),
            "missing target with backtrace_depth = 1 in fiber.apply_caught must report Undef, got {f_apply_missing:?}"
        );
        assert!(
            matches!(&f_imp_eval_missing, Err(ImportError::Undef { module, function, arity: 0 })
                if module == "dream_missing_bt1_mod" && function == "missing"),
            "missing target with backtrace_depth = 1 in invoke_import_fiber must report Undef, got {f_imp_eval_missing:?}"
        );
        assert!(
            matches!(&f_imp_proc_missing, Err(ImportError::Undef { module, function, arity: 0 })
                if module == "dream_missing_bt1_mod" && function == "missing"),
            "missing target with backtrace_depth = 1 in invoke_process_import must report Undef, got {f_imp_proc_missing:?}"
        );
    }

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
#[cfg(feature = "fiber")]
fn over_arity_fiber_apply_caught_and_eval_preserve_system_limit() {
    use dreamvm_host_runtime::{FiberApplyError, ProcessSpec};
    use std::sync::mpsc;

    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let vm =
        Vm::start_blocking(VmConfig::new().library_dir(otp.root().join("lib"))).expect("VM boots");
    let node = vm.node();
    let long_args = vec![0_i64; 1024];

    let node_res = node.eval_blocking::<i64, OwnedTerm>("erlang", "abs", &long_args, TIMEOUT);
    assert!(
        matches!(&node_res, Err(EvalError::Raised { class, reason, .. })
            if class.as_str() == "error" && reason.as_atom() == Some(atom("system_limit"))),
        "1024-arg eval_blocking must report error:system_limit, got {node_res:?}"
    );

    let (tx, rx) = mpsc::channel();
    let fiber_args = long_args.clone();
    node.spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
        let caught = fiber.apply_caught::<i64, OwnedTerm>("erlang", "abs", &fiber_args);
        let evaled = fiber.eval::<i64, OwnedTerm>("erlang", "abs", &fiber_args, TIMEOUT);
        let _ = tx.send((caught, evaled));
        Ok(())
    }))
    .expect("fiber starts");

    let (caught, evaled) = rx.recv_timeout(TIMEOUT).expect("fiber reports");
    assert!(
        matches!(&caught, Err(FiberApplyError::Caught { class, reason, .. })
            if class.as_str() == "error" && reason.as_atom() == Some(atom("system_limit"))),
        "1024-arg fiber.apply_caught must report Caught(error, system_limit), got {caught:?}"
    );
    assert!(
        matches!(&evaled, Err(FiberApplyError::Caught { class, reason, .. })
            if class.as_str() == "error" && reason.as_atom() == Some(atom("system_limit"))),
        "1024-arg fiber.eval must report Caught(error, system_limit), got {evaled:?}"
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn a_parsed_mfa_with_the_wrong_argument_count_is_an_arity_mismatch() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let target: erly_symbols::Mfa = "erlang:abs/1".parse().expect("mfa");
    let result = vm
        .node()
        .eval_mfa_blocking::<i64, i64>(&target, &[1, 2], Duration::from_secs(5));
    assert!(
        matches!(
            result,
            Err(EvalError::ArityMismatch {
                expected: 1,
                got: 2,
                ..
            })
        ),
        "{result:?}"
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
