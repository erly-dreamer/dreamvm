//! BEAM-compat: spawning a process whose entry MFA is a native BIF must run
//! the BIF and exit `normal`, not exit `undef`.
//!
//! ## The divergence
//!
//! `spawn(erlang, send, [Pid, Msg])` (and analogous calls where the target
//! M:F/A is a registered native BIF) must:
//!
//! 1. Actually execute the BIF (so the send DELIVERS the message).
//! 2. Exit the child `normal` (the BIF return value is discarded by OTP's
//!    `spawn_init`).
//!
//! Before the `drain_spawn_intents` fix, DREAM resolved the entry IP from the
//! loaded module's bytecode `functions` map. For a C-BIF declaration the
//! preloaded OTP `.beam` body is `erlang:nif_error(undefined)`, so DREAM
//! jumped into that stub body and the child exited `{undefined, []}` instead
//! of `normal`. The BIF intercept that normally fires at the `call_ext` CALL
//! SITE was bypassed because the spawn-intent path jumped directly into the
//! body, skipping the dispatch-table check.
//!
//! ## The fix
//!
//! `drain_spawn_intents` now calls `dispatch_spawn_target_bif` before falling
//! through to the bytecode IP lookup. If the MFA resolves to a synchronous
//! registered BIF (process-context or context-free), it is dispatched directly
//! and the child's `ExitReason` is derived from the BIF result -- mirroring
//! OTP's `spawn_init({M,F,A}) -> apply(M, F, A)` path.
//!
//! ## Differential anchor (OTP 29.0.1, verified live)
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
//! Skips cleanly when the `mise`-pinned OTP 29.0.1 `erlc` is absent.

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

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

/// Build a scheduler, register `<caller>.beam`, spawn `caller:run()`, drive to
/// completion, return the entry pid's exit value.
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
        eprintln!("skipping: mise OTP 29.0.1 not installed");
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
    let ReprView::Tuple(elems) = value.view() else {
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

    let ReprView::Tuple(down) = elems[1].view() else {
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
/// Exercises the second arm of `dispatch_spawn_target_bif` (the `bif_table`
/// arm) in contrast to the `process_bif_table` arm above.
#[test]
fn spawn_into_context_free_bif_exits_normal() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.1 not installed");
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
    let ReprView::Tuple(down) = value.view() else {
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

/// `spawn_monitor(no_mod, no_fun, [])`:
///
/// A genuinely absent MFA must still exit `undef` with the OTP stacktrace
/// shape -- the BIF-entry intercept must not swallow real undef cases.
/// Regression guard: the fix must not change the behaviour for non-BIF MFAs.
#[test]
fn spawn_into_genuine_undef_still_exits_undef() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.1 not installed");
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
    let ReprView::Tuple(down) = value.view() else {
        panic!("expected {{down, Reason}}, got {value:?}");
    };
    assert_eq!(atom_str(&down[0]), "down");

    // The reason must be the OTP undef shape, NOT `normal`.
    let reason = &down[1];
    let ReprView::Tuple(t) = reason.view() else {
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
        eprintln!("skipping: mise OTP 29.0.1 not installed");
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
    let ReprView::Tuple(down) = value.view() else {
        panic!("expected {{down, normal}}, got {value:?}");
    };
    assert_eq!(atom_str(&down[0]), "down");
    assert_eq!(
        atom_str(&down[1]),
        "normal",
        "spawn into a user bytecode function must still exit normal after the BIF-intercept fix"
    );
}
