//! The shared coverage data model.
//!
//! `CoverageSnapshot` and its sub-types are the typed output of a live
//! coverage capture (`erly-cover-blocking`). They live here, at a low tier, so
//! that renderers (`rizer-cover-report` in rizer-tools) and analyzers (`erly-cover-analyze`)
//! can consume the model without depending on the live client and its dist /
//! RPC / anchor stack. `erly-cover-blocking` re-exports every type defined here,
//! so its public surface is unchanged.
//!
//! This crate is layer 4 per ADR 0001 (over `erly-erl-rewrite`, layer 3,
//! which owns the `BranchLabel` / `BranchKind` identity for branch sites).
//! Sans-io per ADR 0002 (pure data; no async, no salsa).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use erly_symbols::Atom;

pub use erly_erl_rewrite::{BranchKind, BranchLabel};

/// Which instrumentation path produced a snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoverPath {
    /// OTP 27+ JIT-level instrumentation via `code:set_coverage_mode/1` etc.
    /// Cheap; no recompilation.
    Native,
    /// Rewriter + recompile + hot-load via `erly-erl-rewrite`. Universal
    /// across OTP versions; supports branches and Elixir line coverage.
    FormPatch,
    /// Prefer `Native` when the peer supports it for the requested mode;
    /// fall back to `FormPatch` otherwise. See *Path selection logic* in
    /// `docs/crates/erly-cover-blocking.md`.
    Auto,
}

/// Coverage granularity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoverageMode {
    /// Count function-level entries (native: `function` mode).
    Function,
    /// Count function-level entries with a counter (native: `function_counters`).
    FunctionCounters,
    /// Count line-level hits (native or form-patch).
    Line,
    /// Count line-level hits with a counter (native or form-patch).
    LineCounters,
    /// Count branch coverage (form-patch only; no native branch hook).
    Branch,
}

/// A point-in-time coverage snapshot from one peer.
#[derive(Debug)]
pub struct CoverageSnapshot {
    /// Per-module coverage data, one entry per instrumented module.
    pub modules: Vec<ModuleCoverage>,
    /// The coverage mode in effect when the snapshot was taken.
    pub mode: CoverageMode,
    /// The instrumentation path actually used for this session.
    pub path_used: CoverPath,
    /// Wall-clock instant when the snapshot was assembled on the Rust side.
    pub at: std::time::Instant,
}

/// Coverage data for one module.
#[derive(Debug)]
pub struct ModuleCoverage {
    /// Module atom.
    pub module: Atom,
    /// Source file path for the compiled module, as recorded by OTP's
    /// `cover.erl` state (`#main_state{compiled = [{Module, File}, ...]}`).
    /// `None` when the live wrapper did not surface a file path (e.g. the
    /// snapshot was synthesised in tests or the producer chose not to
    /// resolve it). Tool builders that drive report generation or
    /// source-line attribution should populate this from
    /// `cover:is_compiled/1` (returns `{file, File}`) when available.
    pub file: Option<String>,
    /// Per-function coverage, one entry per exported / local function.
    pub functions: Vec<FunctionCoverage>,
}

/// Coverage data for one function.
///
/// `Clone` is not derived because `branch_coverage: Vec<BranchCoverage>` and
/// [`BranchCoverage`] cannot be cloned (its `label` field uses a non-Clone type).
#[derive(Debug)]
pub struct FunctionCoverage {
    /// Function name atom.
    pub function: Atom,
    /// Function arity.
    pub arity: u32,
    /// Function-level hit indicator. `Some(true/false)` when the snapshot
    /// was taken under native `Function` or `FunctionCounters` mode (per
    /// OTP's `get_function_coverage()` BIF in
    /// `erts/emulator/beam/erl_bif_coverage.c`, which returns per-function
    /// data with no clause granularity). `None` for form-patch modes,
    /// where the per-clause `clauses` slot carries the data.
    pub hit: Option<bool>,
    /// Function-level execution count. `Some(n)` under native
    /// `FunctionCounters` mode; `None` otherwise. Mirrors the per-function
    /// `Uint` counter returned by the OTP BIF under
    /// `ERTS_COV_FUNCTION_COUNTERS`.
    pub call_count: Option<u64>,
    /// Per-clause coverage; one entry per function clause.
    pub clauses: Vec<ClauseCoverage>,
    /// Line-level coverage. Populated when mode is `Line`, `LineCounters`,
    /// or `Branch`.
    pub line_coverage: Vec<LineCoverage>,
    /// Branch coverage. Populated when mode is `Branch` (form-patch only).
    pub branch_coverage: Vec<BranchCoverage>,
}

/// Coverage data for one function clause.
#[derive(Debug, Clone)]
pub struct ClauseCoverage {
    /// Zero-based clause index within the function.
    pub clause_index: u32,
    /// Whether this clause was hit at least once.
    pub hit: bool,
    /// Execution count; `Some` when mode is `FunctionCounters` or
    /// `LineCounters`.
    pub call_count: Option<u64>,
}

/// Coverage data for one source line.
#[derive(Debug, Clone)]
pub struct LineCoverage {
    /// Source line number (1-based).
    pub line: u32,
    /// Whether the line was hit at least once.
    pub hit: bool,
    /// Execution count; `Some` when mode is `LineCounters`.
    pub call_count: Option<u64>,
}

/// Coverage data for one branch site (form-patch only).
///
/// `Clone` is not derived because [`BranchLabel`] (from `erly-erl-rewrite`)
/// does not implement `Clone`. Consumers that need to clone a `BranchCoverage`
/// can construct one from its fields.
#[derive(Debug)]
pub struct BranchCoverage {
    /// Source line of the branch node (the `case`/`if`/`receive`/`try` keyword).
    pub node_line: u32,
    /// Which arm of the branch node, and how many arms total.
    pub label: BranchLabel,
    /// What kind of branch node this arm belongs to.
    pub branch_kind: BranchKind,
    /// Compiler-synthesized arm (e.g. an Elixir `if`/`cond` else-arm).
    pub generated: bool,
    /// Whether the branch was taken at least once.
    pub hit: bool,
    /// Execution count; `Some` when the form-patch counter mode is active.
    pub call_count: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).unwrap()
    }

    #[test]
    fn function_coverage_with_hit_and_call_count_fields() {
        let fc = FunctionCoverage {
            function: atom("go"),
            arity: 0,
            hit: Some(true),
            call_count: Some(42),
            clauses: vec![],
            line_coverage: vec![],
            branch_coverage: vec![],
        };
        assert_eq!(fc.hit, Some(true));
        assert_eq!(fc.call_count, Some(42));
        // Verify the Debug impl doesn't panic (field is wired in).
        let s = format!("{fc:?}");
        assert!(s.contains("hit: Some(true)"));
        assert!(s.contains("call_count: Some(42)"));
    }

    #[test]
    fn module_coverage_with_file_field() {
        let mc = ModuleCoverage {
            module: atom("foo"),
            file: Some("src/foo.erl".to_string()),
            functions: vec![],
        };
        assert_eq!(mc.file.as_deref(), Some("src/foo.erl"));
    }

    #[test]
    fn module_coverage_file_none_by_default() {
        let mc = ModuleCoverage {
            module: atom("bar"),
            file: None,
            functions: vec![],
        };
        assert!(mc.file.is_none());
    }
}
