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

use erly_symbols::{Atom, Pid};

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
    /// `k` -- process killer listing (`break.c::process_killer`).
    ProcessKiller,
    /// `o` -- port info (`break.c::port_info`). A hidden key: `do_break` accepts
    /// it but it is not shown in the menu helpstring.
    PortInfo,
}

/// An authoritative read request the host sends to the scheduler drain.
///
/// Each variant carries a one-shot reply `Sender` the scheduler fills under its
/// `&mut ProcessTable`. The host mints a fresh reply channel per query and
/// blocks on the receiver; see [`crate::DreamSubstrateTx::is_process_alive`].
#[derive(Debug)]
pub enum SubstrateQuery {
    /// Is `pid` alive in the authoritative `ProcessTable`?
    ///
    /// The scheduler answers `ProcessTable::is_alive(pid)` for a local pid, or
    /// `true` for a non-local pid (the owning node is authoritative for remote
    /// liveness -- the `global:where/1` contract). Mirrors
    /// [`crate::DreamSubstrateTx::is_process_alive`]'s push-only fallback, but
    /// reads the real table instead of the snapshot.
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
