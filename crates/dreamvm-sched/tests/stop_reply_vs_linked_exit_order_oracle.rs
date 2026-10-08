//! Differential oracle (PROBE): scheduler run-queue ordering of a
//! reply-then-exit worker's message-reply wakeup vs its linked supervisor's
//! EXIT-signal wakeup.
//!
//! See `fixtures_src/sched_stop_order.erl`. OTP 29.0.5 returns `true`
//! (the linked "supervisor" processes the worker's EXIT before answering the
//! caller's synchronous query). DREAM must match.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};

fn erlc_path() -> Option<PathBuf> {
    let erlc = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .executable("erlc")
        .ok()?;
    erlc.is_file().then_some(erlc)
}

const SRC: &str = include_str!("fixtures_src/sched_stop_order.erl");

#[test]
fn stop_reply_vs_linked_exit_order_matches_otp() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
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

    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut sched =
        Scheduler::new(AtomTable::default(), bifs.clone()).expect("qualified test VM clock");
    for name in ["otp/erlang", "otp/erts_internal"] {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
            .expect("parse pinned process wrapper");
        let module = lower(&repr, &bifs).expect("lower pinned process wrapper");
        sched
            .activate_portable_module(Arc::new(module))
            .expect("activate pinned process wrapper");
    }
    sched.code_path_mut().add_pathz(dir.clone());
    let bytes = std::fs::read(dir.join("sched_stop_order.beam")).expect("read .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse");
    let module: DreamModule = lower(&repr, &bifs).expect("lower");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate exact fixture owner");
    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn_activated_module(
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
    let projected = dreamvm_etf::owned_to_etf(value).expect("project exact fixture return");
    let got = match &projected {
        erly_etf::Term::Atom(a) => a.as_str().to_string(),
        other => panic!("expected atom, got {other:?}"),
    };
    assert_eq!(
        got, "true",
        "OTP 29.0.5 returns `true` (supervisor processed worker EXIT before \
         answering caller query); DREAM returned `{got}`"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
