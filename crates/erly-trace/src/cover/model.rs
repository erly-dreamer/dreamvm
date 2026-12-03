//! Typed output model for BEAM coverage captures.
//!
//! [`CoverageSnapshot`] and its sub-types describe what code ran on a
//! BEAM peer during a coverage session: per-module, per-function,
//! per-clause, per-line, and per-branch hit counts. The model lives in
//! a low-tier module of its own so that renderers, analyzers, and
//! report generators can consume it without pulling in the live client
//! (and its dist / RPC / anchor stack). The live clients in
//! `erly-inspect` re-export every type defined here, so callers of the
//! client surface keep the same type names.
//!
//! ## Quick start
//!
//! Build a snapshot by hand to see the shape. A live capture fills the
//! same struct for you:
//!
//! ```
//! use erly_trace::cover::{
//!     CoverPath, CoverageMode, CoverageSnapshot, FunctionCoverage,
//!     ModuleCoverage,
//! };
//! use erly_symbols::Atom;
//!
//! let module = ModuleCoverage {
//!     module: Atom::known("mymod"),
//!     file: Some("src/mymod.erl".to_string()),
//!     functions: vec![FunctionCoverage {
//!         function: Atom::known("go"),
//!         arity: 0,
//!         hit: Some(true),
//!         call_count: Some(3),
//!         clauses: vec![],
//!         line_coverage: vec![],
//!         branch_coverage: vec![],
//!     }],
//! };
//!
//! let snapshot = CoverageSnapshot {
//!     modules: vec![module],
//!     mode: CoverageMode::FunctionCounters,
//!     path_used: CoverPath::Native,
//!     at: std::time::SystemTime::now(),
//! };
//!
//! assert_eq!(snapshot.modules.len(), 1);
//! assert_eq!(snapshot.modules[0].functions[0].call_count, Some(3));
//! ```
//!
//! ## Background
//!
//! BEAM coverage tools (Erlang/OTP's `cover`, the native
//! `code:set_coverage_mode/1` BIFs introduced in OTP 27, and Elixir's
//! `mix_cover`) all answer the same question: which lines, functions,
//! and branches ran during a test or production run. They differ in
//! how they instrument the code and what they can count. Native mode
//! is fast and needs no recompilation, but cannot see branches. The
//! form-patch path rewrites and hot-loads instrumented modules, so it
//! can count branches and work on Elixir code. This crate carries the
//! typed result of either path; the path is recorded in [`CoverPath`]
//! and the granularity in [`CoverageMode`].
//!
//! ## Main types
//!
//! - [`CoverageSnapshot`] - the top-level point-in-time capture, one
//!   entry per instrumented module.
//! - [`ModuleCoverage`], [`FunctionCoverage`], [`ClauseCoverage`],
//!   [`LineCoverage`], [`BranchCoverage`] - per-module / per-function
//!   / per-clause / per-line / per-branch records, all with public
//!   fields.
//! - [`CoverageMode`] - the granularity a session ran in (`Function`,
//!   `FunctionCounters`, `Line`, `LineCounters`, `Branch`).
//! - [`CoverPath`] - which instrumentation path produced the snapshot
//!   (`Native`, `FormPatch`, or `Auto` to let the client choose).
//! - [`BranchLabel`] / [`BranchKind`] - re-exported from
//!   `erly-syntax`'s Erlang rewriter, the canonical home for
//!   branch-site identity.
//!
//! ## Related crates
//!
//! - `erly-inspect` - the live clients that fill a
//!   `CoverageSnapshot` from a connected BEAM peer; they re-export
//!   every type in this module.
//! - [`crate::cover::parse`] - parses OTP's on-disk `.coverdata`
//!   format written by `cover:export/1,2`. A different representation
//!   of coverage data (file bumps rather than typed snapshots).
//! - `erly-syntax` - owns the [`BranchLabel`] / [`BranchKind`]
//!   types re-exported here.
//!
//! ## Runtime stance and limitations
//!
//! Pure data types with public fields, no logic, no I/O, no async, no
//! logging. Every type is `Send + Sync + 'static`.
//!
//! There is no `serde` impl at this revision; callers work with the
//! model in-process. Add one behind an optional feature when a
//! serialization caller surfaces.

pub use erly_syntax::erl_rewrite::{BranchKind, BranchLabel};

// `ModuleCoverage::module` is an `Atom`; re-export it so callers need no
// direct `erly-symbols` dependency.
pub use erly_symbols::Atom;

/// Which instrumentation path produced a snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoverPath {
    /// OTP 27+ JIT-level instrumentation via `code:set_coverage_mode/1`
    /// and friends. Cheap; no recompilation.
    Native,
    /// Rewriter + recompile + hot-load via `erly-syntax`'s Erlang
    /// rewriter. Works
    /// across OTP versions and is the only path that supports branch
    /// coverage and Elixir line coverage.
    FormPatch,
    /// Let the client prefer [`Native`](CoverPath::Native) when the peer
    /// supports it for the requested mode, falling back to
    /// [`FormPatch`](CoverPath::FormPatch) otherwise.
    Auto,
}

/// Coverage granularity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoverageMode {
    /// Count function-level entries (native: `function` mode).
    Function,
    /// Count function-level entries with a counter (native:
    /// `function_counters`).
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
    /// Uses [`std::time::SystemTime`] so the timestamp can be
    /// correlated with system logs and peer-side timestamps. Wall
    /// time can jump (NTP steps, manual adjustment), so measuring
    /// elapsed time between two snapshots needs a monotonic clock:
    /// capture a [`std::time::Instant`] at each snapshot site and
    /// diff those, and keep `SystemTime` for correlation only.
    pub at: std::time::SystemTime,
}

/// Coverage data for one module.
#[derive(Debug)]
pub struct ModuleCoverage {
    /// Module atom.
    pub module: Atom,
    /// Source file path for the compiled module, when a producer has
    /// one.
    ///
    /// The live producers in `erly-inspect`'s cover clients leave
    /// this `None`. Populate it yourself when
    /// you are building a snapshot by hand and have a trusted source
    /// path (for example, to drive an HTML report or source-line
    /// attribution).
    pub file: Option<String>,
    /// Per-function coverage entries (one per exported / local function in
    /// function or form-patch modes; native `Line` / `LineCounters` mode
    /// emits a single module-keyed carrier entry holding all line counts).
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
    /// Populated only under the native instrumentation path:
    ///
    /// - **`Function` mode**: OTP reports a boolean per function; Rust
    ///   stores it as `Some(true)` / `Some(false)`.
    /// - **`FunctionCounters` mode**: OTP reports an integer count per
    ///   function; Rust derives `hit = count > 0` and stores the count
    ///   in [`call_count`](Self::call_count). Counts above OTP's
    ///   small-integer ceiling have already been clamped by the BIF.
    /// - **Form-patch path**: `None`; per-clause data lives in
    ///   [`clauses`](Self::clauses).
    pub hit: Option<bool>,
    /// Function-level execution count.
    ///
    /// `Some(n)` under native `FunctionCounters` mode, where `n` is the
    /// OTP-reported count after the BIF clamps the underlying counter
    /// to its small-integer ceiling. `None` under native `Function`
    /// mode (wire format is boolean) and on the form-patch path
    /// ([`clauses`](Self::clauses) carries per-clause counts there).
    pub call_count: Option<u64>,
    /// Per-clause coverage; one entry per function clause.
    pub clauses: Vec<ClauseCoverage>,
    /// Line-level coverage.
    ///
    /// Populated when mode is `Line` or `LineCounters`. Under
    /// `Branch` (form-patch) the branch adapter emits
    /// [`branch_coverage`](Self::branch_coverage) and leaves this
    /// empty: branch instrumentation does not produce per-line rows.
    pub line_coverage: Vec<LineCoverage>,
    /// Branch coverage. Populated when mode is `Branch` (form-patch
    /// only).
    pub branch_coverage: Vec<BranchCoverage>,
}

/// Coverage data for one function clause.
#[derive(Debug, Clone)]
pub struct ClauseCoverage {
    /// Zero-based clause index within the function.
    pub clause_index: u32,
    /// Whether this clause was hit at least once.
    pub hit: bool,
    /// Execution count; `Some` when the form-patch path runs in
    /// `FunctionCounters` mode.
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
    /// Source line of the branch node (the `case`/`if`/`receive`/`try`
    /// keyword).
    pub node_line: u32,
    /// Which arm of the branch node, and how many arms total.
    pub label: BranchLabel,
    /// What kind of branch node this arm belongs to.
    pub branch_kind: BranchKind,
    /// Compiler-synthesized arm (for example, an Elixir `if`/`cond`
    /// else-arm).
    pub generated: bool,
    /// Whether the branch was taken at least once.
    pub hit: bool,
    /// Execution count; `Some(n)` on the form-patch branch path because
    /// the instrumentation always uses `counters:add`. `None` appears
    /// only in manually constructed snapshots such as tests.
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
