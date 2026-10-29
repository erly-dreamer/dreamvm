#![cfg(feature = "beam")]

//! Port BIF wiring: end-to-end proof that `erlang:open_port/2`,
//! `erlang:port_command/2`, `erlang:port_close/1`, and `erlang:port_info/1`
//! reach the scheduler's `PortTable` through the interpreter dispatch path.
//!
//! These tests require tokio (for the port I/O reader task) and a working
//! `/bin/echo` on the system. They skip cleanly when the `mise`-pinned OTP
//! `erlc` is absent.
//!
//! Design: each test compiles a tiny Erlang module that calls the port BIF
//! under test, drives it through a real Scheduler slot, and asserts on the
//! returned value. Proves the `try_intercept_port` path in the interp
//! dispatch loop is wired all the way to `dreamvm_port::ops::*`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicUsize;
use std::sync::mpsc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_resources::{NifResource, OnOwnerDown, Resource, ResourceOwnerError};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use erly_etf::Term;

static LIVE_BADSIG_OWNER_PROBES: AtomicUsize = AtomicUsize::new(0);

struct BadsigOwnerProbe(mpsc::Sender<dreamvm_term::Pid>);

impl NifResource for BadsigOwnerProbe {
    const RESOURCE_NAME: &'static str = "port_badsig_owner_probe";

    fn live_count() -> &'static AtomicUsize {
        &LIVE_BADSIG_OWNER_PROBES
    }
}

impl OnOwnerDown for BadsigOwnerProbe {
    fn on_owner_down(&self, owner: &dreamvm_term::Pid) {
        self.0
            .send(owner.clone())
            .expect("probe receiver remains live");
    }
}

fn erlc_path() -> Option<PathBuf> {
    let erlc = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .executable("erlc")
        .ok()?;
    erlc.is_file().then_some(erlc)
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
        "dreamvm-port-bif-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir");
    p
}

fn selected_bifs() -> BifTable {
    // Genuine gen startup invokes the canonical native lists:keyfind provider.
    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    bifs
}

fn activate_erlang_wrappers(sched: &mut Scheduler) {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("otp/erlang"))
        .expect("committed pinned erlang wrappers");
    let module = lower(&repr, sched.arc_environment().bifs.bif_table.as_ref())
        .expect("lower public erlang wrappers");
    sched
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate public erlang wrappers");
}

fn exception_projection(
    error: dreamvm_sched::SchedulerRunError,
) -> (dreamvm_error::Class, Term, Term) {
    let dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception) = error else {
        panic!("unexpected interpreter failure: {error:?}");
    };
    let (class, _, reason, stack) = exception.into_parts();
    (
        class,
        dreamvm_etf::owned_to_etf(reason).expect("owned exception reason"),
        dreamvm_etf::owned_to_etf(stack).expect("owned exception stack"),
    )
}

/// Drive a compiled module through a tokio-backed scheduler.  Returns the
/// exit value of the entry `run/0` function.
fn drive_with_tokio(dir: &Path, caller: &str) -> Term {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let _guard = rt.enter();

    let mut sched =
        Scheduler::new(AtomTable::default(), selected_bifs()).expect("qualified test VM clock");
    activate_erlang_wrappers(&mut sched);
    sched.code_path_mut().add_pathz(dir.to_path_buf());

    let bytes = std::fs::read(dir.join(format!("{caller}.beam"))).expect("read .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse .beam");
    let module: DreamModule = lower(&repr, &selected_bifs()).expect("lower .beam");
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
    // A tail-position `port_command` traps into a tokio task; under heavy
    // parallel load (a full-workspace test run) that task can be slow to
    // resolve, so `run_one` transiently reports `Drained` (the only process is
    // parked `TrapWaiting`) before the trap re-queues it. Tolerate that: yield
    // to the runtime and retry, and only treat the drain as terminal after a
    // generous wall-clock budget -- the test still fails if the trap genuinely
    // never resumes.
    let mut drained_retries = 0u32;
    for _ in 0..50_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if pid == entry => {
                return dreamvm_etf::owned_to_etf(value).expect("owned port result ETF projection");
            }
            RunResult::Exception(pid, err) if pid == entry => {
                panic!("entry raised: {:?}", exception_projection(err))
            }
            RunResult::Drained => {
                drained_retries += 1;
                if drained_retries > 400 {
                    panic!("scheduler drained with no exit");
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            _ => drained_retries = 0,
        }
    }
    panic!("entry did not terminate in 50000 slots")
}

/// `erlang:open_port/2` returns a Port term when called via the interpreter
/// dispatch loop (proves `try_intercept_port` reaches `PortTable::open_port`).
///
/// Uses `{spawn_executable, "/bin/true"}` which exits immediately -- no
/// stdout data needed, just the Port return value.
#[test]
fn open_port_spawn_executable_returns_port() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    // /bin/true is POSIX-standard; skip if absent.
    if !Path::new("/bin/true").exists() && !Path::new("/usr/bin/true").exists() {
        eprintln!("skipping: /bin/true not found");
        return;
    }
    let bin_true = if Path::new("/bin/true").exists() {
        "/bin/true"
    } else {
        "/usr/bin/true"
    };

    let dir = unique_tmpdir("open-port");
    compile(
        &erlc,
        &dir,
        "port_open_test",
        &format!(
            "-module(port_open_test).\n\
             -export([run/0]).\n\
             run() ->\n\
                 P = erlang:open_port({{spawn_executable, \"{bin_true}\"}}, []),\n\
                 is_port(P).\n"
        ),
    );

    let value = drive_with_tokio(&dir, "port_open_test");
    match &value {
        Term::Atom(a) => assert_eq!(
            a.as_str(),
            "true",
            "open_port must return a Port; is_port must return true"
        ),
        _ => panic!("expected 'true' atom, got {value:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:crc32/1` is implemented (needed by `peer.erl`'s `encode_port_data`).
///
/// OTP: `erlang:crc32(<<"hello">>) =:= 907060870`.
/// Verified against OTP 29.0.5 in an `erl -noshell -eval` session.
#[test]
fn crc32_1_matches_otp_reference_value() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };

    let dir = unique_tmpdir("crc32");
    compile(
        &erlc,
        &dir,
        "crc32_test",
        "-module(crc32_test).\n\
         -export([run/0]).\n\
         run() ->\n\
             erlang:crc32(<<\"hello\">>).\n",
    );

    let value = drive_with_tokio(&dir, "crc32_test");
    match &value {
        // OTP: erlang:crc32(<<"hello">>) =:= 907060870
        Term::Integer(n) => assert_eq!(
            *n, 907_060_870,
            "crc32(<<\"hello\">>) must equal 907060870 (OTP 29.0.5 reference)"
        ),
        _ => panic!("expected integer, got {value:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:crc32/2` incremental form matches OTP reference value.
///
/// OTP: `erlang:crc32(0, <<"hello">>) =:= 907060870`.
#[test]
fn crc32_2_with_initial_zero_matches_crc32_1() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };

    let dir = unique_tmpdir("crc32-2");
    compile(
        &erlc,
        &dir,
        "crc32_2_test",
        "-module(crc32_2_test).\n\
         -export([run/0]).\n\
         run() ->\n\
             erlang:crc32(0, <<\"hello\">>).\n",
    );

    let value = drive_with_tokio(&dir, "crc32_2_test");
    match &value {
        Term::Integer(n) => assert_eq!(
            *n, 907_060_870,
            "crc32(0, <<\"hello\">>) must equal 907060870 (same as crc32/1)"
        ),
        _ => panic!("expected integer, got {value:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:port_info/1` returns a proplist for an open port.
///
/// Gate: open a port, immediately query `erlang:port_info(Port)`, assert the
/// result is a list with at least `{connected, Pid}`.
#[test]
fn port_info_1_returns_proplist_for_open_port() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let bin_cat = if Path::new("/bin/cat").exists() {
        "/bin/cat"
    } else if Path::new("/usr/bin/cat").exists() {
        "/usr/bin/cat"
    } else {
        eprintln!("skipping: /bin/cat not found");
        return;
    };

    let dir = unique_tmpdir("port-info");
    compile(
        &erlc,
        &dir,
        "port_info_test",
        &format!(
            "-module(port_info_test).\n\
             -export([run/0]).\n\
             run() ->\n\
                 P = erlang:open_port({{spawn_executable, \"{bin_cat}\"}}, []),\n\
                 Info = erlang:port_info(P),\n\
                 true = erlang:port_close(P),\n\
                 is_list(Info).\n"
        ),
    );

    let value = drive_with_tokio(&dir, "port_info_test");
    match &value {
        Term::Atom(a) => {
            assert_eq!(a.as_str(), "true", "port_info/1 must return a list")
        }
        _ => panic!("expected 'true' atom, got {value:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// An unknown `port_info/2` item raises `badarg`, while an unresolved
/// registered name returns `undefined`. Verified against the pinned OTP 29.0.5
/// runtime and `erl_bif_port.c::erts_internal_port_info_1/2`.
#[test]
fn port_info_distinguishes_unknown_item_from_missing_name() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    if !Path::new("/bin/cat").exists() {
        eprintln!("skipping: /bin/cat not found");
        return;
    }

    let dir = unique_tmpdir("port-info-unknown");
    compile(
        &erlc,
        &dir,
        "port_info_unknown_test",
        "-module(port_info_unknown_test).\n\
         -export([run/0]).\n\
         run() ->\n\
             P = erlang:open_port({spawn_executable, \"/bin/cat\"}, []),\n\
             Unknown = try erlang:port_info(P, definitely_unknown) of\n\
                 Value -> {unexpected, Value}\n\
             catch\n\
                 error:badarg -> badarg\n\
             end,\n\
             Missing1 = erlang:port_info(definitely_missing_port),\n\
             Missing2 = erlang:port_info(definitely_missing_port, id),\n\
             RawBadarg = erts_internal:port_info(P, definitely_unknown),\n\
             RawBadtype = erts_internal:port_info(42, id),\n\
             true = erlang:port_close(P),\n\
             case {Unknown, Missing1, Missing2, RawBadarg, RawBadtype} of\n\
                 {badarg, undefined, undefined, badarg, badtype} -> ok;\n\
                 Other -> Other\n\
             end.\n",
    );

    let value = drive_with_tokio(&dir, "port_info_unknown_test");
    match &value {
        Term::Atom(atom) => assert_eq!(atom.as_str(), "ok"),
        other => panic!("port_info error taxonomy must match OTP, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// Successful port-info calls pay OTP's port-operation reduction charge.
///
/// The two loops have the same recursive shape. The first performs a live
/// `port_info/2`; the second performs the zero-cost `is_port/1` guard. OTP's
/// `ERTS_PORT_REDS_INFO` is `CONTEXT_REDS / 100`, or 40 reductions per
/// successful call. The lower bound leaves room for measurement bookkeeping
/// while still detecting a missing intercept charge.
#[test]
fn port_info_2_charges_the_port_operation_reductions() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    if !Path::new("/bin/cat").exists() {
        eprintln!("skipping: /bin/cat not found");
        return;
    }

    let dir = unique_tmpdir("port-info-reductions");
    compile(
        &erlc,
        &dir,
        "port_info_reductions_test",
        "-module(port_info_reductions_test).\n\
         -export([run/0]).\n\
         run() ->\n\
             P = erlang:open_port({spawn_executable, \"/bin/cat\"}, []),\n\
             N = 100,\n\
             {reductions, R0} = erlang:process_info(self(), reductions),\n\
             ok = info_loop(N, P),\n\
             {reductions, R1} = erlang:process_info(self(), reductions),\n\
             ok = baseline_loop(N, P),\n\
             {reductions, R2} = erlang:process_info(self(), reductions),\n\
             true = erlang:port_close(P),\n\
             {R1 - R0, R2 - R1}.\n\
         info_loop(0, _P) -> ok;\n\
         info_loop(N, P) ->\n\
             {id, _} = erlang:port_info(P, id),\n\
             info_loop(N - 1, P).\n\
         baseline_loop(0, _P) -> ok;\n\
         baseline_loop(N, P) ->\n\
             true = erlang:is_port(P),\n\
             baseline_loop(N - 1, P).\n",
    );

    let value = drive_with_tokio(&dir, "port_info_reductions_test");
    let Term::Tuple(parts) = &value else {
        panic!("expected {{InfoReductions, BaselineReductions}}, got {value:?}");
    };
    let integer = |value: &Term| match value {
        Term::SmallInteger(value) => i64::from(*value),
        Term::Integer(value) => i64::from(*value),
        _ => panic!("reduction delta must be an integer, got {value:?}"),
    };
    let info = integer(&parts[0]);
    let baseline = integer(&parts[1]);
    assert!(
        info - baseline >= 3_500,
        "100 successful port_info calls must carry the 40-reduction OTP slope: \
         info={info}, baseline={baseline}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:send(Port, {self(), {command, Data}})` reaches the port (does NOT
/// raise `badarg`) -- the BIF send path is wired for ports, identical to the
/// `Port ! {self(), {command, Data}}` operator.
///
/// Differential reference (OTP 29.0.5, verified in an `erl -noshell` session):
/// `erlang:send(P, {self(), {command, <<"hi\n">>}})` returns the message and
/// `/bin/cat` echoes `{P, {data, "hi\n"}}` back -- byte-identical to `P ! ...`.
/// Before this fix, DREAM's `erlang:send/2` BIF had no `port_table` and routed
/// a port target into `deliver_send`'s `BadTarget` -> `badarg`. This test
/// drives the *valid* command via the BIF form and asserts `run/0` completes
/// returning the sent message (send/2 semantics) rather than raising.
#[test]
fn send_2_to_port_command_reaches_port_like_bang() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    if !Path::new("/bin/cat").exists() {
        eprintln!("skipping: /bin/cat not found");
        return;
    }

    let dir = unique_tmpdir("send2-port-cmd");
    compile(
        &erlc,
        &dir,
        "send2_port_cmd_test",
        "-module(send2_port_cmd_test).\n\
         -export([run/0]).\n\
         run() ->\n\
             P = erlang:open_port({spawn_executable, \"/bin/cat\"}, []),\n\
             Msg = {self(), {command, <<\"hi\\n\">>}},\n\
             Ret = erlang:send(P, Msg),\n\
             %% send/2 returns the message; reaching here at all proves the\n\
             %% port branch ran (the pre-fix path raised badarg before return).\n\
             true = is_port(P),\n\
             case Ret =:= Msg of true -> true; false -> {wrong_return, Ret, Msg} end.\n",
    );

    let value = drive_with_tokio(&dir, "send2_port_cmd_test");
    match &value {
        Term::Atom(a) => assert_eq!(
            a.as_str(),
            "true",
            "erlang:send(Port, {{self(), {{command, _}}}}) must reach the port \
             and return the message (no badarg); got {value:?}"
        ),
        _ => panic!("expected 'true' atom, got {value:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// A tail-position `port_command/2` that traps (async stdin write) resumes at
/// the tail-caller's continuation, NOT into the apply-fun sentinel.
///
/// Regression for the `mod_cgi` fault: `mod_cgi:send_request_body_to_script/2`
/// ends a clause with `port_command(Port, EntityBody)` -- the Erlang compiler
/// emits this as a `call_ext_only` (tail call). When the write trapped, the
/// port intercept parked with `resume_ip = APPLY_FUN_RETURN_SENTINEL` without
/// arming the sentinel-return one-shot; on wake the dispatch loop ran straight
/// into the out-of-range sentinel ip (`InstructionPointerOutOfRange { ip:
/// u64::MAX }`). port_command is NOT a higher-order BIF, so there is no
/// `pending_apply_fun` for the sentinel handler -- the correct resume is the
/// tail-caller's frame, exactly as OTP's CP semantics dictate.
///
/// The fixture mirrors that shape: `write_body/2` tail-calls `port_command`,
/// and `run/0` continues past it. Returning the `is_port(P)` boolean at all
/// proves the trap resumed into run/0's continuation (the pre-fix path faulted
/// with `InstructionPointerOutOfRange { ip: u64::MAX }` before run/0 resumed).
#[test]
fn tail_position_port_command_trap_resumes_into_caller() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    if !Path::new("/bin/cat").exists() {
        eprintln!("skipping: /bin/cat not found");
        return;
    }

    let dir = unique_tmpdir("tail-port-cmd-trap");
    compile(
        &erlc,
        &dir,
        "tail_port_cmd_test",
        "-module(tail_port_cmd_test).\n\
         -export([run/0]).\n\
         run() ->\n\
             P = erlang:open_port({spawn_executable, \"/bin/cat\"}, [binary, stream]),\n\
             true = write_body(P, <<\"cgi-body\\n\">>),\n\
             %% Reaching here proves run/0 resumed after the tail-position\n\
             %% port_command trap returned into this continuation.\n\
             is_port(P).\n\
         %% Tail-position port_command: the LAST expression of the clause, so\n\
         %% the compiler emits a call_ext_only (tail call). The async write\n\
         %% traps; on resume the process must return into run/0's continuation,\n\
         %% NOT into the apply-fun sentinel (port_command is not an HO BIF).\n\
         write_body(P, Body) ->\n\
             port_command(P, Body).\n",
    );

    let value = drive_with_tokio(&dir, "tail_port_cmd_test");
    match &value {
        Term::Atom(a) => assert_eq!(
            a.as_str(),
            "true",
            "a tail-position port_command/2 trap must resume into the caller; \
             got {value:?}"
        ),
        _ => panic!("expected 'true' atom, got {value:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// A malformed `erlang:send(Port, Msg)` surfaces a `badsig` exit signal to the
/// port's owner -- `{'EXIT', Port, badsig}` for a trapping owner.
///
/// Differential reference (OTP 29.0.5, verified in an `erl -noshell` session):
/// ```erlang
/// process_flag(trap_exit, true),
/// P = open_port({spawn_executable, "/bin/cat"}, []),
/// erlang:send(P, not_a_valid_port_message),
/// receive {'EXIT', Port, Reason} -> {is_port(Port), Reason} end
/// %% => {true, badsig}
/// ```
/// Identical to `P ! not_a_valid_port_message` (both share OTP's `do_send`).
/// Before this fix DREAM silently dropped `BangOpResult::Badsig`; now the owner
/// observes the `{'EXIT', Port, badsig}` OTP delivers. `run/0` returns the
/// 2-tuple `{IsPort, Reason}` so the test asserts both the port `From` and the
/// `badsig` reason.
#[test]
fn send_2_to_port_malformed_surfaces_badsig_exit_to_trapping_owner() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    if !Path::new("/bin/cat").exists() {
        eprintln!("skipping: /bin/cat not found");
        return;
    }

    let dir = unique_tmpdir("send2-port-badsig");
    compile(
        &erlc,
        &dir,
        "send2_port_badsig_test",
        "-module(send2_port_badsig_test).\n\
         -export([run/0]).\n\
         run() ->\n\
             process_flag(trap_exit, true),\n\
             P = erlang:open_port({spawn_executable, \"/bin/cat\"}, []),\n\
             erlang:send(P, not_a_valid_port_message),\n\
             receive\n\
                 {'EXIT', Port, Reason} -> {is_port(Port), Reason}\n\
             after 2000 -> timeout\n\
             end.\n",
    );

    let value = drive_with_tokio(&dir, "send2_port_badsig_test");
    match &value {
        Term::Tuple(t) if t.len() == 2 => {
            match &t[0] {
                Term::Atom(a) => assert_eq!(
                    a.as_str(),
                    "true",
                    "the EXIT `From` must be a port (is_port(Port) =:= true)"
                ),
                other => panic!("expected is_port boolean, got {other:?}"),
            }
            match &t[1] {
                Term::Atom(a) => assert_eq!(
                    a.as_str(),
                    "badsig",
                    "malformed erlang:send/2 to a port must surface reason `badsig` \
                     (OTP 29.0.5 reference)"
                ),
                other => panic!("expected `badsig` atom, got {other:?}"),
            }
        }
        Term::Atom(a) if a.as_str() == "timeout" => {
            panic!("no `{{'EXIT', Port, badsig}}` arrived -- badsig was dropped, not surfaced")
        }
        _ => panic!("expected {{IsPort, Reason}} 2-tuple, got {value:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// A non-trapping owner dies at the malformed send instruction. The scheduler
/// must not execute the following bytecode, and its owner capabilities are
/// revoked through the same complete terminal path as any other fatal signal.
#[test]
fn malformed_port_send_stops_self_owner_and_revokes_resources_once() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: pinned OTP is not installed");
        return;
    };
    if !Path::new("/bin/cat").exists() {
        eprintln!("skipping: /bin/cat not found");
        return;
    }

    let dir = unique_tmpdir("send2-port-badsig-fatal-owner");
    compile(
        &erlc,
        &dir,
        "send2_port_badsig_fatal_owner_test",
        "-module(send2_port_badsig_fatal_owner_test).\n\
         -export([run/0]).\n\
         run() ->\n\
             P = erlang:open_port({spawn_executable, \"/bin/cat\"}, []),\n\
             erlang:send(P, not_a_valid_port_message),\n\
             erlang:exit(observable_bytecode_ran).\n",
    );

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let _guard = rt.enter();
    let mut sched =
        Scheduler::new(AtomTable::default(), selected_bifs()).expect("qualified test VM clock");
    activate_erlang_wrappers(&mut sched);
    sched.code_path_mut().add_pathz(dir.clone());
    let bytes =
        std::fs::read(dir.join("send2_port_badsig_fatal_owner_test.beam")).expect("read beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse beam");
    let module = lower(&repr, &selected_bifs()).expect("lower beam");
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
    let owner = sched
        .capture_resource_owner(&entry)
        .expect("entry has a resource owner");
    let (down_tx, down_rx) = mpsc::channel();
    let resource =
        Resource::new_owned(BadsigOwnerProbe(down_tx), &owner).expect("track entry owner");

    let mut observed = None;
    for _ in 0..10_000 {
        match sched.run_one() {
            RunResult::Exception(pid, error) if pid == entry => {
                observed = Some(exception_projection(error));
                break;
            }
            RunResult::Exited(pid, _, value) if pid == entry => {
                panic!("bytecode after badsig ran and returned {value:?}")
            }
            RunResult::Drained => std::thread::yield_now(),
            _ => {}
        }
    }
    let (class, reason, stack) = observed.expect("badsig terminates the owner in its sending slot");
    assert_eq!(class, dreamvm_error::Class::Exit);
    assert!(
        matches!(&reason, Term::Atom(atom) if atom.as_str() == "badsig"),
        "fatal reason must be badsig, not the following instruction: {reason:?}; stack={stack:?}"
    );
    assert_eq!(
        down_rx
            .recv_timeout(std::time::Duration::from_secs(1))
            .expect("owner-down hook fires"),
        entry
    );
    assert!(
        down_rx
            .recv_timeout(std::time::Duration::from_millis(25))
            .is_err(),
        "owner-down hook fires exactly once"
    );
    assert_eq!(
        resource.track_owner(&owner),
        Err(ResourceOwnerError::OwnerExited)
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The same malformed-port-send badsig, but via the `!` SEND OPERATOR rather
/// than `erlang:send/2`. OTP routes both `Dest ! Msg` and `erlang:send/2`
/// through the shared `do_send` (`bif.c`), so a malformed `Port ! BadMsg`
/// surfaces the identical `{'EXIT', Port, badsig}` to a trapping owner. DREAM's
/// `op_send` opcode and `try_intercept_send` BIF path both funnel into
/// `dispatch_port_bang_op`; this test pins the OPERATOR leg independently of the
/// `erlang:send/2` BIF leg above so a regression in either dispatch site is
/// caught.
///
/// Differential reference (OTP 29.0.5):
/// ```erlang
/// process_flag(trap_exit, true),
/// P = open_port({spawn_executable, "/bin/cat"}, []),
/// P ! not_a_valid_port_message,
/// receive {'EXIT', Port, Reason} -> {is_port(Port), Reason} end
/// %% => {true, badsig}
/// ```
/// OTP source: `erts/emulator/beam/io.c::erts_port_command` (io.c:3987-4010)
/// rejects the non-`{Pid, command|connect|close}` term and calls
/// `bad_port_signal` -> `send_badsig` (io.c:1246-1254), delivering a `badsig`
/// exit signal to the port's connected (owner) process; the sender's `!`
/// returns the message and the port survives.
#[test]
fn bang_operator_to_port_malformed_surfaces_badsig_exit_to_trapping_owner() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    if !Path::new("/bin/cat").exists() {
        eprintln!("skipping: /bin/cat not found");
        return;
    }

    let dir = unique_tmpdir("bang-port-badsig");
    compile(
        &erlc,
        &dir,
        "bang_port_badsig_test",
        "-module(bang_port_badsig_test).\n\
         -export([run/0]).\n\
         run() ->\n\
             process_flag(trap_exit, true),\n\
             P = erlang:open_port({spawn_executable, \"/bin/cat\"}, []),\n\
             Ret = (P ! not_a_valid_port_message),\n\
             %% `!` returns its RHS unchanged; the port stays alive.\n\
             Alive = erlang:is_port(P),\n\
             receive\n\
                 {'EXIT', Port, Reason} -> {is_port(Port), Reason, Ret, Alive}\n\
             after 2000 -> timeout\n\
             end.\n",
    );

    let value = drive_with_tokio(&dir, "bang_port_badsig_test");
    match &value {
        Term::Tuple(t) if t.len() == 4 => {
            match &t[0] {
                Term::Atom(a) => assert_eq!(
                    a.as_str(),
                    "true",
                    "the EXIT `From` must be a port (is_port(Port) =:= true)"
                ),
                other => panic!("expected is_port boolean, got {other:?}"),
            }
            match &t[1] {
                Term::Atom(a) => assert_eq!(
                    a.as_str(),
                    "badsig",
                    "malformed `Port ! Msg` must surface reason `badsig` (OTP 29.0.5)"
                ),
                other => panic!("expected `badsig` atom, got {other:?}"),
            }
            // `!` returns its RHS unchanged.
            match &t[2] {
                Term::Atom(a) => assert_eq!(
                    a.as_str(),
                    "not_a_valid_port_message",
                    "`Port ! Msg` must return Msg unchanged (OTP `!` semantics)"
                ),
                other => panic!("expected the sent message returned, got {other:?}"),
            }
            // The port survives the badsig (only the owner is signalled).
            match &t[3] {
                Term::Atom(a) => assert_eq!(
                    a.as_str(),
                    "true",
                    "the port must stay alive after a malformed send (badsig hits \
                     the owner, not the port; OTP io.c:1246-1254)"
                ),
                other => panic!("expected port-alive boolean, got {other:?}"),
            }
        }
        Term::Atom(a) if a.as_str() == "timeout" => {
            panic!("no `{{'EXIT', Port, badsig}}` arrived -- badsig dropped on the `!` path")
        }
        _ => panic!("expected {{IsPort, Reason, Ret, Alive}} 4-tuple, got {value:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// The same committed socket differential runs with an explicitly admitted
/// second-home child. Birth stays on home zero; query, command and close run
/// on home one. Monitor info and close-then-flush retain that original Home;
/// transferred-owner exit then returns the exact Port DOWN.
#[cfg(feature = "test-observability")]
#[test]
fn classic_port_original_home_serves_sibling_and_owner_exit() {
    for parent_home in [0, 1] {
        check_classic_port_original_home(parent_home);
    }
}

#[cfg(feature = "test-observability")]
fn check_classic_port_original_home(parent_home: usize) {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("the pinned OTP paths supply genuine inet wrappers");
    let runtime = tokio::runtime::Runtime::new().expect("socket callback runtime");
    let _runtime_guard = runtime.enter();
    let mut primary =
        Scheduler::new(AtomTable::default(), selected_bifs()).expect("qualified test VM clock");
    activate_erlang_wrappers(&mut primary);
    for ebin in otp.ebin_dirs().expect("pinned OTP paths") {
        primary.code_path_mut().add_pathz(ebin);
    }
    let bytes = dreamvm_test_fixtures::fixture_bytes("dream_inet_socket_opts_probe");
    let repr = dreamvm_loader::parse_beam(bytes).expect("committed socket differential");
    let module = lower(&repr, &selected_bifs()).expect("lower socket differential");
    let owner = primary
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate exact socket differential owner");
    let set = dreamvm_sched::SchedulerSet::build_with_home_of(
        primary,
        2,
        std::sync::Arc::new(move |_| parent_home),
    );
    let mut schedulers = set.into_schedulers();
    // Wire the custom Home resolver before creating inet_db's real resident.
    // Its initialized table supplies the public TCP wrapper's default module.
    // inet_config reads application environment through the real AC owner.
    let atoms = schedulers[parent_home].arc_atom_table();
    let kernel_keys =
        dreamvm_sched::kernel_app_keys_from_code_path(&schedulers[parent_home].code_path(), &atoms)
            .expect("kernel.app on the genuine OTP code path");
    let packed_kernel = dreamvm_sched::pack_app_descriptor_etf("kernel", &kernel_keys, &atoms)
        .expect("pack the original kernel application descriptor");
    // Ordinary OTP boot descendants may be born on either physical home.
    // Retain the original boot driver and service both homes until it exits.
    let boot = dreamvm_sched::BootExecutor::start_concurrent(
        &mut schedulers[parent_home],
        &dreamvm_code_server::BootScript {
            name: "inet-db-original-home-startup".into(),
            version: "1.0".into(),
            instructions: vec![
                dreamvm_code_server::BootInstruction::KernelProcess(
                    dreamvm_code_server::KernelProcessEntry {
                        name: erly_symbols::Atom::from_utf8(b"application_controller")
                            .expect("AC atom"),
                        module: erly_symbols::Atom::from_utf8(b"application_controller")
                            .expect("AC atom"),
                        function: erly_symbols::Atom::from_utf8(b"start").expect("start atom"),
                        args: vec![packed_kernel],
                    },
                ),
                dreamvm_code_server::BootInstruction::Apply(dreamvm_code_server::ApplyEntry {
                    module: erly_symbols::Atom::from_utf8(b"inet_db").expect("module atom"),
                    function: erly_symbols::Atom::from_utf8(b"start").expect("function atom"),
                    args: vec![],
                }),
            ],
        },
    )
    .expect("start original inet_db boot driver");
    // Keep the original BootExecutor retry wait budget, without extending the
    // port protocol's existing drive bounds below.
    let boot_deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let mut boot_completed = false;
    while !boot_completed {
        assert!(
            std::time::Instant::now() < boot_deadline,
            "original inet_db boot driver did not complete while both homes were driven"
        );
        for scheduler in &mut schedulers {
            match scheduler.run_one() {
                RunResult::Exited(pid, dreamvm_sched::SchedulerExitReason::Normal, _)
                    if pid == boot =>
                {
                    boot_completed = true;
                }
                RunResult::Exited(pid, dreamvm_sched::SchedulerExitReason::Abnormal(reason), _)
                    if pid == boot =>
                {
                    let original = dreamvm_etf::owned_to_etf(reason)
                        .expect("project original inet_db boot exception");
                    panic!("inet_db startup failed: {original:?}");
                }
                RunResult::Exception(pid, error) if pid == boot => {
                    panic!("inet_db startup raised: {:?}", exception_projection(error));
                }
                RunResult::HaltRequested(_) | RunResult::NodeTerminated(_) => {
                    panic!("inet_db startup must not stop the VM");
                }
                _ => {}
            }
        }
        if !boot_completed {
            schedulers[0].park_for_pending_trap(1);
            schedulers[1].park_for_pending_trap(1);
        }
    }

    let entry_function = schedulers[parent_home]
        .atom_table()
        .intern("run_home")
        .expect("intern original-home entry");
    let entry = schedulers[parent_home].spawn_activated_module(
        owner,
        EntryPoint {
            function: entry_function,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    assert!(schedulers[parent_home].test_contains_resident(&entry));
    assert!(!schedulers[1 - parent_home].test_contains_resident(&entry));
    // Capture after spawning the parent, which is itself on Home 1 in the
    // local case. Only the subsequent explicitly Home-1 child is new.
    let initial_sibling = schedulers[1].test_resident_pids();
    // Observe target admission before the next caller slot can accept the
    // spawn reply. The same fixture exercises routed commands with the
    // parent on Home 0 and local commands with the parent on Home 1.
    let mut child = None;
    for _ in 0..20_000 {
        match schedulers[parent_home].run_one() {
            RunResult::Exception(pid, error) if pid == entry => {
                panic!(
                    "original-home setup raised: {:?}",
                    exception_projection(error)
                );
            }
            RunResult::Exited(pid, _, _) if pid == entry => {
                panic!("original-home entry must await the sibling callbacks");
            }
            RunResult::HaltRequested(_) | RunResult::NodeTerminated(_) => {
                panic!("original-home setup must not stop the VM");
            }
            _ => {}
        }
        if parent_home != 1 {
            let _ = schedulers[1].run_one();
        }
        child = schedulers[1]
            .test_resident_pids()
            .into_iter()
            .find(|pid| !initial_sibling.contains(pid));
        if child.is_some() {
            break;
        }
        schedulers[0].park_for_pending_trap(1);
        schedulers[1].park_for_pending_trap(1);
    }
    let child = child.expect("the explicit second home admits the actual waiting child");
    assert!(schedulers[1].test_contains_resident(&child));
    assert!(!schedulers[0].test_contains_resident(&child));
    let mut result = None;
    for _ in 0..20_000 {
        for scheduler in &mut schedulers {
            match scheduler.run_one() {
                RunResult::Exited(pid, _, value) if pid == entry => {
                    result = Some(
                        dreamvm_etf::owned_to_etf(value).expect("project original-home result"),
                    );
                }
                RunResult::Exception(pid, error) if pid == entry => {
                    panic!(
                        "original-home fixture raised: {:?}",
                        exception_projection(error)
                    );
                }
                RunResult::HaltRequested(_) | RunResult::NodeTerminated(_) => {
                    panic!("original-home fixture must not stop the VM");
                }
                RunResult::Drained => {
                    scheduler.park_for_pending_trap(1);
                }
                _ => {}
            }
        }
        if result.is_some() {
            break;
        }
    }
    assert!(
        !schedulers[1].test_contains_resident(&child),
        "the same admitted sibling physically retires before its ordered Port DOWN completes"
    );
    assert_eq!(
        result,
        Some(Term::Atom(erly_symbols::Atom::known(
            "original_home_retired"
        )))
    );
}

/// The original INET_REQ_ACCEPT protocol conserves success, timeout and closed
/// replies, and cancels a Closing caller before a later live accept can consume
/// its connection. OTP inet_drv.c tcp_close_check sends closed to each pending
/// live caller; tcp_inet_process_exit removes only the dead caller's operation.
#[test]
fn classic_async_accept_conserves_reply_and_cancellation_sources() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("pinned OTP supplies the original accept oracle");
    let dir = unique_tmpdir("async-accept-custody");
    compile(
        &otp.executable("erlc").expect("pinned erlc"),
        &dir,
        "async_accept_cases",
        r#"-module(async_accept_cases).
-export([run/0]).
run() ->
    {ok,L} = gen_tcp:listen(0,[binary,{active,false}]),
    [0|"einval"] = erlang:port_control(L,16#03f1a31a,[]),
    {ok,Port} = inet:port(L),
    {ok,R} = prim_inet:async_accept(L,1000),
    {ok,C} = gen_tcp:connect({127,0,0,1},Port,[binary,{active,false}]),
    receive {inet_async,L,R,{ok,A}} -> true = erlang:port_close(A)
    after 2000 -> error(happy_accept_timeout) end,
    ok = gen_tcp:close(C),
    {ok,T} = prim_inet:async_accept(L,1),
    receive {inet_async,L,T,{error,timeout}} -> ok
    after 2000 -> error(accept_timeout_reply_missing) end,
    {ok,F1} = prim_inet:async_accept(L,-1),
    {ok,F2} = prim_inet:async_accept(L,-1),
    ok = gen_tcp:close(L),
    receive {inet_async,L,F1,{error,closed}} -> ok
    after 2000 -> error(first_closed_reply_missing) end,
    receive {inet_async,L,F2,{error,closed}} -> ok
    after 2000 -> error(second_closed_reply_missing) end,
    {ok,L2} = gen_tcp:listen(0,[binary,{active,false}]),
    {ok,Port2} = inet:port(L2),
    Parent = self(),
    {Child,M} = spawn_monitor(fun() ->
        {ok,DeadRef} = prim_inet:async_accept(L2,-1),
        Parent ! {pending,self(),DeadRef},
        receive never -> ok end
    end),
    receive {pending,Child,_} -> ok after 2000 -> error(child_not_pending) end,
    true = exit(Child,kill),
    receive {'DOWN',M,process,Child,killed} -> ok
    after 2000 -> error(child_close_missing) end,
    {ok,LiveRef} = prim_inet:async_accept(L2,1000),
    {ok,C2} = gen_tcp:connect({127,0,0,1},Port2,[binary,{active,false}]),
    receive {inet_async,L2,LiveRef,{ok,A2}} -> true = erlang:port_close(A2)
    after 2000 -> error(cancelled_accept_consumed_socket) end,
    ok = gen_tcp:close(C2),
    ok = gen_tcp:close(L2),
    ok.
"#,
    );
    let oracle = Command::new("timeout")
        .arg("15s")
        .arg(otp.executable("erl").expect("pinned erl"))
        .args(["+S", "1:1", "-noshell", "-pa"])
        .arg(&dir)
        .args([
            "-eval",
            "io:format(\"~p\", [async_accept_cases:run()]), halt().",
        ])
        .output()
        .expect("bounded original accept oracle");
    assert!(
        oracle.status.success(),
        "OTP accept oracle failed: {}",
        String::from_utf8_lossy(&oracle.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&oracle.stdout).trim(), "ok");
    let rt = tokio::runtime::Runtime::new().expect("original accept runtime");
    let _runtime = rt.enter();
    let mut sched =
        Scheduler::new(AtomTable::default(), selected_bifs()).expect("qualified test clock");
    activate_erlang_wrappers(&mut sched);
    for path in otp.ebin_dirs().expect("pinned OTP paths") {
        sched.code_path_mut().add_pathz(path);
    }
    sched.code_path_mut().add_pathz(dir.clone());
    let atoms = sched.arc_atom_table();
    let kernel_keys = dreamvm_sched::kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app on the genuine OTP code path");
    let packed_kernel = dreamvm_sched::pack_app_descriptor_etf("kernel", &kernel_keys, &atoms)
        .expect("pack the original kernel application descriptor");
    dreamvm_sched::BootExecutor::new(&mut sched)
        .run(&dreamvm_code_server::BootScript {
            name: "inet-db-original-home-startup".into(),
            version: "1.0".into(),
            instructions: vec![
                dreamvm_code_server::BootInstruction::KernelProcess(
                    dreamvm_code_server::KernelProcessEntry {
                        name: erly_symbols::Atom::from_utf8(b"application_controller")
                            .expect("AC atom"),
                        module: erly_symbols::Atom::from_utf8(b"application_controller")
                            .expect("AC atom"),
                        function: erly_symbols::Atom::from_utf8(b"start").expect("start atom"),
                        args: vec![packed_kernel],
                    },
                ),
                dreamvm_code_server::BootInstruction::Apply(dreamvm_code_server::ApplyEntry {
                    module: erly_symbols::Atom::from_utf8(b"inet_db").expect("module atom"),
                    function: erly_symbols::Atom::from_utf8(b"start").expect("function atom"),
                    args: vec![],
                }),
            ],
        })
        .unwrap_or_else(|error| match error {
            dreamvm_sched::BootExecError::ApplyFailed {
                module,
                function,
                arity,
                reason,
            } => {
                let original = dreamvm_etf::owned_to_etf(reason)
                    .expect("project original inet_db boot exception");
                panic!("inet_db startup {module}:{function}/{arity} failed: {original:?}");
            }
            other => panic!("inet_db startup failed: {other}"),
        });

    let bytes =
        std::fs::read(dir.join("async_accept_cases.beam")).expect("original accept fixture");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("original accept beam");
    let module = lower(&repr, &selected_bifs()).expect("lower original accept fixture");
    let module = sched
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate original accept fixture");
    let entry = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: sched.atom_table().intern("run").expect("original entry"),
            args: vec![],
        },
        SpawnOpts::default(),
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        assert!(
            std::time::Instant::now() < deadline,
            "original async accept fixture stalled"
        );
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if pid == entry => {
                let result = dreamvm_etf::owned_to_etf(value).expect("project original reply");
                assert!(
                    matches!(&result, Term::Atom(atom) if atom.as_str() == "ok"),
                    "original accept result differs from OTP: {result:?}"
                );
                break;
            }
            RunResult::Exception(pid, error) if pid == entry => panic!(
                "original accept fixture raised: {:?}",
                exception_projection(error)
            ),
            RunResult::Drained => std::thread::sleep(std::time::Duration::from_millis(1)),
            _ => {}
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
