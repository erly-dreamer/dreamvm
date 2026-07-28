//! `StaticStrategy`: a fixed list of nodes from configuration.

use std::collections::HashSet;
use std::time::Duration;

use erly_symbols::NodeName;

use crate::{DiscoveryError, DiscoveryStrategy, DiscoveryUpdate};

/// A fixed list of nodes from configuration.
///
/// Emits the full list as `added` on the first poll, then `steady = true`
/// with empty `added` / `removed` on every subsequent poll. An empty list at
/// construction is allowed: a deployment with no peers yet emits an empty
/// update with `steady = true` on the first poll.
#[derive(Debug)]
pub struct StaticStrategy {
    nodes: Vec<NodeName>,
    emitted: bool,
}

impl StaticStrategy {
    /// Construct a static strategy over a fixed node list.
    pub fn new(mut nodes: Vec<NodeName>) -> Self {
        let mut seen = HashSet::new();
        nodes.retain(|node| seen.insert(node.clone()));
        Self {
            nodes,
            emitted: false,
        }
    }
}

impl DiscoveryStrategy for StaticStrategy {
    fn poll(&mut self) -> Result<DiscoveryUpdate, DiscoveryError> {
        if self.emitted {
            return Ok(DiscoveryUpdate {
                added: Vec::new(),
                removed: Vec::new(),
                steady: true,
            });
        }
        self.emitted = true;
        Ok(DiscoveryUpdate {
            added: self.nodes.clone(),
            removed: Vec::new(),
            steady: true,
        })
    }

    fn poll_interval(&self) -> Duration {
        if self.emitted {
            Duration::MAX
        } else {
            Duration::ZERO
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(s: &str) -> NodeName {
        NodeName::parse(s).expect("valid node name")
    }

    #[test]
    fn empty_list_first_poll_is_steady_with_empty_diff() {
        let mut s = StaticStrategy::new(vec![]);
        assert_eq!(s.poll_interval(), Duration::ZERO);
        let u = s.poll().expect("ok");
        assert!(u.added.is_empty());
        assert!(u.removed.is_empty());
        assert!(u.steady);
        assert_eq!(s.poll_interval(), Duration::MAX);
    }

    #[test]
    fn first_poll_emits_full_list_then_steady() {
        let nodes = vec![node("a@host"), node("b@host")];
        let mut s = StaticStrategy::new(nodes.clone());
        let first = s.poll().expect("ok");
        assert_eq!(first.added, nodes);
        assert!(first.removed.is_empty());
        assert!(first.steady);
        // Subsequent polls return empty diffs.
        let second = s.poll().expect("ok");
        assert!(second.added.is_empty());
        assert!(second.removed.is_empty());
        assert!(second.steady);
    }

    #[test]
    fn first_poll_deduplicates_nodes_in_input_order() {
        let a = node("a@host");
        let b = node("b@host");
        let mut strategy = StaticStrategy::new(vec![a.clone(), b.clone(), a.clone(), b.clone()]);
        let first = strategy.poll().expect("ok");
        assert_eq!(first.added, vec![a, b]);
    }
}
