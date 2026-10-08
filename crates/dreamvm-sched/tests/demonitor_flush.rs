//! `erlang:demonitor(Ref, [flush])` scrubs an already-fired monitor's DOWN.
//!
//! When the monitored process exits before the demonitor, the DOWN signal is
//! converted into a mailbox message at the observer's next receive and the
//! `monitors_out[ref]` entry is removed (a fired monitor is deactivated, per
//! OTP). A later `demonitor(Ref, [flush])` then finds no live monitor.
//! OTP's `demonitor_2` (`erts/emulator/beam/bif.c`) still traps to
//! `erts_internal:flush_monitor_messages/3` in that arm. The selected runtime
//! executes that pinned OTP receive body after settling the demonitor.
//!
//! DREAM used to skip the flush in the ref-not-found arm,
//! leaving the stale DOWN in the mailbox. The deterministic victim: every
//! `proc_lib:start_link`-synced transient child that exits fast;
//! `kernel_sup`'s `on_load` child made every `dreamvm erl` boot log
//! "Supervisor received unexpected message: {'DOWN', ...}".

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
use dreamvm_test_toolchain::OtpInstallation;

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

/// The proc_lib sync_start shape with an explicit child-exit barrier.
/// A second monitor's DOWN proves the child has exited while leaving the
/// original monitor's DOWN in the mailbox; demonitor must still scrub it.
#[test]
fn demonitor_flush_scrubs_already_fired_monitor() {
    let Ok(otp) = OtpInstallation::discover() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let erlc = otp.executable("erlc").expect("pinned OTP erlc");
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
             SyncRef = erlang:monitor(process, Pid),\n\
             %% The ack precedes exit. Wait for the second monitor's DOWN\n\
             %% to prove termination, leaving Ref's stale DOWN unconsumed.\n\
             receive child_ack -> ok end,\n\
             receive {'DOWN', SyncRef, process, Pid, normal} -> ok end,\n\
             true = erlang:demonitor(Ref, [flush, info]) =:= false,\n\
             %% OTP: an inactive monitor's stale DOWN must be gone.\n\
             receive\n\
                 {'DOWN', Ref, process, Pid, normal} -> down_leaked\n\
             after 0 -> flushed_ok\n\
             end.\n\
         child(Parent) ->\n\
             Parent ! child_ack,\n\
             done.\n",
    );

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime services selected port demonitor authority");
    let _runtime_context = runtime.enter();
    let mut sched =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    sched.code_path_mut().add_pathz(dir.clone());

    let helper_path = otp
        .app_ebin("erts")
        .expect("pinned OTP erts application")
        .join("erts_internal.beam");
    let helper_bytes = std::fs::read(helper_path).expect("read pinned erts_internal.beam");
    let helper_repr = dreamvm_loader::parse_beam(&helper_bytes).expect("parse pinned flush helper");
    let helper = lower(&helper_repr, &BifTable::new()).expect("lower pinned flush helper");
    sched
        .activate_portable_module(Arc::new(helper))
        .expect("activate exact pinned flush helper owner");

    let bytes = std::fs::read(dir.join("demonitor_flush_fired.beam")).expect("read caller .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse caller");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower caller");
    let module = sched
        .activate_portable_module(Arc::new(module))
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

    let mut value = None;
    for _ in 0..4_000 {
        match sched.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, v) if pid == entry => {
                value = Some(v);
                break;
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("entry exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, err) if pid == entry => {
                if let dreamvm_interp::InterpError::OwnedUncaughtException(exception) = &err {
                    panic!(
                        "entry raised {:?}: {:?}, stack {:?}",
                        exception.class(),
                        dreamvm_etf::owned_to_etf(exception.reason().clone()),
                        dreamvm_etf::owned_to_etf(exception.stacktrace().clone()),
                    );
                }
                panic!("entry raised: {err:?}")
            }
            RunResult::Drained => panic!("scheduler drained with no exit"),
            _ => {}
        }
    }

    let value = value.expect("entry did not exit in 4000 slots");
    assert_eq!(
        value.as_portable_atom().map(|atom| atom.as_str()),
        Some("flushed_ok"),
        "demonitor(Ref, [flush]) must scrub an already-fired monitor's DOWN"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
