#![cfg(feature = "beam")]

//! Local `erts_internal:spawn_request/4` (same-node async spawn) end-to-end.
//!
//! Drives the BIF from real interpreted Erlang compiled with the
//! `mise`-pinned OTP `erlc`, so the test exercises the full `CallExt`
//! dispatch path through the interpreter + scheduler, not the BIF in
//! isolation. The caller invokes `erts_internal:spawn_request/4`
//! directly -- the same low-level BIF that OTP's preloaded `erlang.erl`
//! `spawn_request/4,5` wrapper bottoms out at, and the BIF that DREAM
//! was previously missing (a local `spawn_request` faulted `undef`).
//! (The minimal `Scheduler::new` harness does not load OTP's preloaded
//! `erlang.beam`, so the `erlang:spawn_request/5` wrapper itself is not
//! reachable here; the wrapper's local-vs-remote routing is OTP's own
//! preloaded code and is exercised in the daemon/acceptance layer.)
//!
//! Differential anchor (OTP 29.0.5, `erts_internal:spawn_request/4`
//! called directly, captured live -- see commit body for the script):
//!
//! ```text
//! %% valid MFA, monitor:
//! R = erts_internal:spawn_request(M, F, A, [monitor]),
//! true = is_reference(R),
//! {spawn_reply, R, ok, Pid}            % success reply
//! {'DOWN', R, process, Pid, normal}    % child exits normal
//!
//! %% arity-vs-arglist MISMATCH (io:format/9 does not exist):
//! R = erts_internal:spawn_request(io, format, [a,b,c,d,e,f,g,h,i], [monitor]),
//! {spawn_reply, R, ok, Pid}                       % spawn STILL succeeds
//! {'DOWN', R, process, Pid, {undef,[{io,format,...}]}}  % child crashes undef
//!
//! %% improper arg list ([a|b]) -> the BIF RETURNS the `badarg` atom:
//! badarg = erts_internal:spawn_request(io, format, [a|b], [monitor])
//! ```
//!
//! The load-bearing compat fact (OTP `erts/emulator/beam/bif.c`
//! `erts_internal_spawn_request_4`): an arity-vs-arglist mismatch is
//! NOT a `badarg` -- the C BIF only checks `is_atom(M)`, `is_atom(F)`,
//! and `erts_list_length(A) >= 0`. It then spawns a child running
//! `erts_internal:spawn_init({M,F,A})` (`apply(M,F,A)`), sends the
//! success spawn_reply, and the child crashes with `undef` if the arity
//! does not resolve. Only an *improper* arg list yields `badarg`.
//!
//! Skips cleanly when the `mise`-pinned OTP `erlc` is absent.

use std::path::{Path, PathBuf};
use std::process::Command;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use erly_etf::Term as EtfTerm;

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

fn pinned_caller_result(dir: &Path, caller: &str) -> EtfTerm {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP oracle");
    let result_path = dir.join(format!("{caller}-otp-result.etf"));
    let path = result_path
        .to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    let eval = format!("ok=file:write_file(\"{path}\",term_to_binary({caller}:run())), halt().");
    let output = Command::new("timeout")
        .arg("10s")
        .arg(otp.executable("erl").expect("pinned erl"))
        .args(["+S", "1:1", "-noshell", "-pa"])
        .arg(dir)
        .args(["-eval", &eval])
        .output()
        .expect("run exact caller on pinned OTP");
    assert!(
        output.status.success(),
        "pinned caller failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    erly_etf::decode_with_prefix(&std::fs::read(result_path).expect("read pinned caller result"))
        .expect("pinned caller emits ETF")
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-spawn-request-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir");
    p
}

/// Lower + register `<caller>.beam`, spawn `caller:run()`, drive to
/// completion. Returns the entry pid's exit value.
fn drive_caller(dir: &Path, caller: &str) -> EtfTerm {
    drive_caller_with_otp(dir, caller, false)
}

fn drive_caller_with_otp(dir: &Path, caller: &str, load_otp: bool) -> EtfTerm {
    let mut sched =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    sched.code_path_mut().add_pathz(dir.to_path_buf());
    if load_otp {
        // spawn_opt/2 and spawn/1 are genuine preloaded Erlang wrappers.
        // Their tuple form delegates to spawn_opt/4 with erlang:apply/2.
        let otp = dreamvm_test_toolchain::OtpInstallation::discover()
            .expect("the compiler prerequisite supplies pinned OTP wrappers");
        for ebin in otp.ebin_dirs().expect("pinned OTP code paths") {
            sched.code_path_mut().add_pathz(ebin);
        }
    }

    let bytes = std::fs::read(dir.join(format!("{caller}.beam"))).expect("read caller .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse caller");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower caller");
    let module = sched
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("spawn request fixture activates");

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
                return dreamvm_etf::owned_to_etf(value).expect("project spawn result to ETF");
            }
            RunResult::Exception(pid, err) if pid == entry => {
                panic!("entry raised: {err:?}")
            }
            // A missing or mismatched child MFA can leave every BEAM task
            // parked while the code-path worker settles the exact autoload
            // request. The production loop waits for that wake; this bounded
            // fixture must do the same rather than treating a quiet slot as a
            // terminal scheduler state.
            RunResult::Drained => std::thread::sleep(std::time::Duration::from_millis(1)),
            _ => {}
        }
    }
    panic!("entry did not reach a terminal state in 20000 slots")
}

fn atom_str(t: &EtfTerm) -> String {
    match t {
        EtfTerm::Atom(a) => a.as_str().to_owned(),
        other => panic!("expected atom, got {other:?}"),
    }
}

/// A valid local MFA with the `monitor` option: the caller gets a
/// `{spawn_reply, Ref, ok, Pid}` success message, then a
/// `{'DOWN', Ref, process, Pid, normal}` when the child exits normally.
/// The returned reference doubles as the monitor reference.
#[test]
fn local_spawn_request_monitor_success_reply_then_down() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("ok");

    compile(
        &erlc,
        &dir,
        "spawn_request_ok",
        "-module(spawn_request_ok).\n\
         -export([run/0, child/0]).\n\
         child() -> ok.\n\
         run() ->\n\
             R = erts_internal:spawn_request(spawn_request_ok, child, [], [monitor]),\n\
             true = erlang:is_reference(R),\n\
             Reply = receive\n\
                         {spawn_reply, R, S, P} when is_pid(P) -> {reply, S}\n\
                     after 2000 -> no_reply\n\
                     end,\n\
             Down = receive\n\
                        {'DOWN', R, process, _, Why} -> {down, Why}\n\
                    after 2000 -> no_down\n\
                    end,\n\
             {Reply, Down}.\n",
    );

    let value = drive_caller(&dir, "spawn_request_ok");
    let EtfTerm::Tuple(elems) = &value else {
        panic!("expected {{Reply, Down}} 2-tuple, got {value:?}");
    };
    assert_eq!(elems.len(), 2, "expected 2-tuple, got {value:?}");

    let EtfTerm::Tuple(reply) = &elems[0] else {
        panic!(
            "Reply not a tuple: got {:?} -- the success spawn_reply was not delivered to the caller",
            elems[0]
        );
    };
    assert_eq!(atom_str(&reply[0]), "reply", "expected a spawn_reply");
    assert_eq!(
        atom_str(&reply[1]),
        "ok",
        "spawn must succeed (success spawn_reply)"
    );

    let EtfTerm::Tuple(down) = &elems[1] else {
        panic!(
            "Down not a tuple: got {:?} -- the monitor DOWN was not delivered",
            elems[1]
        );
    };
    assert_eq!(atom_str(&down[0]), "down");
    assert_eq!(
        atom_str(&down[1]),
        "normal",
        "child running child/0 exits normal"
    );
}

/// Arity-vs-arglist MISMATCH: `io:format/9` does not exist. The
/// load-bearing compat fact is that OTP does NOT reply `{error, badarg}`
/// -- it spawns the (doomed) child and sends a SUCCESS spawn_reply; the
/// failure is asynchronous (the child later crashes). This test pins
/// that the spawn succeeds and the success reply is delivered, which is
/// the exact behaviour the previously-missing BIF could not produce
/// (a local `spawn_request` faulted `undef` at the call site).
///
/// OTP then delivers the matching `{'DOWN', Ref, process, Pid, {undef, _}}`:
/// the doomed child runs `erts_internal:spawn_init({M,F,A})` -> `apply(M,F,A)`,
/// which raises `undef` because `io:format/9` does not exist. This test pins
/// BOTH the success spawn_reply AND the async `undef` DOWN -- and, crucially,
/// that the monitoring caller (parked on the second `receive`) is WOKEN by the
/// child's undef exit. Before the `drain_spawn_intents` fix this path exited
/// the child with `noproc` and never re-enqueued the parked parent, so the
/// caller hung on the DOWN receive (a lost-message resilience bug). The
/// 20_000-slot drive cap in `drive_caller` turns that hang into a `Drained`
/// panic, so this test would fail loudly on a regression.
#[test]
fn local_spawn_request_arity_mismatch_reply_then_undef_down() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("undef");

    compile(
        &erlc,
        &dir,
        "spawn_request_undef",
        "-module(spawn_request_undef).\n\
         -export([run/0]).\n\
         run() ->\n\
             %% io:format/9 does not exist -- arity mismatch.\n\
             R = erts_internal:spawn_request(io, format,\n\
                                             [a,b,c,d,e,f,g,h,i], [monitor]),\n\
             true = erlang:is_reference(R),\n\
             Reply = receive\n\
                         {spawn_reply, R, S, P} when is_pid(P) -> {reply, S}\n\
                     after 2000 -> no_reply\n\
                     end,\n\
             %% The caller PARKS here on the DOWN; the undef-exit fix must\n\
             %% wake it. A regression leaves this receive unsatisfied ->\n\
             %% the scheduler drains -> drive_caller panics.\n\
             Down = receive\n\
                        {'DOWN', R, process, _, Why} -> {down, Why}\n\
                    after 2000 -> no_down\n\
                    end,\n\
             {Reply, Down}.\n",
    );

    let value = drive_caller(&dir, "spawn_request_undef");
    let EtfTerm::Tuple(elems) = &value else {
        panic!("expected {{Reply, Down}} 2-tuple, got {value:?}");
    };
    assert_eq!(elems.len(), 2, "expected 2-tuple, got {value:?}");

    // The spawn STILL succeeds -- a mismatched arity is NOT a badarg reply.
    let EtfTerm::Tuple(reply) = &elems[0] else {
        panic!(
            "Reply not a tuple: got {:?} -- OTP sends a SUCCESS spawn_reply even for a doomed arity-mismatched spawn (must not be {{error, badarg}})",
            elems[0]
        );
    };
    assert_eq!(atom_str(&reply[0]), "reply", "expected a spawn_reply");
    assert_eq!(
        atom_str(&reply[1]),
        "ok",
        "OTP spawns the doomed process and sends a success reply -- NOT {{error, badarg}}"
    );

    // The async DOWN must carry the OTP `undef` stacktrace shape, proving the
    // parked caller was woken AND the exit reason is `undef` not `noproc`.
    let EtfTerm::Tuple(down) = &elems[1] else {
        panic!(
            "Down not a tuple: got {:?} -- the undef monitor DOWN was not delivered (parent never woken?)",
            elems[1]
        );
    };
    assert_eq!(atom_str(&down[0]), "down");
    assert_undef_reason(&down[1], "io", "format", 9);
}

/// Assert a reason term matches the OTP `undef` shape:
/// `{undef, [{M, F, Args, []}]}` where `Args` is a proper list of `arity`
/// elements and the trailing element is `[]`. Verified live against OTP
/// 29.0.5 (`spawn_monitor` / `spawn(M,F,A)` / `spawn_request`).
fn assert_undef_reason(reason: &EtfTerm, module: &str, function: &str, arity: usize) {
    let EtfTerm::Tuple(t) = reason else {
        panic!("reason not a tuple, got {reason:?}; expected {{undef, [...]}}");
    };
    assert_eq!(t.len(), 2, "undef reason is a 2-tuple, got {reason:?}");
    assert_eq!(
        atom_str(&t[0]),
        "undef",
        "reason tag must be `undef`, not `noproc`"
    );

    // Second element: a single-element list [{M, F, Args, []}].
    let EtfTerm::List { elements, tail } = &t[1] else {
        panic!("undef stacktrace not a list, got {:?}", t[1]);
    };
    assert!(
        matches!(tail.as_ref(), EtfTerm::Nil),
        "undef stacktrace must be a proper list"
    );
    assert_eq!(elements.len(), 1, "undef stacktrace must contain one frame");
    let frame = &elements[0];

    // The frame: {M, F, Args, []}.
    let EtfTerm::Tuple(f) = frame else {
        panic!("undef frame not a tuple, got {frame:?}");
    };
    assert_eq!(
        f.len(),
        4,
        "undef frame is a 4-tuple {{M,F,Args,[]}}, got {frame:?}"
    );
    assert_eq!(atom_str(&f[0]), module, "frame module");
    assert_eq!(atom_str(&f[1]), function, "frame function");

    // Third element: the argument list of `arity` elements (OTP carries the
    // actual args, not the arity integer).
    let count = match &f[2] {
        EtfTerm::Nil => 0,
        EtfTerm::List { elements, tail } if matches!(tail.as_ref(), EtfTerm::Nil) => elements.len(),
        other => panic!("frame args not a proper list: {other:?}"),
    };
    assert_eq!(
        count, arity,
        "frame args list length must equal the call arity"
    );

    // Fourth element: the location slot, an empty list.
    assert!(
        matches!(f[3], EtfTerm::Nil),
        "undef frame location slot must be [], got {:?}",
        f[3]
    );
}

/// `spawn_opt(M, F, A, [monitor])` -- the BIF that backs `spawn_monitor/3` --
/// with an absent MFA. The monitoring parent, PARKED on a `receive` for the
/// DOWN, must be WOKEN and receive `{'DOWN', Ref, process, Pid, {undef,
/// [{M,F,A,[]}]}}`. This drives the real scheduler spawn path end-to-end: the
/// child gets a pid, fails MFA resolution in `drain_spawn_intents`, crashes
/// `undef`, and `exit_process` wakes the parked parent. A regression (the old
/// `noproc` + dropped-wake) hangs the parent -> `drive_caller` panics on
/// `Drained`. Verified live against OTP 29.0.5: `spawn_monitor(M,F,A)` on an
/// absent module yields `{undef, [{M, F, A, []}]}`.
#[test]
fn spawn_opt_monitor_absent_mfa_wakes_parent_with_undef_down() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("spawn_opt_undef");

    compile(
        &erlc,
        &dir,
        "spawn_opt_undef",
        "-module(spawn_opt_undef).\n\
         -export([run/0]).\n\
         run() ->\n\
             %% no_such_mod:nope/2 does not exist.\n\
             {P, R} = erlang:spawn_opt(no_such_mod, nope, [x, y], [monitor]),\n\
             true = erlang:is_pid(P),\n\
             true = erlang:is_reference(R),\n\
             %% PARK on the DOWN -- the undef-exit fix must wake us.\n\
             receive\n\
                 {'DOWN', R, process, P, Why} -> {down, Why}\n\
             after 2000 -> no_down\n\
             end.\n",
    );

    let value = drive_caller(&dir, "spawn_opt_undef");
    let EtfTerm::Tuple(down) = &value else {
        panic!(
            "expected {{down, Reason}}, got {value:?} -- the monitoring parent was not woken by the undef child exit"
        );
    };
    assert_eq!(atom_str(&down[0]), "down", "parent must observe the DOWN");
    assert_undef_reason(&down[1], "no_such_mod", "nope", 2);
}

/// Regression: a normal (present-MFA) `spawn_opt(M, F, A, [monitor])` still
/// delivers `{'DOWN', Ref, process, Pid, normal}` and wakes the parked parent.
/// Guards the wake fix from over-firing or altering the normal-exit path.
#[test]
fn spawn_opt_monitor_present_mfa_delivers_normal_down() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("spawn_opt_ok");

    compile(
        &erlc,
        &dir,
        "spawn_opt_ok",
        "-module(spawn_opt_ok).\n\
         -export([run/0, child/0]).\n\
         child() -> ok.\n\
         run() ->\n\
             {P, R} = erlang:spawn_opt(spawn_opt_ok, child, [], [monitor]),\n\
             receive\n\
                 {'DOWN', R, process, P, Why} -> {down, Why}\n\
             after 2000 -> no_down\n\
             end.\n",
    );

    let value = drive_caller(&dir, "spawn_opt_ok");
    let EtfTerm::Tuple(down) = &value else {
        panic!("expected {{down, normal}}, got {value:?}");
    };
    assert_eq!(atom_str(&down[0]), "down");
    assert_eq!(
        atom_str(&down[1]),
        "normal",
        "present-MFA child exits normal; the parent must still be woken"
    );
}

/// Improper arg list (`[a|b]`, a cons with a non-nil tail): called
/// directly, the BIF RETURNS the `badarg` atom (the preloaded
/// `erlang.erl` wrapper is what turns that into an `error:badarg`
/// exception). This is the one input `erts_internal:spawn_request/4`
/// rejects synchronously (`erts_list_length` returns < 0).
#[test]
fn local_spawn_request_improper_arglist_returns_badarg_atom() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("badarg");

    compile(
        &erlc,
        &dir,
        "spawn_request_badarg",
        "-module(spawn_request_badarg).\n\
         -export([run/0]).\n\
         run() ->\n\
             erts_internal:spawn_request(io, format, [a|b], [monitor]).\n",
    );

    let value = drive_caller(&dir, "spawn_request_badarg");
    assert_eq!(
        atom_str(&value),
        "badarg",
        "improper arg list must make the BIF return the `badarg` atom, got {value:?}"
    );
}

/// Resilience + BEAM-compat: the legacy two-tuple `spawn({M, F})` form must
/// NOT panic the interpreter, and the spawned child must exit with the exact
/// OTP 29.0.5 reason.
///
/// OTP `erlang.erl` lowers `spawn({M,F}=MF) when is_atom(M), is_atom(F)` to
/// `erlang:spawn(erlang, apply, [MF, []])`, so the child runs
/// `erlang:apply({M,F}, [])`. A 2-tuple is not a fun, so `apply/2` raises
/// `error:{badfun, {M,F}}` with the stacktrace `[{erlang, apply, 2, []}]`.
/// Probed live against OTP 29.0.5 (`spawn_opt({mymod, worker}, [monitor])`):
///
/// ```text
/// {child_down_reason, {{badfun,{mymod,worker}}, [{erlang,apply,2,[]}]}}
/// ```
///
/// Regression guard: DREAM previously accepted `{M,F}` as a direct
/// `M:F/0` dispatch (`SpawnIntent::mfa(M, F, [])`), which routed the child
/// into a path that tripped the interpreter's `try_case` debug-assert
/// (`try_case entered with a live X[0]`) -- a HOST PANIC on user bytecode,
/// violating the resilience discipline (a crashing VM is worse than a typed
/// child exit). This test drives the full scheduler in `cargo test` (panics
/// are not swallowed here), so a regression to the panic path reds loudly.
///
/// The parent spawn-monitors the child and parks on the DOWN; the child's
/// clean `{badfun, ...}` exit must wake it.
#[test]
fn spawn_two_tuple_mf_exits_badfun_not_panic() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("spawn_mf_badfun");

    compile(
        &erlc,
        &dir,
        "spawn_mf_badfun",
        "-module(spawn_mf_badfun).\n\
         -export([run/0]).\n\
         run() ->\n\
             %% Legacy 2-tuple spawn form. `mymod:worker` need not exist:\n\
             %% OTP runs the child as erlang:apply({mymod,worker}, []), which\n\
             %% raises {badfun, {mymod,worker}} -- a non-fun is not callable.\n\
             {P, R} = erlang:spawn_opt({mymod, worker}, [monitor]),\n\
             true = erlang:is_pid(P),\n\
             true = erlang:is_reference(R),\n\
             receive\n\
                 {'DOWN', R, process, P, Why} -> {down, Why}\n\
             after 2000 -> no_down\n\
             end.\n",
    );

    // If `spawn({M,F})` panicked the interpreter, `drive_caller` would never
    // reach a terminal state (or the scheduler would panic mid-slot). Reaching
    // this assertion at all proves the VM survived.
    let value = drive_caller_with_otp(&dir, "spawn_mf_badfun", true);
    assert_eq!(value, pinned_caller_result(&dir, "spawn_mf_badfun"));
    let EtfTerm::Tuple(down) = &value else {
        panic!(
            "expected {{down, Reason}}, got {value:?} -- the monitoring parent \
             was not woken by the child's badfun exit (or the VM panicked)"
        );
    };
    assert_eq!(atom_str(&down[0]), "down", "parent must observe the DOWN");
    assert_badfun_apply_reason(&down[1], "mymod", "worker");
}

#[test]
fn native_apply_failures_keep_exact_pinned_exception_frames() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("native_apply_frames");
    compile(
        &erlc,
        &dir,
        "native_apply_frames",
        "-module(native_apply_frames).
-export([run/0]).
         run() -> [child({mymod,worker}, []), child(fun erlang:abs/1, []),
                   child(fun erlang:abs/1, not_a_list)].
         child(F, A) ->
             {P,R}=spawn_monitor(erlang,apply,[F,A]),
             receive {'DOWN',R,process,P,Why} -> Why after 2000 -> no_down end.
",
    );
    let expected = pinned_caller_result(&dir, "native_apply_frames");
    let actual = drive_caller_with_otp(&dir, "native_apply_frames", true);
    assert_eq!(
        actual, expected,
        "complete original child reasons and frames"
    );
}

/// Resilience: a `try spawn({M, F}) of ... catch ... end` around the legacy
/// two-tuple spawn must NOT panic the host.
///
/// OTP 29's compiler statically infers `spawn({mymod, worker})` (a literal
/// 2-tuple of atoms) as `no_return` and FOLDS the `try`'s success
/// continuation away -- the emitted bytecode is `call_ext erlang:spawn/1`
/// falling STRAIGHT into `try_case` with no intervening `try_end` + jump-past
/// (verified via `erlc -S`: `{'try',...}`, `{call_ext,...,spawn,1}`,
/// `{try_case,...}` with no `try_end`). The inference is wrong at runtime
/// (the spawn RETURNS a pid), so the caller reaches `try_case` with a live
/// X[0] -- a shape OTP's RELEASE emulator tolerates (`x(0) = x(3)`; the
/// `ASSERT(is_non_value(x(0)))` is debug-only).
///
/// Regression guard: DREAM's interpreter mirrored that ASSERT with a
/// `debug_assert!`, so a debug/test build PANICKED the host
/// (`try_case entered with a live X[0]`) on this OTP-emitted bytecode -- a
/// crashing VM on user bytecode, violating the resilience discipline. This
/// test compiles the exact folded shape with the pinned OTP `erlc` and drives
/// it through the full scheduler in `cargo test` (a debug build: the
/// `debug_assert` was live), so the old panic reds the test and the
/// graceful-degrade fix greens it. The assertion is simply that the VM
/// reaches a terminal state (any value) instead of aborting.
#[test]
fn try_around_spawn_two_tuple_mf_does_not_panic_host() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("try_spawn_mf");

    compile(
        &erlc,
        &dir,
        "try_spawn_mf",
        "-module(try_spawn_mf).\n\
         -export([run/0]).\n\
         run() ->\n\
             %% Literal 2-tuple: OTP's compiler folds the success path, so\n\
             %% `call_ext spawn/1` falls straight into `try_case`. The spawn\n\
             %% returns a pid at runtime, reaching try_case with a live X[0].\n\
             try spawn({mymod, worker}) of\n\
                 P -> {ok, P}\n\
             catch C:R:S -> {caught, C, R, S}\n\
             end.\n",
    );

    // Reaching here at all -- `drive_caller` returning instead of the
    // scheduler aborting on the interpreter `try_case` debug-assert -- is the
    // contract. The returned value is the post-fold garbage OTP also produces;
    // we only require the VM to have survived.
    let _value = drive_caller_with_otp(&dir, "try_spawn_mf", true);
}

/// Assert a reason matches OTP's `spawn({M,F})` child crash:
/// `{{badfun, {M, F}}, [{erlang, apply, 2, []}]}`. Verified live against OTP
/// 29.0.5.
fn assert_badfun_apply_reason(reason: &EtfTerm, module: &str, function: &str) {
    let EtfTerm::Tuple(outer) = reason else {
        panic!("reason not a tuple, got {reason:?}; expected {{{{badfun, {{M,F}}}}, ST}}");
    };
    assert_eq!(
        outer.len(),
        2,
        "badfun crash reason is a 2-tuple {{Reason, Stacktrace}}, got {reason:?}"
    );

    // outer[0] = {badfun, {M, F}}
    let EtfTerm::Tuple(bf) = &outer[0] else {
        panic!("inner reason not a tuple, got {:?}", outer[0]);
    };
    assert_eq!(bf.len(), 2, "badfun is a 2-tuple {{badfun, {{M,F}}}}");
    assert_eq!(
        atom_str(&bf[0]),
        "badfun",
        "inner reason tag must be `badfun`"
    );
    let EtfTerm::Tuple(mf) = &bf[1] else {
        panic!("badfun payload not the {{M,F}} tuple, got {:?}", bf[1]);
    };
    assert_eq!(
        mf.len(),
        2,
        "badfun payload is the original {{M,F}} 2-tuple"
    );
    assert_eq!(atom_str(&mf[0]), module, "badfun payload module");
    assert_eq!(atom_str(&mf[1]), function, "badfun payload function");

    // outer[1] = [{erlang, apply, 2, []}]
    let EtfTerm::List { elements, tail } = &outer[1] else {
        panic!("stacktrace not a list, got {:?}", outer[1]);
    };
    assert!(
        matches!(tail.as_ref(), EtfTerm::Nil),
        "stacktrace must be a proper list"
    );
    assert_eq!(elements.len(), 1, "stacktrace must contain one frame");
    let frame = &elements[0];
    let EtfTerm::Tuple(f) = frame else {
        panic!("stack frame not a tuple, got {frame:?}");
    };
    assert_eq!(
        f.len(),
        4,
        "stack frame is {{erlang, apply, 2, []}}, got {frame:?}"
    );
    assert_eq!(atom_str(&f[0]), "erlang", "frame module");
    assert_eq!(atom_str(&f[1]), "apply", "frame function");
    assert!(
        matches!(f[2], EtfTerm::SmallInteger(2) | EtfTerm::Integer(2)),
        "frame arity slot must be the integer 2, got {:?}",
        f[2]
    );
    assert!(
        matches!(f[3], EtfTerm::Nil),
        "frame location slot must be [], got {:?}",
        f[3]
    );
}

/// `{reply, error_only}` suppresses the success spawn_reply; only the monitor
/// DOWN arrives. This is the exact OTP 24+ contract that `erpc:multicall` and
/// distributed mnesia rely on.
///
/// OTP oracle (probed live, OTP 29.0.5):
///
/// ```text
/// R = erts_internal:spawn_request(M, F, A, [{reply, error_only}, monitor]),
/// %% no {spawn_reply, R, ok, _} arrives
/// {'DOWN', R, process, Pid, normal}    %% child ran to normal completion
/// ```
///
/// A regression here causes erpc:multicall's selective-receive to never match
/// (it only waits for the DOWN, not the spawn_reply) and the entire multicall
/// hangs, blocking distributed-mnesia cluster formation.
#[test]
fn local_spawn_request_reply_error_only_suppresses_success_reply() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("reply_error_only");

    compile(
        &erlc,
        &dir,
        "spawn_req_error_only",
        "-module(spawn_req_error_only).\n\
         -export([run/0, child/0]).\n\
         child() -> ok.\n\
         run() ->\n\
             R = erts_internal:spawn_request(\n\
                     spawn_req_error_only, child, [],\n\
                     [{reply, error_only}, monitor]),\n\
             true = erlang:is_reference(R),\n\
             receive\n\
                 {spawn_reply, R, _, _} -> got_spawn_reply_WRONG;\n\
                 {'DOWN', R, process, _, Why} -> {got_down, Why}\n\
             after 2000 -> timeout\n\
             end.\n",
    );

    let value = drive_caller(&dir, "spawn_req_error_only");
    let EtfTerm::Tuple(elems) = &value else {
        panic!(
            "expected {{got_down, Why}} -- {{reply, error_only}} must suppress the success \
             spawn_reply and deliver only the monitor DOWN. got {value:?}"
        );
    };
    assert_eq!(elems.len(), 2, "expected 2-tuple, got {value:?}");
    assert_eq!(
        atom_str(&elems[0]),
        "got_down",
        "first message must be the monitor DOWN, not a spawn_reply -- \
         {{reply, error_only}} suppresses the success spawn_reply"
    );
    assert_eq!(
        atom_str(&elems[1]),
        "normal",
        "child running child/0 exits normal -- DOWN reason must be normal"
    );
}

/// `{reply_tag, T}` renames the tag of the spawn_reply from the default
/// `spawn_reply` to `T`. The success reply arrives as `{T, Ref, ok, Pid}`.
///
/// OTP oracle (probed live, OTP 29.0.5):
///
/// ```text
/// R = erts_internal:spawn_request(M, F, A, [{reply_tag, my_tag}]),
/// {my_tag, R, ok, Pid}   %% custom-tagged spawn_reply, not {spawn_reply, ...}
/// ```
#[test]
fn local_spawn_request_custom_reply_tag() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("reply_tag");

    compile(
        &erlc,
        &dir,
        "spawn_req_reply_tag",
        "-module(spawn_req_reply_tag).\n\
         -export([run/0, child/0]).\n\
         child() -> ok.\n\
         run() ->\n\
             R = erts_internal:spawn_request(\n\
                     spawn_req_reply_tag, child, [],\n\
                     [{reply_tag, my_tag}]),\n\
             true = erlang:is_reference(R),\n\
             receive\n\
                 {my_tag, R, ok, _Pid} -> got_custom_tagged_reply;\n\
                 {spawn_reply, R, ok, _Pid} -> got_wrong_default_tagged_reply\n\
             after 2000 -> timeout\n\
             end.\n",
    );

    let value = drive_caller(&dir, "spawn_req_reply_tag");
    assert_eq!(
        atom_str(&value),
        "got_custom_tagged_reply",
        "{{reply_tag, my_tag}} must rename the spawn_reply tag from \
         `spawn_reply` to `my_tag` -- got {value:?}"
    );
}

/// `{monitor, [{tag, T}]}` sets up a monitor using `T` as the DOWN message
/// tag instead of the default `'DOWN'`. The DOWN arrives as `{T, Ref, process,
/// Pid, Why}`. The success spawn_reply is unaffected (still `{spawn_reply, ...}`).
///
/// OTP oracle (probed live, OTP 29.0.5):
///
/// ```text
/// R = erts_internal:spawn_request(M, F, A, [{monitor, [{tag, my_tag}]}]),
/// {spawn_reply, R, ok, Pid}           %% default-tagged success reply
/// {my_tag, R, process, Pid, normal}   %% custom-tagged DOWN
/// ```
///
/// This is the monitor-tag primitive that `erpc:multicall` uses (combined with
/// `{reply_tag, T}` and `{reply, error_only}` to get the erpc shape).
#[test]
fn local_spawn_request_monitor_custom_down_tag() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("monitor_tag");

    compile(
        &erlc,
        &dir,
        "spawn_req_monitor_tag",
        "-module(spawn_req_monitor_tag).\n\
         -export([run/0, child/0]).\n\
         child() -> ok.\n\
         run() ->\n\
             R = erts_internal:spawn_request(\n\
                     spawn_req_monitor_tag, child, [],\n\
                     [{monitor, [{tag, my_down_tag}]}]),\n\
             true = erlang:is_reference(R),\n\
             Reply = receive\n\
                 {spawn_reply, R, ok, _} -> got_default_spawn_reply;\n\
                 {my_down_tag, R, ok, _} -> got_wrong_tag_on_spawn_reply\n\
             after 2000 -> timeout_sr\n\
             end,\n\
             Down = receive\n\
                 {my_down_tag, R, process, _, Why} -> {got_custom_down, Why};\n\
                 {'DOWN', R, process, _, Why} -> {got_wrong_default_down, Why}\n\
             after 2000 -> timeout_down\n\
             end,\n\
             {Reply, Down}.\n",
    );

    let value = drive_caller(&dir, "spawn_req_monitor_tag");
    let EtfTerm::Tuple(elems) = &value else {
        panic!("expected {{Reply, Down}} 2-tuple -- got {value:?}");
    };
    assert_eq!(elems.len(), 2, "expected 2-tuple, got {value:?}");
    assert_eq!(
        atom_str(&elems[0]),
        "got_default_spawn_reply",
        "{{monitor, [{{tag, T}}]}} must not rename the spawn_reply tag -- \
         spawn_reply tag is still `spawn_reply`. got {:?}",
        elems[0]
    );
    let EtfTerm::Tuple(down) = &elems[1] else {
        panic!(
            "Down not a tuple: got {:?} -- {{monitor, [{{tag, T}}]}} must rename \
             the DOWN tag from 'DOWN' to the custom tag",
            elems[1]
        );
    };
    assert_eq!(
        atom_str(&down[0]),
        "got_custom_down",
        "DOWN must use the custom tag `my_down_tag`, not 'DOWN' -- got {:?}",
        elems[1]
    );
    assert_eq!(
        atom_str(&down[1]),
        "normal",
        "child/0 exits normally -- DOWN reason must be normal"
    );
}

/// The combined erpc:multicall shape: `{reply, error_only}` + `{reply_tag, T}` +
/// `{monitor, [{tag, T}]}`. No spawn_reply; the result is the custom-tagged DOWN:
/// `{T, Ref, process, Pid, normal}`.
///
/// OTP oracle (probed live, OTP 29.0.5):
///
/// ```text
/// T = my_erpc_tag,
/// R = erts_internal:spawn_request(M, F, A,
///         [{reply, error_only}, {reply_tag, T}, {monitor, [{tag, T}]}]),
/// {my_erpc_tag, R, process, Pid, normal}   %% custom-tagged DOWN, no spawn_reply
/// ```
///
/// This is the exact shape that `erpc:multicall/5` (`mcall_send_request/5` in
/// `lib/kernel/src/erpc.erl`) issues for each target node. The selective-receive
/// after the call waits for `{T, ReqId, ...}` and never matches `spawn_reply`
/// or `'DOWN'`. If DREAM sends either of those, the receive hangs forever, which
/// is the distributed-mnesia cluster-formation blocker.
#[test]
fn local_spawn_request_erpc_multicall_shape() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("erpc_shape");

    compile(
        &erlc,
        &dir,
        "spawn_req_erpc_shape",
        "-module(spawn_req_erpc_shape).\n\
         -export([run/0, child/0]).\n\
         child() -> ok.\n\
         run() ->\n\
             T = my_erpc_tag,\n\
             R = erts_internal:spawn_request(\n\
                     spawn_req_erpc_shape, child, [],\n\
                     [{reply, error_only}, {reply_tag, T},\n\
                      {monitor, [{tag, T}]}]),\n\
             true = erlang:is_reference(R),\n\
             receive\n\
                 {T, R, process, Pid, Why} -> {got_custom_down, Pid, Why};\n\
                 {'DOWN', R, process, _, _} -> got_wrong_default_down;\n\
                 {spawn_reply, R, _, _} -> got_wrong_default_spawn_reply;\n\
                 {T, R, _, _} -> got_wrong_four_element\n\
             after 2000 -> timeout\n\
             end.\n",
    );

    let value = drive_caller(&dir, "spawn_req_erpc_shape");
    let EtfTerm::Tuple(elems) = &value else {
        panic!(
            "expected {{got_custom_down, Pid, Why}} -- the erpc:multicall shape \
             ({{reply, error_only}} + {{reply_tag, T}} + {{monitor, [{{tag, T}}]}}) \
             must deliver a custom-tagged DOWN with no prior spawn_reply. got {value:?}"
        );
    };
    assert_eq!(
        elems.len(),
        3,
        "expected 3-tuple {{got_custom_down, Pid, Why}}, got {value:?}"
    );
    assert_eq!(
        atom_str(&elems[0]),
        "got_custom_down",
        "erpc:multicall shape must deliver the custom-tagged DOWN -- \
         'DOWN' or spawn_reply means the option tags were ignored. got {value:?}"
    );
    assert_eq!(
        atom_str(&elems[2]),
        "normal",
        "child/0 exits normally -- DOWN reason must be normal"
    );
}

/// The remote owner retains a gated child until the parent's actual reply
/// publication. A pre-entry kill must not publish DOWN ahead of that reply.
#[cfg(feature = "test-observability")]
#[test]
fn cross_home_spawn_request_reply_precedes_preentry_kill_down() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("cross-home-preentry-kill");
    compile(
        &erlc,
        &dir,
        "spawn_request_cross_home",
        r#"
-module(spawn_request_cross_home).
-export([run/0, run_normal/0, child/0, child/2]).
child() -> erlang:error(child_user_code_ran).
child(Parent, Argument) -> Parent ! {argument, self(), Argument}.
run_normal() ->
    Argument = {nested_args, [42, {kept, <<1,2,3>>}]},
    Ref = erts_internal:spawn_request(?MODULE, child, [self(), Argument],
                                    [monitor, {scheduler, 2}]),
    {spawn_reply, Ref, ok, Child} = receive Message1 -> Message1 after 2000 -> no_reply end,
    {argument, Child, Argument} = receive Message2 -> Message2 after 2000 -> no_argument end,
    {'DOWN', Ref, process, Child, normal} = receive Message3 -> Message3 after 2000 -> no_down end,
    {activated, Argument}.
run() ->
    Tag = {birth_reply, [42, {nested, []}]},
    Ref = erts_internal:spawn_request(?MODULE, child, [],
                                    [monitor, {reply_tag, Tag}, {scheduler, 2}]),
    First = receive Message1 -> Message1 after 2000 -> no_first end,
    {Tag, Ref, ok, Child} = First,
    Second = receive Message2 -> Message2 after 2000 -> no_second end,
    {'DOWN', Ref, process, Child, killed} = Second,
    {reply_before_down, killed}.
"#,
    );
    let bifs = BifTable::new();
    let bytes =
        std::fs::read(dir.join("spawn_request_cross_home.beam")).expect("read cross-home fixture");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse cross-home fixture");
    let module = lower(&repr, &bifs).expect("lower cross-home fixture");
    let mut primary = Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
    let owner = primary
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate cross-home fixture");
    let set =
        dreamvm_sched::SchedulerSet::build_with_home_of(primary, 2, std::sync::Arc::new(|_| 0));
    let mut schedulers = set.into_schedulers();
    assert_eq!(schedulers[0].scheduler_count(), 2);
    assert_eq!(
        schedulers[0]
            .vm_registries()
            .total_schedulers
            .load(std::sync::atomic::Ordering::Relaxed),
        2
    );
    let before = schedulers[1].test_resident_pids();
    let run = schedulers[0]
        .atom_table()
        .intern("run")
        .expect("intern run");
    let parent = schedulers[0].spawn_activated_module(
        owner.clone(),
        EntryPoint {
            function: run,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    let mut child = None;
    for _ in 0..20_000 {
        // Stop immediately after target admission, before another parent slot
        // can accept the receipt, publish its reply, or send the final ACK.
        let _ = schedulers[0].run_one();
        let _ = schedulers[1].run_one();
        child = schedulers[1]
            .test_resident_pids()
            .into_iter()
            .find(|pid| !before.contains(pid));
        if child.is_some() {
            break;
        }
    }
    let child = child.expect("the explicit second home admits one gated child");
    assert!(schedulers[1].test_contains_resident(&child));
    assert!(!schedulers[0].test_contains_resident(&child));
    schedulers[1].terminate_process(&child, dreamvm_process::ExitReason::Kill);
    let mut result = None;
    for _ in 0..20_000 {
        for scheduler in &mut schedulers {
            match scheduler.run_one() {
                RunResult::Exited(pid, _, value) if pid == parent => {
                    result = Some(
                        dreamvm_etf::owned_to_etf(value).expect("project exact reply/DOWN result"),
                    );
                }
                RunResult::Exception(pid, error) if pid == parent => {
                    panic!("cross-home parent raised: {error:?}");
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("cross-home proof must not terminate the VM");
                }
                RunResult::Drained => {
                    scheduler.park_for_pending_trap(1);
                }
                _ => {}
            }
        }
        if result.is_some() && !schedulers[1].test_contains_resident(&child) {
            break;
        }
    }
    assert_eq!(
        result,
        Some(EtfTerm::Tuple(vec![
            EtfTerm::Atom(erly_symbols::Atom::known("reply_before_down")),
            EtfTerm::Atom(erly_symbols::Atom::known("killed")),
        ]))
    );
    assert!(
        !schedulers[1].test_contains_resident(&child),
        "the exact child physically retires after its ordered DOWN"
    );
    // The same admitted target lane must also open ordinary user execution
    // and import its original nested argument graph after the acknowledgement.
    let run_normal = schedulers[0]
        .atom_table()
        .intern("run_normal")
        .expect("intern normal entry");
    let normal_parent = schedulers[0].spawn_activated_module(
        owner,
        EntryPoint {
            function: run_normal,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    let mut normal_result = None;
    for _ in 0..20_000 {
        for scheduler in &mut schedulers {
            match scheduler.run_one() {
                RunResult::Exited(pid, _, value) if pid == normal_parent => {
                    normal_result = Some(
                        dreamvm_etf::owned_to_etf(value).expect("project normal birth result"),
                    );
                }
                RunResult::Exception(pid, error) if pid == normal_parent => {
                    panic!("normal cross-home parent raised: {error:?}");
                }
                RunResult::Drained => {
                    scheduler.park_for_pending_trap(1);
                }
                _ => {}
            }
        }
        if normal_result.is_some() {
            break;
        }
    }
    assert_eq!(
        normal_result,
        Some(EtfTerm::Tuple(vec![
            EtfTerm::Atom(erly_symbols::Atom::known("activated")),
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(erly_symbols::Atom::known("nested_args")),
                EtfTerm::List {
                    elements: vec![
                        EtfTerm::SmallInteger(42),
                        EtfTerm::Tuple(vec![
                            EtfTerm::Atom(erly_symbols::Atom::known("kept")),
                            EtfTerm::Binary(vec![1, 2, 3]),
                        ])
                    ],
                    tail: Box::new(EtfTerm::Nil)
                },
            ]),
        ]))
    );
    std::fs::remove_dir_all(dir).expect("remove cross-home fixture scratch");
}
