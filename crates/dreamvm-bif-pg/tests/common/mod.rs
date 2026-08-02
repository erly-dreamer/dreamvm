//! A real, pumped VM for the pg host-BIF test harnesses.
//!
//! # Why these tests need a scheduler
//!
//! Today's pg host talks only to its own Mode-A erly `Node`, so it emits no
//! `HostOp`s and a harness with no `ProcessTable` and no `Scheduler` is
//! survivable -- there is nothing to drain. That stops being true with the
//! substrate move (`docs/process/backlog.md`, "Move the pg host onto
//! `DreamSubstrateTx`"): each scope gets a real resident pid, which makes scope
//! creation a `SpawnChildRequest` round-trip. With nothing draining that
//! request these tests would *hang* on the reply rather than fail, and a
//! hanging preflight is far worse than a failing one. The pump is what keeps
//! the failure mode ordinary.
//!
//! # Why the pump owns the scheduler on its own thread
//!
//! `PgHostBifDispatch::dispatch` is called off any scheduler slot here, so its
//! native trap takes the `block_on` fallback and the *test* thread is the one
//! that waits. The test thread therefore cannot also be the thing calling
//! `run_one`. That is the mirror image of
//! `dreamvm-host-runtime/tests/global_name_server_roundtrip.rs`, where the
//! async side blocks and the test thread pumps: same two-thread topology, roles
//! swapped.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_sched::{RunResult, Scheduler};
use dreamvm_term::{NodeIdentityReservation, VmIdentityDomain};
use erly_symbols::NodeName;

/// A real [`Scheduler`] -- and so a real `ProcessTable` -- driven by a
/// background thread for as long as this value lives.
///
/// The scheduler is owned by the pump thread: nothing in these tests reads the
/// process table directly, and handing it back through a lock would only invite
/// a reader that races the drain. What the tests need is the identity domain
/// the table mints from, which is what `spawn_in_domain` is given, so the pg
/// host and the scheduler agree on one authority.
pub struct SchedulerPump {
    identity_domain: VmIdentityDomain,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl SchedulerPump {
    /// Build a scheduler bound to `node`, activate its distribution
    /// incarnation, and start pumping it.
    ///
    /// # Panics
    ///
    /// Panics when `node` is not a valid node name, when the fresh domain will
    /// not reserve or activate a distribution incarnation (it is brand new, so
    /// this means the identity machinery itself is broken), or when the pump
    /// thread cannot be spawned.
    pub fn start(node: &str) -> Self {
        let scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
        let identity_domain = scheduler.process_table().identity_domain().clone();
        let incarnation = identity_domain
            .begin_distribution_incarnation()
            .expect("reserve pg test incarnation");
        let mut reservation =
            NodeIdentityReservation::select(NodeName::parse(node).expect("valid pg host node"), 4);
        identity_domain
            .activate_distribution(&incarnation, &mut reservation)
            .expect("activate pg test identity");

        let stop = Arc::new(AtomicBool::new(false));
        let pump_stop = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("pg-test-scheduler-pump".to_owned())
            .spawn(move || {
                let mut scheduler = scheduler;
                while !pump_stop.load(Ordering::Relaxed) {
                    // `Drained` is not "nothing left to do" (see `RunResult`),
                    // it is "nothing runnable right now" -- the reply we are
                    // waiting for may still be in flight on a tokio worker. So
                    // a drain only stops the spin, it never ends the pump.
                    if matches!(scheduler.run_one(), RunResult::Drained) {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
            })
            .expect("pg test scheduler pump thread spawns");

        Self {
            identity_domain,
            stop,
            thread: Some(thread),
        }
    }

    /// The identity authority the pumped scheduler's process table mints from.
    pub fn identity_domain(&self) -> &VmIdentityDomain {
        &self.identity_domain
    }
}

impl Drop for SchedulerPump {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
