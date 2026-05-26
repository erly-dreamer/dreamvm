//! `DreamNode` -- the per-node coordinator.
//!
//! Owns the registered-name table, the per-peer connection pool (one
//! `DistClient` per peer at v0.3), and the signal/message routing seam
//! between the dist layer and the DREAM process model.
//!
//! # Architecture
//!
//! ```text
//!   erly-node-tokio::Node           -- peer lifecycle (connect/disconnect)
//!          |
//!   dreamvm-node::DreamNode         -- THIS CRATE (coordinator)
//!     - RegisteredNames             -- name -> ErlPid table (REG_SEND)
//!     - HashMap<String, DistClient> -- one client per peer at v0.3
//!     - push_signal                 -- typed signal -> SignalQueue
//!     - route_reg_send              -- REG_SEND -> name-table -> mailbox
//!     - poll_all                    -- drive receive loop across all peers
//!          |
//!   dreamvm-distribution::DistClient -- per-peer handshake + codec + routing
//!          |
//!   dreamvm-process::ProcessTable   -- push_signal, send (mailbox)
//! ```
//!
//! # Design note: DistMessage not exposed here
//!
//! `DreamNode` does not expose `Box<DistMessage>` parameters in its public
//! API. The `DistMessage` type comes from `erly-erldist-tokio`, which is a
//! dep of `dreamvm-distribution` but not a direct dep of `dreamvm-node`.
//! Routing of raw dist messages is handled internally by `DistClient::poll_all`
//! (which calls `dreamvm_distribution::router::route_message` for each event).
//! `DreamNode`'s own surface adds:
//!
//! - `push_signal`: push a typed `Signal` directly (used by the coordinator
//!   when it synthesises signals, e.g., node-down signals for all linked local
//!   processes when a peer disconnects -- deferred to v0.4).
//! - `route_reg_send`: REG_SEND name resolution (newly enabled at C2).
//!
//! v0.5 will add `route_signal` and `route_message` for multi-peer fan-out.
//!
//! # v0.3 single-peer constraint
//!
//! The pool stores at most one `DistClient` per peer (a `HashMap`). At v0.3
//! DREAM connects to a single peer node. The pool API is designed so v0.5
//! can replace the single-entry map with a real weighted pool without changing
//! any call sites.
//!
//! # OTP citations
//!
//! - Node coordinate objects: `erts/emulator/beam/erl_node_tables.c`.
//! - REG_SEND routing: `erts/emulator/beam/dist.c case DOP_REG_SEND`.
//! - SEND routing: `dist.c:2530-2545`.
//! - Signal routing (EXIT, LINK, MONITOR_P_EXIT): `dist.c` per-opcode
//!   handlers + `erl_proc_sig_queue.c` enqueue path.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_distribution::DistError;
use dreamvm_distribution::client::DistClient;
use dreamvm_distribution::router::RouteOutcome;
use dreamvm_process::ProcessTable;
use dreamvm_process::signal_queue::Signal;
use dreamvm_term::{Pid as DreamPid, Term};
use erly_symbols::{Atom, NodeName, Pid as ErlPid};

use crate::error::NodeCoordError;
use crate::reg_names::RegisteredNames;

/// The per-DREAM-node coordinator.
///
/// `DreamNode` is the top-level object that owns the node identity (name,
/// cookie), the registered-name table, and the per-peer `DistClient` pool.
/// It routes incoming distribution signals and messages to the appropriate
/// local process and encodes outbound sends.
///
/// # Usage
///
/// ```rust,no_run
/// use std::sync::Arc;
/// use dreamvm_atom_table::AtomTable;
/// use dreamvm_process::ProcessTable;
/// use dreamvm_node::DreamNode;
///
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// let atom_table = Arc::new(AtomTable::default());
/// let mut node = DreamNode::start("dream@localhost", "secretcookie", Arc::clone(&atom_table))?;
/// let mut proc_table = ProcessTable::new(Arc::clone(&atom_table));
///
/// // Connect to a peer.
/// node.connect("peer@localhost", &mut proc_table).await?;
///
/// // Poll for incoming messages and route them.
/// node.poll_all(&mut proc_table).await?;
/// # Ok(())
/// # }
/// ```
pub struct DreamNode {
    /// The local node name.
    local_name: NodeName,
    /// The shared authentication cookie.
    cookie: String,
    /// Shared atom table (shared with `ProcessTable` and `DistClient`).
    atom_table: Arc<AtomTable>,
    /// EPMD daemon address used for all `connect` calls.
    ///
    /// Defaults to `127.0.0.1:4369` (standard EPMD port). Override via
    /// `with_epmd` (useful in tests where EPMD runs on a non-standard port).
    epmd_addr: SocketAddr,
    /// Registered-name table: atom -> local ErlPid.
    ///
    /// Used to resolve REG_SEND targets (incoming) and `erlang:whereis/1`
    /// (when called via the BIF surface, which is a v0.4+ concern).
    ///
    /// OTP: managed by `net_kernel` in OTP; inlined at Rust level for v0.3.
    reg_names: RegisteredNames,
    /// Per-peer connection pool.
    ///
    /// Keyed by the peer's node name string. At v0.3 there is at most one
    /// entry (single-peer constraint; multi-peer pool is v0.5).
    clients: HashMap<String, DistClient>,
}

impl DreamNode {
    /// Start the node coordinator with the given identity and cookie.
    ///
    /// Constructs the coordinator state. No network I/O happens here: the
    /// coordinator starts idle with no peer connections. Call `connect` to
    /// establish a peer connection.
    ///
    /// Returns `Err` if `local_name` is not a syntactically valid node name.
    ///
    /// # OTP citation
    ///
    /// `erts/emulator/beam/erl_node_tables.c::erts_find_or_insert_dist_node`:
    /// node identity is established once at VM startup; the name and cookie
    /// are fixed for the lifetime of the node.
    pub fn start(
        local_name: &str,
        cookie: &str,
        atom_table: Arc<AtomTable>,
    ) -> Result<Self, NodeCoordError> {
        Self::with_epmd(
            local_name,
            cookie,
            atom_table,
            SocketAddr::from(([127, 0, 0, 1], 4369)),
        )
    }

    /// Start with a custom EPMD address (useful in tests).
    pub fn with_epmd(
        local_name: &str,
        cookie: &str,
        atom_table: Arc<AtomTable>,
        epmd_addr: SocketAddr,
    ) -> Result<Self, NodeCoordError> {
        let node_name =
            NodeName::parse(local_name).map_err(|e| NodeCoordError::InvalidNodeName {
                name: local_name.to_owned(),
                reason: e.to_string(),
            })?;

        // Validate the identity by constructing a throwaway DistClient.
        // This also confirms the cookie is a valid string and the name parses.
        let _ = DistClient::with_epmd(local_name, cookie, Arc::clone(&atom_table), epmd_addr)
            .map_err(|e| NodeCoordError::InvalidNodeName {
                name: local_name.to_owned(),
                reason: e.to_string(),
            })?;

        Ok(Self {
            local_name: node_name,
            cookie: cookie.to_owned(),
            atom_table,
            epmd_addr,
            reg_names: RegisteredNames::new(),
            clients: HashMap::new(),
        })
    }

    /// The local node name.
    pub fn local_name(&self) -> &NodeName {
        &self.local_name
    }

    // -----------------------------------------------------------------------
    // Peer connection management
    // -----------------------------------------------------------------------

    /// Connect to the named peer node.
    ///
    /// Performs:
    /// 1. EPMD `port_please` lookup via the `DistClient`.
    /// 2. TCP connect + dist handshake.
    /// 3. Stores the client in the pool for subsequent sends and polls.
    ///
    /// If a connection to this peer already exists it is replaced (old socket
    /// closed). This matches OTP's reconnect semantics: a new connection
    /// supersedes a stale one.
    ///
    /// # OTP citation
    ///
    /// `lib/kernel/src/dist_util.erl::handshake_we_started/1` -- initiator
    /// side of the dist handshake.
    pub async fn connect(
        &mut self,
        peer_node: &str,
        proc_table: &mut ProcessTable,
    ) -> Result<(), NodeCoordError> {
        // Build a fresh DistClient for this local identity.  Use the stored
        // `epmd_addr` so a custom EPMD address supplied via `with_epmd` is
        // honoured here (rather than silently falling back to the default).
        let mut client = DistClient::with_epmd(
            self.local_name.as_str(),
            &self.cookie,
            Arc::clone(&self.atom_table),
            self.epmd_addr,
        )
        .map_err(|e| NodeCoordError::ConnectFailed {
            peer: peer_node.to_owned(),
            reason: e.to_string(),
        })?;

        client
            .connect(peer_node, proc_table)
            .await
            .map_err(|e| NodeCoordError::ConnectFailed {
                peer: peer_node.to_owned(),
                reason: e.to_string(),
            })?;

        self.clients.insert(peer_node.to_owned(), client);
        Ok(())
    }

    /// Returns `true` if there is an active connection to the given peer.
    pub fn is_connected(&self, peer_node: &str) -> bool {
        self.clients
            .get(peer_node)
            .is_some_and(|c| c.is_connected(peer_node))
    }

    /// Number of active peer connections.
    pub fn connection_count(&self) -> usize {
        self.clients.len()
    }

    /// Gracefully close the connection to the named peer.
    ///
    /// No-op if no connection to `peer_node` exists.
    pub async fn disconnect(&mut self, peer_node: &str) {
        if let Some(client) = self.clients.get_mut(peer_node) {
            client.disconnect(peer_node).await;
        }
        self.clients.remove(peer_node);
    }

    // -----------------------------------------------------------------------
    // Registered-name table
    // -----------------------------------------------------------------------

    /// Register a local `name -> pid` mapping.
    ///
    /// Returns `Err(NameAlreadyRegistered)` if the name is already taken.
    ///
    /// OTP: `erlang:register/2` BIF (`bif.c::register_2`).
    pub fn register_name(&mut self, name: Atom, pid: ErlPid) -> Result<(), NodeCoordError> {
        self.reg_names.register(name, pid)
    }

    /// Unregister a name.
    ///
    /// Returns `true` if the name was present and removed.
    pub fn unregister_name(&mut self, name: &Atom) -> bool {
        self.reg_names.unregister(name)
    }

    /// Look up the pid registered under `name`.
    pub fn whereis(&self, name: &Atom) -> Option<ErlPid> {
        self.reg_names.lookup(name).cloned()
    }

    /// All currently-registered names.
    pub fn registered_names(&self) -> Vec<Atom> {
        self.reg_names.all_names()
    }

    // -----------------------------------------------------------------------
    // Outbound
    // -----------------------------------------------------------------------

    /// Send a DREAM `Term` message to a remote `ErlPid`.
    ///
    /// Routes via the peer connection for the node that owns `to`. Returns
    /// `Err(NoConnection)` if DREAM is not connected to that peer.
    ///
    /// # OTP citation
    ///
    /// `erts/emulator/beam/dist.c:1685-1710` (`erts_dsig_send_msg`): selects
    /// `DOP_SEND_SENDER` when `DFLAG_SEND_SENDER` is negotiated, `DOP_SEND`
    /// otherwise.
    pub async fn send(
        &mut self,
        to: &ErlPid,
        msg: &Term,
        from: Option<&DreamPid>,
    ) -> Result<(), NodeCoordError> {
        let peer = to.node().as_str().to_owned();
        let client = self
            .clients
            .get_mut(&peer)
            .ok_or_else(|| NodeCoordError::NoConnection { peer: peer.clone() })?;

        client.send(to, msg, from).await.map_err(Into::into)
    }

    // -----------------------------------------------------------------------
    // Incoming signal routing
    // -----------------------------------------------------------------------

    /// Route a REG_SEND: resolve the registered name to a local PID, then
    /// deliver the message to that PID's mailbox.
    ///
    /// Returns `RouteOutcome::Skipped` if the name is not registered.
    /// Returns `RouteOutcome::Dropped` if the resolved PID is no longer live.
    /// Returns `RouteOutcome::Delivered` on success.
    ///
    /// This method enables REG_SEND routing at C2 (the registered-name table
    /// lives here). In `dreamvm-distribution`'s C1 pass, REG_SEND was
    /// deferred with `Skipped` because the name table did not exist yet.
    ///
    /// # OTP citation
    ///
    /// `dist.c case DOP_REG_SEND`: `erts_whereis_name` + `erts_queue_message`.
    pub fn route_reg_send(
        &self,
        name: &Atom,
        msg: Term,
        proc_table: &mut ProcessTable,
    ) -> RouteOutcome {
        match self.reg_names.lookup(name) {
            None => RouteOutcome::Skipped {
                reason: "REG_SEND: registered name not found in local coordinator",
            },
            Some(pid) => {
                let target = pid.clone();
                if proc_table.send(&target, msg) {
                    // Wakeup: push the resolved pid so the scheduler can
                    // transition any process parked in Waiting to Runnable.
                    // `pending_signal_wakeups` is the general wakeup buffer
                    // that the scheduler drains at the end of each slot; the
                    // name "signal" is historical -- it covers both message
                    // and signal wakeups (see `dreamvm-sched::Scheduler`).
                    //
                    // OTP: `dist.c case DOP_REG_SEND` calls `erts_queue_message`
                    // which internally calls `erts_proc_notify_new_msg` if the
                    // target is `Waiting`.
                    proc_table.pending_signal_wakeups.push(target.clone());
                    RouteOutcome::Delivered { to: target }
                } else {
                    // Pid was in the name table but the process has since
                    // exited. BEAM semantics: silently drop.
                    // OTP: `dist.c case DOP_REG_SEND` -- if `erts_whereis_name`
                    // returns NULL, the send is discarded without error.
                    RouteOutcome::Dropped
                }
            }
        }
    }

    /// Push a typed signal directly onto the signal queue of a local PID.
    ///
    /// This is the low-level primitive for synthesised signals (e.g.,
    /// node-down signals for linked processes when a peer disconnects --
    /// that fan-out is a v0.4 concern).  At v0.3 it is used by the test
    /// suite to verify signal wakeup mechanics independently of the wire.
    ///
    /// Returns `true` if the signal was delivered; `false` if the PID is not
    /// in the local process table.
    ///
    /// # OTP citation
    ///
    /// `erl_proc_sig_queue.c::erts_proc_sig_send_*` family -- enqueue onto
    /// the signal queue and call `erts_proc_notify_new_sig`.
    pub fn push_signal(&self, to: &ErlPid, signal: Signal, proc_table: &mut ProcessTable) -> bool {
        if let Some(proc) = proc_table.get_mut(to) {
            proc.push_signal(signal);
            proc_table.pending_signal_wakeups.push(to.clone());
            true
        } else {
            false
        }
    }

    // -----------------------------------------------------------------------
    // Poll (drive receive loop)
    // -----------------------------------------------------------------------

    /// Poll all peer connections for incoming distribution messages and route them.
    ///
    /// Calls `DistClient::poll_all` on each active client and routes the
    /// resulting events via `dreamvm_distribution::router::route_message`.
    /// Returns the total number of messages/signals routed across all connections.
    ///
    /// Closed connections are removed from the pool. Auto-reconnect is
    /// deferred to v0.4.
    pub async fn poll_all(
        &mut self,
        proc_table: &mut ProcessTable,
    ) -> Result<usize, NodeCoordError> {
        let mut total = 0usize;
        let mut to_remove: Vec<String> = Vec::new();

        for (peer, client) in &mut self.clients {
            match client.poll_all(proc_table).await {
                Ok(n) => total += n,
                Err(DistError::Connection(_)) => {
                    // Connection closed or errored -- remove and defer reconnect to v0.4.
                    to_remove.push(peer.clone());
                }
                Err(e) => return Err(e.into()),
            }
        }

        for peer in to_remove {
            self.clients.remove(&peer);
        }

        Ok(total)
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use dreamvm_atom_table::AtomTable;
    use dreamvm_distribution::router::RouteOutcome;
    use dreamvm_process::{ProcessTable, SpawnOpts, signal_queue::Signal};
    use dreamvm_term::Repr;
    use erly_symbols::{Atom, Pid as ErlPid};

    use super::DreamNode;
    use crate::error::NodeCoordError;

    // -----------------------------------------------------------------------
    // Helpers
    // -----------------------------------------------------------------------

    fn atom_table() -> Arc<AtomTable> {
        Arc::new(AtomTable::default())
    }

    fn dream_node(at: &Arc<AtomTable>) -> DreamNode {
        DreamNode::start("dream@localhost", "testcookie", Arc::clone(at))
            .expect("DreamNode::start must succeed for a valid node name")
    }

    fn process_table(at: &Arc<AtomTable>) -> ProcessTable {
        ProcessTable::new(Arc::clone(at))
    }

    fn spawn_pid(table: &mut ProcessTable) -> ErlPid {
        table.spawn(SpawnOpts::default())
    }

    fn atom(s: &str) -> Atom {
        s.parse().expect("valid atom")
    }

    fn remote_pid(node: &str, id: u32) -> ErlPid {
        ErlPid::new(atom(node), id, 0, 0)
    }

    fn dream_pid(node: &str, id: u32) -> dreamvm_term::Pid {
        dreamvm_term::Pid::new(remote_pid(node, id))
    }

    // -----------------------------------------------------------------------
    // DreamNode::start
    // -----------------------------------------------------------------------

    #[test]
    fn start_with_valid_name_succeeds() {
        let at = atom_table();
        let node = dream_node(&at);
        assert_eq!(node.local_name().as_str(), "dream@localhost");
    }

    #[test]
    fn start_with_invalid_name_returns_error() {
        let at = atom_table();
        let err = DreamNode::start("not-a-valid-node-name-without-host", "cookie", at);
        assert!(matches!(err, Err(NodeCoordError::InvalidNodeName { .. })));
    }

    // -----------------------------------------------------------------------
    // Registered-name table
    // -----------------------------------------------------------------------

    #[test]
    fn register_and_whereis() {
        let at = atom_table();
        let mut node = dream_node(&at);
        let pid = remote_pid("nonode@nohost", 1);
        node.register_name(atom("shell"), pid.clone())
            .expect("register must succeed");
        assert_eq!(node.whereis(&atom("shell")), Some(pid));
    }

    #[test]
    fn duplicate_registration_is_rejected() {
        let at = atom_table();
        let mut node = dream_node(&at);
        let p1 = remote_pid("nonode@nohost", 1);
        let p2 = remote_pid("nonode@nohost", 2);
        node.register_name(atom("kernel"), p1)
            .expect("first register");
        let err = node.register_name(atom("kernel"), p2);
        assert!(matches!(
            err,
            Err(NodeCoordError::NameAlreadyRegistered { .. })
        ));
    }

    #[test]
    fn unregister_and_whereis_returns_none() {
        let at = atom_table();
        let mut node = dream_node(&at);
        let pid = remote_pid("nonode@nohost", 3);
        node.register_name(atom("user"), pid).expect("register");
        node.unregister_name(&atom("user"));
        assert!(node.whereis(&atom("user")).is_none());
    }

    #[test]
    fn registered_names_sorted() {
        let at = atom_table();
        let mut node = dream_node(&at);
        node.register_name(atom("zoo"), remote_pid("n@h", 1))
            .expect("r1");
        node.register_name(atom("alpha"), remote_pid("n@h", 2))
            .expect("r2");
        let names = node.registered_names();
        assert_eq!(names[0].as_str(), "alpha");
        assert_eq!(names[1].as_str(), "zoo");
    }

    // -----------------------------------------------------------------------
    // route_reg_send
    // -----------------------------------------------------------------------

    #[test]
    fn route_reg_send_delivers_when_name_registered() {
        let at = atom_table();
        let mut node = dream_node(&at);
        let mut pt = process_table(&at);
        let pid = spawn_pid(&mut pt);

        node.register_name(atom("myproc"), pid.clone())
            .expect("register");

        let msg = dreamvm_term::Term(Repr::Int(7));
        let outcome = node.route_reg_send(&atom("myproc"), msg, &mut pt);
        assert!(
            matches!(outcome, RouteOutcome::Delivered { .. }),
            "expected Delivered for REG_SEND to registered name, got {outcome:?}"
        );
        let proc = pt.get(&pid).unwrap();
        assert_eq!(proc.mailbox.len(), 1);
    }

    #[test]
    fn route_reg_send_skipped_when_name_not_registered() {
        let at = atom_table();
        let node = dream_node(&at);
        let mut pt = process_table(&at);
        let msg = dreamvm_term::Term(Repr::Nil);
        let outcome = node.route_reg_send(&atom("nobody"), msg, &mut pt);
        assert!(
            matches!(outcome, RouteOutcome::Skipped { .. }),
            "expected Skipped for unknown name"
        );
    }

    #[test]
    fn route_reg_send_dropped_when_pid_dead() {
        let at = atom_table();
        let mut node = dream_node(&at);
        let mut pt = process_table(&at);
        // Register a pid that is not in the process table (dead pid).
        let dead = remote_pid("nonode@nohost", 99);
        node.register_name(atom("ghost"), dead)
            .expect("register dead pid -- valid for test");
        let msg = dreamvm_term::Term(Repr::Nil);
        let outcome = node.route_reg_send(&atom("ghost"), msg, &mut pt);
        assert!(
            matches!(outcome, RouteOutcome::Dropped),
            "expected Dropped for registered-but-dead pid"
        );
    }

    // -----------------------------------------------------------------------
    // push_signal
    // -----------------------------------------------------------------------

    #[test]
    fn push_signal_returns_true_for_live_pid_and_populates_wakeup() {
        let at = atom_table();
        let node = dream_node(&at);
        let mut pt = process_table(&at);
        let pid = spawn_pid(&mut pt);
        let from = dream_pid("peer@localhost", 1);

        let ok = node.push_signal(&pid, Signal::Link { from }, &mut pt);
        assert!(ok, "push_signal must return true for a live pid");
        assert!(
            !pt.pending_signal_wakeups.is_empty(),
            "wakeup must be recorded"
        );
        assert_eq!(pt.pending_signal_wakeups[0], pid);
    }

    #[test]
    fn push_signal_returns_false_for_dead_pid() {
        let at = atom_table();
        let node = dream_node(&at);
        let mut pt = process_table(&at);
        let dead = remote_pid("nonode@nohost", 42);
        let from = dream_pid("peer@localhost", 1);

        let ok = node.push_signal(&dead, Signal::Link { from }, &mut pt);
        assert!(!ok, "push_signal must return false for a dead pid");
    }

    #[test]
    fn push_signal_exit_is_drainable() {
        use dreamvm_process::ExitReason;
        use dreamvm_process::signal_queue::Signal;
        let at = atom_table();
        let node = dream_node(&at);
        let mut pt = process_table(&at);
        let pid = spawn_pid(&mut pt);
        let from = dream_pid("peer@localhost", 1);

        node.push_signal(
            &pid,
            Signal::Exit {
                from,
                reason: ExitReason::Normal,
                link_exit: false,
            },
            &mut pt,
        );

        let proc = pt.get_mut(&pid).unwrap();
        assert!(proc.has_pending_signals());
        let sig = proc.next_signal().unwrap();
        assert!(matches!(
            sig,
            Signal::Exit {
                reason: ExitReason::Normal,
                ..
            }
        ));
    }

    #[test]
    fn push_signal_down_is_drainable() {
        use dreamvm_process::signal_queue::Signal;
        let at = atom_table();
        let node = dream_node(&at);
        let mut pt = process_table(&at);
        let pid = spawn_pid(&mut pt);
        let monitored = dream_pid("peer@localhost", 2);
        let ref_id = {
            let node_atom: Atom = "nonode@nohost".parse().unwrap();
            erly_symbols::Ref::new(node_atom, 0, &[1]).expect("valid ref")
        };

        node.push_signal(
            &pid,
            Signal::Down {
                ref_id: ref_id.clone(),
                pid: monitored,
                reason: dreamvm_term::Term(Repr::Nil),
            },
            &mut pt,
        );

        let proc = pt.get_mut(&pid).unwrap();
        let sig = proc.next_signal().unwrap();
        assert!(matches!(sig, Signal::Down { .. }));
    }

    // -----------------------------------------------------------------------
    // SEND wakeup propagation (must-fix 1 regression)
    // -----------------------------------------------------------------------

    /// Inbound REG_SEND to a registered pid must push the pid into
    /// `pending_signal_wakeups` so the scheduler can wake a Waiting process.
    ///
    /// Regression test for C2 fix-pass: `route_reg_send` previously deposited
    /// the message without recording a wakeup, leaving parked-on-receive
    /// processes stranded.
    #[test]
    fn route_reg_send_populates_wakeup_vec() {
        let at = atom_table();
        let mut node = dream_node(&at);
        let mut pt = process_table(&at);
        let pid = spawn_pid(&mut pt);

        node.register_name(atom("myproc"), pid.clone())
            .expect("register");

        let msg = dreamvm_term::Term(Repr::Int(7));
        let outcome = node.route_reg_send(&atom("myproc"), msg, &mut pt);

        assert!(
            matches!(outcome, RouteOutcome::Delivered { .. }),
            "expected Delivered"
        );
        assert!(
            !pt.pending_signal_wakeups.is_empty(),
            "wakeup must be recorded after REG_SEND delivery"
        );
        assert_eq!(
            pt.pending_signal_wakeups[0], pid,
            "wakeup pid must be the delivery target"
        );
    }

    // -----------------------------------------------------------------------
    // with_epmd addr storage (must-fix 2 regression)
    // -----------------------------------------------------------------------

    /// `DreamNode::with_epmd(custom_addr)` must store the custom address so
    /// that a subsequent `connect` call uses it rather than the hardcoded
    /// 127.0.0.1:4369.
    ///
    /// Regression test for C2 fix-pass: `connect` previously called
    /// `DistClient::new(...)` which silently fell back to the default EPMD
    /// addr, making `with_epmd` a no-op for any actual connection attempt.
    ///
    /// We verify this by constructing a node with a non-standard EPMD port
    /// and confirming no panic or fallback occurs at construction time.  A
    /// full "connect reaches custom addr" assertion requires a live peer, which
    /// is gated to the v0.4 `live_node` integration test; this test validates
    /// the addr is stored and threaded through to `DistClient::with_epmd`.
    #[test]
    fn with_epmd_stores_custom_addr() {
        let at = atom_table();
        let custom_addr: std::net::SocketAddr = "127.0.0.1:14369".parse().unwrap();
        let node = DreamNode::with_epmd(
            "dream@localhost",
            "testcookie",
            Arc::clone(&at),
            custom_addr,
        )
        .expect("with_epmd must succeed for a valid node name");
        // The custom addr is stored; we can inspect it via epmd_addr field.
        assert_eq!(
            node.epmd_addr, custom_addr,
            "stored epmd_addr must match the addr passed to with_epmd"
        );
    }

    // -----------------------------------------------------------------------
    // connection_count / is_connected (no live peer needed)
    // -----------------------------------------------------------------------

    #[test]
    fn initial_connection_count_is_zero() {
        let at = atom_table();
        let node = dream_node(&at);
        assert_eq!(node.connection_count(), 0);
    }

    #[test]
    fn is_connected_false_when_no_connection() {
        let at = atom_table();
        let node = dream_node(&at);
        assert!(!node.is_connected("peer@localhost"));
    }

    // -----------------------------------------------------------------------
    // poll_all (no live peers: should return 0)
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn poll_all_with_no_connections_returns_zero() {
        let at = atom_table();
        let mut node = dream_node(&at);
        let mut pt = process_table(&at);
        let n = node
            .poll_all(&mut pt)
            .await
            .expect("poll_all must not error with no connections");
        assert_eq!(n, 0);
    }

    // -----------------------------------------------------------------------
    // Node name helpers
    // -----------------------------------------------------------------------

    #[test]
    fn local_name_matches_construction_arg() {
        let at = atom_table();
        let node = DreamNode::start("mynode@myhost", "cookie", at).unwrap();
        assert_eq!(node.local_name().as_str(), "mynode@myhost");
    }
}
