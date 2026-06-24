//! Node-global live-pid view (`erlang:is_process_alive/1` cross-scheduler
//! liveness, K-A chunk 5f query-BIF follow-up).
//!
//! # Why this is node-global, not per-scheduler
//!
//! `erlang:is_process_alive(Pid)` answers a node-wide question: does this pid
//! name a process that exists and has not exited, anywhere on the node? In BEAM
//! the process table is conceptually one node-global structure, so the answer is
//! independent of which scheduler thread the caller runs on
//! (`erts/emulator/beam/erl_bif_info.c::is_process_alive_1`).
//!
//! DREAM runs N scheduler threads, each owning its own [`crate::ProcessTable`]
//! (the lifecycle record for the pids HOMED on that scheduler). A process homed
//! on -- or stolen onto -- scheduler B is absent from scheduler A's table, so the
//! bare `is_alive_observed` read on the caller's table reports `false` for a
//! genuinely-live sibling-owned process. That is the K-A chunk 5f bug: OTP's
//! `logger_h_common:log/2` asserts `true = is_process_alive(OlpPid)` on EVERY log
//! event; at the N=CPU default the OlpPid frequently lives on a sibling scheduler,
//! the assert fails `{badmatch,false}`, the logger handler removes itself
//! (`removed_failing_handler`), and logging dies mid-stream under load.
//!
//! Unlike a registered name (which has no home encoding), a pid DOES encode its
//! home scheduler, so signals route cross-scheduler. But `is_process_alive` is a
//! synchronous QUERY -- it needs an answer in the caller's BIF body, not a
//! fire-and-forget delivery. Routing it to the owning scheduler needs the dormant
//! cross-scheduler request/reply RESUME primitive (the "R6 pickup"). A node-global
//! live-pid SET serves the boolean answer with O(1) reads instead: the hot-path
//! usage is read-heavy (one read per log event), so cheap reads matter more than
//! cheap spawn/exit, and the set is the minimal structure that answers
//! "exists + not exited" cross-scheduler.
//!
//! # Lifecycle (insert at spawn, remove at exit)
//!
//! A pid is inserted when its `Process` record is CREATED (`spawn_impl`) and
//! removed when the process EXITS (the `exit_process` / `remove_process_halted`
//! reap paths, alongside the name/alias cleanup). MIGRATION does NOT touch the
//! set: a process moving from one scheduler's table to another is still alive, so
//! `pack_for_migration` / `install_migrated` leave the set entry in place.
//!
//! The set holds only LOCAL-node pids (every `spawn_impl` pid is local-node);
//! callers gate the consult on `pid.node() == local_node()`, so a remote-node pid
//! is never served from here -- remote liveness stays the distribution path,
//! untouched.
//!
//! The sibling `ProcessTable`s share ONE instance behind an `Arc<RwLock<_>>`
//! ([`SharedLiveSet`]) installed at sibling construction, exactly as they already
//! share the node-global name registry and alias table. At N=1 the single table
//! owns its own set and the answer is byte-identical (every local pid is
//! self-owned and present).

use std::collections::HashSet;
use std::sync::{Arc, RwLock};

use erly_symbols::Pid as ErlPid;

/// The shared handle every sibling `ProcessTable` holds. Cloning it is a cheap
/// `Arc::clone`; all clones observe one another's writes under the lock.
pub type SharedLiveSet = Arc<RwLock<LiveSet>>;

/// Create a fresh, empty shared live-pid set.
///
/// `ProcessTable::new` / `with_arc_pid_gen` each call this for a standalone
/// table; `Scheduler::new_sibling` instead clones the primary's handle so all
/// N tables share one node-global live set.
pub fn new_shared() -> SharedLiveSet {
    Arc::new(RwLock::new(LiveSet::default()))
}

/// The node-global set of live (created, not-yet-exited) local-node pids.
#[derive(Debug, Default)]
pub struct LiveSet {
    pids: HashSet<ErlPid>,
}

impl LiveSet {
    /// Record that `pid` now names a live process. Called at spawn, BEFORE any
    /// BEAM code can observe the pid.
    pub fn insert(&mut self, pid: ErlPid) {
        self.pids.insert(pid);
    }

    /// Record that `pid` has exited. Called from the process-reap paths.
    /// Returns whether the pid was present (test/introspection helper).
    pub fn remove(&mut self, pid: &ErlPid) -> bool {
        self.pids.remove(pid)
    }

    /// Whether `pid` names a live process on the node.
    pub fn contains(&self, pid: &ErlPid) -> bool {
        self.pids.contains(pid)
    }

    /// Number of live pids tracked (test/introspection helper).
    pub fn len(&self) -> usize {
        self.pids.len()
    }

    /// Whether the set holds no live pids.
    pub fn is_empty(&self) -> bool {
        self.pids.is_empty()
    }
}
