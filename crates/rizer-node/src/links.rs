//! Link and monitor registries.

use std::collections::{HashMap, HashSet};

use rizer_symbols::{Pid, Ref};

use rizer_erldist::MonitorTarget;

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
}

impl MonitorRegistry {
    pub(crate) fn new() -> Self {
        Self {
            monitors: HashMap::new(),
            by_target_pid: HashMap::new(),
        }
    }

    /// Record a monitor from `from` watching `target` identified by `ref_`.
    pub(crate) fn add(&mut self, ref_: Ref, from: Pid, target: MonitorTarget) {
        if let MonitorTarget::Pid(ref pid) = target {
            self.by_target_pid
                .entry(pid.clone())
                .or_default()
                .push(ref_.clone());
        }
        self.monitors.insert(ref_, MonitorEntry { from, target });
    }

    /// Remove a monitor by ref. Returns the entry if present.
    pub(crate) fn remove(&mut self, ref_: &Ref) -> Option<MonitorEntry> {
        let entry = self.monitors.remove(ref_)?;
        if let MonitorTarget::Pid(ref pid) = entry.target
            && let Some(refs) = self.by_target_pid.get_mut(pid)
        {
            refs.retain(|r| r != ref_);
            if refs.is_empty() {
                self.by_target_pid.remove(pid);
            }
        }
        Some(entry)
    }

    /// Look up a monitor by ref.
    pub(crate) fn get(&self, ref_: &Ref) -> Option<&MonitorEntry> {
        self.monitors.get(ref_)
    }

    /// All monitor refs watching a specific target pid.
    pub(crate) fn refs_for_target_pid(&self, pid: &Pid) -> Vec<Ref> {
        self.by_target_pid.get(pid).cloned().unwrap_or_default()
    }

    /// Remove all monitors whose `from` pid is `pid`. Returns the removed refs.
    #[allow(dead_code)]
    pub(crate) fn remove_all_from(&mut self, pid: &Pid) -> Vec<(Ref, MonitorEntry)> {
        let refs_to_remove: Vec<Ref> = self
            .monitors
            .iter()
            .filter(|(_, e)| &e.from == pid)
            .map(|(r, _)| r.clone())
            .collect();
        refs_to_remove
            .into_iter()
            .filter_map(|r| self.remove(&r).map(|e| (r, e)))
            .collect()
    }

    /// All monitor references currently tracked.
    pub(crate) fn all_refs(&self) -> Vec<Ref> {
        self.monitors.keys().cloned().collect()
    }

    /// All refs for monitors whose `from` pid is `pid` (outbound monitors).
    pub(crate) fn refs_for_source_pid(&self, pid: &Pid) -> Vec<Ref> {
        self.monitors
            .iter()
            .filter(|(_, e)| &e.from == pid)
            .map(|(r, _)| r.clone())
            .collect()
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
