//! Synchronous operations over scheduler-owned VM state.
//!
//! [`HostOp`](crate::HostOp) is a one-way effect lane. Reads such as process
//! liveness, registered-name lookup, and process summaries instead use
//! [`SubstrateQuery`]. The same request/reply lane carries narrowly scoped
//! compatibility effects whose result must be known synchronously, such as a
//! dirty Rustler NIF send. Each request carries a fresh one-shot reply; the
//! scheduler runtime owns the ProcessState or resident Store operation and
//! sends the answer from a later drain pass. Runtime code which needs
//! effect-then-read ordering first uses the applied-quiescence fence on the
//! ordinary effect lane.
//!
//! Application-facing queries have async and blocking forms. Blocking queries
//! must run on a host or application thread, never on the scheduler thread that
//! must answer them. The two lanes do not form a total order, and a query is
//! never itself a fence for a concurrently queued effect.

use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};

use dreamvm_term::Pid as DreamPid;
use erly_symbols::{Atom, NodeName};

/// One scheduler home's existing query lane and its publication notice.
/// The channel owns the request; the notice only prompts its consumer.
#[derive(Clone, Debug)]
pub struct SubstrateQuerySender {
    sender: Sender<SubstrateQuery>,
    doorbell: Option<Arc<dreamvm_resources::scheduler_doorbell::SchedulerDoorbell>>,
}

impl SubstrateQuerySender {
    /// Wrap a query lane before its scheduler is installed.
    #[must_use]
    pub fn new(sender: Sender<SubstrateQuery>) -> Self {
        Self {
            sender,
            doorbell: None,
        }
    }

    /// Bind the destination home's notice to this lane.
    #[must_use]
    pub fn with_doorbell(
        mut self,
        doorbell: Arc<dreamvm_resources::scheduler_doorbell::SchedulerDoorbell>,
    ) -> Self {
        self.doorbell = Some(doorbell);
        self
    }

    /// Publish the original query and then ring its home.
    ///
    /// # Errors
    /// Returns the unchanged query when the receiver has closed.
    #[allow(
        clippy::result_large_err,
        reason = "closed ingress returns the original owned query in the standard SendError without allocating replacement custody"
    )]
    pub fn send(
        &self,
        query: SubstrateQuery,
    ) -> Result<(), std::sync::mpsc::SendError<SubstrateQuery>> {
        self.sender.send(query)?;
        if let Some(doorbell) = &self.doorbell {
            doorbell.ring();
        }
        Ok(())
    }
}

impl From<Sender<SubstrateQuery>> for SubstrateQuerySender {
    fn from(sender: Sender<SubstrateQuery>) -> Self {
        Self::new(sender)
    }
}

/// Completion channel for a scheduler-owned query.
///
/// Public only because it travels in [`SubstrateQuery`]. Application code uses
/// [`QueryHandle`] instead.
#[doc(hidden)]
#[derive(Debug)]
pub enum QueryReply<T> {
    /// A standard-library channel for a synchronous caller.
    Blocking(Sender<T>),
    /// A Tokio one-shot for a suspended async caller.
    Async(tokio::sync::oneshot::Sender<T>),
}

impl<T> QueryReply<T> {
    /// Complete this query without caring which kind of caller is waiting.
    #[doc(hidden)]
    pub fn send(self, value: T) -> Result<(), T> {
        match self {
            Self::Blocking(reply) => reply.send(value).map_err(|error| error.0),
            Self::Async(reply) => reply.send(value),
        }
    }
}

impl<T> From<Sender<T>> for QueryReply<T> {
    fn from(reply: Sender<T>) -> Self {
        Self::Blocking(reply)
    }
}

impl<T> From<tokio::sync::oneshot::Sender<T>> for QueryReply<T> {
    fn from(reply: tokio::sync::oneshot::Sender<T>) -> Self {
        Self::Async(reply)
    }
}

/// Failure of one scheduler-owned allocator reply publication.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum AllocatorObservationFailure {
    /// The request belongs to another exact VM or scheduler home.
    Domain,
    /// The requesting process no longer accepts its prepared arrival.
    DestinationGone,
    /// The existing arrival publication contains a runtime incident.
    Publication,
}

/// Original requester-owner verdict for a distributed-spawn connection.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SelectedDistSpawnConnectionBinding {
    /// The exact request retains this connection, or was already bound to it.
    Bound,
    /// The original requester or request has retired.
    Retired,
    /// The original request already selects a different connection.
    Changed,
}

/// Outcome of an exact scheduler-thread binding control.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SchedulerBindingControlResult {
    /// The exact scheduler applies the requested binding.
    Applied,
    /// The named scheduler generation is no longer current.
    Stale,
    /// The request belongs to another VM or scheduler home.
    Domain,
    /// The host does not support the requested binding operation.
    Unsupported,
    /// The operating system refuses the binding operation.
    OsFailure,
}

/// Shared completion state for one node-wide memory query.
///
/// This is public only because it travels in the public [`SubstrateQuery`]
/// enum. Applications should issue [`SubstrateQuery::Memory`] or use
/// [`QueryHandle::memory`]; scheduler runtimes create and complete this value.
#[doc(hidden)]
#[derive(Debug)]
pub struct MemoryQueryAggregation {
    state: Mutex<MemoryQueryAggregationState>,
}

/// Scalar, identity-qualified largest-process result for one monitoring read.
#[doc(hidden)]
#[derive(Debug)]
pub struct LargestProcessMemoryAggregation {
    state: Mutex<LargestProcessMemoryState>,
}

#[derive(Debug)]
struct LargestProcessMemoryState {
    remaining: usize,
    largest: Option<(DreamPid, usize)>,
    reply: Option<QueryReply<Option<(DreamPid, usize)>>>,
}

impl LargestProcessMemoryAggregation {
    /// Admit the original reply for all scheduler homes.
    ///
    /// # Panics
    ///
    /// Panics if `count` is zero.
    #[must_use]
    pub fn new(count: usize, reply: QueryReply<Option<(DreamPid, usize)>>) -> Self {
        assert!(count > 0, "a memory query has at least one home");
        Self {
            state: Mutex::new(LargestProcessMemoryState {
                remaining: count,
                largest: None,
                reply: Some(reply),
            }),
        }
    }

    /// Add one home's exact largest live process; ties prefer the smaller PID.
    ///
    /// # Panics
    ///
    /// Panics if an earlier invariant failure poisons the aggregation lock.
    pub fn contribute(&self, part: Option<(DreamPid, usize)>) {
        let mut state = self.state.lock().expect("largest-process query poisoned");
        if state.reply.is_none() || state.remaining == 0 {
            return;
        }
        if let Some((pid, bytes)) = part {
            let replace = state.largest.as_ref().is_none_or(|(current, size)| {
                bytes > *size
                    || (bytes == *size
                        && (pid.id(), pid.serial()) < (current.id(), current.serial()))
            });
            if replace {
                state.largest = Some((pid, bytes));
            }
        }
        state.remaining -= 1;
        let completed = if state.remaining == 0 {
            state
                .reply
                .take()
                .map(|reply| (reply, state.largest.take()))
        } else {
            None
        };
        drop(state);
        if let Some((reply, largest)) = completed {
            let _ = reply.send(largest);
        }
    }

    /// Fail closed when one home cannot contribute; never publish a subtotal.
    ///
    /// # Panics
    ///
    /// Panics if an earlier invariant failure poisons the aggregation lock.
    pub fn fail(&self) {
        let reply = self
            .state
            .lock()
            .expect("largest-process query poisoned")
            .reply
            .take();
        drop(reply);
    }
}

/// Shared completion state for a node-wide process-list query.
///
/// This is public only because it travels in the public [`SubstrateQuery`]
/// enum. Scheduler runtimes create it while routing [`BreakInfoKind::ProcInfo`]
/// and [`SubstrateQuery::ProcessKillerList`]; applications should issue the
/// corresponding public query instead.
#[doc(hidden)]
#[derive(Debug)]
pub struct ProcessListQueryAggregation {
    state: Mutex<ProcessListQueryAggregationState>,
}

/// One rendered record in a node-wide break-menu view.
///
/// This is public only because scheduler runtimes exchange it through the
/// public [`SubstrateQuery`] enum. Applications should issue
/// [`SubstrateQuery::BreakInfo`] instead.
#[doc(hidden)]
#[derive(Debug, Clone)]
pub struct BreakInfoEntry {
    /// Stable numeric key used when the OTP view has a defined global order.
    pub sort_key: u64,
    /// One complete rendered record.
    pub info: String,
}

/// Shared completion state for the ETS and port break-menu views.
///
/// ETS is shared VM state and is seeded exactly once; scheduler contributions
/// are acknowledgements that the complete VM is still available. Ports are
/// scheduler-owned and each scheduler contributes its local records.
#[doc(hidden)]
#[derive(Debug)]
pub struct BreakInfoQueryAggregation {
    state: Mutex<BreakInfoQueryAggregationState>,
}

#[derive(Debug)]
struct BreakInfoQueryAggregationState {
    remaining: usize,
    entries: Vec<BreakInfoEntry>,
    sort: bool,
    reply: Option<Sender<String>>,
}

impl BreakInfoQueryAggregation {
    /// Start an ETS view with one shared snapshot and one acknowledgement per
    /// scheduler.
    #[doc(hidden)]
    #[must_use]
    pub fn db_tables(
        scheduler_count: usize,
        entries: Vec<BreakInfoEntry>,
        reply: Sender<String>,
    ) -> Self {
        Self::new(scheduler_count, entries, false, reply)
    }

    /// Start a port view with one owned-record contribution per scheduler.
    #[doc(hidden)]
    #[must_use]
    pub fn ports(scheduler_count: usize, reply: Sender<String>) -> Self {
        Self::new(scheduler_count, Vec::new(), true, reply)
    }

    fn new(
        scheduler_count: usize,
        entries: Vec<BreakInfoEntry>,
        sort: bool,
        reply: Sender<String>,
    ) -> Self {
        debug_assert!(scheduler_count > 0);
        Self {
            state: Mutex::new(BreakInfoQueryAggregationState {
                remaining: scheduler_count,
                entries,
                sort,
                reply: Some(reply),
            }),
        }
    }

    /// Add one scheduler's records and reply after the final contribution.
    #[doc(hidden)]
    pub fn contribute(&self, entries: Vec<BreakInfoEntry>) {
        let mut state = self
            .state
            .lock()
            .expect("break-info query aggregation poisoned");
        if state.reply.is_none() || state.remaining == 0 {
            return;
        }
        state.entries.extend(entries);
        state.remaining -= 1;
        if state.remaining != 0 {
            return;
        }
        if state.sort {
            state.entries.sort_by_key(|entry| entry.sort_key);
        }
        let mut rendered = String::new();
        for entry in &state.entries {
            rendered.push_str(&entry.info);
        }
        if let Some(reply) = state.reply.take() {
            let _ = reply.send(rendered);
        }
    }

    /// Abort the view when any scheduler can no longer accept its part.
    #[doc(hidden)]
    pub fn fail(&self) {
        self.state
            .lock()
            .expect("break-info query aggregation poisoned")
            .reply
            .take();
    }
}

/// Node-global fields in DREAM's `i` break-menu report.
///
/// Sibling schedulers share these stores through one environment, so the
/// receiving scheduler snapshots them once instead of contributing one copy
/// per scheduler.
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct SystemInfoShared {
    atoms: u64,
    modules: u64,
    ets_tables: u64,
    code_words: u64,
}

impl SystemInfoShared {
    /// Build the shared portion of a system-info report.
    #[doc(hidden)]
    #[must_use]
    pub fn new(atoms: u64, modules: u64, ets_tables: u64, code_words: u64) -> Self {
        Self {
            atoms,
            modules,
            ets_tables,
            code_words,
        }
    }

    /// Render the report after node-wide process totals have been gathered.
    #[doc(hidden)]
    #[must_use]
    pub fn render(self, processes: SystemInfoProcessStats) -> String {
        format!(
            "=system_info (DREAM-native; counts/sizes are DREAM's internals, not C BEAM's)\n\
             Atoms: {}\n\
             Processes: {}\n\
             Modules: {}\n\
             ETS tables: {}\n\
             Code (words): {}\n\
             Process heap (words): {}\n",
            self.atoms,
            processes.process_count,
            self.modules,
            self.ets_tables,
            self.code_words,
            processes.process_heap_words,
        )
    }
}

/// Scheduler-owned fields in DREAM's `i` break-menu report.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SystemInfoProcessStats {
    /// Live processes resident in one scheduler's Store.
    pub process_count: u64,
    /// VM-tracked young and old heap words for those processes.
    pub process_heap_words: u64,
}

/// Shared completion state for a node-wide system-info query.
#[doc(hidden)]
#[derive(Debug)]
pub struct SystemInfoQueryAggregation {
    state: Mutex<SystemInfoQueryAggregationState>,
}

#[derive(Debug)]
struct SystemInfoQueryAggregationState {
    remaining: usize,
    shared: SystemInfoShared,
    processes: SystemInfoProcessStats,
    reply: Option<Sender<String>>,
}

impl SystemInfoQueryAggregation {
    /// Start an aggregation with one process contribution per scheduler.
    #[doc(hidden)]
    #[must_use]
    pub fn new(scheduler_count: usize, shared: SystemInfoShared, reply: Sender<String>) -> Self {
        debug_assert!(scheduler_count > 0);
        Self {
            state: Mutex::new(SystemInfoQueryAggregationState {
                remaining: scheduler_count,
                shared,
                processes: SystemInfoProcessStats::default(),
                reply: Some(reply),
            }),
        }
    }

    /// Add one scheduler's process totals and render after the final part.
    #[doc(hidden)]
    pub fn contribute(&self, part: SystemInfoProcessStats) {
        let mut state = self
            .state
            .lock()
            .expect("system-info query aggregation poisoned");
        if state.reply.is_none() || state.remaining == 0 {
            return;
        }
        state.processes.process_count += part.process_count;
        state.processes.process_heap_words += part.process_heap_words;
        state.remaining -= 1;
        if state.remaining == 0
            && let Some(reply) = state.reply.take()
        {
            let _ = reply.send(state.shared.render(state.processes));
        }
    }

    /// Abort the aggregate when any scheduler can no longer accept its part.
    #[doc(hidden)]
    pub fn fail(&self) {
        self.state
            .lock()
            .expect("system-info query aggregation poisoned")
            .reply
            .take();
    }
}

#[derive(Debug)]
struct ProcessListQueryAggregationState {
    remaining: usize,
    entries: Vec<ProcessKillEntry>,
    reply: Option<ProcessListQueryReply>,
}

#[derive(Debug)]
enum ProcessListQueryReply {
    ProcInfo(Sender<String>),
    KillerList(Sender<Vec<ProcessKillEntry>>),
}

impl ProcessListQueryAggregation {
    /// Start a `p` break-info aggregation with one part per scheduler.
    #[doc(hidden)]
    #[must_use]
    pub fn proc_info(scheduler_count: usize, reply: Sender<String>) -> Self {
        Self::new(scheduler_count, ProcessListQueryReply::ProcInfo(reply))
    }

    /// Start a `k` process-killer aggregation with one part per scheduler.
    #[doc(hidden)]
    #[must_use]
    pub fn killer_list(scheduler_count: usize, reply: Sender<Vec<ProcessKillEntry>>) -> Self {
        Self::new(scheduler_count, ProcessListQueryReply::KillerList(reply))
    }

    fn new(scheduler_count: usize, reply: ProcessListQueryReply) -> Self {
        debug_assert!(scheduler_count > 0);
        Self {
            state: Mutex::new(ProcessListQueryAggregationState {
                remaining: scheduler_count,
                entries: Vec::new(),
                reply: Some(reply),
            }),
        }
    }

    /// Add one scheduler's rendered process records and reply after the last.
    #[doc(hidden)]
    pub fn contribute(&self, entries: Vec<ProcessKillEntry>) {
        let mut state = self
            .state
            .lock()
            .expect("process-list query aggregation poisoned");
        if state.reply.is_none() || state.remaining == 0 {
            return;
        }
        state.entries.extend(entries);
        state.remaining -= 1;
        if state.remaining != 0 {
            return;
        }

        let Some(reply) = state.reply.take() else {
            return;
        };
        match reply {
            ProcessListQueryReply::ProcInfo(reply) => {
                // `break.c::process_info` walks the process table low-to-high.
                state.entries.sort_by_key(|entry| entry.pid.id());
                let mut rendered = String::new();
                for entry in &state.entries {
                    rendered.push_str(&entry.info);
                }
                let _ = reply.send(rendered);
            }
            ProcessListQueryReply::KillerList(reply) => {
                // `break.c::process_killer` walks the process table high-to-low.
                state.entries.sort_by_key(|e| std::cmp::Reverse(e.pid.id()));
                let entries = std::mem::take(&mut state.entries);
                let _ = reply.send(entries);
            }
        }
    }

    /// Abort the aggregate when any scheduler can no longer accept its part.
    /// Dropping the reply makes the waiting break handler observe shutdown.
    #[doc(hidden)]
    pub fn fail(&self) {
        self.state
            .lock()
            .expect("process-list query aggregation poisoned")
            .reply
            .take();
    }
}

#[derive(Debug)]
struct MemoryQueryAggregationState {
    remaining: usize,
    total: dreamvm_bif_traits::MemoryStats,
    reply: Option<QueryReply<dreamvm_bif_traits::MemoryStats>>,
}

impl MemoryQueryAggregation {
    /// Start an aggregation that expects one contribution per scheduler.
    #[doc(hidden)]
    #[must_use]
    pub fn new(scheduler_count: usize, reply: QueryReply<dreamvm_bif_traits::MemoryStats>) -> Self {
        debug_assert!(scheduler_count > 0);
        Self {
            state: Mutex::new(MemoryQueryAggregationState {
                remaining: scheduler_count,
                total: dreamvm_bif_traits::MemoryStats {
                    process_count: 0,
                    total_heap_words: 0,
                    total_message_queue_len: 0,
                },
                reply: Some(reply),
            }),
        }
    }

    /// Add one scheduler's resident totals and reply after the last part.
    #[doc(hidden)]
    pub fn contribute(&self, part: dreamvm_bif_traits::MemoryStats) {
        let mut state = self
            .state
            .lock()
            .expect("memory query aggregation poisoned");
        if state.reply.is_none() || state.remaining == 0 {
            return;
        }
        state.total.process_count += part.process_count;
        state.total.total_heap_words += part.total_heap_words;
        state.total.total_message_queue_len += part.total_message_queue_len;
        state.remaining -= 1;
        if state.remaining == 0
            && let Some(reply) = state.reply.take()
        {
            let _ = reply.send(state.total);
        }
    }

    /// Abort the aggregate when any scheduler can no longer accept its part.
    /// Dropping the reply makes the waiting handle report scheduler shutdown.
    #[doc(hidden)]
    pub fn fail(&self) {
        self.state
            .lock()
            .expect("memory query aggregation poisoned")
            .reply
            .take();
    }
}

/// A scheduler-owned introspection read could not be completed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum QueryError {
    /// The scheduler stopped before it could accept or answer the query.
    #[error("the VM stopped before it could answer the introspection query")]
    SchedulerStopped,
}

/// Cloneable handle for authoritative reads from a running scheduler.
///
/// The scheduler owns its ProcessState and resident Store. This handle sends a
/// query to that runtime and waits for the answer. In a multi-scheduler VM,
/// pid-scoped reads follow the process to its resident scheduler. Async methods
/// suspend the calling task; explicit `_blocking` methods park an application
/// thread and must never run on the scheduler thread that answers them.
#[derive(Clone, Debug)]
pub struct QueryHandle {
    tx: SubstrateQuerySender,
}

impl QueryHandle {
    /// Wrap a scheduler's query sender.
    pub fn new(tx: impl Into<SubstrateQuerySender>) -> Self {
        Self { tx: tx.into() }
    }

    /// Read a process summary, or `None` if the process is no longer alive.
    ///
    /// # Errors
    ///
    /// Returns [`QueryError::SchedulerStopped`] if the scheduler cannot accept
    /// or answer the query.
    ///
    /// # Cancellation
    ///
    /// Dropping the future after the query is sent leaves the query running on
    /// the scheduler; its reply is dropped when the receiver is dropped. No
    /// VM-side state is leaked.
    pub async fn process_summary(
        &self,
        pid: &DreamPid,
    ) -> Result<Option<dreamvm_bif_traits::ProcessSummary>, QueryError> {
        let (reply, reply_rx) = tokio::sync::oneshot::channel();
        self.tx
            .send(SubstrateQuery::ProcessSummary {
                pid: pid.clone(),
                reply: reply.into(),
            })
            .map_err(|_| QueryError::SchedulerStopped)?;
        reply_rx.await.map_err(|_| QueryError::SchedulerStopped)
    }

    /// Blocking counterpart to [`Self::process_summary`].
    ///
    /// This low-level handle does not know the host executor. Application code
    /// should use the guarded facade method instead.
    #[doc(hidden)]
    pub fn process_summary_blocking(
        &self,
        pid: &DreamPid,
    ) -> Result<Option<dreamvm_bif_traits::ProcessSummary>, QueryError> {
        let (reply, reply_rx) = channel();
        self.tx
            .send(SubstrateQuery::ProcessSummary {
                pid: pid.clone(),
                reply: reply.into(),
            })
            .map_err(|_| QueryError::SchedulerStopped)?;
        reply_rx.recv().map_err(|_| QueryError::SchedulerStopped)
    }

    /// Read the largest live process using every scheduler's resident authority.
    ///
    /// # Errors
    ///
    /// Returns [`QueryError::SchedulerStopped`] if any home cannot answer.
    /// A missing contribution never becomes an apparently valid local result.
    #[doc(hidden)]
    pub async fn largest_process_memory(&self) -> Result<Option<(DreamPid, usize)>, QueryError> {
        let (reply, reply_rx) = tokio::sync::oneshot::channel();
        self.tx
            .send(SubstrateQuery::LargestProcessMemory {
                reply: reply.into(),
            })
            .map_err(|_| QueryError::SchedulerStopped)?;
        reply_rx.await.map_err(|_| QueryError::SchedulerStopped)
    }

    /// Read node-wide process memory totals.
    ///
    /// # Errors
    ///
    /// Returns [`QueryError::SchedulerStopped`] if the scheduler cannot accept
    /// or answer the query.
    ///
    /// # Cancellation
    ///
    /// Dropping the future after the query is sent leaves the node-wide
    /// aggregation running on the scheduler(s); its reply is dropped when the
    /// receiver is dropped. No VM-side state is leaked.
    pub async fn memory(&self) -> Result<dreamvm_bif_traits::MemoryStats, QueryError> {
        let (reply, reply_rx) = tokio::sync::oneshot::channel();
        self.tx
            .send(SubstrateQuery::Memory {
                reply: reply.into(),
            })
            .map_err(|_| QueryError::SchedulerStopped)?;
        reply_rx.await.map_err(|_| QueryError::SchedulerStopped)
    }

    /// Blocking counterpart to [`Self::memory`].
    ///
    /// This low-level handle does not know the host executor. Application code
    /// should use the guarded facade method instead.
    #[doc(hidden)]
    pub fn memory_blocking(&self) -> Result<dreamvm_bif_traits::MemoryStats, QueryError> {
        let (reply, reply_rx) = channel();
        self.tx
            .send(SubstrateQuery::Memory {
                reply: reply.into(),
            })
            .map_err(|_| QueryError::SchedulerStopped)?;
        reply_rx.recv().map_err(|_| QueryError::SchedulerStopped)
    }
}

/// Which ERTS break-menu state dump a [`SubstrateQuery::BreakInfo`] asks for.
///
/// Each variant maps one-to-one onto a `do_break` info key: the keys that walk
/// *live* VM state the SIGINT/break handler thread cannot reach directly because
/// it does not own ProcessState, the resident Store, code server, or ETS registry.
/// The handler
/// sends one of these over the [`SubstrateQuery`] channel and blocks on a
/// one-shot reply the scheduler fills at its next slot boundary, the same
/// cross-thread handshake the `IsProcessAlive` / `Whereis` reads use.
///
/// The scheduler-side renderer (`dreamvm_sched::Scheduler::render_break_info`)
/// walks DREAM's live tables and emits the OTP break-menu layout. Counts reflect
/// DREAM's own data structures and may differ from ERTS internal accounting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreakInfoKind {
    /// `p`: per-process info (the `process_info` / `print_process_info` views).
    ProcInfo,
    /// `i`: system info (memory, atom, and module counts).
    SystemInfo,
    /// `l`: loaded modules (current and old code sizes).
    Loaded,
    /// `d`: distribution info (`distribution_info`).
    Distribution,
    /// `D`: ETS tables (`db_info`).
    DbTables,
    /// `o`: port info. A hidden key: `do_break` accepts it but it is not shown
    /// in the menu helpstring.
    PortInfo,
}

/// One process in the interactive `k` (process killer) sub-loop.
///
/// OTP's process killer walks the process table newest-first and, per process,
/// prints its `print_process_info` block followed by the
/// `(k)ill (n)ext (r)eturn:` prompt, then reads one key. DREAM cannot run that
/// interactive loop on the scheduler thread because the keystrokes arrive on
/// the SIGINT/break-handler thread. The scheduler hands the handler the whole
/// listing up front, one entry per process, each carrying the resolved [`DreamPid`]
/// (so a `k` keypress routes straight back to a [`SubstrateQuery::KillProcess`]
/// without re-parsing the pid text) and the pre-rendered `print_process_info`
/// block the handler prints before the prompt.
#[derive(Debug, Clone)]
pub struct ProcessKillEntry {
    /// The process to kill if the operator presses `k` at this entry's prompt.
    pub pid: DreamPid,
    /// The pre-rendered `print_process_info` block (the OTP break-menu layout)
    /// shown above the `(k)ill (n)ext (r)eturn:` prompt.
    pub info: String,
}

/// A synchronous scheduler-owned operation requested from off-slot.
///
/// Each variant carries a one-shot reply sender the scheduler fills while it
/// owns the requested state. The caller mints a fresh reply channel per query
/// and waits synchronously or asynchronously. `DreamSubstrateTx` exposes the
/// corresponding process-liveness operation through its substrate trait
/// implementation.
#[derive(Debug)]
// The allocator delivery is fully admitted before ingress. Keep its exact
// move-only publication carrier inline without a new boxing allocation or
// refusal after that admission.
#[allow(clippy::large_enum_variant)]
pub enum SubstrateQuery {
    /// Probe one stopped process at its captured owner without admitting a signal.
    #[doc(hidden)]
    #[cfg(feature = "beam")]
    ProcessInfoProbe(crate::process_info_probe::ProcessInfoProbeRequest),
    /// Bind one original distributed-spawn reference on its requester owner.
    #[doc(hidden)]
    BindDistSpawnConnection {
        /// Original requester, which determines the authoritative home.
        requester: DreamPid,
        /// Exact request reference retained by that requester.
        request_ref: dreamvm_term::Ref,
        /// Live connection selected by the original outbound head.
        epoch: dreamvm_term::VmNodeConnectionEpoch,
        /// Scalar receipt, completed only by the requester owner.
        reply: QueryReply<SelectedDistSpawnConnectionBinding>,
    },

    /// Apply Rustler's `enif_send(env, pid, NULL, message)` on the caller's
    /// authoritative scheduler.
    ///
    /// This is a narrow compatibility effect rather than general off-VM send
    /// authority. The caller home validates caller and target liveness, emits
    /// process tracing before payload visibility, and commits through the same
    /// NIF-send executor used by ordinary Rustler calls.
    #[doc(hidden)]
    RustlerNifSend {
        /// The process whose admitted dirty invocation issued the send.
        caller: DreamPid,
        /// The local destination process.
        target: DreamPid,

        /// Source-free selected call-arena root crossing from the dirty worker.
        msg: dreamvm_nif::EncodeSource,
        /// `true` when delivery was admitted and committed.
        reply: Sender<bool>,
    },

    /// Is `pid` alive in the authoritative resident set?
    ///
    /// The scheduler answers from its resident authority for a local pid, or
    /// `true` for a non-local pid (the owning node is authoritative for remote
    /// liveness, per the `global:where/1` contract). Mirrors the substrate's
    /// push-only process-liveness fallback, but reads the real table instead of
    /// the snapshot.
    IsProcessAlive {
        /// The pid whose liveness is asked.
        pid: DreamPid,
        /// The one-shot reply channel the scheduler fills with the verdict.
        reply: Sender<bool>,
    },

    /// Convert a pid that names this VM to its canonical local identity.
    ///
    /// This is node-scoped rather than residency-scoped: a dead local pid must
    /// still decode as a local pid, and every scheduler shard shares the VM's
    /// local-node aliases.
    CanonicalLocalPid {
        /// The pid whose ownership is being classified.
        pid: DreamPid,
        /// `Some` with the canonical local value, or `None` for a remote pid.
        reply: Sender<Option<DreamPid>>,
    },

    /// What pid (if any) is `name` registered to in ProcessState?
    ///
    /// The scheduler resolves the canonical name atom from ProcessState. `None`
    /// means an unregistered name or a non-pid (port) registration. This is the
    /// authoritative analogue of the Tx's
    /// own-name snapshot `whereis`; it sees names registered by any host or
    /// BEAM process, not just this host's.
    Whereis {
        /// The registered name to resolve.
        name: Atom,
        /// The one-shot reply channel the scheduler fills with the resolved pid.
        reply: Sender<Option<DreamPid>>,
    },

    /// Render an ERTS break-menu state dump from live VM state.
    ///
    /// The SIGINT/break handler (`dreamvm-cli`) issues this when the user
    /// presses an info key (`p`/`i`/`l`/`d`/`D`/`o`) at the break menu. The
    /// scheduler reads the requested process, code, ETS, or port state and
    /// replies with text in the OTP break-menu layout. `ProcInfo` gathers a
    /// structured contribution from every scheduler before rendering the
    /// node-wide result, as does `SystemInfo` for its scheduler-owned process
    /// totals. Unlike the liveness reads, this carries no pid/name; `kind`
    /// selects the dump. See [`query_break_info`].
    BreakInfo {
        /// Which state dump to render.
        kind: BreakInfoKind,
        /// The one-shot reply channel the scheduler fills with rendered text.
        reply: Sender<String>,
    },

    /// Snapshot the node's live process list for the interactive `k` killer
    /// sub-loop.
    ///
    /// The break handler issues this once when the operator presses `k`, then
    /// drives the per-process `(k)ill (n)ext (r)eturn:` navigation itself over
    /// the tty, where it owns the keystroke stream. The scheduler replies
    /// with one [`ProcessKillEntry`] per live process across all schedulers,
    /// globally newest-first, matching OTP's process-killer descending walk.
    /// See [`query_process_killer_list`].
    ProcessKillerList {
        /// The one-shot reply channel the scheduler fills with the listing.
        reply: Sender<Vec<ProcessKillEntry>>,
    },

    /// One scheduler's contribution to a node-wide process break-info or
    /// process-killer listing.
    ///
    /// Scheduler routing creates this internal fan-out variant. Host code
    /// should never construct it directly.
    #[doc(hidden)]
    ProcessListPart {
        /// Shared aggregate completed by the last scheduler to contribute.
        aggregation: Arc<ProcessListQueryAggregation>,
    },

    /// One scheduler's process contribution to node-wide system info.
    #[doc(hidden)]
    SystemInfoPart {
        /// Shared aggregate completed by the last scheduler to contribute.
        aggregation: Arc<SystemInfoQueryAggregation>,
    },

    /// One scheduler's contribution to a node-wide ETS or port view.
    #[doc(hidden)]
    BreakInfoPart {
        /// Selects shared-state acknowledgement or owned-port collection.
        kind: BreakInfoKind,
        /// Shared aggregate completed by the last scheduler to contribute.
        aggregation: Arc<BreakInfoQueryAggregation>,
    },

    /// Deliver a `kill` exit signal to `pid` (the `k` sub-loop's kill action).
    ///
    /// Mirrors the OTP process killer's `k` case, which sends an untrappable
    /// `kill` exit signal from the init process. `kill` is the untrappable
    /// reason: the target dies with reason `killed` regardless of `trap_exit`.
    /// The scheduler replies `true` if the target was alive (the signal was
    /// delivered), `false` for an already-dead pid. See [`query_kill_process`].
    KillProcess {
        /// The process to kill.
        pid: DreamPid,
        /// The one-shot reply channel: `true` if the target was alive.
        reply: Sender<bool>,
    },

    // --- typed off-VM introspection reads --------------------------------
    //
    // An off-VM caller cannot read scheduler-owned state directly. Each request
    // therefore round-trips through this channel; the on-scheduler counterpart
    // reads the same state through `dreamvm_bif_traits::Env`.
    /// The node-global registered names (`erlang:registered/0`).
    Registered {
        /// The one-shot reply channel the scheduler fills with the atoms.
        reply: Sender<Vec<Atom>>,
    },

    /// The currently connected nodes (`erlang:nodes/0`).
    Nodes {
        /// The one-shot reply channel the scheduler fills with the node names.
        reply: Sender<Vec<NodeName>>,
    },

    /// A typed `process_info`-shaped summary of `pid`, or `None` if not live.
    ///
    /// A cross-process `process_info` is scheduler-owned state (OTP itself traps
    /// for it), so this operation round-trips through the owning scheduler.
    ProcessSummary {
        /// The process to summarise.
        pid: DreamPid,
        /// The one-shot reply channel the scheduler fills with the summary.
        reply: QueryReply<Option<dreamvm_bif_traits::ProcessSummary>>,
    },

    /// Apply an admitted binding change on its exact normal scheduler thread.
    SchedulerBindChange {
        /// Exact requesting VM domain.
        domain: dreamvm_term::VmIdentityDomain,
        /// Zero-based normal scheduler home.
        home: usize,
        /// Checked nonwrapping binding policy generation.
        generation: u64,
        /// Desired logical CPU, or restoration of the initial affinity mask.
        core: Option<u32>,
        /// Typed current-generation application receipt.
        reply: QueryReply<SchedulerBindingControlResult>,
    },

    /// Observe this home's published process-heap requested backing bytes.
    ///
    /// This is an independent owner observation, not a VM-wide atomic total.
    ProcessHeapAllocatedBytes {
        /// Exact VM identity of the admitted requesting owner.
        domain: dreamvm_term::VmIdentityDomain,
        /// Original normal scheduler home.
        home: usize,
        /// Checked home and byte subtotal, or refusal on mismatch/overflow.
        reply: QueryReply<Option<(usize, usize)>>,
    },

    /// Snapshot resident processes on `home` for `erlang:system_info(procs)`.
    ProcessSnapshots {
        /// Exact VM identity of the admitted requesting owner.
        domain: dreamvm_term::VmIdentityDomain,
        /// Original normal scheduler home.
        home: usize,
        /// Checked home and snapshot list, or refusal on mismatch.
        reply: QueryReply<Option<(usize, Vec<dreamvm_process::ProcessSnapshot>)>>,
    },

    /// Publish one allocation-complete allocator response from its exact home.
    ///
    /// The selected caller admits every source role and destination route before
    /// sending any observation. The scheduler validates its VM and home before
    /// committing this sole canonical message arrival.
    AllocatorObservation {
        /// Exact VM authority retained by the requesting process.
        domain: dreamvm_term::VmIdentityDomain,
        /// Zero-based normal scheduler home whose ingress must service this.
        home: usize,
        /// Existing canonical mailbox publication with its retained source.
        delivery: Box<dreamvm_process::PreparedResidentSignalDelivery>,
        /// Completion after this home's sole publication attempt.
        reply: QueryReply<Result<usize, AllocatorObservationFailure>>,
    },

    /// Largest live process across every original scheduler home.
    #[doc(hidden)]
    LargestProcessMemory {
        /// Original async or blocking query completion.
        reply: QueryReply<Option<(DreamPid, usize)>>,
    },
    /// One scheduler's scalar contribution to the original memory read.
    #[doc(hidden)]
    LargestProcessMemoryPart {
        /// Original all-home completion, failed if any home withdraws.
        aggregation: Arc<LargestProcessMemoryAggregation>,
    },

    /// Node-wide process-tier memory aggregates.
    Memory {
        /// The one-shot reply channel the scheduler fills with the aggregates.
        reply: QueryReply<dreamvm_bif_traits::MemoryStats>,
    },

    /// One scheduler's contribution to a node-wide [`Self::Memory`] query.
    ///
    /// Scheduler routing creates this internal fan-out variant. Host code
    /// should never construct it directly.
    #[doc(hidden)]
    MemoryPart {
        /// Shared aggregate completed by the last scheduler to contribute.
        aggregation: Arc<MemoryQueryAggregation>,
    },
}

const _: () = assert!(core::mem::size_of::<SubstrateQuery>() <= 192);

impl SubstrateQuery {
    /// Return the local-process target whose resident scheduler must answer.
    ///
    /// The remaining variants describe node-scoped reads and are not candidates
    /// for pid-residency routing. Their multi-scheduler aggregation or central
    /// ownership is a separate runtime contract.
    #[doc(hidden)]
    #[must_use]
    pub fn process_target(&self) -> Option<&DreamPid> {
        match self {
            // This request already names its fixed home. A moving owner must
            // answer NeedSignal rather than dropping an admitted caller wait.
            #[cfg(feature = "beam")]
            Self::ProcessInfoProbe(_) => None,
            Self::BindDistSpawnConnection { requester, .. } => Some(requester),
            Self::RustlerNifSend { caller, .. } => Some(caller),
            Self::IsProcessAlive { pid, .. }
            | Self::KillProcess { pid, .. }
            | Self::ProcessSummary { pid, .. } => Some(pid),

            Self::AllocatorObservation { .. }
            | Self::ProcessHeapAllocatedBytes { .. }
            | Self::ProcessSnapshots { .. }
            | Self::SchedulerBindChange { .. } => None,
            Self::CanonicalLocalPid { .. }
            | Self::Whereis { .. }
            | Self::BreakInfo { .. }
            | Self::ProcessKillerList { .. }
            | Self::ProcessListPart { .. }
            | Self::SystemInfoPart { .. }
            | Self::BreakInfoPart { .. }
            | Self::Registered { .. }
            | Self::Nodes { .. }
            | Self::LargestProcessMemory { .. }
            | Self::LargestProcessMemoryPart { .. }
            | Self::Memory { .. }
            | Self::MemoryPart { .. } => None,
        }
    }
}

/// Issue an authoritative `is_process_alive` round-trip: send the query, block
/// the calling (drive-task) thread on the one-shot reply.
///
/// Returns the snapshot-conservative `true` if the query channel or the reply
/// is dropped (the scheduler is shutting down): a host mid-transaction during
/// shutdown degrades to "assume alive" rather than spuriously reporting a
/// process dead, matching the push-only fallback. Factored out of
/// `DreamSubstrateTx` so the request/reply handshake lives next to the
/// `SubstrateQuery` definition.
pub(crate) fn query_is_process_alive(tx: &SubstrateQuerySender, pid: &DreamPid) -> bool {
    let (reply, reply_rx) = channel::<bool>();
    if tx
        .send(SubstrateQuery::IsProcessAlive {
            pid: pid.clone(),
            reply,
        })
        .is_err()
    {
        return true; // scheduler gone: conservative "alive"
    }
    reply_rx.recv().unwrap_or(true)
}

/// Issue a break-menu info-dump round-trip: send the [`SubstrateQuery::BreakInfo`]
/// request, block the calling (break-handler) thread on the one-shot reply.
///
/// Returns `None` if the query channel is gone or the scheduler does not answer
/// within the bound; the break handler then prints nothing for that key and
/// returns to the shell rather than wedging on a dead/stuck scheduler. The
/// bound matters here (unlike the liveness reads, which run while BEAM code is
/// active so the scheduler is provably draining): the break menu fires while
/// the shell sits idle at the prompt, and although the daemon drive loop
/// re-enters `run_one` (and thus `drain_substrate_queries`) at least every
/// ~10ms park cap, a wedged scheduler must not strand the handler forever.
pub fn query_break_info(tx: &SubstrateQuerySender, kind: BreakInfoKind) -> Option<String> {
    use std::time::Duration;
    let (reply, reply_rx) = channel::<String>();
    if tx.send(SubstrateQuery::BreakInfo { kind, reply }).is_err() {
        return None; // scheduler gone: nothing to render
    }
    // 5s is generous: the drive loop drains queries every <=10ms even when
    // idle, so a healthy scheduler answers near-instantly. The bound only
    // guards a genuinely stuck scheduler.
    reply_rx.recv_timeout(Duration::from_secs(5)).ok()
}

/// Issue a process-killer listing round-trip: send [`SubstrateQuery::ProcessKillerList`],
/// block the calling (break-handler) thread on the one-shot reply.
///
/// Returns `None` if the query channel is gone or the scheduler does not answer
/// within the bound; the break handler then abandons the `k` sub-loop and
/// returns to the shell rather than wedging on a dead/stuck scheduler. The bound
/// matches [`query_break_info`]: the drive loop drains queries every <=10ms even
/// at idle, so a healthy scheduler answers near-instantly.
pub fn query_process_killer_list(tx: &SubstrateQuerySender) -> Option<Vec<ProcessKillEntry>> {
    use std::time::Duration;
    let (reply, reply_rx) = channel::<Vec<ProcessKillEntry>>();
    if tx
        .send(SubstrateQuery::ProcessKillerList { reply })
        .is_err()
    {
        return None; // scheduler gone: nothing to list
    }
    reply_rx.recv_timeout(Duration::from_secs(5)).ok()
}

/// Issue a kill round-trip: send [`SubstrateQuery::KillProcess`] for `pid`, block
/// on the one-shot reply.
///
/// Returns `true` if the scheduler confirmed the target was alive and the `kill`
/// signal was delivered, `false` for an already-dead pid or if the scheduler is
/// gone / did not answer in the bound. The round-trip (rather than fire-and-
/// forget) guarantees the untrappable kill signal is queued before the sub-loop
/// advances. The process reaches its exit boundary asynchronously; this reply
/// is not a termination fence.
pub fn query_kill_process(tx: &SubstrateQuerySender, pid: DreamPid) -> bool {
    use std::time::Duration;
    let (reply, reply_rx) = channel::<bool>();
    if tx.send(SubstrateQuery::KillProcess { pid, reply }).is_err() {
        return false; // scheduler gone: nothing killed
    }
    reply_rx
        .recv_timeout(Duration::from_secs(5))
        .unwrap_or(false)
}

/// Issue an authoritative `whereis` round-trip.
///
/// Returns `None` when the name is unregistered or the scheduler stops before
/// answering.
pub(crate) fn query_whereis(tx: &SubstrateQuerySender, name: &Atom) -> Option<DreamPid> {
    let (reply, reply_rx) = channel::<Option<DreamPid>>();
    if tx
        .send(SubstrateQuery::Whereis {
            name: name.clone(),
            reply,
        })
        .is_err()
    {
        return None; // scheduler gone: name unresolvable
    }
    reply_rx.recv().unwrap_or(None)
}

/// Issue a `registered` round-trip. Empty on a dropped channel (scheduler
/// shutting down), since no authoritative enumeration is available.
pub(crate) fn query_registered(tx: &SubstrateQuerySender) -> Vec<Atom> {
    let (reply, reply_rx) = channel::<Vec<Atom>>();
    if tx.send(SubstrateQuery::Registered { reply }).is_err() {
        return Vec::new();
    }
    reply_rx.recv().unwrap_or_default()
}

/// Issue a `nodes` round-trip. Empty on a dropped channel.
pub(crate) fn query_nodes(tx: &SubstrateQuerySender) -> Vec<NodeName> {
    let (reply, reply_rx) = channel::<Vec<NodeName>>();
    if tx.send(SubstrateQuery::Nodes { reply }).is_err() {
        return Vec::new();
    }
    reply_rx.recv().unwrap_or_default()
}

/// Issue a `process_summary` round-trip. `None` on a dropped channel or a
/// not-live pid.
pub(crate) fn query_process_summary(
    tx: &SubstrateQuerySender,
    pid: &DreamPid,
) -> Option<dreamvm_bif_traits::ProcessSummary> {
    let (reply, reply_rx) = channel::<Option<dreamvm_bif_traits::ProcessSummary>>();
    if tx
        .send(SubstrateQuery::ProcessSummary {
            pid: pid.clone(),
            reply: reply.into(),
        })
        .is_err()
    {
        return None;
    }
    reply_rx.recv().unwrap_or(None)
}

/// Issue a `memory` round-trip. Zeroed aggregates on a dropped channel.
pub(crate) fn query_memory(tx: &SubstrateQuerySender) -> dreamvm_bif_traits::MemoryStats {
    let (reply, reply_rx) = channel::<dreamvm_bif_traits::MemoryStats>();
    if tx
        .send(SubstrateQuery::Memory {
            reply: reply.into(),
        })
        .is_err()
    {
        return dreamvm_bif_traits::MemoryStats {
            process_count: 0,
            total_heap_words: 0,
            total_message_queue_len: 0,
        };
    }
    reply_rx.recv().unwrap_or(dreamvm_bif_traits::MemoryStats {
        process_count: 0,
        total_heap_words: 0,
        total_message_queue_len: 0,
    })
}
