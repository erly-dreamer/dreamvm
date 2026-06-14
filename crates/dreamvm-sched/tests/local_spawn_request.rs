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
//! Differential anchor (OTP 29.0.1, `erts_internal:spawn_request/4`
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
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{ReprView, Term};

fn erlc_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let erlc = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1/bin/erlc");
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

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

/// Lower + register `<caller>.beam`, spawn `caller:run()`, drive to
/// completion. Returns the entry pid's exit value.
fn drive_caller(dir: &Path, caller: &str) -> Term {
    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    sched.code_path_mut().add_pathz(dir.to_path_buf());

    let bytes = std::fs::read(dir.join(format!("{caller}.beam"))).expect("read caller .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse caller");
    let module: DreamModule =
        lower(&repr, &TableLowerer(sched.atom_table()), &BifTable::new()).expect("lower caller");
    sched.register_module(std::sync::Arc::new(module.clone()));

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    for _ in 0..20_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if pid == entry => return value,
            RunResult::Exception(pid, err) if pid == entry => {
                panic!("entry raised: {err:?}")
            }
            RunResult::Drained => panic!("scheduler drained with no exit"),
            _ => {}
        }
    }
    panic!("entry did not reach a terminal state in 20000 slots")
}

fn atom_str(t: &Term) -> String {
    match t.view() {
        ReprView::Atom(a) => a.atom().as_str().to_owned(),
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
        eprintln!("skipping: mise OTP 29.0.1 not installed");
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
    let ReprView::Tuple(elems) = value.view() else {
        panic!("expected {{Reply, Down}} 2-tuple, got {value:?}");
    };
    assert_eq!(elems.len(), 2, "expected 2-tuple, got {value:?}");

    let ReprView::Tuple(reply) = elems[0].view() else {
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

    let ReprView::Tuple(down) = elems[1].view() else {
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
        eprintln!("skipping: mise OTP 29.0.1 not installed");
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
    let ReprView::Tuple(elems) = value.view() else {
        panic!("expected {{Reply, Down}} 2-tuple, got {value:?}");
    };
    assert_eq!(elems.len(), 2, "expected 2-tuple, got {value:?}");

    // The spawn STILL succeeds -- a mismatched arity is NOT a badarg reply.
    let ReprView::Tuple(reply) = elems[0].view() else {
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
    let ReprView::Tuple(down) = elems[1].view() else {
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
/// 29.0.1 (`spawn_monitor` / `spawn(M,F,A)` / `spawn_request`).
fn assert_undef_reason(reason: &Term, module: &str, function: &str, arity: usize) {
    let ReprView::Tuple(t) = reason.view() else {
        panic!("reason not a tuple, got {reason:?} -- expected {{undef, [...]}}");
    };
    assert_eq!(t.len(), 2, "undef reason is a 2-tuple, got {reason:?}");
    assert_eq!(
        atom_str(&t[0]),
        "undef",
        "reason tag must be `undef`, not `noproc`"
    );

    // Second element: a single-element list [{M, F, Args, []}].
    let ReprView::Cons(frame, tail) = t[1].view() else {
        panic!("undef stacktrace not a cons, got {:?}", t[1]);
    };
    assert!(
        matches!(tail.view(), ReprView::Nil),
        "undef stacktrace must be a single-frame list, got extra tail {tail:?}"
    );

    // The frame: {M, F, Args, []}.
    let ReprView::Tuple(f) = frame.view() else {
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
    let mut count = 0usize;
    let mut cur = f[2].clone();
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(_, t) => {
                count += 1;
                cur = t.clone();
            }
            other => panic!("frame args not a proper list: {other:?}"),
        }
    }
    assert_eq!(
        count, arity,
        "frame args list length must equal the call arity"
    );

    // Fourth element: the location slot, an empty list.
    assert!(
        matches!(f[3].view(), ReprView::Nil),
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
/// `Drained`. Verified live against OTP 29.0.1: `spawn_monitor(M,F,A)` on an
/// absent module yields `{undef, [{M, F, A, []}]}`.
#[test]
fn spawn_opt_monitor_absent_mfa_wakes_parent_with_undef_down() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.1 not installed");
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
    let ReprView::Tuple(down) = value.view() else {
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
        eprintln!("skipping: mise OTP 29.0.1 not installed");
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
    let ReprView::Tuple(down) = value.view() else {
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
        eprintln!("skipping: mise OTP 29.0.1 not installed");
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
