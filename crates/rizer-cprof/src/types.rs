use std::fmt;

use rizer_symbols::{Atom, push_atom_name};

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

impl CprofMfa {
    /// Format as `module:function/arity` (cprof-printed shape). Atom names
    /// are single-quoted when they contain non-bare characters, per Erlang
    /// convention, delegating to [`rizer_symbols::push_atom_name`].
    pub fn to_mfa_string(&self) -> String {
        let mut out = String::new();
        push_atom_name(&mut out, self.module.as_str());
        out.push(':');
        push_atom_name(&mut out, self.function.as_str());
        out.push('/');
        out.push_str(&self.arity.to_string());
        out
    }
}

impl fmt::Display for CprofMfa {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_mfa_string())
    }
}
