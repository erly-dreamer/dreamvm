#![cfg(feature = "beam")]

//! BEAM-compat: spawning a process whose entry MFA is a native BIF must run
//! the BIF and exit `normal`, not exit `undef`.
//!
//! ## Compatibility surface
//!
//! `spawn(erlang, send, [Pid, Msg])` (and analogous calls where the target
//! M:F/A is a registered native BIF) must:
//!
//! 1. Actually execute the BIF (so the send DELIVERS the message).
//! 2. Exit the child `normal` (the BIF return value is discarded by OTP's
//!    `spawn_init`).
//!
//! `drain_spawn_intents` now recognizes every native dispatch table and gives
//! the child a one-frame `CallExt` + `Return` trampoline. Native results,
//! exceptions, traps, bounded CPU continuations, mailbox awaits, and
//! higher-order callback continuations therefore use the ordinary interpreter
//! path. This mirrors OTP's `spawn_init({M,F,A}) -> apply(M, F, A)` path instead
//! of entering the `nif_error` stub stored in a preloaded module's `.beam` body.
//!
//! ## Differential anchor (OTP 29.0.5, verified live)
//!
//! ```text
//! % spawn(erlang, send, [Self, hello]) -- process-context BIF:
//! Self = self(),
//! {Child, Ref} = erlang:spawn_monitor(erlang, send, [Self, hello]),
//! receive hello -> ok end,          % message delivered by child
//! {'DOWN', Ref, process, Child, normal}  % child exits normal
//!
//! % spawn(erlang, is_atom, [foo]) -- context-free BIF:
//! {_, Ref2} = erlang:spawn_monitor(erlang, is_atom, [foo]),
//! {'DOWN', Ref2, process, _, normal}   % child exits normal
//!
//! % spawn(no_mod, no_fun, []) -- genuine undef:
//! {_, Ref3} = erlang:spawn_monitor(no_mod, no_fun, []),
//! {'DOWN', Ref3, process, _, {undef, [{no_mod, no_fun, [], []}]}}
//! ```
//!
//! Skips cleanly when the `mise`-pinned OTP 29.0.5 `erlc` is absent.

use std::path::{Path, PathBuf};
use std::process::Command;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_bif_traits::{
    BifArgs, BifCostModel, BifRegistration, BifVisibility, NativeCall, NativeOutcome,
};
use dreamvm_error::{
    Class, MailboxAwaitStart, MailboxMessagePath, MailboxMessageResumeContext,
    MailboxResumeContext, MailboxResumeDisposition, MailboxResumeRecipe, ResumeFailure,
    TrapCompletion,
};
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{RegionSetTermBuildRejection, TermBuildRootCohort, TermBuilder};
use erly_etf::Term as EtfTerm;

fn erlc_path() -> Option<PathBuf> {
    let erlc = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .executable("erlc")
        .ok()?;
    erlc.is_file().then_some(erlc)
}

fn escript_path() -> Option<PathBuf> {
    let escript = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .executable("escript")
        .ok()?;
    escript.is_file().then_some(escript)
}

fn compile(erlc: &Path, dir: &Path, name: &str, src: &str) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl");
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
        "dreamvm-spawn-into-bif-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir");
    p
}

/// Build a scheduler, register `<caller>.beam`, spawn `caller:run()`, drive to
/// completion, return the entry pid's exit value.
fn drive_caller(dir: &Path, caller: &str) -> EtfTerm {
    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
    drive_caller_with_bifs(dir, caller, BifTable::new())
}

fn drive_caller_with_bifs(dir: &Path, caller: &str, mut bifs: BifTable) -> EtfTerm {
    bifs.extend_process_bif_resolver();
    let mut sched = Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
    for name in ["erlang", "lists"] {
        let bytes =
            dreamvm_test_fixtures::otp_fixture_bytes(name).expect("committed pinned OTP module");
        let repr = dreamvm_loader::parse_beam(bytes).expect("parse pinned module");
        let module = lower(&repr, &BifTable::new()).expect("lower pinned module");
        sched
            .activate_portable_module(std::sync::Arc::new(module))
            .expect("activate pinned module");
    }
    sched.code_path_mut().add_pathz(dir.to_path_buf());

    let bytes = std::fs::read(dir.join(format!("{caller}.beam"))).expect("read caller .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse caller");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower caller");
    let module = sched
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate exact caller owner");

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    for _ in 0..20_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if pid == entry => {
                return dreamvm_etf::owned_to_etf(value).expect("project owned exit result");
            }
            RunResult::Exception(pid, err) if pid == entry => {
                if let dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception) = err {
                    let (class, flags, reason, stacktrace) = exception.into_parts();
                    let reason =
                        dreamvm_etf::owned_to_etf(reason).expect("project owned exception reason");
                    let stacktrace = dreamvm_etf::owned_to_etf(stacktrace)
                        .expect("project owned exception stacktrace");
                    panic!(
                        "entry raised: class={class:?} flags={flags:?} reason={reason:?} stacktrace={stacktrace:?}"
                    );
                }
                panic!("entry raised: {err:?}")
            }
            // A spawned native continuation can leave every BEAM task parked
            // for a slot while its trap or mailbox event is pending. The real
            // scheduler loop parks and drives another slot; mirror that here.
            RunResult::Drained => std::thread::sleep(std::time::Duration::from_millis(1)),
            _ => {}
        }
    }
    panic!("entry did not reach a terminal state in 20000 slots")
}

fn trapping_spawn_target<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let mut first_poll = true;
    NativeOutcome::TrapFuture(Box::pin(std::future::poll_fn(move |_cx| {
        if std::mem::take(&mut first_poll) {
            std::task::Poll::Pending
        } else {
            std::task::Poll::Ready(TrapCompletion::Resume(dreamvm_error::resume::raise_build(
                Class::Exit,
                |builder| {
                    let reason = builder.atom(erly_symbols::Atom::known("trap_completed"))?;
                    builder.select_result(reason)
                },
            )))
        }
    })))
}

struct AwaitRecipe;
fn await_failed<'build>(
    builder: &mut TermBuilder<'build>,
    roots: TermBuildRootCohort<'build>,
) -> Result<(), RegionSetTermBuildRejection> {
    assert!(roots.is_empty());
    let result = builder.atom(erly_symbols::Atom::known("await_failed"))?;
    builder.select_result(result)
}
impl MailboxResumeRecipe for AwaitRecipe {
    fn resume_message(
        self: Box<Self>,
        context: &mut MailboxMessageResumeContext<'_>,
    ) -> Result<MailboxResumeDisposition, ResumeFailure> {
        context.return_message_role(self, MailboxMessagePath::tuple(1))
    }
    fn resume_timed_out(
        self: Box<Self>,
        context: &mut MailboxResumeContext<'_>,
    ) -> Result<MailboxResumeDisposition, ResumeFailure> {
        context.return_rootless(self, await_failed)
    }
    fn resume_interrupted(
        self: Box<Self>,
        context: &mut MailboxResumeContext<'_>,
    ) -> Result<MailboxResumeDisposition, ResumeFailure> {
        context.return_rootless(self, await_failed)
    }
}
fn awaiting_spawn_target<'call>(
    _call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let target = args
        .with_term_ref(0, |target| target.with_pid(Clone::clone))
        .expect("target argument")
        .expect("target PID projection")
        .expect("target PID");
    NativeOutcome::MailboxAwaitStart(MailboxAwaitStart::new(
        target,
        Some(2_000),
        Box::new(AwaitRecipe),
    ))
}
fn continuation_bifs() -> BifTable {
    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
    let mut table = BifTable::new();
    table.extend_entries(
        [
            (
                "trap",
                0,
                trapping_spawn_target as dreamvm_bif_traits::BifFn,
            ),
            (
                "await",
                1,
                awaiting_spawn_target as dreamvm_bif_traits::BifFn,
            ),
        ]
        .map(|(function, arity, func)| BifRegistration {
            module: "test_spawn_target",
            function,
            arity,
            func,
            cost_model: BifCostModel::Constant(1),
            cost_metadata: dreamvm_bif_traits::BifCostMetadata::legacy(),
            capability: None,
            visibility: BifVisibility::Public,
            native_impl: env!("CARGO_PKG_NAME"),
            origin: module_path!(),
        }),
    );
    table
}
fn atom_str(t: &EtfTerm) -> String {
    match t {
        EtfTerm::Atom(a) => a.as_str().to_owned(),
        other => panic!("expected atom, got {other:?}"),
    }
}

fn otp_oracle_etf(escript: &Path, dir: &Path, module: &str) -> Vec<u8> {
    let script = dir.join("spawn_bif_oracle.escript");
    let output = dir.join("spawn_bif_oracle.etf");
    std::fs::write(
        &script,
        format!(
            "#!/usr/bin/env escript\n\
             main([Ebin, Output]) ->\n\
                 true = code:add_patha(Ebin),\n\
                 ok = file:write_file(Output, {module}:run()).\n"
        ),
    )
    .expect("write oracle escript");
    let result = Command::new(escript)
        .arg(&script)
        .arg(dir)
        .arg(&output)
        .output()
        .expect("spawn OTP oracle");
    assert!(
        result.status.success(),
        "OTP spawn-target oracle failed:\n{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    std::fs::read(output).expect("read OTP oracle ETF")
}

/// `spawn_monitor(erlang, send, [self(), hello])`:
///
/// - The child is a process-context BIF (`wants_process = true`).
/// - The BIF delivers `hello` to the parent's mailbox.
/// - The child exits `normal` (BIF return value is discarded by OTP's
///   `spawn_init`).
///
/// Before the fix: child exited `{undefined, []}` (jumped into
/// `nif_error(undefined)` stub); `hello` was never delivered.
///
/// The parent blocks on `receive hello` then on the `{'DOWN', Ref, ...}`.
/// A regression on the delivery side leaves the first `receive` unsatisfied
/// -> `no_message`. A regression on the exit-reason side gives `no_down` or a
/// non-`normal` DOWN reason.
#[test]
fn spawn_into_process_bif_send_delivers_message_and_exits_normal() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("send");

    compile(
        &erlc,
        &dir,
        "spawn_bif_send",
        "-module(spawn_bif_send).\n\
         -export([run/0]).\n\
         run() ->\n\
             Self = self(),\n\
             {_Child, Ref} = erlang:spawn_monitor(erlang, send, [Self, hello]),\n\
             Msg = receive\n\
                       hello -> delivered\n\
                   after 2000 -> no_message\n\
                   end,\n\
             Down = receive\n\
                        {'DOWN', Ref, process, _, Why} -> {down, Why}\n\
                    after 2000 -> no_down\n\
                    end,\n\
             {Msg, Down}.\n",
    );

    let value = drive_caller(&dir, "spawn_bif_send");
    let EtfTerm::Tuple(elems) = &value else {
        panic!("expected {{Msg, Down}} 2-tuple, got {value:?}");
    };
    assert_eq!(elems.len(), 2, "expected 2-tuple, got {value:?}");

    assert_eq!(
        atom_str(&elems[0]),
        "delivered",
        "erlang:send/2 BIF must deliver the message; got {:?} -- \
         pre-fix DREAM jumped into the nif_error stub and the message was never sent",
        elems[0]
    );

    let EtfTerm::Tuple(down) = &elems[1] else {
        panic!(
            "Down not a tuple: got {:?} -- the monitor DOWN was not delivered",
            elems[1]
        );
    };
    assert_eq!(atom_str(&down[0]), "down", "expected {{down, Reason}}");
    assert_eq!(
        atom_str(&down[1]),
        "normal",
        "BIF-entry child must exit `normal`; pre-fix got `{{undefined, []}}` \
         from the nif_error stub body"
    );
}

/// `spawn_monitor(erlang, is_atom, [foo])`:
///
/// - The child is a context-free BIF (plain `BifTable` entry, no
///   `wants_process`).
/// - The BIF returns `true`; the return value is discarded.
/// - The child exits `normal`.
///
/// Exercises a plain `BifTable` target in contrast to the process-aware target
/// above; both enter through the same interpreter trampoline.
#[test]
fn spawn_into_context_free_bif_exits_normal() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("is_atom");

    compile(
        &erlc,
        &dir,
        "spawn_bif_is_atom",
        "-module(spawn_bif_is_atom).\n\
         -export([run/0]).\n\
         run() ->\n\
             {_Child, Ref} = erlang:spawn_monitor(erlang, is_atom, [foo]),\n\
             receive\n\
                 {'DOWN', Ref, process, _, Why} -> {down, Why}\n\
             after 2000 -> no_down\n\
             end.\n",
    );

    let value = drive_caller(&dir, "spawn_bif_is_atom");
    let EtfTerm::Tuple(down) = &value else {
        panic!("expected {{down, Reason}}, got {value:?}");
    };
    assert_eq!(atom_str(&down[0]), "down", "expected {{down, Reason}}");
    assert_eq!(
        atom_str(&down[1]),
        "normal",
        "context-free BIF entry child must exit `normal`, got {:?}",
        down[1]
    );
}

/// A trapping BIF used as an MFA spawn target must keep the child alive until
/// its future resolves. The future raises `exit:trap_completed`; observing that
/// exact DOWN reason proves the future was not discarded as an immediate
/// successful return.
#[test]
fn spawn_into_trapping_bif_resumes_before_child_exit() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("trap");
    compile(
        &erlc,
        &dir,
        "spawn_bif_trap",
        "-module(spawn_bif_trap).\n\
         -export([run/0]).\n\
         run() ->\n\
             {_Child, Ref} = erlang:spawn_monitor(test_spawn_target, trap, []),\n\
             receive\n\
                 {'DOWN', Ref, process, _, Why} -> {down, Why}\n\
             after 2000 -> no_down\n\
             end.\n",
    );

    let value = drive_caller_with_bifs(&dir, "spawn_bif_trap", continuation_bifs());
    let EtfTerm::Tuple(down) = &value else {
        panic!("expected {{down, trap_completed}}, got {value:?}");
    };
    assert_eq!(atom_str(&down[0]), "down");
    assert_eq!(atom_str(&down[1]), "trap_completed");
}

/// A spawned child must retain its native selective receive until the selected
/// target PID replies through the scheduler-owned reply alias. Direct native
/// entry must report normal only after that reply. A second BEAM wrapper
/// exits with `await_completed` only after the await returns `reply`, proving
/// the continuation completes before the exact child monitor reports its exit.
#[test]
fn spawn_into_mailbox_awaiting_bif_resumes_before_child_exit() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("await");
    compile(
        &erlc,
        &dir,
        "spawn_bif_await",
        "-module(spawn_bif_await).\n\
         -export([run/0, child/1]).\n\
         child(Target) -> reply = test_spawn_target:await(Target), exit(await_completed).\n\
         run() ->\n\
             Target = self(),\n\
             {Direct, DirectRef} = erlang:spawn_monitor(test_spawn_target, await, [Target]),\n\
             receive\n\
                 {system, {Direct, [alias | DirectAlias]}, get_state} ->\n\
                     receive {'DOWN', DirectRef, process, Direct, Premature} -> exit({premature_exit, Premature}) after 0 -> ok end,\n\
                     DirectAlias ! {DirectAlias, reply}\n\
             after 2000 -> exit(no_direct_request) end,\n\
             receive {'DOWN', DirectRef, process, Direct, normal} -> ok after 2000 -> exit(no_direct_normal_down) end,\n\
             {Child, Ref} = erlang:spawn_monitor(?MODULE, child, [Target]),\n\
             receive {system, {_Caller, [alias | Alias]}, get_state} -> Alias ! {Alias, reply} after 2000 -> no_request end,\n\
             receive\n\
                 {'DOWN', Ref, process, Child, Why} -> {down, Why}\n\
             after 2000 -> no_down\n\
             end.\n",
    );

    let value = drive_caller_with_bifs(&dir, "spawn_bif_await", continuation_bifs());
    let EtfTerm::Tuple(down) = &value else {
        panic!("expected {{down, await_completed}}, got {value:?}");
    };
    assert_eq!(atom_str(&down[0]), "down");
    assert_eq!(atom_str(&down[1]), "await_completed");
}

/// A higher-order native BIF used as the entry MFA must retain its interpreter
/// callback frame until every callback and the outer BIF complete. The child
/// calls `lists:filtermap/2`; each callback reports to the parent, then the
/// parent records the monitor reason. Returning `term_to_binary/1` lets this
/// test compare the complete observable result byte-for-byte with pinned OTP.
#[test]
fn spawn_into_higher_order_bif_matches_otp() {
    let (Some(erlc), Some(escript)) = (erlc_path(), escript_path()) else {
        eprintln!("skipping: mise OTP 29.0.5 erlc/escript not installed");
        return;
    };
    let dir = unique_tmpdir("higher_order");
    compile(
        &erlc,
        &dir,
        "spawn_bif_higher_order",
        "-module(spawn_bif_higher_order).\n\
         -export([run/0]).\n\
         run() ->\n\
             Self = self(),\n\
             Report = fun(Item) -> Self ! {seen, Item}, {true, Item} end,\n\
             {Child, Ref} = erlang:spawn_monitor(lists, filtermap,\n\
                                                  [Report, [first, second, third]]),\n\
             First = receive {seen, first} -> first after 1000 -> missing_first end,\n\
             Second = receive {seen, second} -> second after 1000 -> missing_second end,\n\
             Third = receive {seen, third} -> third after 1000 -> missing_third end,\n\
             Why = receive\n\
                       {'DOWN', Ref, process, Child, Reason} -> Reason\n\
                   after 1000 -> no_down\n\
                   end,\n\
             erlang:term_to_binary({[First, Second, Third], Why}).\n",
    );

    let otp = otp_oracle_etf(&escript, &dir, "spawn_bif_higher_order");
    let dream = drive_caller(&dir, "spawn_bif_higher_order");
    let EtfTerm::Binary(bytes) = &dream else {
        panic!("DREAM oracle must return an ETF binary, got {dream:?}")
    };
    assert_eq!(
        bytes.as_slice(),
        otp.as_slice(),
        "spawned HO BIF diverged from OTP"
    );

    let _ = std::fs::remove_dir_all(dir);
}

/// `spawn_monitor(no_mod, no_fun, [])`:
///
/// A genuinely absent MFA must still exit `undef` with the OTP stacktrace
/// shape -- the BIF-entry intercept must not swallow real undef cases.
/// Regression guard: the fix must not change the behaviour for non-BIF MFAs.
#[test]
fn spawn_into_genuine_undef_still_exits_undef() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("undef");

    compile(
        &erlc,
        &dir,
        "spawn_genuine_undef",
        "-module(spawn_genuine_undef).\n\
         -export([run/0]).\n\
         run() ->\n\
             {_Child, Ref} = erlang:spawn_monitor(no_mod, no_fun, []),\n\
             receive\n\
                 {'DOWN', Ref, process, _, Why} -> {down, Why}\n\
             after 2000 -> no_down\n\
             end.\n",
    );

    let value = drive_caller(&dir, "spawn_genuine_undef");
    let EtfTerm::Tuple(down) = &value else {
        panic!("expected {{down, Reason}}, got {value:?}");
    };
    assert_eq!(atom_str(&down[0]), "down");

    // The reason must be the OTP undef shape, NOT `normal`.
    let reason = &down[1];
    let EtfTerm::Tuple(t) = reason else {
        panic!("reason not a tuple, got {reason:?} -- expected {{undef, [...]}}");
    };
    assert_eq!(t.len(), 2, "undef reason is a 2-tuple");
    assert_eq!(
        atom_str(&t[0]),
        "undef",
        "non-existent MFA must exit `undef`, not `normal`; \
         the BIF-intercept must not mis-fire for absent modules"
    );
}

/// `spawn_monitor(SameModule, child, [])` where `child/0` is a real bytecode
/// function. Regression guard: the BIF-entry intercept must not prevent a
/// normal user-function spawn from executing.
#[test]
fn spawn_into_user_bytecode_function_still_works() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("user_fn");

    compile(
        &erlc,
        &dir,
        "spawn_user_fn",
        "-module(spawn_user_fn).\n\
         -export([run/0, child/0]).\n\
         child() -> ok.\n\
         run() ->\n\
             {_Child, Ref} = erlang:spawn_monitor(spawn_user_fn, child, []),\n\
             receive\n\
                 {'DOWN', Ref, process, _, Why} -> {down, Why}\n\
             after 2000 -> no_down\n\
             end.\n",
    );

    let value = drive_caller(&dir, "spawn_user_fn");
    let EtfTerm::Tuple(down) = &value else {
        panic!("expected {{down, normal}}, got {value:?}");
    };
    assert_eq!(atom_str(&down[0]), "down");
    assert_eq!(
        atom_str(&down[1]),
        "normal",
        "spawn into a user bytecode function must still exit normal after the BIF-intercept fix"
    );
}
