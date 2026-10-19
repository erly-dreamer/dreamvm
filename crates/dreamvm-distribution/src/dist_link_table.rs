//! Per-connection distribution link and monitor tables.
//!
//! When a remote process links to or monitors a local process, OTP records
//! the relationship in two places: the local process's link/monitor set
//! (driving local-side semantics) AND a distribution-level table keyed by the
//! connection (driving the *reverse* signal when the local process exits).
//!
//! DREAM's local-side recording happens via `Signal::Link` / `Signal::Monitor`
//! draining into `Process::links` / `Process::monitors_in`.  These tables
//! capture the connection-level half: which remote peers must be told (via
//! `DOP_EXIT` / `DOP_MONITOR_P_EXIT`) when a local process dies.
//!
//! # Why per-connection
//!
//! Each `PeerConnection` owns one of each table.  The connection identity *is*
//! the `conn_id` from OTP's `(local_pid, remote_pid, conn_id)` triple: entries
//! in a connection's table are implicitly scoped to that connection, so we do
//! not store a redundant connection id field.  On connection loss the whole
//! table is dropped, matching OTP's `erts_do_net_exits` teardown.
//!
//! # Reverse-send hook (node-side)
//!
//! `links_to_notify` / `monitors_to_notify` produce the `DistMessage`s that
//! must be flushed back to the peer when a local process exits.  The exit path
//! lives in the node coordinator (`dreamvm-node`), which owns both the process
//! exit lifecycle and the `DistClient` pool; it walks these tables on local
//! process exit and sends the resulting messages.

use dreamvm_term::{Pid as DreamPid, Ref as DreamRef};
use erly_erldist_tokio::{DistMessage, MonitorTarget};
use erly_etf::Term as EtfTerm;
use erly_symbols::{Pid as ErlPid, Ref as ErlRef};
use indexmap::IndexMap;
use indexmap::{Equivalent, IndexSet};
use rustc_hash::FxBuildHasher;
#[cfg(feature = "indexed-inbound-monitors")]
use std::collections::HashMap;
use std::hash::{Hash, Hasher};

/// Reservation failure from the active link-table representation.
#[derive(Debug, thiserror::Error)]
pub(crate) enum DistLinkReserveError {
    #[error("small link vector reservation failed: {0}")]
    Small(#[source] std::collections::TryReserveError),
    #[error("indexed link set reservation failed: {0}")]
    Indexed(#[source] indexmap::TryReserveError),
}

/// Build a link-death / spawn-link-reject exit control message, selecting the
/// `DFLAG_EXIT_PAYLOAD` wire variant.
///
/// When the peer negotiated `DFLAG_EXIT_PAYLOAD`, OTP sends `DOP_PAYLOAD_EXIT`
/// (op 24) carrying the reason as a separate, fragmentable payload term;
/// otherwise it sends the legacy `DOP_EXIT` (op 3) with the reason inlined in
/// the control tuple. The `erly-erldist` encoder assigns a fixed opcode per
/// `DistMessage` variant, so the sender, not the codec, picks the variant
/// from the negotiated flag.
pub(crate) fn exit_signal(
    exit_payload: bool,
    from: ErlPid,
    to: ErlPid,
    reason: EtfTerm,
    trace_token: Option<EtfTerm>,
) -> DistMessage {
    if exit_payload {
        DistMessage::PayloadExit {
            from,
            to,
            reason,
            trace_token,
        }
    } else {
        DistMessage::Exit {
            from,
            to,
            reason,
            trace_token,
        }
    }
}

/// Build a monitor-death exit control message, selecting the
/// `DFLAG_EXIT_PAYLOAD` wire variant.
///
/// With `DFLAG_EXIT_PAYLOAD` negotiated OTP sends `DOP_PAYLOAD_MONITOR_P_EXIT`
/// (op 28) carrying the reason as a separate payload; otherwise the legacy
/// `DOP_MONITOR_P_EXIT` (op 21) inlines the reason. Same sender-picks-variant
/// discipline as the private `exit_signal` helper.
pub(crate) fn monitor_exit_signal(
    exit_payload: bool,
    from: MonitorTarget,
    to: ErlPid,
    ref_: ErlRef,
    reason: EtfTerm,
) -> DistMessage {
    if exit_payload {
        DistMessage::PayloadMonitorPExit {
            from,
            to,
            ref_,
            reason,
        }
    } else {
        DistMessage::MonitorPExit {
            from,
            to,
            ref_,
            reason,
        }
    }
}

/// Distribution-level link table for one peer connection.
///
/// Stores `(local_pid, remote_pid)` pairs for every link established across
/// this connection.  When a local process exits, the node walks this table to
/// find the remote peers that linked to it and sends each a `DOP_EXIT`. Local
/// Local pids retain their VM provenance. Node/creation projection is deferred
/// until a control message is built for the wire.
#[derive(Debug, Default)]
pub struct DistLinkTable {
    /// Each entry is `(local_pid, remote_pid)`.
    links: IndexedDistLinks,
}

const DIST_LINK_PROMOTE_LEN: usize = 32;
const DIST_LINK_DEMOTE_LEN: usize = 2;

#[derive(Debug)]
enum IndexedDistLinks {
    Small(Vec<(DreamPid, ErlPid)>),
    /// Fx hashing is an internal performance choice, not a collision-resistance boundary.
    Indexed(IndexSet<(DreamPid, ErlPid), FxBuildHasher>),
}

impl Default for IndexedDistLinks {
    fn default() -> Self {
        Self::Small(Vec::new())
    }
}

impl IndexedDistLinks {
    fn len(&self) -> usize {
        match self {
            Self::Small(entries) => entries.len(),
            Self::Indexed(entries) => entries.len(),
        }
    }

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn iter(&self) -> DistLinkEntries<'_> {
        match self {
            Self::Small(entries) => DistLinkEntries::Small(entries.iter()),
            Self::Indexed(entries) => DistLinkEntries::Indexed(entries.iter()),
        }
    }
}

enum DistLinkEntries<'a> {
    Small(std::slice::Iter<'a, (DreamPid, ErlPid)>),
    Indexed(indexmap::set::Iter<'a, (DreamPid, ErlPid)>),
}

impl<'a> Iterator for DistLinkEntries<'a> {
    type Item = &'a (DreamPid, ErlPid);

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Small(entries) => entries.next(),
            Self::Indexed(entries) => entries.next(),
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        match self {
            Self::Small(entries) => entries.size_hint(),
            Self::Indexed(entries) => entries.size_hint(),
        }
    }
}

impl ExactSizeIterator for DistLinkEntries<'_> {}

/// Borrowed exact-pair lookup for the indexed link-table representation.
///
/// Its hash stream matches the stored `(DreamPid, ErlPid)` tuple while equality
/// still checks both canonical identities.
struct LinkPairRef<'a> {
    local_pid: &'a DreamPid,
    remote_pid: &'a ErlPid,
}

impl Hash for LinkPairRef<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        (self.local_pid, self.remote_pid).hash(state);
    }
}

impl Equivalent<(DreamPid, ErlPid)> for LinkPairRef<'_> {
    fn equivalent(&self, key: &(DreamPid, ErlPid)) -> bool {
        self.local_pid == &key.0 && self.remote_pid == &key.1
    }
}

impl DistLinkTable {
    fn promote_if_populated(&mut self) {
        let promotion = match &mut self.links {
            IndexedDistLinks::Small(entries) if entries.len() >= DIST_LINK_PROMOTE_LEN => {
                let mut indexed = IndexSet::with_hasher(FxBuildHasher);
                if indexed.try_reserve(entries.len()).is_err() {
                    return;
                }
                Some((std::mem::take(entries), indexed))
            }
            IndexedDistLinks::Small(_) | IndexedDistLinks::Indexed(_) => None,
        };

        if let Some((entries, mut indexed)) = promotion {
            indexed.extend(entries);
            self.links = IndexedDistLinks::Indexed(indexed);
        }
    }

    fn demote_if_sparse(&mut self) {
        let demotion = match &mut self.links {
            IndexedDistLinks::Indexed(entries) if entries.len() <= DIST_LINK_DEMOTE_LEN => {
                let mut small = Vec::new();
                if small.try_reserve(entries.len()).is_err() {
                    return;
                }
                Some((std::mem::take(entries), small))
            }
            IndexedDistLinks::Small(_) | IndexedDistLinks::Indexed(_) => None,
        };

        if let Some((entries, mut small)) = demotion {
            small.extend(entries);
            self.links = IndexedDistLinks::Small(small);
        }
    }

    /// Construct an empty table.
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a link between a local and a remote process.
    ///
    /// Idempotent: a duplicate `(local, remote)` pair is not stored twice
    /// (OTP keeps a single link per process pair).
    pub fn insert(&mut self, local_pid: DreamPid, remote_pid: ErlPid) {
        let promote = match &mut self.links {
            IndexedDistLinks::Small(entries) => {
                if entries
                    .iter()
                    .any(|(local, remote)| local == &local_pid && remote == &remote_pid)
                {
                    return;
                }
                entries.push((local_pid, remote_pid));
                true
            }
            IndexedDistLinks::Indexed(entries) => {
                entries.insert((local_pid, remote_pid));
                false
            }
        };
        if promote {
            self.promote_if_populated();
        }
    }

    /// Reserve room for one link in the active representation.
    ///
    /// A duplicate needs no seat. Callers invoke this immediately before the
    /// irreversible publication which calls [`Self::insert_prepared`], while
    /// retaining the same exclusive connection borrow. Promotion after
    /// publication is best-effort; a failed reservation leaves the admitted
    /// link in its current representation.
    pub(crate) fn try_reserve_insert(
        &mut self,
        local_pid: &DreamPid,
        remote_pid: &ErlPid,
    ) -> Result<(), DistLinkReserveError> {
        if self.contains(local_pid, remote_pid) {
            return Ok(());
        }
        match &mut self.links {
            IndexedDistLinks::Small(entries) => entries
                .try_reserve(1)
                .map_err(DistLinkReserveError::Small)?,
            IndexedDistLinks::Indexed(entries) => entries
                .try_reserve(1)
                .map_err(DistLinkReserveError::Indexed)?,
        }
        Ok(())
    }

    /// Publish one link after [`Self::try_reserve_insert`] reserved its active
    /// representation.
    pub(crate) fn insert_prepared(&mut self, local_pid: DreamPid, remote_pid: ErlPid) {
        if self.contains(&local_pid, &remote_pid) {
            return;
        }
        let promote = match &mut self.links {
            IndexedDistLinks::Small(entries) => {
                debug_assert!(entries.len() < entries.capacity());
                entries.push((local_pid, remote_pid));
                true
            }
            IndexedDistLinks::Indexed(entries) => {
                debug_assert!(entries.len() < entries.capacity());
                entries.insert((local_pid, remote_pid));
                false
            }
        };
        if promote {
            self.promote_if_populated();
        }
    }

    /// Remove a link between a local and a remote process (e.g. on unlink).
    pub fn remove(&mut self, local_pid: &DreamPid, remote_pid: &ErlPid) {
        let removed = match &mut self.links {
            IndexedDistLinks::Small(entries) => entries
                .iter()
                .position(|(local, remote)| local == local_pid && remote == remote_pid)
                .map(|index| entries.remove(index))
                .is_some(),
            IndexedDistLinks::Indexed(entries) => entries.shift_remove(&LinkPairRef {
                local_pid,
                remote_pid,
            }),
        };
        if removed {
            self.demote_if_sparse();
        }
    }

    /// Remove every link entry for `local_pid` (used after the reverse
    /// `DOP_EXIT` flush when the local process has exited).
    pub fn remove_local(&mut self, local_pid: &DreamPid) {
        let old_len = self.links.len();
        match &mut self.links {
            IndexedDistLinks::Small(entries) => entries.retain(|(local, _)| local != local_pid),
            IndexedDistLinks::Indexed(entries) => entries.retain(|(local, _)| local != local_pid),
        }
        if self.links.len() != old_len {
            self.demote_if_sparse();
        }
    }

    /// Whether the table holds the given `(local, remote)` link.
    pub fn contains(&self, local_pid: &DreamPid, remote_pid: &ErlPid) -> bool {
        match &self.links {
            IndexedDistLinks::Small(entries) => entries
                .iter()
                .any(|(local, remote)| local == local_pid && remote == remote_pid),
            IndexedDistLinks::Indexed(entries) => entries.contains(&LinkPairRef {
                local_pid,
                remote_pid,
            }),
        }
    }

    /// The `DOP_EXIT` messages to send when `local_pid` exits with `reason`.
    ///
    /// One message per remote peer that linked to `local_pid`.  `DOP_EXIT`
    /// (not `DOP_EXIT2`) is link-propagated, matching OTP's reverse-exit on
    /// link death.  The caller (node coordinator) flushes these over the peer
    /// connection and then removes the entries.
    ///
    /// `exit_payload` is the peer's negotiated `DFLAG_EXIT_PAYLOAD`: when set,
    /// each message is the `DOP_PAYLOAD_EXIT` variant, otherwise the legacy
    /// `DOP_EXIT` (see the private `exit_signal` helper).
    ///
    /// `trace_token` is the dying process's active sequential-trace token, as
    /// the wire 5-tuple `{Flags, Label, Serial, Sender, LastCnt}`. When `Some`,
    /// each message becomes the token-carrying opcode -- `DOP_PAYLOAD_EXIT_TT`
    /// (25) or `DOP_EXIT_TT` (13). This is the *link-death* propagation, the
    /// one exit family OTP threads a token through: `erts_proc_exit_handle_link`
    /// (`erl_process.c:14068`) reaches `erts_dsig_send_exit_tt`
    /// (`dist.c:1715`) with `SEQ_TRACE_TOKEN(c_p)` for every `ERTS_LNK_TYPE_DIST_PROC`
    /// link (`erl_process.c:14030` and `erl_process.c:14131`), and that emitter
    /// selects the `_TT` opcode under `have_seqtrace(token)`. Monitor death and
    /// `exit/2` are deliberately tokenless -- see `monitors_to_notify` and
    /// `docs/process/upstream-footguns.md`.
    ///
    /// `reason` is borrowed: each message owns its own copy, so a by-value
    /// parameter would make the caller clone the whole exit-reason tree once
    /// more than the number of messages produced. `trace_token` is borrowed for
    /// the same reason.
    pub fn links_to_notify(
        &self,
        local_pid: &DreamPid,
        reason: &EtfTerm,
        exit_payload: bool,
        trace_token: Option<&EtfTerm>,
    ) -> Vec<DistMessage> {
        self.links_to_notify_iter(local_pid, reason, exit_payload, trace_token)
            .collect()
    }

    /// Build link-exit messages in table order without staging them in a Vec.
    pub(crate) fn links_to_notify_iter<'a>(
        &'a self,
        local_pid: &'a DreamPid,
        reason: &'a EtfTerm,
        exit_payload: bool,
        trace_token: Option<&'a EtfTerm>,
    ) -> impl Iterator<Item = DistMessage> + 'a {
        self.links
            .iter()
            .filter(move |(local, _)| local == local_pid)
            .map(move |(local, remote)| {
                exit_signal(
                    exit_payload,
                    local.to_erly(),
                    remote.clone(),
                    reason.clone(),
                    trace_token.cloned(),
                )
            })
    }

    /// Remove one exact link and build its link-exit control message.
    ///
    /// Used when an inbound `DOP_LINK` was admitted to a local process's
    /// signal queue but lost to an older exit. OTP removes that exact
    /// distribution link and replies with `noproc` before established links
    /// receive the process's actual exit reason.
    ///
    /// `exit_payload` selects the `DOP_PAYLOAD_EXIT` vs legacy `DOP_EXIT`
    /// variant from the peer's negotiated `DFLAG_EXIT_PAYLOAD` (see
    /// the private `exit_signal` helper).
    ///
    /// This reply is deliberately tokenless, unlike
    /// [`DistLinkTable::links_to_notify`]. DREAM parks the entry that reaches
    /// here only when the inbound `DOP_LINK`'s target pid is absent from the
    /// process table entirely (`router.rs`'s `DistEvent::Link` arm, the
    /// `get_mut` miss), which is OTP's `dist.c:2269` case: no `c_p` exists, so
    /// the handler reaches for `erts_dsig_send_exit` -- not
    /// `erts_dsig_send_exit_tt` -- and emits the plain opcode with reason
    /// `am_noproc`. The `noproc` is synthesised by the receiving node, not
    /// propagated from a traced process, so there is no token to ride it.
    pub fn take_exit(
        &mut self,
        local_pid: &DreamPid,
        remote_pid: &ErlPid,
        reason: EtfTerm,
        exit_payload: bool,
    ) -> Option<DistMessage> {
        let pair = match &mut self.links {
            IndexedDistLinks::Small(entries) => {
                let index = entries
                    .iter()
                    .position(|(local, remote)| local == local_pid && remote == remote_pid)?;
                entries.swap_remove(index)
            }
            IndexedDistLinks::Indexed(entries) => entries.swap_take(&LinkPairRef {
                local_pid,
                remote_pid,
            })?,
        };
        self.demote_if_sparse();
        let (local, remote) = pair;
        Some(exit_signal(
            exit_payload,
            local.to_erly(),
            remote,
            reason,
            None,
        ))
    }

    /// The local-side exit notifications to deliver when this connection drops.
    ///
    /// Links are symmetric: every `(local, remote)` pair recorded over this
    /// connection means the local process is linked to a now-unreachable remote
    /// process, so each local pid must receive a local exit with reason
    /// `noconnection`, whatever the connection-loss cause was. Yields
    /// `(local_pid, remote_pid)` pairs without allocating a snapshot; the node
    /// coordinator turns each into a `Signal::Exit { from: remote, reason }`
    /// for the local pid.
    #[doc(hidden)]
    pub fn links_on_nodedown_borrowed(
        &self,
    ) -> impl ExactSizeIterator<Item = (&DreamPid, &ErlPid)> {
        self.links.iter().map(|(local, remote)| (local, remote))
    }

    /// Number of recorded links (for tests and diagnostics).
    pub fn len(&self) -> usize {
        self.links.len()
    }

    /// Whether the table is empty.
    pub fn is_empty(&self) -> bool {
        self.links.is_empty()
    }
}

/// Distribution-level monitor table for one peer connection.
///
/// Stores `(ref, local_pid, remote_watcher_pid)` for every monitor a remote
/// process placed on a local process across this connection.  When the local
/// process exits, the node walks this table and sends each remote watcher a
/// `DOP_MONITOR_P_EXIT`. Local targets retain their VM provenance.
#[derive(Debug, Default)]
pub struct DistMonitorTable {
    monitors: Vec<RemoteMonitorEntry>,
    #[cfg(feature = "indexed-inbound-monitors")]
    first_by_ref: HashMap<ErlRef, InboundMonitorRefIndex>,
}

#[cfg(feature = "indexed-inbound-monitors")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct InboundMonitorRefIndex {
    first: usize,
    count: usize,
}

#[derive(Debug)]
struct RemoteMonitorEntry {
    ref_: ErlRef,
    /// The process selected when MONITOR_P arrived. Name monitors start
    /// unresolved and are bound by the scheduler after its authoritative name
    /// lookup.
    local_target: Option<DreamPid>,
    /// The exact pid-or-name value from the wire. A target exit must echo this
    /// value in MONITOR_P_EXIT.
    wire_target: MonitorTarget,
    remote_watcher: ErlPid,
}

impl DistMonitorTable {
    /// Construct an empty table.
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a monitor placed by `watcher_pid` on `local_pid` under `ref_`.
    pub fn insert(&mut self, ref_: ErlRef, local_pid: DreamPid, watcher_pid: ErlPid) {
        #[cfg(feature = "indexed-inbound-monitors")]
        let index = self.monitors.len();
        let wire_target = MonitorTarget::Pid(local_pid.to_erly());
        self.monitors.push(RemoteMonitorEntry {
            ref_,
            local_target: Some(local_pid),
            wire_target,
            remote_watcher: watcher_pid,
        });
        #[cfg(feature = "indexed-inbound-monitors")]
        Self::record_indexed_append(&mut self.first_by_ref, &self.monitors[index].ref_, index);
    }

    /// Reserve the storage needed to insert one monitor before publication.
    /// An already-recorded reference is idempotent and needs no additional
    /// seat. The return value records whether publication should append an
    /// entry, so the exclusive caller need not repeat this scan at its
    /// synchronous commit point.
    pub(crate) fn try_reserve_insert(
        &mut self,
        ref_: &ErlRef,
    ) -> Result<bool, std::collections::TryReserveError> {
        let should_insert = !self.contains(ref_);
        if should_insert {
            self.monitors.try_reserve(1)?;
            #[cfg(feature = "indexed-inbound-monitors")]
            self.first_by_ref.try_reserve(1)?;
        }
        Ok(should_insert)
    }

    /// Publish one monitor after [`Self::try_reserve_insert`] succeeded.
    /// `should_insert` is its result, retained across the synchronous
    /// reserve-to-publication interval under the connection's exclusive
    /// borrow.
    pub(crate) fn insert_prepared(
        &mut self,
        ref_: ErlRef,
        local_pid: DreamPid,
        watcher_pid: ErlPid,
        should_insert: bool,
    ) {
        if !should_insert {
            return;
        }
        debug_assert!(self.monitors.len() < self.monitors.capacity());
        #[cfg(feature = "indexed-inbound-monitors")]
        debug_assert!(self.first_by_ref.len() < self.first_by_ref.capacity());
        #[cfg(feature = "indexed-inbound-monitors")]
        let index = self.monitors.len();
        let wire_target = MonitorTarget::Pid(local_pid.to_erly());
        self.monitors.push(RemoteMonitorEntry {
            ref_,
            local_target: Some(local_pid),
            wire_target,
            remote_watcher: watcher_pid,
        });
        #[cfg(feature = "indexed-inbound-monitors")]
        Self::record_indexed_append(&mut self.first_by_ref, &self.monitors[index].ref_, index);
    }

    /// Reserve one registered-name monitor request without changing its order.
    pub(crate) fn try_reserve_named_insert(
        &mut self,
        _ref_: &ErlRef,
    ) -> Result<(), std::collections::TryReserveError> {
        self.monitors.try_reserve(1)?;
        #[cfg(feature = "indexed-inbound-monitors")]
        if !self.first_by_ref.contains_key(_ref_) {
            self.first_by_ref.try_reserve(1)?;
        }
        Ok(())
    }

    /// Commit one name monitor after reserving its reference seat.
    pub(crate) fn insert_named_prepared(
        &mut self,
        ref_: ErlRef,
        name: erly_symbols::Atom,
        watcher_pid: ErlPid,
    ) {
        debug_assert!(self.monitors.len() < self.monitors.capacity());
        #[cfg(feature = "indexed-inbound-monitors")]
        debug_assert!(
            self.first_by_ref.contains_key(&ref_)
                || self.first_by_ref.len() < self.first_by_ref.capacity()
        );
        #[cfg(feature = "indexed-inbound-monitors")]
        let index = self.monitors.len();
        self.monitors.push(RemoteMonitorEntry {
            ref_,
            local_target: None,
            wire_target: MonitorTarget::Name(name),
            remote_watcher: watcher_pid,
        });
        #[cfg(feature = "indexed-inbound-monitors")]
        Self::record_indexed_append(&mut self.first_by_ref, &self.monitors[index].ref_, index);
    }

    /// Record an inbound registered-name monitor before the scheduler resolves
    /// the name. The ref reserves the connection entry immediately, so a
    /// same-poll DEMONITOR_P can cancel it before name resolution completes.
    pub fn insert_named(&mut self, ref_: ErlRef, name: erly_symbols::Atom, watcher_pid: ErlPid) {
        #[cfg(feature = "indexed-inbound-monitors")]
        let index = self.monitors.len();
        self.monitors.push(RemoteMonitorEntry {
            ref_,
            local_target: None,
            wire_target: MonitorTarget::Name(name),
            remote_watcher: watcher_pid,
        });
        #[cfg(feature = "indexed-inbound-monitors")]
        Self::record_indexed_append(&mut self.first_by_ref, &self.monitors[index].ref_, index);
    }

    /// Bind an unresolved name monitor to the process selected when MONITOR_P
    /// was applied. Returns false when the ref was already demonitored.
    pub fn bind_named(&mut self, ref_: &ErlRef, local_pid: DreamPid) -> bool {
        #[cfg(feature = "indexed-inbound-monitors")]
        {
            let Some(index) = self.first_by_ref.get(ref_) else {
                return false;
            };
            let Some(entry) = self.monitors.get_mut(index.first) else {
                debug_assert!(false, "inbound monitor index points past the Vec");
                return false;
            };
            debug_assert_eq!(&entry.ref_, ref_);
            if !matches!(entry.wire_target, MonitorTarget::Name(_)) {
                return false;
            }
            entry.local_target = Some(local_pid);
            true
        }
        #[cfg(not(feature = "indexed-inbound-monitors"))]
        {
            let Some(entry) = self.monitors.iter_mut().find(|entry| &entry.ref_ == ref_) else {
                return false;
            };
            if !matches!(entry.wire_target, MonitorTarget::Name(_)) {
                return false;
            }
            entry.local_target = Some(local_pid);
            true
        }
    }

    /// Remove a monitor by reference (e.g. on `DEMONITOR_P`).
    pub fn remove(&mut self, ref_: &ErlRef) {
        self.monitors.retain(|entry| &entry.ref_ != ref_);
        #[cfg(feature = "indexed-inbound-monitors")]
        self.rebuild_reference_index();
    }

    /// Remove every monitor entry whose monitored process is `local_pid`
    /// (used after the reverse `DOP_MONITOR_P_EXIT` flush on local exit).
    pub fn remove_local(&mut self, local_pid: &DreamPid) {
        self.monitors.retain(|entry| {
            entry
                .local_target
                .as_ref()
                .is_none_or(|target| target != local_pid)
        });
        #[cfg(feature = "indexed-inbound-monitors")]
        self.rebuild_reference_index();
    }

    /// Whether the table holds a monitor under `ref_`.
    pub fn contains(&self, ref_: &ErlRef) -> bool {
        #[cfg(feature = "indexed-inbound-monitors")]
        {
            self.first_by_ref.contains_key(ref_)
        }
        #[cfg(not(feature = "indexed-inbound-monitors"))]
        {
            self.monitors.iter().any(|entry| &entry.ref_ == ref_)
        }
    }

    /// The `DOP_MONITOR_P_EXIT` messages to send when `local_pid` exits.
    ///
    /// One per remote watcher of `local_pid`.  The `from` is the monitored
    /// (local) process, `to` is the remote watcher.  The caller flushes these
    /// and removes the entries.
    ///
    /// `exit_payload` selects the `DOP_PAYLOAD_MONITOR_P_EXIT` vs legacy
    /// `DOP_MONITOR_P_EXIT` variant from the peer's negotiated
    /// `DFLAG_EXIT_PAYLOAD` (see the private `monitor_exit_signal` helper).
    ///
    /// `reason` is borrowed for the same reason as
    /// [`DistLinkTable::links_to_notify`].
    ///
    /// There is deliberately no `trace_token` parameter, and adding one would
    /// be wrong. Monitor death is the tokenless half of the exit family:
    /// `erts_dsig_send_m_exit` (`dist.c:1498`) takes no token argument, and no
    /// `_TT` variant exists for either monitor-exit opcode -- the wire form is
    /// `DOP_MONITOR_P_EXIT` (21) or `DOP_PAYLOAD_MONITOR_P_EXIT` (28) and
    /// nothing else. Only the link-death propagation
    /// ([`DistLinkTable::links_to_notify`]) carries the dying process's token.
    pub fn monitors_to_notify(
        &self,
        local_pid: &DreamPid,
        reason: &EtfTerm,
        exit_payload: bool,
    ) -> Vec<DistMessage> {
        self.monitors_to_notify_iter(local_pid, reason, exit_payload)
            .collect()
    }

    /// Build monitor-exit messages in table order without staging them in a Vec.
    pub(crate) fn monitors_to_notify_iter<'a>(
        &'a self,
        local_pid: &'a DreamPid,
        reason: &'a EtfTerm,
        exit_payload: bool,
    ) -> impl Iterator<Item = DistMessage> + 'a {
        self.monitors
            .iter()
            .filter(move |entry| {
                entry
                    .local_target
                    .as_ref()
                    .is_some_and(|target| target == local_pid)
            })
            .map(move |entry| {
                monitor_exit_signal(
                    exit_payload,
                    entry.wire_target.clone(),
                    entry.remote_watcher.clone(),
                    entry.ref_.clone(),
                    reason.clone(),
                )
            })
    }

    /// Remove one exact inbound monitor and build its terminal control message.
    ///
    /// The connection record retains the original pid-or-name target, so a
    /// queued registered-name monitor can echo that name in
    /// `DOP_MONITOR_P_EXIT` even though the process signal carries only the
    /// reference and watcher pid.
    ///
    /// `exit_payload` selects the `DOP_PAYLOAD_MONITOR_P_EXIT` vs legacy
    /// `DOP_MONITOR_P_EXIT` variant from the peer's negotiated
    /// `DFLAG_EXIT_PAYLOAD` (see the private `monitor_exit_signal` helper).
    pub fn take_down(
        &mut self,
        ref_: &ErlRef,
        reason: EtfTerm,
        exit_payload: bool,
    ) -> Option<DistMessage> {
        #[cfg(feature = "indexed-inbound-monitors")]
        let (index, count) = self
            .first_by_ref
            .get(ref_)
            .map(|entry| (entry.first, entry.count))?;
        #[cfg(not(feature = "indexed-inbound-monitors"))]
        let index = self.monitors.iter().position(|entry| &entry.ref_ == ref_)?;
        let entry = self.monitors.swap_remove(index);
        #[cfg(feature = "indexed-inbound-monitors")]
        self.update_index_after_swap_remove(ref_, index, count);
        Some(monitor_exit_signal(
            exit_payload,
            entry.wire_target,
            entry.remote_watcher,
            entry.ref_,
            reason,
        ))
    }

    #[cfg(feature = "indexed-inbound-monitors")]
    fn record_indexed_append(
        first_by_ref: &mut HashMap<ErlRef, InboundMonitorRefIndex>,
        ref_: &ErlRef,
        index: usize,
    ) {
        if let Some(entry) = first_by_ref.get_mut(ref_) {
            entry.count += 1;
            debug_assert!(entry.first <= index);
        } else {
            first_by_ref.insert(
                ref_.clone(),
                InboundMonitorRefIndex {
                    first: index,
                    count: 1,
                },
            );
        }
    }

    #[cfg(feature = "indexed-inbound-monitors")]
    fn rebuild_reference_index(&mut self) {
        self.first_by_ref.clear();
        for (index, monitor) in self.monitors.iter().enumerate() {
            Self::record_indexed_append(&mut self.first_by_ref, &monitor.ref_, index);
        }
        #[cfg(debug_assertions)]
        self.debug_assert_reference_index_matches_rows();
    }

    #[cfg(feature = "indexed-inbound-monitors")]
    fn update_index_after_swap_remove(
        &mut self,
        removed_ref: &ErlRef,
        index: usize,
        old_count: usize,
    ) {
        let new_len = self.monitors.len();
        let moved_ref_is_removed = index < new_len && &self.monitors[index].ref_ == removed_ref;
        if old_count == 1 {
            let removed = self.first_by_ref.remove(removed_ref);
            debug_assert!(removed.is_some());
        } else {
            let first = if moved_ref_is_removed {
                index
            } else {
                self.monitors
                    .iter()
                    .position(|entry| &entry.ref_ == removed_ref)
                    .expect("remaining duplicate monitor exists after first removal")
            };
            let entry = self
                .first_by_ref
                .get_mut(removed_ref)
                .expect("duplicate monitor index remains present");
            entry.first = first;
            entry.count = old_count - 1;
            #[cfg(debug_assertions)]
            self.debug_assert_ref_index_matches_rows(removed_ref);
        }

        if index < new_len {
            let moved_ref = &self.monitors[index].ref_;
            if moved_ref != removed_ref {
                let moved = self
                    .first_by_ref
                    .get_mut(moved_ref)
                    .expect("the moved monitor ref remains indexed");
                if moved.first > index {
                    moved.first = index;
                }
                #[cfg(debug_assertions)]
                self.debug_assert_ref_index_matches_rows(moved_ref);
            }
        }
        #[cfg(debug_assertions)]
        self.debug_assert_ref_index_matches_rows(removed_ref);
    }

    #[cfg(all(feature = "indexed-inbound-monitors", debug_assertions))]
    fn debug_assert_ref_index_matches_rows(&self, ref_: &ErlRef) {
        let first = self.monitors.iter().position(|entry| &entry.ref_ == ref_);
        let count = self
            .monitors
            .iter()
            .filter(|entry| &entry.ref_ == ref_)
            .count();
        match (self.first_by_ref.get(ref_), first) {
            (Some(index), Some(first)) => {
                debug_assert_eq!(index.first, first);
                debug_assert_eq!(index.count, count);
            }
            (None, None) => {}
            (index, first) => debug_assert!(
                false,
                "inbound monitor index disagrees with rows: {index:?}, {first:?}"
            ),
        }
    }

    #[cfg(all(feature = "indexed-inbound-monitors", debug_assertions))]
    fn debug_assert_reference_index_matches_rows(&self) {
        let mut actual = HashMap::with_capacity(self.first_by_ref.len());
        for (index, monitor) in self.monitors.iter().enumerate() {
            Self::record_indexed_append(&mut actual, &monitor.ref_, index);
        }
        debug_assert_eq!(self.first_by_ref, actual);
    }

    /// Borrow each original inbound monitor's wire target and optional bound pid.
    ///
    /// Unresolved names remain cleanup subjects. Binding a name does not change
    /// its wire target or add a second cleanup relationship.
    #[doc(hidden)]
    pub fn cleanup_targets_on_nodedown_borrowed(
        &self,
    ) -> impl Iterator<Item = (&MonitorTarget, Option<&DreamPid>, &ErlRef)> {
        self.monitors
            .iter()
            .map(|entry| (&entry.wire_target, entry.local_target.as_ref(), &entry.ref_))
    }

    /// Number of recorded monitors (for tests and diagnostics).
    pub fn len(&self) -> usize {
        self.monitors.len()
    }

    /// Whether the table is empty.
    pub fn is_empty(&self) -> bool {
        self.monitors.is_empty()
    }
}

/// Distribution-level *outbound* monitor table for one peer connection.
///
/// The directional mirror of [`DistMonitorTable`]: that table records monitors
/// a *remote* watcher placed on a *local* process (driving the reverse
/// `DOP_MONITOR_P_EXIT` on local exit); this one records monitors a *local*
/// watcher placed on a *remote* process across this connection.
///
/// # Why a second table
///
/// On peer disconnect (nodedown) the two directions need opposite treatment:
///
/// - A remote watcher of a local process (in [`DistMonitorTable`]) gets
///   nothing: it lives on the dead peer, so there is no one to notify.
/// - A local watcher of a remote process (this table) must receive a local
///   `DOWN` with reason `noconnection`, because its monitored target just
///   became unreachable. OTP's `erts_do_net_exits` walks the node's monitor
///   set and synthesises exactly this DOWN for each local origin monitor.
///
/// Conflating the two into one table would lose the direction the nodedown
/// fan-out keys on, so DREAM keeps them separate.
#[derive(Debug, Default)]
pub struct DistLocalMonitorTable {
    monitors: LocalMonitorStorage,
}

const LOCAL_MONITOR_PROMOTE_LEN: usize = 32;
const LOCAL_MONITOR_DEMOTE_LEN: usize = 2;

#[derive(Debug)]
enum LocalMonitorStorage {
    Small(Vec<LocalMonitorEntry>),
    Indexed(IndexMap<DreamRef, LocalMonitorEntry>),
}

impl Default for LocalMonitorStorage {
    fn default() -> Self {
        Self::Small(Vec::new())
    }
}

impl LocalMonitorStorage {
    fn len(&self) -> usize {
        match self {
            Self::Small(entries) => entries.len(),
            Self::Indexed(entries) => entries.len(),
        }
    }

    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// The local completion owner recorded by one distribution connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DistLocalMonitorRecipient {
    /// An ordinary BEAM process receives the `DOWN` signal.
    Process(DreamPid),
    /// An off-VM channel alias receives completion under the monitor ref.
    ///
    /// The synthetic pid remains the wire watcher for `MONITOR_P` and
    /// `DEMONITOR_P`; it is not expected to have a local process-table slot.
    ChannelAlias {
        /// Synthetic pid placed in distribution monitor control messages.
        wire_watcher: DreamPid,
    },
}

impl DistLocalMonitorRecipient {
    /// The pid placed in distribution monitor control messages.
    pub fn wire_watcher(&self) -> ErlPid {
        match self {
            Self::Process(watcher) => watcher.to_erly(),
            Self::ChannelAlias { wire_watcher } => wire_watcher.to_erly(),
        }
    }
}

/// One local-origin monitor owned by a particular peer connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DistLocalMonitorEntry {
    /// Monitor reference echoed by `MONITOR_P_EXIT` and `DEMONITOR_P`.
    pub ref_: DreamRef,
    /// Local recipient selected when the monitor was established.
    pub recipient: DistLocalMonitorRecipient,
    /// The exact pid-or-name target used by MONITOR_P and DEMONITOR_P.
    pub wire_target: MonitorTarget,
}

type LocalMonitorEntry = DistLocalMonitorEntry;

enum LocalMonitorEntries<'a> {
    Small(std::slice::Iter<'a, LocalMonitorEntry>),
    Indexed(indexmap::map::Values<'a, DreamRef, LocalMonitorEntry>),
}

impl<'a> Iterator for LocalMonitorEntries<'a> {
    type Item = &'a LocalMonitorEntry;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Small(entries) => entries.next(),
            Self::Indexed(entries) => entries.next(),
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        match self {
            Self::Small(entries) => entries.size_hint(),
            Self::Indexed(entries) => entries.size_hint(),
        }
    }
}

impl ExactSizeIterator for LocalMonitorEntries<'_> {}

impl DistLocalMonitorTable {
    /// Construct an empty table.
    pub fn new() -> Self {
        Self::default()
    }

    /// Record that local `watcher_pid` monitors remote `target_pid` under `ref_`.
    pub fn insert(&mut self, ref_: DreamRef, watcher_pid: DreamPid, target_pid: DreamPid) {
        self.insert_target(ref_, watcher_pid, MonitorTarget::Pid(target_pid.to_erly()));
    }

    /// Record a process-owned monitor with its exact pid-or-name wire target.
    pub fn insert_target(
        &mut self,
        ref_: DreamRef,
        watcher_pid: DreamPid,
        wire_target: MonitorTarget,
    ) {
        self.insert_entry(LocalMonitorEntry {
            ref_,
            recipient: DistLocalMonitorRecipient::Process(watcher_pid),
            wire_target,
        });
    }

    /// Record a remote registered-name monitor without losing its wire target.
    pub fn insert_named(
        &mut self,
        ref_: DreamRef,
        watcher_pid: DreamPid,
        watched_name: erly_symbols::Atom,
    ) {
        self.insert_entry(LocalMonitorEntry {
            ref_,
            recipient: DistLocalMonitorRecipient::Process(watcher_pid),
            wire_target: MonitorTarget::Name(watched_name),
        });
    }

    /// Record a remote-pid monitor whose local completion is a channel alias.
    pub fn insert_channel(&mut self, ref_: DreamRef, wire_watcher: DreamPid, target: DreamPid) {
        self.insert_channel_target(ref_, wire_watcher, MonitorTarget::Pid(target.to_erly()));
    }

    /// Record a channel-owned monitor with its exact pid-or-name wire target.
    pub fn insert_channel_target(
        &mut self,
        ref_: DreamRef,
        wire_watcher: DreamPid,
        wire_target: MonitorTarget,
    ) {
        self.insert_entry(LocalMonitorEntry {
            ref_,
            recipient: DistLocalMonitorRecipient::ChannelAlias { wire_watcher },
            wire_target,
        });
    }

    /// Record a remote-name monitor whose local completion is a channel alias.
    pub fn insert_channel_named(
        &mut self,
        ref_: DreamRef,
        wire_watcher: DreamPid,
        watched_name: erly_symbols::Atom,
    ) {
        self.insert_entry(LocalMonitorEntry {
            ref_,
            recipient: DistLocalMonitorRecipient::ChannelAlias { wire_watcher },
            wire_target: MonitorTarget::Name(watched_name),
        });
    }

    fn insert_entry(&mut self, entry: LocalMonitorEntry) {
        let promote = match &mut self.monitors {
            LocalMonitorStorage::Small(entries) => {
                entries.retain(|existing| existing.ref_ != entry.ref_);
                entries.push(entry);
                entries.len() >= LOCAL_MONITOR_PROMOTE_LEN
            }
            LocalMonitorStorage::Indexed(entries) => {
                // Vec replacement removes the old entry and appends the new
                // one. Shift removal preserves that observable order.
                entries.shift_remove(&entry.ref_);
                entries.insert(entry.ref_.clone(), entry);
                false
            }
        };
        if promote {
            self.promote_if_populated();
        }
    }

    fn promote_if_populated(&mut self) {
        let promotion = match &mut self.monitors {
            LocalMonitorStorage::Small(entries) if entries.len() >= LOCAL_MONITOR_PROMOTE_LEN => {
                let mut indexed = IndexMap::new();
                // Promotion is an optimization. If its reservation fails, the
                // already-updated Vec remains the complete authoritative table.
                if indexed.try_reserve(entries.len()).is_err() {
                    return;
                }
                Some((std::mem::take(entries), indexed))
            }
            LocalMonitorStorage::Small(_) | LocalMonitorStorage::Indexed(_) => None,
        };

        if let Some((entries, mut indexed)) = promotion {
            for entry in entries {
                indexed.insert(entry.ref_.clone(), entry);
            }
            self.monitors = LocalMonitorStorage::Indexed(indexed);
        }
    }

    fn demote_if_sparse(&mut self) {
        let demotion = match &mut self.monitors {
            LocalMonitorStorage::Indexed(entries) if entries.len() <= LOCAL_MONITOR_DEMOTE_LEN => {
                let mut small = Vec::new();
                // Demotion is also an optimization. Keep the indexed table if
                // the smaller representation cannot reserve its live entries.
                if small.try_reserve(entries.len()).is_err() {
                    return;
                }
                Some((std::mem::take(entries), small))
            }
            LocalMonitorStorage::Small(_) | LocalMonitorStorage::Indexed(_) => None,
        };

        if let Some((entries, mut small)) = demotion {
            // Move values in order. Their duplicate map keys are released in
            // this caller's context, which may include an inbox commit lock.
            for (_, entry) in entries {
                small.push(entry);
            }
            self.monitors = LocalMonitorStorage::Small(small);
        }
    }

    /// Remove a monitor by reference (e.g. on local `demonitor/1`).
    pub fn remove(&mut self, ref_: &DreamRef) {
        let _ = self.remove_entry(ref_);
    }

    /// Retire and return the exact connection-owned monitor under `ref_`.
    ///
    /// Inbound `MONITOR_P_EXIT` uses the returned recipient to distinguish a
    /// process `DOWN` from an off-VM channel completion.
    pub fn remove_entry(&mut self, ref_: &DreamRef) -> Option<DistLocalMonitorEntry> {
        let removed = match &mut self.monitors {
            LocalMonitorStorage::Small(entries) => {
                let index = entries.iter().position(|entry| &entry.ref_ == ref_)?;
                Some(entries.remove(index))
            }
            LocalMonitorStorage::Indexed(entries) => {
                entries.shift_remove_entry(ref_).map(|(_, entry)| entry)
            }
        };
        self.demote_if_sparse();
        removed
    }

    /// Borrow the exact connection-owned monitor under `ref_`.
    pub fn entry(&self, ref_: &DreamRef) -> Option<&DistLocalMonitorEntry> {
        match &self.monitors {
            LocalMonitorStorage::Small(entries) => entries.iter().find(|entry| &entry.ref_ == ref_),
            LocalMonitorStorage::Indexed(entries) => entries.get(ref_),
        }
    }

    /// Retire a channel-owned monitor, leaving process monitors untouched.
    pub fn remove_channel_entry(&mut self, ref_: &DreamRef) -> Option<DistLocalMonitorEntry> {
        let removed = match &mut self.monitors {
            LocalMonitorStorage::Small(entries) => {
                let index = entries.iter().position(|entry| {
                    &entry.ref_ == ref_
                        && matches!(
                            entry.recipient,
                            DistLocalMonitorRecipient::ChannelAlias { .. }
                        )
                })?;
                Some(entries.remove(index))
            }
            LocalMonitorStorage::Indexed(entries) => {
                let is_channel = matches!(
                    entries.get(ref_).map(|entry| &entry.recipient),
                    Some(DistLocalMonitorRecipient::ChannelAlias { .. })
                );
                if !is_channel {
                    return None;
                }
                entries.shift_remove_entry(ref_).map(|(_, entry)| entry)
            }
        };
        self.demote_if_sparse();
        removed
    }

    /// Whether the table holds a monitor under `ref_`.
    pub fn contains(&self, ref_: &DreamRef) -> bool {
        match &self.monitors {
            LocalMonitorStorage::Small(entries) => entries.iter().any(|entry| &entry.ref_ == ref_),
            LocalMonitorStorage::Indexed(entries) => entries.contains_key(ref_),
        }
    }

    /// The local `DOWN` notifications to deliver when this connection drops:
    /// every connection-owned monitor, without an intermediate vector.
    ///
    /// Each entry retains whether the local recipient is a process or a channel
    /// alias, so a channel monitor is never projected to its synthetic wire pid
    /// as a process signal. The node coordinator routes channel refs through the
    /// dist-inbox recipient registry.
    #[doc(hidden)]
    pub fn entries_on_nodedown_borrowed(
        &self,
    ) -> impl ExactSizeIterator<Item = DistLocalMonitorEntry> + '_ {
        let entries = match &self.monitors {
            LocalMonitorStorage::Small(entries) => LocalMonitorEntries::Small(entries.iter()),
            LocalMonitorStorage::Indexed(entries) => LocalMonitorEntries::Indexed(entries.values()),
        };
        entries.cloned()
    }

    /// Drain all entries where the watcher is `watcher_pid`.
    ///
    /// Returns the drained `(ref, wire_target)` pairs. Used when the local
    /// watcher exits: DREAM must send `DOP_DEMONITOR_P` to the remote peer for
    /// each outstanding monitor, so the peer can clean up the monitored process's
    /// `monitors_in` entry rather than holding a stale monitor forever.
    pub fn drain_by_watcher(&mut self, watcher_pid: &DreamPid) -> Vec<(DreamRef, MonitorTarget)> {
        let mut drained = Vec::new();
        match &mut self.monitors {
            LocalMonitorStorage::Small(entries) => entries.retain(|entry| {
                let matches_process = matches!(
                    &entry.recipient,
                    DistLocalMonitorRecipient::Process(watcher) if watcher == watcher_pid
                );
                if matches_process {
                    drained.push((entry.ref_.clone(), entry.wire_target.clone()));
                    false
                } else {
                    true
                }
            }),
            LocalMonitorStorage::Indexed(entries) => entries.retain(|_, entry| {
                let matches_process = matches!(
                    &entry.recipient,
                    DistLocalMonitorRecipient::Process(watcher) if watcher == watcher_pid
                );
                if matches_process {
                    drained.push((entry.ref_.clone(), entry.wire_target.clone()));
                    false
                } else {
                    true
                }
            }),
        }
        self.demote_if_sparse();
        drained
    }

    /// Number of recorded local-origin monitors (for tests and diagnostics).
    pub fn len(&self) -> usize {
        self.monitors.len()
    }

    /// Whether the table is empty.
    pub fn is_empty(&self) -> bool {
        self.monitors.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::{NodeIdentityReservation, VmIdentityDomain};
    use erly_symbols::Atom as ErlAtom;

    fn pid(node: &str, num: u32) -> ErlPid {
        ErlPid::new(node.parse::<ErlAtom>().unwrap(), num, 0, 0)
    }

    fn mref(n: u32) -> ErlRef {
        ErlRef::new("nonode@nohost".parse::<ErlAtom>().unwrap(), 0, &[n]).unwrap()
    }

    fn external_pid(node: &str, num: u32) -> DreamPid {
        DreamPid::external(pid(node, num))
    }

    /// A sequential-trace token in the canonical wire shape
    /// `{Flags, Label, Serial, Sender, LastCnt}` (`SEQ_TRACE_T_*`), as
    /// `SeqTraceToken::to_token_tuple` renders it: `SEQ_TRACE_SEND` set,
    /// label 7, serial 3 with lastcnt 2, sender = the dying process.
    fn trace_token() -> EtfTerm {
        EtfTerm::Tuple(vec![
            EtfTerm::SmallInteger(0x01),
            EtfTerm::SmallInteger(7),
            EtfTerm::SmallInteger(3),
            EtfTerm::Pid(pid("dream@host", 11)),
            EtfTerm::SmallInteger(2),
        ])
    }

    fn local_ref(domain: &VmIdentityDomain, n: u32) -> DreamRef {
        domain.mint_ref([n, 0, 0]).expect("valid local test ref")
    }

    fn local_pid(domain: &VmIdentityDomain, num: u32) -> DreamPid {
        domain.mint_pid(num, 0).expect("valid local test pid")
    }

    fn distributed_domain(node: &str, creation: u32) -> VmIdentityDomain {
        let domain = VmIdentityDomain::new();
        let owner = domain
            .begin_distribution_incarnation()
            .expect("fresh test domain");
        let mut reservation = NodeIdentityReservation::exact(
            erly_symbols::NodeName::parse(node).expect("valid test node"),
            creation,
        )
        .expect("unique test identity");
        domain
            .activate_distribution(&owner, &mut reservation)
            .expect("activate test identity");
        domain
    }

    #[test]
    fn link_table_insert_is_idempotent() {
        let mut t = DistLinkTable::new();
        let domain = VmIdentityDomain::new();
        let local = local_pid(&domain, 1);
        let remote = pid("otp@host", 2);
        t.insert(local.clone(), remote.clone());
        t.insert(local.clone(), remote.clone());
        assert_eq!(t.len(), 1);
        assert!(t.contains(&local, &remote));
    }

    #[test]
    fn selected_spawn_relationship_inserts_use_reserved_seats() {
        let domain = VmIdentityDomain::new();
        let child = local_pid(&domain, 1);
        let requester = pid("otp@host", 2);
        let request_ref = mref(7);

        let mut links = DistLinkTable::new();
        links
            .try_reserve_insert(&child, &requester)
            .expect("one link seat is admitted");
        links.insert_prepared(child.clone(), requester.clone());
        links
            .try_reserve_insert(&child, &requester)
            .expect("an existing link needs no new seat");
        links.insert_prepared(child.clone(), requester.clone());
        assert_eq!(links.len(), 1, "the prepared link commit is idempotent");

        let mut monitors = DistMonitorTable::new();
        let should_insert = monitors
            .try_reserve_insert(&request_ref)
            .expect("one monitor seat is admitted");
        assert!(should_insert);
        assert_eq!(monitors.len(), 0, "reservation does not publish a row");
        assert!(!monitors.contains(&request_ref));
        monitors.insert_prepared(
            request_ref.clone(),
            child.clone(),
            requester.clone(),
            should_insert,
        );
        let should_insert = monitors
            .try_reserve_insert(&request_ref)
            .expect("an existing monitor needs no new seat");
        monitors.insert_prepared(request_ref.clone(), child, requester, should_insert);
        assert_eq!(
            monitors.len(),
            1,
            "the prepared monitor commit is idempotent"
        );
    }

    #[test]
    fn link_table_matches_internal_pid_through_its_wire_alias() {
        let mut table = DistLinkTable::new();
        let domain = distributed_domain("dream-link-alias@host", 41);
        let internal = domain.mint_pid(7, 3).expect("valid local pid");
        let wire = ErlPid::new("dream-link-alias@host".parse().unwrap(), 7, 3, 41);
        let wire_local = domain
            .classify_pid(wire, None)
            .expect("exact-current wire alias is local");
        let remote = pid("otp@host", 2);
        table.insert(internal.clone(), remote.clone());

        let reason = EtfTerm::Atom(ErlAtom::from_utf8(b"normal").unwrap());
        assert_eq!(
            table
                .links_to_notify(&wire_local, &reason, false, None)
                .len(),
            1
        );
        let recycled = domain
            .classify_pid(
                ErlPid::new("dream-link-alias@host".parse().unwrap(), 7, 4, 41),
                None,
            )
            .expect("exact-current recycled pid retains local provenance");
        assert!(
            table
                .links_to_notify(&recycled, &reason, false, None)
                .is_empty(),
            "a recycled pid with a new serial is a different process"
        );
        assert!(table.contains(&wire_local, &remote));

        table.remove_local(&wire_local);
        assert!(table.is_empty());
    }

    fn link_pairs(table: &DistLinkTable) -> Vec<(DreamPid, ErlPid)> {
        table
            .links_on_nodedown_borrowed()
            .map(|(local, remote)| (local.clone(), remote.clone()))
            .collect()
    }

    #[test]
    fn link_table_remove() {
        let mut t = DistLinkTable::new();
        let domain = VmIdentityDomain::new();
        let local = local_pid(&domain, 1);
        let remote = pid("otp@host", 2);
        t.insert(local.clone(), remote.clone());
        t.remove(&local, &remote);
        assert!(t.is_empty());
    }

    #[test]
    fn link_table_remove_local_drops_all_entries_for_pid() {
        let mut t = DistLinkTable::new();
        let domain = VmIdentityDomain::new();
        let local = local_pid(&domain, 1);
        let r1 = pid("otp1@host", 2);
        let r2 = pid("otp2@host", 3);
        let other = local_pid(&domain, 9);
        t.insert(local.clone(), r1.clone());
        t.insert(local.clone(), r2);
        t.insert(other.clone(), r1.clone());

        t.remove_local(&local);

        assert_eq!(t.len(), 1, "only the unrelated local pid's link remains");
        assert!(t.contains(&other, &r1));
        assert!(!t.contains(&local, &r1));
    }

    #[test]
    fn link_table_preserves_stable_and_swap_removal_order() {
        let domain = VmIdentityDomain::new();
        let local_a = local_pid(&domain, 1);
        let local_b = local_pid(&domain, 2);
        let r1 = pid("peer@host", 1);
        let r2 = pid("peer@host", 2);
        let r3 = pid("peer@host", 3);
        let r4 = pid("peer@host", 4);
        let r5 = pid("peer@host", 5);

        let mut stable = DistLinkTable::new();
        for (local, remote) in [
            (&local_a, &r1),
            (&local_b, &r2),
            (&local_a, &r3),
            (&local_a, &r4),
            (&local_b, &r5),
        ] {
            stable.insert(local.clone(), remote.clone());
        }
        stable.remove(&local_a, &r3);
        assert_eq!(
            link_pairs(&stable),
            vec![
                (local_a.clone(), r1.clone()),
                (local_b.clone(), r2.clone()),
                (local_a.clone(), r4.clone()),
                (local_b.clone(), r5.clone()),
            ],
            "unlink preserves the relative order of remaining pairs"
        );
        stable.remove_local(&local_a);
        assert_eq!(
            link_pairs(&stable),
            vec![(local_b.clone(), r2.clone()), (local_b.clone(), r5.clone())],
            "local process retirement also preserves peer order"
        );

        let mut swap = DistLinkTable::new();
        for (local, remote) in [
            (&local_a, &r1),
            (&local_b, &r2),
            (&local_a, &r3),
            (&local_a, &r4),
            (&local_b, &r5),
        ] {
            swap.insert(local.clone(), remote.clone());
        }
        let reason = EtfTerm::Atom(ErlAtom::from_utf8(b"noproc").unwrap());
        assert!(matches!(
            swap.take_exit(&local_a, &r3, reason, false),
            Some(DistMessage::Exit { from, to, .. })
                if from == local_a.to_erly() && to == r3
        ));
        assert_eq!(
            link_pairs(&swap),
            vec![
                (local_a.clone(), r1.clone()),
                (local_b.clone(), r2),
                (local_b, r5),
                (local_a, r4),
            ],
            "take_exit swaps the last pair into the removed position"
        );
    }

    #[test]
    fn indexed_link_hysteresis_preserves_exact_order_and_exit_laws() {
        let domain = VmIdentityDomain::new();
        let pairs = (0..34)
            .map(|index| (local_pid(&domain, index + 1), pid("peer@host", index + 100)))
            .collect::<Vec<_>>();
        let mut table = DistLinkTable::new();

        for (local, remote) in &pairs[..31] {
            table.insert(local.clone(), remote.clone());
        }
        assert!(matches!(&table.links, IndexedDistLinks::Small(_)));
        assert_eq!(link_pairs(&table), pairs[..31].to_vec());

        table
            .try_reserve_insert(&pairs[31].0, &pairs[31].1)
            .expect("the 32nd pair has a reserved seat");
        table.insert_prepared(pairs[31].0.clone(), pairs[31].1.clone());
        assert!(matches!(&table.links, IndexedDistLinks::Indexed(_)));
        table.insert(pairs[32].0.clone(), pairs[32].1.clone());
        assert!(matches!(&table.links, IndexedDistLinks::Indexed(_)));

        let mut expected = pairs[..33].to_vec();
        let middle = expected.len() / 2;
        let removed = expected.remove(middle);
        table.remove(&removed.0, &removed.1);
        assert_eq!(link_pairs(&table), expected);
        assert!(matches!(&table.links, IndexedDistLinks::Indexed(_)));

        let first = expected.remove(0);
        table.remove(&first.0, &first.1);
        assert_eq!(expected.len(), 31);
        assert_eq!(link_pairs(&table), expected);
        assert!(
            matches!(&table.links, IndexedDistLinks::Indexed(_)),
            "31 entries retain the indexed representation"
        );

        while expected.len() > DIST_LINK_DEMOTE_LEN + 1 {
            let middle = expected.len() / 2;
            let removed = expected.remove(middle);
            table.remove(&removed.0, &removed.1);
            assert_eq!(link_pairs(&table), expected);
        }

        assert_eq!(expected.len(), 3);
        assert!(matches!(&table.links, IndexedDistLinks::Indexed(_)));
        let selected_index = 0;
        let selected = expected[selected_index].clone();
        let last = expected.pop().expect("three entries remain");
        if selected_index < expected.len() {
            expected[selected_index] = last;
        }
        let reason = EtfTerm::Atom(ErlAtom::from_utf8(b"noproc").unwrap());
        assert!(matches!(
            table.take_exit(&selected.0, &selected.1, reason, false),
            Some(DistMessage::Exit { from, to, .. })
                if from == selected.0.to_erly() && to == selected.1
        ));
        assert_eq!(expected.len(), DIST_LINK_DEMOTE_LEN);
        assert_eq!(
            link_pairs(&table),
            expected,
            "indexed exit preserves swap order"
        );
        assert!(matches!(&table.links, IndexedDistLinks::Small(_)));

        for (local, _) in expected {
            table.remove_local(&local);
        }
        assert!(table.is_empty());
        assert!(matches!(&table.links, IndexedDistLinks::Small(_)));
    }

    #[test]
    fn indexed_link_local_drain_demotes_and_reuses_small_storage() {
        let domain = VmIdentityDomain::new();
        let owner = local_pid(&domain, 1);
        let pairs = (0..32)
            .map(|index| (owner.clone(), pid("peer@host", index + 100)))
            .collect::<Vec<_>>();
        let mut table = DistLinkTable::new();
        for (local, remote) in &pairs {
            table.insert(local.clone(), remote.clone());
        }
        assert!(matches!(&table.links, IndexedDistLinks::Indexed(_)));

        table.remove_local(&owner);

        assert!(table.is_empty());
        assert!(matches!(&table.links, IndexedDistLinks::Small(_)));
        let replacement = (local_pid(&domain, 2), pid("peer@host", 999));
        table.insert(replacement.0.clone(), replacement.1.clone());
        assert_eq!(link_pairs(&table), vec![replacement]);
        assert!(matches!(&table.links, IndexedDistLinks::Small(_)));
    }

    #[test]
    fn monitor_table_remove_local_drops_all_entries_for_pid() {
        let mut t = DistMonitorTable::new();
        let domain = VmIdentityDomain::new();
        let local = local_pid(&domain, 1);
        let w1 = pid("otp1@host", 2);
        let w2 = pid("otp2@host", 3);
        let other = local_pid(&domain, 9);
        t.insert(mref(1), local.clone(), w1);
        t.insert(mref(2), local.clone(), w2);
        let keep = mref(3);
        t.insert(keep.clone(), other, pid("otp3@host", 4));

        t.remove_local(&local);

        assert_eq!(t.len(), 1, "only the unrelated local pid's monitor remains");
        assert!(t.contains(&keep));
    }

    #[test]
    fn link_table_notify_emits_dop_exit_per_peer() {
        let mut t = DistLinkTable::new();
        let domain = VmIdentityDomain::new();
        let local = local_pid(&domain, 1);
        let r1 = pid("otp1@host", 2);
        let r2 = pid("otp2@host", 3);
        let other = local_pid(&domain, 9);
        t.insert(local.clone(), r1.clone());
        t.insert(local.clone(), r2.clone());
        t.insert(other, r1.clone()); // unrelated local pid

        let reason = EtfTerm::Atom(ErlAtom::from_utf8(b"shutdown").unwrap());
        let msgs = t.links_to_notify(&local, &reason, false, None);
        assert_eq!(msgs.len(), 2, "one DOP_EXIT per remote peer of `local`");
        for m in &msgs {
            match m {
                DistMessage::Exit { from, to, .. } => {
                    assert_eq!(from, &local.to_erly());
                    assert!(to == &r1 || to == &r2);
                }
                other => panic!("expected DOP_EXIT; got {other:?}"),
            }
        }
    }

    #[test]
    fn monitor_table_notify_emits_monitor_p_exit_per_watcher() {
        let mut t = DistMonitorTable::new();
        let domain = VmIdentityDomain::new();
        let local = local_pid(&domain, 1);
        let watcher = pid("otp@host", 2);
        let ref_ = mref(7);
        t.insert(ref_.clone(), local.clone(), watcher.clone());

        let reason = EtfTerm::Atom(ErlAtom::from_utf8(b"normal").unwrap());
        let msgs = t.monitors_to_notify(&local, &reason, false);
        assert_eq!(msgs.len(), 1);
        match &msgs[0] {
            DistMessage::MonitorPExit {
                from, to, ref_: r, ..
            } => {
                assert!(matches!(from, MonitorTarget::Pid(p) if p == &local.to_erly()));
                assert_eq!(to, &watcher);
                assert_eq!(r, &ref_);
            }
            other => panic!("expected DOP_MONITOR_P_EXIT; got {other:?}"),
        }
    }

    #[test]
    fn monitor_table_matches_wire_pid_through_its_internal_identity() {
        let mut table = DistMonitorTable::new();
        let domain = distributed_domain("dream-monitor-alias@host", 41);
        let internal = domain.mint_pid(7, 3).expect("valid local pid");
        let wire = ErlPid::new("dream-monitor-alias@host".parse().unwrap(), 7, 3, 41);
        let wire_local = domain
            .classify_pid(wire, None)
            .expect("exact-current wire alias is local");
        let watcher = pid("otp@host", 2);
        let ref_ = mref(7);
        table.insert(ref_, internal.clone(), watcher);

        let reason = EtfTerm::Atom(ErlAtom::from_utf8(b"normal").unwrap());
        assert_eq!(
            table.monitors_to_notify(&wire_local, &reason, false).len(),
            1
        );

        table.remove_local(&wire_local);
        assert!(table.is_empty());
    }

    #[test]
    fn name_monitor_binds_by_ref_and_echoes_the_wire_name() {
        let mut table = DistMonitorTable::new();
        let domain = VmIdentityDomain::new();
        let target = local_pid(&domain, 1);
        let watcher = pid("otp@host", 2);
        let ref_ = mref(8);
        let name: ErlAtom = "worker".parse().unwrap();
        let reason = EtfTerm::Atom(ErlAtom::from_utf8(b"normal").unwrap());

        table.insert_named(ref_.clone(), name.clone(), watcher.clone());
        assert!(
            table.monitors_to_notify(&target, &reason, false).is_empty(),
            "an unresolved name monitor is not attached to an arbitrary pid"
        );
        let cleanup = table
            .cleanup_targets_on_nodedown_borrowed()
            .collect::<Vec<_>>();
        assert!(
            matches!(cleanup.as_slice(), [(MonitorTarget::Name(wire), None, reference)]
            if wire == &name && *reference == &ref_)
        );
        assert!(table.bind_named(&ref_, target.clone()));
        let cleanup = table
            .cleanup_targets_on_nodedown_borrowed()
            .collect::<Vec<_>>();
        assert!(
            matches!(cleanup.as_slice(), [(MonitorTarget::Name(wire), Some(bound), reference)]
            if wire == &name && *bound == &target && *reference == &ref_)
        );
        let messages = table.monitors_to_notify(&target, &reason, false);
        assert!(matches!(
            messages.as_slice(),
            [DistMessage::MonitorPExit {
                from: MonitorTarget::Name(wire_name),
                to,
                ref_: wire_ref,
                ..
            }] if wire_name == &name && to == &watcher && wire_ref == &ref_
        ));
    }

    #[test]
    fn monitor_table_remove_by_ref() {
        let mut t = DistMonitorTable::new();
        let domain = VmIdentityDomain::new();
        let local = local_pid(&domain, 1);
        let watcher = pid("otp@host", 2);
        let ref_ = mref(7);
        t.insert(ref_.clone(), local, watcher);
        assert!(t.contains(&ref_));
        t.remove(&ref_);
        assert!(t.is_empty());
    }

    #[test]
    fn link_table_nodedown_returns_all_local_remote_pairs() {
        let mut t = DistLinkTable::new();
        let domain = VmIdentityDomain::new();
        let l1 = local_pid(&domain, 1);
        let l2 = local_pid(&domain, 2);
        let remote = pid("otp@host", 9);
        t.insert(l1.clone(), remote.clone());
        t.insert(l2.clone(), remote.clone());

        let pairs: Vec<_> = t
            .links_on_nodedown_borrowed()
            .map(|(local, remote)| (local.clone(), remote.clone()))
            .collect();
        assert_eq!(
            pairs.len(),
            2,
            "one exit per local link across the dead peer"
        );
        assert!(pairs.contains(&(l1, remote.clone())));
        assert!(pairs.contains(&(l2, remote)));
    }

    #[test]
    fn local_monitor_table_records_outbound_direction() {
        let mut t = DistLocalMonitorTable::new();
        let domain = VmIdentityDomain::new();
        let watcher = local_pid(&domain, 1);
        let target = external_pid("otp@host", 9);
        let ref_ = local_ref(&domain, 5);
        let missing_ref = local_ref(&domain, 6);
        t.insert(ref_.clone(), watcher.clone(), target.clone());
        assert!(t.contains(&ref_));
        assert_eq!(t.len(), 1);
        assert!(!t.contains(&missing_ref));
        assert_eq!(t.entry(&missing_ref), None);
        t.remove(&missing_ref);
        assert_eq!(t.len(), 1, "removing an absent ref leaves the table intact");

        let entries: Vec<_> = t.entries_on_nodedown_borrowed().collect();
        assert_eq!(
            entries,
            vec![DistLocalMonitorEntry {
                ref_: ref_.clone(),
                recipient: DistLocalMonitorRecipient::Process(watcher),
                wire_target: MonitorTarget::Pid(target.to_erly()),
            }]
        );

        t.remove(&ref_);
        assert!(t.is_empty(), "demonitor drops the local-origin entry");
    }

    #[test]
    fn local_name_monitor_keeps_name_for_nodedown() {
        let mut table = DistLocalMonitorTable::new();
        let domain = VmIdentityDomain::new();
        let watcher = local_pid(&domain, 1);
        let ref_ = local_ref(&domain, 9);
        let name: ErlAtom = "worker".parse().unwrap();
        table.insert_named(ref_.clone(), watcher.clone(), name.clone());
        assert_eq!(
            table.entries_on_nodedown_borrowed().collect::<Vec<_>>(),
            vec![DistLocalMonitorEntry {
                ref_,
                recipient: DistLocalMonitorRecipient::Process(watcher),
                wire_target: MonitorTarget::Name(name),
            }]
        );
    }

    #[test]
    fn channel_monitor_retains_recipient_and_exact_wire_target() {
        let mut table = DistLocalMonitorTable::new();
        let domain = VmIdentityDomain::new();
        let watcher = local_pid(&domain, 77);
        let target = external_pid("otp@host", 9);
        let pid_ref = local_ref(&domain, 10);
        let name_ref = local_ref(&domain, 11);
        let name: ErlAtom = "worker".parse().unwrap();

        table.insert_channel(pid_ref.clone(), watcher.clone(), target.clone());
        table.insert_channel_named(name_ref.clone(), watcher.clone(), name.clone());

        assert_eq!(
            table.entries_on_nodedown_borrowed().collect::<Vec<_>>(),
            vec![
                DistLocalMonitorEntry {
                    ref_: pid_ref.clone(),
                    recipient: DistLocalMonitorRecipient::ChannelAlias {
                        wire_watcher: watcher.clone(),
                    },
                    wire_target: MonitorTarget::Pid(target.to_erly()),
                },
                DistLocalMonitorEntry {
                    ref_: name_ref.clone(),
                    recipient: DistLocalMonitorRecipient::ChannelAlias {
                        wire_watcher: watcher,
                    },
                    wire_target: MonitorTarget::Name(name),
                },
            ]
        );

        let removed = table
            .remove_entry(&pid_ref)
            .expect("the pid monitor is retired once");
        assert!(matches!(
            removed.recipient,
            DistLocalMonitorRecipient::ChannelAlias { .. }
        ));
        assert_eq!(table.remove_entry(&pid_ref), None);
        assert!(table.contains(&name_ref));
    }

    #[test]
    fn inserting_the_same_ref_replaces_its_connection_identity() {
        let mut table = DistLocalMonitorTable::new();
        let domain = VmIdentityDomain::new();
        let ref_ = local_ref(&domain, 12);
        let other_ref = local_ref(&domain, 13);
        let process = local_pid(&domain, 1);
        let other_process = local_pid(&domain, 2);
        let channel = local_pid(&domain, 99);
        let process_target = external_pid("otp@host", 1);
        let other_target = external_pid("otp@host", 3);
        let channel_target = external_pid("otp@host", 2);

        table.insert(ref_.clone(), process, process_target);
        table.insert(
            other_ref.clone(),
            other_process.clone(),
            other_target.clone(),
        );
        table.insert_channel(ref_.clone(), channel.clone(), channel_target.clone());

        assert_eq!(table.len(), 2);
        let entries = table.entries_on_nodedown_borrowed().collect::<Vec<_>>();
        assert_eq!(
            entries.iter().map(|entry| &entry.ref_).collect::<Vec<_>>(),
            vec![&other_ref, &ref_],
            "replacing an existing ref removes it then appends the replacement"
        );
        assert_eq!(
            entries[1].recipient,
            DistLocalMonitorRecipient::ChannelAlias {
                wire_watcher: channel
            }
        );
        assert_eq!(
            entries[1].wire_target,
            MonitorTarget::Pid(channel_target.to_erly())
        );
    }

    #[test]
    fn channel_only_removal_cannot_retire_a_process_monitor() {
        let mut table = DistLocalMonitorTable::new();
        let domain = VmIdentityDomain::new();
        let process_ref = local_ref(&domain, 13);
        let channel_ref = local_ref(&domain, 14);
        table.insert(
            process_ref.clone(),
            local_pid(&domain, 1),
            external_pid("otp@host", 1),
        );
        let wire_watcher = local_pid(&domain, 99);
        table.insert_channel(
            channel_ref.clone(),
            wire_watcher.clone(),
            external_pid("otp@host", 2),
        );

        assert_eq!(table.remove_channel_entry(&process_ref), None);
        assert!(table.contains(&process_ref));
        assert!(table.drain_by_watcher(&wire_watcher).is_empty());
        assert!(
            table.contains(&channel_ref),
            "process-exit cleanup must not consume channel monitors"
        );
        assert!(table.remove_channel_entry(&channel_ref).is_some());
        assert!(!table.contains(&channel_ref));
    }

    #[test]
    fn local_monitor_storage_preserves_order_across_hysteresis() {
        let mut table = DistLocalMonitorTable::new();
        let domain = VmIdentityDomain::new();
        let watcher = local_pid(&domain, 1);
        let replacement_watcher = local_pid(&domain, 2);
        let channel_watcher = local_pid(&domain, 99);
        let entries = (0..31)
            .map(|index| DistLocalMonitorEntry {
                ref_: local_ref(&domain, index + 1),
                recipient: DistLocalMonitorRecipient::Process(watcher.clone()),
                wire_target: MonitorTarget::Pid(external_pid("otp@host", index + 10).to_erly()),
            })
            .collect::<Vec<_>>();
        for entry in &entries {
            table.insert_target(
                entry.ref_.clone(),
                watcher.clone(),
                entry.wire_target.clone(),
            );
        }
        assert!(matches!(&table.monitors, LocalMonitorStorage::Small(_)));

        let replacement = DistLocalMonitorEntry {
            ref_: entries[0].ref_.clone(),
            recipient: DistLocalMonitorRecipient::Process(replacement_watcher.clone()),
            wire_target: MonitorTarget::Pid(external_pid("otp@host", 30).to_erly()),
        };
        table.insert_target(
            replacement.ref_.clone(),
            replacement_watcher,
            replacement.wire_target.clone(),
        );
        let mut expected = entries[1..].to_vec();
        expected.push(replacement.clone());
        assert!(matches!(&table.monitors, LocalMonitorStorage::Small(_)));
        assert_eq!(
            table.entries_on_nodedown_borrowed().collect::<Vec<_>>(),
            expected
        );

        let channel_entry = DistLocalMonitorEntry {
            ref_: local_ref(&domain, 32),
            recipient: DistLocalMonitorRecipient::ChannelAlias {
                wire_watcher: channel_watcher.clone(),
            },
            wire_target: MonitorTarget::Pid(external_pid("otp@host", 31).to_erly()),
        };
        table.insert_channel_target(
            channel_entry.ref_.clone(),
            channel_watcher.clone(),
            channel_entry.wire_target.clone(),
        );
        expected.push(channel_entry.clone());
        assert!(matches!(&table.monitors, LocalMonitorStorage::Indexed(_)));
        assert_eq!(table.len(), 32);
        assert_eq!(
            table.entries_on_nodedown_borrowed().collect::<Vec<_>>(),
            expected
        );

        assert_eq!(
            table.remove_channel_entry(&channel_entry.ref_),
            Some(channel_entry.clone())
        );
        expected.pop();
        assert_eq!(table.len(), 31);
        assert!(matches!(&table.monitors, LocalMonitorStorage::Indexed(_)));
        assert_eq!(
            table.entries_on_nodedown_borrowed().collect::<Vec<_>>(),
            expected
        );

        table.insert_channel_target(
            channel_entry.ref_.clone(),
            channel_watcher,
            channel_entry.wire_target.clone(),
        );
        expected.push(channel_entry.clone());
        assert_eq!(table.len(), 32);
        assert!(matches!(&table.monitors, LocalMonitorStorage::Indexed(_)));

        for entry in &entries[1..30] {
            assert_eq!(table.remove_entry(&entry.ref_), Some(entry.clone()));
        }
        let expected_at_three = vec![
            entries[30].clone(),
            replacement.clone(),
            channel_entry.clone(),
        ];
        assert_eq!(table.len(), 3);
        assert_eq!(
            table.entries_on_nodedown_borrowed().collect::<Vec<_>>(),
            expected_at_three
        );

        assert_eq!(table.remove_channel_entry(&replacement.ref_), None);
        assert!(matches!(&table.monitors, LocalMonitorStorage::Indexed(_)));
        assert_eq!(
            table.entries_on_nodedown_borrowed().collect::<Vec<_>>(),
            expected_at_three
        );

        assert_eq!(
            table.remove_channel_entry(&channel_entry.ref_),
            Some(channel_entry)
        );
        assert!(matches!(&table.monitors, LocalMonitorStorage::Small(_)));
        assert_eq!(
            table.entries_on_nodedown_borrowed().collect::<Vec<_>>(),
            vec![entries[30].clone(), replacement]
        );
    }

    #[test]
    fn local_monitor_full_drain_demotes_and_reuses_empty_table() {
        let mut table = DistLocalMonitorTable::new();
        let domain = VmIdentityDomain::new();
        let watcher = local_pid(&domain, 1);
        let entries = (0..32)
            .map(|index| DistLocalMonitorEntry {
                ref_: local_ref(&domain, index + 1),
                recipient: DistLocalMonitorRecipient::Process(watcher.clone()),
                wire_target: MonitorTarget::Pid(external_pid("otp@host", index + 10).to_erly()),
            })
            .collect::<Vec<_>>();
        for entry in &entries {
            table.insert_target(
                entry.ref_.clone(),
                watcher.clone(),
                entry.wire_target.clone(),
            );
        }
        assert!(matches!(&table.monitors, LocalMonitorStorage::Indexed(_)));

        let expected_drained = entries
            .iter()
            .map(|entry| (entry.ref_.clone(), entry.wire_target.clone()))
            .collect::<Vec<_>>();
        assert_eq!(table.drain_by_watcher(&watcher), expected_drained);
        assert!(table.is_empty());
        assert!(matches!(&table.monitors, LocalMonitorStorage::Small(_)));
        assert!(table.entries_on_nodedown_borrowed().next().is_none());

        table.insert_target(
            entries[0].ref_.clone(),
            watcher.clone(),
            entries[0].wire_target.clone(),
        );
        assert!(matches!(&table.monitors, LocalMonitorStorage::Small(_)));
        assert_eq!(
            table.entries_on_nodedown_borrowed().collect::<Vec<_>>(),
            vec![entries[0].clone()]
        );
        assert_eq!(
            table.drain_by_watcher(&watcher),
            vec![(entries[0].ref_.clone(), entries[0].wire_target.clone())]
        );
        assert!(table.is_empty());
        assert!(matches!(&table.monitors, LocalMonitorStorage::Small(_)));
    }

    // -----------------------------------------------------------------------
    // drain_by_watcher (watcher-exit cleanup for dist monitors)
    // -----------------------------------------------------------------------

    /// `drain_by_watcher` returns and removes every entry where the given pid is
    /// the watcher, leaving entries for other watchers intact.
    ///
    /// OTP: `erts_proc_exit_handle_monitor` walks the origin-monitor set and
    /// emits `DOP_DEMONITOR_P` for each remote entry when the watcher exits.
    #[test]
    fn drain_by_watcher_removes_matching_entries_and_leaves_others() {
        let mut t = DistLocalMonitorTable::new();
        let domain = VmIdentityDomain::new();
        let watcher1 = local_pid(&domain, 1);
        let watcher2 = local_pid(&domain, 2);
        let target1 = external_pid("otp@host", 9);
        let target2 = external_pid("otp@host", 10);
        let ref1 = local_ref(&domain, 1);
        let ref2 = local_ref(&domain, 2);
        let ref3 = local_ref(&domain, 3);

        t.insert(ref1.clone(), watcher1.clone(), target1.clone());
        t.insert(ref2.clone(), watcher1.clone(), target2.clone());
        t.insert(ref3.clone(), watcher2.clone(), target1.clone());

        // Drain watcher1's two monitors.
        let drained = t.drain_by_watcher(&watcher1);
        assert_eq!(
            drained,
            vec![
                (ref1, MonitorTarget::Pid(target1.to_erly())),
                (ref2, MonitorTarget::Pid(target2.to_erly())),
            ],
            "watcher drain preserves insertion order"
        );

        // watcher2's entry must survive.
        assert_eq!(t.len(), 1, "only watcher2's monitor remains");
        assert!(
            t.contains(&ref3),
            "watcher2's ref must still be in the table"
        );
    }

    #[test]
    fn drain_by_watcher_preserves_a_registered_name_wire_target() {
        let mut table = DistLocalMonitorTable::new();
        let domain = VmIdentityDomain::new();
        let watcher = local_pid(&domain, 1);
        let ref_ = local_ref(&domain, 1);
        let name: ErlAtom = "worker".parse().unwrap();

        table.insert_named(ref_.clone(), watcher.clone(), name.clone());

        assert_eq!(
            table.drain_by_watcher(&watcher),
            vec![(ref_, MonitorTarget::Name(name))]
        );
        assert!(table.is_empty());
    }

    /// `drain_by_watcher` on a watcher with no entries returns an empty vec
    /// and leaves the table intact.
    #[test]
    fn drain_by_watcher_noop_for_unknown_watcher() {
        let mut t = DistLocalMonitorTable::new();
        let domain = VmIdentityDomain::new();
        let watcher = local_pid(&domain, 1);
        let no_match = local_pid(&domain, 99);
        let ref_ = local_ref(&domain, 5);
        t.insert(ref_.clone(), watcher, external_pid("otp@host", 2));

        let drained = t.drain_by_watcher(&no_match);
        assert!(drained.is_empty(), "no entries for an unknown watcher");
        assert_eq!(t.len(), 1, "original entry untouched");
    }

    /// After `drain_by_watcher`, the table reports no node-down entries for
    /// the drained watcher -- the entries are fully removed, not just hidden.
    #[test]
    fn drain_by_watcher_entries_absent_from_nodedown() {
        let mut t = DistLocalMonitorTable::new();
        let domain = VmIdentityDomain::new();
        let watcher = local_pid(&domain, 1);
        let target = external_pid("otp@host", 9);
        let ref_ = local_ref(&domain, 42);
        t.insert(ref_.clone(), watcher.clone(), target);

        t.drain_by_watcher(&watcher);

        assert_eq!(
            t.entries_on_nodedown_borrowed().count(),
            0,
            "drained entries must not appear in nodedown down list"
        );
    }

    // -----------------------------------------------------------------------
    // DFLAG_EXIT_PAYLOAD variant selection (parity-audit regression guards)
    //
    // OTP gates the payload-carrying exit ops on the peer's negotiated
    // DFLAG_EXIT_PAYLOAD: erts_dsig_send_exit (dist.c:1776) and
    // erts_dsig_send_m_exit (dist.c:1510). The erly-erldist encoder assigns a
    // fixed opcode per DistMessage variant, so the sender must pick the variant
    // from the flag -- these tests pin that choice.
    // -----------------------------------------------------------------------

    /// The pure `exit_signal` seam maps `DFLAG_EXIT_PAYLOAD` to
    /// `DOP_PAYLOAD_EXIT` (op 24) and its absence to the legacy `DOP_EXIT`
    /// (op 3). OTP: `erts_dsig_send_exit` (`dist.c:1772-1784`).
    #[test]
    fn exit_signal_selects_payload_variant_from_flag() {
        let from = pid("dream@host", 1);
        let to = pid("otp@host", 2);
        let reason = EtfTerm::Atom(ErlAtom::from_utf8(b"boom").unwrap());

        assert!(matches!(
            exit_signal(true, from.clone(), to.clone(), reason.clone(), None),
            DistMessage::PayloadExit { .. }
        ));
        assert!(matches!(
            exit_signal(false, from, to, reason, None),
            DistMessage::Exit { .. }
        ));
    }

    /// The pure `monitor_exit_signal` seam maps `DFLAG_EXIT_PAYLOAD` to
    /// `DOP_PAYLOAD_MONITOR_P_EXIT` (op 28) and its absence to the legacy
    /// `DOP_MONITOR_P_EXIT` (op 21). OTP: `erts_dsig_send_m_exit`
    /// (`dist.c:1498-1520`).
    #[test]
    fn monitor_exit_signal_selects_payload_variant_from_flag() {
        let watched = pid("dream@host", 1);
        let watcher = pid("otp@host", 2);
        let ref_ = mref(5);
        let reason = EtfTerm::Atom(ErlAtom::from_utf8(b"normal").unwrap());

        assert!(matches!(
            monitor_exit_signal(
                true,
                MonitorTarget::Pid(watched.clone()),
                watcher.clone(),
                ref_.clone(),
                reason.clone(),
            ),
            DistMessage::PayloadMonitorPExit { .. }
        ));
        assert!(matches!(
            monitor_exit_signal(false, MonitorTarget::Pid(watched), watcher, ref_, reason),
            DistMessage::MonitorPExit { .. }
        ));
    }

    /// `links_to_notify` threads the flag through to every reverse link-death
    /// exit: payload variant when set, legacy otherwise.
    #[test]
    fn links_to_notify_honours_exit_payload_flag() {
        let mut t = DistLinkTable::new();
        let domain = VmIdentityDomain::new();
        let local = local_pid(&domain, 1);
        let remote = pid("otp@host", 2);
        t.insert(local.clone(), remote);
        let reason = EtfTerm::Atom(ErlAtom::from_utf8(b"boom").unwrap());

        assert!(matches!(
            t.links_to_notify(&local, &reason, true, None).as_slice(),
            [DistMessage::PayloadExit { .. }]
        ));
        assert!(matches!(
            t.links_to_notify(&local, &reason, false, None).as_slice(),
            [DistMessage::Exit { .. }]
        ));
    }

    /// A dying process that held a sequential-trace token puts it on every
    /// reverse link-death exit, in both `DFLAG_EXIT_PAYLOAD` shapes. This is
    /// `erts_dsig_send_exit_tt`'s `have_seqtrace(token)` branch
    /// (`dist.c:1715`): `DOP_PAYLOAD_EXIT_TT` (25) when the flag is negotiated,
    /// `DOP_EXIT_TT` (13) otherwise. A tokenless process leaves both at the
    /// plain 24 / 3.
    #[test]
    fn links_to_notify_carries_the_dying_process_token() {
        let mut t = DistLinkTable::new();
        let domain = VmIdentityDomain::new();
        let local = local_pid(&domain, 1);
        t.insert(local.clone(), pid("otp1@host", 2));
        t.insert(local.clone(), pid("otp2@host", 3));
        let reason = EtfTerm::Atom(ErlAtom::from_utf8(b"boom").unwrap());
        let token = trace_token();

        let payload = t.links_to_notify(&local, &reason, true, Some(&token));
        assert_eq!(payload.len(), 2, "one exit per remote linker");
        for msg in &payload {
            assert!(
                matches!(msg, DistMessage::PayloadExit { trace_token: Some(got), .. } if got == &token),
                "every DOP_PAYLOAD_EXIT_TT carries the dying process's token, got {msg:?}"
            );
        }

        let legacy = t.links_to_notify(&local, &reason, false, Some(&token));
        for msg in &legacy {
            assert!(
                matches!(msg, DistMessage::Exit { trace_token: Some(got), .. } if got == &token),
                "every DOP_EXIT_TT carries the dying process's token, got {msg:?}"
            );
        }

        for msg in t.links_to_notify(&local, &reason, false, None) {
            assert!(
                matches!(
                    msg,
                    DistMessage::Exit {
                        trace_token: None,
                        ..
                    }
                ),
                "a tokenless dying process emits the plain DOP_EXIT"
            );
        }
    }

    /// NEGATIVE GUARD -- do not "make this symmetric".
    ///
    /// The same dying process, with the same live token, notifies a remote
    /// *watcher* with no token at all. `erts_dsig_send_m_exit` (`dist.c:1498`)
    /// takes no token parameter and neither monitor-exit opcode has a `_TT`
    /// variant, so there is nothing for a token to ride: the wire forms are
    /// `DOP_MONITOR_P_EXIT` (21) and `DOP_PAYLOAD_MONITOR_P_EXIT` (28) and
    /// nothing else. A refactor that threads the link path's token into
    /// `monitors_to_notify` would emit a frame OTP never emits.
    #[test]
    fn monitors_to_notify_stays_tokenless_for_a_token_holding_process() {
        let domain = VmIdentityDomain::new();
        let local = local_pid(&domain, 1);
        let watcher = pid("otp@host", 2);
        let ref_ = mref(7);
        let reason = EtfTerm::Atom(ErlAtom::from_utf8(b"boom").unwrap());
        let token = trace_token();

        // The same dying pid holds a link and a monitor over the same peer.
        let mut links = DistLinkTable::new();
        links.insert(local.clone(), watcher.clone());
        let mut monitors = DistMonitorTable::new();
        monitors.insert(ref_, local.clone(), watcher);

        assert!(
            matches!(
                links
                    .links_to_notify(&local, &reason, false, Some(&token))
                    .as_slice(),
                [DistMessage::Exit {
                    trace_token: Some(_),
                    ..
                }]
            ),
            "precondition: the link half does carry the token"
        );
        // `monitors_to_notify` takes no token parameter, and neither
        // `DistMessage::MonitorPExit` nor `PayloadMonitorPExit` has a field to
        // put one in -- the assertion below is what that guarantees on the wire.
        assert!(matches!(
            monitors
                .monitors_to_notify(&local, &reason, false)
                .as_slice(),
            [DistMessage::MonitorPExit { .. }]
        ));
        assert!(matches!(
            monitors
                .monitors_to_notify(&local, &reason, true)
                .as_slice(),
            [DistMessage::PayloadMonitorPExit { .. }]
        ));
    }

    /// `take_exit` (queued-link `noproc` reply) selects the payload variant
    /// from the flag.
    #[test]
    fn take_exit_honours_exit_payload_flag() {
        let domain = VmIdentityDomain::new();
        let local = local_pid(&domain, 1);
        let remote = pid("otp@host", 2);
        let reason = EtfTerm::Atom(ErlAtom::from_utf8(b"noproc").unwrap());

        let mut t = DistLinkTable::new();
        t.insert(local.clone(), remote.clone());
        assert!(matches!(
            t.take_exit(&local, &remote, reason.clone(), true),
            Some(DistMessage::PayloadExit { .. })
        ));

        let mut t = DistLinkTable::new();
        t.insert(local.clone(), remote.clone());
        assert!(
            matches!(
                t.take_exit(&local, &remote, reason, false),
                Some(DistMessage::Exit {
                    trace_token: None,
                    ..
                })
            ),
            "the synthesised `noproc` reply is tokenless: OTP's `dist.c:2269` \
             reaches `erts_dsig_send_exit`, not `erts_dsig_send_exit_tt`, \
             because no dying process exists to own a token"
        );
    }

    /// `monitors_to_notify` threads the flag through to every reverse
    /// monitor-death exit.
    #[test]
    fn monitors_to_notify_honours_exit_payload_flag() {
        let mut t = DistMonitorTable::new();
        let domain = VmIdentityDomain::new();
        let local = local_pid(&domain, 1);
        let watcher = pid("otp@host", 2);
        t.insert(mref(7), local.clone(), watcher);
        let reason = EtfTerm::Atom(ErlAtom::from_utf8(b"normal").unwrap());

        assert!(matches!(
            t.monitors_to_notify(&local, &reason, true).as_slice(),
            [DistMessage::PayloadMonitorPExit { .. }]
        ));
        assert!(matches!(
            t.monitors_to_notify(&local, &reason, false).as_slice(),
            [DistMessage::MonitorPExit { .. }]
        ));
    }

    /// `take_down` (queued-monitor `noproc` reply) selects the payload variant
    /// from the flag.
    #[test]
    fn take_down_honours_exit_payload_flag() {
        let domain = VmIdentityDomain::new();
        let local = local_pid(&domain, 1);
        let watcher = pid("otp@host", 2);
        let ref_ = mref(7);
        let reason = EtfTerm::Atom(ErlAtom::from_utf8(b"noproc").unwrap());

        let mut t = DistMonitorTable::new();
        t.insert(ref_.clone(), local.clone(), watcher.clone());
        assert!(matches!(
            t.take_down(&ref_, reason.clone(), true),
            Some(DistMessage::PayloadMonitorPExit { .. })
        ));

        let mut t = DistMonitorTable::new();
        t.insert(ref_.clone(), local, watcher);
        assert!(matches!(
            t.take_down(&ref_, reason, false),
            Some(DistMessage::MonitorPExit { .. })
        ));
    }

    #[cfg(feature = "indexed-inbound-monitors")]
    #[test]
    fn inbound_monitor_index_preserves_duplicate_and_swap_remove_laws() {
        let domain = VmIdentityDomain::new();
        let local = local_pid(&domain, 1);
        let a = mref(1);
        let b = mref(2);
        let moved = mref(3);
        let first_watcher = pid("peer@host", 10);
        let name_watcher = pid("peer@host", 11);
        let moved_first_watcher = pid("peer@host", 12);
        let duplicate_watcher = pid("peer@host", 13);
        let moved_tail_watcher = pid("peer@host", 14);
        let name = "worker".parse::<ErlAtom>().unwrap();

        let mut table = DistMonitorTable::new();
        table.insert(a.clone(), local.clone(), first_watcher.clone());
        table
            .try_reserve_named_insert(&b)
            .expect("prepared name monitor reserves its Vec and index seat");
        table.insert_named_prepared(b.clone(), name.clone(), name_watcher.clone());
        table.insert(moved.clone(), local.clone(), moved_first_watcher);
        table.insert_named(a.clone(), name.clone(), duplicate_watcher.clone());
        table.insert(moved.clone(), local.clone(), moved_tail_watcher.clone());

        assert!(
            !table.bind_named(&a, local.clone()),
            "the first PID row wins"
        );
        #[cfg(debug_assertions)]
        table.debug_assert_reference_index_matches_rows();

        let noproc = EtfTerm::Atom(ErlAtom::from_utf8(b"noproc").unwrap());
        let first = table
            .take_down(&a, noproc.clone(), false)
            .expect("the first duplicate row is removed");
        assert!(matches!(first, DistMessage::MonitorPExit { to, .. } if to == first_watcher));
        assert!(
            table.bind_named(&a, local.clone()),
            "the remaining name row binds"
        );
        assert_eq!(
            table.first_by_ref.get(&a),
            Some(&InboundMonitorRefIndex { first: 3, count: 1 })
        );
        assert_eq!(
            table.first_by_ref.get(&moved),
            Some(&InboundMonitorRefIndex { first: 0, count: 2 }),
            "a tail row moved ahead of an earlier row for the same different ref"
        );
        #[cfg(debug_assertions)]
        table.debug_assert_reference_index_matches_rows();

        let moved_first = table
            .take_down(&moved, noproc.clone(), false)
            .expect("the moved tail row is now first for its ref");
        assert!(
            matches!(moved_first, DistMessage::MonitorPExit { to, .. } if to == moved_tail_watcher)
        );
        #[cfg(debug_assertions)]
        table.debug_assert_reference_index_matches_rows();

        table.remove(&a);
        assert!(
            !table.contains(&a),
            "remove deletes every duplicate ref row"
        );
        assert!(table.contains(&b));
        table.remove_local(&local);
        assert!(!table.contains(&moved));
        assert!(
            table.contains(&b),
            "unresolved name rows survive local removal"
        );
        assert_eq!(table.len(), 1);
        #[cfg(debug_assertions)]
        table.debug_assert_reference_index_matches_rows();
    }
}
