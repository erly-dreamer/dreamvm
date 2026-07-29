//! Link and monitor registries.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};

use erly_symbols::{NodeName, Pid, Ref};

use erly_erldist::MonitorTarget;

/// Registry of active links between processes.
///
/// A link `(a, b)` is stored symmetrically: both `a -> {b}` and `b -> {a}`.
/// This ensures that when a pid's subscription is killed or a peer disconnects,
/// we can iterate the full set of linked pids in one lookup.
pub(crate) struct LinkRegistry {
    /// Maps each pid to the set of pids linked to it (local pids only on our side).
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

    /// Whether `pid` appears in the link registry (has at least one link).
    ///
    /// Used by `process_info`/`on_peer_disconnect` to recognise pids that
    /// are real OTP processes on this node but carry no subscribed mailbox
    /// (e.g. erpc-hosted pids accepted via SPAWN_REQUEST). Such pids are
    /// known to the substrate solely through their links and monitors.
    pub(crate) fn has_pid(&self, pid: &Pid) -> bool {
        self.links.contains_key(pid)
    }

    /// Iterator over every pid known to the registry (local + remote ends
    /// of every link). Symmetric storage means a remote pid linked to a
    /// local pid appears here too; callers filter by `is_local_pid` as
    /// needed.
    pub(crate) fn all_pids(&self) -> impl Iterator<Item = &Pid> {
        self.links.keys()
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

/// A single active monitor entry.
pub(crate) struct MonitorEntry {
    /// The monitoring process (who called `monitor`).
    pub(crate) from: Pid,
    /// What is being monitored.
    pub(crate) target: MonitorTarget,
}

/// Registry of active monitors.
///
/// Keyed by the monitor reference. Allows O(1) lookup on receipt of
/// `DEMONITOR_P` or `MONITOR_P_EXIT`.
pub(crate) struct MonitorRegistry {
    monitors: HashMap<Ref, MonitorEntry>,
    /// Reverse index: target_pid -> Vec<Ref> for efficient cleanup on disconnect.
    by_target_pid: HashMap<Pid, Vec<Ref>>,
    /// Resolved target pid for each name-targeted monitor reference.
    ///
    /// The monitor entry retains the registered name because OTP reports that
    /// name in `DOWN`. This companion index lets removal find the corresponding
    /// `by_target_pid` bucket without scanning every monitored pid.
    name_target_pid_by_ref: HashMap<Ref, Pid>,
    /// Reverse index: source_pid -> Vec<Ref> for process teardown.
    by_source_pid: HashMap<Pid, Vec<Ref>>,
    /// Target node for named-remote monitors (`MonitorTarget::Name` entries that
    /// target a registered name on a specific peer node). Populated by
    /// `add_named_on_node`; keyed by the monitor ref.
    ///
    /// `MonitorTarget::Name` carries no node field; this side-map records which
    /// peer node the name lives on so `on_peer_disconnect` can fire DOWN to the
    /// local `from` pid when that peer disconnects.
    named_target_node: HashMap<Ref, NodeName>,
}

impl MonitorRegistry {
    pub(crate) fn new() -> Self {
        Self {
            monitors: HashMap::new(),
            by_target_pid: HashMap::new(),
            name_target_pid_by_ref: HashMap::new(),
            by_source_pid: HashMap::new(),
            named_target_node: HashMap::new(),
        }
    }

    /// Record a monitor from `from` watching `target` identified by `ref_`.
    pub(crate) fn add(&mut self, ref_: Ref, from: Pid, target: MonitorTarget) {
        self.by_source_pid
            .entry(from.clone())
            .or_default()
            .push(ref_.clone());
        if let MonitorTarget::Pid(ref pid) = target {
            self.by_target_pid
                .entry(pid.clone())
                .or_default()
                .push(ref_.clone());
        }
        self.monitors.insert(ref_, MonitorEntry { from, target });
    }

    /// Record a named-remote monitor: `from` (a local pid) monitoring the
    /// registered name `target` on the peer node `target_node`.
    ///
    /// This is the outbound form of `erlang:monitor(process, {Name, Node})`.
    /// The target node is recorded separately because `MonitorTarget::Name`
    /// carries no node field; it is consulted by `on_peer_disconnect` to fire
    /// DOWN with reason `noconnection` when `target_node` disconnects.
    pub(crate) fn add_named_on_node(
        &mut self,
        ref_: Ref,
        from: Pid,
        name: erly_symbols::Atom,
        target_node: NodeName,
    ) {
        self.by_source_pid
            .entry(from.clone())
            .or_default()
            .push(ref_.clone());
        self.named_target_node.insert(ref_.clone(), target_node);
        self.monitors.insert(
            ref_,
            MonitorEntry {
                from,
                target: MonitorTarget::Name(name),
            },
        );
    }

    /// Record a name-targeted monitor where `resolved` is the local pid the
    /// registered name currently points to.
    ///
    /// Two call sites:
    /// 1. **Inbound** `DOP_MONITOR_P` with an atom target -- `from` is a
    ///    remote pid (the peer's watcher).
    /// 2. **Outbound-local** `Node::monitor(from, MonitorTarget::Name(...))`
    ///    -- `from` is a local pid monitoring a local registered name.
    ///
    /// Both share the same OTP rule (`dist.c:2369`,
    /// `erts_whereis_name_to_id`): resolve the name to a pid at monitor
    /// creation and record the monitor on that pid. The entry keeps the
    /// `Name` target (so a DOWN carries `{Name, Node}`) but is indexed by
    /// `resolved` in `by_target_pid`, making it visible to `monitored_by`
    /// and firing on the resolved pid's death.
    pub(crate) fn add_name_targeted(
        &mut self,
        ref_: Ref,
        from: Pid,
        name: erly_symbols::Atom,
        resolved: Pid,
    ) {
        self.by_source_pid
            .entry(from.clone())
            .or_default()
            .push(ref_.clone());
        self.by_target_pid
            .entry(resolved.clone())
            .or_default()
            .push(ref_.clone());
        self.name_target_pid_by_ref.insert(ref_.clone(), resolved);
        self.monitors.insert(
            ref_,
            MonitorEntry {
                from,
                target: MonitorTarget::Name(name),
            },
        );
    }

    /// Remove a monitor by ref. Returns the entry if present.
    pub(crate) fn remove(&mut self, ref_: &Ref) -> Option<MonitorEntry> {
        self.named_target_node.remove(ref_);
        let entry = self.monitors.remove(ref_)?;
        if let Some(refs) = self.by_source_pid.get_mut(&entry.from) {
            refs.retain(|candidate| candidate != ref_);
            if refs.is_empty() {
                self.by_source_pid.remove(&entry.from);
            }
        }
        match &entry.target {
            MonitorTarget::Pid(pid) => self.remove_target_ref(pid, ref_),
            MonitorTarget::Name(_) => {
                if let Some(pid) = self.name_target_pid_by_ref.remove(ref_) {
                    self.remove_target_ref(&pid, ref_);
                }
            }
        }
        Some(entry)
    }

    fn remove_target_ref(&mut self, pid: &Pid, ref_: &Ref) {
        let remove_bucket = if let Some(refs) = self.by_target_pid.get_mut(pid) {
            refs.retain(|candidate| candidate != ref_);
            refs.is_empty()
        } else {
            false
        };
        if remove_bucket {
            self.by_target_pid.remove(pid);
        }
    }

    /// Target node for a named-remote monitor ref, if recorded.
    pub(crate) fn named_target_node(&self, ref_: &Ref) -> Option<&NodeName> {
        self.named_target_node.get(ref_)
    }

    /// Look up a monitor by ref.
    pub(crate) fn get(&self, ref_: &Ref) -> Option<&MonitorEntry> {
        self.monitors.get(ref_)
    }

    /// All monitor refs watching a specific target pid.
    pub(crate) fn refs_for_target_pid(&self, pid: &Pid) -> Vec<Ref> {
        self.by_target_pid.get(pid).cloned().unwrap_or_default()
    }

    /// Whether `pid` appears in the registry as a monitor target or source.
    /// Used by `process_info` to recognise erpc-hosted pids that carry
    /// monitors but no mailbox subscription.
    pub(crate) fn has_pid(&self, pid: &Pid) -> bool {
        if self.by_target_pid.contains_key(pid) {
            return true;
        }
        self.by_source_pid.contains_key(pid)
    }

    /// All monitor references currently tracked.
    pub(crate) fn all_refs(&self) -> Vec<Ref> {
        self.monitors.keys().cloned().collect()
    }

    /// All refs for monitors whose `from` pid is `pid` (outbound monitors).
    pub(crate) fn refs_for_source_pid(&self, pid: &Pid) -> Vec<Ref> {
        self.by_source_pid.get(pid).cloned().unwrap_or_default()
    }

    /// All `from` pids that have a monitor targeting `pid`.
    pub(crate) fn sources_for_target_pid(&self, pid: &Pid) -> Vec<Pid> {
        self.by_target_pid
            .get(pid)
            .map(|refs| {
                refs.iter()
                    .filter_map(|r| self.monitors.get(r).map(|e| e.from.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use erly_symbols::Atom;

    fn pid(id: u32) -> Pid {
        Pid::new(Atom::known("n@h"), id, 0, 1)
    }

    fn reference(id: u32) -> Ref {
        Ref::new(Atom::known("n@h"), 1, &[id]).expect("valid test ref")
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

    #[test]
    fn source_index_tracks_all_monitor_forms_and_removal() {
        let source = pid(1);
        let target = pid(2);
        let direct_ref = reference(1);
        let named_ref = reference(2);
        let mut registry = MonitorRegistry::new();

        registry.add(
            direct_ref.clone(),
            source.clone(),
            MonitorTarget::Pid(target),
        );
        registry.add_named_on_node(
            named_ref.clone(),
            source.clone(),
            Atom::known("server"),
            NodeName::parse("remote@host").expect("valid node"),
        );
        assert_eq!(
            registry.refs_for_source_pid(&source),
            vec![direct_ref.clone(), named_ref.clone()]
        );

        registry.remove(&direct_ref);
        assert_eq!(
            registry.refs_for_source_pid(&source),
            vec![named_ref.clone()]
        );
        registry.remove(&named_ref);
        assert!(registry.refs_for_source_pid(&source).is_empty());
        assert!(!registry.has_pid(&source));
    }

    #[test]
    fn named_target_index_removes_only_the_referenced_monitor() {
        let source_a = pid(1);
        let source_b = pid(2);
        let shared_target = pid(3);
        let other_target = pid(4);
        let ref_a = reference(1);
        let ref_b = reference(2);
        let ref_other = reference(3);
        let mut registry = MonitorRegistry::new();

        registry.add_name_targeted(
            ref_a.clone(),
            source_a.clone(),
            Atom::known("service"),
            shared_target.clone(),
        );
        registry.add_name_targeted(
            ref_b.clone(),
            source_b,
            Atom::known("service"),
            shared_target.clone(),
        );
        registry.add_name_targeted(
            ref_other.clone(),
            source_a,
            Atom::known("other_service"),
            other_target.clone(),
        );

        registry.remove(&ref_a);

        assert_eq!(
            registry.by_target_pid.get(&shared_target),
            Some(&vec![ref_b.clone()])
        );
        assert_eq!(
            registry.by_target_pid.get(&other_target),
            Some(&vec![ref_other.clone()])
        );
        assert!(!registry.name_target_pid_by_ref.contains_key(&ref_a));
        assert_eq!(
            registry.name_target_pid_by_ref.get(&ref_b),
            Some(&shared_target)
        );
        assert_eq!(
            registry.name_target_pid_by_ref.get(&ref_other),
            Some(&other_target)
        );
    }
}
