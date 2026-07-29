//! `CombinedStrategy`: additive union of several discovery strategies.

use std::collections::{HashMap, HashSet, hash_map::Entry};
use std::time::Duration;

use erly_symbols::NodeName;

use crate::{DiscoveryError, DiscoveryStrategy, DiscoveryUpdate};

/// Combine several discovery strategies under **additive-union** semantics:
/// a node reported by *any* inner strategy is present, and a node is
/// `removed` only when *no* inner strategy still reports it.
///
/// The common shape this serves is a static bootstrap list *plus* a dynamic
/// source (DNS-discovered pods, EPMD names): the bootstrap nodes seed the
/// cluster while the dynamic strategy adds peers as they come up, with one
/// poll surface instead of the caller merging diffs by hand.
///
/// # Membership and diffing
///
/// Each inner strategy reports a *diff* against its own baseline, so the
/// combined strategy reconstructs each inner's absolute membership by
/// applying its `added` / `removed` across polls. Reporter counts maintain
/// the union incrementally, so a node leaves the combined `removed` set only
/// once it has fallen out of *every* inner's set; it cannot flap while one
/// strategy still sees it.
///
/// # Failure handling
///
/// A single inner poll that errors does **not** drop that inner's peers:
/// its last-known set is retained (anti-flap: a transient DNS or EPMD
/// failure should not evict nodes the source reported a moment ago), and
/// the union is computed from the still-healthy inners plus the retained
/// sets. `poll` returns an error only when **every** inner failed in the
/// same poll (nothing usable); the first error is surfaced, with the rest
/// reachable on the next interval. The trade-off is deliberate: a
/// *persistently* failing inner keeps contributing its last-known peers
/// until it recovers, favouring membership stability over promptly
/// dropping nodes a source can no longer confirm (the caller's pool
/// liveness handles genuinely-dead peers). A caller that wants
/// prompt-drop-on-failure composes the strategies itself instead.
///
/// `steady` is reported only when every inner polled successfully *and*
/// reported `steady`; any non-steady or failed inner makes the combined
/// poll non-steady (it expects to retry).
pub struct CombinedStrategy {
    inner: Vec<Box<dyn DiscoveryStrategy>>,
    /// Per-inner absolute membership, reconstructed by applying each
    /// inner's diffs. Indexed in lockstep with `inner`.
    inner_sets: Vec<HashSet<NodeName>>,
    /// Number of inner sets currently reporting each union member.
    reporter_counts: HashMap<NodeName, usize>,
}

impl CombinedStrategy {
    /// Combine `inner` strategies under additive-union semantics. An empty
    /// list is allowed; it reports an empty, `steady` membership (mirrors
    /// [`StaticStrategy`](crate::StaticStrategy)'s empty-list stance).
    pub fn new(inner: Vec<Box<dyn DiscoveryStrategy>>) -> Self {
        let inner_sets = vec![HashSet::new(); inner.len()];
        Self {
            inner,
            inner_sets,
            reporter_counts: HashMap::new(),
        }
    }

    /// The number of inner strategies.
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    /// `true` if there are no inner strategies.
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }
}

impl DiscoveryStrategy for CombinedStrategy {
    fn poll(&mut self) -> Result<DiscoveryUpdate, DiscoveryError> {
        let mut all_steady = true;
        let mut failures = 0usize;
        let mut first_err: Option<DiscoveryError> = None;
        let mut prior_presence = HashMap::new();

        for (set, strat) in self.inner_sets.iter_mut().zip(self.inner.iter_mut()) {
            match strat.poll() {
                Ok(update) => {
                    for node in update.added {
                        if set.insert(node.clone()) {
                            let was_present = self.reporter_counts.contains_key(&node);
                            prior_presence.entry(node.clone()).or_insert(was_present);
                            *self.reporter_counts.entry(node).or_insert(0) += 1;
                        }
                    }
                    for node in update.removed {
                        if set.remove(&node) {
                            let was_present = self.reporter_counts.contains_key(&node);
                            prior_presence.entry(node.clone()).or_insert(was_present);
                            match self.reporter_counts.entry(node) {
                                Entry::Occupied(mut entry) if *entry.get() > 1 => {
                                    *entry.get_mut() -= 1;
                                }
                                Entry::Occupied(entry) => {
                                    entry.remove();
                                }
                                Entry::Vacant(_) => {
                                    unreachable!("inner membership has a reporter count");
                                }
                            }
                        }
                    }
                    all_steady &= update.steady;
                }
                Err(e) => {
                    // Retain this inner's last-known set (anti-flap).
                    failures += 1;
                    all_steady = false;
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }

        // Fail loud only when every inner failed -- there is nothing usable
        // to report and the membership counts are left untouched so the next
        // successful poll diffs against the correct prior union.
        if !self.inner.is_empty() && failures == self.inner.len() {
            return Err(first_err.expect("a failure was recorded when all inners failed"));
        }

        let mut added = Vec::new();
        let mut removed = Vec::new();
        for (node, was_present) in prior_presence {
            match (was_present, self.reporter_counts.contains_key(&node)) {
                (false, true) => added.push(node),
                (true, false) => removed.push(node),
                _ => {}
            }
        }
        added.sort();
        removed.sort();
        Ok(DiscoveryUpdate {
            added,
            removed,
            steady: all_steady,
        })
    }

    fn poll_interval(&self) -> Duration {
        // Poll as often as the most frequent inner needs; an empty combined
        // never needs polling.
        self.inner
            .iter()
            .map(|s| s.poll_interval())
            .min()
            .unwrap_or(Duration::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(s: &str) -> NodeName {
        NodeName::parse(s).expect("valid node name")
    }

    /// A test inner strategy that replays a scripted queue of poll results.
    /// Each call to `poll` pops the next entry; an exhausted script repeats
    /// an empty steady update.
    struct Scripted {
        script: std::collections::VecDeque<Result<DiscoveryUpdate, DiscoveryError>>,
        interval: Duration,
    }

    impl Scripted {
        fn boxed(
            script: Vec<Result<DiscoveryUpdate, DiscoveryError>>,
            interval: Duration,
        ) -> Box<dyn DiscoveryStrategy> {
            Box::new(Self {
                script: script.into(),
                interval,
            })
        }
    }

    impl DiscoveryStrategy for Scripted {
        fn poll(&mut self) -> Result<DiscoveryUpdate, DiscoveryError> {
            self.script.pop_front().unwrap_or(Ok(DiscoveryUpdate {
                added: Vec::new(),
                removed: Vec::new(),
                steady: true,
            }))
        }
        fn poll_interval(&self) -> Duration {
            self.interval
        }
    }

    fn added(nodes: &[&str]) -> Result<DiscoveryUpdate, DiscoveryError> {
        Ok(DiscoveryUpdate {
            added: nodes.iter().map(|s| node(s)).collect(),
            removed: Vec::new(),
            steady: false,
        })
    }

    fn removed(nodes: &[&str]) -> Result<DiscoveryUpdate, DiscoveryError> {
        Ok(DiscoveryUpdate {
            added: Vec::new(),
            removed: nodes.iter().map(|s| node(s)).collect(),
            steady: false,
        })
    }

    fn err() -> Result<DiscoveryUpdate, DiscoveryError> {
        Err(DiscoveryError::Configuration {
            reason: "scripted failure".to_string(),
        })
    }

    #[test]
    fn empty_combined_reports_empty_steady() {
        let mut c = CombinedStrategy::new(vec![]);
        assert!(c.is_empty());
        assert_eq!(c.poll_interval(), Duration::MAX);
        let u = c.poll().expect("ok");
        assert!(u.is_empty());
        assert!(u.steady);
    }

    #[test]
    fn union_present_if_any_inner_reports() {
        // A reports {x}, B reports {y} -> combined adds {x, y}.
        let a = Scripted::boxed(vec![added(&["x@h"])], Duration::from_secs(5));
        let b = Scripted::boxed(vec![added(&["y@h"])], Duration::from_secs(10));
        let mut c = CombinedStrategy::new(vec![a, b]);
        let u = c.poll().expect("ok");
        assert_eq!(u.added, vec![node("x@h"), node("y@h")]);
        assert!(u.removed.is_empty());
    }

    #[test]
    fn removed_only_when_no_inner_still_reports() {
        // Both A and B report {x}. Poll 1: x added once (union dedups).
        let a = Scripted::boxed(
            vec![added(&["x@h"]), removed(&["x@h"])],
            Duration::from_secs(5),
        );
        let b = Scripted::boxed(
            vec![added(&["x@h"]), Ok(steady_empty())],
            Duration::from_secs(5),
        );
        let mut c = CombinedStrategy::new(vec![a, b]);

        let p1 = c.poll().expect("ok");
        assert_eq!(
            p1.added,
            vec![node("x@h")],
            "x added once despite two reporters"
        );
        assert!(p1.removed.is_empty());
        assert_eq!(c.reporter_counts.get(&node("x@h")), Some(&2));

        // Poll 2: A drops x, B still has x -> x stays (not removed).
        let p2 = c.poll().expect("ok");
        assert!(p2.added.is_empty());
        assert!(
            p2.removed.is_empty(),
            "x must stay while B still reports it"
        );
        assert_eq!(c.reporter_counts.get(&node("x@h")), Some(&1));
    }

    #[test]
    fn removed_when_all_inners_drop() {
        let a = Scripted::boxed(
            vec![added(&["x@h"]), removed(&["x@h"])],
            Duration::from_secs(5),
        );
        let b = Scripted::boxed(
            vec![added(&["x@h"]), removed(&["x@h"])],
            Duration::from_secs(5),
        );
        let mut c = CombinedStrategy::new(vec![a, b]);
        c.poll().expect("ok");
        let p2 = c.poll().expect("ok");
        assert!(p2.added.is_empty());
        assert_eq!(p2.removed, vec![node("x@h")], "x removed once both drop it");
    }

    #[test]
    fn partial_failure_still_flows_healthy_inner_new_nodes() {
        // Poll 1: A {x}, B {y}. Poll 2: A errors (retains x), B adds z.
        // The healthy inner's NEW node must surface in `added` even as the
        // failed inner's peer is retained -- the production anti-flap shape.
        let a = Scripted::boxed(vec![added(&["x@h"]), err()], Duration::from_secs(5));
        let b = Scripted::boxed(
            vec![added(&["y@h"]), added(&["z@h"])],
            Duration::from_secs(5),
        );
        let mut c = CombinedStrategy::new(vec![a, b]);
        c.poll().expect("ok");
        let p2 = c.poll().expect("a single failure must not fail the poll");
        assert_eq!(p2.added, vec![node("z@h")], "B's new node z must surface");
        assert!(
            p2.removed.is_empty(),
            "A's error must not evict its retained peer x"
        );
        assert!(!p2.steady, "a failed inner makes the poll non-steady");
    }

    #[test]
    fn baseline_untouched_across_all_fail_then_recovers_cleanly() {
        // Poll 1: both add {x} (baseline advances to {x}). Poll 2: both
        // error (early return, baseline NOT advanced). Poll 3: both report
        // {x} again -- because the baseline still reads {x}, the diff is
        // empty (no spurious re-add of x), proving the all-fail early return
        // left `known` untouched.
        let a = Scripted::boxed(
            vec![added(&["x@h"]), err(), added(&["x@h"])],
            Duration::from_secs(5),
        );
        let b = Scripted::boxed(
            vec![added(&["x@h"]), err(), added(&["x@h"])],
            Duration::from_secs(5),
        );
        let mut c = CombinedStrategy::new(vec![a, b]);
        let p1 = c.poll().expect("ok");
        assert_eq!(p1.added, vec![node("x@h")]);
        assert!(c.poll().is_err(), "poll 2: all inners fail");
        let p3 = c.poll().expect("poll 3 recovers");
        assert!(
            p3.added.is_empty() && p3.removed.is_empty(),
            "x must not be re-added: the all-fail poll left the baseline intact"
        );
    }

    #[test]
    fn one_inner_error_retains_its_peers_and_does_not_fail() {
        // Poll 1: both report; poll 2: A errors (keeps {x}), B steady.
        let a = Scripted::boxed(vec![added(&["x@h"]), err()], Duration::from_secs(5));
        let b = Scripted::boxed(
            vec![added(&["y@h"]), Ok(steady_empty())],
            Duration::from_secs(5),
        );
        let mut c = CombinedStrategy::new(vec![a, b]);
        c.poll().expect("ok");
        let p2 = c
            .poll()
            .expect("a single failure must not fail the combined poll");
        assert!(p2.added.is_empty());
        assert!(p2.removed.is_empty(), "A's error must not evict its peer x");
        assert!(!p2.steady, "a failed inner makes the poll non-steady");
    }

    #[test]
    fn all_inners_error_surfaces_an_error() {
        let a = Scripted::boxed(vec![err()], Duration::from_secs(5));
        let b = Scripted::boxed(vec![err()], Duration::from_secs(5));
        let mut c = CombinedStrategy::new(vec![a, b]);
        assert!(c.poll().is_err(), "all inners failing surfaces an error");
    }

    #[test]
    fn steady_only_when_all_inners_steady() {
        let a = Scripted::boxed(vec![Ok(steady_empty())], Duration::from_secs(5));
        let b = Scripted::boxed(vec![added(&["y@h"])], Duration::from_secs(5)); // steady=false
        let mut c = CombinedStrategy::new(vec![a, b]);
        let u = c.poll().expect("ok");
        assert!(
            !u.steady,
            "one non-steady inner makes the combined non-steady"
        );
    }

    #[test]
    fn poll_interval_is_the_minimum_inner_interval() {
        let a = Scripted::boxed(vec![], Duration::from_secs(30));
        let b = Scripted::boxed(vec![], Duration::from_secs(5));
        let c = CombinedStrategy::new(vec![a, b]);
        assert_eq!(c.poll_interval(), Duration::from_secs(5));
    }

    fn steady_empty() -> DiscoveryUpdate {
        DiscoveryUpdate {
            added: Vec::new(),
            removed: Vec::new(),
            steady: true,
        }
    }
}
