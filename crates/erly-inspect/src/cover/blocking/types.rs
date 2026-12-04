//! Configuration types for `erly_inspect::cover::blocking`.
//!
//! The coverage *data model* (`CoverageSnapshot` and its sub-types) lives in
//! `erly_trace::cover` so renderers / analyzers can consume it without the
//! live stack; it is re-exported here so this crate's public surface is
//! unchanged. The configuration types below are session-construction concerns
//! specific to the live client and stay here.

use erly_symbols::Atom;

pub use crate::deps::erly_cover_types::{
    BranchCoverage, BranchKind, BranchLabel, ClauseCoverage, CoverPath, CoverageMode,
    CoverageSnapshot, FunctionCoverage, LineCoverage, ModuleCoverage,
};

/// Configuration for a [`crate::cover::blocking::CoverSession`] or
/// [`crate::cover::blocking::ClusterCoverSession`].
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
    /// Form-patch path requires `erly_companion` beam-loading helpers.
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

/// How to handle peer-side anchor installation on `begin()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnchorPolicy {
    /// Install an anchor on `begin()`; cleanup (uncover modules, drop counter
    /// arrays) runs on disconnect. Safe default.
    RequireAnchor,
    /// Install an anchor if the companion can be installed; skip otherwise.
    /// Any companion-install failure is treated as absence: the library
    /// missing, the peer's OTP outside the bundled matrix, a protocol
    /// version mismatch, or a load that did not yield a callable companion.
    /// Other errors (transport, deadline, malformed replies) still surface
    /// as typed errors. Caller accepts the risk of leaked instrumentation
    /// on crash.
    OptionalAnchor,
    /// Skip the anchor entirely. Caller manages cleanup via `end()` / `Drop`.
    NoAnchor,
}

/// Which modules to instrument.
#[derive(Debug, Clone)]
pub enum ModuleFilter {
    /// Every currently-loaded module whose name does NOT match the
    /// standard-application skip set (name equality plus the `cover_`
    /// prefix; see `is_stdlib_module`). The skip targets modules that,
    /// if instrumented, can feed counter loops or break the coverage
    /// machinery itself. This is a name heuristic, not an
    /// application-membership check: a stdlib module named differently
    /// from its application (for example `lists` in stdlib) is not
    /// matched by the skip set and IS selected for instrumentation.
    All,
    /// Instrument exactly these modules, with one exception: a module
    /// matching the instrumentation-invariant `cover_` prefix
    /// (`is_instrumentation_invariant_skip`) is dropped even here, because
    /// instrumenting the cover machinery itself breaks the cover server on
    /// every peer.
    Include(Vec<Atom>),
    /// Instrument all loaded user modules except these. As with
    /// [`ModuleFilter::Include`], a module matching the
    /// instrumentation-invariant `cover_` prefix is dropped regardless of
    /// the caller's exclusion list.
    Exclude(Vec<Atom>),
}
