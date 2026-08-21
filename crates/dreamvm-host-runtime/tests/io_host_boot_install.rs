//! K-C C-2 proof: `install_io_host` boots the group-leader io device into a live
//! [`Scheduler`] as an ADDITIVE, non-rerouting presence.
//!
//! ## What this proves (and why additive is the point)
//!
//! The K-C re-dispatch forbids an io install that reroutes the daemon's default
//! output (the prior attempt's StdoutSink broke the logger formatter diff). The
//! safe install is ADDITIVE: the device is present + supervised + registered
//! under `group_leader` (a DISCOVERY-ONLY name -- it does NOT change any
//! process's per-process `group_leader()` field, which is what OTP resolves I/O
//! through), and it renders to a discard sink so it produces no host-fd output.
//!
//! This test asserts the additive presence:
//! 1. [`install_io_host`] spawns the supervisor `RustProcess` into the table.
//! 2. `group_leader` resolves to the supervisor pid (the host is registered /
//!    discoverable).
//! 3. The supervisor is a live process and stays alive across scheduler slots.
//!
//! The "no rerouting" half is proven by the daemon-level logger diffs
//! (`dream_logger_surface` / `dream_logger_handler_runtime`), which stay green
//! with the install wired into boot.

#![cfg(feature = "beam")]

mod common;

use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::install_io_host;
use dreamvm_process::RegName;
use dreamvm_term::AtomIndex;
use erly_symbols::Atom;
use tokio::runtime::Runtime;

const NODE: &str = "dream@127.0.0.1";

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn runtime() -> Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime builds")
}

#[test]
fn install_io_host_registers_group_leader_additively() {
    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));

    let supervisor_pid = install_io_host(&mut sched, rt.handle()).expect("test process capacity");

    // Drain the HostOp::Register so the name resolves.
    let _ = sched.run_one();

    let resolved =
        sched
            .process_services()
            .whereis_name(&AtomIndex::pack(atom("group_leader"), 0, 0));
    assert_eq!(
        resolved,
        Some(RegName::Pid(supervisor_pid.clone())),
        "install_io_host must register group_leader to the supervisor pid \
         (discovery-only; it does not change any process's GL field)"
    );

    // The device supervisor stays alive across scheduler slots (the additive
    // device idles on a discard sink; nothing should reap it).
    for _ in 0..30 {
        let _ = sched.run_one();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(
        sched.test_contains_resident(&supervisor_pid),
        "the additive io device must stay alive across scheduler slots"
    );
}
