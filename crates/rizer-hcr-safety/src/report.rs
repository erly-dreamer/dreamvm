//! Report types: SafetyReport, Verdict, Finding, FindingKind, Severity,
//! ChangeConfidence.
//!
//! Defined here so `lib.rs` stays thin and the field-level documentation
//! sits next to the declaration. Identity types live once in
//! `rizer-symbols` per ADR 0004.

use std::collections::BTreeSet;

use rizer_symbols::{Atom, FunctionRef, ModuleRef, Pid};

// ---------------------------------------------------------------------------
// SafetyReport
// ---------------------------------------------------------------------------

/// The result of [`crate::analyze`]: a verdict plus every finding that
/// contributed to it.
///
/// `verdict` is the most-severe finding's severity, promoted to the
/// corresponding [`Verdict`] bucket. An empty `findings` vec means
/// `Verdict::Safe`.
///
/// `module` names the module under analysis. When the two input BEAMs
/// disagree on module name that disagreement is itself a finding and
/// `module` reflects the old side.
#[derive(Debug, Clone, PartialEq)]
pub struct SafetyReport {
    /// Overall verdict. Most-severe finding's severity wins.
    pub verdict: Verdict,
    /// Findings in detection order, grouped loosely by category.
    pub findings: Vec<Finding>,
    /// The module under analysis.
    pub module: ModuleRef,
}

// ---------------------------------------------------------------------------
// Verdict
// ---------------------------------------------------------------------------

/// The aggregate upgrade-safety verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Verdict {
    /// No findings rose above `Safe` severity. The upgrade is structurally
    /// sound under the inputs provided.
    Safe,
    /// At least one `Risky` finding. The upgrade may succeed but has
    /// identified hazards the operator should review.
    Risky,
    /// At least one `Unsafe` finding. The upgrade is structurally unsound;
    /// running it will plausibly crash, kill processes, or leave the cluster
    /// in an inconsistent state.
    Unsafe,
}

// ---------------------------------------------------------------------------
// Finding
// ---------------------------------------------------------------------------

/// One identified issue in the analysis.
///
/// `kind` carries the machine-routable structured data; `message` renders
/// the same information in operator-facing prose.
#[derive(Debug, Clone, PartialEq)]
pub struct Finding {
    /// Severity of this finding.
    pub severity: Severity,
    /// Structured, machine-routable classification.
    pub kind: FindingKind,
    /// Human-readable explanation of the finding.
    pub message: String,
}

// ---------------------------------------------------------------------------
// Severity
// ---------------------------------------------------------------------------

/// Per-finding severity. Ordered from least to most severe for aggregation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    /// Informational. Does not promote the verdict. Used for
    /// `CheckSkippedMissingInput` and similar housekeeping findings.
    Info,
    /// Observable difference; safe in isolation. Promotes to
    /// `Verdict::Safe` (no change to the aggregate verdict when
    /// all other findings are also `Safe` or `Info`).
    Safe,
    /// Known hazard the operator should review. Promotes to `Verdict::Risky`.
    Risky,
    /// Structural unsoundness. Promotes to `Verdict::Unsafe`.
    Unsafe,
}

// ---------------------------------------------------------------------------
// ChangeConfidence
// ---------------------------------------------------------------------------

/// Confidence level on a `GenServerStateShapeChange` finding.
///
/// The confidence levels are heuristic v0.1 buckets; tuning them requires
/// real-world false-positive / false-negative data. See the scope doc's
/// Deferred section.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ChangeConfidence {
    /// The structural-diff signal is weak (a non-state part of the
    /// gen_server callback set changed but `code_change/3` is absent).
    Low,
    /// The structural-diff signal is moderate (`init/1` body changed but
    /// no spec evidence).
    Medium,
    /// The structural-diff signal is strong (spec change + function-body
    /// change in `init/1`).
    High,
}

// ---------------------------------------------------------------------------
// ChildSpecRef
// ---------------------------------------------------------------------------

/// How an upgraded module is referenced by a supervisor child spec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChildSpecRef {
    /// The module is a child's start MFA module (the behaviour module).
    StartModule,
    /// The module appears in a child's `modules` list (release_handler
    /// code_change scope).
    ModulesList,
}

// ---------------------------------------------------------------------------
// FindingKind
// ---------------------------------------------------------------------------

/// The machine-routable classification of one finding.
///
/// Each variant corresponds to a class of issue that has a documented OTP
/// failure mode. The `message` field on [`Finding`] renders the variant's
/// data into operator-facing prose.
///
/// `SpecAmbiguous` and `CallbackSignatureChanged` each carry a
/// `FunctionSpecDiff` which is large; the size difference is accepted because
/// findings are produced once per analysis and the scope doc mandates this
/// exact field type. This mirrors the `TypeDeclDiff` precedent in
/// `rizer-spec-diff`.
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum FindingKind {
    // ----- Module identity / sanity ----------------------------------------
    /// Old and new BEAMs claim different module names. This is almost
    /// certainly an input mistake; the rest of the analysis is moot.
    ModuleNameDiffers {
        /// Module identity from the old BEAM.
        old: ModuleRef,
        /// Module identity from the new BEAM.
        new: ModuleRef,
    },

    /// A BEAM failed to parse into a `CompiledModule`. The `side` field
    /// identifies which input was unrecoverable (`"old"` or `"new"`).
    /// Triggered when `rizer_beam_diff::from_parsed_beam` returns an error,
    /// meaning the BEAM structure is corrupt enough that module identity
    /// cannot be established.
    ParseError {
        /// Which input side failed (`"old"` or `"new"`).
        side: &'static str,
        /// Underlying error detail.
        detail: String,
    },

    // ----- Spec / signature changes ----------------------------------------
    /// A function's parameter spec narrowed (the new spec accepts strictly
    /// fewer values). The BEAM emulator does not enforce specs at runtime
    /// (specs live in the `Dbgi` chunk and are consumed at compile time by
    /// Dialyzer); the operational risk is that callers relying on the
    /// broader old contract may fail if the implementation's pattern
    /// matching also narrowed, surfacing as `function_clause` from the
    /// clause-head match rather than from spec enforcement.
    ///
    /// Per-parameter identification is deferred to the `rizer-types`
    /// integration; `rizer-spec-diff`'s `ParameterNarrowed` variant does
    /// not expose a parameter index.
    SpecParameterNarrowed {
        /// The affected function.
        function: FunctionRef,
    },

    /// A function's return spec widened (the new spec produces values the
    /// old spec didn't allow). Existing callers pattern-matching narrowly on
    /// the return may fail after the upgrade.
    SpecReturnWidened {
        /// The affected function.
        function: FunctionRef,
    },

    /// The spec change is structurally complex enough that the simple
    /// subtyping predicate (rizer-spec-diff) gave up. Operator review
    /// recommended.
    ///
    /// `diff` carries the `FunctionSpecDiff` variant that triggered this
    /// finding (`Ambiguous`, `Mixed`, or `Changed { left, right }`). For
    /// `Changed`, the left/right specs are present and let a tool builder
    /// show exactly what changed. Mirrors `CallbackSignatureChanged`.
    SpecAmbiguous {
        /// The affected function.
        function: FunctionRef,
        /// The spec-diff variant that triggered this finding.
        diff: rizer_spec_diff::FunctionSpecDiff,
    },

    // ----- Export surface --------------------------------------------------
    /// A function exported in old is not exported in new. Any remote call
    /// to this function from another module will crash after the upgrade.
    ExportRemoved {
        /// The removed export.
        function: FunctionRef,
    },

    /// A function of one arity was removed and a function of the same name
    /// with a different arity was added. Likely a refactor; flagged because
    /// callers of the old arity break.
    ExportArityChanged {
        /// The function name that changed arity.
        function_name: Atom,
        /// Old arity.
        old_arity: u8,
        /// New arity.
        new_arity: u8,
    },

    // ----- Behaviour / callback surface ------------------------------------
    /// A `-callback` declaration was added on the new side. Existing
    /// implementing modules that don't define the new callback will crash
    /// when the behaviour module dispatches to it.
    CallbackAdded {
        /// The newly declared callback.
        function: FunctionRef,
    },

    /// A `-callback` declaration was removed. Implementing modules that
    /// defined it now have a dead function; not directly dangerous but
    /// worth flagging.
    CallbackRemoved {
        /// The removed callback.
        function: FunctionRef,
    },

    /// A `-callback`'s signature changed in a way that rizer-spec-diff
    /// classified as a proper subtype change.
    CallbackSignatureChanged {
        /// The affected callback.
        function: FunctionRef,
        /// The spec-level classification of the change.
        diff: rizer_spec_diff::FunctionSpecDiff,
    },

    /// A `-behaviour(M)` declaration was added or removed on the module
    /// under analysis. Adding a behaviour means new callbacks the module
    /// must implement; removing means behaviour-dispatching code in M will
    /// no longer reach this module.
    BehaviourMembershipChanged {
        /// Behaviours added on the new side.
        added: BTreeSet<Atom>,
        /// Behaviours removed on the new side.
        removed: BTreeSet<Atom>,
    },

    // ----- gen_server state-shape ------------------------------------------
    /// The module appears to be a `gen_server` and its `init/1` changed in
    /// a way that suggests the state record changed. Without a
    /// `code_change/3` callback handling the migration, processes upgraded
    /// mid-flight will crash on the first message after the upgrade.
    GenServerStateShapeChange {
        /// Whether a `code_change/3` function is present on the new side.
        has_code_change: bool,
        /// Confidence in the state-shape-change classification.
        confidence: ChangeConfidence,
    },

    // ----- Code-server-state findings (require Snapshot) ------------------
    /// Loading the new module would auto-purge running old code and kill
    /// the listed processes. `Unsafe` if the appup specified `soft_purge`;
    /// `Risky` otherwise (the operator may have intended a brutal purge).
    LoadWouldKill {
        /// Processes that would be killed.
        killed: BTreeSet<Pid>,
        /// The appup-declared pre-purge policy, if available.
        appup_pre_purge: Option<rizer_appup::PurgeKind>,
    },

    /// The appup specified `soft_purge` but the code-server snapshot shows
    /// holders that would block it. Without further action the upgrade will
    /// fail.
    SoftPurgeWouldBlock {
        /// Processes holding the old version.
        holders: BTreeSet<Pid>,
    },

    // ----- Appup vs diff alignment -----------------------------------------
    /// The appup declared an action but the diff shows nothing meaningful
    /// changed. The upgrade will perform unnecessary work.
    AppupActionWithoutDiff {
        /// A stable string tag for the instruction type.
        instruction_tag: &'static str,
    },

    /// The diff shows changes but the appup has no instruction for this
    /// module. Running the release upgrade will skip this module's update;
    /// the changes won't take effect.
    DiffWithoutAppupAction,

    /// The appup specified `{update, Mod, soft, ...}` but the diff includes
    /// a `code_change`-requiring change. Soft updates don't run
    /// `code_change/3`; this combination will leave processes in
    /// inconsistent state.
    SoftUpdateWithStateChange,

    // ----- Attribute / compile-info ----------------------------------------
    /// The `-vsn` attribute didn't change despite other observable changes.
    /// OTP's `release_handler` records `{Mod, OldVsn, NewVsn}` and passes
    /// `OldVsn` as the first argument to `code_change/3` when running an
    /// upgrade; an unchanged vsn across a real module change may cause
    /// `code_change` to misidentify the state version it is migrating
    /// from.
    UnchangedVsnWithDiff,

    /// Compile-options or compiler version changed between the two sides.
    /// Informational unless the compiler-version major skip is wide
    /// (different leading component), which is `Risky`.
    CompileEnvironmentChanged {
        /// Compiler version string from the old side, if present.
        /// Sourced from the `{version, ?COMPILER_VSN}` `CInf` entry.
        old_compiler_version: Option<String>,
        /// Compiler version string from the new side, if present.
        new_compiler_version: Option<String>,
    },

    // ----- Application / app-resource -------------------------------------
    /// The module being upgraded is declared as the application's `{mod,
    /// {Module, Args}}` callback in its `.app` resource.
    ///
    /// This is the module that OTP invokes as
    /// `Module:start(Type, Args)` to boot the application (and
    /// `Module:stop/1`, `Module:config_change/3`, `Module:prep_stop/1`
    /// when those are defined). Upgrading this module can change its
    /// `config_change/3`, `prep_stop/1`, or `start/2` behaviour across a
    /// release upgrade.
    ///
    /// Severity is `Risky` (review-this, not inherently unsafe): the
    /// finding signals that the application lifecycle callbacks of the
    /// module changed and that the operator should verify the upgrade
    /// plan accounts for this.
    ApplicationCallbackModuleUpgraded {
        /// The application name.
        app: Atom,
        /// The module name (as the BEAM atom).
        module: Atom,
    },

    // ----- Supervisor child-spec ------------------------------------------
    /// The module under upgrade is named in a supervisor's child spec --
    /// either as a child's start module or in a child's `modules` list.
    /// Risky (review-this): the upgrade touches a supervised process, so
    /// the child's restart strategy and code_change ordering are in play.
    SupervisorChildModuleUpgraded {
        /// The supervisor module whose child spec names the module.
        supervisor: Atom,
        /// The module under upgrade.
        module: Atom,
        /// How the module is referenced in the child spec.
        via: ChildSpecRef,
    },

    // ----- Meta ------------------------------------------------------------
    /// A check that requires an optional input was skipped because that
    /// input wasn't provided. Informational; surfaced once per missing input.
    CheckSkippedMissingInput {
        /// A stable human-readable label for the check that was skipped.
        check: &'static str,
        /// A stable human-readable label for the missing input.
        missing: &'static str,
    },
}
