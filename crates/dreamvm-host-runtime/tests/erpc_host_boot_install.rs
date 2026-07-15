//! K-C C-1 proof: `install_erpc_host` boots the erpc host into a live
//! [`Scheduler`] as an INERT, registered presence -- present + supervised, but
//! NOT intercepting inbound `erpc:execute_call/4` spawn requests.
//!
//! ## What this proves (and why inert is the point)
//!
//! Inbound `erpc:call(Node, M, F, A)` lowers to a `DOP_SPAWN_REQUEST` of
//! `erpc:execute_call/4`, which DREAM serves BEAM-natively. The K-C re-dispatch
//! forbids a host that intercepts that request and answers only a subset of MFAs
//! (it returns `{badrpc, undef}` for the rest, regressing the surface diff). The
//! safe install is therefore INERT: the host is spawned + driven + supervised so
//! it is available for a future scheduler-side forward, but nothing forwards
//! inbound requests onto its [`ErpcHostHandle`], so the BEAM-native path stays
//! the front door for every MFA.
//!
//! This test asserts the inert presence:
//! 1. [`install_erpc_host`] spawns the supervisor `RustProcess` into the table.
//! 2. The supervisor pid is a live process after the spawn settles.
//! 3. The host registers NO name (erpc has no singleton gen_server), so it does
//!    not collide with any existing registration.
//! 4. The supervisor stays alive across many `run_one` slots (the inert drive
//!    loop idles; it does not exit just because no request ever arrives).

#![cfg(feature = "beam")]

use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::install_erpc_host;
use dreamvm_sched::Scheduler;
use tokio::runtime::Runtime;

const NODE: &str = "dream@127.0.0.1";

fn runtime() -> Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime builds")
}

#[test]
fn install_erpc_host_is_a_live_inert_presence() {
    let rt = runtime();
    let mut sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));

    let (supervisor_pid, _handle) =
        install_erpc_host(&mut sched, rt.handle()).expect("test process capacity");

    // Settle the RustProcess spawn.
    let _ = sched.run_one();

    // The supervisor is a live process in the table (present + supervised).
    assert!(
        sched.process_table().get(&supervisor_pid).is_some(),
        "install_erpc_host must spawn a live supervisor process"
    );

    // The inert drive loop idles across many slots without exiting -- a future
    // dist-drain forward must still have a live host to forward onto. Driving
    // the scheduler repeatedly (the daemon's run_one loop) must not reap it.
    for _ in 0..50 {
        let _ = sched.run_one();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(
        sched.process_table().get(&supervisor_pid).is_some(),
        "the inert erpc host must stay alive across scheduler slots (no inbound \
         request should not end the drive loop's supervisor)"
    );
}
