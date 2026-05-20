//! Public data types for `rizer-cover-live`.

use rizer_symbols::Atom;

pub use rizer_erl_rewrite::{BranchKind, BranchLabel};

// ---------------------------------------------------------------------------
// Configuration types
// ---------------------------------------------------------------------------

/// Configuration for a [`crate::CoverSession`] or
/// [`crate::ClusterCoverSession`].
#[derive(Debug, Clone)]
pub struct CoverConfig {
    /// Which instrumentation path to use.
    pub path: CoverPath,
    /// Which granularity of coverage data to collect.
    pub mode: CoverageMode,
    /// How to handle peer-side anchor installation.
    pub anchor_policy: AnchorPolicy,
    /// Which modules to instrument.
    pub module_filter: ModuleFilter,
    /// Form-patch path requires `rizer_companion` beam-loading helpers.
    /// When `true`, `begin()` fails fast if the companion library is absent on
    /// the peer rather than partially proceeding. Ignored on the native path.
    pub companion_required_for_form_patch: bool,
}

impl Default for CoverConfig {
    fn default() -> Self {
        Self {
            path: CoverPath::Auto,
            mode: CoverageMode::Function,
            anchor_policy: AnchorPolicy::RequireAnchor,
            module_filter: ModuleFilter::All,
            companion_required_for_form_patch: true,
        }
    }
}

/// Which instrumentation path the session uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoverPath {
    /// OTP 27+ JIT-level instrumentation via `code:set_coverage_mode/1` etc.
    /// Cheap; no recompilation.
    Native,
    /// Rewriter + recompile + hot-load via `rizer-erl-rewrite`. Universal
    /// across OTP versions; supports branches and Elixir line coverage.
    FormPatch,
    /// Prefer `Native` when the peer supports it for the requested mode;
    /// fall back to `FormPatch` otherwise. See *Path selection logic* in
    /// `docs/crates/rizer-cover-live.md`.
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

/// How to handle peer-side anchor installation on `begin()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnchorPolicy {
    /// Install an anchor on `begin()`; cleanup (uncover modules, drop counter
    /// arrays) runs on disconnect. Safe default.
    RequireAnchor,
    /// Install an anchor if the companion library is present; skip otherwise.
    /// Consumer accepts the risk of leaked instrumentation on crash.
    OptionalAnchor,
    /// Skip the anchor entirely. Consumer manages cleanup via `end()` / `Drop`.
    NoAnchor,
}

/// Which modules to instrument.
#[derive(Debug, Clone)]
pub enum ModuleFilter {
    /// All currently-loaded user modules, skipping kernel / stdlib / cover
    /// machinery. See `crate::native::STDLIB_SKIP_SET` for the full list.
    All,
    /// Instrument exactly these modules.
    Include(Vec<Atom>),
    /// Instrument all loaded user modules except these.
    Exclude(Vec<Atom>),
}

// ---------------------------------------------------------------------------
// Snapshot types
// ---------------------------------------------------------------------------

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
/// `Clone` is not derived because [`BranchLabel`] (from `rizer-erl-rewrite`)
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
