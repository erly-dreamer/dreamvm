//! Peer registry: tracks connected dist peers (inbound and outbound).

use std::collections::HashMap;

use erly_erldist::DFlags;
use erly_symbols::{Atom, NodeName};

use crate::conn::PeerConn;
use crate::events::PeerDirection;

/// State stored for each connected peer.
#[allow(dead_code)]
pub(crate) struct PeerEntry {
    /// Whether this peer dialled us or we dialled them.
    pub(crate) direction: PeerDirection,
    /// The creation counter the peer reported during the handshake.
    pub(crate) creation: u32,
    /// The capability flags negotiated during the handshake.
    pub(crate) dflags: DFlags,
    /// The live dist connection (plaintext or TLS, homogeneous per node).
    pub(crate) connection: PeerConn,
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

    /// Whether a peer selected by its canonical node atom is connected.
    pub(crate) fn contains_atom(&self, name: &Atom) -> bool {
        self.peers.contains_key(name.as_str())
    }

    /// Mutable reference to a peer selected by its canonical node atom.
    pub(crate) fn get_mut_by_atom(&mut self, name: &Atom) -> Option<&mut PeerEntry> {
        self.peers.get_mut(name.as_str())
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
