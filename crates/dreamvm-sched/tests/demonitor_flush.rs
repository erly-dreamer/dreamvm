//! `erlang:demonitor(Ref, [flush])` scrubs an already-fired monitor's DOWN.
//!
//! When the monitored process exits before the demonitor, the DOWN signal is
//! converted into a mailbox message at the observer's next receive and the
//! `monitors_out[ref]` entry is removed (a fired monitor is deactivated, per
//! OTP). A later `demonitor(Ref, [flush])` then finds no live monitor -- but
//! OTP's `demonitor_2` (`erts/emulator/beam/bif.c:636-643`) still traps to
//! `erts_internal:flush_monitor_messages/3` in that arm: flush is
//! unconditional when requested.
//!
//! DREAM's `demonitor_impl` used to skip the flush in the ref-not-found arm,
//! leaving the stale DOWN in the mailbox. The deterministic victim: every
//! `proc_lib:start_link`-synced transient child that exits fast --
//! `kernel_sup`'s `on_load` child made every `dream erl` boot log
//! "Supervisor received unexpected message: {'DOWN', ...}".

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::ReprView;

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
        "dreamvm-demonitor-flush-{tag}-{}-{:?}",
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

/// The proc_lib sync_start shape: the child acks and exits normal before
/// the parent demonitors. The parent's selective receive for the ack
/// converts the DOWN into a mailbox message (deactivating the monitor);
/// `demonitor(Ref, [flush])` must still scrub it.
#[test]
fn demonitor_flush_scrubs_already_fired_monitor() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.1 not installed");
        return;
    };
    let dir = unique_tmpdir("fired");

    compile(
        &erlc,
        &dir,
        "demonitor_flush_fired",
        "-module(demonitor_flush_fired).\n\
         -export([run/0, child/1]).\n\
         run() ->\n\
             Self = self(),\n\
             %% Single-scheduler determinism: the child does not run until\n\
             %% this process yields, so the monitor is established before\n\
             %% the child's ack + normal exit.\n\
             Pid = spawn(demonitor_flush_fired, child, [Self]),\n\
             Ref = erlang:monitor(process, Pid),\n\
             %% The child acks then exits normal; draining the ack also\n\
             %% drains the DOWN into the mailbox (fired monitor).\n\
             receive child_ack -> ok end,\n\
             true = erlang:demonitor(Ref, [flush, info]) =:= false,\n\
             %% OTP: flush is unconditional -- the stale DOWN must be gone.\n\
             receive\n\
                 {'DOWN', Ref, process, Pid, normal} -> down_leaked\n\
             after 0 -> flushed_ok\n\
             end.\n\
         child(Parent) ->\n\
             Parent ! child_ack,\n\
             done.\n",
    );

    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    sched.code_path_mut().add_pathz(dir.clone());

    let bytes = std::fs::read(dir.join("demonitor_flush_fired.beam")).expect("read caller .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse caller");
    let module: DreamModule =
        lower(&repr, &TableLowerer(sched.atom_table()), &BifTable::new()).expect("lower caller");
    sched.register_module(Arc::new(module.clone()));

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let mut value = None;
    for _ in 0..4_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, v) if pid == entry => {
                value = Some(v);
                break;
            }
            RunResult::Exception(pid, err) if pid == entry => {
                panic!("entry raised: {err:?}")
            }
            RunResult::Drained => panic!("scheduler drained with no exit"),
            _ => {}
        }
    }

    let value = value.expect("entry did not exit in 4000 slots");
    match value.view() {
        ReprView::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "flushed_ok",
            "demonitor(Ref, [flush]) must scrub an already-fired monitor's \
             DOWN from the mailbox (OTP flushes unconditionally)"
        ),
        other => panic!("expected flushed_ok, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}
