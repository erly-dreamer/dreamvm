use erly_symbols::Atom;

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
    /// One entry per module that had any call-count data.
    ///
    /// Order matches the source term (cprof returns modules sorted by
    /// descending call count). For the single-module 3-tuple form,
    /// this contains exactly one entry.
    pub(crate) modules: Vec<CprofModule>,
}

impl CprofAnalysis {
    /// `AllCallCount` from the source term.
    pub fn total_call_count(&self) -> u64 {
        self.total_call_count
    }

    /// Per-module call-count entries in source-term order.
    pub fn modules(&self) -> &[CprofModule] {
        &self.modules
    }

    /// Programmatic constructor for downstream simulators / test
    /// harnesses. For parsed data, prefer [`crate::parse_bytes`] /
    /// [`crate::parse_term`].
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
    /// `saturating_sub` rather than `-`: OTP guarantees
    /// `mod_call_count >= sum(functions[*].call_count)` because `mod_call_count`
    /// is the total over every function in the module. The subtraction is safe on
    /// any analysis produced by OTP; saturation defends against fabricated
    /// `CprofAnalysis::new()` data where the invariant might not hold.
    pub fn hidden_call_count(&self) -> u64 {
        let visible: u64 = self.functions.iter().map(|f| f.call_count).sum();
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
    pub mfa: CprofMfa,
    /// Number of times this function was called while the
    /// counter was active.
    pub call_count: u64,
}

/// MFA in arity form. Source-compatible alias for [`erly_symbols::Mfa`]
/// per ADR 0019. cprof's term carries `{Module, FunctionName, Arity}` as
/// a non-negative integer; the canonical type uses `u32` for parser
/// permissiveness. `Display` formats as `module:function/arity` with
/// Erlang-convention atom quoting. `to_mfa_string()` is no longer
/// available; use `mfa.to_string()` instead.
/// Consumers can migrate to `erly_symbols::Mfa` directly.
pub use erly_symbols::Mfa as CprofMfa;
