//! Differential oracle (PROBE): scheduler run-queue ordering of a
//! reply-then-exit worker's message-reply wakeup vs its linked supervisor's
//! EXIT-signal wakeup.
//!
//! See `fixtures_src/sched_stop_order.erl`. OTP 29.0.1 returns `true`
//! (the linked "supervisor" processes the worker's EXIT before answering the
//! caller's synchronous query). DREAM must match.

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

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

const SRC: &str = include_str!("fixtures_src/sched_stop_order.erl");

#[test]
fn stop_reply_vs_linked_exit_order_matches_otp() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.1 not installed");
        return;
    };
    let mut dir = std::env::temp_dir();
    dir.push(format!("dreamvm-stop-order-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("mkdir");
    let erl = dir.join("sched_stop_order.erl");
    std::fs::write(&erl, SRC).expect("write .erl");
    let status = Command::new(&erlc)
        .arg("-o")
        .arg(&dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc failed");

    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    sched.code_path_mut().add_pathz(dir.clone());
    let bytes = std::fs::read(dir.join("sched_stop_order.beam")).expect("read .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse");
    let module: DreamModule =
        lower(&repr, &TableLowerer(sched.atom_table()), &BifTable::new()).expect("lower");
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

    let mut consecutive_drains = 0;
    let mut value = None;
    for _ in 0..50_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, v) if pid == entry => {
                value = Some(v);
                break;
            }
            RunResult::Exception(pid, err) if pid == entry => {
                panic!("fixture raised: {err:?}")
            }
            RunResult::Drained => {
                consecutive_drains += 1;
                if consecutive_drains >= 200 {
                    panic!("drained without progress")
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            _ => consecutive_drains = 0,
        }
    }
    let value = value.expect("fixture did not exit");
    let got = match value.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        other => panic!("expected atom, got {other:?}"),
    };
    assert_eq!(
        got, "true",
        "OTP 29.0.1 returns `true` (supervisor processed worker EXIT before \
         answering caller query); DREAM returned `{got}`"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
