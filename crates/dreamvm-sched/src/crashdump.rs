//! Cooperative crashdump snapshots across a VM's scheduler set.
//!
//! Resident stores and port tables belong to their scheduler
//! threads. [`CrashDumpHandle`] asks each owner for a plain-data contribution
//! and merges the replies it receives before a bounded deadline. A stalled or
//! faulted scheduler is omitted; it cannot hold the caller indefinitely.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, TryLockError, mpsc};
use std::time::{Duration, Instant};

use dreamvm_logging::crashdump::{
    EtsTableInfo, MemoryStats, ModuleInfo, PortInfo, ProcessInfo, SchedulerInfo,
};
use dreamvm_term::Pid;

use crate::{Environment, Scheduler, SchedulerId};

/// Maximum time a capture waits for scheduler-owned contributions when the
/// enclosing crashdump has no earlier deadline.
const MAX_SCHEDULER_WAIT: Duration = Duration::from_secs(1);

#[derive(Clone)]
pub(crate) struct CrashDumpTarget {
    id: SchedulerId,
    request: mpsc::Sender<CrashDumpRequest>,
    doorbell: Arc<dreamvm_resources::scheduler_doorbell::SchedulerDoorbell>,
    notify: Arc<tokio::sync::Notify>,
}

struct CrashDumpRequest {
    reply: mpsc::Sender<LocalSnapshot>,
}

struct LocalSnapshot {
    scheduler: SchedulerInfo,
    processes: Vec<ProcessInfo>,
    ports: Vec<PortInfo>,
}

struct CrashDumpHandleInner {
    env: Arc<Environment>,
    targets: Mutex<Vec<CrashDumpTarget>>,
}

/// A thread-safe handle for collecting the scheduler-owned parts of a VM
/// crashdump.
///
/// Captures are cooperative rather than stop-the-world. Each scheduler replies
/// from a slot boundary, where its resident store and ports can be
/// read without crossing ownership boundaries. Missing replies remain missing.
#[derive(Clone)]
pub struct CrashDumpHandle {
    inner: Arc<CrashDumpHandleInner>,
}

impl CrashDumpHandle {
    /// Add every available VM snapshot to `dump` before `deadline`.
    ///
    /// `skip_scheduler` identifies a scheduler that is known to be faulting on
    /// the calling thread. It is not queried, avoiding a wait for a worker that
    /// cannot reach another slot boundary. An absent deadline still has a
    /// one-second scheduler-response cap so diagnostics cannot deadlock the
    /// process they are meant to explain.
    pub fn fill_crashdump(
        &self,
        dump: &mut dreamvm_logging::CrashDump,
        deadline: Option<Instant>,
        skip_scheduler: Option<u32>,
    ) {
        if deadline.is_some_and(|end| Instant::now() >= end) {
            return;
        }

        dump.atom_count = None;
        dump.atoms.clear();
        dump.schedulers.clear();
        dump.processes.clear();
        dump.modules.clear();
        dump.ets_tables.clear();
        dump.ports.clear();
        dump.memory = None;

        let shared = self.capture_shared(deadline);
        dump.atom_count = shared.atom_count;
        dump.atoms = shared.atoms;
        dump.modules = shared.modules;
        dump.ets_tables = shared.ets_tables;

        // A panic can interrupt SchedulerSet wiring while that same thread owns
        // this registry. The panic hook must not wait for a lock that unwind
        // has not released yet; shared sections and logs remain useful without
        // scheduler contributions.
        let targets = match self.inner.targets.try_lock() {
            Ok(targets) => targets.clone(),
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner().clone(),
            Err(TryLockError::WouldBlock) => Vec::new(),
        };
        let (reply, replies) = mpsc::channel();
        let mut expected = 0usize;
        for target in targets {
            if skip_scheduler == Some(target.id.get()) {
                continue;
            }
            if target
                .request
                .send(CrashDumpRequest {
                    reply: reply.clone(),
                })
                .is_ok()
            {
                expected += 1;
                target.doorbell.ring();
                target.notify.notify_one();
            }
        }
        drop(reply);

        let response_deadline = deadline
            .unwrap_or_else(|| Instant::now() + MAX_SCHEDULER_WAIT)
            .min(Instant::now() + MAX_SCHEDULER_WAIT);
        let mut received = 0usize;
        while received < expected {
            let Some(remaining) = response_deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            match replies.recv_timeout(remaining) {
                Ok(local) => {
                    received += 1;
                    dump.schedulers.push(local.scheduler);
                    dump.processes.extend(local.processes);
                    dump.ports.extend(local.ports);
                }
                Err(mpsc::RecvTimeoutError::Timeout | mpsc::RecvTimeoutError::Disconnected) => {
                    break;
                }
            }
        }

        dump.schedulers.sort_by_key(|scheduler| scheduler.id);
        dump.processes
            .sort_by(|left, right| left.pid.cmp(&right.pid));
        dump.ports.sort_by(|left, right| left.id.cmp(&right.id));

        let processes = (received > 0).then(|| {
            dump.processes
                .iter()
                .filter_map(|process| process.stack_heap_words)
                .map(|words| words.saturating_mul(8))
                .sum()
        });
        let code = shared.modules_captured.then(|| {
            dump.modules
                .iter()
                .filter_map(|module| module.current_size_bytes)
                .sum()
        });
        if processes.is_some() || code.is_some() {
            dump.memory = Some(MemoryStats {
                processes,
                code,
                ..MemoryStats::default()
            });
        }
    }

    fn capture_shared(&self, deadline: Option<Instant>) -> SharedSnapshot {
        // OTP's `=atoms` section carries the names, not only the count
        // (`erl_crash_dump.c` calls `dump_atoms` right after writing the
        // header), and `crashdump_viewer`'s atom page reads them back.
        let mut snapshot = SharedSnapshot {
            atom_count: Some(self.inner.env.atom_table.len() as u64),
            atoms: self
                .inner
                .env
                .atom_table
                .names()
                .iter()
                .map(|name| name.to_string())
                .collect(),
            ..SharedSnapshot::default()
        };
        if deadline.is_some_and(|end| Instant::now() >= end) {
            return snapshot;
        }

        let mut covered = HashSet::new();
        if let Ok(code_server) = self.inner.env.code_server.try_lock() {
            snapshot.modules_captured = true;
            snapshot.modules = code_server
                .module_snapshot()
                .into_iter()
                .map(|module| ModuleInfo {
                    name: module.name,
                    current_size_bytes: module.current_size_bytes,
                    old_size_bytes: module.old_size_bytes,
                })
                .collect();
            covered.extend(snapshot.modules.iter().map(|module| module.name.clone()));
        }

        if deadline.is_none_or(|end| Instant::now() < end) {
            snapshot.modules_captured = true;
            let observations = self.inner.env.modules.metadata_observations();
            for observation in observations {
                if !covered.contains(observation.name.as_str()) {
                    let name = observation.name.as_str().to_owned();
                    snapshot.modules.push(ModuleInfo {
                        name,
                        current_size_bytes: Some(
                            (observation.instruction_count * std::mem::size_of::<usize>()) as u64,
                        ),
                        old_size_bytes: None,
                    });
                }
            }
        }
        snapshot
            .modules
            .sort_by(|left, right| left.name.cmp(&right.name));

        if deadline.is_none_or(|end| Instant::now() < end) {
            match self
                .inner
                .env
                .resident_ets_registry
                .try_snapshot_host_table_infos(deadline)
            {
                Ok(tables) => {
                    snapshot.ets_tables = tables
                        .into_iter()
                        .map(|table| EtsTableInfo {
                            owner: table.owner.to_string(),
                            name: table.name.to_string(),
                            table_type: match table.table_type {
                                dreamvm_ets::TableType::Set => "set",
                                dreamvm_ets::TableType::OrderedSet => "ordered_set",
                                dreamvm_ets::TableType::Bag => "bag",
                                dreamvm_ets::TableType::DuplicateBag => "duplicate_bag",
                            }
                            .to_owned(),
                            object_count: Some(table.object_count as u64),
                            words: None,
                        })
                        .collect();
                }
                Err(reason) => tracing::warn!(?reason, "ETS crashdump snapshot unavailable"),
            }
        }
        snapshot
    }

    pub(crate) fn replace_targets(&self, targets: Vec<CrashDumpTarget>) {
        *self
            .inner
            .targets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = targets;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_bif_erlang::BifTable;

    #[test]
    fn capture_does_not_wait_for_busy_target_registry() {
        let scheduler =
            Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
        let handle = scheduler.crashdump_handle();
        let _registry_guard = handle.inner.targets.lock().expect("target registry lock");
        let mut dump = dreamvm_logging::CrashDump::new("busy registry", "now", "DREAM test");
        let started = Instant::now();

        handle.fill_crashdump(&mut dump, None, None);

        assert!(started.elapsed() < Duration::from_millis(500));
        assert!(dump.schedulers.is_empty());
    }

    #[test]
    fn cooperative_reply_matches_the_quiescent_local_projection() {
        let mut scheduler =
            Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
        let (reply, replies) = mpsc::channel();
        scheduler
            .crashdump
            .target
            .request
            .send(CrashDumpRequest { reply })
            .expect("the live scheduler owns its crashdump request receiver");

        scheduler.drain_crashdump_requests();
        let mut live = replies
            .recv_timeout(Duration::from_secs(1))
            .expect("one cooperative request receives one local contribution");

        let mut stopped =
            dreamvm_logging::CrashDump::new("quiescent projection", "now", "DREAM test");
        scheduler.fill_quiescent_crashdump(&mut stopped);
        live.processes
            .sort_by(|left, right| left.pid.cmp(&right.pid));
        live.ports.sort_by(|left, right| left.id.cmp(&right.id));

        assert_eq!(live.scheduler, stopped.schedulers[0]);
        assert_eq!(live.processes, stopped.processes);
        assert_eq!(live.ports, stopped.ports);
        assert!(
            replies.try_recv().is_err(),
            "one request replies exactly once"
        );
    }
}

#[derive(Default)]
struct SharedSnapshot {
    atom_count: Option<u64>,
    atoms: Vec<String>,
    modules: Vec<ModuleInfo>,
    modules_captured: bool,
    ets_tables: Vec<EtsTableInfo>,
}

pub(crate) struct CrashDumpControl {
    handle: CrashDumpHandle,
    target: CrashDumpTarget,
    requests: mpsc::Receiver<CrashDumpRequest>,
}

impl CrashDumpControl {
    pub(crate) fn new_primary(
        env: Arc<Environment>,
        id: SchedulerId,
        doorbell: Arc<dreamvm_resources::scheduler_doorbell::SchedulerDoorbell>,
        notify: Arc<tokio::sync::Notify>,
    ) -> Self {
        let (request, requests) = mpsc::channel();
        let target = CrashDumpTarget {
            id,
            request,
            doorbell,
            notify,
        };
        let handle = CrashDumpHandle {
            inner: Arc::new(CrashDumpHandleInner {
                env,
                targets: Mutex::new(vec![target.clone()]),
            }),
        };
        Self {
            handle,
            target,
            requests,
        }
    }

    pub(crate) fn new_sibling(
        primary: &Self,
        id: SchedulerId,
        doorbell: Arc<dreamvm_resources::scheduler_doorbell::SchedulerDoorbell>,
        notify: Arc<tokio::sync::Notify>,
    ) -> Self {
        let (request, requests) = mpsc::channel();
        let target = CrashDumpTarget {
            id,
            request,
            doorbell,
            notify,
        };
        Self {
            handle: primary.handle.clone(),
            target,
            requests,
        }
    }

    fn drain(&self) -> Vec<CrashDumpRequest> {
        self.requests.try_iter().collect()
    }
}

impl Scheduler {
    /// Clone the VM-wide cooperative crashdump handle.
    pub fn crashdump_handle(&self) -> CrashDumpHandle {
        self.crashdump.handle.clone()
    }

    pub(crate) fn crashdump_target(&self) -> CrashDumpTarget {
        self.crashdump.target.clone()
    }

    pub(crate) fn install_crashdump_targets(&self, targets: Vec<CrashDumpTarget>) {
        self.crashdump.handle.replace_targets(targets);
    }

    /// Serve cooperative live snapshots at an owner-exclusive slot boundary.
    ///
    /// This is intentionally distinct from
    /// [`Scheduler::fill_quiescent_crashdump`], whose shared receiver is
    /// reserved for an explicitly quiescent scheduler. A live contribution
    /// enters resident storage once through
    /// [`ResidentOps`] and carries only owned observations into rendering.
    pub(super) fn drain_crashdump_requests(&mut self) {
        for request in self.crashdump.drain() {
            let _ = request.reply.send(self.local_crashdump_snapshot());
        }
    }

    /// Build one cooperative live contribution from owned resident facts.
    ///
    /// The call-scoped capability is dropped before the store's task view is
    /// read, so current-function rendering cannot overlap resident mutation.
    fn local_crashdump_snapshot(&mut self) -> LocalSnapshot {
        let (resident_pids, process_snapshots) = self.kernel.with_resident_ops(|residents| {
            (residents.resident_pids(), residents.process_snapshots())
        });
        let mut current_functions = self.crashdump_current_functions(&resident_pids);
        let processes = process_snapshots
            .into_iter()
            .map(|snapshot| {
                let current_function = current_functions.remove(&snapshot.pid);
                ProcessInfo {
                    pid: snapshot.pid,
                    registered_name: snapshot.registered_name,
                    state: snapshot.state,
                    spawned_as: snapshot.spawned_as,
                    current_function,
                    reductions: Some(snapshot.reductions),
                    stack_heap_words: Some(snapshot.stack_heap_words),
                    message_queue_len: Some(snapshot.message_queue_len),
                }
            })
            .collect();
        let ports = self
            .io
            .port_table
            .port_snapshot()
            .into_iter()
            .map(|snapshot| PortInfo {
                id: snapshot.id,
                slot: Some(snapshot.slot),
                connected_pid: Some(snapshot.connected_pid),
                name: Some(snapshot.name),
                binary_mode: snapshot.binary_mode,
                input_bytes: snapshot.input_bytes,
                output_bytes: snapshot.output_bytes,
                queue_bytes: snapshot.queue_bytes,
            })
            .collect();
        LocalSnapshot {
            scheduler: SchedulerInfo {
                id: self.id.get(),
                current_process: None,
                run_queue_len: Some(self.kernel.runnable_resident_count() as u64),
            },
            processes,
            ports,
        }
    }

    /// Index live interpreter locations once for the process snapshot.
    ///
    /// `ProcessSnapshot` carries the rendered pid used by the dump schema,
    /// while the resident store is keyed by VM-domain pid identity. Building this
    /// map formats each pid once and keeps the full snapshot linear in the
    /// process count.
    pub(super) fn crashdump_current_functions(
        &self,
        resident_pids: &[Pid],
    ) -> HashMap<String, String> {
        resident_pids
            .iter()
            .filter_map(|pid| {
                self.kernel
                    .with_beam_task(pid, |task| {
                        let owner = task.interp.current_dispatch_activated_module()?;
                        let module = owner.module();
                        let function = module.function_at_ip(task.interp.ip)?;
                        let module_name = owner.atom(module.name)?;
                        let function_name = owner.atom(function.name)?;
                        Some((
                            pid.to_string(),
                            format!(
                                "{}:{}/{}",
                                module_name.atom().as_str(),
                                function_name.atom().as_str(),
                                function.arity
                            ),
                        ))
                    })
                    .flatten()
            })
            .collect()
    }
}
