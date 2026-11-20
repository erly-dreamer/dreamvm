//! Typed calls from Rust into BEAM modules (`#[beam_module]`).

use core::marker::PhantomData;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab;
use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
use dreamvm_core_word::{AtomTable, NodeIdentityTable};
use erly_symbols::Atom;

use crate::core_codec::{
    BeamDecode, BeamEncode, CoreDecodeError, CoreEncodeError, TurnByteScratch, TurnDecoder,
    encode_to_detached_slab_with_node,
};
use crate::types::BeamException;

/// Why a typed import did not produce its value.
#[derive(Debug)]
pub enum ImportError {
    /// The target `M:F/A` is not exported.
    Undef {
        /// Target module.
        module: String,
        /// Target function.
        function: String,
        /// Target arity.
        arity: u32,
    },
    /// The imported MFA raised an uncaught BEAM exception.
    Raised(BeamException),
    /// The caller-supplied timeout elapsed before a reply arrived.
    Timeout,
    /// The runtime does not include a BEAM execution engine (`feature = "beam"` disabled).
    Unavailable,
    /// Encoding an import argument failed.
    Encode(CoreEncodeError),
    /// Decoding the import reply failed.
    Decode(CoreDecodeError),
    /// The call could not be dispatched onto the VM.
    Dispatch {
        /// Underlying runtime dispatch error.
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// The VM stopped before the imported call completed.
    VmStopped,
    /// The runtime returned an invalid reply envelope.
    InvalidReply,
}

impl std::fmt::Display for ImportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Undef {
                module,
                function,
                arity,
            } => write!(f, "undef: {module}:{function}/{arity} is not exported"),
            Self::Raised(exception) => write!(f, "import raised {exception}"),
            Self::Timeout => f.write_str("import timed out"),
            Self::Unavailable => {
                f.write_str("import requires a BEAM-enabled runtime (`feature = \"beam\"`)")
            }
            Self::Encode(err) => write!(f, "import argument encode failed: {err}"),
            Self::Decode(err) => write!(f, "import reply decode failed: {err}"),
            Self::Dispatch { source } => write!(f, "import dispatch failed: {source}"),
            Self::VmStopped => f.write_str("VM stopped before import completed"),
            Self::InvalidReply => f.write_str("invalid import reply"),
        }
    }
}

impl std::error::Error for ImportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Raised(exception) => Some(exception),
            Self::Encode(err) => Some(err),
            Self::Decode(err) => Some(err),
            Self::Dispatch { source } => Some(source.as_ref()),
            _ => None,
        }
    }
}

/// Compile-time MFA registration emitted by `#[beam_module]`.
#[derive(Debug, Clone, Copy)]
pub struct BeamImportRegistration {
    /// Target module name (`"Elixir.Foo"` or lowercase Erlang atom).
    pub module: &'static str,
    /// Target function name.
    pub function: &'static str,
    /// Target arity.
    pub arity: u32,
}

inventory::collect!(BeamImportRegistration);

/// Iterate every registered import (`#[beam_module]` / `#[import]`).
pub fn registered_imports() -> impl Iterator<Item = &'static BeamImportRegistration> {
    inventory::iter::<BeamImportRegistration>.into_iter()
}

/// Self-contained reply slab returned by an import host together with the VM
/// tables needed to decode atoms, resources, and identities.
pub struct ImportReply {
    /// Detached reply term slab.
    pub slab: DetachedTermSlab,
    /// Target VM atom table.
    pub atoms: Arc<AtomTable>,
    /// Optional target VM shared cold resource table.
    pub resources: Option<Arc<SharedColdResourceTable>>,
    /// Optional target VM node identity table.
    pub nodes: Option<Arc<NodeIdentityTable>>,
    /// Target VM local node atom.
    pub local_node: Atom,
    /// Target VM creation number.
    pub creation: u32,
}

impl std::fmt::Debug for ImportReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImportReply")
            .field("local_node", &self.local_node)
            .field("creation", &self.creation)
            .finish_non_exhaustive()
    }
}

/// Decode a typed return value `R` from an [`ImportReply`].
///
/// # Errors
///
/// Returns [`ImportError::Decode`] if the reply term does not match `R`.
#[doc(hidden)]
pub fn decode_import_reply<R>(reply: &ImportReply) -> Result<R, ImportError>
where
    R: for<'a> BeamDecode<'a>,
{
    let scratch = TurnByteScratch::new();
    reply
        .slab
        .with_turn_read(&[], |read, root| {
            let mut dec = TurnDecoder::new(read, &reply.atoms, &scratch)
                .with_local_node(&reply.local_node, reply.creation)
                .with_vm_arcs(&reply.atoms, reply.resources.as_ref(), reply.nodes.as_ref());
            if let Some(ref res) = reply.resources {
                dec = dec.with_shared_cold_table(res.as_ref());
            }
            if let Some(ref nodes) = reply.nodes {
                dec = dec.with_node_table(nodes.as_ref());
            }
            R::decode_beam(&dec, root)
        })
        .map_err(ImportError::Decode)
}

/// Prepared same-PID service import retaining encoded arguments without borrowing
/// the caller's callback context or local sources.
pub struct ProcessImport<T> {
    registration: &'static BeamImportRegistration,
    arguments: Vec<DetachedTermSlab>,
    _marker: PhantomData<fn() -> T>,
}

impl<T> std::fmt::Debug for ProcessImport<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessImport")
            .field("registration", &self.registration)
            .field("arity", &self.arguments.len())
            .finish()
    }
}

impl<T> ProcessImport<T> {
    /// Construct a prepared process import from encoded argument slabs.
    #[doc(hidden)]
    #[must_use]
    pub const fn new(
        registration: &'static BeamImportRegistration,
        arguments: Vec<DetachedTermSlab>,
    ) -> Self {
        Self {
            registration,
            arguments,
            _marker: PhantomData,
        }
    }

    /// Borrow the target MFA registration.
    #[must_use]
    pub const fn registration(&self) -> &'static BeamImportRegistration {
        self.registration
    }

    /// Consume into `(registration, arguments)`.
    #[must_use]
    pub fn into_parts(self) -> (&'static BeamImportRegistration, Vec<DetachedTermSlab>) {
        (self.registration, self.arguments)
    }
}

/// Encodes one borrowed import argument into a VM-bound [`DetachedTermSlab`].
pub trait ImportArgumentEncoder {
    /// Encode `value` using this host's VM atom, resource, and node tables.
    ///
    /// # Errors
    ///
    /// Returns [`ImportError`] if BEAM imports are unavailable or encoding fails.
    fn encode_import_arg<T: BeamEncode>(&self, value: &T) -> Result<DetachedTermSlab, ImportError>;
}

/// Helper for `ImportArgumentEncoder` implementations holding VM tables.
///
/// # Errors
///
/// Returns [`ImportError::Encode`] if `value` fails to encode.
pub fn encode_arg_with_vm_tables<T: BeamEncode>(
    value: &T,
    atoms: Arc<AtomTable>,
    resources: Option<Arc<SharedColdResourceTable>>,
    nodes: Option<&NodeIdentityTable>,
    local_node: &Atom,
    creation: u32,
) -> Result<DetachedTermSlab, ImportError> {
    encode_to_detached_slab_with_node(value, atoms, resources, nodes, local_node, creation)
        .map_err(ImportError::Encode)
}

/// Blocking isolated-process import host (`Node`).
pub trait BlockingImportHost: ImportArgumentEncoder {
    /// Invoke `registration` on an isolated BEAM process with `timeout`.
    ///
    /// # Errors
    ///
    /// Returns [`ImportError`] on undef, exception, timeout, or VM shutdown.
    fn invoke_import_blocking(
        &self,
        registration: &'static BeamImportRegistration,
        args: Vec<DetachedTermSlab>,
        timeout: Duration,
    ) -> Result<ImportReply, ImportError>;
}

/// Async isolated-process import host (`Node`).
pub trait AsyncImportHost: ImportArgumentEncoder {
    /// Invoke `registration` asynchronously on an isolated BEAM process with `timeout`.
    fn invoke_import_async(
        &self,
        registration: &'static BeamImportRegistration,
        args: Vec<DetachedTermSlab>,
        timeout: Duration,
    ) -> impl Future<Output = Result<ImportReply, ImportError>> + Send + '_;
}

/// Cooperative fiber isolated-process import host (`Fiber`).
pub trait FiberImportHost: ImportArgumentEncoder {
    /// Invoke `registration` from a fiber on an isolated BEAM process with `timeout`.
    ///
    /// # Errors
    ///
    /// Returns [`ImportError`] on undef, exception, timeout, or VM shutdown.
    fn invoke_import_fiber(
        &mut self,
        registration: &'static BeamImportRegistration,
        args: Vec<DetachedTermSlab>,
        timeout: Duration,
    ) -> Result<ImportReply, ImportError>;
}

/// Exclusive process context capable of preparing same-PID `#[import(process)]` calls.
pub trait PrepareProcessImportHost: ImportArgumentEncoder {
    /// Verify that this runtime supports BEAM execution before encoding arguments.
    ///
    /// # Errors
    ///
    /// Returns [`ImportError::Unavailable`] when BEAM execution is disabled.
    fn check_process_import_available(&self) -> Result<(), ImportError> {
        Ok(())
    }
}

/// Async same-PID `#[import(process)]` host (`AsyncCtx`).
pub trait AsyncProcessImportHost: PrepareProcessImportHost + Send {
    /// Execute `registration` under the caller's own PID.
    fn invoke_process_import(
        &mut self,
        registration: &'static BeamImportRegistration,
        args: Vec<DetachedTermSlab>,
    ) -> impl Future<Output = Result<ImportReply, ImportError>> + Send + '_;
}

/// Blocking OS-thread same-PID `#[import(process)]` host (`ThreadCtx`).
pub trait BlockingProcessImportHost: PrepareProcessImportHost {
    /// Execute `registration` under the caller's own PID on its OS thread.
    ///
    /// # Errors
    ///
    /// Returns [`ImportError`] on undef, exception, or VM shutdown.
    fn invoke_process_import(
        &mut self,
        registration: &'static BeamImportRegistration,
        args: Vec<DetachedTermSlab>,
    ) -> Result<ImportReply, ImportError>;
}

/// Cooperative fiber same-PID `#[import(process)]` host (`Fiber`).
pub trait FiberProcessImportHost: PrepareProcessImportHost {
    /// Execute `registration` under the fiber's own PID.
    ///
    /// # Errors
    ///
    /// Returns [`ImportError`] on undef, exception, or VM shutdown.
    fn invoke_process_import(
        &mut self,
        registration: &'static BeamImportRegistration,
        args: Vec<DetachedTermSlab>,
    ) -> Result<ImportReply, ImportError>;
}

// ---------------------------------------------------------------------------
// Boot + reload validation
// ---------------------------------------------------------------------------

/// Whether an import's target `M:F/A` is currently satisfiable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportTargetStatus {
    /// The module is loaded and exports `F/A`.
    Ok,
    /// The module is loaded but does not export `F/A`.
    MissingExport,
    /// The module is not loaded yet.
    ModuleNotLoaded,
}

/// Outcome of [`NativeImportState::validate_registered_imports`].
#[derive(Debug, Default, Clone)]
pub struct ImportBootReport {
    /// Imports whose module is loaded but whose `F/A` is missing.
    pub missing: Vec<&'static BeamImportRegistration>,
    /// Imports whose module is not loaded yet.
    pub deferred: Vec<&'static BeamImportRegistration>,
}

/// Strict import-validation failure for one module load.
#[derive(Debug, Clone)]
pub struct StrictImportViolation {
    /// Module whose attempted generation failed validation.
    pub module: String,
    /// Imported exports absent from the attempted generation.
    pub missing: Vec<&'static BeamImportRegistration>,
}

impl std::fmt::Display for StrictImportViolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "strict native import validation rejected {}: ",
            self.module
        )?;
        for (index, reg) in self.missing.iter().enumerate() {
            if index > 0 {
                f.write_str(", ")?;
            }
            write!(f, "{}:{}/{}", reg.module, reg.function, reg.arity)?;
        }
        Ok(())
    }
}

impl std::error::Error for StrictImportViolation {}

/// Mutable native-import diagnostics owned by one VM.
pub struct NativeImportState {
    dangling: Mutex<Vec<&'static BeamImportRegistration>>,
    strict: AtomicBool,
}

impl NativeImportState {
    /// Construct empty diagnostics with an explicit strict-mode posture.
    #[must_use]
    pub fn new(strict: bool) -> Self {
        Self {
            dangling: Mutex::new(Vec::new()),
            strict: AtomicBool::new(strict),
        }
    }

    /// Validate every linked import against this VM's export oracle.
    ///
    /// # Panics
    ///
    /// Panics if the internal mutex is poisoned.
    pub fn validate_registered_imports(
        &self,
        oracle: impl Fn(&str, &str, u32) -> ImportTargetStatus,
    ) -> ImportBootReport {
        self.validate_imports(registered_imports(), oracle)
    }

    fn validate_imports(
        &self,
        registrations: impl IntoIterator<Item = &'static BeamImportRegistration>,
        oracle: impl Fn(&str, &str, u32) -> ImportTargetStatus,
    ) -> ImportBootReport {
        let mut report = ImportBootReport::default();
        let mut dangling = Vec::new();
        for reg in registrations {
            match oracle(reg.module, reg.function, reg.arity) {
                ImportTargetStatus::Ok => {}
                ImportTargetStatus::MissingExport => {
                    report.missing.push(reg);
                    dangling.push(reg);
                }
                ImportTargetStatus::ModuleNotLoaded => report.deferred.push(reg),
            }
        }
        *self.dangling.lock().expect("native import state poisoned") = dangling;
        report
    }

    /// Revalidate imports targeting `module` and update this VM's diagnostics.
    pub fn revalidate_module(
        &self,
        module: &str,
        oracle: impl Fn(&str, &str, u32) -> ImportTargetStatus,
    ) -> Vec<&'static BeamImportRegistration> {
        let now_dangling = missing_for_module(module, oracle);
        self.replace_module_diagnostics(module, &now_dangling);
        now_dangling
    }

    /// Validate an attempted module generation under this VM's strict posture.
    ///
    /// # Errors
    ///
    /// Returns [`StrictImportViolation`] when strict mode is active and exports are missing.
    pub fn validate_module_reload(
        &self,
        module: &str,
        oracle: impl Fn(&str, &str, u32) -> ImportTargetStatus,
    ) -> Result<Vec<&'static BeamImportRegistration>, StrictImportViolation> {
        let now_dangling = self.check_module_reload(module, oracle)?;
        self.record_module_reload(module, &now_dangling);
        Ok(now_dangling)
    }

    /// Check an attempted generation without changing diagnostics.
    ///
    /// # Errors
    ///
    /// Returns [`StrictImportViolation`] when strict mode is active and exports are missing.
    pub fn check_module_reload(
        &self,
        module: &str,
        oracle: impl Fn(&str, &str, u32) -> ImportTargetStatus,
    ) -> Result<Vec<&'static BeamImportRegistration>, StrictImportViolation> {
        let now_dangling = missing_for_module(module, oracle);
        if self.strict_imports() && !now_dangling.is_empty() {
            return Err(StrictImportViolation {
                module: module.to_owned(),
                missing: now_dangling,
            });
        }
        Ok(now_dangling)
    }

    /// Record diagnostics for a generation already accepted by a batch load.
    pub fn record_module_reload(
        &self,
        module: &str,
        now_dangling: &[&'static BeamImportRegistration],
    ) {
        self.replace_module_diagnostics(module, now_dangling);
    }

    /// Imports currently missing from loaded modules in this VM.
    ///
    /// # Panics
    ///
    /// Panics if the internal mutex is poisoned.
    #[must_use]
    pub fn dangling_imports(&self) -> Vec<&'static BeamImportRegistration> {
        self.dangling
            .lock()
            .expect("native import state poisoned")
            .clone()
    }

    /// Copy this VM's dangling registrations for a diagnostic observation.
    ///
    /// # Errors
    ///
    /// Returns [`std::collections::TryReserveError`] on allocation refusal.
    ///
    /// # Panics
    ///
    /// Panics if the internal mutex is poisoned.
    pub fn try_dangling_imports(
        &self,
    ) -> Result<Vec<&'static BeamImportRegistration>, std::collections::TryReserveError> {
        let dangling = self.dangling.lock().expect("native import state poisoned");
        let mut snapshot = Vec::new();
        snapshot.try_reserve_exact(dangling.len())?;
        snapshot.extend(dangling.iter().copied());
        Ok(snapshot)
    }

    /// Set this VM's strict reload posture.
    pub fn set_strict_imports(&self, on: bool) {
        self.strict.store(on, Ordering::Relaxed);
    }

    /// Whether this VM refuses a module generation that breaks a linked import.
    #[must_use]
    pub fn strict_imports(&self) -> bool {
        self.strict.load(Ordering::Relaxed)
    }

    fn replace_module_diagnostics(
        &self,
        module: &str,
        now_dangling: &[&'static BeamImportRegistration],
    ) {
        let mut table = self.dangling.lock().expect("native import state poisoned");
        table.retain(|reg| reg.module != module);
        table.extend(now_dangling.iter().copied());
    }
}

impl Default for NativeImportState {
    fn default() -> Self {
        Self::new(false)
    }
}

impl ImportBootReport {
    /// Whether boot should fail: at least one target in a loaded module is missing.
    #[must_use]
    pub fn should_fail_boot(&self) -> bool {
        !self.missing.is_empty()
    }
}

fn missing_for_module(
    module: &str,
    oracle: impl Fn(&str, &str, u32) -> ImportTargetStatus,
) -> Vec<&'static BeamImportRegistration> {
    let mut now_dangling = Vec::new();
    for reg in registered_imports() {
        if reg.module != module {
            continue;
        }
        if matches!(
            oracle(reg.module, reg.function, reg.arity),
            ImportTargetStatus::MissingExport
        ) {
            now_dangling.push(reg);
        }
    }
    now_dangling
}

/// Retires one encoded import argument for generated import wrappers.
///
/// A panicking `Drop` is held in `first_panic` instead of unwinding, so the
/// wrapper can retire every argument and then re-raise the first panic with
/// [`finish_import_retirement`].
#[doc(hidden)]
pub fn retire_import_argument<T>(
    value: T,
    first_panic: &mut Option<Box<dyn std::any::Any + Send>>,
) {
    let retired = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _retired = value;
    }));
    if let Err(payload) = retired {
        first_panic.get_or_insert(payload);
    }
}

/// Re-raises the first panic [`retire_import_argument`] held, if any.
#[doc(hidden)]
pub fn finish_import_retirement(first_panic: Option<Box<dyn std::any::Any + Send>>) {
    if let Some(payload) = first_panic {
        std::panic::resume_unwind(payload);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULES_POLICY: BeamImportRegistration = BeamImportRegistration {
        module: "Elixir.Skutter.Rules",
        function: "corridor_policy",
        arity: 1,
    };
    const RULES_SPEED: BeamImportRegistration = BeamImportRegistration {
        module: "Elixir.Skutter.Rules",
        function: "speed_limit",
        arity: 1,
    };
    const ARITH_ADD: BeamImportRegistration = BeamImportRegistration {
        module: "arith",
        function: "add",
        arity: 2,
    };

    fn set() -> Vec<&'static BeamImportRegistration> {
        vec![&RULES_POLICY, &RULES_SPEED, &ARITH_ADD]
    }

    fn validate(
        regs: Vec<&'static BeamImportRegistration>,
        oracle: impl Fn(&str, &str, u32) -> ImportTargetStatus,
    ) -> ImportBootReport {
        NativeImportState::new(false).validate_imports(regs, oracle)
    }

    #[test]
    fn boot_passes_when_every_target_is_exported() {
        let report = validate(set(), |_, _, _| ImportTargetStatus::Ok);
        assert!(!report.should_fail_boot());
        assert!(report.missing.is_empty());
        assert!(report.deferred.is_empty());
    }

    #[test]
    fn boot_fails_on_a_loaded_but_missing_target() {
        let report = validate(set(), |m, f, a| match (m, f, a) {
            ("Elixir.Skutter.Rules", "corridor_policy", 1) => ImportTargetStatus::MissingExport,
            _ => ImportTargetStatus::Ok,
        });
        assert!(report.should_fail_boot());
        assert_eq!(report.missing.len(), 1);
        assert_eq!(report.missing[0].function, "corridor_policy");
    }

    #[test]
    fn boot_validation_replaces_the_dangling_table() {
        let state = NativeImportState::new(false);
        let missing = |_: &str, _: &str, _: u32| ImportTargetStatus::MissingExport;
        state.validate_imports(set(), missing);
        assert_eq!(state.dangling_imports().len(), 3);
        state.validate_imports(set(), |_, _, _| ImportTargetStatus::Ok);
        assert!(state.dangling_imports().is_empty());
    }

    #[test]
    fn boot_defers_a_not_yet_loaded_module() {
        let report = validate(set(), |m, _, _| {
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
        let report = validate(vec![&ARITH_ADD], |_, _, a| {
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
        let state = NativeImportState::new(false);
        state.replace_module_diagnostics(RULES_POLICY.module, &[&RULES_POLICY]);
        assert_eq!(state.dangling_imports().len(), 1);
        assert_eq!(state.dangling_imports()[0].function, "corridor_policy");
        state.replace_module_diagnostics(RULES_POLICY.module, &[]);
        assert!(state.dangling_imports().is_empty());
    }

    #[test]
    fn strict_flag_toggles() {
        let state = NativeImportState::new(false);
        state.set_strict_imports(true);
        assert!(state.strict_imports());
        state.set_strict_imports(false);
        assert!(!state.strict_imports());
    }
}
