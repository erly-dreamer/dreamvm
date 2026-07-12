//! Typed BEAM imports: calling Erlang/Elixir from Rust (v0.8 C4,
//! `06-imports.md`; ADR 0029).
//!
//! The other direction of the boundary from the codec: the `#[beam_module]` /
//! `#[import]` macros ([`dreamvm_nif_derive`]) turn a body-less Rust signature
//! into a typed call into a BEAM MFA. Every import ALWAYS returns
//! `Result<T, ImportError<E>>` (a bare `-> T` signature expands to
//! `ImportError<`[`NoError`]`>`): the business error is matchable while one `?`
//! also propagates the infrastructure error ([`ImportError::Eval`]) -- an
//! `undef` after a stale reload, or the R6 inline-suspend fault.
//!
//! This module is the runtime the generated code lands on:
//!
//! - [`BeamImportRegistration`] -- the compile-time `{M, F, A, inline}` record
//!   each import emits as a `static` and submits to an [`inventory`] set, so the
//!   whole registered import surface is walkable at boot without a global mutex
//!   or an init call.
//! - [`ImportHost`] -- the invoke seam a call CONTEXT (the C3 `Node`, later an
//!   in-scheduler `Env` host) implements: it runs the MFA and hands back the raw
//!   outcome term. Kept `Term`-typed and `#[doc(hidden)]` (an implementor seam,
//!   like `BifProcess`); authors never name it.
//! - The boot + reload validation contract ([`validate_registered_imports`],
//!   [`revalidate_module`], the [dangling-imports table](dangling_imports),
//!   [`set_strict_imports`]) -- BEAM-parity failure (a reload can drop an
//!   export; callers get `undef` at call time) plus the tooling OTP never had.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::__private::Term;
use crate::{BeamException, ConvError};

// ---------------------------------------------------------------------------
// The uninhabited business error
// ---------------------------------------------------------------------------

/// The business-error type of an import whose Rust signature has no `Result`
/// (a bare `-> T`): the domain error cannot happen, so it is UNINHABITED. The
/// infrastructure error ([`ImportError::Eval`]) always can, which is why an
/// import still returns a `Result`. `NoError` can never be constructed, so a
/// `match` on `ImportError<NoError>` discharges the `Business` arm with
/// `match e {}`.
#[derive(Debug)]
pub enum NoError {}

impl std::fmt::Display for NoError {
    fn fmt(&self, _f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {}
    }
}

impl std::error::Error for NoError {}

// ---------------------------------------------------------------------------
// ImportError + the infra error
// ---------------------------------------------------------------------------

/// Why a typed import did not produce its value.
///
/// The composite that keeps DOMAIN errors matchable while one `?` also
/// propagates INFRASTRUCTURE failure (`06-imports.md` "the composite error is
/// load-bearing"). `Business(E)` is the imported function's own error type;
/// [`Eval`](Self::Eval) is the boundary failure that any import can hit.
#[derive(Debug)]
pub enum ImportError<E> {
    /// The imported function returned its own domain error. Matchable, so a
    /// caller can handle a `RulesError` without unwrapping infrastructure.
    Business(E),
    /// The boundary failed: the target does not exist (`undef` on a stale
    /// reload), the callee crashed, timed out, an `inline` callee suspended
    /// (R6), or the reply did not decode.
    Eval(ImportInfraError),
}

impl<E> From<ImportInfraError> for ImportError<E> {
    #[inline]
    fn from(e: ImportInfraError) -> Self {
        ImportError::Eval(e)
    }
}

impl<E: std::fmt::Display> std::fmt::Display for ImportError<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Business(error) => write!(f, "import returned a business error: {error}"),
            Self::Eval(error) => write!(f, "import failed: {error}"),
        }
    }
}

impl<E: std::error::Error + 'static> std::error::Error for ImportError<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Business(error) => Some(error),
            Self::Eval(error) => Some(error),
        }
    }
}

/// The infrastructure (boundary) failure an import call can hit, independent of
/// the imported function's own domain errors. BEAM-shaped where BEAM has a
/// shape: a missing target is `undef` (not `badfun` -- that is reserved for
/// stale captured fun VALUES), so a stale reload surfaces the ordinary
/// `{undef, [{M,F,A,..}]}` the helper's apply raises.
#[derive(Debug)]
pub enum ImportInfraError {
    /// The target `M:F/A` does not exist -- a stale reload dropped the export,
    /// or it was never exported. Surfaces the BEAM `undef` shape.
    Undef {
        /// Target module.
        module: String,
        /// Target function.
        function: String,
        /// Target arity.
        arity: u32,
    },
    /// The imported MFA raised. Class, reason, and stacktrace are preserved as
    /// BEAM values rather than flattened into a diagnostic string.
    Raised(BeamException),
    /// An `#[import(inline)]` callee tried to suspend (called `receive`, trapped)
    /// while running on the caller's own stack -- the catchable R6 fault
    /// `error:{inline_apply_suspended, MFA}`. Demote the import to eval (Rung 0).
    InlineSuspended {
        /// Target module.
        module: String,
        /// Target function.
        function: String,
        /// Target arity.
        arity: u32,
    },
    /// The caller-supplied timeout elapsed before a reply arrived.
    Timeout,
    /// The reply arrived but did not decode into the requested Rust type.
    Decode(ConvError),
    /// The call could not be dispatched onto the VM.
    Dispatch {
        /// The runtime's dispatch error.
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// The reply channel closed with no value because the VM stopped mid-call.
    Closed,
    /// The runtime returned a reply with an invalid transport shape.
    InvalidReply {
        /// The unexpected shape, rendered for diagnostics.
        detail: String,
    },
}

impl std::fmt::Display for ImportInfraError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Undef {
                module,
                function,
                arity,
            } => write!(f, "undef: {module}:{function}/{arity} is not exported"),
            Self::Raised(exception) => write!(f, "import raised {exception}"),
            Self::InlineSuspended {
                module,
                function,
                arity,
            } => write!(
                f,
                "inline_apply_suspended: {module}:{function}/{arity} suspended on \
                 the caller's stack (demote it off `inline`)"
            ),
            Self::Timeout => f.write_str("import timed out"),
            Self::Decode(e) => write!(f, "import reply decode failed: {e}"),
            Self::Dispatch { source } => write!(f, "import dispatch failed: {source}"),
            Self::Closed => f.write_str("import reply channel closed with no value"),
            Self::InvalidReply { detail } => write!(f, "invalid import reply: {detail}"),
        }
    }
}

impl std::error::Error for ImportInfraError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Raised(exception) => Some(exception),
            Self::Decode(error) => Some(error),
            Self::Dispatch { source } => Some(source.as_ref()),
            _ => None,
        }
    }
}

impl From<ConvError> for ImportInfraError {
    #[inline]
    fn from(e: ConvError) -> Self {
        ImportInfraError::Decode(e)
    }
}

// ---------------------------------------------------------------------------
// BeamImportRegistration + the inventory set
// ---------------------------------------------------------------------------

/// The compile-time registration of one import: `{module, function, arity,
/// inline}`. The `#[import]` macro emits one as a `pub static` (the call site
/// references it) and submits a copy to the [`inventory`] set so boot / reload
/// validation walks the whole registered surface with no init call.
///
/// `module` / `function` are the atoms the BEAM side is addressed by, minted
/// host-side (never from decoded input).
#[derive(Debug, Clone, Copy)]
pub struct BeamImportRegistration {
    /// The target module -- `"Elixir.Skutter.Rules"` or a lowercase Erlang atom.
    pub module: &'static str,
    /// The target function name.
    pub function: &'static str,
    /// The target arity.
    pub arity: u32,
    /// Whether this import runs inline on the caller's reductions (Rung 1) vs
    /// eval-backed on a crash-isolated helper (Rung 0, the default).
    pub inline: bool,
}

inventory::collect!(BeamImportRegistration);

/// Iterate every registered import (`#[beam_module]` / `#[import]`), in
/// unspecified order. The walk boot / reload validation and `native_info`
/// introspection run over.
pub fn registered_imports() -> impl Iterator<Item = &'static BeamImportRegistration> {
    inventory::iter::<BeamImportRegistration>.into_iter()
}

// ---------------------------------------------------------------------------
// ImportHost -- the invoke seam
// ---------------------------------------------------------------------------

/// The invoke seam a native call CONTEXT implements so the generated import
/// function can run its MFA (`06-imports.md` "the two primitives").
///
/// Implementor seam, `Term`-typed and `#[doc(hidden)]` like `BifProcess`: a call
/// context (the off-VM C3 `Node`, later an in-scheduler `Env` host) runs the MFA
/// -- eval-backed for `reg.inline == false`, inline `apply` on the caller's
/// reductions for `reg.inline == true` when the host can (an off-VM `Node` has
/// no caller process, so it evals either way and says so) -- and hands back the
/// raw outcome term. The generated function owns the encode-in / decode-out.
#[doc(hidden)]
pub trait ImportHost {
    /// Run `reg`'s MFA with the pre-encoded `args` and return the raw outcome
    /// term, or the boundary failure.
    fn invoke_import(
        &self,
        reg: &BeamImportRegistration,
        args: &[Term],
    ) -> Result<Term, ImportInfraError>;
}

/// The generated-code entry the `#[import]` macro emits its call through:
/// invoke `reg` on `host`, then decode the outcome as `T`. Keeps the generated
/// body one line and the `Term` seam out of the expansion. Not a stable API.
#[doc(hidden)]
pub fn invoke_and_decode<T: crate::Decode, H: ImportHost, E>(
    host: &H,
    reg: &BeamImportRegistration,
    args: &[Term],
) -> Result<T, ImportError<E>> {
    let outcome = host.invoke_import(reg, args)?;
    crate::TermRef::new(&outcome)
        .decode::<T>()
        .map_err(|e| ImportError::Eval(ImportInfraError::Decode(e)))
}

// ---------------------------------------------------------------------------
// Boot + reload validation
// ---------------------------------------------------------------------------

/// Whether an import's target `M:F/A` is currently satisfiable, as reported by
/// the caller's export oracle (the code server, above this layer).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportTargetStatus {
    /// The module is loaded and exports `F/A`. The import is satisfied.
    Ok,
    /// The module is loaded but does NOT export `F/A` (absent or wrong arity).
    /// A boot FAILURE; a now-missing target after a reload.
    MissingExport,
    /// The module is not loaded yet. Not an error at boot (OTP validates lazily
    /// at first load) -- warn and re-check when the module lands.
    ModuleNotLoaded,
}

/// The outcome of a boot-time import validation
/// ([`validate_registered_imports`]).
#[derive(Debug, Default, Clone)]
pub struct ImportBootReport {
    /// Imports whose module IS loaded but whose `F/A` is missing. Per
    /// `06-imports.md` boot check, a non-empty `missing` FAILS boot with the
    /// full list.
    pub missing: Vec<&'static BeamImportRegistration>,
    /// Imports whose module is not loaded yet: warn, and validate at first load.
    pub deferred: Vec<&'static BeamImportRegistration>,
}

impl ImportBootReport {
    /// Whether boot should FAIL: there is at least one target in a LOADED module
    /// that is missing (`06-imports.md` boot check).
    pub fn should_fail_boot(&self) -> bool {
        !self.missing.is_empty()
    }
}

/// Validate every registered import against `oracle` at boot (existence +
/// arity). `oracle(module, function, arity)` reports the target's current
/// status; the caller (which owns the code server) supplies it so this layer
/// needs no upward dependency.
///
/// A `missing` (loaded-but-absent) target populates the dangling table AND the
/// report's `missing` list (boot fails); a `deferred` (module-not-loaded) target
/// is warned and re-checked at its first load. On return the dangling table
/// reflects exactly the loaded-but-missing set.
pub fn validate_registered_imports(
    oracle: impl Fn(&str, &str, u32) -> ImportTargetStatus,
) -> ImportBootReport {
    let mut report = ImportBootReport::default();
    let mut dangling = Vec::new();
    for reg in registered_imports() {
        match oracle(reg.module, reg.function, reg.arity) {
            ImportTargetStatus::Ok => {}
            ImportTargetStatus::MissingExport => {
                report.missing.push(reg);
                dangling.push(reg);
            }
            ImportTargetStatus::ModuleNotLoaded => report.deferred.push(reg),
        }
    }
    *dangling_table().lock().unwrap() = dangling;
    report
}

/// Re-check the registered imports that TARGET `module` after it (re)loads (the
/// per-module reload re-check, `06-imports.md`). Cheap: only imports naming
/// `module` are touched. Returns the now-dangling subset (loaded-but-missing)
/// and updates the dangling table: a now-present target is removed, a now-missing
/// one added.
///
/// The caller decides the posture from the return value + [`strict_imports`]:
/// WARN (default -- a rolling deploy may update the caller in the same wave) or
/// REFUSE (strict). This function does neither; it only reports and records.
pub fn revalidate_module(
    module: &str,
    oracle: impl Fn(&str, &str, u32) -> ImportTargetStatus,
) -> Vec<&'static BeamImportRegistration> {
    let mut now_dangling = Vec::new();
    let mut table = dangling_table().lock().unwrap();
    for reg in registered_imports() {
        if reg.module != module {
            continue;
        }
        let missing = matches!(
            oracle(reg.module, reg.function, reg.arity),
            ImportTargetStatus::MissingExport
        );
        let in_table = table.iter().any(|r| same_target(r, reg));
        if missing {
            now_dangling.push(reg);
            if !in_table {
                table.push(reg);
            }
        } else if in_table {
            table.retain(|r| !same_target(r, reg));
        }
    }
    now_dangling
}

/// The imports whose target is CURRENTLY missing (loaded-but-absent) -- the
/// stale-imports table. The `dreamvm:native_info` read seam: "will this reload
/// break my native callers" is a queryable question, not a 3am discovery.
pub fn dangling_imports() -> Vec<&'static BeamImportRegistration> {
    dangling_table().lock().unwrap().clone()
}

fn dangling_table() -> &'static Mutex<Vec<&'static BeamImportRegistration>> {
    static TABLE: OnceLock<Mutex<Vec<&'static BeamImportRegistration>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(Vec::new()))
}

fn same_target(a: &BeamImportRegistration, b: &BeamImportRegistration) -> bool {
    a.module == b.module && a.function == b.function && a.arity == b.arity
}

// ---------------------------------------------------------------------------
// STRICT mode
// ---------------------------------------------------------------------------

fn strict_flag() -> &'static AtomicBool {
    static STRICT: OnceLock<AtomicBool> = OnceLock::new();
    STRICT.get_or_init(|| {
        // Seed from the environment so a CI/config flag needs no code change.
        let on = std::env::var("DREAM_STRICT_IMPORTS")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        AtomicBool::new(on)
    })
}

/// Set the STRICT-imports posture: when `true`, a breaking reload (a now-missing
/// import target) is REFUSED rather than warned (`06-imports.md`). Default is
/// WARN, seeded from `DREAM_STRICT_IMPORTS` (`1`/`true`).
pub fn set_strict_imports(on: bool) {
    strict_flag().store(on, Ordering::Relaxed);
}

/// Whether STRICT-imports mode is on (refuse a breaking reload vs warn).
pub fn strict_imports() -> bool {
    strict_flag().load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    // A hand-built registration set standing in for what the macro submits, so
    // the validator logic is testable without a compiled `#[beam_module]`.
    const RULES_POLICY: BeamImportRegistration = BeamImportRegistration {
        module: "Elixir.Skutter.Rules",
        function: "corridor_policy",
        arity: 1,
        inline: false,
    };
    const RULES_SPEED: BeamImportRegistration = BeamImportRegistration {
        module: "Elixir.Skutter.Rules",
        function: "speed_limit",
        arity: 1,
        inline: true,
    };
    const ARITH_ADD: BeamImportRegistration = BeamImportRegistration {
        module: "arith",
        function: "add",
        arity: 2,
        inline: false,
    };

    fn set() -> Vec<&'static BeamImportRegistration> {
        vec![&RULES_POLICY, &RULES_SPEED, &ARITH_ADD]
    }

    // Re-implement the validator loop over an explicit set (the real one walks
    // `inventory`, which cannot be populated deterministically in a unit test).
    fn validate(
        regs: &[&'static BeamImportRegistration],
        oracle: impl Fn(&str, &str, u32) -> ImportTargetStatus,
    ) -> ImportBootReport {
        let mut report = ImportBootReport::default();
        for reg in regs {
            match oracle(reg.module, reg.function, reg.arity) {
                ImportTargetStatus::Ok => {}
                ImportTargetStatus::MissingExport => report.missing.push(reg),
                ImportTargetStatus::ModuleNotLoaded => report.deferred.push(reg),
            }
        }
        report
    }

    #[test]
    fn boot_passes_when_every_target_is_exported() {
        let report = validate(&set(), |_, _, _| ImportTargetStatus::Ok);
        assert!(!report.should_fail_boot());
        assert!(report.missing.is_empty());
        assert!(report.deferred.is_empty());
    }

    #[test]
    fn boot_fails_on_a_loaded_but_missing_target() {
        // `Elixir.Skutter.Rules` is loaded but dropped `corridor_policy/1`.
        let report = validate(&set(), |m, f, a| match (m, f, a) {
            ("Elixir.Skutter.Rules", "corridor_policy", 1) => ImportTargetStatus::MissingExport,
            _ => ImportTargetStatus::Ok,
        });
        assert!(
            report.should_fail_boot(),
            "a loaded-but-missing target must fail boot"
        );
        assert_eq!(report.missing.len(), 1);
        assert_eq!(report.missing[0].function, "corridor_policy");
    }

    #[test]
    fn boot_defers_a_not_yet_loaded_module() {
        // `arith` is not loaded yet: deferred (warn), NOT a boot failure.
        let report = validate(&set(), |m, _, _| {
            if m == "arith" {
                ImportTargetStatus::ModuleNotLoaded
            } else {
                ImportTargetStatus::Ok
            }
        });
        assert!(!report.should_fail_boot());
        assert_eq!(report.deferred.len(), 1);
        assert_eq!(report.deferred[0].module, "arith");
    }

    #[test]
    fn wrong_arity_is_a_missing_export() {
        // The oracle keys on arity, so a wrong-arity target is MissingExport.
        let report = validate(&[&ARITH_ADD], |_, _, a| {
            if a == 2 {
                ImportTargetStatus::MissingExport
            } else {
                ImportTargetStatus::Ok
            }
        });
        assert!(report.should_fail_boot());
    }

    #[test]
    fn dangling_table_round_trips_add_and_clear() {
        // Directly exercise the shared table primitive the reload path drives.
        *dangling_table().lock().unwrap() = vec![&RULES_POLICY];
        assert_eq!(dangling_imports().len(), 1);
        assert_eq!(dangling_imports()[0].function, "corridor_policy");
        dangling_table().lock().unwrap().clear();
        assert!(dangling_imports().is_empty());
    }

    #[test]
    fn strict_flag_toggles() {
        let prior = strict_imports();
        set_strict_imports(true);
        assert!(strict_imports());
        set_strict_imports(false);
        assert!(!strict_imports());
        set_strict_imports(prior);
    }
}
