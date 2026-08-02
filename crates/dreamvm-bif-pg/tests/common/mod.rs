//! A real, pumped VM for the pg host-BIF test harnesses.
//!
//! # Why these tests need a scheduler
//!
//! The pg host drives `DreamSubstrateTx`, and every scope it serves is a real
//! process in a real `ProcessTable`: scope creation is a `SpawnChildRequest`
//! round-trip, member monitors and scope-name registrations are `HostOp`s, and
//! all of it needs something on the other end. With nothing draining those
//! these tests would *hang* on a reply rather than fail, and a hanging
//! preflight is far worse than a failing one. The pump is what keeps the
//! failure mode ordinary.
//!
//! It is also why members come from [`SchedulerPump::member`] rather than from
//! `mint_pid`: a monitor on a pid the table has never heard of is answered with
//! an immediate `noproc` DOWN, so a fabricated member would be reaped the
//! instant it joined.
//!
//! # Why the pump owns the scheduler on its own thread
//!
//! `PgHostBifDispatch::dispatch` is called off any scheduler slot here, so its
//! native trap takes the `block_on` fallback and the *test* thread is the one
//! that waits. The test thread therefore cannot also be the thing calling
//! `run_one`. That is the mirror image of
//! `dreamvm-host-runtime/tests/global_name_server_roundtrip.rs`, where the
//! async side blocks and the test thread pumps: same two-thread topology, roles
//! swapped. The scheduler stays behind a mutex so the test thread can still
//! spawn member processes and read the wiring off it between pump turns.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::PgSchedulerWiring;
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{RunResult, Scheduler};
use dreamvm_term::{NodeIdentityReservation, Pid as DreamPid, VmIdentityDomain};
use erly_symbols::NodeName;

/// A real [`Scheduler`] -- and so a real `ProcessTable` -- driven by a
/// background thread for as long as this value lives.
///
/// The scheduler is shared with the pump thread through a mutex: the pump takes
/// it for each `run_one`, and the test thread takes it to spawn a member or to
/// read the pg host's wiring off it. Both the host and the scheduler mint from
/// the one identity domain, so every pid in the test agrees on one authority.
pub struct SchedulerPump {
    scheduler: Arc<Mutex<Scheduler>>,
    identity_domain: VmIdentityDomain,
    /// Member processes keyed by the test's own small id, so `member(1)` names
    /// the same process every time it is asked for.
    members: Mutex<HashMap<u32, DreamPid>>,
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

        let scheduler = Arc::new(Mutex::new(scheduler));
        let stop = Arc::new(AtomicBool::new(false));
        let pump_stop = Arc::clone(&stop);
        let pump = Arc::clone(&scheduler);
        let thread = std::thread::Builder::new()
            .name("pg-test-scheduler-pump".to_owned())
            .spawn(move || {
                while !pump_stop.load(Ordering::Relaxed) {
                    let result = pump.lock().expect("pg test scheduler mutex").run_one();
                    // `Drained` is not "nothing left to do" (see `RunResult`),
                    // it is "nothing runnable right now" -- the reply we are
                    // waiting for may still be in flight on a tokio worker. So
                    // a drain only stops the spin, it never ends the pump.
                    if matches!(result, RunResult::Drained) {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
            })
            .expect("pg test scheduler pump thread spawns");

        Self {
            scheduler,
            identity_domain,
            members: Mutex::new(HashMap::new()),
            stop,
            thread: Some(thread),
        }
    }

    /// The identity authority the pumped scheduler's process table mints from.
    pub fn identity_domain(&self) -> &VmIdentityDomain {
        &self.identity_domain
    }

    /// The scheduler lanes the pg host needs to give each scope a resident
    /// process in this same VM.
    ///
    /// # Panics
    ///
    /// Panics if the pump thread panicked while holding the scheduler mutex.
    pub fn wiring(&self) -> PgSchedulerWiring {
        PgSchedulerWiring::from_scheduler(&self.scheduler.lock().expect("pg test scheduler mutex"))
    }

    /// The resident process this test calls `id`, spawning it on first use.
    ///
    /// Stable per `id`: a test that joins `member(1)` and later asserts on
    /// `member(1)` is naming one process, not two.
    ///
    /// # Panics
    ///
    /// Panics if the pump thread panicked while holding the scheduler mutex.
    pub fn member(&self, id: u32) -> DreamPid {
        let mut members = self.members.lock().expect("pg test member map mutex");
        if let Some(pid) = members.get(&id) {
            return pid.clone();
        }
        let pid = self
            .scheduler
            .lock()
            .expect("pg test scheduler mutex")
            .process_table_mut()
            .spawn(SpawnOpts::default());
        members.insert(id, pid.clone());
        pid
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
