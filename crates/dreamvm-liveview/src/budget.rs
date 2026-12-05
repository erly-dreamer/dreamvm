//! Operation-local admission for scoped projection and prepared rendering.

use std::cell::Cell;

use crate::ViewError;

/// Independent ceilings for one native input, output, or complete render phase.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Logical container nesting; list tails do not increase it.
    pub depth: usize,
    /// Scalars, containers, list cells, keys and prepared descriptor roles.
    pub nodes: usize,
    /// Largest collection admitted by the typed row protocol and by generic
    /// list values.
    pub rows: usize,
    /// Largest visible whole-byte binary before copying.
    pub binary_bytes: usize,
    /// Aggregate copied, escaped and encoded bytes.
    pub bytes: usize,
    /// Maximum candidate cohort admitted by any individual map lookup.
    pub lookup_pairs: usize,
    /// Aggregate admitted map candidate cohorts.
    pub candidate_pairs: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            depth: 16,
            nodes: 65_536,
            rows: 1024,
            binary_bytes: 65_536,
            bytes: 1_048_576,
            lookup_pairs: 4096,
            candidate_pairs: 262_144,
        }
    }
}

/// Shared candidate-pair ledger across map lookups in one phase.
#[derive(Debug)]
pub struct MapLookupBudget {
    per_lookup_limit: usize,
    aggregate_limit: usize,
    used: Cell<usize>,
}

impl MapLookupBudget {
    /// Create a fresh candidate ledger with per-lookup and aggregate ceilings.
    #[must_use]
    pub const fn new(per_lookup_limit: usize, aggregate_limit: usize) -> Self {
        Self {
            per_lookup_limit,
            aggregate_limit,
            used: Cell::new(0),
        }
    }

    /// Admit a lookup candidate cohort before inspecting candidate pairs.
    ///
    /// # Errors
    /// Returns [`ViewError::LimitExceeded`] when the per-lookup or aggregate cap is exceeded.
    pub(crate) fn admit(&self, cohort: usize) -> Result<(), ViewError> {
        if cohort > self.per_lookup_limit {
            return Err(ViewError::LimitExceeded);
        }
        let total = self
            .used
            .get()
            .checked_add(cohort)
            .ok_or(ViewError::LimitExceeded)?;
        if total > self.aggregate_limit {
            return Err(ViewError::LimitExceeded);
        }
        self.used.set(total);
        Ok(())
    }
}

/// Shared ledger for an entire native phase. Nested fields consume the same
/// counters; it is deliberately neither Clone nor Sync.
#[derive(Debug)]
pub struct ProjectionBudget {
    pub(crate) limits: Limits,
    depth: Cell<usize>,
    nodes: Cell<usize>,
    bytes: Cell<usize>,
    pub(crate) lookups: MapLookupBudget,
    ssr_static: Cell<bool>,
}

impl Default for ProjectionBudget {
    fn default() -> Self {
        Self::new(Limits::default())
    }
}

impl ProjectionBudget {
    /// Create a fresh phase ledger with explicit ceilings.
    #[must_use]
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            depth: Cell::new(0),
            nodes: Cell::new(0),
            bytes: Cell::new(0),
            lookups: MapLookupBudget::new(limits.lookup_pairs, limits.candidate_pairs),
            ssr_static: Cell::new(false),
        }
    }

    /// Whether the current render phase is a disconnected static SSR render
    /// that does not retain per-row diff baselines.
    #[inline]
    pub(crate) fn is_ssr_static(&self) -> bool {
        self.ssr_static.get()
    }

    /// Run `f` with the static SSR fast-path flag set, restoring the previous
    /// setting on return or unwind.
    pub(crate) fn with_ssr_static<R>(&self, enabled: bool, f: impl FnOnce() -> R) -> R {
        let previous = self.ssr_static.replace(enabled);
        struct Restore<'a>(&'a Cell<bool>, bool);
        impl Drop for Restore<'_> {
            fn drop(&mut self) {
                self.0.set(self.1);
            }
        }
        let _restore = Restore(&self.ssr_static, previous);
        f()
    }

    /// Charge roles before allocating or visiting them.
    ///
    /// # Errors
    /// Returns [`ViewError::LimitExceeded`] before the node ceiling or arithmetic bound is crossed.
    pub fn nodes(&self, count: usize) -> Result<(), ViewError> {
        charge(&self.nodes, count, self.limits.nodes)
    }

    /// Charge bytes before copying, escaping or constructing an encoded value.
    ///
    /// # Errors
    /// Returns [`ViewError::LimitExceeded`] before the aggregate byte ceiling is crossed.
    pub fn bytes(&self, count: usize) -> Result<(), ViewError> {
        charge(&self.bytes, count, self.limits.bytes)
    }

    /// Remaining aggregate bytes available to a before-copy binary loan.
    #[must_use]
    pub fn remaining_bytes(&self) -> usize {
        self.limits.bytes - self.bytes.get()
    }

    /// Maximum rows allowed by this phase.
    #[must_use]
    pub fn row_limit(&self) -> usize {
        self.limits.rows
    }

    /// Enter one logical container, restoring depth on success or failure.
    ///
    /// Depth is restored even when the callback fails, but the node charge and
    /// any work admitted inside the callback remain charged to the phase ledger.
    ///
    /// # Errors
    /// Returns [`ViewError::LimitExceeded`] at the logical depth/node ceiling, or the callback error.
    pub fn nested<R>(&self, f: impl FnOnce() -> Result<R, ViewError>) -> Result<R, ViewError> {
        let depth = self.depth.get();
        if depth >= self.limits.depth {
            return Err(ViewError::LimitExceeded);
        }
        self.nodes(1)?;
        self.depth.set(depth + 1);
        struct Restore<'a>(&'a Cell<usize>, usize);
        impl Drop for Restore<'_> {
            fn drop(&mut self) {
                self.0.set(self.1);
            }
        }
        let _restore = Restore(&self.depth, depth);
        f()
    }
}

fn charge(counter: &Cell<usize>, count: usize, limit: usize) -> Result<(), ViewError> {
    let total = counter
        .get()
        .checked_add(count)
        .ok_or(ViewError::LimitExceeded)?;
    if total > limit {
        return Err(ViewError::LimitExceeded);
    }
    counter.set(total);
    Ok(())
}
