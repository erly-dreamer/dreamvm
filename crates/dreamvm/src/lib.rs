//! Assemble and run BEAM bytecode.
//!
//! [`Vm`] loads `.beam` modules and drives their exported functions. Use
//! [`Vm::call`] for a single synchronous process, or [`Vm::run_scheduled`] for
//! code that spawns processes or exchanges messages through mailboxes.
//!
//! # Quick start
//!
//! ```rust,no_run
//! use dreamvm::{OwnedTerm, Vm};
//!
//! let mut vm = Vm::new();
//! vm.load("factorial.beam").unwrap();
//! // Synchronous, single-process execution.
//! let _result = vm
//!     .call("factorial", "fact", &[OwnedTerm::portable_small(20).unwrap()])
//!     .unwrap();
//!
//! // Scheduled execution supports spawn, send, and receive.
//! vm.load("ring.beam").unwrap();
//! let _result = vm
//!     .run_scheduled(
//!         "ring",
//!         "run",
//!         &[
//!             OwnedTerm::portable_small(100).unwrap(),
//!             OwnedTerm::portable_small(1000).unwrap(),
//!         ],
//!     )
//!     .unwrap();
//! ```
//!
//! # Background
//!
//! This crate is the assembled VM: it wires the loader, IR lowering, the
//! interpreter, the scheduler, and the complete built-in-function (BIF) table
//! into one runnable handle. Most applications should use `dreamvm-native`
//! instead. That facade adds lifecycle management, typed messaging, native
//! services, process handles, and graceful shutdown on top of this crate. Use
//! `dreamvm::Vm` directly for one-shot bytecode execution, runtime tests, or
//! low-level embedding where you do not need those extras.
//!
//! # Main entry points
//!
//! - [`Vm`] owns the atom table, loaded modules, BIF table, and runtime.
//! - [`Vm::load`] and [`Vm::load_bytes`] parse and register a `.beam` module.
//! - [`Vm::call`] runs one exported function as a single process.
//! - [`Vm::run_scheduled`] spawns an entry process and drives the scheduler
//!   until it returns.
//! - [`Vm::configure_code_path`] supplies directories and embedded archives
//!   for lazy cross-module loading.
//! - [`build_bif_table`] assembles the merged BIF dispatch table.
//! - [`VmError`] is the error type returned by loading and execution.
//!
//! # Related crates
//!
//! - `dreamvm-native`: the facade most applications depend on.
//! - `dreamvm-sched`, `dreamvm-interp`, `dreamvm-loader`, `dreamvm-ir`, and
//!   `dreamvm-code-server`: the runtime components this crate assembles.
//! - `dreamvm-host-runtime`: builds a persistent scheduler from the same image
//!   without constructing the synchronous VM.
//!
//! # Runtime stance and limitations
//!
//! [`Vm::call`] and [`Vm::run_scheduled`] wait synchronously for a scoped BEAM
//! execution thread. That thread enters the VM's private Tokio runtime; a
//! second scoped thread drives the same runtime so trapped I/O and host workers
//! can make progress. Both threads finish before the call returns. This crate
//! starts no persistent scheduler. It does not start a distributed node,
//! supervise processes, or provide graceful shutdown; those belong to
//! `dreamvm-native` and `dreamvm-host-runtime`.
//!
//! The default build uses the selected process heap and safe collector. The
//! runtime exposes interpreted execution. Native object inspection remains a
//! separate tooling surface and supplies no generated execution entry.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

pub use dreamvm_atom_table::{AtomLimit, AtomLimitError};
pub use dreamvm_code_server::CodePath;
pub use dreamvm_error::Class;

pub use dreamvm_term::AtomIndex;
pub use dreamvm_term::OwnedTerm;

pub mod core_vm;

pub use core_vm::{
    CoreBootAction, CoreExecOutcome, CoreJitBackend, CoreMemorySnapshot, CoreVm, CoreVmConfig,
    CoreVmError, retain_core_bif_registrations,
};

pub use erly_etf::Term as EtfTerm;

/// An owned event returned by the VM-local logging observation seam.
#[doc(hidden)]
pub use dreamvm_logging::LogEvent;

/// Heap-independent value returned by the low-level execution facade.
///
/// The scheduler returns an exact immutable heap-independent owner after
/// teardown, so no resident execution word escapes the call.
pub type VmRunValue = dreamvm_sched::SchedulerRunValue;

/// Reviewed BIF-cost replacements embedded in production executables.
///
/// No rows have been accepted yet. Keeping the production value explicit
/// makes table construction complete without implying that a calibration
/// artifact or runtime override exists.
const EMBEDDED_BIF_COST_OVERLAY: dreamvm_bif_traits::EmbeddedBifCostOverlay =
    dreamvm_bif_traits::EmbeddedBifCostOverlay::EMPTY;

/// Build the full merged BIF dispatch table.
///
/// The table starts with active lexical inventory registrations linked into
/// the executable. The link anchors retain their providers. Stateful
/// operations such as ETS and code loading use their owning runtime contexts.
pub fn build_bif_table() -> dreamvm_bif_erlang::BifTable {
    build_bif_table_with_capabilities(&[])
}

/// Build the BIF table admitting the unconditional BIFs plus every
/// capability-gated BIF whose tag is in `capabilities`.
///
/// A production table passes `&[]`, so it carries no capability-tagged BIF
/// (such as the `dreamvm_test` veneer). A test-capability VM passes its
/// construction-time capability set.
pub fn build_bif_table_with_capabilities(capabilities: &[&str]) -> dreamvm_bif_erlang::BifTable {
    build_bif_table_with_capabilities_and_cost_overlay(capabilities, EMBEDDED_BIF_COST_OVERLAY)
}

fn build_bif_table_with_capabilities_and_cost_overlay(
    capabilities: &[&str],
    cost_overlay: dreamvm_bif_traits::EmbeddedBifCostOverlay,
) -> dreamvm_bif_erlang::BifTable {
    let _process_inventory_link_anchor =
        dreamvm_bif_erlang::process::selected_process_bif_link_anchor();

    let _stateless_inventory_link_anchors = (
        dreamvm_bif_asn1::selected_stateless_bif_link_anchor(),
        dreamvm_bif_crypto::selected_stateless_bif_link_anchor(),
        dreamvm_bif_erlang::selected_stateless_bif_link_anchor(),
        dreamvm_bif_file::selected_stateless_bif_link_anchor(),
        dreamvm_bif_jiffy::selected_stateless_bif_link_anchor(),
        dreamvm_bif_lists::selected_stateless_bif_link_anchor(),
        dreamvm_bif_maps::selected_stateless_bif_link_anchor(),
        dreamvm_bif_password::selected_stateless_bif_link_anchor(),
        dreamvm_bif_zstd::selected_stateless_bif_link_anchor(),
        dreamvm_logging::selected_stateless_bif_link_anchor(),
        dreamvm_persistent_term::BIF_REGISTRY.len(),
    );

    // BifTable::with_capabilities walks inventory::iter() to collect lexical
    // BIFs submitted by #[bif] in linked crates, filtered to the enabled
    // capability set.
    let mut table = dreamvm_bif_erlang::BifTable::with_capabilities_and_cost_overlay(
        capabilities,
        cost_overlay,
    );

    // Populate the resolver-only index so that BifTable::resolve_bif
    // (called at IR-lowering time) returns Some(BifRef) for every
    // PROCESS_BIF_REGISTRY MFA.
    table.extend_process_bif_resolver();

    // Wrapper ownership is link-time NIF-interception policy, not something
    // dispatch infers from whichever `.beam` files happen to be on disk. Mark
    // it only after the table is fully extended so every BifRef in an
    // intercepted module receives the immutable classification.
    for interception in dreamvm_code_server::nif_interception::all() {
        for module in interception.modules {
            table.require_wrapper_module(module);
        }
    }
    // Rustler `init!` declarations are module-keyed rather than
    // library-basename-keyed. Gate only the exact declaring crate's
    // Rustler-authored BIFs: another native crate or a DREAM-native BIF in the
    // same crate may intentionally share the BEAM module, but neither inherits
    // this Rustler generation's load authority.
    for interception in
        inventory::iter::<dreamvm_code_server::nif_interception::ModuleNifInterception>()
    {
        table.require_wrapper_module_owner(interception.module, interception.native_impl);
    }

    table
}

/// Stores the lowered form of each loaded module.
///
/// These portable owners are preactivation input only. Each scheduler build
/// consumes cloned handles into its exact code-server activation domain, then
/// publishes one activated registry transaction before execution can begin.
struct ModuleStore {
    by_name: HashMap<AtomIndex, Arc<dreamvm_ir::DreamModule>>,
}

impl ModuleStore {
    fn new() -> Self {
        Self {
            by_name: HashMap::new(),
        }
    }
}

/// An error returned while loading or running BEAM code.
#[derive(Debug, thiserror::Error)]
pub enum VmError {
    /// A `.beam` file could not be read or validated.
    #[error("load error: {0}")]
    LoadError(#[from] dreamvm_loader::LoaderError),

    /// A loaded module could not be lowered for execution.
    #[error("IR lowering error: {0}")]
    IrError(#[from] dreamvm_ir::IrError),

    /// Interpreter fault or unhandled exception, retaining its typed payload.
    #[error("call error: {0}")]
    CallError(#[source] Box<dreamvm_interp::InterpError>),

    /// No module with the given name has been loaded.
    #[error("unknown module: {0:?}")]
    UnknownModule(String),

    /// Module exists but exports no function matching the (module, function,
    /// arity) triple.
    #[error("unknown function: {module}:{function}/{arity}")]
    UnknownFunction {
        /// The module name.
        module: String,
        /// The function name.
        function: String,
        /// The arity.
        arity: u32,
    },

    /// Execution-thread admission, entry preparation or scheduler-level error
    /// (for example, selected argument projection failed or the pool drained
    /// before entry returned).
    #[error("scheduler error: {0}")]
    SchedulerError(String),

    /// The running node requested termination with this status.
    ///
    /// The embedding host remains alive and decides how to handle the request.
    #[error("node halt requested with status {0}")]
    HaltRequested(i32),

    /// The atom table reached its configured limit or rejected an atom name.
    #[error("atom table error: {0}")]
    AtomTableError(#[from] dreamvm_atom_table::AtomTableError),

    /// Portable scheduler-seed activation or atomic registry publication
    /// failed before execution began.
    #[error("module activation error: {0}")]
    ModuleActivation(#[from] dreamvm_sched::PortableModuleBatchActivationError),

    /// Host clock qualification failed before scheduler construction.
    #[error("clock initialization error: {0}")]
    ClockInitialization(#[from] dreamvm_bif_erlang::vm_registries::ClockError),

    /// Exact direct-process admission rejected the validated entry.
    #[error("direct scheduler admission error: {0}")]
    DirectSpawn(#[from] dreamvm_sched::DirectSpawnError),
}

// Only detached terminal values cross the scoped execution-thread boundary.
// Interpreter control requests remain on their owning worker; a completed
// node halt crosses only as its requested scalar status.
enum EntryThreadError {
    Load(dreamvm_loader::LoaderError),
    Ir(dreamvm_ir::IrError),
    Exception(dreamvm_interp::OwnedUncaughtException),
    UnknownModule(String),
    UnknownFunction {
        module: String,
        function: String,
        arity: u32,
    },
    Scheduler(String),
    HaltRequested(i32),
    Atom(dreamvm_atom_table::AtomTableError),
    Activation(dreamvm_sched::PortableModuleBatchActivationError),
    Clock(dreamvm_bif_erlang::vm_registries::ClockError),
    Spawn(dreamvm_sched::DirectSpawnError),
}

impl EntryThreadError {
    fn from_worker(error: VmError) -> Self {
        match error {
            VmError::LoadError(error) => Self::Load(error),
            VmError::IrError(error) => Self::Ir(error),
            VmError::CallError(error) => match *error {
                dreamvm_interp::InterpError::OwnedUncaughtException(exception) => {
                    Self::Exception(exception)
                }
                control => {
                    let message = control.to_string();
                    // No heap or resident loan remains at this boundary.
                    drop(control);
                    Self::Scheduler(message)
                }
            },
            VmError::UnknownModule(module) => Self::UnknownModule(module),
            VmError::UnknownFunction {
                module,
                function,
                arity,
            } => Self::UnknownFunction {
                module,
                function,
                arity,
            },
            VmError::SchedulerError(error) => Self::Scheduler(error),
            VmError::HaltRequested(code) => Self::HaltRequested(code),
            VmError::AtomTableError(error) => Self::Atom(error),
            VmError::ModuleActivation(error) => Self::Activation(error),
            VmError::DirectSpawn(error) => Self::Spawn(error),
            VmError::ClockInitialization(error) => Self::Clock(error),
        }
    }

    fn into_caller(self) -> VmError {
        match self {
            Self::Load(error) => VmError::LoadError(error),
            Self::Ir(error) => VmError::IrError(error),
            Self::Exception(exception) => VmError::CallError(Box::new(
                dreamvm_interp::InterpError::OwnedUncaughtException(exception),
            )),
            Self::UnknownModule(module) => VmError::UnknownModule(module),
            Self::UnknownFunction {
                module,
                function,
                arity,
            } => VmError::UnknownFunction {
                module,
                function,
                arity,
            },
            Self::Scheduler(error) => VmError::SchedulerError(error),
            Self::HaltRequested(code) => VmError::HaltRequested(code),
            Self::Atom(error) => VmError::AtomTableError(error),
            Self::Activation(error) => VmError::ModuleActivation(error),
            Self::Spawn(error) => VmError::DirectSpawn(error),
            Self::Clock(error) => VmError::ClockInitialization(error),
        }
    }
}

impl From<dreamvm_interp::InterpError> for VmError {
    fn from(error: dreamvm_interp::InterpError) -> Self {
        Self::CallError(Box::new(error))
    }
}

// Own the original value through teardown, including automatic field drop.
struct Accounted<T> {
    value: Option<T>,
    context: dreamvm_alloc::AccountingContext,
}

impl<T> Accounted<T> {
    fn new(value: T, context: dreamvm_alloc::AccountingContext) -> Self {
        Self {
            value: Some(value),
            context,
        }
    }
}

impl<T> std::ops::Deref for Accounted<T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.value
            .as_ref()
            .expect("accounted value remains until drop")
    }
}

impl<T> std::ops::DerefMut for Accounted<T> {
    fn deref_mut(&mut self) -> &mut T {
        self.value
            .as_mut()
            .expect("accounted value remains until drop")
    }
}

impl<T> Accounted<T> {
    /// Drop the value now, under its accounting scope. A later drop is a no-op.
    fn release(&mut self) {
        let _scope = self.context.enter();
        drop(self.value.take());
    }
}

impl<T> Drop for Accounted<T> {
    fn drop(&mut self) {
        self.release();
    }
}

/// Runtime-free state used to assemble a persistent scheduler.
///
/// This is the image side of the low-level VM: atom admission, loaded modules,
/// code sources, logging state, and checked runtime policies. It deliberately
/// owns no Tokio runtime, so application embedding can build a scheduler
/// without first constructing and discarding the synchronous [`Vm`] facade's
/// private runtime.
#[doc(hidden)]
pub struct SchedulerSeed {
    accounting: dreamvm_alloc::VmAccounting,
    atom_table: Accounted<std::sync::Arc<dreamvm_atom_table::AtomTable>>,
    modules: Accounted<ModuleStore>,
    code_path: Accounted<dreamvm_code_server::CodePath>,
    logging_backend: Accounted<std::sync::Arc<dreamvm_logging::Backend>>,
    /// Construction-time test capabilities, empty on every production VM. Each
    /// tag both admits its `#[bif(capability = tag)]` verbs into the BIF table
    /// and installs the matching scheduler-owned effect (for example, `clock`
    /// installs the virtual clock). Decided here, at construction, never
    /// inferred from live VM state.
    test_capabilities: Accounted<Vec<&'static str>>,
    /// Whether schedulers built from this seed enable the `dream_extensions`
    /// capability. `false` by default, so the VM matches the pinned OTP for
    /// pure-BEAM code. Distinct from [`Self::test_capabilities`]: that carries
    /// the test-veneer "absent means absent" posture, while this carries the
    /// OTP-compatible default. Both feed the one construction-time capability
    /// set that builds the BIF table; this one additionally sets the
    /// `VmSettings` extensions effect gate.
    dream_extensions: bool,
    debugger_enabled: bool,
    debugger_line_breakpoints: bool,
    /// Cached default BIF inventory built lazily when pre-loading modules on
    /// [`Vm`] and moved directly into the first production scheduler without
    /// rebuilding the full registration index.
    default_bif_table: Accounted<std::sync::Mutex<Option<dreamvm_bif_erlang::BifTable>>>,
    /// Exact pre-scheduler native-text facts and generated expectation.
    /// Absent for generic and low-level VM construction.
    native_code_service: Accounted<
        Option<(
            dreamvm_native_code::VmNativeTextPlanInput,
            dreamvm_sched::SelectedNativeServiceFactory,
        )>,
    >,
    /// Exact process and retained-work policies installed before the first
    /// scheduler process is published.
    runtime_limits: dreamvm_sched::SchedulerRuntimeLimits,
}

impl SchedulerSeed {
    /// Build an empty scheduler image with a checked per-VM atom limit.
    #[must_use]
    pub fn with_atom_limit(atom_limit: AtomLimit) -> Self {
        Self::with_atom_limit_and_accounting(atom_limit, dreamvm_alloc::VmAccounting::new())
    }

    /// Build scheduler inputs under the supplied allocation owner.
    ///
    /// Every scheduler built from this seed retains this same account. Existing
    /// imported allocations keep their original attribution. This constructor
    /// neither installs an allocator observer nor certifies memory coverage.
    #[doc(hidden)]
    #[must_use]
    pub fn with_atom_limit_and_accounting(
        atom_limit: AtomLimit,
        accounting: dreamvm_alloc::VmAccounting,
    ) -> Self {
        let context = accounting.context(dreamvm_alloc::AllocationCategory::Other);
        let _scope = context.enter();
        Self {
            atom_table: Accounted::new(
                std::sync::Arc::new(dreamvm_atom_table::AtomTable::with_limit(atom_limit)),
                context.clone(),
            ),
            modules: Accounted::new(
                ModuleStore::new(),
                accounting.context(dreamvm_alloc::AllocationCategory::Code),
            ),
            code_path: Accounted::new(dreamvm_code_server::CodePath::default(), context.clone()),
            logging_backend: Accounted::new(
                std::sync::Arc::new(dreamvm_logging::Backend::default()),
                context.clone(),
            ),
            test_capabilities: Accounted::new(Vec::new(), context.clone()),
            dream_extensions: false,
            debugger_enabled: false,
            debugger_line_breakpoints: true,
            default_bif_table: Accounted::new(std::sync::Mutex::new(None), context.clone()),
            native_code_service: Accounted::new(None, context),
            runtime_limits: dreamvm_sched::SchedulerRuntimeLimits::default(),
            accounting,
        }
    }

    /// Enable or disable Erlang debugger support for subsequent calls.
    ///
    /// Debugger support is disabled by default, matching OTP without `+D`.
    /// Configure it before building schedulers or running BEAM calls. Existing
    /// schedulers retain their own configured registry setting.
    ///
    pub fn configure_debugger(&mut self, enabled: bool) {
        self.debugger_enabled = enabled;
    }

    /// Enable or disable Erlang debugger line breakpoints for subsequent calls.
    ///
    /// Line breakpoints default to enabled (`true`), matching OTP.
    pub fn configure_debugger_line_breakpoints(&mut self, enabled: bool) {
        self.debugger_line_breakpoints = enabled;
    }

    /// Install the checked VM policies used by every scheduler built from this
    /// seed.
    ///
    /// Construction consumes the value into the process-layer owners before
    /// any runtime helper or application process can be published.
    #[doc(hidden)]
    pub fn configure_runtime_limits(
        &mut self,
        runtime_limits: dreamvm_sched::SchedulerRuntimeLimits,
    ) {
        self.runtime_limits = runtime_limits;
    }

    /// Replace the code sources copied into schedulers built from this seed.
    pub fn configure_code_path(&mut self, path: dreamvm_code_server::CodePath) {
        let _scope = self
            .accounting
            .context(dreamvm_alloc::AllocationCategory::Other)
            .enter();
        *self.code_path = path;
    }

    /// Grant a construction-time test capability to schedulers built from this
    /// seed. Idempotent. Empty by default, so a production seed is unaffected.
    /// The `clock` tag admits the `dreamvm_test` clock verbs and installs the
    /// virtual-clock effect.
    pub fn enable_test_capability(&mut self, tag: &'static str) {
        let _scope = self
            .accounting
            .context(dreamvm_alloc::AllocationCategory::Other)
            .enter();
        if !self.test_capabilities.contains(&tag) {
            self.test_capabilities.push(tag);
        }
    }

    /// Enable DREAM's `dream_extensions` capability on schedulers built from
    /// this seed. Idempotent. Off by default, so a production seed matches the
    /// pinned OTP. Threads the `dream_extensions` tag into the BIF table's
    /// capability set and sets the VM's `VmSettings` extensions flag (the
    /// effect gate the `aes_ofb` alias and other argument-level extensions
    /// read).
    pub fn enable_dream_extensions(&mut self) {
        self.dream_extensions = true;
    }

    /// Carry exact composition-root native-text facts into VM assembly.
    ///
    /// Finalization waits until the actual capability-gated BIF table exists.
    /// An inexact expectation leaves the scheduler without a retained P3 plan
    /// and does not change existing execution behavior.
    #[doc(hidden)]
    pub fn configure_native_code_service(
        &mut self,
        input: dreamvm_native_code::VmNativeTextPlanInput,
        factory: impl Into<dreamvm_sched::SelectedNativeServiceFactory>,
    ) {
        let _scope = self
            .accounting
            .context(dreamvm_alloc::AllocationCategory::Other)
            .enter();
        *self.native_code_service = Some((input, factory.into()));
    }

    /// The full construction-time capability set that builds this seed's BIF
    /// table: the test-veneer tags plus, when enabled, the `dream_extensions`
    /// tag. `BifRef` indices come from the full inventory regardless, so
    /// adding a tag shifts no index.
    fn capability_tags(&self) -> Vec<&'static str> {
        let mut tags = self.test_capabilities.clone();
        if self.dream_extensions {
            tags.push("dream_extensions");
        }
        tags
    }

    fn configure_logging(&mut self, capacity: usize, threshold: dreamvm_logging::Threshold) {
        let _scope = self
            .accounting
            .context(dreamvm_alloc::AllocationCategory::Other)
            .enter();
        self.logging_backend.configure(capacity, threshold);
    }

    /// Build a persistent scheduler without an explicit BEAM environment.
    #[cfg(test)]
    #[must_use]
    fn build_persistent_scheduler(&self) -> dreamvm_sched::Scheduler {
        let (scheduler, _dispatch) = self
            .try_build_persistent_scheduler()
            .expect("a direct SchedulerSeed carries no portable module input");
        // Batch activation already installed this exact snapshot in the
        // scheduler registry. Persistent dispatch reacquires that authority at
        // each execution boundary, so this construction helper retains no
        // parallel snapshot owner.
        scheduler
    }

    fn try_build_persistent_scheduler(
        &self,
    ) -> Result<
        (
            dreamvm_sched::Scheduler,
            dreamvm_sched::ModuleDispatchSnapshot,
        ),
        VmError,
    > {
        self.try_build_persistent_scheduler_with(None)
    }

    /// Build a persistent scheduler with an explicitly owned BEAM environment.
    ///
    /// # Errors
    ///
    /// Returns host clock qualification or portable module activation failure
    /// before publishing the scheduler to its runtime owner.
    pub fn build_persistent_scheduler_with_environment(
        &self,
        environment: std::sync::Arc<dreamvm_resources::env_store::EnvStore>,
    ) -> Result<dreamvm_sched::Scheduler, VmError> {
        let (scheduler, _dispatch) = self.try_build_persistent_scheduler_with(Some(environment))?;
        // The joined activation transaction already published this snapshot
        // into the scheduler's module registry. Long-lived schedulers resolve
        // through that registry rather than retaining a second construction
        // snapshot.
        Ok(scheduler)
    }

    fn try_build_persistent_scheduler_with(
        &self,
        environment: Option<std::sync::Arc<dreamvm_resources::env_store::EnvStore>>,
    ) -> Result<
        (
            dreamvm_sched::Scheduler,
            dreamvm_sched::ModuleDispatchSnapshot,
        ),
        VmError,
    > {
        let _scope = self
            .accounting
            .context(dreamvm_alloc::AllocationCategory::Other)
            .enter();
        // ADR 0036: the construction-time capability set gates which
        // capability-tagged `#[bif]`s enter this VM's table. Empty on production,
        // so the table is byte-identical to the default there. ADR 0037 adds the
        // `dream_extensions` tag to this same set when enabled.
        let capability_tags = self.capability_tags();
        let bif_table = if capability_tags.is_empty() {
            self.default_bif_table
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
                .unwrap_or_else(build_bif_table)
        } else {
            build_bif_table_with_capabilities(&capability_tags)
        };
        let native_code_service = self
            .native_code_service
            .as_ref()
            .and_then(|(input, factory)| {
                let capabilities = capability_tags
                    .iter()
                    .map(|tag| (*tag).to_owned())
                    .collect();
                let bif_abi = bif_table.abi_fingerprint().ok()?;
                let plan = input
                    .finalize(
                        capabilities,
                        dreamvm_native_code::helper_abi_fingerprint(),
                        dreamvm_native_code::Fingerprint::new(*bif_abi.as_bytes()),
                    )
                    .ok()?;
                Some(factory.build(plan))
            });
        let mut sched = dreamvm_sched::Scheduler::with_shared_state_and_accounting(
            std::sync::Arc::clone(&self.atom_table),
            bif_table,
            std::sync::Arc::clone(&self.logging_backend),
            environment,
            native_code_service,
            self.runtime_limits,
            self.accounting.clone(),
        )?;
        sched
            .vm_registries()
            .set_debugger_enabled(self.debugger_enabled);
        sched
            .vm_registries()
            .set_debugger_line_breakpoints(self.debugger_line_breakpoints);
        if !self.code_path.is_empty() {
            *sched.code_path_mut() = self.code_path.clone();
        }
        // This Scheduler is still private construction state. Portable source
        // owners are consumed only as activation input. The complete exact
        // owner cohort validates first, publishes through one registry
        // transaction, then reloads the immutable execution snapshot.
        let mut portable = Vec::new();
        portable
            .try_reserve_exact(self.modules.by_name.len())
            .map_err(|_| dreamvm_sched::PortableModuleBatchActivationError::Storage)?;
        portable.extend(self.modules.by_name.values().cloned());
        let dispatch = sched.activate_portable_module_batch(portable)?;
        // ADR 0036: record the capability set on the VM so introspection
        // (`function_exported/3`) reports the gated verbs as present only here,
        // and install each tag's scheduler-owned effect. `clock` admits the
        // `dreamvm_test` clock verbs (above) and installs the virtual clock so
        // those verbs observe it.
        sched.set_test_capabilities(&self.test_capabilities);
        if self.test_capabilities.contains(&"clock") {
            sched.enable_virtual_clock();
        }
        // ADR 0037: the `dream_extensions` tag's effect gate -- set the VM's
        // extensions flag so argument-level extensions (e.g. the generic
        // `aes_ofb` cipher alias) expose their surface. Off by default keeps the
        // VM OTP-faithful.
        if self.dream_extensions {
            sched.enable_dream_extensions();
        }
        sched.init_otp_logger_ets();
        Ok((sched, dispatch))
    }
}

/// The top-level DREAM VM handle.
///
/// Owns the atom table, BIF registry, module store, code path, and runtime used
/// by its synchronous execution methods.
///
/// # Lifecycle
///
/// Construct a VM with [`Vm::new`], load modules with [`Vm::load`] or
/// [`Vm::load_bytes`], then choose [`Vm::call`] for one synchronous process or
/// [`Vm::run_scheduled`] for code that uses process messaging. Reuse the same
/// handle when calls should share its loaded module set.
pub struct Vm {
    seed: Accounted<SchedulerSeed>,
    /// Current-thread Tokio runtime kept alive for the VM's lifetime.
    ///
    /// The execution methods drive this runtime on a scoped host thread and
    /// enter its handle on the dedicated BEAM execution thread. Scheduler work
    /// stays outside Tokio worker tasks while asynchronous host work progresses.
    runtime: Accounted<tokio::runtime::Runtime>,
}

impl Drop for Vm {
    /// Tokio panics when a runtime drops on a thread that has entered another
    /// runtime, so a `Vm` dropped from async code would panic at scope exit.
    /// A helper thread has no ambient runtime and may block.
    fn drop(&mut self) {
        std::thread::scope(|scope| {
            let runtime = &mut self.runtime;
            // If the helper cannot start, the drop below stays on this thread.
            let _ = std::thread::Builder::new()
                .name("dreamvm-runtime-drop".to_owned())
                .spawn_scoped(scope, || runtime.release());
        });
        self.runtime.release();
    }
}

impl Vm {
    /// Construct an empty VM with the standard BIF inventory.
    ///
    /// No background threads are started. The atom table is initialised with
    /// OTP's default 1M-atom cap. The BIF inventory contains every BIF
    /// implementation linked into this crate.
    ///
    /// # Panics
    ///
    /// Panics if Tokio cannot allocate the private runtime used by synchronous
    /// calls. Applications embedding DREAM should use `dreamvm-native`, which
    /// composes with a host runtime and preserves startup failures as values.
    pub fn new() -> Self {
        Self::with_atom_limit(AtomLimit::default())
    }

    /// Construct a VM with a checked per-VM atom limit.
    ///
    /// The same atom table is used by module loading, synchronous calls, and
    /// every scheduler seeded by this VM. Co-resident [`Vm`] values keep
    /// independent admission counts even though their packed atom identities
    /// share the process-wide registry.
    ///
    /// # Panics
    ///
    /// Panics if Tokio cannot allocate the private runtime used by synchronous
    /// calls. Applications embedding DREAM should use `dreamvm-native`, which
    /// composes with a host runtime and preserves startup failures as values.
    #[must_use]
    pub fn with_atom_limit(atom_limit: AtomLimit) -> Self {
        Self::with_atom_limit_and_accounting(atom_limit, dreamvm_alloc::VmAccounting::new())
    }

    /// Construct a VM using the supplied allocation owner for its lifetime.
    ///
    /// Loading and every seeded scheduler retain this account. Imported values
    /// retain their original allocation ownership. This does not install an
    /// allocator observer or certify complete memory accounting.
    ///
    /// # Panics
    ///
    /// Panics if Tokio cannot allocate the private runtime.
    #[doc(hidden)]
    #[must_use]
    pub fn with_atom_limit_and_accounting(
        atom_limit: AtomLimit,
        accounting: dreamvm_alloc::VmAccounting,
    ) -> Self {
        let context = accounting.context(dreamvm_alloc::AllocationCategory::Other);
        let _scope = context.enter();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("failed to build tokio runtime for DREAM VM");
        Self {
            seed: Accounted::new(
                SchedulerSeed::with_atom_limit_and_accounting(atom_limit, accounting),
                context.clone(),
            ),
            runtime: Accounted::new(runtime, context),
        }
    }

    /// Configure the code search path for scheduled execution.
    ///
    /// When a cross-module call targets a module that has not been loaded, the
    /// scheduler searches this path for `<module>.beam`, loads it, and retries
    /// the call. This is the same mechanism used for the CLI's `--pa`, `--pz`,
    /// `ERL_LIBS`, and configured code paths.
    ///
    /// Replaces any previously-configured path in full.
    pub fn configure_code_path(&mut self, path: dreamvm_code_server::CodePath) {
        self.seed.configure_code_path(path);
    }

    /// Enable or disable Erlang debugger support for subsequent calls.
    ///
    /// Debugger support is disabled by default, matching OTP without `+D`.
    /// Configure it before building schedulers or running BEAM calls. Existing
    /// schedulers retain their own configured registry setting.
    ///
    /// ```
    /// let mut vm = dreamvm::Vm::new();
    /// vm.configure_debugger(true);
    /// ```
    pub fn configure_debugger(&mut self, enabled: bool) {
        self.seed.configure_debugger(enabled);
    }

    /// Enable or disable Erlang debugger line-breakpoint instrumentation for
    /// subsequent module loads.
    #[doc(hidden)]
    pub fn configure_debugger_line_breakpoints(&mut self, enabled: bool) {
        self.seed.configure_debugger_line_breakpoints(enabled);
    }

    /// Configure the backend of schedulers subsequently seeded by this VM.
    #[doc(hidden)]
    pub fn configure_logging(&mut self, capacity: usize, threshold: dreamvm_logging::Threshold) {
        self.seed.configure_logging(capacity, threshold);
    }

    /// Snapshot this VM's recent rendered log events oldest-first.
    ///
    /// The returned values are owned. This observation does not expose the
    /// mutable logging backend or retain its configuration authority.
    #[doc(hidden)]
    #[must_use]
    pub fn recent_log_events(&self) -> Vec<LogEvent> {
        let _scope = self
            .seed
            .accounting
            .context(dreamvm_alloc::AllocationCategory::Other)
            .enter();
        self.seed.logging_backend.recent_events()
    }

    /// Carry exact generated native-text identity input into persistent
    /// scheduler construction.
    #[doc(hidden)]
    pub fn configure_native_code_service(
        &mut self,
        input: dreamvm_native_code::VmNativeTextPlanInput,
        factory: impl Into<dreamvm_sched::SelectedNativeServiceFactory>,
    ) {
        self.seed.configure_native_code_service(input, factory);
    }

    /// Grant a construction-time test capability to persistent schedulers
    /// built from this VM. A production VM never calls this, so its BIF table
    /// carries no capability-gated surface. The `clock` tag admits the
    /// `dreamvm_test` clock verbs and installs the virtual clock.
    ///
    /// This does not affect the synchronous [`Self::call`] / [`Self::run_scheduled`]
    /// table (built at construction); it governs
    /// [`build_persistent_scheduler`](Self::build_persistent_scheduler).
    pub fn enable_test_capability(&mut self, tag: &'static str) {
        self.seed.enable_test_capability(tag);
    }

    /// Enable DREAM's `dream_extensions` capability on persistent schedulers
    /// built from this VM. A default or production VM never calls this, so its
    /// behaviour on pure-BEAM input matches the pinned OTP: every BEAM-visible
    /// surface that goes beyond OTP (such as the generic `aes_ofb` cipher
    /// alias) stays off. Enabling opts the VM into DREAM's extras.
    ///
    /// This governs [`build_persistent_scheduler`](Self::build_persistent_scheduler);
    /// like [`Self::enable_test_capability`] it does not affect the synchronous
    /// [`Self::call`] table built at construction.
    pub fn enable_dream_extensions(&mut self) {
        self.seed.enable_dream_extensions();
    }

    fn with_default_bif_table<R>(&self, f: impl FnOnce(&dreamvm_bif_erlang::BifTable) -> R) -> R {
        let mut guard = self
            .seed
            .default_bif_table
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.is_none() {
            let _scope = self
                .seed
                .accounting
                .context(dreamvm_alloc::AllocationCategory::Other)
                .enter();
            *guard = Some(build_bif_table());
        }
        f(guard.as_ref().expect("default BIF table initialized above"))
    }

    /// Load a `.beam` file into the module registry.
    ///
    /// The file is parsed, validated, lowered for execution, and registered by
    /// its module name.
    ///
    /// Loading the same module twice replaces the prior entry in this facade's
    /// private module map. Coordinated hot-code loading belongs to
    /// `dreamvm-code-server`.
    ///
    /// # Errors
    ///
    /// - [`VmError::LoadError`]: `.beam` I/O or parse failure.
    /// - [`VmError::IrError`]: IR lowering failure (unsupported opcode,
    ///   unknown BIF, malformed operand).
    pub fn load(&mut self, path: impl AsRef<Path>) -> Result<(), VmError> {
        let _scope = self
            .seed
            .accounting
            .context(dreamvm_alloc::AllocationCategory::Code)
            .enter();
        let module_repr = dreamvm_loader::load_beam(path)?;
        let dream_module =
            self.with_default_bif_table(|bifs| dreamvm_ir::lower(&module_repr, bifs))?;
        // Intern the module name to get the AtomIndex key. The name comes from
        // a loaded `.beam`; a cap/length failure here is a typed error, never
        // a VM panic (resilience.md `unwrap` discipline).
        let name_idx = self.seed.atom_table.intern(module_repr.name.as_str())?;
        self.seed
            .modules
            .by_name
            .insert(name_idx, Arc::new(dream_module));
        Ok(())
    }

    /// Parse and load a `.beam` image from raw bytes.
    ///
    /// This is equivalent to [`Vm::load`] but reads from memory instead of the
    /// filesystem. It is useful with `.beam` files embedded by
    /// [`include_bytes!`].
    ///
    /// # Errors
    ///
    /// - [`VmError::LoadError`]: byte parsing or validation failure.
    /// - [`VmError::IrError`]: IR lowering failure (unsupported opcode,
    ///   unknown BIF, malformed operand).
    pub fn load_bytes(&mut self, bytes: &[u8]) -> Result<(), VmError> {
        let _scope = self
            .seed
            .accounting
            .context(dreamvm_alloc::AllocationCategory::Code)
            .enter();
        let module_repr = dreamvm_loader::parse_beam(bytes)?;
        let dream_module =
            self.with_default_bif_table(|bifs| dreamvm_ir::lower(&module_repr, bifs))?;
        let name_idx = self.seed.atom_table.intern(module_repr.name.as_str())?;
        self.seed
            .modules
            .by_name
            .insert(name_idx, Arc::new(dream_module));
        Ok(())
    }

    /// Call an exported function by module, function, and argument list.
    ///
    /// The caller waits synchronously for a private scheduler on a scoped
    /// BEAM execution thread. The scheduler activates the facade's complete portable
    /// module cohort in one registry transaction before admitting the entry.
    ///
    /// # Errors
    ///
    /// - [`VmError::UnknownModule`]: no module with the given name has been
    ///   loaded. Load the module with [`Vm::load()`] first.
    /// - [`VmError::UnknownFunction`]: module exists but exports no function
    ///   matching `(function, args.len())`.
    /// - [`VmError::CallError`]: uncaught exception or interpreter fault.
    /// - [`VmError::HaltRequested`]: the node requested termination; the
    ///   embedding Rust host remains alive.
    /// - [`VmError::DirectSpawn`]: an argument could not be imported into the
    ///   unpublished entry process.
    ///
    pub fn call(
        &self,
        module: &str,
        function: &str,
        args: &[OwnedTerm],
    ) -> Result<VmRunValue, VmError> {
        self.execute_owned_entry(module, function, args)
    }

    /// Spawn an entry process and drive the scheduler until it exits.
    ///
    /// This is the explicitly scheduled spelling of [`Vm::call`]. Both entry
    /// points now use the same exact activated-owner path and can service
    /// process messaging.
    ///
    /// # Errors
    ///
    /// - [`VmError::UnknownModule`]: no module with the given name loaded.
    /// - [`VmError::UnknownFunction`]: module exists but no matching export.
    /// - [`VmError::CallError`]: uncaught exception in the entry process.
    /// - [`VmError::HaltRequested`]: the node requested termination; the
    ///   embedding Rust host remains alive.
    /// - [`VmError::DirectSpawn`]: argument storage or direct admission failed
    ///   before the entry process became visible.
    /// - [`VmError::SchedulerError`]: the pool drained without the entry
    ///   process returning.
    ///
    /// The selected build accepts heap-independent `OwnedTerm` arguments.
    /// They are imported together into the unpublished child heap. Argument
    /// import is checked before publication; no owning legacy term or portable
    /// ETF conversion is involved.
    pub fn run_scheduled(
        &self,
        module: &str,
        function: &str,
        args: &[OwnedTerm],
    ) -> Result<VmRunValue, VmError> {
        self.execute_owned_entry(module, function, args)
    }

    fn execute_owned_entry(
        &self,
        module: &str,
        function: &str,
        args: &[OwnedTerm],
    ) -> Result<VmRunValue, VmError> {
        self.execute_entry_with(
            module,
            function,
            args.len(),
            false,
            |_scheduler, function| {
                let mut owned = Vec::new();
                owned.try_reserve_exact(args.len()).map_err(|_| {
                    VmError::DirectSpawn(dreamvm_sched::DirectSpawnError::SystemLimit)
                })?;
                owned.extend_from_slice(args);
                Ok(dreamvm_sched::EntryPoint {
                    function,
                    args: owned,
                })
            },
        )
    }

    /// Run one selected entry from a portable ETF term tree.
    ///
    /// This input is useful when a compiler or fixture already has portable
    /// BEAM values. The scheduler validates and builds them as independent
    /// [`OwnedTerm`] values under this VM's identity domain, then imports the
    /// batch into the unpublished entry process. The source tree remains with
    /// the caller on failure.
    ///
    /// # Errors
    ///
    /// Returns [`VmError::UnknownModule`] or [`VmError::UnknownFunction`] for
    /// an absent entry, [`VmError::DirectSpawn`] for invalid or oversized input
    /// and failed admission, [`VmError::CallError`] for an uncaught exception,
    /// or [`VmError::HaltRequested`] with the requested node termination status.
    /// The embedding Rust host remains alive.
    pub fn run_scheduled_etf(
        &self,
        module: &str,
        function: &str,
        args: &[EtfTerm],
    ) -> Result<OwnedTerm, VmError> {
        self.execute_entry_with(
            module,
            function,
            args.len(),
            false,
            |scheduler, function| {
                scheduler
                    .prepare_selected_direct_entry(function, args)
                    .map_err(VmError::from)
            },
        )
    }

    /// Run a CLI entry with the canonical non-interactive kernel I/O servers.
    ///
    /// Bootstrap initializes OTP's command shell and I/O servers on one
    /// private scheduler. The entry receives
    /// the registered user group leader before publication, so ordinary I/O
    /// requests and children use the same BEAM I/O authority as launcher tools.
    /// Low-level execution methods retain their explicit, unbooted contract.
    ///
    /// # Errors
    ///
    /// Returns [`VmError::SchedulerError`] if kernel I/O bootstrap fails, and
    /// the same entry admission or execution errors as [`Self::run_scheduled_etf`].
    #[doc(hidden)]
    pub fn run_scheduled_etf_with_kernel_io(
        &self,
        module: &str,
        function: &str,
        args: &[EtfTerm],
    ) -> Result<OwnedTerm, VmError> {
        self.execute_entry_with(module, function, args.len(), true, |scheduler, function| {
            scheduler
                .prepare_selected_direct_entry(function, args)
                .map_err(VmError::from)
        })
    }

    /// Resolve, activate, and run one exact entry owner.
    ///
    /// The private scheduler is the sole activation and publication host for
    /// this call. Portable modules remain only in the facade's source store;
    /// execution resolves the entry from the postpublication registry
    /// snapshot returned by the same batch transaction.
    fn execute_entry_with(
        &self,
        module: &str,
        function: &str,
        argument_count: usize,
        bootstrap_kernel_io: bool,
        prepare: impl FnOnce(
            &dreamvm_sched::Scheduler,
            AtomIndex,
        ) -> Result<dreamvm_sched::EntryPoint, VmError>
        + Send,
    ) -> Result<VmRunValue, VmError> {
        let context = self
            .seed
            .accounting
            .context(dreamvm_alloc::AllocationCategory::Other);
        let _scope = context.enter();
        std::thread::scope(|scope| {
            // Entering a current-thread handle does not poll spawned host work
            // or drive its reactor. Keep that same runtime active while the
            // scheduler executes on its dedicated interpreter stack.
            let (stop_runtime, runtime_stop) = tokio::sync::oneshot::channel::<()>();
            let runtime_driver = std::thread::Builder::new()
                .name("dreamvm-entry-runtime".to_owned())
                .spawn_scoped(scope, move || {
                    let _scope = self
                        .seed
                        .accounting
                        .context(dreamvm_alloc::AllocationCategory::Other)
                        .enter();
                    self.runtime.block_on(async {
                        let _ = runtime_stop.await;
                    });
                })
                .map_err(|error| {
                    VmError::SchedulerError(format!("start host runtime thread: {error}"))
                })?;
            let result = std::thread::Builder::new()
                .name("dreamvm-entry".to_owned())
                .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
                .spawn_scoped(scope, move || {
                    dreamvm_alloc::use_thread_caches();
                    let _scope = self
                        .seed
                        .accounting
                        .context(dreamvm_alloc::AllocationCategory::Other)
                        .enter();
                    let _runtime = self.runtime.handle().enter();
                    self.execute_entry_on_beam_thread(
                        module,
                        function,
                        argument_count,
                        bootstrap_kernel_io,
                        prepare,
                    )
                    .map_err(EntryThreadError::from_worker)
                })
                .map_err(|error| {
                    VmError::SchedulerError(format!("start BEAM execution thread: {error}"))
                })?
                .join();
            // This sender also drops on thread-start failure inside the scope,
            // before its implicit join. Stop and join the driver before
            // propagating a BEAM panic, so no runtime thread waits on unwind.
            drop(stop_runtime);
            runtime_driver
                .join()
                .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
            result
                .unwrap_or_else(|incident| std::panic::resume_unwind(incident))
                .map_err(EntryThreadError::into_caller)
        })
    }

    fn execute_entry_on_beam_thread(
        &self,
        module: &str,
        function: &str,
        argument_count: usize,
        bootstrap_kernel_io: bool,
        prepare: impl FnOnce(
            &dreamvm_sched::Scheduler,
            AtomIndex,
        ) -> Result<dreamvm_sched::EntryPoint, VmError>
        + Send,
    ) -> Result<VmRunValue, VmError> {
        let module_idx = self.seed.atom_table.intern(module)?;
        let portable = self
            .seed
            .modules
            .by_name
            .get(&module_idx)
            .ok_or_else(|| VmError::UnknownModule(module.to_owned()))?;
        let function_idx = self.seed.atom_table.intern(function)?;
        let arity = u32::try_from(argument_count).map_err(|_| {
            VmError::DirectSpawn(dreamvm_sched::DirectSpawnError::ArityOverflow {
                arity: argument_count,
            })
        })?;
        if portable
            .resolve_exported_function(function_idx.atom(), arity)
            .is_none()
        {
            return Err(VmError::UnknownFunction {
                module: module.to_owned(),
                function: function.to_owned(),
                arity,
            });
        }

        let (mut scheduler, dispatch) = self.seed.try_build_persistent_scheduler()?;
        let activated = dispatch
            .get(&module_idx)
            .map(Arc::clone)
            .expect("the published scheduler-seed snapshot retains every source module");
        if bootstrap_kernel_io {
            use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript};
            let script = BootScript {
                name: "kernel_io".into(),
                version: "1.0".into(),
                instructions: vec![
                    BootInstruction::Apply(ApplyEntry {
                        module: erly_symbols::Atom::known("dreamvm_user_io"),
                        function: erly_symbols::Atom::known("ensure_kernel_io"),
                        args: vec![],
                    }),
                    // kernel:start initializes this before user code. The CLI
                    // bridge does not start kernel, so run its real initializer
                    // rather than synthesizing its persistent-term value.
                    BootInstruction::Apply(ApplyEntry {
                        module: erly_symbols::Atom::known("os"),
                        function: erly_symbols::Atom::known("internal_init_cmd_shell"),
                        args: vec![],
                    }),
                ],
            };
            dreamvm_sched::controllers::boot_executor::BootExecutor::new(&mut scheduler)
                .run(&script)
                .map_err(|error| {
                    VmError::SchedulerError(format!("kernel I/O bootstrap: {error}"))
                })?;
            // The init sink the bootstrap registered answers public init:*
            // queries (erl_features asks it for the launch arguments on the
            // first `~p` of an atom) only once it is the admitted boot init
            // identity, as in the daemon. Without it the sink drops the query
            // and the caller waits forever.
            dreamvm_sched::controllers::boot_executor::admit_boot_init_identity(&mut scheduler)
                .map_err(|error| {
                    VmError::SchedulerError(format!("init identity admission: {error}"))
                })?;
        }
        let entry = prepare(&scheduler, function_idx)?;
        let entry_pid = if bootstrap_kernel_io {
            scheduler.try_spawn_activated_boot_driver(activated, entry)?
        } else {
            scheduler.try_spawn_activated_module(
                activated,
                entry,
                dreamvm_sched::SpawnOpts::default(),
            )?
        };

        scheduler
            .run_entry(&entry_pid)
            .map_err(|error| match error {
                dreamvm_sched::SchedulerEntryError::HaltRequested(code) => {
                    VmError::HaltRequested(code)
                }
                dreamvm_sched::SchedulerEntryError::Interpreter(e) => match e {
                    dreamvm_interp::InterpError::FunctionNotFound { .. } => {
                        VmError::UnknownFunction {
                            module: module.to_string(),
                            function: function.to_string(),
                            arity,
                        }
                    }

                    dreamvm_interp::InterpError::OwnedUncaughtException(_) => VmError::from(e),
                    other => VmError::SchedulerError(other.to_string()),
                },
            })
    }

    /// Build a scheduler seeded with this VM's boot state for persistent use.
    ///
    /// The scheduler receives this VM's code path, loaded modules, atom table,
    /// and logging backend. It does not receive an entry process; the host
    /// runtime keeps it alive and decides what to start. Building a scheduler
    /// does not consume the VM, and more than one scheduler may be seeded from
    /// the same state.
    ///
    /// This is hidden because it is runtime plumbing rather than the embedding
    /// API. Applications use `dreamvm-native::Vm::start`.
    ///
    /// # Errors
    ///
    /// Returns host clock qualification or portable module activation failure
    /// before publishing the scheduler to its runtime owner.
    #[doc(hidden)]
    pub fn build_persistent_scheduler(&self) -> Result<dreamvm_sched::Scheduler, VmError> {
        let (scheduler, _) = self.seed.try_build_persistent_scheduler()?;
        Ok(scheduler)
    }
}

impl Default for Vm {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use erly_etf::Term as TestEtfTerm;

    fn run_value_small(value: &VmRunValue) -> Option<i64> {
        value.as_portable_small()
    }

    fn run_value_atom(value: &VmRunValue) -> Option<&str> {
        value.as_portable_atom().map(erly_symbols::Atom::as_str)
    }

    fn run_value_etf(value: VmRunValue) -> TestEtfTerm {
        dreamvm_etf::owned_to_etf(value).expect("returned value has a portable ETF projection")
    }

    #[derive(Clone)]
    struct RecordingNativeServiceFactory {
        builds: std::sync::Arc<AtomicUsize>,
        closes: std::sync::Arc<AtomicUsize>,
    }

    struct RecordingNativeService {
        closes: std::sync::Arc<AtomicUsize>,
    }

    impl dreamvm_native_code::NativeCodeServiceBackendFactory for RecordingNativeServiceFactory {
        fn build(
            &self,
            _plan: std::sync::Arc<dreamvm_native_code::VmNativeTextPlan>,
            _witness: dreamvm_native_code::NativeCodeBackendWitness,
        ) -> Box<dyn dreamvm_native_code::NativeCodeServiceLifecycle> {
            self.builds.fetch_add(1, Ordering::Relaxed);
            Box::new(RecordingNativeService {
                closes: std::sync::Arc::clone(&self.closes),
            })
        }
    }

    impl dreamvm_native_code::NativeCodeServiceLifecycle for RecordingNativeService {
        fn begin_close(&self) {
            self.closes.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[derive(Clone)]
    struct CloseOrderNativeServiceFactory {
        environment:
            std::sync::Arc<std::sync::Mutex<Option<std::sync::Weak<dreamvm_sched::Environment>>>>,
        observed_phase:
            std::sync::Arc<std::sync::Mutex<Option<dreamvm_term::TermPublicationPhase>>>,
    }

    struct CloseOrderNativeService {
        environment:
            std::sync::Arc<std::sync::Mutex<Option<std::sync::Weak<dreamvm_sched::Environment>>>>,
        observed_phase:
            std::sync::Arc<std::sync::Mutex<Option<dreamvm_term::TermPublicationPhase>>>,
    }

    impl dreamvm_native_code::NativeCodeServiceBackendFactory for CloseOrderNativeServiceFactory {
        fn build(
            &self,
            _plan: std::sync::Arc<dreamvm_native_code::VmNativeTextPlan>,
            _witness: dreamvm_native_code::NativeCodeBackendWitness,
        ) -> Box<dyn dreamvm_native_code::NativeCodeServiceLifecycle> {
            Box::new(CloseOrderNativeService {
                environment: std::sync::Arc::clone(&self.environment),
                observed_phase: std::sync::Arc::clone(&self.observed_phase),
            })
        }
    }

    impl dreamvm_native_code::NativeCodeServiceLifecycle for CloseOrderNativeService {
        fn begin_close(&self) {
            let environment = self
                .environment
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
                .and_then(std::sync::Weak::upgrade)
                .expect("the scheduler retains its environment during explicit close");
            let phase = environment.term_domain_lifecycle_snapshot().phase;
            *self
                .observed_phase
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(phase);
        }
    }

    #[derive(Clone)]
    struct BlockingNativeServiceFactory {
        entered: std::sync::mpsc::SyncSender<()>,
        release: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
        closes: std::sync::Arc<AtomicUsize>,
        panic_after_release: bool,
    }

    struct BlockingNativeService {
        entered: std::sync::mpsc::SyncSender<()>,
        release: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
        closes: std::sync::Arc<AtomicUsize>,
        panic_after_release: bool,
    }

    impl dreamvm_native_code::NativeCodeServiceBackendFactory for BlockingNativeServiceFactory {
        fn build(
            &self,
            _plan: std::sync::Arc<dreamvm_native_code::VmNativeTextPlan>,
            _witness: dreamvm_native_code::NativeCodeBackendWitness,
        ) -> Box<dyn dreamvm_native_code::NativeCodeServiceLifecycle> {
            Box::new(BlockingNativeService {
                entered: self.entered.clone(),
                release: std::sync::Arc::clone(&self.release),
                closes: std::sync::Arc::clone(&self.closes),
                panic_after_release: self.panic_after_release,
            })
        }
    }

    impl dreamvm_native_code::NativeCodeServiceLifecycle for BlockingNativeService {
        fn begin_close(&self) {
            self.closes.fetch_add(1, Ordering::Relaxed);
            self.entered
                .send(())
                .expect("shutdown test observes native close entry");
            let (released, wake) = &*self.release;
            let mut released = released
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            while !*released {
                released = wake
                    .wait(released)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            assert!(!self.panic_after_release, "injected native close unwind");
        }
    }

    fn native_text_plan_input(
        capability_tags: &[&str],
    ) -> dreamvm_native_code::VmNativeTextPlanInput {
        let live_features = std::collections::BTreeSet::from(["focused-test".to_owned()]);
        let table = build_bif_table_with_capabilities(capability_tags);
        let expected = dreamvm_native_code::RuntimeIdentity {
            otp_release: dreamvm_interp::pinned_otp_version().to_owned(),
            runtime_profile: "minimal".to_owned(),
            runtime_archives: std::collections::BTreeMap::new(),
            features: std::collections::BTreeSet::from(["focused-test".to_owned()]),
            capabilities: capability_tags
                .iter()
                .map(|tag| (*tag).to_owned())
                .collect(),
            helper_abi: dreamvm_native_code::helper_abi_fingerprint(),
            bif_abi: dreamvm_native_code::Fingerprint::new(
                *table
                    .abi_fingerprint()
                    .expect("assembled test table is dense")
                    .as_bytes(),
            ),
        };
        dreamvm_native_code::VmNativeTextPlanExpectation::new(expected, live_features).bind_runtime(
            dreamvm_interp::pinned_otp_version(),
            "minimal",
            std::collections::BTreeMap::new(),
        )
    }

    // -----------------------------------------------------------------------
    // Construction
    // -----------------------------------------------------------------------

    #[test]
    fn vm_new_returns_empty_vm() {
        let vm = Vm::new();
        // No modules loaded; any call should return UnknownModule.
        let err = vm
            .call(
                "factorial",
                "fact",
                &[OwnedTerm::portable_small(0).unwrap()],
            )
            .unwrap_err();
        assert!(
            matches!(err, VmError::UnknownModule(_)),
            "expected UnknownModule before any load, got: {err:?}"
        );
    }

    #[test]
    fn scheduler_seed_builds_and_drops_inside_an_async_runtime() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime");
        runtime.block_on(async {
            let seed = SchedulerSeed::with_atom_limit(AtomLimit::default());
            let scheduler = seed.build_persistent_scheduler();
            assert_eq!(
                scheduler.atom_table().capacity(),
                AtomLimit::default().get()
            );
            drop(scheduler);
        });
    }

    #[test]
    fn vm_drops_inside_an_async_runtime() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime");
        runtime.block_on(async {
            let vm = Vm::new();
            drop(vm);
        });
    }

    #[test]
    fn configured_atom_limit_is_shared_by_seeded_schedulers() {
        let limit = AtomLimit::new(32_768).expect("supported atom limit");
        let vm = Vm::with_atom_limit(limit);
        let first = vm.build_persistent_scheduler().unwrap();
        let second = vm.build_persistent_scheduler().unwrap();

        assert_eq!(first.atom_table().capacity(), limit.get());
        assert_eq!(second.atom_table().capacity(), limit.get());
        assert!(std::sync::Arc::ptr_eq(
            &first.arc_atom_table(),
            &second.arc_atom_table()
        ));
    }

    #[test]
    fn scheduler_seed_reacquires_exact_owners_and_reactivates_each_build() {
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("factorial"))
            .expect("the real factorial fixture loads as portable input");
        let lowered_min = vm
            .with_default_bif_table(|table| table.lookup("erlang", "min", 2))
            .expect("the facade lowering table contains erlang:min/2");
        let module = vm
            .seed
            .atom_table
            .existing("factorial")
            .expect("loading interns the portable module name");

        let (first_scheduler, first_snapshot) = vm
            .seed
            .try_build_persistent_scheduler()
            .expect("the first exact activation batch publishes");
        assert!(
            vm.seed
                .default_bif_table
                .lock()
                .expect("default_bif_table mutex is unpoisoned")
                .is_none(),
            "first production scheduler moves the cached lowering BIF table instead of rebuilding"
        );
        let first = first_snapshot
            .get(&module)
            .expect("the first committed snapshot contains factorial");
        let first_current = first_scheduler
            .acquire_current_dispatch_module(&module)
            .expect("the first registry exposes its committed owner");
        assert!(std::sync::Arc::ptr_eq(first, &first_current));

        let (second_scheduler, second_snapshot) = vm
            .seed
            .try_build_persistent_scheduler()
            .expect("the second exact activation batch publishes");
        let second = second_snapshot
            .get(&module)
            .expect("the second committed snapshot contains factorial");
        let second_current = second_scheduler
            .acquire_current_dispatch_module(&module)
            .expect("the second registry exposes its committed owner");
        assert!(std::sync::Arc::ptr_eq(second, &second_current));
        assert!(
            !std::sync::Arc::ptr_eq(first, second),
            "separate scheduler builds must not reuse activation identity"
        );

        let running_min = first_scheduler
            .arc_environment()
            .bifs
            .bif_table
            .lookup("erlang", "min", 2)
            .expect("the scheduler dispatch table contains erlang:min/2");
        assert_eq!(
            lowered_min, running_min,
            "portable BIF operands retain the scheduler table's canonical index"
        );
    }

    #[test]
    fn scheduler_seed_installs_runtime_limits_before_publication() {
        let process_limit = dreamvm_process::ProcessLimit::new(64).unwrap();
        let pending_work_limits = dreamvm_process::PendingWorkLimits::new()
            .try_with_pending_messages(17)
            .unwrap()
            .try_with_pending_signals(23)
            .unwrap();
        let cleanup_limit = dreamvm_process::DistributedSpawnCleanupLimit::new(31).unwrap();
        let mut seed = SchedulerSeed::with_atom_limit(AtomLimit::default());
        seed.configure_runtime_limits(dreamvm_sched::SchedulerRuntimeLimits::new(
            process_limit,
            pending_work_limits,
            cleanup_limit,
        ));

        let mut scheduler = seed.build_persistent_scheduler();

        assert_eq!(
            scheduler.test_with_resident_ops(|residents| residents.process_limit()),
            64
        );
        assert_eq!(scheduler.max_message_queue_len(), 17);
        assert_eq!(scheduler.max_signal_queue_len(), 23);
        assert_eq!(scheduler.test_dist_spawn_cleanup_limit(), cleanup_limit);
    }

    #[test]
    fn exact_native_code_service_is_vm_local_and_shared_by_scheduler_siblings() {
        let mut first_seed = SchedulerSeed::with_atom_limit(AtomLimit::default());
        first_seed.configure_native_code_service(
            native_text_plan_input(&[]),
            dreamvm_jit_cranelift::native_code_service_factory(),
        );
        let first = first_seed
            .build_persistent_scheduler_with_environment(std::sync::Arc::new(
                dreamvm_resources::env_store::EnvStore::from_pairs(
                    std::iter::empty::<(&str, &str)>(),
                ),
            ))
            .expect("clock source initializes before the exact VM is published");
        let sibling = first.new_sibling(dreamvm_sched::SchedulerId(2));
        let first_plan = first
            .arc_environment()
            .native_text_plan()
            .expect("exact composition retains a plan")
            .clone();
        let sibling_plan = sibling
            .arc_environment()
            .native_text_plan()
            .expect("sibling shares the VM plan")
            .clone();

        assert!(std::sync::Arc::ptr_eq(&first_plan, &sibling_plan));
        assert_eq!(
            first_plan.limits(),
            dreamvm_native_code::VmNativeTextLimits::production()
        );

        let mut second_seed = SchedulerSeed::with_atom_limit(AtomLimit::default());
        second_seed.configure_native_code_service(
            native_text_plan_input(&[]),
            dreamvm_jit_cranelift::native_code_service_factory(),
        );
        let second = second_seed.build_persistent_scheduler();
        let second_plan = second
            .arc_environment()
            .native_text_plan()
            .expect("second exact VM retains its own plan")
            .clone();

        assert_eq!(first_plan.as_ref(), second_plan.as_ref());
        assert!(!std::sync::Arc::ptr_eq(&first_plan, &second_plan));

        first.begin_vm_shutdown();
        assert!(first.arc_environment().native_text_plan().is_none());
        assert!(sibling.arc_environment().native_text_plan().is_none());
    }

    #[test]
    fn vm_shutdown_consumes_native_service_once_before_term_close() {
        let builds = std::sync::Arc::new(AtomicUsize::new(0));
        let closes = std::sync::Arc::new(AtomicUsize::new(0));
        let mut seed = SchedulerSeed::with_atom_limit(AtomLimit::default());
        seed.configure_native_code_service(
            native_text_plan_input(&[]),
            dreamvm_native_code::NativeCodeServiceFactory::new(RecordingNativeServiceFactory {
                builds: std::sync::Arc::clone(&builds),
                closes: std::sync::Arc::clone(&closes),
            }),
        );
        let scheduler = seed.build_persistent_scheduler();
        let sibling = scheduler.new_sibling(dreamvm_sched::SchedulerId(2));

        assert_eq!(builds.load(Ordering::Relaxed), 1);
        assert!(scheduler.arc_environment().native_text_plan().is_some());
        assert!(std::sync::Arc::ptr_eq(
            &scheduler.arc_environment(),
            &sibling.arc_environment()
        ));
        scheduler.begin_vm_shutdown();
        assert_eq!(closes.load(Ordering::Relaxed), 1);
        assert!(scheduler.arc_environment().native_text_plan().is_none());
        assert_ne!(
            scheduler
                .arc_environment()
                .term_domain_lifecycle_snapshot()
                .phase,
            dreamvm_term::TermPublicationPhase::Open
        );

        scheduler.begin_vm_shutdown();
        assert_eq!(closes.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn native_service_observes_open_term_domain_during_close() {
        let environment = std::sync::Arc::new(std::sync::Mutex::new(None));
        let observed_phase = std::sync::Arc::new(std::sync::Mutex::new(None));
        let mut seed = SchedulerSeed::with_atom_limit(AtomLimit::default());
        seed.configure_native_code_service(
            native_text_plan_input(&[]),
            dreamvm_native_code::NativeCodeServiceFactory::new(CloseOrderNativeServiceFactory {
                environment: std::sync::Arc::clone(&environment),
                observed_phase: std::sync::Arc::clone(&observed_phase),
            }),
        );
        let scheduler = seed.build_persistent_scheduler();
        *environment
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(std::sync::Arc::downgrade(&scheduler.arc_environment()));

        scheduler.begin_vm_shutdown();

        assert_eq!(
            *observed_phase
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            Some(dreamvm_term::TermPublicationPhase::Open)
        );
        assert_ne!(
            scheduler
                .arc_environment()
                .term_domain_lifecycle_snapshot()
                .phase,
            dreamvm_term::TermPublicationPhase::Open
        );
    }

    #[test]
    fn concurrent_shutdown_waits_for_native_close_before_term_close() {
        let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel(1);
        let release =
            std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let closes = std::sync::Arc::new(AtomicUsize::new(0));
        let mut seed = SchedulerSeed::with_atom_limit(AtomLimit::default());
        seed.configure_native_code_service(
            native_text_plan_input(&[]),
            dreamvm_native_code::NativeCodeServiceFactory::new(BlockingNativeServiceFactory {
                entered: entered_tx,
                release: std::sync::Arc::clone(&release),
                closes: std::sync::Arc::clone(&closes),
                panic_after_release: false,
            }),
        );
        let first = seed.build_persistent_scheduler();
        let second = first.new_sibling(dreamvm_sched::SchedulerId(2));
        let environment = first.arc_environment();

        let first_close = std::thread::spawn(move || first.begin_vm_shutdown());
        entered_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("first shutdown reaches blocking native close");
        let (second_started_tx, second_started_rx) = std::sync::mpsc::sync_channel(1);
        let (second_done_tx, second_done_rx) = std::sync::mpsc::sync_channel(1);
        let second_close = std::thread::spawn(move || {
            second_started_tx
                .send(())
                .expect("test observes second shutdown start");
            second.begin_vm_shutdown();
            second_done_tx
                .send(())
                .expect("test observes second shutdown completion");
        });
        second_started_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("second shutdown caller starts");

        assert_eq!(
            environment.term_domain_lifecycle_snapshot().phase,
            dreamvm_term::TermPublicationPhase::Open
        );
        assert!(
            second_done_rx
                .recv_timeout(std::time::Duration::from_millis(100))
                .is_err(),
            "second shutdown cannot pass a native close still in progress"
        );

        let (released, wake) = &*release;
        *released
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
        wake.notify_all();
        first_close.join().expect("first shutdown completes");
        second_close.join().expect("second shutdown completes");
        second_done_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("second shutdown returns after native close");
        assert_eq!(closes.load(Ordering::Relaxed), 1);
        assert_ne!(
            environment.term_domain_lifecycle_snapshot().phase,
            dreamvm_term::TermPublicationPhase::Open
        );
    }

    #[test]
    fn native_close_unwind_releases_shutdown_waiters_before_resuming() {
        let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel(1);
        let release =
            std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let closes = std::sync::Arc::new(AtomicUsize::new(0));
        let mut seed = SchedulerSeed::with_atom_limit(AtomLimit::default());
        seed.configure_native_code_service(
            native_text_plan_input(&[]),
            dreamvm_native_code::NativeCodeServiceFactory::new(BlockingNativeServiceFactory {
                entered: entered_tx,
                release: std::sync::Arc::clone(&release),
                closes: std::sync::Arc::clone(&closes),
                panic_after_release: true,
            }),
        );
        let first = seed.build_persistent_scheduler();
        let second = first.new_sibling(dreamvm_sched::SchedulerId(2));
        let environment = first.arc_environment();

        let first_close = std::thread::spawn(move || {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                first.begin_vm_shutdown();
            }))
            .is_err()
        });
        entered_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("first shutdown reaches blocking native close");
        let (second_started_tx, second_started_rx) = std::sync::mpsc::sync_channel(1);
        let (second_done_tx, second_done_rx) = std::sync::mpsc::sync_channel(1);
        let second_close = std::thread::spawn(move || {
            second_started_tx
                .send(())
                .expect("test observes second shutdown start");
            second.begin_vm_shutdown();
            second_done_tx
                .send(())
                .expect("test observes second shutdown completion");
        });
        second_started_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("second shutdown caller starts");
        assert_eq!(
            environment.term_domain_lifecycle_snapshot().phase,
            dreamvm_term::TermPublicationPhase::Open
        );
        assert!(
            second_done_rx
                .recv_timeout(std::time::Duration::from_millis(100))
                .is_err(),
            "second shutdown cannot pass a native close that will unwind"
        );

        let (released, wake) = &*release;
        *released
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
        wake.notify_all();
        assert!(
            first_close.join().expect("first shutdown reports unwind"),
            "the initiating caller resumes the backend unwind"
        );
        second_close
            .join()
            .expect("waiting shutdown completes after unwind cleanup");
        second_done_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("second shutdown returns after unwind cleanup");
        assert_eq!(closes.load(Ordering::Relaxed), 1);
        assert_ne!(
            environment.term_domain_lifecycle_snapshot().phase,
            dreamvm_term::TermPublicationPhase::Open
        );
    }

    #[test]
    fn environment_drop_is_a_fail_safe_native_service_close() {
        let builds = std::sync::Arc::new(AtomicUsize::new(0));
        let closes = std::sync::Arc::new(AtomicUsize::new(0));
        {
            let mut seed = SchedulerSeed::with_atom_limit(AtomLimit::default());
            seed.configure_native_code_service(
                native_text_plan_input(&[]),
                dreamvm_native_code::NativeCodeServiceFactory::new(RecordingNativeServiceFactory {
                    builds: std::sync::Arc::clone(&builds),
                    closes: std::sync::Arc::clone(&closes),
                }),
            );
            let scheduler = seed.build_persistent_scheduler();
            assert!(scheduler.arc_environment().native_text_plan().is_some());
        }

        assert_eq!(builds.load(Ordering::Relaxed), 1);
        assert_eq!(closes.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn inexact_native_text_expectation_leaves_no_vm_plan() {
        let mut seed = SchedulerSeed::with_atom_limit(AtomLimit::default());
        seed.configure_native_code_service(
            native_text_plan_input(&["clock"]),
            dreamvm_jit_cranelift::native_code_service_factory(),
        );
        let scheduler = seed.build_persistent_scheduler();

        assert!(scheduler.arc_environment().native_text_plan().is_none());
    }

    #[test]
    fn separate_vms_keep_independent_atom_tables() {
        let limit = AtomLimit::new(32_768).expect("supported atom limit");
        let first = Vm::with_atom_limit(limit)
            .build_persistent_scheduler()
            .unwrap();
        let second = Vm::with_atom_limit(limit)
            .build_persistent_scheduler()
            .unwrap();

        assert!(!std::sync::Arc::ptr_eq(
            &first.arc_atom_table(),
            &second.arc_atom_table()
        ));
        first.atom_table().intern("first_vm_atom").unwrap();
        assert!(second.atom_table().existing("first_vm_atom").is_none());
    }

    /// The VM owns a live tokio runtime, and entering its handle (as the
    /// `call`/`run_scheduled` paths do) makes `Handle::current()` resolve on
    /// the executing thread without making that thread a runtime worker. This
    /// is the exact invariant the async `gen_tcp:*` BIFs rely on:
    /// `Handle::current().block_on(..)` is valid on a non-worker thread with
    /// an entered handle, and panics inside a worker task.
    #[test]
    fn vm_runtime_handle_resolves_when_entered() {
        let vm = Vm::new();
        // Before entering, this thread has no ambient runtime.
        assert!(tokio::runtime::Handle::try_current().is_err());

        let _guard = vm.runtime.handle().enter();
        let handle = tokio::runtime::Handle::try_current()
            .expect("entering the VM runtime handle must make Handle::current() resolve");

        // block_on is valid here: non-worker thread, entered handle. If the
        // entered thread were a worker task, this would panic.
        let sum = handle.block_on(async { 2 + 2 });
        assert_eq!(sum, 4);
    }

    #[test]
    fn vm_default_works() {
        let vm = Vm::default();
        let err = vm
            .call(
                "factorial",
                "fact",
                &[OwnedTerm::portable_small(0).unwrap()],
            )
            .unwrap_err();
        assert!(matches!(err, VmError::UnknownModule(_)));
    }

    // -----------------------------------------------------------------------
    // Load
    // -----------------------------------------------------------------------

    #[test]
    fn load_factorial_beam_succeeds() {
        let mut vm = Vm::new();
        let path = dreamvm_test_fixtures::fixture_path("factorial");
        vm.load(&path).expect("factorial.beam must load cleanly");
    }

    #[test]
    fn load_nonexistent_beam_returns_load_error() {
        let mut vm = Vm::new();
        let err = vm.load("/tmp/does-not-exist-dream-test.beam").unwrap_err();
        assert!(
            matches!(err, VmError::LoadError(_)),
            "expected LoadError for nonexistent file, got: {err:?}"
        );
    }

    #[test]
    fn load_all_fixtures_succeed() {
        // Flat fixtures use fixture_path; OTP fixtures are loaded from bytes
        // (they share the same prefix-pathed include_bytes!).
        // OTP behaviour fixtures (otp/* names) use 30+ opcodes that are not
        // yet in dreamvm-ir; loading them via IR will fail. Those are covered
        // by separate parse-only tests below.
        let mut vm = Vm::new();
        for &name in &[
            "arith",
            "compare",
            "ets_basic_test",
            "exceptions",
            "factorial",
            "g1_app",
            "g1_counter",
            "g1_crasher",
            "g1_supervisor",
            "gc_stress",
            "guards",
            "ring",
        ] {
            let path = dreamvm_test_fixtures::fixture_path(name);
            vm.load(&path)
                .unwrap_or_else(|e| panic!("{name}.beam must load cleanly: {e}"));
        }
    }

    // -----------------------------------------------------------------------
    // Call: factorial correctness
    // -----------------------------------------------------------------------

    #[test]
    fn call_factorial_0_returns_1() {
        let mut vm = Vm::new();
        vm.load(dreamvm_test_fixtures::fixture_path("factorial"))
            .unwrap();
        let result = vm
            .call(
                "factorial",
                "fact",
                &[OwnedTerm::portable_small(0).unwrap()],
            )
            .expect("fact(0) must not error");
        assert_eq!(run_value_small(&result), Some(1), "fact(0) must return 1");
    }

    #[test]
    fn call_factorial_20_returns_correct_value() {
        let mut vm = Vm::new();
        vm.load(dreamvm_test_fixtures::fixture_path("factorial"))
            .unwrap();
        let result = vm
            .call(
                "factorial",
                "fact",
                &[OwnedTerm::portable_small(20).unwrap()],
            )
            .expect("fact(20) must not error");
        assert_eq!(
            erly_etf::term_to_i64(&run_value_etf(result)),
            Some(2_432_902_008_176_640_000),
            "fact(20) must return 2_432_902_008_176_640_000"
        );
    }

    // -----------------------------------------------------------------------
    // Call: error paths
    // -----------------------------------------------------------------------

    #[test]
    fn call_unknown_module_returns_unknown_module_error() {
        let vm = Vm::new();
        let err = vm.call("nonexistent_module_xyz", "foo", &[]).unwrap_err();
        assert!(
            matches!(err, VmError::UnknownModule(_)),
            "expected UnknownModule, got: {err:?}"
        );
    }

    #[test]
    fn call_unknown_function_returns_unknown_function_error() {
        let mut vm = Vm::new();
        vm.load(dreamvm_test_fixtures::fixture_path("factorial"))
            .unwrap();
        let err = vm
            .call(
                "factorial",
                "nonexistent_fn_xyz",
                &[OwnedTerm::portable_small(1).unwrap()],
            )
            .unwrap_err();
        assert!(
            matches!(err, VmError::UnknownFunction { .. }),
            "expected UnknownFunction, got: {err:?}"
        );
    }

    #[test]
    fn call_wrong_arity_returns_unknown_function_error() {
        let mut vm = Vm::new();
        vm.load(dreamvm_test_fixtures::fixture_path("factorial"))
            .unwrap();
        // fact/1 exists but fact/3 does not.
        let err = vm
            .call(
                "factorial",
                "fact",
                &[
                    OwnedTerm::portable_small(1).unwrap(),
                    OwnedTerm::portable_small(2).unwrap(),
                    OwnedTerm::portable_small(3).unwrap(),
                ],
            )
            .unwrap_err();
        assert!(
            matches!(err, VmError::UnknownFunction { arity: 3, .. }),
            "expected UnknownFunction with arity 3, got: {err:?}"
        );
    }

    // -----------------------------------------------------------------------
    // Call: other fixtures
    // -----------------------------------------------------------------------

    #[test]
    fn call_arith_add_returns_correct_value() {
        let mut vm = Vm::new();
        vm.load(dreamvm_test_fixtures::fixture_path("arith"))
            .unwrap();
        let result = vm
            .call(
                "arith",
                "add",
                &[
                    OwnedTerm::portable_small(3).unwrap(),
                    OwnedTerm::portable_small(4).unwrap(),
                ],
            )
            .expect("arith:add/2 must not error");
        assert_eq!(run_value_small(&result), Some(7), "add(3, 4) must return 7");
    }

    #[test]
    fn call_guards_is_int_returns_true_for_integer() {
        let mut vm = Vm::new();
        vm.load(dreamvm_test_fixtures::fixture_path("guards"))
            .unwrap();
        let result = vm
            .call("guards", "is_int", &[OwnedTerm::portable_small(1).unwrap()])
            .expect("guards:is_int/1 must not error");
        // Result should be the atom `true`.
        assert!(
            run_value_atom(&result).is_some(),
            "is_int(1) must return an atom"
        );
    }

    #[test]
    fn call_exceptions_raise_error_returns_call_error() {
        let mut vm = Vm::new();
        vm.load(dreamvm_test_fixtures::fixture_path("exceptions"))
            .unwrap();
        let err = vm
            .call(
                "exceptions",
                "raise_error",
                &[OwnedTerm::portable_small(1).unwrap()],
            )
            .unwrap_err();
        assert!(
            matches!(err, VmError::CallError(_)),
            "raise_error/1 must return CallError, got: {err:?}"
        );
    }

    // -----------------------------------------------------------------------
    // Atom-table failure paths: user-supplied names that the table refuses
    // (cap exhaustion or the 255-byte BEAM limit) must surface as a typed
    // `VmError::AtomTableError`, never panic the VM. OTP fails the operation
    // and keeps running; resilience.md forbids `unwrap` on user input.
    //
    // An over-length name exercises the exact `intern` failure the cap path
    // hits, deterministically and cheaply (no need to fill a 1M-atom table).
    // -----------------------------------------------------------------------

    #[test]
    fn call_overlong_function_name_returns_atom_table_error() {
        let mut vm = Vm::new();
        vm.load(dreamvm_test_fixtures::fixture_path("factorial"))
            .unwrap();
        // 256 chars exceeds BEAM's 255-byte atom limit; `intern` returns
        // Err(NameTooLong). Before the fix this `.expect()`'d and panicked.
        let overlong = "f".repeat(256);
        let err = vm
            .call(
                "factorial",
                &overlong,
                &[OwnedTerm::portable_small(1).unwrap()],
            )
            .unwrap_err();
        assert!(
            matches!(err, VmError::AtomTableError(_)),
            "overlong function name must return AtomTableError, got: {err:?}"
        );
    }

    #[test]
    fn run_scheduled_overlong_function_name_returns_atom_table_error() {
        let mut vm = Vm::new();
        vm.load(dreamvm_test_fixtures::fixture_path("ring"))
            .unwrap();
        let overlong = "f".repeat(256);
        let args = [OwnedTerm::portable_small(1).unwrap()];
        let err = vm.run_scheduled("ring", &overlong, &args).unwrap_err();
        assert!(
            matches!(err, VmError::AtomTableError(_)),
            "overlong function name must return AtomTableError, got: {err:?}"
        );
    }

    // -----------------------------------------------------------------------
    // Load idempotency: loading the same module twice replaces the entry.
    // -----------------------------------------------------------------------

    #[test]
    fn load_same_module_twice_replaces_silently() {
        let mut vm = Vm::new();
        let path = dreamvm_test_fixtures::fixture_path("factorial");
        vm.load(&path).unwrap();
        // Second load must not error.
        vm.load(&path).unwrap();
        // Calling must still work.
        let result = vm
            .call(
                "factorial",
                "fact",
                &[OwnedTerm::portable_small(5).unwrap()],
            )
            .unwrap();
        assert_eq!(
            run_value_small(&result),
            Some(120),
            "fact(5) must return 120"
        );
    }

    // -----------------------------------------------------------------------
    // OTP behavior callback fixtures
    // -----------------------------------------------------------------------

    /// Build an atom term using the VM's own atom table.
    fn atom_term(vm: &Vm, name: &str) -> OwnedTerm {
        let idx = vm
            .seed
            .atom_table
            .intern(name)
            .expect("atom table cap exceeded");
        OwnedTerm::portable_atom(idx.atom().clone())
    }

    // -----------------------------------------------------------------------
    // Verify that the callback modules parse and lower before exercising their
    // individual callback contracts below.
    //
    // OTP citation: g1_counter.erl uses gen_server callbacks as defined in
    //   ~/github/erlang/otp/lib/stdlib/src/gen_server.erl (init/1,
    //   handle_call/3, handle_cast/2, terminate/2).
    // -----------------------------------------------------------------------

    #[test]
    fn counter_callback_loads_and_lowers_to_ir() {
        let mut vm = Vm::new();
        let bytes = dreamvm_test_fixtures::fixture_bytes("g1_counter");
        vm.load_bytes(bytes)
            .expect("g1_counter.beam must parse and lower to IR without error");
    }

    #[test]
    fn crashing_callback_loads_and_lowers_to_ir() {
        let mut vm = Vm::new();
        let bytes = dreamvm_test_fixtures::fixture_bytes("g1_crasher");
        vm.load_bytes(bytes)
            .expect("g1_crasher.beam must parse and lower to IR without error");
    }

    #[test]
    fn supervisor_callback_loads_and_lowers_to_ir() {
        // g1_supervisor.erl uses a map literal for its supervisor flags.
        let mut vm = Vm::new();
        let bytes = dreamvm_test_fixtures::fixture_bytes("g1_supervisor");
        vm.load_bytes(bytes)
            .expect("g1_supervisor.beam must parse and lower to IR without error");
    }

    #[test]
    fn application_callback_loads_and_lowers_to_ir() {
        let mut vm = Vm::new();
        let bytes = dreamvm_test_fixtures::fixture_bytes("g1_app");
        vm.load_bytes(bytes)
            .expect("g1_app.beam must parse and lower to IR without error");
    }

    // -----------------------------------------------------------------------
    // Counter callback contracts under the arguments supplied by gen_server.
    //
    // OTP citation: gen_server.erl handle_msg/5 calls handle_call/3 with the
    //   raw Request, a {Pid, Tag} From tuple, and the current State. The
    //   callback must return {reply, Reply, NewState}.
    // -----------------------------------------------------------------------

    #[test]
    fn counter_init_returns_ok_zero() {
        // init/1 called with [] must return {ok, 0}.
        // OTP: gen_server.erl init_it/6 calls Module:init(Args) and expects
        //   {ok, State} | {ok, State, ...} | {stop, Reason} | ignore.
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g1_counter"))
            .unwrap();

        let result = vm
            .call("g1_counter", "init", &[OwnedTerm::portable_nil()])
            .expect("g1_counter:init/1 must not error");

        // Expected: {ok, 0}
        match &run_value_etf(result) {
            TestEtfTerm::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    matches!(&elems[0], TestEtfTerm::Atom(_)),
                    "first element of init/1 result must be an atom (ok)"
                );
                assert_eq!(
                    elems[1],
                    TestEtfTerm::SmallInteger(0),
                    "second element of init/1 result must be 0 (initial state)"
                );
            }
            other => panic!("init/1 must return a 2-tuple, got: {:?}", other),
        }
    }

    #[test]
    fn counter_handle_call_increment_returns_reply_ok_incremented() {
        // handle_call(increment, From, State) -> {reply, ok, State+1}.
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g1_counter"))
            .unwrap();

        let increment_atom = atom_term(&vm, "increment");
        let dummy_pid = OwnedTerm::portable_nil(); // simplified; From is ignored by the callback.
        let state = OwnedTerm::portable_small(5).unwrap();

        let result = vm
            .call(
                "g1_counter",
                "handle_call",
                &[increment_atom, dummy_pid, state],
            )
            .expect("g1_counter:handle_call/3 must not error");

        // Expected: {reply, ok, 6}
        match &run_value_etf(result) {
            TestEtfTerm::Tuple(elems) if elems.len() == 3 => {
                assert!(
                    matches!(&elems[0], TestEtfTerm::Atom(_)),
                    "tag must be an atom (reply)"
                );
                assert!(
                    matches!(&elems[1], TestEtfTerm::Atom(_)),
                    "reply value must be an atom (ok)"
                );
                assert_eq!(
                    elems[2],
                    TestEtfTerm::SmallInteger(6),
                    "new state must be 6 (5+1)"
                );
            }
            other => panic!(
                "handle_call(increment) must return a 3-tuple, got: {:?}",
                other
            ),
        }
    }

    #[test]
    fn counter_handle_call_get_count_returns_reply_state_state() {
        // handle_call(get_count, From, State) -> {reply, State, State}.
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g1_counter"))
            .unwrap();

        let get_count_atom = atom_term(&vm, "get_count");
        let dummy_pid = OwnedTerm::portable_nil();
        let state = OwnedTerm::portable_small(42).unwrap();

        let result = vm
            .call(
                "g1_counter",
                "handle_call",
                &[get_count_atom, dummy_pid, state],
            )
            .expect("g1_counter:handle_call(get_count) must not error");

        // Expected: {reply, 42, 42}
        match &run_value_etf(result) {
            TestEtfTerm::Tuple(elems) if elems.len() == 3 => {
                assert!(
                    matches!(&elems[0], TestEtfTerm::Atom(_)),
                    "tag must be an atom (reply)"
                );
                assert_eq!(
                    elems[1],
                    TestEtfTerm::SmallInteger(42),
                    "reply value must be 42"
                );
                assert_eq!(
                    elems[2],
                    TestEtfTerm::SmallInteger(42),
                    "new state must be 42"
                );
            }
            other => panic!(
                "handle_call(get_count, _, 42) must return a 3-tuple, got: {:?}",
                other
            ),
        }
    }

    #[test]
    fn counter_handle_cast_returns_noreply() {
        // handle_cast(_, State) -> {noreply, State}.
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g1_counter"))
            .unwrap();

        let some_msg = atom_term(&vm, "some_message");
        let state = OwnedTerm::portable_small(7).unwrap();

        let result = vm
            .call("g1_counter", "handle_cast", &[some_msg, state])
            .expect("g1_counter:handle_cast/2 must not error");

        // Expected: {noreply, 7}
        match &run_value_etf(result) {
            TestEtfTerm::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    matches!(&elems[0], TestEtfTerm::Atom(_)),
                    "tag must be an atom (noreply)"
                );
                assert_eq!(
                    elems[1],
                    TestEtfTerm::SmallInteger(7),
                    "state must be unchanged (7)"
                );
            }
            other => panic!("handle_cast(_, 7) must return a 2-tuple, got: {:?}", other),
        }
    }

    #[test]
    fn counter_terminate_returns_ok() {
        // terminate(Reason, State) -> ok.
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g1_counter"))
            .unwrap();

        let normal = atom_term(&vm, "normal");
        let state = OwnedTerm::portable_small(0).unwrap();

        let result = vm
            .call("g1_counter", "terminate", &[normal, state])
            .expect("g1_counter:terminate/2 must not error");

        assert!(
            run_value_atom(&result).is_some(),
            "terminate/2 must return an atom (ok), got: {:?}",
            result
        );
    }

    // -----------------------------------------------------------------------
    // Crashing-worker callback contracts used by the supervisor fixtures.
    //
    // OTP citation: supervisor.erl restart_child/2 restarts a child after
    //   an exit signal. The supervisor calls child_spec.start = {M, F, A}
    //   which eventually calls M:init/1 again.
    // -----------------------------------------------------------------------

    #[test]
    fn crashing_worker_init_returns_ok_alive() {
        // init/1 must return {ok, alive}.
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g1_crasher"))
            .unwrap();

        let result = vm
            .call("g1_crasher", "init", &[OwnedTerm::portable_nil()])
            .expect("g1_crasher:init/1 must not error");

        match &run_value_etf(result) {
            TestEtfTerm::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    matches!(&elems[0], TestEtfTerm::Atom(_)),
                    "first element must be an atom (ok)"
                );
                assert!(
                    matches!(&elems[1], TestEtfTerm::Atom(_)),
                    "second element must be an atom (alive)"
                );
            }
            other => panic!("g1_crasher:init/1 must return a 2-tuple, got: {:?}", other),
        }
    }

    #[test]
    fn crashing_worker_ping_returns_pong() {
        // handle_call(ping, _, State) -> {reply, pong, State}.
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g1_crasher"))
            .unwrap();

        let ping = atom_term(&vm, "ping");
        let dummy_from = OwnedTerm::portable_nil();
        let alive = atom_term(&vm, "alive");

        let result = vm
            .call("g1_crasher", "handle_call", &[ping, dummy_from, alive])
            .expect("g1_crasher:handle_call(ping) must not error");

        match &run_value_etf(result) {
            TestEtfTerm::Tuple(elems) if elems.len() == 3 => {
                assert!(
                    matches!(&elems[1], TestEtfTerm::Atom(_)),
                    "reply must be an atom (pong)"
                );
            }
            other => panic!(
                "g1_crasher:handle_call(ping) must return a 3-tuple, got: {:?}",
                other
            ),
        }
    }

    // -----------------------------------------------------------------------
    // Application callback exports.
    //
    // OTP citation: application.erl start/2 calls the application callback
    //   Module:start(Type, StartArgs) which must return {ok, Pid}.
    // -----------------------------------------------------------------------

    #[test]
    fn application_start_and_stop_callbacks_are_exported() {
        // The application module must expose both OTP callbacks.
        let bytes = dreamvm_test_fixtures::fixture_bytes("g1_app");
        let module_repr =
            dreamvm_loader::parse_beam(bytes).expect("g1_app.beam must parse without error");
        let exports: Vec<_> = module_repr
            .exports
            .iter()
            .filter(|e| e.name.as_str() == "start" && e.arity == 2)
            .collect();
        assert!(
            !exports.is_empty(),
            "g1_app must export start/2 (OTP application callback)"
        );
        let stop_exports: Vec<_> = module_repr
            .exports
            .iter()
            .filter(|e| e.name.as_str() == "stop" && e.arity == 1)
            .collect();
        assert!(
            !stop_exports.is_empty(),
            "g1_app must export stop/1 (OTP application callback)"
        );
    }

    // -----------------------------------------------------------------------
    // Core OTP behavior modules must parse and lower to DREAM IR.
    //
    // OTP citation: gen_server.erl, gen.erl, proc_lib.erl, supervisor.erl,
    //   gen_statem.erl, application.erl from ~/github/erlang/otp/lib/stdlib/.
    // -----------------------------------------------------------------------

    #[test]
    fn otp_gen_server_lowers_to_ir() {
        let mut vm = Vm::new();
        let bytes = dreamvm_test_fixtures::otp_fixture_bytes("gen_server")
            .expect("gen_server fixture must be registered");
        vm.load_bytes(bytes)
            .expect("otp/gen_server.beam must lower to IR without error");
    }

    #[test]
    fn otp_gen_lowers_to_ir() {
        let mut vm = Vm::new();
        let bytes = dreamvm_test_fixtures::otp_fixture_bytes("gen")
            .expect("gen fixture must be registered");
        vm.load_bytes(bytes)
            .expect("otp/gen.beam must lower to IR without error");
    }

    #[test]
    fn otp_proc_lib_lowers_to_ir() {
        let mut vm = Vm::new();
        let bytes = dreamvm_test_fixtures::otp_fixture_bytes("proc_lib")
            .expect("proc_lib fixture must be registered");
        vm.load_bytes(bytes)
            .expect("otp/proc_lib.beam must lower to IR without error");
    }

    #[test]
    fn otp_supervisor_lowers_to_ir() {
        let mut vm = Vm::new();
        let bytes = dreamvm_test_fixtures::otp_fixture_bytes("supervisor")
            .expect("supervisor fixture must be registered");
        vm.load_bytes(bytes)
            .expect("otp/supervisor.beam must lower to IR without error");
    }

    #[test]
    fn otp_gen_statem_lowers_to_ir() {
        let mut vm = Vm::new();
        let bytes = dreamvm_test_fixtures::otp_fixture_bytes("gen_statem")
            .expect("gen_statem fixture must be registered");
        vm.load_bytes(bytes)
            .expect("otp/gen_statem.beam must lower to IR without error");
    }

    #[test]
    fn otp_application_lowers_to_ir() {
        let mut vm = Vm::new();
        let bytes = dreamvm_test_fixtures::otp_fixture_bytes("application")
            .expect("application fixture must be registered");
        vm.load_bytes(bytes)
            .expect("otp/application.beam must lower to IR without error");
    }

    // -----------------------------------------------------------------------
    // OTP fixture loading: verify all OTP .beam files parse without error.
    //
    // Note: some of the wider OTP modules (code, lists, maps, io, io_lib, etc.)
    // are not yet fully lowerable (pending additional opcode coverage); these
    // tests check parse-only (format validity) for the full 13-module set.
    // -----------------------------------------------------------------------

    #[test]
    fn otp_gen_server_beam_parses_as_valid_beam() {
        let bytes = dreamvm_test_fixtures::otp_fixture_bytes("gen_server")
            .expect("gen_server fixture must be registered");
        let module_repr = dreamvm_loader::parse_beam(bytes)
            .expect("otp/gen_server.beam must parse without error");
        assert_eq!(
            module_repr.name.as_str(),
            "gen_server",
            "module name must be gen_server"
        );
        assert!(
            !module_repr.functions.is_empty(),
            "gen_server.beam must have functions"
        );
    }

    #[test]
    fn otp_supervisor_beam_parses_as_valid_beam() {
        let bytes = dreamvm_test_fixtures::otp_fixture_bytes("supervisor")
            .expect("supervisor fixture must be registered");
        let module_repr = dreamvm_loader::parse_beam(bytes)
            .expect("otp/supervisor.beam must parse without error");
        assert_eq!(
            module_repr.name.as_str(),
            "supervisor",
            "module name must be supervisor"
        );
    }

    #[test]
    fn otp_all_behaviour_modules_parse_as_valid_beam() {
        // Verify all 13 OTP fixtures parse without format errors.
        for &name in dreamvm_test_fixtures::list_otp_fixtures() {
            let bytes = dreamvm_test_fixtures::otp_fixture_bytes(name)
                .unwrap_or_else(|| panic!("otp/{name} must be registered"));
            let module_repr = dreamvm_loader::parse_beam(bytes)
                .unwrap_or_else(|e| panic!("otp/{name}.beam must parse: {e}"));
            assert_eq!(
                module_repr.name.as_str(),
                name,
                "otp/{name}.beam module name must match"
            );
        }
    }

    #[test]
    fn otp_gen_server_exports_expected_callbacks() {
        // Verify that the gen_server module exports the entry points that
        // DREAM's user fixture modules depend on: start_link/3, call/2,
        // cast/2, stop/1.
        let bytes = dreamvm_test_fixtures::otp_fixture_bytes("gen_server").unwrap();
        let module_repr = dreamvm_loader::parse_beam(bytes).unwrap();
        let exports: std::collections::HashSet<(&str, u32)> = module_repr
            .exports
            .iter()
            .map(|e| (e.name.as_str(), e.arity))
            .collect();
        for (f, a) in &[("start_link", 3u32), ("call", 2), ("cast", 2), ("stop", 1)] {
            assert!(
                exports.contains(&(*f, *a)),
                "gen_server must export {f}/{a}"
            );
        }
    }

    // -----------------------------------------------------------------------
    // Merged BIF table resolution
    //
    // build_bif_table() merges erlang:*, lists:*, maps:*, crypto:*,
    // persistent_term:*, asn1rt_nif:*, and inet providers into one table.
    // Genuine OTP bytecode owns wrappers such as maps:new/0 and crypto:hash/2;
    // private NIF providers resolve only through the loader interception path.
    // Scheduler construction installs its own canonical fiber bootstrap.
    // -----------------------------------------------------------------------

    #[test]
    fn merged_table_resolves_erlang_add() {
        // Baseline: the static erlang:+/2 must still be present after extending.
        let table = build_bif_table();
        assert!(
            table.lookup("erlang", "+", 2).is_some(),
            "erlang:+/2 must resolve in the merged BIF table"
        );
    }

    #[test]
    fn merged_table_resolves_scheduler_fiber_bootstrap() {
        std::thread::Builder::new()
            .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
            .spawn(|| {
                let scheduler = dreamvm_sched::Scheduler::new(
                    dreamvm_atom_table::AtomTable::default(),
                    build_bif_table(),
                )
                .expect("qualified test VM clock");
                assert!(
                    scheduler
                        .arc_environment()
                        .bifs
                        .bif_table
                        .lookup(
                            dreamvm_sched::fiber::FIBER_MODULE,
                            dreamvm_sched::fiber::FIBER_BOOT_TRAP_FN,
                            1,
                        )
                        .is_some(),
                    "scheduler construction installs the canonical fiber bootstrap"
                );
            })
            .expect("spawn canonical interpreter stack")
            .join()
            .expect("fiber bootstrap assertion completes");
    }

    #[test]
    fn production_bif_cost_overlay_is_explicitly_empty() {
        let table = build_bif_table();
        assert!(
            table.cost_overlay().entries().is_empty(),
            "production must not ship an unreviewed calibrated default"
        );
    }

    #[test]
    fn merged_table_preserves_lists_wrappers_and_reverse_primitive() {
        let table = build_bif_table();
        assert!(
            table.lookup("lists", "reverse", 2).is_some(),
            "lists:reverse/2 retains its canonical native provider"
        );
        assert!(
            table.lookup("lists", "reverse", 1).is_none(),
            "lists:reverse/1 enters the loaded OTP wrapper"
        );
        assert!(
            table.lookup("lists", "suffix", 2).is_none(),
            "lists:suffix/2 enters the loaded OTP wrapper"
        );
    }

    #[test]
    fn merged_table_resolves_selected_maps_provider() {
        let table = build_bif_table();
        assert!(
            table.lookup("maps", "from_list", 1).is_some(),
            "the selected maps:from_list/1 provider must resolve"
        );
    }

    #[test]
    fn merged_table_resolves_private_crypto_hash_provider() {
        let table = build_bif_table();
        assert!(
            table
                .lookup_nif_intercept("crypto", "hash_nif", 2)
                .is_some(),
            "the genuine crypto wrapper must resolve its private NIF provider"
        );
        assert!(table.lookup("crypto", "hash", 2).is_none());
        assert!(table.lookup("crypto", "hash_nif", 2).is_none());
    }

    #[test]
    fn merged_table_resolves_persistent_term_get() {
        let table = build_bif_table();
        let bif_ref = table
            .lookup("persistent_term", "get", 1)
            .expect("persistent_term:get/1 must resolve in the merged BIF table");
        assert_eq!(
            table
                .entry_view(bif_ref)
                .expect("persistent_term:get/1 entry view")
                .cost_metadata,
            dreamvm_bif_traits::BifCostMetadata::explicit(
                dreamvm_bif_traits::ReductionChargeOwner::RuntimeIntercept,
                dreamvm_bif_traits::BifSchedule::Normal,
            ),
            "structured aggregation must preserve runtime-intercept metadata",
        );
    }

    #[test]
    fn merged_table_resolves_asn1rt_nif_encode_per_complete() {
        let table = build_bif_table();
        assert!(
            table
                .lookup("asn1rt_nif", "encode_per_complete", 1)
                .is_some(),
            "asn1rt_nif:encode_per_complete/1 must resolve in the merged BIF table"
        );
    }

    #[test]
    fn merged_table_resolves_gen_tcp_listen() {
        let table = build_bif_table();
        assert!(
            table.lookup("gen_tcp", "listen", 2).is_some(),
            "gen_tcp:listen/2 must resolve in the merged BIF table"
        );
    }

    #[test]
    fn merged_table_keeps_os_mon_public_modules_in_bytecode() {
        let table = build_bif_table();
        assert!(table.lookup("os_mon", "init", 1).is_some());
        for (module, function, arity) in [
            ("cpu_sup", "util", 1),
            ("memsup", "get_memory_data", 0),
            ("disksup", "get_disk_data", 0),
        ] {
            assert!(
                table.lookup(module, function, arity).is_none(),
                "{module}:{function}/{arity} must run as OTP bytecode"
            );
        }
    }

    #[test]
    fn merged_table_does_not_resolve_ets_new() {
        // ets:new/2 is NOT in the pure BifTable; it routes via EtsBifTable.
        let table = build_bif_table();
        assert!(
            table.lookup("ets", "new", 2).is_none(),
            "ets:new/2 must NOT resolve in the pure BifTable (routes via EtsBifTable)"
        );
    }

    #[test]
    fn merged_table_leaves_ssl_listen_to_otp_bytecode() {
        let table = build_bif_table();
        assert!(
            table.lookup("ssl", "listen", 2).is_none(),
            "ssl:listen/2 must resolve through OTP bytecode"
        );
    }

    #[test]
    fn merged_table_resolves_prim_file_read_file() {
        // `application:load/1` needs these functions in the canonical table;
        // otherwise `application_controller:prim_consult` fails before it can
        // read the first `.app` file.
        let table = build_bif_table();
        assert!(
            table.lookup("prim_file", "read_file", 1).is_some(),
            "prim_file:read_file/1 must resolve in the merged BIF table"
        );
        assert!(
            table.lookup("erl_prim_loader", "read_file", 1).is_some(),
            "erl_prim_loader:read_file/1 must resolve in the merged BIF table"
        );
    }

    // -----------------------------------------------------------------------
    // File loading from interpreted Erlang
    //
    // The driver fixture `file_bif_test` calls each BIF directly and returns
    // the reply term verbatim, so the Rust side asserts on the actual
    // BEAM-level shape application_controller:prim_consult would see when it
    // does the `case erl_prim_loader:read_file(F) of {ok, B} -> ...` step.
    //
    // OTP citations:
    //   prim_file:read_file/1      -- erts/preloaded/src/prim_file.erl:564
    //   erl_prim_loader:read_file  -- erts/preloaded/src/erl_prim_loader.erl:298
    //   application_controller     -- lib/kernel/src/application_controller.erl:1533
    // -----------------------------------------------------------------------

    /// Stage a `.app` file under a fresh tempdir and return its path.
    fn write_demo_app_file(dir: &tempfile::TempDir) -> std::path::PathBuf {
        let path = dir.path().join("demo.app");
        std::fs::write(
            &path,
            b"{application, demo, [\
                {description, \"file_bif_test fixture\"}, \
                {vsn, \"0.1.0\"}, \
                {modules, []}, \
                {applications, [kernel, stdlib]} \
              ]}.\n",
        )
        .expect("staging the demo .app file");
        path
    }

    fn run_file_bif(
        vm: &Vm,
        function: &str,
        path: &std::path::Path,
    ) -> Result<VmRunValue, VmError> {
        vm.run_scheduled_etf(
            "file_bif_test",
            function,
            &[TestEtfTerm::Binary(
                path.as_os_str().as_encoded_bytes().to_vec(),
            )],
        )
    }

    fn build_file_bif_vm() -> Vm {
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("file_bif_test"))
            .expect("file_bif_test.beam must load");
        vm
    }

    #[test]
    fn prim_file_read_file_returns_ok_binary_for_real_dot_app() {
        // Read a real `.app` file from interpreted Erlang. This drives the
        // equivalent of
        // `prim_consult/1`'s first step from interpreted Erlang and verifies
        // the reply term is `{ok, <binary containing 'application'>}`.
        let dir = tempfile::TempDir::new().expect("tempdir");
        let app_path = write_demo_app_file(&dir);

        let vm = build_file_bif_vm();
        let result = run_file_bif(&vm, "read", &app_path)
            .expect("file_bif_test:read/1 must complete without error");

        // Expect `{ok, Bin}` where Bin includes "application" so we know the
        // BIF returned the actual file bytes (not a placeholder / empty
        // binary).
        let result = run_value_etf(result);
        let TestEtfTerm::Tuple(elems) = &result else {
            panic!("expected {{ok, Bin}} tuple, got {result:?}");
        };
        assert_eq!(elems.len(), 2);
        let TestEtfTerm::Atom(tag) = &elems[0] else {
            panic!("expected `ok` atom tag, got {:?}", elems[0]);
        };
        assert_eq!(tag.as_str(), "ok");
        let TestEtfTerm::Binary(bytes) = &elems[1] else {
            panic!("expected binary payload, got {:?}", elems[1]);
        };
        assert!(
            std::str::from_utf8(bytes)
                .map(|s| s.contains("application") && s.contains("demo"))
                .unwrap_or(false),
            "binary should be the .app file contents, got {:?}",
            String::from_utf8_lossy(bytes)
        );
    }

    #[test]
    fn erl_prim_loader_read_file_collapses_failure_to_bare_error() {
        // `erl_prim_loader:read_file/1` is the entry point
        // `application_controller:prim_consult` calls. Its
        // gen_server contract is `{ok, Bin} | error` (no posix-tuple
        // shape); verify the bare-atom collapse holds end-to-end from
        // interpreted bytecode.
        let dir = tempfile::TempDir::new().expect("tempdir");
        let missing = dir.path().join("no_such.app");

        let vm = build_file_bif_vm();
        let result = run_file_bif(&vm, "loader_read", &missing)
            .expect("file_bif_test:loader_read/1 must complete without error");

        let result = run_value_etf(result);
        let TestEtfTerm::Atom(tag) = &result else {
            panic!("expected bare `error` atom, got {result:?}");
        };
        assert_eq!(
            tag.as_str(),
            "error",
            "erl_prim_loader:read_file/1 must collapse posix failure to bare `error`"
        );
    }

    #[test]
    fn erl_prim_loader_read_file_ok_path_returns_ok_binary() {
        // Counterpart to the bare-`error` test: the happy path must reach
        // `{ok, Bin}` so the tuple-matching arm in
        // application_controller:prim_consult/1 fires (which is what
        // makes application:load proceed beyond the read).
        let dir = tempfile::TempDir::new().expect("tempdir");
        let app_path = write_demo_app_file(&dir);

        let vm = build_file_bif_vm();
        let result = run_file_bif(&vm, "loader_read", &app_path)
            .expect("file_bif_test:loader_read/1 must complete without error");

        let result = run_value_etf(result);
        let TestEtfTerm::Tuple(elems) = &result else {
            panic!("expected {{ok, Bin}} tuple, got {result:?}");
        };
        assert_eq!(elems.len(), 2);
        let TestEtfTerm::Atom(tag) = &elems[0] else {
            panic!("expected `ok` atom tag, got {:?}", elems[0]);
        };
        assert_eq!(tag.as_str(), "ok");
        assert!(matches!(&elems[1], TestEtfTerm::Binary(_)));
    }

    // -----------------------------------------------------------------------
    // ETS dispatch through the VM
    //
    // Run ets_basic_test:run/0 via Vm::run_scheduled. The fixture covers
    // ordinary round trips, exact-object deletion, and a runtime-built
    // 96-level compound ETS key whose exact hash exceeds one 64-work slice.
    // Both DREAM and pinned OTP execute the same committed fixture.
    //
    // OTP citation: ets:new/2, ets:insert/2, ets:lookup/2 in
    //   erts/emulator/beam/erl_db.c (ets_new_2, ets_insert_2, ets_lookup_2).
    // -----------------------------------------------------------------------

    #[test]
    fn ets_basic_roundtrip_via_run_scheduled() {
        // ets_basic_test:run/0 does:
        //   Tid = ets:new(test_table, [set])
        //   ets:insert(Tid, {key, 42})
        //   [{key, Value}] = ets:lookup(Tid, key)
        //   ets:delete(Tid)
        //   Value   %% returns 42 after exact-object deletion assertions
        let otp =
            dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP installation");
        otp.require_pinned_version().expect("workspace OTP pin");
        otp.require_canonical_beam().expect("canonical C BEAM");
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../dreamvm-test-fixtures/fixtures");
        #[cfg(unix)]
        let mut oracle = {
            let mut command = std::process::Command::new("timeout");
            command
                .arg("5s")
                .arg(otp.executable("erl").expect("pinned erl"));
            command
        };
        #[cfg(not(unix))]
        let mut oracle = std::process::Command::new(otp.executable("erl").expect("pinned erl"));
        let output = oracle
            .args(["-noshell", "-boot", "no_dot_erlang", "-pz"])
            .arg(fixtures)
            .args([
                "-eval",
                "42 = ets_basic_test:run(), io:format(\"ETS-EXACT:42~n\"), halt().",
            ])
            .output()
            .expect("run committed ETS fixture on pinned OTP");
        assert!(
            output.status.success(),
            "OTP ETS fixture failed: {} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .any(|line| line == "ETS-EXACT:42"),
            "OTP ETS fixture emitted no completion: {}",
            String::from_utf8_lossy(&output.stdout)
        );

        let mut vm = Vm::new();
        load_otp_ets(&mut vm);
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("otp/lists"))
            .expect("sparse snapshot setup and order normalization use pinned lists");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("ets_basic_test"))
            .expect("ets_basic_test.beam must load and lower to IR");

        let result = vm
            .run_scheduled("ets_basic_test", "run", &[])
            .unwrap_or_else(|error| {
                if let VmError::CallError(inner) = &error
                    && let dreamvm_interp::InterpError::OwnedUncaughtException(exception) =
                        inner.as_ref()
                {
                    panic!(
                        "ets_basic_test:run/0 raised {:?}: {:?}, stack {:?}",
                        exception.class(),
                        dreamvm_etf::owned_to_etf(exception.reason().clone()),
                        dreamvm_etf::owned_to_etf(exception.stacktrace().clone())
                    );
                }
                panic!("ets_basic_test:run/0 failed: {error}");
            });

        assert_eq!(
            run_value_small(&result),
            Some(42),
            "ets_basic_test:run/0 must return 42 (the inserted value), got: {:?}",
            result
        );
    }

    // -----------------------------------------------------------------------
    // Magic-reference conformance (ADR 0013, section 3)
    //
    // ets:new/2 (unnamed) must return a reference tid (is_reference(T) =:= true).
    // ets:match_spec_compile/1 must return a reference (is_reference(MS) =:= true)
    // and ets:is_compiled_ms/1 must return true for the compiled form.
    // Both must still be usable for all the relevant ets:* operations.
    //
    // OTP source: `erts/emulator/beam/erl_db.c::make_tid` (tid as magic ref),
    // `erl_db.c::ets_match_spec_compile_1` (compiled MS as magic-binary ref).
    // OTP 29.0.5 verification:
    //   is_reference(ets:new(t, [])) =:= true
    //   is_reference(ets:match_spec_compile([{'_',[],[true]}])) =:= true
    //   ets:is_compiled_ms(ets:match_spec_compile([{'_',[],[true]}])) =:= true
    // -----------------------------------------------------------------------

    fn configure_pinned_otp_code_path(vm: &mut Vm) {
        let otp = dreamvm_test_toolchain::OtpInstallation::discover()
            .expect("pinned OTP must be installed");
        vm.configure_code_path(CodePath::from_dirs(
            otp.ebin_dirs().expect("pinned OTP code path"),
        ));
    }

    fn load_otp_ets(vm: &mut Vm) {
        configure_pinned_otp_code_path(vm);
        vm.load_bytes(
            dreamvm_test_fixtures::otp_fixture_bytes("ets")
                .expect("ets fixture must be registered"),
        )
        .expect("otp/ets.beam must load");
    }

    #[test]
    fn ets_match_bindings_match_otp() {
        // OTP 29.0.5 returns ok for the same committed fixture. Its assertions
        // cover numeric binding order, repeated variables, wildcard rows,
        // missing matches, nested persistent maps, and a large-then-small
        // ordered-set binding sweep whose earlier result survives table drop.
        let mut vm = Vm::new();
        load_otp_ets(&mut vm);
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
            "ets_match_bindings_test",
        ))
        .expect("the ETS binding fixture must load");
        let result = vm
            .run_scheduled("ets_match_bindings_test", "run", &[])
            .expect("ETS binding extraction must complete");
        assert_eq!(run_value_atom(&result), Some("ok"), "{result:?}");
    }

    #[test]
    fn ets_magic_references_match_otp() {
        // The fixture `ets_magic_ref_test:run/0` asserts:
        //   true  = is_reference(Tid)          -- unnamed tid is a ref
        //   false = is_integer(Tid)             -- not an integer
        //   true  = is_reference(CompiledMS)    -- compiled MS is a ref
        //   true  = ets:is_compiled_ms(CompiledMS)
        //   false = ets:is_compiled_ms(raw_spec_list)
        //   [true,true,true] = ets:match_spec_run([1,2,3], CompiledMS)
        //   (plus insert/lookup/member/delete round-trips via the ref tid)
        // Returns `pass` on all assertions green; badmatch-crashes otherwise.
        //
        // Differential oracle: OTP 29.0.5 returns `pass` for the same source.
        let mut vm = Vm::new();
        load_otp_ets(&mut vm);
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("ets_magic_ref_test"))
            .expect("ets_magic_ref_test.beam must load and lower to IR");

        let result = vm
            .run_scheduled("ets_magic_ref_test", "run", &[])
            .unwrap_or_else(|error| {
                if let VmError::CallError(inner) = &error
                    && let dreamvm_interp::InterpError::OwnedUncaughtException(exception) =
                        inner.as_ref()
                {
                    panic!(
                        "ets_magic_ref_test:run/0 raised {:?}: {:?}, stack {:?}",
                        exception.class(),
                        dreamvm_etf::owned_to_etf(exception.reason().clone()),
                        dreamvm_etf::owned_to_etf(exception.stacktrace().clone()),
                    );
                }
                panic!("ets_magic_ref_test:run/0 failed: {error}");
            });

        assert_eq!(
            run_value_atom(&result),
            Some("pass"),
            "ets_magic_ref_test:run/0 must return `pass`, got: {:?}",
            result
        );
    }

    #[test]
    fn nif_resources_are_references_on_every_predicate_path() {
        // atomics:new/2 uses the genuine OTP wrapper and selected resource
        // provider. The fixture checks the same observable contract through
        // a guard and dynamic apply(erlang, is_reference, [Resource]), keeping
        // the compiler from folding both checks to one opcode.
        //
        // Differential oracle: OTP 29.0.5 returns `pass` for the same source.
        let mut vm = Vm::new();
        configure_pinned_otp_code_path(&mut vm);
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
            "resource_reference_test",
        ))
        .expect("resource_reference_test.beam must load and lower to IR");

        let result = vm
            .run_scheduled("resource_reference_test", "run", &[])
            .expect("resource_reference_test:run/0 must complete without error");

        assert_eq!(
            run_value_atom(&result),
            Some("pass"),
            "resource_reference_test:run/0 must return `pass`, got: {:?}",
            result
        );
    }

    #[test]
    fn compiled_magic_references_match_otp() {
        // The compiled objects from re:compile/1 and
        // binary:compile_pattern/1 carry magic references -- `is_reference/1`
        // true for the inner ref -- and still drive their consumer BIFs.
        //
        // The fixture `compiled_magic_ref_test:run/0` asserts (all probed
        // against OTP 29.0.5):
        //   re:compile(P)  -> {ok, {re_pattern, NSub, U, _, MagicRef}}
        //     false = is_reference(MP); true = is_reference(element(5, MP));
        //     re:run(Subj, MP) byte-matches OTP.
        //   binary:compile_pattern(B)   -> {bm, MagicRef}
        //   binary:compile_pattern([B]) -> {ac, MagicRef}
        //     true = is_reference(element(2, CP)); match/matches/split/replace
        //     all byte-match OTP.
        //   ets:match_spec_compile(MS) -> MagicRef (the ref itself)
        //     true = is_reference(MS); ets:match_spec_run byte-matches OTP.
        // Returns `pass` on all assertions green; badmatch-crashes otherwise.
        //
        let mut vm = Vm::new();
        load_otp_ets(&mut vm);
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
            "compiled_magic_ref_test",
        ))
        .expect("compiled_magic_ref_test.beam must load and lower to IR");

        let result = vm
            .run_scheduled("compiled_magic_ref_test", "run", &[])
            .unwrap_or_else(|error| {
                if let VmError::CallError(inner) = &error
                    && let dreamvm_interp::InterpError::OwnedUncaughtException(exception) =
                        inner.as_ref()
                {
                    panic!(
                        "compiled_magic_ref_test:run/0 raised {:?}: {:?}, stack {:?}",
                        exception.class(),
                        dreamvm_etf::owned_to_etf(exception.reason().clone()),
                        dreamvm_etf::owned_to_etf(exception.stacktrace().clone()),
                    );
                }
                panic!("compiled_magic_ref_test:run/0 failed: {error}");
            });

        assert_eq!(
            run_value_atom(&result),
            Some("pass"),
            "compiled_magic_ref_test:run/0 must return `pass`, got: {:?}",
            result
        );
    }

    #[test]
    fn binary_scanner_reuse_matches_pinned_outcomes() {
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("binary_scanner_reuse"))
            .expect("pinned binary scanner fixture");
        let result = vm
            .run_scheduled("binary_scanner_reuse", "run", &[])
            .expect("complete raw and compiled pattern consumers");
        assert_eq!(run_value_atom(&result), Some("pass"));
    }

    #[test]
    fn binary_parser_field_walk_matches_pinned_otp() {
        let mut vm = Vm::new();
        vm.load_bytes(include_bytes!(
            "../../dreamvm-test-fixtures/fixtures/subsys_binparse.beam"
        ))
        .expect("retained parser fixture");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("otp/lists"))
            .expect("parser list construction and fold dependency");
        let result = vm
            .run_scheduled_etf(
                "subsys_binparse",
                "run",
                &[TestEtfTerm::Integer(1024), TestEtfTerm::Integer(2)],
            )
            .expect("complete field walk, matches and split");
        // Pinned OTP returns this exact checksum and separator accounting.
        assert_eq!(
            run_value_etf(result),
            TestEtfTerm::Tuple(vec![
                TestEtfTerm::Integer(1024),
                TestEtfTerm::Integer(2139128064),
                TestEtfTerm::SmallInteger(4),
                TestEtfTerm::SmallInteger(5),
                TestEtfTerm::Integer(1020),
            ]),
        );
    }

    // -----------------------------------------------------------------------
    // OTP gen_server behavior end to end
    //
    // These tests run the full gen_server lifecycle via `Vm::run_scheduled`.
    // `g1b_driver:run/0` is a committed `.beam` fixture that calls:
    //   1. g1_counter:start_link/0  -> {ok, Pid}
    //   2. g1_counter:get_count(Pid) -> 0
    //   3. g1_counter:increment(Pid) -> ok
    //   4. g1_counter:get_count(Pid) -> 1
    //   5. g1_counter:stop(Pid)      -> ok
    //   returns: pass
    //
    // All OTP behaviour modules (gen_server, gen, proc_lib) are loaded into
    // the VM before running, enabling cross-module CallExt dispatch.
    //
    // OTP citations:
    //   gen_server:start_link/3, gen_server:call/2, gen_server:stop/1
    //   gen.erl start/5, proc_lib:start_link/3, proc_lib:init_ack/2
    //   ~/github/erlang/otp/lib/stdlib/src/gen_server.erl
    //   ~/github/erlang/otp/lib/stdlib/src/gen.erl
    //   ~/github/erlang/otp/lib/stdlib/src/proc_lib.erl
    // -----------------------------------------------------------------------

    /// Load the full module set needed for gen_server end-to-end.
    ///
    /// Returns a VM with the counter fixtures and their OTP behavior stack
    /// loaded for cross-module dispatch.
    fn build_gen_server_vm() -> Vm {
        let mut vm = Vm::new();
        let otp = dreamvm_test_toolchain::OtpInstallation::discover()
            .expect("pinned OTP must be installed");
        vm.configure_code_path(CodePath::from_dirs(
            otp.ebin_dirs().expect("pinned OTP code path"),
        ));

        // Callback module and driver.
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g1b_driver"))
            .expect("g1b_driver.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g1_counter"))
            .expect("g1_counter.beam must load");

        // OTP behaviour stack (gen_server -> gen -> proc_lib -> sys -> logger).
        vm.load_bytes(dreamvm_test_fixtures::otp_fixture_bytes("gen_server").unwrap())
            .expect("otp/gen_server.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::otp_fixture_bytes("gen").unwrap())
            .expect("otp/gen.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::otp_fixture_bytes("proc_lib").unwrap())
            .expect("otp/proc_lib.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::otp_fixture_bytes("sys").unwrap())
            .expect("otp/sys.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::otp_fixture_bytes("logger").unwrap())
            .expect("otp/logger.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::otp_fixture_bytes("logger_config").unwrap())
            .expect("otp/logger_config.beam must load");
        // The logger dispatch chain is logger.beam -> logger_backend.beam
        // -> logger_filters.beam (for filter funs). These are autoloaded from the
        // code path in production; pre-load the committed fixtures here.
        // error_logger.beam provides the legacy SASL report path.
        // `Vm::run_scheduled` calls `Scheduler::init_otp_logger_ets` to seed the
        // logger ETS table so `logger_config:get(Tid, primary)` succeeds even
        // without a live `logger_server` gen_server process.
        vm.load_bytes(dreamvm_test_fixtures::otp_fixture_bytes("logger_backend").unwrap())
            .expect("otp/logger_backend.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::otp_fixture_bytes("logger_filters").unwrap())
            .expect("otp/logger_filters.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::otp_fixture_bytes("error_logger").unwrap())
            .expect("otp/error_logger.beam must load");
        // maps.beam + lists.beam: gen_server + supervisor use the iterator
        // HO functions on both (maps:fold/3, maps:foreach/2, lists:foreach/2,
        // lists:foldl/3, etc.). All the iterator-shaped intercepts are now
        // dropped (the user-module body in each runs against either the
        // native erts_internal:map_next/3 for maps or just the obvious
        // cons-cell recursion for lists), and Fun calls go via regular
        // CallFun (no apply_fun barrier). Preload both so callers don't
        // exercise the committed behavior stack before its lazy dependencies.
        vm.load_bytes(dreamvm_test_fixtures::otp_fixture_bytes("maps").unwrap())
            .expect("otp/maps.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::otp_fixture_bytes("lists").unwrap())
            .expect("otp/lists.beam must load");

        vm
    }

    #[test]
    fn g1b_driver_loads_and_lowers_to_ir() {
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g1b_driver"))
            .expect("g1b_driver.beam must load and lower to IR");
    }

    /// Load the module set needed for the supervisor end-to-end test.
    ///
    /// Extends the gen_server VM with `supervisor`, the driver, and its
    /// callback fixtures.
    fn build_supervisor_vm() -> Vm {
        let mut vm = build_gen_server_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g1d_sup_driver"))
            .expect("g1d_sup_driver.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g1_supervisor_drv"))
            .expect("g1_supervisor_drv.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::otp_fixture_bytes("supervisor").unwrap())
            .expect("otp/supervisor.beam must load");
        vm
    }

    /// Load the modules for a supervised gen_server restart round trip.
    ///
    /// The driver reuses the loaded `g1_supervisor_drv` one-for-one supervisor
    /// and `g1_counter` child callbacks. It adds calls before and after the
    /// restart without introducing another callback implementation.
    fn build_c12_supervisor_vm() -> Vm {
        let mut vm = build_supervisor_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
            "c12_sup_gen_server_driver",
        ))
        .expect("c12_sup_gen_server_driver.beam must load");
        vm
    }

    /// Smoke driver: just call `supervisor:start_link/2` and return `pass`.
    /// Used to isolate whether the supervisor reaches enter_loop, independent
    /// of which_children / restart machinery.
    fn build_supervisor_smoke_vm() -> Vm {
        let mut vm = build_gen_server_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g1d_sup_smoke"))
            .expect("g1d_sup_smoke.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g1_supervisor_drv"))
            .expect("g1_supervisor_drv.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::otp_fixture_bytes("supervisor").unwrap())
            .expect("otp/supervisor.beam must load");
        vm
    }

    #[test]
    fn g1d_supervisor_init_callback_returns_spec() {
        // Probe: invoke g1_supervisor_drv:init/1 directly, bypassing
        // supervisor/gen_server. Verifies the user's callback returns the
        // {ok, {SupFlags, ChildSpecs}} shape under DREAM (map literal,
        // tuple literal, atom literal).
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g1_supervisor_drv"))
            .expect("g1_supervisor_drv.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g1d_sup_probe"))
            .expect("g1d_sup_probe.beam must load");
        let result = vm
            .run_scheduled("g1d_sup_probe", "run", &[])
            .expect("g1d_sup_probe:run/0 must complete");
        if let Some(name) = run_value_atom(&result) {
            assert_eq!(name, "pass");
        } else {
            panic!("expected atom `pass`, got: {result:?}");
        }
    }

    #[test]
    fn g1d_supervisor_start_link_returns_ok() {
        let vm = build_supervisor_smoke_vm();
        let result = vm
            .run_scheduled("g1d_sup_smoke", "run", &[])
            .expect("g1d_sup_smoke:run/0 must complete");
        if let Some(name) = run_value_atom(&result) {
            assert_eq!(name, "pass");
        } else {
            panic!("expected atom `pass`, got: {result:?}");
        }
    }

    #[test]
    fn g1d_driver_loads_and_lowers_to_ir() {
        // Structural sanity: g1d_sup_driver.beam + g1_supervisor_drv.beam
        // must parse + lower to IR.
        let _vm = build_supervisor_vm();
    }

    #[test]
    fn g1d_gen_statem_loads_and_lowers_to_ir() {
        // The callback module and OTP's gen_statem module must both lower to
        // the IR used by the runtime.
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g1d_statem"))
            .expect("g1d_statem.beam must load and lower to IR");
        vm.load_bytes(dreamvm_test_fixtures::otp_fixture_bytes("gen_statem").unwrap())
            .expect("otp/gen_statem.beam must load");
    }

    #[test]
    fn g1d_application_loads_and_lowers_to_ir() {
        // DREAM runs OTP's application controller in the interpreter rather
        // than replacing it with a second native controller (ADR 0012).
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::otp_fixture_bytes("application").unwrap())
            .expect("otp/application.beam must load and lower to IR");
    }

    #[test]
    fn g1d_supervisor_restart_end_to_end() {
        //   1. supervisor:start_link/2 -> {ok, SupPid}
        //   2. supervisor:which_children/1 -> [{counter, Pid1, worker, _}]
        //   3. exit(Pid1, kill)
        //   4. supervisor:which_children/1 -> [{counter, Pid2, worker, _}]
        //      where Pid2 =/= Pid1
        //   5. returns `pass`
        let vm = build_supervisor_vm();
        let result = vm
            .run_scheduled("g1d_sup_driver", "run", &[])
            .expect("g1d_sup_driver:run/0 must complete without error");

        assert!(
            run_value_atom(&result).is_some(),
            "g1d_sup_driver:run/0 must return an atom (`pass`), got: {result:?}",
        );
        if let Some(name) = run_value_atom(&result) {
            assert_eq!(
                name, "pass",
                "g1d_sup_driver:run/0 must return `pass`, got atom `{name}`"
            );
        }
    }

    #[test]
    fn c12_supervisor_gen_server_convergence_end_to_end() {
        // `supervisor` and `gen_server` run as ordinary OTP bytecode. Native
        // node services do not replace either behavior. Exercise the complete
        // start, call, kill, restart, and call sequence against real modules.
        //
        // Unlike the pid-replacement test, this driver calls the child before
        // the kill and after the restart. The fresh child must answer with
        // freshly initialized state, not merely have a different pid.
        //
        // Differential anchor (ADR 0008): the identical scenario run on real OTP
        // 29.0.5 `erl` returns `pass` (after emitting the expected
        // child_terminated/killed SUPERVISOR REPORT). DREAM must match.
        let vm = build_c12_supervisor_vm();
        let result = vm
            .run_scheduled("c12_sup_gen_server_driver", "run", &[])
            .expect("c12_sup_gen_server_driver:run/0 must complete without error");

        if let Some(name) = run_value_atom(&result) {
            assert_eq!(
                name, "pass",
                "supervisor + child gen_server call-across-restart must return \
                 `pass` (matching OTP 29.0.5), got atom `{name}`"
            );
        } else {
            panic!(
                "c12_sup_gen_server_driver:run/0 must return the atom `pass`, \
                 got: {result:?}"
            );
        }
    }

    #[test]
    fn g1b_gen_server_full_lifecycle() {
        //   start_link -> {ok, Pid}
        //   get_count  -> 0
        //   increment  -> ok
        //   get_count  -> 1
        //   stop       -> ok (gen_server exits normally)
        //   driver returns `pass`
        //
        let vm = build_gen_server_vm();
        let result = vm
            .run_scheduled("g1b_driver", "run", &[])
            .expect("g1b_driver:run/0 must complete without error");

        assert!(
            run_value_atom(&result).is_some(),
            "g1b_driver:run/0 must return an atom (`pass`), got: {:?}",
            result
        );
        // Verify the atom string is actually "pass".
        if let Some(name) = run_value_atom(&result) {
            assert_eq!(
                name, "pass",
                "g1b_driver:run/0 must return `pass`, got atom `{name}`"
            );
        }
    }

    // -----------------------------------------------------------------------
    // gen_server code_change/3 callback wiring
    //
    // These tests verify the code_change/3 acceptance path:
    //   g3_code_change_test:run/0 exercises:
    //     gen_server:start_link/3
    //     sys:suspend/1         -- process must be suspended before change_code
    //     sys:change_code/4     -- triggers gen_server:system_code_change/4
    //                          -> Module:code_change/3 callback
    //     sys:resume/1          -- resumes after code change
    //     gen_server:call/2     -- verifies state was mutated by code_change/3
    //     gen_server:stop/1
    //
    // OTP citations:
    //   sys:change_code/4  -- lib/stdlib/src/sys.erl:change_code/4
    //   sys:suspend/1      -- lib/stdlib/src/sys.erl:suspend/1
    //   sys:resume/1       -- lib/stdlib/src/sys.erl:resume/1
    //   gen_server:system_code_change/4 -- lib/stdlib/src/gen_server.erl:2667
    //   sys:do_cmd/8 (suspended + change_code arm) -- lib/stdlib/src/sys.erl:948
    //   sys:do_change_code/5 -- lib/stdlib/src/sys.erl:1073
    //
    // Note on sys:change_code return value (OTP verified):
    //   do_change_code destructures system_code_change/4's {ok, NewMisc} as
    //   {Res=ok, NMisc=NewMisc}. handle_system_msg replies with Res=ok.
    //   sys:change_code/4 therefore returns ok on success.
    //
    // Note on sys:suspend requirement (OTP verified):
    //   sys:do_cmd only handles {change_code,...} when SysState =:= suspended.
    //   The fixture calls sys:suspend(Pid) first, then sys:change_code/4.
    // -----------------------------------------------------------------------

    #[test]
    fn g3_code_change_fixture_lowers_to_ir() {
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g3_code_change_test"))
            .expect("g3_code_change_test.beam must parse and lower to IR");
    }

    #[test]
    fn g3_code_change_full_lifecycle() {
        // Loads the full OTP behavior stack plus
        // g3_code_change_test, then calls g3_code_change_test:run/0 via
        // run_scheduled. The driver exercises:
        //   1. gen_server:start_link -> {ok, Pid} (state = 1)
        //   2. gen_server:call(get) -> 1
        //   3. sys:suspend(Pid) -> ok
        //   4. sys:change_code(Pid, g3_code_change_test, undefined, double) -> ok
        //      (triggers code_change/3 which doubles state: 1 -> 2)
        //   5. sys:resume(Pid) -> ok
        //   6. gen_server:call(get) -> 2
        //   7. gen_server:stop -> ok
        //   returns: pass
        //
        let mut vm = build_gen_server_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g3_code_change_test"))
            .expect("g3_code_change_test.beam must load");

        let result = vm
            .run_scheduled("g3_code_change_test", "run", &[])
            .unwrap_or_else(|error| {
                if let VmError::CallError(inner) = &error
                    && let dreamvm_interp::InterpError::OwnedUncaughtException(exception) =
                        inner.as_ref()
                {
                    panic!(
                        "g3_code_change_test:run/0 raised {:?}: {:?}, stack {:?}",
                        exception.class(),
                        dreamvm_etf::owned_to_etf(exception.reason().clone()),
                        dreamvm_etf::owned_to_etf(exception.stacktrace().clone()),
                    );
                }
                panic!("g3_code_change_test:run/0 must complete without error: {error:?}");
            });

        assert!(
            run_value_atom(&result).is_some(),
            "g3_code_change_test:run/0 must return an atom (`pass`), got: {:?}",
            result
        );
        if let Some(name) = run_value_atom(&result) {
            assert_eq!(
                name, "pass",
                "g3_code_change_test:run/0 must return `pass`, got atom `{name}`"
            );
        }
    }

    // -----------------------------------------------------------------------
    // code_change/3 failure paths
    //
    // OTP defines three distinct error paths through the code_change/3 chain.
    // In all three cases sys:change_code/4 returns {error, ...} and the
    // gen_server stays alive with the OLD state.
    //
    // The chain (verified against OTP-28 source):
    //
    //   gen_server:system_code_change/4 (gen_server.erl:2667):
    //     case catch Mod:code_change(OldVsn, State, Extra) of
    //         {ok, NewState} -> {ok, [ServerData, NewState, Timer, Hib]};
    //         Else -> Else     %% error/exception caught by `catch`
    //     end.
    //
    //   sys:do_change_code/5 (sys.erl:1073):
    //     try Mod:system_code_change(Misc, ...) of
    //         {ok, _} = Res -> Res;
    //         Else -> {{error, Else}, Misc}  %% wraps once more
    //     catch ... (handles exception from system_code_change itself)
    //
    //   sys:do_cmd (sys.erl:948) returns {suspended, Res, Debug, OLD-Misc}.
    //   handle_system_msg replies Res to the caller and re-enters suspend_loop
    //   with the OLD Misc (state preserved).
    //
    // Error path 1 (g3_cc_error_test):
    //   code_change/3 returns {error, Reason}
    //   `catch` returns {error, Reason} unchanged as Else
    //   system_code_change returns {error, Reason}
    //   do_change_code wraps: {{error, {error, Reason}}, Misc}
    //   sys:change_code returns {error, {error, Reason}}
    //
    // Error path 2 (g3_cc_exception_test):
    //   code_change/3 raises error:badarg
    //   `catch` returns {'EXIT', {badarg, Stack}} as Else
    //   system_code_change returns {'EXIT', {badarg, Stack}}
    //   do_change_code wraps: {{error, {'EXIT', {badarg, Stack}}}, Misc}
    //   sys:change_code returns {error, {'EXIT', {badarg, _Stack}}}
    //
    // Error path 3 (g3_cc_undef_test):
    //   code_change/3 not exported; `catch` returns {'EXIT', {undef, Stack}}
    //   Same wrapping path as error path 2 with undef instead of badarg.
    //   sys:change_code returns {error, {'EXIT', {undef, _Stack}}}
    //
    // OTP citations:
    //   gen_server.erl:2668  -- `catch Mod:code_change(...)`
    //   sys.erl:1073         -- do_change_code/5 error wrapping
    //   sys.erl:948          -- do_cmd suspended + change_code arm
    //   sys.erl:833          -- handle_system_msg reply path
    // -----------------------------------------------------------------------

    #[test]
    fn c3_code_change_error_return() {
        // code_change/3 returns {error, Reason}.
        // g3_cc_error_test:run/0 exercises:
        //   1. gen_server:start_link -> {ok, Pid}  (state = 10)
        //   2. gen_server:call(get) -> 10
        //   3. sys:suspend(Pid) -> ok
        //   4. sys:change_code(Pid, g3_cc_error_test, undefined, fail)
        //      -> code_change/3 returns {error, my_reason}
        //      -> sys:change_code returns {error, {error, my_reason}}
        //      -> pattern match on that shape in the fixture
        //   5. sys:resume(Pid) -> ok
        //   6. gen_server:call(get) -> 10  (OLD state preserved)
        //   7. gen_server:stop -> ok
        //   returns: pass
        let mut vm = build_gen_server_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g3_cc_error_test"))
            .expect("g3_cc_error_test.beam must load");

        let result = vm
            .run_scheduled("g3_cc_error_test", "run", &[])
            .expect("g3_cc_error_test:run/0 must complete without error");

        if let Some(name) = run_value_atom(&result) {
            assert_eq!(name, "pass", "g3_cc_error_test:run/0 must return `pass`");
        } else {
            panic!(
                "g3_cc_error_test:run/0 must return atom `pass`, got: {:?}",
                result
            );
        }
    }

    #[test]
    fn c3_code_change_exception() {
        // code_change/3 raises error:badarg.
        // g3_cc_exception_test:run/0 exercises:
        //   1. gen_server:start_link -> {ok, Pid}  (state = 10)
        //   2. gen_server:call(get) -> 10
        //   3. sys:suspend(Pid) -> ok
        //   4. sys:change_code(Pid, g3_cc_exception_test, undefined, crash)
        //      -> code_change/3 calls erlang:error(badarg)
        //      -> `catch` converts to {'EXIT', {badarg, Stack}}  (OTP shape)
        //      -> sys:change_code returns {error, {'EXIT', {badarg, _Stack}}}
        //      -> fixture matches {error, {'EXIT', {badarg, _}}}
        //   5. sys:resume(Pid) -> ok
        //   6. gen_server:call(get) -> 10  (OLD state preserved)
        //   7. gen_server:stop -> ok
        //   returns: pass
        let mut vm = build_gen_server_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g3_cc_exception_test"))
            .expect("g3_cc_exception_test.beam must load");

        let result = vm
            .run_scheduled("g3_cc_exception_test", "run", &[])
            .expect("g3_cc_exception_test:run/0 must complete without error");

        if let Some(name) = run_value_atom(&result) {
            assert_eq!(
                name, "pass",
                "g3_cc_exception_test:run/0 must return `pass`"
            );
        } else {
            panic!(
                "g3_cc_exception_test:run/0 must return atom `pass`, got: {:?}",
                result
            );
        }
    }

    #[test]
    fn c3_code_change_undef() {
        // code_change/3 is not exported (undef).
        // g3_cc_undef_test:run/0 exercises:
        //   1. gen_server:start_link -> {ok, Pid}  (state = 10)
        //   2. gen_server:call(get) -> 10
        //   3. sys:suspend(Pid) -> ok
        //   4. sys:change_code(Pid, g3_cc_undef_test, undefined, any_extra)
        //      -> code_change/3 not exported; `catch` returns {'EXIT', {undef, _}}
        //      -> sys:change_code returns {error, {'EXIT', {undef, _Stack}}}
        //      -> fixture matches {error, {'EXIT', {undef, _}}}
        //   5. sys:resume(Pid) -> ok
        //   6. gen_server:call(get) -> 10  (OLD state preserved)
        //   7. gen_server:stop -> ok
        //   returns: pass
        //
        // OTP note: optional_callbacks lists code_change/3 in gen_server.erl:663.
        // When not implemented, `catch Mod:code_change(...)` yields
        // {'EXIT', {undef, [{Mod, code_change, [OldVsn, State, Extra], []}|...]}}
        // which propagates as {error, {'EXIT', {undef, _}}} to the caller.
        // The gen_server stays alive because the error is returned, not raised.
        let mut vm = build_gen_server_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g3_cc_undef_test"))
            .expect("g3_cc_undef_test.beam must load");

        let result = vm
            .run_scheduled("g3_cc_undef_test", "run", &[])
            .expect("g3_cc_undef_test:run/0 must complete without error");

        if let Some(name) = run_value_atom(&result) {
            assert_eq!(name, "pass", "g3_cc_undef_test:run/0 must return `pass`");
        } else {
            panic!(
                "g3_cc_undef_test:run/0 must return atom `pass`, got: {:?}",
                result
            );
        }
    }

    // -----------------------------------------------------------------------
    // gen_statem code_change/4 callback wiring
    //
    // gen_statem uses arity 4 (not 3 like gen_server/gen_event):
    //   Module:code_change(OldVsn, OldState, OldData, Extra) -> {ok, NewState, NewData}
    //
    // gen_statem:system_code_change/4 (gen_statem.erl:3398) uses try...catch
    // (not `case catch` like gen_server) and expects a 3-tuple return.
    //
    // OTP citations:
    //   gen_statem:system_code_change/4 -- lib/stdlib/src/gen_statem.erl:3398
    //     try Module:code_change(OldVsn, State, Data, Extra)
    //     catch Result -> Result end
    //     -> {ok,NewState,NewData} -> update state_data field
    //   gen_statem -callback code_change/4 -- lib/stdlib/src/gen_statem.erl:1800
    //   sys:change_code/4 -- lib/stdlib/src/sys.erl:change_code/4
    //   sys:do_change_code/5 -- lib/stdlib/src/sys.erl:1073
    // -----------------------------------------------------------------------

    /// Load the module set needed for gen_statem end-to-end tests.
    ///
    /// Extends the gen_server VM (gen, proc_lib, sys, logger, lists, maps)
    /// with gen_statem.beam and the code-change fixture.
    fn build_gen_statem_vm() -> Vm {
        let mut vm = build_gen_server_vm();
        vm.load_bytes(dreamvm_test_fixtures::otp_fixture_bytes("gen_statem").unwrap())
            .expect("otp/gen_statem.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g3_statem_cc_test"))
            .expect("g3_statem_cc_test.beam must load");
        vm
    }

    #[test]
    fn g3b_statem_code_change_fixture_lowers_to_ir() {
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g3_statem_cc_test"))
            .expect("g3_statem_cc_test.beam must parse and lower to IR");
    }

    #[test]
    fn g3b_statem_code_change_full_lifecycle() {
        // g3_statem_cc_test:run/0 drives:
        //   1. gen_statem:start_link/3    -> {ok, Pid}  (state=off, data=0)
        //   2. sys:suspend(Pid)           -> ok
        //   3. sys:change_code(Pid, g3_statem_cc_test, 1, double) -> ok
        //      -> gen_statem:system_code_change/4
        //      -> Module:code_change(1, off, 0, double)
        //      -> {ok, off, 42}  (data changes 0->42)
        //   4. sys:resume(Pid)            -> ok
        //   5. gen_statem:call(get_data)  -> 42
        //   6. gen_statem:stop(Pid)       -> ok
        //   returns: pass
        //
        // The test pins the arity-4 contract and the 3-tuple return shape
        // that distinguish gen_statem from gen_server's arity-3 / 2-tuple.
        let vm = build_gen_statem_vm();
        let result = vm
            .run_scheduled("g3_statem_cc_test", "run", &[])
            .expect("g3_statem_cc_test:run/0 must complete without error");

        if let Some(name) = run_value_atom(&result) {
            assert_eq!(name, "pass", "g3_statem_cc_test:run/0 must return `pass`");
        } else {
            panic!(
                "g3_statem_cc_test:run/0 must return atom `pass`, got: {:?}",
                result
            );
        }
    }

    // -----------------------------------------------------------------------
    // gen_statem callback modes and actions
    //
    // Five probes cover the two callback modes and four advanced features:
    //
    //   handle_event_function mode  -- single handle_event/4 dispatcher with
    //     state as any term; contrasts with state_functions per-state callbacks.
    //   state_enter callbacks       -- [state_functions, state_enter] mode;
    //     enter event fires on every state entry including init.
    //   postpone action             -- deferred event retried when the next
    //     state is entered.
    //   next_event action           -- synthetic internal event injected before
    //     any queued external event.
    //   timeout actions             -- event_timeout (integer shorthand),
    //     state_timeout, generic_timeout; Time=0 fires immediately.
    //
    // Each probe exports run/0 -> pass, verified below.
    //
    // OTP citations:
    //   handle_event_function mode  -- gen_statem.erl:723
    //   state_enter flag            -- gen_statem.erl:728
    //   postpone action             -- gen_statem.erl:851
    //   next_event action           -- gen_statem.erl:1103
    //   timeout action shapes       -- gen_statem.erl:1180, 1188, 1196
    // -----------------------------------------------------------------------

    /// Build the shared VM for gen_statem probes.
    ///
    /// The probes depend on the full OTP gen_statem behavior stack (gen,
    /// proc_lib, sys, logger, lists, maps, gen_statem) but do not need any
    /// code-change fixture; each probe loads its own module independently.
    fn build_g6_statem_vm(probe_name: &str) -> Vm {
        let mut vm = build_gen_server_vm();
        vm.load_bytes(dreamvm_test_fixtures::otp_fixture_bytes("gen_statem").unwrap())
            .expect("otp/gen_statem.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(probe_name))
            .unwrap_or_else(|_| panic!("{probe_name}.beam must load"));
        vm
    }

    /// Assert the `run/0` function of a named module returns atom `pass`.
    fn assert_probe_returns_pass(vm: &Vm, module: &str) {
        let result = vm
            .run_scheduled(module, "run", &[])
            .unwrap_or_else(|e| panic!("{module}:run/0 must complete without error: {e}"));
        if let Some(name) = run_value_atom(&result) {
            assert_eq!(name, "pass", "{module}:run/0 must return `pass`");
        } else {
            panic!("{module}:run/0 must return atom `pass`, got: {:?}", result);
        }
    }

    #[test]
    fn g6_statem_hef_fixture_lowers_to_ir() {
        // Structural sanity: g6_statem_hef.beam must parse + lower to IR.
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g6_statem_hef"))
            .expect("g6_statem_hef.beam must parse and lower to IR");
    }

    #[test]
    fn g6_statem_hef_handle_event_function_mode() {
        // Verifies the handle_event_function mode where a single handle_event/4
        // dispatcher receives all events with state as the third argument.
        //
        // g6_statem_hef:run/0 drives:
        //   1. gen_statem:start_link/3 -> {ok, Pid}  (state=off, data=0)
        //   2. call(get_state) -> off
        //   3. cast(toggle)    -> on, data=1
        //   4. call(get_state) -> on
        //   5. call(get_count) -> 1
        //   6. cast(toggle)    -> off, data=2
        //   7. call(get_count) -> 2
        //   8. stop -> ok
        //   returns: pass
        //
        // OTP: gen_statem.erl:723 -- callback_mode() -> handle_event_function.
        let vm = build_g6_statem_vm("g6_statem_hef");
        assert_probe_returns_pass(&vm, "g6_statem_hef");
    }

    #[test]
    fn g6_statem_state_enter_fixture_lowers_to_ir() {
        // Structural sanity: g6_statem_state_enter.beam must parse + lower to IR.
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
            "g6_statem_state_enter",
        ))
        .expect("g6_statem_state_enter.beam must parse and lower to IR");
    }

    #[test]
    fn g6_statem_state_enter_callbacks_fire_on_entry() {
        // Verifies that state enter calls fire when entering each state,
        // including the initial state from init.
        //
        // g6_statem_state_enter:run/0 drives:
        //   1. start_link -> {ok, Pid}  (state=idle, enter fires -> enters=1)
        //   2. call(get_enters) -> 1
        //   3. call(go) -> ok  (idle -> active; enter fires -> enters=2)
        //   4. call(get_enters) -> 2
        //   5. stop -> ok
        //   returns: pass
        //
        // OTP: gen_statem.erl:728 -- [state_functions, state_enter] callback mode.
        let vm = build_g6_statem_vm("g6_statem_state_enter");
        assert_probe_returns_pass(&vm, "g6_statem_state_enter");
    }

    #[test]
    fn g6_statem_postpone_fixture_lowers_to_ir() {
        // Structural sanity: g6_statem_postpone.beam must parse + lower to IR.
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g6_statem_postpone"))
            .expect("g6_statem_postpone.beam must parse and lower to IR");
    }

    #[test]
    fn g6_statem_postpone_retried_on_state_transition() {
        // Verifies that a postponed event is retried when the next state is
        // entered. The probe sends `process` in `collecting` (postponed), then
        // `done` (transitions to `ready`); gen_statem retries `process` in
        // `ready`, incrementing the counter.
        //
        // g6_statem_postpone:run/0 drives:
        //   1. start_link -> {ok, Pid}  (state=collecting, data=0)
        //   2. cast(process)   -- postponed in collecting
        //   3. cast(done)      -- collecting -> ready; postponed `process` retried
        //   4. call(get_count) -> 1
        //   5. stop -> ok
        //   returns: pass
        //
        // OTP: gen_statem.erl:851 -- postpone action atom.
        let vm = build_g6_statem_vm("g6_statem_postpone");
        assert_probe_returns_pass(&vm, "g6_statem_postpone");
    }

    #[test]
    fn g6_statem_next_event_fixture_lowers_to_ir() {
        // Structural sanity: g6_statem_next_event.beam must parse + lower to IR.
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g6_statem_next_event"))
            .expect("g6_statem_next_event.beam must parse and lower to IR");
    }

    #[test]
    fn g6_statem_next_event_internal_event_injected() {
        // Verifies that a {next_event, internal, Content} action injects a
        // synthetic internal event processed before any queued external event.
        //
        // g6_statem_next_event:run/0 drives:
        //   1. start_link -> {ok, Pid}  (state=init_state, data=0)
        //   2. cast(start)
        //      -> {next_event, internal, bootstrap} injected
        //      -> init_state(internal, bootstrap, Data) fires
        //      -> {next_state, running, 1}
        //   3. call(get_count) -> 1
        //   4. call(get_state_name) -> running
        //   5. stop -> ok
        //   returns: pass
        //
        // OTP: gen_statem.erl:1103 -- {next_event, EventType, EventContent}.
        let vm = build_g6_statem_vm("g6_statem_next_event");
        assert_probe_returns_pass(&vm, "g6_statem_next_event");
    }

    #[test]
    fn g6_statem_timeouts_fixture_lowers_to_ir() {
        // Structural sanity: g6_statem_timeouts.beam must parse + lower to IR.
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g6_statem_timeouts"))
            .expect("g6_statem_timeouts.beam must parse and lower to IR");
    }

    #[test]
    fn g6_statem_timeouts_all_three_fire() {
        // Verifies that all three timeout action types fire correctly with
        // Time=0 (enqueued immediately, deterministic, no real timer wait).
        //
        // g6_statem_timeouts:run/0 drives three sub-probes:
        //   test_event_timeout():   arm via integer 0 shorthand -> `timeout` fires
        //   test_state_timeout():   arm via {state_timeout, 0, fired} -> fires
        //   test_generic_timeout(): arm via {{timeout, my_timer}, 0, fired} -> fires
        //   Each sub-probe: start -> arm -> call(get_count) -> 1 -> stop.
        //   run/0 returns: pass
        //
        // OTP: gen_statem.erl:1180 (event_timeout shorthand),
        //      gen_statem.erl:1196 (state_timeout action),
        //      gen_statem.erl:1188 (generic_timeout action).
        let vm = build_g6_statem_vm("g6_statem_timeouts");
        assert_probe_returns_pass(&vm, "g6_statem_timeouts");
    }

    // -----------------------------------------------------------------------
    // Advanced gen_statem semantics, checked against OTP 29.0.5
    //
    // gen_statem runs as real OTP stdlib bytecode on DREAM, so any divergence
    // in these probes routes into the underlying DREAM BIFs (timer start /
    // cancel, message ordering, selective receive), not gen_statem.beam.
    // Each probe self-asserts the exact OTP-29 callback / timeout trace inside
    // its run/0 and returns `pass` only when the order matches; the trace is
    // pinned in each fixture's source header from an escript oracle.
    // -----------------------------------------------------------------------

    #[test]
    fn g6_statem_adv_postpone_order_fifo_before_later_events() {
        // Two events postponed in s1 are re-delivered FIFO (a then b) on
        // entering s2, ahead of an event `c` queued after the transition.
        // OTP-29: [{s1_recv,a},{s1_recv,b},{s2_recv,a},{s2_recv,b},{s2_recv,c}].
        let vm = build_g6_statem_vm("g6_statem_adv_postpone_order");
        assert_probe_returns_pass(&vm, "g6_statem_adv_postpone_order");
    }

    #[test]
    fn g6_statem_adv_state_timeout_lifecycle() {
        // state_timeout against the real timer wheel: survives an unrelated
        // keep_state event, honours {state_timeout, cancel}, and honours
        // {state_timeout, update, NewContent} (content swap, deadline kept).
        let vm = build_g6_statem_vm("g6_statem_adv_state_timeout");
        assert_probe_returns_pass(&vm, "g6_statem_adv_state_timeout");
    }

    #[test]
    fn g6_statem_adv_event_timeout_cancelled_by_event() {
        // An event_timeout armed for 40ms is cancelled by a poke at ~10ms and
        // never fires -- the cancel-on-any-event contrast vs state_timeout.
        // OTP-29: [poke].
        let vm = build_g6_statem_vm("g6_statem_adv_event_timeout");
        assert_probe_returns_pass(&vm, "g6_statem_adv_event_timeout");
    }

    #[test]
    fn g6_statem_adv_named_timeouts_independent_deadline_order() {
        // Two named timeouts t1=50 / t2=20 are independent and fire in deadline
        // order. OTP-29: [{named_fired,t2,t2c},{named_fired,t1,t1c}].
        let vm = build_g6_statem_vm("g6_statem_adv_named_timeouts");
        assert_probe_returns_pass(&vm, "g6_statem_adv_named_timeouts");
    }

    #[test]
    fn g6_statem_adv_next_event_order() {
        // Injected internals [a,b] process in list order after the already
        // queued external event. OTP-29:
        // [{ext_recv,ext},{internal_recv,a},{internal_recv,b}].
        let vm = build_g6_statem_vm("g6_statem_adv_next_event_order");
        assert_probe_returns_pass(&vm, "g6_statem_adv_next_event_order");
    }

    #[test]
    fn g6_statem_adv_state_enter_only_on_change() {
        // enter fires on init + state change only, not on keep_state. OTP-29:
        // [{enter,s1},{handled,s1,keep},{enter,s2},{handled,s2,keep}].
        let vm = build_g6_statem_vm("g6_statem_adv_state_enter");
        assert_probe_returns_pass(&vm, "g6_statem_adv_state_enter");
    }

    #[test]
    fn g6_statem_adv_repeat_state_reenters() {
        // repeat_state re-fires the enter callback. OTP-29:
        // [{enter,s1},{handled,s1,repeat},{enter,s1}].
        let vm = build_g6_statem_vm("g6_statem_adv_repeat_state");
        assert_probe_returns_pass(&vm, "g6_statem_adv_repeat_state");
    }

    #[test]
    fn g6_statem_adv_stop_and_reply_replies_then_terminates() {
        // {stop_and_reply, normal, [{reply, From, stopping}], Data} answers the
        // pending call AND terminates the state machine: the caller gets
        // `stopping`, terminate/3 runs with `normal`, and the server is gone.
        // OTP-29: Reply=stopping, terminate trace=[{terminate,normal}],
        // is_process_alive=false.
        let vm = build_g6_statem_vm("g6_statem_adv_stop_and_reply");
        assert_probe_returns_pass(&vm, "g6_statem_adv_stop_and_reply");
    }

    #[test]
    fn g6_statem_adv_enter_loop_anon_and_named() {
        // gen_statem:enter_loop/4,5 turns a proc_lib process into a live state
        // machine without calling init/1 -- anonymous (enter_loop/4) and
        // {local, Name}-registered (enter_loop/5). Both answer
        // gen_statem:call(_, where) -> st_a. OTP-29: both legs return st_a.
        let vm = build_g6_statem_vm("g6_statem_adv_enter_loop");
        assert_probe_returns_pass(&vm, "g6_statem_adv_enter_loop");
    }

    #[test]
    fn g6_statem_adv_format_status_redacts_secret() {
        // Map-form format_status/1 scrubs a secret from the Data section of
        // sys:get_status/1: the report shows the 'GONE' marker, never the live
        // "TOPSECRET" value. OTP-29: status contains "GONE", not "TOPSECRET".
        let vm = build_g6_statem_vm("g6_statem_adv_format_status");
        assert_probe_returns_pass(&vm, "g6_statem_adv_format_status");
    }

    #[test]
    fn phx_channel_stress_composed_event_sequence_matches_otp() {
        // Phoenix-Channel-like gen_statem driven through ONE interleaved event
        // sequence that COMPOSES the advanced features (vs the single-feature
        // adv_* sweep): postponed pushes AND postponed await CALLS in handshake,
        // a handshake->joined transition carrying {next_event, internal, flush},
        // a state_enter that arms a generic {timeout, heartbeat}, and replies
        // delivered from a DIFFERENT state than the call was received in.
        //
        // The interaction ordering under test, on entering `joined`:
        //   state_enter callback -> transition next_event (flush) ->
        //   postponed events re-delivered FIFO (early1, await, await, early2) ->
        //   later, the heartbeat generic-timeout fires.
        //
        // The probe self-asserts the OTP-29.0.5 ground-truth trace inside
        // run/0 and returns `pass` only when DREAM's callback / transition /
        // timeout order matches byte-for-byte. gen_statem runs as OTP stdlib
        // bytecode, so a divergence here is a DREAM timer / message-ordering /
        // selective-receive BIF bug, not a gen_statem bug.
        let vm = build_g6_statem_vm("phx_channel_stress");
        assert_probe_returns_pass(&vm, "phx_channel_stress");
    }

    #[test]
    fn statem_hibernate_slots_multitimeout_and_hibernate_wakeup_match_otp() {
        // Same-slot multi-timeout ordering + hibernate-then-timeout, the two
        // surfaces flagged as the likeliest DREAM BIF interaction bugs.
        //
        // In one state, `arm` queues an immediate {next_event, internal, ne}
        // plus THREE distinct zero-deadline generic timeouts {timeout,t1|t2|t3}.
        // OTP fires the next_event first (front-inserted), then the three
        // zero-deadline timeouts in SET order t1, t2, t3 -- a same-slot ordering
        // a naive timer wheel could shuffle. Then `hib` arms a real-deadline
        // {timeout, late} (30ms) and returns `hibernate`; the process hibernates
        // and the late timeout must still wake it and fire.
        //
        // OTP-29: [armed, {internal,ne}, {tmo,t1,t1c}, {tmo,t2,t2c},
        //          {tmo,t3,t3c}, hibernating, {tmo,late,latec}].
        let vm = build_g6_statem_vm("statem_hibernate_slots");
        assert_probe_returns_pass(&vm, "statem_hibernate_slots");
    }

    #[test]
    fn hibernate_reclaims_the_heap_and_never_wedges_on_a_queued_message() {
        // The two duties `erts_hibernate` (`beam_common.c:1568`) owes the caller,
        // for BOTH spellings -- `erlang:hibernate/3` (the BIF) and
        // `erlang:hibernate/0` (the OTP-28+ `i_hibernate` instruction, which
        // calls the very same `erts_hibernate`):
        //
        //   1. Shrink the heap through the equivalent of
        //      `erts_garbage_collect_hibernate` (`erl_gc.c:973`). OTP 29's
        //      `gen_server:loop_hibernate` (`gen_server.erl:2337`) uses
        //      `erlang:hibernate/0`, so this affects every idle gen_server that
        //      asks to hibernate.
        //
        //   2. Keep a process runnable when its mailbox is non-empty. OTP
        //      shrinks only
        //      `if (!erts_proc_sig_fetch(c_p))` and otherwise stays runnable.
        //      Parking after a message has already arrived would leave no later
        //      send to wake the process. Exercise both hibernate arities.
        //
        // The fixture self-asserts against OTP 29.0.5 (verified green there) and
        // uses the genuine erlang:spawn/1 wrapper for its captured functions.
        let mut vm = Vm::new();
        configure_pinned_otp_code_path(&mut vm);
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("hibernate_reclaim"))
            .expect("hibernate_reclaim.beam must load");
        let result = vm
            .run_scheduled("hibernate_reclaim", "probe", &[])
            .expect("hibernate_reclaim:probe/0 must complete without error");
        assert!(
            run_value_atom(&result) == Some("ok"),
            "hibernate_reclaim:probe/0 must return `ok` when heap shrinking and the \
             non-empty-mailbox guard hold for hibernate/0 and hibernate/3; got {result:?}"
        );
    }

    #[test]
    fn statem_call_timeout_async_call_timeout_and_req_resp_match_otp() {
        // call-timeout-mid-processing + the async request/response surface.
        //
        // A gen_statem:call(_, ping, 20) is issued while the server is parked in
        // a 100ms busy sleep; the 20ms caller timeout expires first, so the
        // caller gets exit:{timeout,_} and the server's late reply is dropped
        // via the deactivated alias-ref -- the caller mailbox must stay clean
        // (the monitor / alias / selective-receive path). Then send_request /
        // receive_response / check_response drive the async req-resp surface;
        // check_response on an unrelated message must return no_reply.
        //
        // OTP-29: [{call_timeout,{caught_exit,timeout}}, {mailbox,clean},
        //          {async_resp,{reply,{echoed,hello}}},
        //          {check_nomatch,consumed_unrelated},
        //          {async_resp2,{reply,{echoed,world}}}].
        let vm = build_g6_statem_vm("statem_call_timeout_async");
        assert_probe_returns_pass(&vm, "statem_call_timeout_async");
    }

    #[test]
    fn statem_state_timeout_postpone_survives_and_reorders_across_repeat_state() {
        // A state_timeout fires while events sit postponed, then those
        // events re-deliver across a repeat_state re-entry.
        //
        // On entering `waiting` a {state_timeout, 30, deadline} is armed; two
        // `{ev,_}` casts are postponed (`keep_state`, not a state change), so the
        // deadline remains armed and fires. The timeout drives
        // waiting -> active; the postponed `a` re-delivers and returns
        // repeat_state (re-firing enter), then `b` re-delivers after the
        // re-entry -- pinning the postpone-queue-across-repeat_state ordering.
        //
        // OTP-29: [{enter,waiting}, {wait_postpone,a}, {wait_postpone,b},
        //          deadline_fired, {enter,active},
        //          {active,a}, {enter,active}, {active,b}].
        let vm = build_g6_statem_vm("statem_state_timeout_postpone");
        assert_probe_returns_pass(&vm, "statem_state_timeout_postpone");
    }

    // -----------------------------------------------------------------------
    // receive-after timeout through an idle scheduler
    //
    // `wait_timeout_test:block/0` enters `receive _Any -> got_message after 10
    // -> timed_out` with no message ever sent. The process parks; the scheduler
    // run queue empties; the idle loop sleeps until the receive-after
    // timer's deadline, then `expire_timers` resumes the process at the `after`
    // clause. The result must be `timed_out` -- if the timer never fired, the
    // scheduler would return `Drained` (a scheduler-invariant error from
    // `run_entry`) or hang.
    //
    // OTP: `receive ... after T` arms a proc timer (`wait.src`,
    // `emu/msg_instrs.tab`); the timer service resumes the process at the
    // `timeout` opcode (`erl_time_sup.c` / `time.c` `bump_timer`).
    // -----------------------------------------------------------------------
    #[test]
    fn receive_after_timeout_fires_on_idle_scheduler() {
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("wait_timeout_test"))
            .expect("wait_timeout_test.beam must load");

        let result = vm
            .run_scheduled("wait_timeout_test", "block", &[])
            .expect("wait_timeout_test:block/0 must complete (timer must fire)");

        match run_value_atom(&result) {
            Some(name) => assert_eq!(
                name, "timed_out",
                "block/0 must take the `after` clause when no message arrives"
            ),
            None => panic!("block/0 must return atom `timed_out`, got: {result:?}"),
        }
    }

    // The message-present arm of `wait_timeout` still fires immediately.
    //
    // `wait_timeout_test:poll/0` sends `hello` to self before the receive, so
    // `wait_timeout` finds a message and matches it without arming a timer. The
    // result must be `got_hello` without arming a timer.
    #[test]
    fn receive_after_message_present_takes_match_arm() {
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("wait_timeout_test"))
            .expect("wait_timeout_test.beam must load");

        let result = vm
            .run_scheduled("wait_timeout_test", "poll", &[])
            .expect("wait_timeout_test:poll/0 must complete");

        match run_value_atom(&result) {
            Some(name) => assert_eq!(
                name, "got_hello",
                "poll/0 must match the message before the timeout"
            ),
            None => panic!("poll/0 must return atom `got_hello`, got: {result:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // Supervisor restart intensity
    //
    // OTP supervisor.erl:add_restart/1: with intensity=MaxR, period=MaxT,
    // when more than MaxR restarts occur within MaxT seconds the supervisor
    // terminates all child processes and then itself with reason `shutdown`.
    //
    // Relevant source path (supervisor.erl):
    //   restart/2 calls add_restart(State)
    //   add_restart returns {terminate, NState} when intensity exceeded
    //   restart/2 returns {shutdown, del_child(Child, NState)}
    //   supervisor loop terminates the supervisor process with reason `shutdown`
    //
    // The g4_max_restart_driver fixture:
    //   1. Start g4_max_restart_sup (one_for_one, intensity=2, period=5).
    //   2. erlang:monitor(process, SupPid).
    //   3. Kill child 1 -> supervisor restarts it (restart count = 1).
    //      Wait for child 2 to appear (yield-poll).
    //   4. Kill child 2 -> supervisor restarts it (restart count = 2).
    //      Wait for child 3 to appear (yield-poll).
    //   5. Kill child 3 -> add_restart returns {terminate, _}.
    //      Supervisor terminates with reason `shutdown`.
    //   6. receive {'DOWN', Ref, process, SupPid, shutdown} -> pass.
    //
    // OTP citations:
    //   supervisor.erl:add_restart/1  -- intensity/period check
    //   supervisor.erl:restart/2      -- {terminate, _} -> {shutdown, _}
    //   OTP docs: supervisor(3) -- "Restart intensity"
    // -----------------------------------------------------------------------

    /// Extend the supervisor VM with the restart-intensity fixtures.
    fn build_max_restart_vm() -> Vm {
        let mut vm = build_supervisor_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g4_max_restart_sup"))
            .expect("g4_max_restart_sup.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
            "g4_max_restart_driver",
        ))
        .expect("g4_max_restart_driver.beam must load");
        vm
    }

    #[test]
    fn supervisor_max_restarts_fixtures_lower_to_ir() {
        let _vm = build_max_restart_vm();
    }

    #[test]
    fn supervisor_max_restarts_exceeded() {
        // A supervisor terminates with reason `shutdown` when restart
        // intensity is exceeded.
        // g4_max_restart_driver:run/0 drives 3 child kills against a supervisor
        // with intensity=2,period=5.  After the 3rd kill, supervisor:add_restart/1
        // returns {terminate, _} and the supervisor exits with reason `shutdown`.
        // The driver receives {'DOWN', Ref, process, SupPid, shutdown} and
        // returns `pass`.
        //
        // The driver's `receive ... after 5000` arms a real receive-after
        // timer and the scheduler's idle loop advances
        // wall-clock time to fire it. In practice the supervisor delivers the
        // DOWN well before 5000ms (the kills/restarts run as fast as the
        // scheduler drives them), so the `after` branch is the safety net, not
        // the path the test exercises -- the DOWN arrives first and the timer
        // is cancelled.
        let vm = build_max_restart_vm();
        let result = vm
            .run_scheduled("g4_max_restart_driver", "run", &[])
            .expect("g4_max_restart_driver:run/0 must complete without error");

        if let Some(name) = run_value_atom(&result) {
            assert_eq!(
                name, "pass",
                "g4_max_restart_driver:run/0 must return `pass`"
            );
        } else {
            panic!(
                "g4_max_restart_driver:run/0 must return atom `pass`, got: {:?}",
                result
            );
        }
    }

    // -----------------------------------------------------------------------
    // Restart intensity when a child crashes itself
    //
    // The test above kills the child with an external `exit(Pid, kill)`. A `kill`
    // is untrappable and bypasses proc_lib's crash-report builder entirely, so
    // That path never exercises `proc_lib:my_info_1/3` ->
    // `process_info(self(), [registered_name, dictionary, ...])` /
    // `process_info(self(), messages)` while the dying child runs its own
    // termination code.
    //
    // This fixture makes the child crash itself (`error(deliberate)` inside its
    // gen_server callback). Each crash drives the proc_lib crash report, which
    // self-introspects during the child's termination. If that self-info
    // returns `undefined` (the supervisor-correctness bug -- a dying process
    // marked not-alive to itself too early), the crash report crashes, the
    // restart is not counted toward intensity, and the supervisor never
    // reaches `reached_max_restart_intensity`: it stays alive and the driver
    // times out instead of seeing the `shutdown` DOWN.
    //
    // OTP 29.0.5 oracle (verified live, escript): the driver returns `pass`
    // (supervisor terminates with `shutdown` on the 3rd self-crash).
    //
    // OTP citations:
    //   lib/stdlib/src/proc_lib.erl   my_info_1/3 -- process_info(self(), Keys)
    //   lib/stdlib/src/supervisor.erl add_restart/1, restart/2
    // -----------------------------------------------------------------------

    /// Extend the supervisor VM with the self-crashing-child fixtures.
    fn build_crash_intensity_vm() -> Vm {
        let mut vm = build_supervisor_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
            "g6_crash_intensity_sup",
        ))
        .expect("g6_crash_intensity_sup.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g6_self_crasher"))
            .expect("g6_self_crasher.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
            "g6_crash_intensity_driver",
        ))
        .expect("g6_crash_intensity_driver.beam must load");
        vm
    }

    #[test]
    fn g6_self_crash_intensity_fixtures_lower_to_ir() {
        let _vm = build_crash_intensity_vm();
    }

    #[test]
    fn g6_self_crash_supervisor_reaches_max_intensity() {
        // A supervisor whose child crashes itself (the proc_lib crash-report path)
        // must reach max restart intensity and terminate with `shutdown` --
        // exactly as it does for an externally killed child. This fails
        // when a dying process reports `process_info(self(), _)` as `undefined`
        // too early, crashing the crash report and dropping the restart count.
        let vm = build_crash_intensity_vm();
        let result = vm
            .run_scheduled("g6_crash_intensity_driver", "run", &[])
            .expect("g6_crash_intensity_driver:run/0 must complete without error");

        if let Some(name) = run_value_atom(&result) {
            assert_eq!(
                name, "pass",
                "g6_crash_intensity_driver:run/0 must return `pass` (supervisor \
                 reaches max restart intensity and exits `shutdown`)"
            );
        } else {
            panic!(
                "g6_crash_intensity_driver:run/0 must return atom `pass`, got: {:?}",
                result
            );
        }
    }

    // -----------------------------------------------------------------------
    // Supervisor restart strategies
    //
    // OTP citations:
    //   supervisor.erl:restart/4  lib/stdlib/src/supervisor.erl
    //     one_for_all arm: del_child + restart_multiple_children on all siblings
    //     rest_for_one arm: split_child + restart_multiple_children on successors
    //     simple_one_for_one arm: dyn_erase + do_start_child_i + dyn_store
    //   supervisor.erl:restart_multiple_children/3
    //   supervisor.erl:split_child/2
    // -----------------------------------------------------------------------

    /// Helper: extend the supervisor VM with the one_for_all probe fixtures.
    fn build_one_for_all_vm() -> Vm {
        let mut vm = build_supervisor_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g5_one_for_all_sup"))
            .expect("g5_one_for_all_sup.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
            "g5_one_for_all_driver",
        ))
        .expect("g5_one_for_all_driver.beam must load");
        vm
    }

    /// Helper: extend the supervisor VM with the rest_for_one probe fixtures.
    fn build_rest_for_one_vm() -> Vm {
        let mut vm = build_supervisor_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g5_rest_for_one_sup"))
            .expect("g5_rest_for_one_sup.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
            "g5_rest_for_one_driver",
        ))
        .expect("g5_rest_for_one_driver.beam must load");
        vm
    }

    /// Helper: extend the supervisor VM with the simple_one_for_one probe fixtures.
    fn build_simple_one_for_one_vm() -> Vm {
        let mut vm = build_supervisor_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
            "g5_simple_one_for_one_sup",
        ))
        .expect("g5_simple_one_for_one_sup.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
            "g5_simple_one_for_one_driver",
        ))
        .expect("g5_simple_one_for_one_driver.beam must load");
        vm
    }

    #[test]
    fn g5_one_for_all_fixtures_lower_to_ir() {
        let _vm = build_one_for_all_vm();
    }

    #[test]
    fn g5_one_for_all_restart_strategy() {
        // With `one_for_all`, all children restart when one child crashes.
        // g5_one_for_all_driver:run/0 drives:
        //   1. g5_one_for_all_sup:start_link/0 -> {ok, SupPid}
        //      (two children: counter_a, counter_b, both permanent)
        //   2. which_children -> record PidA1, PidB1
        //   3. exit(PidA1, kill) -- crash child A only
        //   4. Poll which_children until BOTH pids differ from originals:
        //      PidA2 =/= PidA1  AND  PidB2 =/= PidB1
        //   5. returns `pass`
        //
        // The key assertion is PidB2 =/= PidB1: if the strategy were
        // one_for_one, only child A would restart; B would keep its pid.
        //
        // OTP citation:
        //   supervisor.erl:restart/4 (one_for_all arm)
        //   supervisor.erl:restart_multiple_children/3
        let vm = build_one_for_all_vm();
        let result = vm
            .run_scheduled("g5_one_for_all_driver", "run", &[])
            .expect("g5_one_for_all_driver:run/0 must complete without error");

        if let Some(name) = run_value_atom(&result) {
            assert_eq!(
                name, "pass",
                "g5_one_for_all_driver:run/0 must return `pass`"
            );
        } else {
            panic!(
                "g5_one_for_all_driver:run/0 must return atom `pass`, got: {:?}",
                result
            );
        }
    }

    #[test]
    fn g5_rest_for_one_fixtures_lower_to_ir() {
        let _vm = build_rest_for_one_vm();
    }

    #[test]
    fn g5_rest_for_one_restart_strategy() {
        // With `rest_for_one`, when the middle child crashes, it and all
        // successors restart; predecessors keep their pids.
        //
        // g5_rest_for_one_driver:run/0 drives:
        //   1. g5_rest_for_one_sup:start_link/0 -> {ok, SupPid}
        //      (three children in order: counter_a, counter_b, counter_c)
        //   2. which_children -> record PidA1, PidB1, PidC1
        //   3. exit(PidB1, kill) -- crash the middle child
        //   4. Poll until PidB2 =/= PidB1 AND PidC2 =/= PidC1
        //   5. Assert PidA2 =:= PidA1 (predecessor unchanged)
        //   6. returns `pass`
        //
        // OTP citation:
        //   supervisor.erl:restart/4 (rest_for_one arm)
        //   supervisor.erl:split_child/2
        //   supervisor.erl:restart_multiple_children/3
        let vm = build_rest_for_one_vm();
        let result = vm
            .run_scheduled("g5_rest_for_one_driver", "run", &[])
            .expect("g5_rest_for_one_driver:run/0 must complete without error");

        if let Some(name) = run_value_atom(&result) {
            assert_eq!(
                name, "pass",
                "g5_rest_for_one_driver:run/0 must return `pass`"
            );
        } else {
            panic!(
                "g5_rest_for_one_driver:run/0 must return atom `pass`, got: {:?}",
                result
            );
        }
    }

    #[test]
    fn g5_simple_one_for_one_fixtures_lower_to_ir() {
        let _vm = build_simple_one_for_one_vm();
    }

    #[test]
    fn g5_simple_one_for_one_restart_strategy() {
        // `simple_one_for_one` provides a dynamic worker pool.
        // g5_simple_one_for_one_driver:run/0 drives:
        //   1. g5_simple_one_for_one_sup:start_link/0 -> {ok, SupPid}
        //      (template only; no pre-started children)
        //   2. which_children -> []  (no pre-started children)
        //   3. supervisor:start_child(SupPid, []) -> {ok, Pid1}
        //   4. exit(Pid1, kill)
        //   5. Poll which_children until a child with pid =/= Pid1 appears
        //   6. returns `pass`
        //
        // OTP citation:
        //   supervisor.erl:handle_call({start_child, EArgs}, ...)
        //     simple_one_for_one arm: appends EArgs to template MFArgs
        //   supervisor.erl:restart/4 (simple_one_for_one arm)
        //     dyn_erase + do_start_child_i + dyn_store
        let vm = build_simple_one_for_one_vm();
        let result = vm
            .run_scheduled("g5_simple_one_for_one_driver", "run", &[])
            .expect("g5_simple_one_for_one_driver:run/0 must complete without error");

        if let Some(name) = run_value_atom(&result) {
            assert_eq!(
                name, "pass",
                "g5_simple_one_for_one_driver:run/0 must return `pass`"
            );
        } else {
            panic!(
                "g5_simple_one_for_one_driver:run/0 must return atom `pass`, got: {:?}",
                result
            );
        }
    }

    // -----------------------------------------------------------------------
    // Advanced supervisor semantics, checked against OTP 29.0.5
    //
    // These probes drive the parts of supervisor.erl that depend most
    // heavily on DREAM's exit-signal classification, monitor, and
    // trap_exit BIFs: the restart-type matrix (transient/temporary),
    // auto_shutdown, and the introspection-API result shapes. Each driver
    // returns `pass` only when DREAM's observable behaviour matches the
    // OTP oracle; otherwise it crashes inside the fixture with a tagged
    // error naming the divergent step, surfacing as a `run_scheduled`
    // error here.
    //
    // OTP citations:
    //   supervisor.erl restart/2     -- transient/temporary classification
    //   supervisor.erl which_children/1, count_children/1
    //   supervisor.erl auto_shutdown / significant child / maybe_shutdown
    //   supervisor.erl get_childspec/2, check_childspecs/1
    // -----------------------------------------------------------------------

    /// Extend the supervisor VM with the shared exit-on-command worker.
    fn build_g7_vm() -> Vm {
        let mut vm = build_supervisor_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g7_exit_worker"))
            .expect("g7_exit_worker.beam must load");
        vm
    }

    /// Assert a `run_scheduled` result is the atom `pass`, else panic with
    /// the fixture/divergence detail.
    fn assert_pass(vm: &Vm, driver: &str) {
        let result = vm
            .run_scheduled(driver, "run", &[])
            .unwrap_or_else(|error| {
                if let VmError::CallError(inner) = &error
                    && let dreamvm_interp::InterpError::OwnedUncaughtException(exception) =
                        inner.as_ref()
                {
                    panic!(
                        "{driver}:run/0 raised {:?}: {:?}, stack {:?}",
                        exception.class(),
                        dreamvm_etf::owned_to_etf(exception.reason().clone()),
                        dreamvm_etf::owned_to_etf(exception.stacktrace().clone()),
                    );
                }
                panic!("{driver}:run/0 must complete without error: {error}");
            });
        if let Some(name) = run_value_atom(&result) {
            assert_eq!(name, "pass", "{driver}:run/0 must return `pass`");
        } else {
            panic!("{driver}:run/0 must return atom `pass`, got: {result:?}");
        }
    }

    #[test]
    fn g7_transient_restart_matrix() {
        // transient child: normal and shutdown exits leave an `undefined`
        // placeholder (spec retained, count active=0, workers=1); an
        // abnormal exit restarts with a fresh pid (active=1). restart_child/2
        // revives a stopped placeholder.
        //
        // OTP 29.0.5 oracle (erl -eval): g7_transient_driver:run/0 -> pass.
        // The likeliest DREAM divergence point: misclassifying `shutdown`
        // as abnormal (would restart instead of leaving a placeholder) or
        // `normal` as abnormal.
        let mut vm = build_g7_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g7_transient_sup"))
            .expect("g7_transient_sup.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g7_transient_driver"))
            .expect("g7_transient_driver.beam must load");
        assert_pass(&vm, "g7_transient_driver");
    }

    #[test]
    fn g7_temporary_never_restarts_and_removes_spec() {
        // temporary child: abnormal exit is never restarted AND the spec is
        // removed entirely (which_children=[], count specs=0). Distinguishes
        // temporary from transient/permanent, which retain an `undefined`
        // placeholder.
        //
        // OTP 29.0.5 oracle (erl -eval): g7_temporary_driver:run/0 -> pass.
        let mut vm = build_g7_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g7_temporary_sup"))
            .expect("g7_temporary_sup.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g7_temporary_driver"))
            .expect("g7_temporary_driver.beam must load");
        assert_pass(&vm, "g7_temporary_driver");
    }

    #[test]
    fn g7_auto_shutdown_any_significant() {
        // auto_shutdown=any_significant: a significant transient child that
        // exits normally (and so is not restarted) trips the supervisor's
        // self-shutdown with reason `shutdown`, taking siblings down too.
        // (OTP 24+ feature.)
        //
        // OTP 29.0.5 oracle (erl -eval): g7_auto_shutdown_driver:run/0 -> pass.
        let mut vm = build_g7_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g7_auto_shutdown_sup"))
            .expect("g7_auto_shutdown_sup.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
            "g7_auto_shutdown_driver",
        ))
        .expect("g7_auto_shutdown_driver.beam must load");
        assert_pass(&vm, "g7_auto_shutdown_driver");
    }

    #[test]
    fn g7_introspection_api_shapes() {
        // get_childspec/2 returns a normalized spec map with filled defaults
        // (modules => [CallbackModule], significant => false) on a present
        // id, and {error, not_found} on a missing one. check_childspecs/1
        // returns `ok` for a valid spec list and
        // {error, {invalid_child_spec, Bad}} for an invalid entry.
        //
        // OTP 29.0.5 oracle (erl -eval): g7_introspect_driver:run/0 -> pass.
        let mut vm = build_g7_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g7_transient_sup"))
            .expect("g7_transient_sup.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g7_introspect_driver"))
            .expect("g7_introspect_driver.beam must load");
        assert_pass(&vm, "g7_introspect_driver");
    }

    #[test]
    fn g7_shutdown_order_and_brutal_kill() {
        // On supervisor shutdown, graceful (timeout) children run
        // terminate/2 in REVERSE start order: with children a, b, c the
        // terminate reports arrive [c, b, a]. brutal_kill children are
        // killed with an untrappable exit(kill) and never run terminate/2.
        //
        // This exercises the graceful-shutdown exit-signal path (monitor +
        // exit(shutdown), trapped by the child, terminate/2 runs) versus the
        // untrappable kill path -- both DREAM BIF surfaces.
        //
        // OTP 29.0.5 oracle (erl -eval): g7_shutdown_order_driver:run/0 -> pass.
        let mut vm = build_g7_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g7_order_worker"))
            .expect("g7_order_worker.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g7_order_sup"))
            .expect("g7_order_sup.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g7_brutal_sup"))
            .expect("g7_brutal_sup.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
            "g7_shutdown_order_driver",
        ))
        .expect("g7_shutdown_order_driver.beam must load");
        assert_pass(&vm, "g7_shutdown_order_driver");
    }

    #[test]
    fn supervisor_stop_waits_for_trapping_accept_child_until_fatal_kill() {
        // Pinned prim_inet:accept0/3 selectively waits for inet_async replies.
        // A trapped shutdown remains queued while the child stays in accept;
        // infinity supervision therefore waits until an explicit fatal kill.
        // The real fixture synchronizes readiness, checks queued EXIT and
        // supervisor liveness, then requires supervisor DOWN after killing
        // the child. This distinguishes trapped signals from cancellation.
        let mut vm = build_supervisor_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
            "sup_infinity_accept_child",
        ))
        .expect("sup_infinity_accept_child.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
            "sup_infinity_accept_sup",
        ))
        .expect("sup_infinity_accept_sup.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
            "sup_infinity_accept_driver",
        ))
        .expect("sup_infinity_accept_driver.beam must load");
        assert_pass(&vm, "sup_infinity_accept_driver");
    }

    // -----------------------------------------------------------------------
    // Lazy cross-module resolution through a configured code path
    //
    // Verifies that `Vm::run_scheduled` with a configured code path resolves
    // cross-module calls lazily from disk without requiring all modules to be
    // pre-loaded with `Vm::load`.
    //
    // The canonical failing case was:
    //   `dreamvm run ping_pong_bench.beam 'ping_pong_bench:run/1' 5`
    //   -> undef on `g1_counter:start_link/0`
    // because `dreamvm run` did not wire its `--pa` code path into the scheduler.
    //
    // OTP citation: the auto-load hook mirrors `error_handler:undefined_function/3`
    // -> `code:ensure_loaded/1` in OTP's interactive mode
    // (`code_server.erl:ensure_loaded/2`).
    // -----------------------------------------------------------------------

    #[test]
    fn configure_code_path_enables_lazy_cross_module_resolution() {
        // Load only ping_pong_bench.beam (the entry module). Do not pre-load
        // g1_counter, gen_server, gen, proc_lib, or any OTP stack module.
        // The run must succeed via lazy loading from the code path.
        //
        // N=5: small enough to be fast; big enough to exercise the full
        // round-trip (start_link, 5 increment calls, get_count, stop).
        let mut vm = Vm::new();
        vm.load(dreamvm_test_fixtures::fixture_path("ping_pong_bench"))
            .expect("ping_pong_bench.beam must load into IR");

        // Build a code path that points at both the flat fixtures dir (which
        // has g1_counter.beam) and the otp/ subdir (gen_server, gen, proc_lib,
        // sys, logger, maps, lists, ...). Both dirs are needed because
        // g1_counter -> gen_server -> gen -> proc_lib -> logger -> maps/lists.
        let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        // dreamvm-test-fixtures is a sibling crate in the same crates/ dir.
        let fixture_root = manifest_dir
            .parent() // crates/
            .unwrap()
            .join("dreamvm-test-fixtures")
            .join("fixtures");
        let flat_dir = fixture_root.clone();
        let otp_dir = fixture_root.join("otp");

        // Both dirs must exist or the test environment is broken.
        assert!(
            flat_dir.is_dir(),
            "flat fixtures dir must exist: {}",
            flat_dir.display()
        );
        assert!(
            otp_dir.is_dir(),
            "otp fixtures dir must exist: {}",
            otp_dir.display()
        );

        use dreamvm_code_server::{CodePath, CodePathSources};
        let sources = CodePathSources {
            pa: vec![flat_dir, otp_dir],
            ..Default::default()
        };
        let path = CodePath::from_sources(&sources);
        vm.configure_code_path(path);

        let args = [OwnedTerm::portable_small(5).unwrap()];
        let result = vm.run_scheduled("ping_pong_bench", "run", &args).expect(
            "ping_pong_bench:run(5) must complete without undef; \
                 cross-module modules must be lazily resolved from the code path",
        );

        // The final count equals the number of round trips.
        assert_eq!(
            run_value_small(&result),
            Some(5i64),
            "ping_pong_bench:run(5) must return 5 (final count equals N)"
        );
    }
}
