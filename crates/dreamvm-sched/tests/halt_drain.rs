//! `init:stop/0` drains the run queue before the halt surfaces.
//!
//! OTP's `init:stop/0` is asynchronous (`init.erl:536`: `init ! {stop,stop}`,
//! returns `ok` immediately); the actual halt sits behind init's orderly
//! shutdown walk, which takes many scheduling rounds. The practical effect:
//! every already-runnable process gets its slots first -- in particular the
//! shell's synchronous io round-trip after `q().`, so the `ok` echo and the
//! next prompt reach the tty before the VM exits.
//!
//! DREAM used to surface `RunResult::HaltRequested` at the end of the very
//! slot that called `init:stop`, preempting all pending message-driven io
//! (the REPL's `q().` printed nothing). The scheduler now arms a halt-drain
//! state instead and surfaces the halt when the run queue empties (or a slot
//! budget expires, so a busy-looping process cannot postpone the halt
//! forever).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};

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
        "dreamvm-halt-drain-{tag}-{}-{:?}",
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

/// A process spawned BEFORE `init:stop/0` runs to completion before the
/// halt surfaces. The parent spawns a child, calls `init:stop()`, and
/// exits; the child must still get its slot (two `Exited` results before
/// `HaltRequested`).
#[test]
fn runnable_processes_drain_before_halt_surfaces() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.1 not installed");
        return;
    };
    let dir = unique_tmpdir("drain");

    compile(
        &erlc,
        &dir,
        "halt_drain_caller",
        "-module(halt_drain_caller).\n\
         -export([run/0, child/0]).\n\
         run() ->\n\
             spawn(halt_drain_caller, child, []),\n\
             init:stop(),\n\
             parent_done.\n\
         child() ->\n\
             child_done.\n",
    );

    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    sched.code_path_mut().add_pathz(dir.clone());

    let bytes = std::fs::read(dir.join("halt_drain_caller.beam")).expect("read caller .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse caller");
    let module: DreamModule =
        lower(&repr, &TableLowerer(sched.atom_table()), &BifTable::new()).expect("lower caller");
    sched.register_module(Arc::new(module.clone()));

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let _entry = sched.spawn(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let mut exited = 0usize;
    let mut halt_code = None;
    for _ in 0..4_000 {
        match sched.run_one() {
            RunResult::Exited(..) => exited += 1,
            RunResult::HaltRequested(code) => {
                halt_code = Some(code);
                break;
            }
            RunResult::Drained => {
                panic!("scheduler drained without surfacing the armed halt");
            }
            _ => {}
        }
    }

    assert_eq!(
        halt_code,
        Some(0),
        "init:stop() must surface HaltRequested(0) once the queue drains"
    );
    assert_eq!(
        exited, 2,
        "both the parent and the spawned child must exit before the halt \
         surfaces (the drain gives already-runnable processes their slots)"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
