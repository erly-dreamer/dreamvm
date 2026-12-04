//! Public value types: [`CprofAnalysis`], [`CprofModule`],
//! [`CprofFunction`]. MFA values are [`erly_symbols::Mfa`].

use erly_symbols::{Atom, Mfa};

/// A parsed cprof analysis result.
///
/// Maps to the aggregate `analyse/0` / `analyse(Limit)` return shape:
/// `{AllCallCount, [{Mod, ModCallCount, [{MFA, Count}, ...]}, ...]}`.
///
/// `analyse(Mod)` and `analyse(Mod, Limit)` return a
/// `{Mod, ModCallCount, FuncList}` tuple instead. The parser
/// accepts both: the 3-tuple form lifts to a single-module
/// analysis with `total_call_count == ModCallCount`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CprofAnalysis {
    /// `AllCallCount` from the aggregate form, the sum of `ModCallCount`
    /// across every entry in `modules`.
    ///
    /// For the single-module 3-tuple form, this is set to
    /// `ModCallCount` (the only module's sum).
    pub(crate) total_call_count: u64,
    pub(crate) modules: Vec<CprofModule>,
}

impl CprofAnalysis {
    /// The total call count: `AllCallCount` from the aggregate source
    /// form, `ModCallCount` lifted from the single-module form, or the
    /// caller-supplied total from [`CprofAnalysis::new`].
    pub fn total_call_count(&self) -> u64 {
        self.total_call_count
    }

    /// One entry per module in the analysis.
    ///
    /// Aggregate form: cprof itself filters the result to modules
    /// with a positive call count (cprof.erl `analyse(Limit)`), so
    /// zero-count modules never appear there. Single-module form:
    /// exactly one entry, even when its call count is zero. Order
    /// matches the source term (cprof returns modules sorted by
    /// descending call count).
    pub fn modules(&self) -> &[CprofModule] {
        &self.modules
    }

    /// Programmatic constructor for downstream simulators / test
    /// harnesses. For parsed data, prefer [`crate::cprof::parse_bytes`] /
    /// [`crate::cprof::parse_term`].
    pub fn new(total_call_count: u64, modules: Vec<CprofModule>) -> Self {
        Self {
            total_call_count,
            modules,
        }
    }
}

impl CprofModule {
    /// Calls attributed to functions filtered out by `cprof:analyse(_, Limit)`.
    ///
    /// Computed as `mod_call_count - sum(functions[*].call_count)`. Returns `0`
    /// when no filtering occurred (i.e. when `Limit = 0` or all functions
    /// survived the filter).
    ///
    /// OTP guarantees `mod_call_count >= sum(functions[*].call_count)` because
    /// `mod_call_count` is the total over every function in the module
    /// (cprof.erl `analyse/2` sums before the `Limit` filter), and the parser
    /// rejects terms that violate it. Saturation defends against fabricated
    /// [`CprofAnalysis::new()`] data where the invariant might not hold: the
    /// visible sum and the subtraction both saturate instead of overflowing.
    pub fn hidden_call_count(&self) -> u64 {
        let visible = self
            .functions
            .iter()
            .map(|f| f.call_count)
            .fold(0u64, u64::saturating_add);
        self.mod_call_count.saturating_sub(visible)
    }
}

/// One module's call-count entry.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CprofModule {
    /// Module name as the source term carried it.
    pub module: Atom,
    /// Sum of call counts across every function defined in the
    /// module, including those filtered out by `Limit`. May be
    /// strictly greater than the sum of `func.call_count` when
    /// `analyse/_, Limit > 1` was used.
    pub mod_call_count: u64,
    /// Per-function entries that survived the `Limit` filter.
    ///
    /// Order matches the source term (descending call count).
    pub functions: Vec<CprofFunction>,
}

/// One function's call-count entry.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CprofFunction {
    /// MFA in arity form. cprof always supplies arity (it
    /// instruments at the BEAM-function level via call-count
    /// breakpoints).
    pub mfa: Mfa,
    /// Number of times this function was called while the
    /// counter was active.
    pub call_count: u64,
}
