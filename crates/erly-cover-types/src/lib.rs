//! The shared coverage data model.
//!
//! `CoverageSnapshot` and its sub-types are the typed output of a live
//! coverage capture (`erly-cover-blocking`). They live here, at a low tier, so
//! that higher-layer renderers and analyzers (`erly-cover-analyze`)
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
    /// Wall-clock time when the snapshot was assembled on the Rust side.
    ///
    /// Uses [`std::time::SystemTime`] so the timestamp can be correlated with
    /// system logs and peer-side timestamps. Monotonic timing (e.g. elapsed
    /// duration between two snapshots) requires capturing `SystemTime::now()`
    /// at both snapshot sites and computing the difference.
    pub at: std::time::SystemTime,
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
#[derive(Debug, Clone)]
pub struct FunctionCoverage {
    /// Function name atom.
    pub function: Atom,
    /// Function arity.
    pub arity: u32,
    /// Function-level hit indicator.
    ///
    /// - **Native `Function` mode** (`ERTS_COV_FUNCTION`,
    ///   `erts/emulator/beam/erl_bif_coverage.c:174-199`): OTP returns a
    ///   boolean per function (`p[i] ? am_true : am_false`). Rust maps it
    ///   directly to `Some(true)` / `Some(false)`.
    /// - **Native `FunctionCounters` mode** (`ERTS_COV_FUNCTION_COUNTERS`,
    ///   `erts/emulator/beam/erl_bif_coverage.c:201-227`): OTP returns an
    ///   integer count per function (`make_small(MIN(p[i], MAX_SMALL))`).
    ///   Rust derives `hit = count > 0` and preserves the raw count in
    ///   `call_count`.
    /// - **Form-patch path**: `None`; per-clause data is in `clauses`.
    pub hit: Option<bool>,
    /// Function-level execution count.
    ///
    /// `Some(n)` under native `FunctionCounters` mode (count derived from
    /// the OTP BIF's `Uint` counter). `None` under native `Function` mode
    /// (wire format is boolean) and on the form-patch path (per-clause
    /// `ClauseCoverage::call_count` carries the data there instead).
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
#[derive(Debug, Clone)]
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
    /// Execution count; `Some(n)` on the form-patch branch path (the
    /// form-patch instrumentation always uses `counters:add` so the raw
    /// count is always available). `None` only when the producer did not
    /// populate it (e.g. a snapshot synthesised in tests or a future path
    /// that does not track counts).
    pub call_count: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn function_coverage_with_hit_and_call_count_fields() {
        let fc = FunctionCoverage {
            function: Atom::known("go"),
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
            module: Atom::known("foo"),
            file: Some("src/foo.erl".to_string()),
            functions: vec![],
        };
        assert_eq!(mc.file.as_deref(), Some("src/foo.erl"));
    }

    #[test]
    fn module_coverage_file_none_by_default() {
        let mc = ModuleCoverage {
            module: Atom::known("bar"),
            file: None,
            functions: vec![],
        };
        assert!(mc.file.is_none());
    }

    #[test]
    fn function_coverage_is_clone() {
        // BranchLabel and BranchKind both derive Clone+Copy; FunctionCoverage
        // must be Clone (the prior "not Clone because BranchLabel isn't Clone"
        // doc was wrong).
        let fc = FunctionCoverage {
            function: Atom::known("go"),
            arity: 0,
            hit: Some(false),
            call_count: None,
            clauses: vec![],
            line_coverage: vec![],
            branch_coverage: vec![BranchCoverage {
                node_line: 5,
                label: BranchLabel::Clause { index: 0, total: 2 },
                branch_kind: BranchKind::Case,
                generated: false,
                hit: false,
                call_count: Some(0),
            }],
        };
        let cloned = fc.clone();
        assert_eq!(cloned.branch_coverage.len(), 1);
        assert_eq!(cloned.branch_coverage[0].call_count, Some(0));
    }

    #[test]
    fn branch_coverage_is_clone() {
        let bc = BranchCoverage {
            node_line: 10,
            label: BranchLabel::Clause { index: 1, total: 3 },
            branch_kind: BranchKind::If,
            generated: false,
            hit: true,
            call_count: Some(7),
        };
        let cloned = bc.clone();
        assert_eq!(cloned.node_line, 10);
        assert_eq!(cloned.call_count, Some(7));
    }
}
