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
//! process exit and sends the resulting messages.  See the crate scope doc.
//!
//! # OTP citations
//!
//! - Link registration: `dist.c:2245-2256` (`erts_link_external_create` +
//!   `erts_link_dist_insert`).
//! - Monitor registration: `dist.c:2340-2380` (`erts_monitor_create` +
//!   `erts_monitor_dist_insert`).
//! - Reverse exit on local death: `erts_proc_sig_send_dist_link_exit` /
//!   `erts_proc_sig_send_dist_monitor_down`.

use erly_erldist_tokio::{DistMessage, MonitorTarget};
use erly_etf::Term as EtfTerm;
use erly_symbols::{Pid as ErlPid, Ref as ErlRef};

/// Distribution-level link table for one peer connection.
///
/// Stores `(local_pid, remote_pid)` pairs for every link established across
/// this connection.  When a local process exits, the node walks this table to
/// find the remote peers that linked to it and sends each a `DOP_EXIT`.
#[derive(Debug, Default)]
pub struct DistLinkTable {
    /// Each entry is `(local_pid, remote_pid)`.
    links: Vec<(ErlPid, ErlPid)>,
}

impl DistLinkTable {
    /// Construct an empty table.
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a link between a local and a remote process.
    ///
    /// Idempotent: a duplicate `(local, remote)` pair is not stored twice
    /// (OTP keeps a single link per process pair).
    pub fn insert(&mut self, local_pid: ErlPid, remote_pid: ErlPid) {
        let pair = (local_pid, remote_pid);
        if !self.links.contains(&pair) {
            self.links.push(pair);
        }
    }

    /// Remove a link between a local and a remote process (e.g. on unlink).
    pub fn remove(&mut self, local_pid: &ErlPid, remote_pid: &ErlPid) {
        self.links
            .retain(|(l, r)| !(l == local_pid && r == remote_pid));
    }

    /// Remove every link entry for `local_pid` (used after the reverse
    /// `DOP_EXIT` flush when the local process has exited).
    pub fn remove_local(&mut self, local_pid: &ErlPid) {
        self.links.retain(|(l, _)| l != local_pid);
    }

    /// Whether the table holds the given `(local, remote)` link.
    pub fn contains(&self, local_pid: &ErlPid, remote_pid: &ErlPid) -> bool {
        self.links
            .iter()
            .any(|(l, r)| l == local_pid && r == remote_pid)
    }

    /// The `DOP_EXIT` messages to send when `local_pid` exits with `reason`.
    ///
    /// One message per remote peer that linked to `local_pid`.  `DOP_EXIT`
    /// (not `DOP_EXIT2`) is link-propagated, matching OTP's reverse-exit on
    /// link death (`erts_proc_sig_send_dist_link_exit`).  The caller (node
    /// coordinator) flushes these over the peer connection and then removes
    /// the entries.
    pub fn links_to_notify(&self, local_pid: &ErlPid, reason: EtfTerm) -> Vec<DistMessage> {
        self.links
            .iter()
            .filter(|(l, _)| l == local_pid)
            .map(|(l, r)| DistMessage::Exit {
                from: l.clone(),
                to: r.clone(),
                reason: reason.clone(),
                trace_token: None,
            })
            .collect()
    }

    /// The local-side exit notifications to deliver when this connection drops.
    ///
    /// Links are symmetric: every `(local, remote)` pair recorded over this
    /// connection means the local process is linked to a now-unreachable remote
    /// process, so each local pid must receive a local exit with reason
    /// `noconnection` / `net_tick_timeout`. Returns `(local_pid, remote_pid)`
    /// pairs; the node coordinator turns each into a `Signal::Exit { from:
    /// remote, reason }` for the local pid.
    ///
    /// # OTP citation
    ///
    /// `erts/emulator/beam/dist.c::erts_do_net_exits` walks the dying
    /// connection's link set and delivers a link-propagated EXIT
    /// (`erts_proc_sig_send_link_exit`) with reason `am_noconnection` to each
    /// local end.
    pub fn links_on_nodedown(&self) -> Vec<(ErlPid, ErlPid)> {
        self.links.clone()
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
/// `DOP_MONITOR_P_EXIT`.
#[derive(Debug, Default)]
pub struct DistMonitorTable {
    /// Each entry is `(monitor_ref, local_pid, remote_watcher_pid)`.
    monitors: Vec<(ErlRef, ErlPid, ErlPid)>,
}

impl DistMonitorTable {
    /// Construct an empty table.
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a monitor placed by `watcher_pid` on `local_pid` under `ref_`.
    pub fn insert(&mut self, ref_: ErlRef, local_pid: ErlPid, watcher_pid: ErlPid) {
        self.monitors.push((ref_, local_pid, watcher_pid));
    }

    /// Remove a monitor by reference (e.g. on `DEMONITOR_P`).
    pub fn remove(&mut self, ref_: &ErlRef) {
        self.monitors.retain(|(r, _, _)| r != ref_);
    }

    /// Remove every monitor entry whose monitored process is `local_pid`
    /// (used after the reverse `DOP_MONITOR_P_EXIT` flush on local exit).
    pub fn remove_local(&mut self, local_pid: &ErlPid) {
        self.monitors.retain(|(_, l, _)| l != local_pid);
    }

    /// Whether the table holds a monitor under `ref_`.
    pub fn contains(&self, ref_: &ErlRef) -> bool {
        self.monitors.iter().any(|(r, _, _)| r == ref_)
    }

    /// The `DOP_MONITOR_P_EXIT` messages to send when `local_pid` exits.
    ///
    /// One per remote watcher of `local_pid`.  The `from` is the monitored
    /// (local) process, `to` is the remote watcher, matching OTP's
    /// `erts_proc_sig_send_dist_monitor_down`.  The caller flushes these and
    /// removes the entries.
    pub fn monitors_to_notify(&self, local_pid: &ErlPid, reason: EtfTerm) -> Vec<DistMessage> {
        self.monitors
            .iter()
            .filter(|(_, l, _)| l == local_pid)
            .map(|(ref_, l, watcher)| DistMessage::MonitorPExit {
                from: MonitorTarget::Pid(l.clone()),
                to: watcher.clone(),
                ref_: ref_.clone(),
                reason: reason.clone(),
            })
            .collect()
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
/// watcher placed on a *remote* process across this connection. Entries are
/// `(ref, local_watcher, remote_target)`.
///
/// # Why a second table
///
/// On peer disconnect (nodedown) the two directions need opposite treatment:
///
/// - A remote watcher of a local process (in [`DistMonitorTable`]) gets
///   nothing -- it lives on the dead peer, so there is no one to notify.
/// - A local watcher of a remote process (this table) must receive a local
///   `DOWN` with reason `noconnection`, because its monitored target just
///   became unreachable. OTP's `erts_do_net_exits` walks the node's monitor
///   set and synthesises exactly this DOWN for each local origin monitor.
///
/// Conflating the two into one table would lose the direction the nodedown
/// fan-out keys on, so DREAM keeps them separate.
///
/// # OTP citation
///
/// `erts/emulator/beam/dist.c::erts_do_net_exits` walks `ERTS_ML_FLG_IN_TABLE`
/// origin monitors on the dying connection and delivers a local
/// `{'DOWN', Ref, process, Pid, noconnection}` to each local watcher
/// (`erts_proc_sig_send_monitor_down` with reason `am_noconnection`).
#[derive(Debug, Default)]
pub struct DistLocalMonitorTable {
    /// Each entry is `(monitor_ref, local_watcher_pid, remote_target_pid)`.
    monitors: Vec<(ErlRef, ErlPid, ErlPid)>,
}

impl DistLocalMonitorTable {
    /// Construct an empty table.
    pub fn new() -> Self {
        Self::default()
    }

    /// Record that local `watcher_pid` monitors remote `target_pid` under `ref_`.
    pub fn insert(&mut self, ref_: ErlRef, watcher_pid: ErlPid, target_pid: ErlPid) {
        self.monitors.push((ref_, watcher_pid, target_pid));
    }

    /// Remove a monitor by reference (e.g. on local `demonitor/1`).
    pub fn remove(&mut self, ref_: &ErlRef) {
        self.monitors.retain(|(r, _, _)| r != ref_);
    }

    /// Whether the table holds a monitor under `ref_`.
    pub fn contains(&self, ref_: &ErlRef) -> bool {
        self.monitors.iter().any(|(r, _, _)| r == ref_)
    }

    /// The local `DOWN` notifications to deliver when this connection drops.
    ///
    /// One per monitor a local watcher placed across this connection: each is
    /// `(local_watcher, monitor_ref, remote_target)`, which the node coordinator
    /// turns into a `Signal::Down { ref_id, pid: remote_target, reason }` for the
    /// local watcher (reason = `noconnection` / `net_tick_timeout`).
    pub fn downs_on_nodedown(&self) -> Vec<(ErlPid, ErlRef, ErlPid)> {
        self.monitors
            .iter()
            .map(|(ref_, watcher, target)| (watcher.clone(), ref_.clone(), target.clone()))
            .collect()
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
    use erly_symbols::Atom as ErlAtom;

    fn pid(node: &str, num: u32) -> ErlPid {
        ErlPid::new(node.parse::<ErlAtom>().unwrap(), num, 0, 0)
    }

    fn mref(n: u32) -> ErlRef {
        ErlRef::new("nonode@nohost".parse::<ErlAtom>().unwrap(), 0, &[n]).unwrap()
    }

    #[test]
    fn link_table_insert_is_idempotent() {
        let mut t = DistLinkTable::new();
        let local = pid("dream@host", 1);
        let remote = pid("otp@host", 2);
        t.insert(local.clone(), remote.clone());
        t.insert(local.clone(), remote.clone());
        assert_eq!(t.len(), 1);
        assert!(t.contains(&local, &remote));
    }

    #[test]
    fn link_table_remove() {
        let mut t = DistLinkTable::new();
        let local = pid("dream@host", 1);
        let remote = pid("otp@host", 2);
        t.insert(local.clone(), remote.clone());
        t.remove(&local, &remote);
        assert!(t.is_empty());
    }

    #[test]
    fn link_table_remove_local_drops_all_entries_for_pid() {
        let mut t = DistLinkTable::new();
        let local = pid("dream@host", 1);
        let r1 = pid("otp1@host", 2);
        let r2 = pid("otp2@host", 3);
        let other = pid("dream@host", 9);
        t.insert(local.clone(), r1.clone());
        t.insert(local.clone(), r2);
        t.insert(other.clone(), r1.clone());

        t.remove_local(&local);

        assert_eq!(t.len(), 1, "only the unrelated local pid's link remains");
        assert!(t.contains(&other, &r1));
        assert!(!t.contains(&local, &r1));
    }

    #[test]
    fn monitor_table_remove_local_drops_all_entries_for_pid() {
        let mut t = DistMonitorTable::new();
        let local = pid("dream@host", 1);
        let w1 = pid("otp1@host", 2);
        let w2 = pid("otp2@host", 3);
        let other = pid("dream@host", 9);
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
        let local = pid("dream@host", 1);
        let r1 = pid("otp1@host", 2);
        let r2 = pid("otp2@host", 3);
        let other = pid("dream@host", 9);
        t.insert(local.clone(), r1.clone());
        t.insert(local.clone(), r2.clone());
        t.insert(other, r1.clone()); // unrelated local pid

        let reason = EtfTerm::Atom(ErlAtom::from_utf8(b"shutdown").unwrap());
        let msgs = t.links_to_notify(&local, reason);
        assert_eq!(msgs.len(), 2, "one DOP_EXIT per remote peer of `local`");
        for m in &msgs {
            match m {
                DistMessage::Exit { from, to, .. } => {
                    assert_eq!(from, &local);
                    assert!(to == &r1 || to == &r2);
                }
                other => panic!("expected DOP_EXIT; got {other:?}"),
            }
        }
    }

    #[test]
    fn monitor_table_notify_emits_monitor_p_exit_per_watcher() {
        let mut t = DistMonitorTable::new();
        let local = pid("dream@host", 1);
        let watcher = pid("otp@host", 2);
        let ref_ = mref(7);
        t.insert(ref_.clone(), local.clone(), watcher.clone());

        let reason = EtfTerm::Atom(ErlAtom::from_utf8(b"normal").unwrap());
        let msgs = t.monitors_to_notify(&local, reason);
        assert_eq!(msgs.len(), 1);
        match &msgs[0] {
            DistMessage::MonitorPExit {
                from, to, ref_: r, ..
            } => {
                assert!(matches!(from, MonitorTarget::Pid(p) if p == &local));
                assert_eq!(to, &watcher);
                assert_eq!(r, &ref_);
            }
            other => panic!("expected DOP_MONITOR_P_EXIT; got {other:?}"),
        }
    }

    #[test]
    fn monitor_table_remove_by_ref() {
        let mut t = DistMonitorTable::new();
        let local = pid("dream@host", 1);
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
        let l1 = pid("dream@host", 1);
        let l2 = pid("dream@host", 2);
        let remote = pid("otp@host", 9);
        t.insert(l1.clone(), remote.clone());
        t.insert(l2.clone(), remote.clone());

        let pairs = t.links_on_nodedown();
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
        let watcher = pid("dream@host", 1); // local watcher
        let target = pid("otp@host", 9); // remote target
        let ref_ = mref(5);
        t.insert(ref_.clone(), watcher.clone(), target.clone());
        assert!(t.contains(&ref_));
        assert_eq!(t.len(), 1);

        let downs = t.downs_on_nodedown();
        assert_eq!(downs.len(), 1);
        assert_eq!(downs[0], (watcher, ref_.clone(), target));

        t.remove(&ref_);
        assert!(t.is_empty(), "demonitor drops the local-origin entry");
    }
}
