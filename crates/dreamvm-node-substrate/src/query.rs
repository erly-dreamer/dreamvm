//! The `SubstrateQuery` authoritative-read hatch (ADR 0015 C10).
//!
//! The push-only `HostOp` channel (C2) is one-directional: a host queues an
//! effect and never reads a result back. That suffices for the file / code / io
//! hosts, whose `is_process_alive` / `whereis` calls are answered from the Tx's
//! own-name snapshot. The **global** host is the first that needs an
//! *authoritative* answer to `is_process_alive(Pid)` / `whereis(Name)` for an
//! ARBITRARY pid/name mid-turn -- one the snapshot cannot give (the snapshot
//! only knows the host's own registered names, and a registered pid may have
//! died without the host observing it). OTP's `global:where/1`
//! (`global.erl:2070-2082`) gates registration and `send` on exactly this
//! liveness read.
//!
//! # The shape: a request/`oneshot` mirror of the `HostOp` drain
//!
//! `ProcessTable` is owned by the scheduler thread by value (ADR 0014); the
//! host drive task (a tokio task on a *different* thread) cannot read it. So an
//! authoritative read is a **synchronous round-trip across the two threads**:
//!
//! ```text
//!   HOST DRIVE TASK (tokio thread)            SCHEDULER THREAD (owns ProcessTable)
//!     tx.is_process_alive(pid)  ----query---->  drain_substrate_queries() at slot boundary
//!       std::mpsc::send(IsProcessAlive{           table.is_alive(pid) under &mut
//!         pid, reply })                           reply.send(answer)
//!       reply_rx.recv()  <-------answer---------
//!       (blocks THIS tokio thread until the
//!        scheduler answers -- safe: the answerer
//!        is a DIFFERENT thread, so no deadlock)
//! ```
//!
//! The reply is a `std::sync::mpsc` one-shot (a fresh channel per query). The
//! host blocks the drive-task thread on `reply_rx.recv()`; the scheduler answers
//! at its next slot boundary, exactly as it drains `host_op_rx`. The two
//! channels are symmetric: `host_op_tx` carries push-only *effects*,
//! `query_tx` carries *request/reply reads*. This is the `PgHostHandle`
//! request/`oneshot` shape the design kept visible (ADR 0015 risk note), built
//! once, generically, here.
//!
//! # Why blocking the drive-task thread is correct (and not the `block_on` ban)
//!
//! The stewardship ban is on `Handle::block_on` *on the scheduler thread* (it
//! would freeze every BEAM process). Blocking the *host drive-task* thread on a
//! `std::mpsc::recv` is different: (a) it is a different thread than the
//! scheduler, so the scheduler keeps running and answering; (b) the global
//! host's liveness reads are low-frequency registry-transaction gates, not a
//! hot path. A host that needs to stay responsive while a query is outstanding
//! would instead `.await` an async reply -- but the `NodeSubstrate` trait's
//! `is_process_alive` / `whereis` are synchronous `&self`, so the synchronous
//! blocking round-trip is the faithful mapping.

use std::sync::mpsc::{Sender, channel};

use erly_symbols::{Atom, NodeName, Pid};

/// A scheduler-owned introspection read could not be completed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum QueryError {
    /// The scheduler stopped before it could accept or answer the query.
    #[error("the VM stopped before it could answer the introspection query")]
    SchedulerStopped,
}

/// Cloneable handle for authoritative reads from a running scheduler.
///
/// The scheduler owns its process table. This handle sends a query to that
/// scheduler and waits for the answer, so callers never observe partially
/// updated runtime state.
#[derive(Clone, Debug)]
pub struct QueryHandle {
    tx: Sender<SubstrateQuery>,
}

impl QueryHandle {
    /// Wrap a scheduler's query sender.
    pub fn new(tx: Sender<SubstrateQuery>) -> Self {
        Self { tx }
    }

    /// Read a process summary, or `None` if the process is no longer alive.
    pub fn process_summary(
        &self,
        pid: &Pid,
    ) -> Result<Option<dreamvm_bif_traits::ProcessSummary>, QueryError> {
        let (reply, reply_rx) = channel();
        self.tx
            .send(SubstrateQuery::ProcessSummary {
                pid: pid.clone(),
                reply,
            })
            .map_err(|_| QueryError::SchedulerStopped)?;
        reply_rx.recv().map_err(|_| QueryError::SchedulerStopped)
    }

    /// Read node-wide process memory totals.
    pub fn memory(&self) -> Result<dreamvm_bif_traits::MemoryStats, QueryError> {
        let (reply, reply_rx) = channel();
        self.tx
            .send(SubstrateQuery::Memory { reply })
            .map_err(|_| QueryError::SchedulerStopped)?;
        reply_rx.recv().map_err(|_| QueryError::SchedulerStopped)
    }
}

/// Which ERTS break-menu state dump a [`SubstrateQuery::BreakInfo`] asks for.
///
/// Each variant maps one-to-one onto a `do_break` info key
/// (`erts/emulator/beam/break.c`): the keys that walk *live* VM state the
/// SIGINT/break handler thread cannot reach directly (it does not own the
/// `ProcessTable` / code server / ETS registry under ADR 0014). The handler
/// sends one of these over the [`SubstrateQuery`] channel and blocks on a
/// one-shot reply the scheduler fills at its next slot boundary -- the same
/// cross-thread handshake the `IsProcessAlive` / `Whereis` reads use.
///
/// The scheduler-side renderer (`dreamvm_sched::Scheduler::render_break_info`)
/// walks DREAM's real tables and emits the OTP `break.c` layout. Absolute
/// numbers (heap words, code sizes, table object counts) are DREAM-native, the
/// `statistics(io)` posture: a faithful dump of DREAM's own internals beats a
/// blank screen when the operator presses the key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreakInfoKind {
    /// `p` -- per-process info (`break.c::process_info` / `print_process_info`).
    ProcInfo,
    /// `i` -- system info (`break.c::info`: memory / atom / module counts).
    SystemInfo,
    /// `l` -- loaded modules (`break.c::loaded`: current/old code sizes).
    Loaded,
    /// `d` -- distribution info (`break.c`/`dist.c::distribution_info`).
    Distribution,
    /// `D` -- ETS tables (`break.c`/`erl_db.c::db_info`).
    DbTables,
    /// `o` -- port info (`break.c::port_info`). A hidden key: `do_break` accepts
    /// it but it is not shown in the menu helpstring.
    PortInfo,
}

/// One process in the interactive `k` (process killer) sub-loop.
///
/// OTP's `break.c::process_killer` walks the process table newest-first and, per
/// process, prints its `print_process_info` block followed by the
/// `(k)ill (n)ext (r)eturn:` prompt, then reads one key. DREAM cannot run that
/// interactive loop on the scheduler thread (the keystrokes arrive on the
/// SIGINT/break-handler thread, ADR 0014), so the scheduler hands the break
/// handler the whole listing up front -- one entry per process, each carrying
/// the resolved [`Pid`] (so a `k` keypress routes straight back to a
/// [`SubstrateQuery::KillProcess`] without re-parsing the pid text) and the
/// pre-rendered `print_process_info` block the handler prints before the prompt.
#[derive(Debug, Clone)]
pub struct ProcessKillEntry {
    /// The process to kill if the operator presses `k` at this entry's prompt.
    pub pid: Pid,
    /// The pre-rendered `print_process_info` block (OTP `break.c` layout) shown
    /// above the `(k)ill (n)ext (r)eturn:` prompt.
    pub info: String,
}

/// An authoritative read request the host sends to the scheduler drain.
///
/// Each variant carries a one-shot reply `Sender` the scheduler fills under its
/// `&mut ProcessTable`. The host mints a fresh reply channel per query and
/// blocks on the receiver. `DreamSubstrateTx` exposes the corresponding
/// process-liveness operation through its substrate trait implementation.
#[derive(Debug)]
pub enum SubstrateQuery {
    /// Is `pid` alive in the authoritative `ProcessTable`?
    ///
    /// The scheduler answers `ProcessTable::is_alive(pid)` for a local pid, or
    /// `true` for a non-local pid (the owning node is authoritative for remote
    /// liveness -- the `global:where/1` contract). Mirrors
    /// the substrate's push-only process-liveness fallback, but reads the real
    /// table instead of the snapshot.
    IsProcessAlive {
        /// The pid whose liveness is asked.
        pid: Pid,
        /// The one-shot reply channel the scheduler fills with the verdict.
        reply: Sender<bool>,
    },

    /// What pid (if any) is `name` registered to in the authoritative table?
    ///
    /// The scheduler answers `ProcessTable::whereis_name(name)`, resolving the
    /// canonical name atom. `None` for an unregistered name or a non-pid
    /// (port) registration. This is the authoritative analogue of the Tx's
    /// own-name snapshot `whereis` -- it sees names registered by ANY host /
    /// BEAM process, not just this host's.
    Whereis {
        /// The registered name to resolve.
        name: Atom,
        /// The one-shot reply channel the scheduler fills with the resolved pid.
        reply: Sender<Option<Pid>>,
    },

    /// Render an ERTS break-menu state dump from live VM state.
    ///
    /// The SIGINT/break handler (`dreamvm-cli`) issues this when the user
    /// presses an info key (`p`/`i`/`l`/`d`/`D`/`k`) at the break menu. The
    /// scheduler walks its `ProcessTable` / code server / ETS registry under
    /// `&mut self` and replies with the rendered text in the OTP `break.c`
    /// layout. Unlike the liveness reads, this carries no pid/name -- the
    /// `kind` selects which dump to render. See [`query_break_info`].
    BreakInfo {
        /// Which state dump to render.
        kind: BreakInfoKind,
        /// The one-shot reply channel the scheduler fills with rendered text.
        reply: Sender<String>,
    },

    /// Snapshot the live process list for the interactive `k` killer sub-loop.
    ///
    /// The break handler issues this once when the operator presses `k`, then
    /// drives the per-process `(k)ill (n)ext (r)eturn:` navigation itself over
    /// the tty (it owns the keystroke stream, ADR 0014). The scheduler replies
    /// with one [`ProcessKillEntry`] per live process, newest-first, matching
    /// OTP `break.c::process_killer`'s descending walk. See
    /// [`query_process_killer_list`].
    ProcessKillerList {
        /// The one-shot reply channel the scheduler fills with the listing.
        reply: Sender<Vec<ProcessKillEntry>>,
    },

    /// Deliver a `kill` exit signal to `pid` (the `k` sub-loop's kill action).
    ///
    /// Mirrors OTP `break.c::process_killer`'s `k` case, which sends a `kill`
    /// exit signal from the init process
    /// (`erts_proc_sig_send_exit(.., am_kill, ..)`). `kill` is the untrappable
    /// reason: the target dies with reason `killed` regardless of `trap_exit`.
    /// The scheduler replies `true` if the target was alive (the signal was
    /// delivered), `false` for an already-dead pid. See [`query_kill_process`].
    KillProcess {
        /// The process to kill.
        pid: Pid,
        /// The one-shot reply channel: `true` if the target was alive.
        reply: Sender<bool>,
    },

    // --- typed introspection reads (E3, the off-VM twin) ------------------
    //
    // The off-VM half of the introspection twin: an off-VM caller cannot read
    // the scheduler-owned `ProcessTable` directly (it is not on the scheduler
    // thread), so each read is a stated round-trip over this channel -- never a
    // racy raw read. The on-scheduler `Env` twin of each reads the table in
    // place (`dreamvm_bif_traits::Env`). The scheduler answers all four in
    // `drain_substrate_queries` under its `&mut ProcessTable`.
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
    /// for it), so this is the honest round-trip form -- never a racy raw read.
    ProcessSummary {
        /// The process to summarise.
        pid: Pid,
        /// The one-shot reply channel the scheduler fills with the summary.
        reply: Sender<Option<dreamvm_bif_traits::ProcessSummary>>,
    },

    /// The node-wide process-tier memory aggregates (`erlang:memory()`-shaped).
    Memory {
        /// The one-shot reply channel the scheduler fills with the aggregates.
        reply: Sender<dreamvm_bif_traits::MemoryStats>,
    },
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
pub(crate) fn query_is_process_alive(tx: &Sender<SubstrateQuery>, pid: &Pid) -> bool {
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

/// Issue an authoritative `whereis` round-trip: send the query, block on the
/// one-shot reply.
///
/// Returns `None` if the query channel or the reply is dropped (scheduler
/// shutting down): an unresolvable name during shutdown reads as unregistered,
/// the safe degrade for a registry lookup.
/// Issue a break-menu info-dump round-trip: send the [`SubstrateQuery::BreakInfo`]
/// request, block the calling (break-handler) thread on the one-shot reply.
///
/// Returns `None` if the query channel is gone or the scheduler does not answer
/// within the bound -- the break handler then prints nothing for that key and
/// returns to the shell rather than wedging on a dead/stuck scheduler. The
/// bound matters here (unlike the liveness reads, which run while BEAM code is
/// active so the scheduler is provably draining): the break menu fires while
/// the shell sits idle at the prompt, and although the daemon drive loop
/// re-enters `run_one` -- and thus `drain_substrate_queries` -- at least every
/// ~10ms park cap, a wedged scheduler must not strand the handler forever.
pub fn query_break_info(tx: &Sender<SubstrateQuery>, kind: BreakInfoKind) -> Option<String> {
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
/// within the bound -- the break handler then abandons the `k` sub-loop and
/// returns to the shell rather than wedging on a dead/stuck scheduler. The bound
/// matches [`query_break_info`]: the drive loop drains queries every <=10ms even
/// at idle, so a healthy scheduler answers near-instantly.
pub fn query_process_killer_list(tx: &Sender<SubstrateQuery>) -> Option<Vec<ProcessKillEntry>> {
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
/// forget) guarantees the kill is applied before the sub-loop advances to the
/// next process, so a follow-up `is_process_alive` observes the death.
pub fn query_kill_process(tx: &Sender<SubstrateQuery>, pid: Pid) -> bool {
    use std::time::Duration;
    let (reply, reply_rx) = channel::<bool>();
    if tx.send(SubstrateQuery::KillProcess { pid, reply }).is_err() {
        return false; // scheduler gone: nothing killed
    }
    reply_rx
        .recv_timeout(Duration::from_secs(5))
        .unwrap_or(false)
}

pub(crate) fn query_whereis(tx: &Sender<SubstrateQuery>, name: &Atom) -> Option<Pid> {
    let (reply, reply_rx) = channel::<Option<Pid>>();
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
/// shutting down): the honest safe-degrade for a registry enumeration.
pub(crate) fn query_registered(tx: &Sender<SubstrateQuery>) -> Vec<Atom> {
    let (reply, reply_rx) = channel::<Vec<Atom>>();
    if tx.send(SubstrateQuery::Registered { reply }).is_err() {
        return Vec::new();
    }
    reply_rx.recv().unwrap_or_default()
}

/// Issue a `nodes` round-trip. Empty on a dropped channel.
pub(crate) fn query_nodes(tx: &Sender<SubstrateQuery>) -> Vec<NodeName> {
    let (reply, reply_rx) = channel::<Vec<NodeName>>();
    if tx.send(SubstrateQuery::Nodes { reply }).is_err() {
        return Vec::new();
    }
    reply_rx.recv().unwrap_or_default()
}

/// Issue a `process_summary` round-trip. `None` on a dropped channel or a
/// not-live pid.
pub(crate) fn query_process_summary(
    tx: &Sender<SubstrateQuery>,
    pid: &Pid,
) -> Option<dreamvm_bif_traits::ProcessSummary> {
    let (reply, reply_rx) = channel::<Option<dreamvm_bif_traits::ProcessSummary>>();
    if tx
        .send(SubstrateQuery::ProcessSummary {
            pid: pid.clone(),
            reply,
        })
        .is_err()
    {
        return None;
    }
    reply_rx.recv().unwrap_or(None)
}

/// Issue a `memory` round-trip. Zeroed aggregates on a dropped channel.
pub(crate) fn query_memory(tx: &Sender<SubstrateQuery>) -> dreamvm_bif_traits::MemoryStats {
    let (reply, reply_rx) = channel::<dreamvm_bif_traits::MemoryStats>();
    if tx.send(SubstrateQuery::Memory { reply }).is_err() {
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
