//! Link registry for the tokio node.

use std::collections::hash_map::Entry;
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
        let removed_a = self.remove_half(a, b);
        let removed_b = self.remove_half(b, a);
        removed_a || removed_b
    }

    fn remove_half(&mut self, from: &Pid, to: &Pid) -> bool {
        match self.links.entry(from.clone()) {
            Entry::Occupied(mut entry) => {
                let removed = entry.get_mut().remove(to);
                if entry.get().is_empty() {
                    entry.remove();
                }
                removed
            }
            Entry::Vacant(_) => false,
        }
    }

    /// Return all pids linked to `pid`.
    pub(crate) fn linked_to(&self, pid: &Pid) -> Vec<Pid> {
        self.links
            .get(pid)
            .map(|s| s.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Whether `pid` appears in the registry (has at least one link).
    ///
    /// Used by `NodeCore::knows_local_pid` to recognise pids that are real
    /// OTP processes on this node but carry no subscribed mailbox (e.g. a
    /// host-spawned pid accepted for a `SPAWN_REQUEST` that carried `link`).
    /// Such pids are known to the node solely through their links and
    /// monitors.
    pub(crate) fn has_pid(&self, pid: &Pid) -> bool {
        self.links.contains_key(pid)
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

#[cfg(test)]
mod tests {
    use erly_symbols::Atom;

    use super::*;

    fn pid(id: u32) -> Pid {
        Pid::new(Atom::known("n@h"), id, 0, 1)
    }

    #[test]
    fn link_removal_preserves_siblings_and_drops_empty_buckets() {
        let a = pid(1);
        let b = pid(2);
        let c = pid(3);
        let mut registry = LinkRegistry::new();
        registry.add(a.clone(), b.clone());
        registry.add(a.clone(), c.clone());

        assert!(registry.remove(&a, &b));
        assert_eq!(registry.linked_to(&a), vec![c.clone()]);
        assert!(registry.linked_to(&b).is_empty());
        assert_eq!(registry.linked_to(&c), vec![a.clone()]);
        assert!(!registry.remove(&a, &b));
    }
}
