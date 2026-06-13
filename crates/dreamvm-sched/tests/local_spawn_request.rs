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
/// The matching `{'DOWN', Ref, process, Pid, {undef, _}}` that OTP then
/// delivers is NOT asserted here: DREAM's shared spawn-intent path exits
/// an undefined-MFA child with reason `noproc` (should be `undef`) and
/// does not wake the monitoring parent on that exit. That defect is in
/// `drain_spawn_intents` (`dreamvm-sched`), shared by `spawn_opt/4`, and
/// is disjoint from this compat item -- see the backlog follow-up.
#[test]
fn local_spawn_request_arity_mismatch_spawns_success_reply_not_badarg() {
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
             receive\n\
                 {spawn_reply, R, S, P} when is_pid(P) -> {reply, S}\n\
             after 2000 -> no_reply\n\
             end.\n",
    );

    let value = drive_caller(&dir, "spawn_request_undef");

    // The spawn STILL succeeds -- a mismatched arity is NOT a badarg reply.
    // The caller's `receive` returns `{reply, S}` where `S` is the status
    // field of the `{spawn_reply, Ref, S, Pid}` message.
    let ReprView::Tuple(reply) = value.view() else {
        panic!(
            "expected the {{reply, S}} marker tuple, got {value:?} -- OTP sends a SUCCESS spawn_reply even for a doomed arity-mismatched spawn (must not be {{error, badarg}})"
        );
    };
    assert_eq!(atom_str(&reply[0]), "reply", "expected a spawn_reply");
    assert_eq!(
        atom_str(&reply[1]),
        "ok",
        "OTP spawns the doomed process and sends a success reply -- NOT {{error, badarg}}"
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
