#![cfg(feature = "beam")]

//! Boot-script executor integration tests.
//!
//! The tests compile small Erlang modules with the `mise.toml`-pinned OTP and
//! drive them through `BootExecutor`, module loading, process spawning, and
//! scheduler execution. Tests that need `erlc` skip when the pinned toolchain
//! is unavailable; the acceptance environment requires it.

use std::path::{Path, PathBuf};
use std::process::Command;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::{
    BootInstruction, BootScript, KernelProcessEntry as CsKernelProcessEntry,
};
use dreamvm_config::BootMode;
use dreamvm_sched::{BootExecError, BootExecutor, Scheduler};
use dreamvm_term::OwnedTerm;
use erly_etf::Term;
use erly_symbols::Atom;

fn exception_parts(reason: OwnedTerm) -> (Atom, Atom, Vec<Term>) {
    let value = dreamvm_etf::owned_to_etf(reason).expect("project owned caught exception");
    let Term::Tuple(fields) = &value else {
        panic!("caught exception is a tuple");
    };
    let [
        Term::Atom(class),
        Term::Atom(exception),
        Term::List {
            elements: stack,
            tail,
        },
    ] = fields.as_slice()
    else {
        panic!("caught exception retains its class, reason, and stack: {fields:?}");
    };
    assert_eq!(tail.as_ref(), &Term::Nil, "caught stack is a proper list");
    (class.clone(), exception.clone(), stack.clone())
}

/// Preload `otp/lists` into the scheduler's module table. Required by tests
/// that exercise `lists:foldl/3`; the call dispatches through `lists.beam`.
fn preload_otp_lists(sched: &mut Scheduler) {
    use dreamvm_ir::{DreamModule, lower};
    let bytes = dreamvm_test_fixtures::fixture_bytes("otp/lists");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse otp/lists");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower otp/lists");
    sched
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("otp/lists activates");
}

/// Locate `erlc` in the pinned OTP installation.
fn erlc_path() -> Option<PathBuf> {
    let erlc = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .executable("erlc")
        .ok()?;
    erlc.is_file().then_some(erlc)
}

/// Compile a tiny `.erl` source to `<dir>/<name>.beam` via `erlc`.
fn compile(erlc: &Path, dir: &Path, name: &str, src: &str) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl source");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc failed for {name}");
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-boot-executor-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir tmp");
    p
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

/// Build a minimal `BootScript` with the closed instruction set the executor
/// recognises. Tests skip the ETF encode/decode roundtrip: that path is
/// exercised by `dreamvm-code-server::boot`'s own parse tests.
fn make_script(instructions: Vec<BootInstruction>) -> BootScript {
    BootScript {
        name: "boot_executor_test".into(),
        version: "1.0".into(),
        instructions,
    }
}

/// `primLoad` makes a module callable before a later `apply` runs it.
#[test]
fn executor_drives_prim_load_and_apply_end_to_end() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("apply");

    compile(
        &erlc,
        &dir,
        "boot_apply_target",
        "-module(boot_apply_target).\n-export([go/0, complete/0]).\n\
         status() -> init ! {self(),get_status}, receive {init,Status} -> Status end.\n\
         go() -> {starting,{phase,[one,2],<<3>>}} = status(),\n\
           Parent = self(), Pid = spawn(fun() ->\n\
             ok = init:notify_when_started(self()), Parent ! subscribed,\n\
             receive {init,started} -> ok end,\n\
             receive {check,From} ->\n\
               receive {init,started} -> exit(duplicate_notification)\n\
               after 0 -> From ! exactly_once end\n\
             end end),\n\
           true = register(boot_init_subscriber, Pid),\n\
           receive subscribed -> ok end.\n\
         complete() -> {started,{phase,[one,2],<<3>>}} = status(),\n\
           boot_init_subscriber ! {check,self()},\n\
           receive exactly_once -> ok end.\n",
    );

    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut sched = Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
    // spawn/1 is an OTP erlang module wrapper over the process spawn provider.
    let erlang_bytes = dreamvm_test_fixtures::otp_fixture_bytes("erlang")
        .expect("committed pinned erlang wrapper");
    let erlang = dreamvm_loader::parse_beam(erlang_bytes).expect("parse pinned erlang");
    let erlang = dreamvm_ir::lower(&erlang, sched.arc_environment().bifs.bif_table.as_ref())
        .expect("lower pinned erlang wrapper");
    sched
        .activate_portable_module(std::sync::Arc::new(erlang))
        .expect("publish pinned erlang wrapper");
    sched.code_path_mut().add_pathz(dir.clone());
    // This proof invokes the pinned public init notification wrapper, not a
    // hand-constructed substitute for the producer's message protocol.
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let init_path = std::fs::read_dir(otp.root().join("lib"))
        .expect("OTP library directory")
        .map(|entry| entry.expect("OTP library entry").path())
        .find(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("erts-"))
        })
        .expect("pinned ERTS application")
        .join("ebin/init.beam");
    let init_bytes = std::fs::read(init_path).expect("pinned init module");
    let init_repr = dreamvm_loader::parse_beam(&init_bytes).expect("parse pinned init");
    let init_module =
        dreamvm_ir::lower(&init_repr, sched.arc_environment().bifs.bif_table.as_ref())
            .expect("lower pinned init");
    sched
        .activate_portable_module(std::sync::Arc::new(init_module))
        .expect("publish pinned init");
    let relay = make_script(vec![BootInstruction::Apply(
        dreamvm_code_server::ApplyEntry {
            module: atom("dreamvm_user_io"),
            function: atom("ensure_init_relay"),
            args: vec![],
        },
    )]);
    BootExecutor::new(&mut sched)
        .run(&relay)
        .expect("original init relay starts");
    // Embedded mode keeps the post-`kernel_load_completed` `primLoad` eager
    // (mirroring `init.erl::eval_script`'s `prim_load = (Mode == embedded)`).
    // Embedded mode disables post-marker autoload, so `primLoad` itself must
    // make the module callable. The autoload test covers interactive mode.
    sched.set_boot_mode(BootMode::Embedded);

    let script = make_script(vec![
        BootInstruction::PreLoaded(vec![]),
        BootInstruction::KernelLoadCompleted,
        BootInstruction::PrimLoad(vec![atom("boot_apply_target")]),
        BootInstruction::Progress(Term::Tuple(vec![
            Term::Atom(atom("phase")),
            Term::List {
                elements: vec![Term::Atom(atom("one")), Term::SmallInteger(2)],
                tail: Box::new(Term::Nil),
            },
            Term::Binary(vec![3]),
        ])),
        BootInstruction::Apply(dreamvm_code_server::ApplyEntry {
            module: atom("boot_apply_target"),
            function: atom("go"),
            args: vec![],
        }),
    ]);

    BootExecutor::new(&mut sched)
        .with_init_status_lifecycle()
        .run(&script)
        .unwrap_or_else(|error| match error {
            BootExecError::ApplyFailed { reason, .. } => panic!(
                "prim_load must make the later apply callable: {:?}",
                dreamvm_etf::owned_to_etf(reason).expect("project boot apply failure"),
            ),
            error => panic!("prim_load must make the later apply callable: {error:?}"),
        });

    // An auxiliary executor does not replace the completed system lifecycle,
    // even if its script carries a private progress annotation.
    let complete = make_script(vec![
        BootInstruction::Progress(Term::Atom(atom("helper"))),
        BootInstruction::Apply(dreamvm_code_server::ApplyEntry {
            module: atom("boot_apply_target"),
            function: atom("complete"),
            args: vec![],
        }),
    ]);
    BootExecutor::new(&mut sched)
        .run(&complete)
        .expect("actual normal boot completion retains arbitrary progress");

    let _ = std::fs::remove_dir_all(&dir);
}

/// primLoad of a module not on the code path surfaces a typed `PrimLoad` error
/// (NoFile). The boot stops at the failing instruction; subsequent directives
/// do not run.
#[test]
fn executor_surfaces_primload_nofile() {
    let mut sched =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");

    let script = make_script(vec![BootInstruction::PrimLoad(vec![atom(
        "module_that_does_not_exist_anywhere",
    )])]);

    let err = BootExecutor::new(&mut sched).run(&script).unwrap_err();
    match err {
        BootExecError::PrimLoad { module, reason } => {
            assert_eq!(module, "module_that_does_not_exist_anywhere");
            // The boot driver's `code:ensure_loaded(M)` intercept returns
            // `{error, nofile}` on a missing file (matching OTP
            // `code.erl::ensure_loaded/1` which returns the same shape from
            // `code_server::handle_call`); the executor surfaces the reason
            // verbatim from the driver's exit envelope.
            assert_eq!(
                dreamvm_etf::owned_to_etf(reason).expect("project owned nofile reason"),
                Term::Atom(atom("nofile"))
            );
        }
        other => panic!("expected BootExecError::PrimLoad, got {other:?}"),
    }
}

/// An `apply` whose MFA crashes (raises) surfaces a typed `ApplyFailed`. The
/// boot stops at the failing instruction.
#[test]
fn executor_preserves_apply_exception() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("apply-crash");

    compile(
        &erlc,
        &dir,
        "boot_apply_crasher",
        "-module(boot_apply_crasher).\n-export([go/0]).\ngo() -> error(boot_crash_under_test).\n",
    );

    let mut sched =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    sched.code_path_mut().add_pathz(dir.clone());

    let script = make_script(vec![
        BootInstruction::PrimLoad(vec![atom("boot_apply_crasher")]),
        BootInstruction::Apply(dreamvm_code_server::ApplyEntry {
            module: atom("boot_apply_crasher"),
            function: atom("go"),
            args: vec![],
        }),
    ]);

    let err = BootExecutor::new(&mut sched).run(&script).unwrap_err();
    match err {
        BootExecError::ApplyFailed {
            module,
            function,
            arity,
            reason,
        } => {
            assert_eq!(module, "boot_apply_crasher");
            assert_eq!(function, "go");
            assert_eq!(arity, 0);
            let (class, exception, stack): (Atom, Atom, Vec<Term>) = exception_parts(reason);
            assert_eq!(class, atom("error"));
            assert_eq!(exception, atom("boot_crash_under_test"));
            assert!(!stack.is_empty(), "the caught exception retains its stack");
        }
        other => panic!("expected BootExecError::ApplyFailed, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// A closure built in a module that was autoloaded *after* the process
/// entered dispatch must still resolve when invoked via a higher-order
/// BIF (`lists:foldl/3`).
///
/// Only the caller is preloaded. Its first cross-module call autoloads the
/// closure's defining module, then `lists:foldl/3` re-enters dispatch through
/// `apply_fun`. The running process must see the refreshed module table.
#[test]
fn executor_resolves_cross_module_closure_after_autoload() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("xmod-closure-autoload");

    // The holder module: `make_adder(N)` returns a closure of arity 2 that
    // captures `N` in its environment.
    compile(
        &erlc,
        &dir,
        "autoload_holder",
        "-module(autoload_holder).\n\
         -export([make_adder/1]).\n\
         make_adder(N) -> fun(X, Acc) -> X + Acc + N end.\n",
    );

    // The driver module calls autoload_holder (forcing autoload), then folds
    // with the returned closure. lists:foldl/3 is a HoBifEntry -- it
    // re-enters dispatch via apply_fun, which must resolve the closure's
    // defining module against process.module_table.
    compile(
        &erlc,
        &dir,
        "autoload_driver",
        "-module(autoload_driver).\n\
         -export([go/0]).\n\
         go() ->\n\
             F = autoload_holder:make_adder(10),\n\
             %% 0 + (1+10) + (2+10) + (3+10) = 36.\n\
             Result = lists:foldl(F, 0, [1, 2, 3]),\n\
             {ok, Result}.\n",
    );

    let mut sched =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    sched.code_path_mut().add_pathz(dir.clone());
    // Preload lists.beam so the higher-order call resolves outside this
    // fixture-only code path.
    preload_otp_lists(&mut sched);

    // Only the driver is preloaded; the holder must autoload on first use.
    let script = make_script(vec![
        BootInstruction::PrimLoad(vec![atom("autoload_driver")]),
        BootInstruction::Apply(dreamvm_code_server::ApplyEntry {
            module: atom("autoload_driver"),
            function: atom("go"),
            args: vec![],
        }),
    ]);

    let outcome = BootExecutor::new(&mut sched).run(&script);
    assert!(
        outcome.is_ok(),
        "cross-module closure after autoload must see the refreshed process module table; \
         got {outcome:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// An `apply` return value is discarded, including `{error, Reason}`, as in
/// OTP's `init.erl::eval_script` (the `{apply, ...}` arm). Application startup
/// failure reaches the node through `application_controller`, not by inspecting
/// this return value.
#[test]
fn executor_discards_apply_returning_error_tuple() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("apply-returns-error");

    compile(
        &erlc,
        &dir,
        "boot_apply_returns_error",
        "-module(boot_apply_returns_error).\n\
         -export([go/0]).\n\
         go() -> {error, my_specific_reason}.\n",
    );

    let mut sched =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    sched.code_path_mut().add_pathz(dir.clone());

    let script = make_script(vec![
        BootInstruction::PrimLoad(vec![atom("boot_apply_returns_error")]),
        BootInstruction::Apply(dreamvm_code_server::ApplyEntry {
            module: atom("boot_apply_returns_error"),
            function: atom("go"),
            args: vec![],
        }),
    ]);

    BootExecutor::new(&mut sched).run(&script).expect(
        "an apply returning {error, _} must be discarded (OTP init:eval_script \
         semantics), not surfaced as a boot failure",
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// An `apply` whose MFA names a function that does not exist on the loaded
/// module surfaces a precise `ApplyFailed` with an "undef" diagnosis -- not a
/// generic "drained while alive" wedge. (DREAM's `Scheduler::spawn` exits
/// non-resolving entry MFAs synchronously, so the spawned pid is dead before
/// the first `run_one`; the executor must detect that at spawn time.)
#[test]
fn executor_surfaces_undef_from_apply_entry() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("apply-undef");

    // Module exists, but `nonexistent_function/0` does not.
    compile(
        &erlc,
        &dir,
        "boot_apply_undef",
        "-module(boot_apply_undef).\n-export([present/0]).\npresent() -> ok.\n",
    );

    let mut sched =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    sched.code_path_mut().add_pathz(dir.clone());

    let script = make_script(vec![
        BootInstruction::PrimLoad(vec![atom("boot_apply_undef")]),
        BootInstruction::Apply(dreamvm_code_server::ApplyEntry {
            module: atom("boot_apply_undef"),
            function: atom("nonexistent_function"),
            args: vec![],
        }),
    ]);

    let err = BootExecutor::new(&mut sched).run(&script).unwrap_err();
    match err {
        BootExecError::ApplyFailed {
            module,
            function,
            reason,
            ..
        } => {
            assert_eq!(module, "boot_apply_undef");
            assert_eq!(function, "nonexistent_function");
            let (class, exception, _stack): (Atom, Atom, Vec<Term>) = exception_parts(reason);
            assert_eq!(class, atom("error"));
            assert_eq!(exception, atom("undef"));
        }
        other => panic!("expected BootExecError::ApplyFailed, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// A failed `kernelProcess` stops the script before later instructions run.
#[test]
fn kernel_process_failure_stops_subsequent_instructions() {
    let mut sched =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    // No code path; the kernelProcess module is not on disk -> ModuleNotFound.

    let script = make_script(vec![
        BootInstruction::KernelProcess(CsKernelProcessEntry {
            name: atom("kp_will_fail"),
            module: atom("nonexistent_kp_module"),
            function: atom("loop"),
            args: vec![],
        }),
        // This instruction distinguishes the first failure from continued
        // script execution.
        BootInstruction::Apply(dreamvm_code_server::ApplyEntry {
            module: atom("nonexistent_apply_module"),
            function: atom("go"),
            args: vec![],
        }),
    ]);

    let err = BootExecutor::new(&mut sched).run(&script).unwrap_err();
    match err {
        BootExecError::KernelProcess { server, .. } => {
            assert_eq!(server, "kp_will_fail");
        }
        other => {
            panic!("expected BootExecError::KernelProcess from the first failure, got {other:?}")
        }
    }
}

/// `kernelProcess` directives drive the start MFA and validate the result
/// is `{ok, Pid}` / `{ok, Pid, _Info}` / `Pid` -- the same shape OTP's
/// `init.erl::start_in_kernel/5` checks. Registration is the started MFA's
/// own responsibility (gen_server's `{local, Name}` start arg, or an explicit
/// `register/2` inside the start MFA itself); the boot driver does not
/// double-register.
///
/// The `start_link`-shaped MFA used here spawns a long-lived child, registers
/// the child under the server name itself (OTP's `gen_server:start_link(
/// {local, Name}, ...)` does the equivalent internally), and returns
/// `{ok, ChildPid}`. The boot driver returning normally + the registered
/// name resolving to a live pid is the observable success shape.
#[test]
fn kernel_process_accepts_a_self_registered_child() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("kproc");

    compile(
        &erlc,
        &dir,
        "boot_kp_target",
        "-module(boot_kp_target).\n\
         -export([start_link/0, child/0]).\n\
         start_link() ->\n\
             Pid = spawn(boot_kp_target, child, []),\n\
             true = register(kp_under_test, Pid),\n\
             {ok, Pid}.\n\
         child() -> receive _ -> child() end.\n",
    );

    let mut sched =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    sched.code_path_mut().add_pathz(dir.clone());

    let script = make_script(vec![
        BootInstruction::PrimLoad(vec![atom("boot_kp_target")]),
        BootInstruction::KernelProcess(CsKernelProcessEntry {
            name: atom("kp_under_test"),
            module: atom("boot_kp_target"),
            function: atom("start_link"),
            args: vec![],
        }),
    ]);

    BootExecutor::new(&mut sched)
        .run(&script)
        .expect("kernelProcess start MFA must succeed");

    // The start MFA self-registered the child under `kp_under_test`; that
    // mirrors a gen_server `{local, Name}` registration. The boot driver only
    // validates the return value.
    let server_idx = sched
        .atom_table()
        .intern("kp_under_test")
        .expect("intern kp_under_test");
    let resolved = sched
        .test_with_resident_ops(|residents| residents.whereis_name(&server_idx))
        .expect("the start MFA must self-register `kp_under_test`");
    let pid = match resolved {
        dreamvm_process::RegName::Pid(p) => p,
        other => panic!("expected RegName::Pid, got {other:?}"),
    };
    assert!(
        sched.test_contains_resident(&pid),
        "the registered pid (the child returned via {{ok, ChildPid}}) \
         must still be alive in the resident Store"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// `dreamvm_user_io` is pre-loaded as an embedded module; a synthetic
/// `kernelProcess` boot directive invoking `dreamvm_user_io:start_link/0`
/// registers a live process as `user`.
///
/// This pins the no-TTY boot contract: `whereis(user)` returns a live pid
/// after the boot directive runs.
///
/// No erlc required: `dreamvm_user_io.beam` and the pinned OTP `lists.beam`
/// dependency are committed fixtures. The scheduler embeds the I/O module;
/// this test activates `lists` before the boot directive.
///
/// OTP source authority:
///   `lib/kernel/src/user_sup.erl::start_user/3` -- calls the module, then
///   `wait_for_user_p` polls `whereis(user)` until a pid is registered.
///   `lib/kernel/src/user_sup.erl::check_flags/3` -- `{user, [User]}` arm
///   calls `{list_to_atom(User), start, []}`.
#[test]
fn dreamvm_user_io_kernel_process_registers_user() {
    let mut sched =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");

    // default_opts/0 uses the genuine OTP lists:keystore/4 wrapper.
    preload_otp_lists(&mut sched);

    // Both current modules are admitted before the kernelProcess directive.
    let script = make_script(vec![BootInstruction::KernelProcess(CsKernelProcessEntry {
        name: atom("user"),
        module: atom("dreamvm_user_io"),
        function: atom("start_link"),
        args: vec![],
    })]);

    BootExecutor::new(&mut sched)
        .run(&script)
        .expect("dreamvm_user_io:start_link/0 must succeed as a kernelProcess");

    // `dreamvm_user_io:start_link/0` calls `register(user, Pid)` internally.
    // Verify that `user` is now registered and the pid is alive.
    let user_idx = sched.atom_table().intern("user").expect("intern user");
    let resolved = sched
        .test_with_resident_ops(|residents| residents.whereis_name(&user_idx))
        .expect("`user` must be registered after dreamvm_user_io:start_link/0");
    let pid = match resolved {
        dreamvm_process::RegName::Pid(p) => p,
        other => panic!("expected RegName::Pid for `user`, got {other:?}"),
    };
    assert!(
        sched.test_contains_resident(&pid),
        "the `user` process must be alive in the resident Store"
    );
}
