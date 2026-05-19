//! Peer registry: tracks connected dist peers (inbound and outbound).

use std::collections::HashMap;

use rizer_erldist::DFlags;
use rizer_erldist_blocking::DistConnection;
use rizer_symbols::NodeName;

use crate::events::PeerDirection;

/// State stored for each connected peer.
// `direction`, `creation`, and `dflags` are read in later chunks (message
// dispatch, stats) but unused in chunk 2. Allow the warning rather than
// prematurely adding accessors.
#[allow(dead_code)]
pub(crate) struct PeerEntry {
    /// Whether this peer dialled us or we dialled them.
    pub(crate) direction: PeerDirection,
    /// The creation counter the peer reported during the handshake.
    pub(crate) creation: u32,
    /// The capability flags negotiated during the handshake.
    pub(crate) dflags: DFlags,
    /// The live dist connection.
    pub(crate) connection: DistConnection,
}

/// Registry of currently-connected distribution peers.
///
/// Keyed by `NodeName`. Insert on successful handshake (inbound or outbound);
/// remove on disconnect or `Node::disconnect`. Removal is idempotent.
pub(crate) struct PeerRegistry {
    peers: HashMap<NodeName, PeerEntry>,
}

impl PeerRegistry {
    pub(crate) fn new() -> Self {
        Self {
            peers: HashMap::new(),
        }
    }

    /// Insert a peer entry. Overwrites any existing entry for the same name
    /// (simultaneous-connect winner takes the slot).
    pub(crate) fn insert(&mut self, name: NodeName, entry: PeerEntry) {
        self.peers.insert(name, entry);
    }

    /// Remove a peer entry. Returns the entry if present, `None` if absent.
    pub(crate) fn remove(&mut self, name: &NodeName) -> Option<PeerEntry> {
        self.peers.remove(name)
    }

    /// Check whether a peer is present.
    pub(crate) fn contains(&self, name: &NodeName) -> bool {
        self.peers.contains_key(name)
    }

    /// Mutable reference to a peer's connection. Returns `None` if absent.
    pub(crate) fn get_mut(&mut self, name: &NodeName) -> Option<&mut PeerEntry> {
        self.peers.get_mut(name)
    }

    /// Sorted list of connected peer names.
    pub(crate) fn names_sorted(&self) -> Vec<NodeName> {
        let mut names: Vec<NodeName> = self.peers.keys().cloned().collect();
        names.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        names
    }

    /// Number of currently-connected peers.
    pub(crate) fn len(&self) -> usize {
        self.peers.len()
    }
}
