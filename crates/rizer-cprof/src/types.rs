use rizer_symbols::Atom;

/// A parsed cprof analysis result.
///
/// Maps to the `analyse/1` return shape:
/// `{AllCallCount, [{Mod, ModCallCount, [{MFA, Count}, ...]}, ...]}`.
///
/// `analyse/2` (single-module form) returns a
/// `{Mod, ModCallCount, FuncList}` tuple instead. The parser
/// accepts both: the 3-tuple form lifts to a single-module
/// analysis with `total_call_count == ModCallCount`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CprofAnalysis {
    /// `AllCallCount` from `analyse/1` -- sum of `ModCallCount`
    /// across every entry in `modules`.
    ///
    /// For the single-module 3-tuple form (`analyse/2`), this is set
    /// to `ModCallCount` (the only module's sum).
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

/// MFA in arity form.
///
/// cprof's term carries `{Module, FunctionName, Arity}` with arity as
/// a non-negative integer. The type uses `u32` to keep the parser
/// permissive on unusual input (Erlang arity fits in `u8` but real OTP
/// terms are small non-negative integers decoded as `u8`; storing as
/// `u32` avoids truncation surprises).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CprofMfa {
    /// The module this function belongs to.
    pub module: Atom,
    /// The function name.
    pub function: Atom,
    /// The function arity.
    pub arity: u32,
}
