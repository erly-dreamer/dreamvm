//! Link registry for the tokio node.

use std::collections::{HashMap, HashSet};

use erly_symbols::Pid;

/// Registry of active links between processes.
///
/// A link `(a, b)` is stored symmetrically: both `a -> {b}` and `b -> {a}`.
/// This ensures that when a pid is terminated or a peer disconnects, we can
/// iterate the full set of linked pids in one lookup.
pub(crate) struct LinkRegistry {
    /// Maps each pid to the set of pids linked to it.
    links: HashMap<Pid, HashSet<Pid>>,
}

impl LinkRegistry {
    pub(crate) fn new() -> Self {
        Self {
            links: HashMap::new(),
        }
    }

    /// Record a link between `a` and `b`. Idempotent.
    pub(crate) fn add(&mut self, a: Pid, b: Pid) {
        self.links.entry(a.clone()).or_default().insert(b.clone());
        self.links.entry(b).or_default().insert(a);
    }

    /// Remove the link between `a` and `b`. Returns true if it was present.
    pub(crate) fn remove(&mut self, a: &Pid, b: &Pid) -> bool {
        let removed_a = self.links.get_mut(a).map(|s| s.remove(b)).unwrap_or(false);
        let removed_b = self.links.get_mut(b).map(|s| s.remove(a)).unwrap_or(false);
        if self.links.get(a).map(|s| s.is_empty()).unwrap_or(false) {
            self.links.remove(a);
        }
        if self.links.get(b).map(|s| s.is_empty()).unwrap_or(false) {
            self.links.remove(b);
        }
        removed_a || removed_b
    }

    /// Return all pids linked to `pid`.
    pub(crate) fn linked_to(&self, pid: &Pid) -> Vec<Pid> {
        self.links
            .get(pid)
            .map(|s| s.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Number of distinct pids tracked (each pid with at least one link has
    /// one entry). Used only by test seams.
    pub(crate) fn tracked_pid_count(&self) -> usize {
        self.links.len()
    }

    /// All pids currently tracked by the registry (each pid that has at least
    /// one live link). Used by `on_peer_disconnect` to iterate all known pids
    /// and filter to local ones without a separate subscribed-pid snapshot.
    pub(crate) fn all_pids(&self) -> Vec<Pid> {
        self.links.keys().cloned().collect()
    }

    /// Remove `pid` from the registry entirely and return all pids that were
    /// linked to it.
    pub(crate) fn remove_pid(&mut self, pid: &Pid) -> Vec<Pid> {
        let linked = self.linked_to(pid);
        for other in &linked {
            if let Some(s) = self.links.get_mut(other) {
                s.remove(pid);
                if s.is_empty() {
                    self.links.remove(other);
                }
            }
        }
        self.links.remove(pid);
        linked
    }
}
