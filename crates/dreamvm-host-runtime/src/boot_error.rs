//! Feature-invariant errors for embedded runtime startup.

use std::fmt;

use dreamvm_nif::core_codec::OwnedTerm;
use erly_symbols::{Atom, AtomError, Mfa};

use crate::ChildCommandInstallError;
use crate::core_host::CoreBootError;

/// Scheduler or node-identity infrastructure failure during VM boot.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SchedulerRuntimeError {
    /// Invalid node name supplied to `VmConfig`.
    #[error("invalid node name '{0}'")]
    InvalidNodeName(String),
    /// Scheduler stopped before startup completed.
    #[error("scheduler stopped during VM boot")]
    SchedulerBootStopped,
    /// OS thread creation failed while starting scheduler workers.
    #[error("failed to spawn scheduler thread: {0}")]
    ThreadSpawn(String),
    /// The VM's own Tokio runtime could not start.
    #[error("failed to start the VM's Tokio runtime: {0}")]
    TokioRuntime(String),
}

/// Ordered collection of missing `#[beam_module]` import targets detected at boot.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NativeImportTargets {
    targets: Vec<Mfa>,
}

impl NativeImportTargets {
    /// Construct from a list of missing `Mfa` targets.
    #[must_use]
    pub fn new(targets: Vec<Mfa>) -> Self {
        Self { targets }
    }

    /// Returns `true` when empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.targets.is_empty()
    }

    /// Number of missing import targets.
    #[must_use]
    pub fn len(&self) -> usize {
        self.targets.len()
    }

    /// Borrow as slice.
    #[must_use]
    pub fn as_slice(&self) -> &[Mfa] {
        &self.targets
    }

    /// Iterate over missing [`Mfa`] targets.
    pub fn iter(&self) -> std::slice::Iter<'_, Mfa> {
        self.targets.iter()
    }
}

/// Concrete failure while executing an OTP boot script or application start at VM boot.
#[derive(Debug, thiserror::Error)]
pub enum BootExecError {
    /// A boot `apply` step raised or returned an error.
    #[error("boot apply {mfa} failed")]
    ApplyFailed {
        /// Failed `M:F/A`.
        mfa: Mfa,
        /// Detached failure reason term.
        reason: OwnedTerm,
    },
    /// Starting a kernel process (`application_controller`, `logger`, etc.) failed.
    #[error("boot kernel_process '{name}' failed")]
    KernelProcess {
        /// Kernel process registered name.
        name: Atom,
        /// Detached failure reason term.
        reason: OwnedTerm,
    },
    /// Boot script or `.beam` module loading failed before execution.
    #[error("boot script failed: {0}")]
    Script(#[source] Box<dyn std::error::Error + Send + Sync + 'static>),
}

/// Why [`crate::Vm::start`] refused to boot.
#[derive(Debug, thiserror::Error)]
pub enum BootError {
    /// Host binary was compiled with `panic = "abort"`, preventing panic containment.
    #[error("DREAM requires panic = \"unwind\" to contain process panics")]
    PanicAbort,

    /// Runtime construction panicked before the scheduler started.
    #[error("DREAM boot panicked before the VM came up")]
    BootPanicked,

    /// Tokio cancelled the blocking task which was constructing the VM.
    #[error("Tokio cancelled DREAM's startup task")]
    HostTaskCancelled {
        /// The original Tokio task failure.
        #[source]
        source: tokio::task::JoinError,
    },

    /// The blocking startup task panicked outside DREAM's boot boundary.
    #[error("DREAM's startup task panicked")]
    HostTaskPanicked {
        /// The original Tokio task failure.
        #[source]
        source: tokio::task::JoinError,
    },

    /// Native scheduler runtime failed to initialize.
    #[error("{source}")]
    Runtime {
        /// Underlying scheduler runtime failure.
        #[source]
        source: SchedulerRuntimeError,
    },

    /// Startup reached a BEAM-specific configuration or runtime failure.
    #[error("{0}")]
    Beam(#[source] Box<BeamBootError>),
    /// `VmConfig::os_signals(true)` could not claim the process's OS signals:
    /// another VM in this process owns them ([`ClaimError::AlreadyOwned`]),
    /// or the signal dispatcher could not start.
    ///
    /// [`ClaimError::AlreadyOwned`]: dreamvm_os_signal::ClaimError::AlreadyOwned
    #[error("cannot claim OS signals: {0}")]
    OsSignals(#[source] dreamvm_os_signal::ClaimError),
}

impl From<CoreBootError> for BootError {
    fn from(err: CoreBootError) -> Self {
        match err {
            CoreBootError::InvalidNodeName(name) => Self::Runtime {
                source: SchedulerRuntimeError::InvalidNodeName(name),
            },
            CoreBootError::OsSignals(source) => Self::OsSignals(source),
            CoreBootError::TokioRuntime(source) => Self::Runtime {
                source: SchedulerRuntimeError::TokioRuntime(source.to_string()),
            },
            #[cfg(feature = "beam")]
            CoreBootError::BeamLoad(load_err) => Self::Beam(Box::new(
                BeamBootError::application_boot(BootExecError::Script(Box::new(
                    std::io::Error::other(format!("failed to load .beam module: {load_err:?}")),
                ))),
            )),
        }
    }
}

/// The BEAM startup stage that failed.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum BeamBootStage {
    /// OTP's application controller or boot script could not start an application.
    ApplicationBoot,
    /// DREAM could not load or decode `kernel.app`.
    KernelApplication,
    /// An application name could not be represented as a BEAM atom.
    InvalidApplicationName,
    /// A declared native import was absent from the loaded BEAM code.
    MissingNativeImports,
    /// The embedding executable's child-command shims could not be installed.
    ChildCommands,
    /// A VM-local runtime service could not acquire its boot resources.
    RuntimeService,
}

/// A typed BEAM-specific startup failure.
#[derive(Debug)]
pub struct BeamBootError {
    stage: BeamBootStage,
    detail: String,
    missing_imports: Option<NativeImportTargets>,
    application_boot: Option<BootExecError>,
    #[cfg(feature = "beam")]
    kernel_app: Option<dreamvm_core_code::AppKeysLoadError>,
    invalid_app_name: Option<(String, AtomError)>,
    child_commands: Option<ChildCommandInstallError>,
    custom_source: Option<Box<dyn std::error::Error + Send + Sync + 'static>>,
}

impl BeamBootError {
    /// Construct a `BeamBootError` for `stage` with `detail`.
    #[must_use]
    pub fn new(stage: BeamBootStage, detail: impl Into<String>) -> Self {
        Self {
            stage,
            detail: detail.into(),
            missing_imports: None,
            application_boot: None,
            #[cfg(feature = "beam")]
            kernel_app: None,
            invalid_app_name: None,
            child_commands: None,
            custom_source: None,
        }
    }

    /// Construct a `BeamBootError` wrapping an external runtime-service error (e.g. `NamedNodeBootError`).
    #[must_use]
    pub fn runtime_service<E>(err: E) -> Self
    where
        E: std::error::Error + Send + Sync + 'static,
    {
        let detail = err.to_string();
        Self {
            stage: BeamBootStage::RuntimeService,
            detail,
            missing_imports: None,
            application_boot: None,
            #[cfg(feature = "beam")]
            kernel_app: None,
            invalid_app_name: None,
            child_commands: None,
            custom_source: Some(Box::new(err)),
        }
    }

    /// Downcast a `RuntimeService` source to `E`.
    #[must_use]
    pub fn downcast_runtime_service_ref<E: std::error::Error + 'static>(&self) -> Option<&E> {
        self.custom_source
            .as_ref()
            .and_then(|b| (**b).downcast_ref::<E>())
    }

    /// Construct an `ApplicationBoot` failure from a [`BootExecError`].
    #[must_use]
    pub fn application_boot(err: BootExecError) -> Self {
        let detail = err.to_string();
        Self {
            stage: BeamBootStage::ApplicationBoot,
            detail,
            missing_imports: None,
            application_boot: Some(err),
            #[cfg(feature = "beam")]
            kernel_app: None,
            invalid_app_name: None,
            child_commands: None,
            custom_source: None,
        }
    }

    /// Construct a `KernelApplication` failure (`feature = "beam"`).
    #[cfg(feature = "beam")]
    #[must_use]
    pub fn kernel_application(err: dreamvm_core_code::AppKeysLoadError) -> Self {
        let detail = err.to_string();
        Self {
            stage: BeamBootStage::KernelApplication,
            detail,
            missing_imports: None,
            application_boot: None,
            kernel_app: Some(err),
            invalid_app_name: None,
            child_commands: None,
            custom_source: None,
        }
    }

    /// Construct an `InvalidApplicationName` failure.
    #[must_use]
    pub fn invalid_application_name_err(name: impl Into<String>, err: AtomError) -> Self {
        let name_str = name.into();
        let detail = format!("invalid application name {name_str:?}: {err}");
        Self {
            stage: BeamBootStage::InvalidApplicationName,
            detail,
            missing_imports: None,
            application_boot: None,
            #[cfg(feature = "beam")]
            kernel_app: None,
            invalid_app_name: Some((name_str, err)),
            child_commands: None,
            custom_source: None,
        }
    }

    /// Construct a missing-imports boot error.
    #[must_use]
    pub fn missing_imports(targets: NativeImportTargets) -> Self {
        let joined = targets
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        Self {
            stage: BeamBootStage::MissingNativeImports,
            detail: format!("missing declared BEAM imports: {joined}"),
            missing_imports: Some(targets),
            application_boot: None,
            #[cfg(feature = "beam")]
            kernel_app: None,
            invalid_app_name: None,
            child_commands: None,
            custom_source: None,
        }
    }

    /// Construct a child-commands installation failure.
    #[must_use]
    pub fn child_commands(err: ChildCommandInstallError) -> Self {
        let detail = err.to_string();
        Self {
            stage: BeamBootStage::ChildCommands,
            detail,
            missing_imports: None,
            application_boot: None,
            #[cfg(feature = "beam")]
            kernel_app: None,
            invalid_app_name: None,
            child_commands: Some(err),
            custom_source: None,
        }
    }

    /// Classify the failed BEAM startup stage.
    #[must_use]
    pub const fn stage(&self) -> BeamBootStage {
        self.stage
    }

    /// Human-readable diagnostic message for this boot failure.
    #[must_use]
    pub fn detail(&self) -> &str {
        &self.detail
    }

    /// Declared native imports absent at startup, when `stage() == MissingNativeImports`.
    #[must_use]
    pub const fn missing_native_imports(&self) -> Option<&NativeImportTargets> {
        self.missing_imports.as_ref()
    }

    /// Application boot source, when `stage() == ApplicationBoot`.
    #[must_use]
    pub const fn as_application_boot_source(&self) -> Option<&BootExecError> {
        self.application_boot.as_ref()
    }

    /// Kernel `.app` load source, when `stage() == KernelApplication` (`feature = "beam"`).
    #[cfg(feature = "beam")]
    #[must_use]
    pub const fn as_kernel_application_source(
        &self,
    ) -> Option<&dreamvm_core_code::AppKeysLoadError> {
        self.kernel_app.as_ref()
    }

    /// Rejected application name string, when `stage() == InvalidApplicationName`.
    #[must_use]
    pub fn invalid_application_name(&self) -> Option<&str> {
        self.invalid_app_name.as_ref().map(|(s, _)| s.as_str())
    }

    /// Atom error for rejected application name, when `stage() == InvalidApplicationName`.
    #[must_use]
    pub const fn as_invalid_application_name_source(&self) -> Option<&AtomError> {
        match &self.invalid_app_name {
            Some((_, e)) => Some(e),
            None => None,
        }
    }

    /// Child-command installation error source, when `stage() == ChildCommands`.
    #[must_use]
    pub const fn as_child_commands_source(&self) -> Option<&ChildCommandInstallError> {
        self.child_commands.as_ref()
    }
}

impl fmt::Display for BeamBootError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.detail)
    }
}

impl std::error::Error for BeamBootError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        if let Some(ref e) = self.application_boot {
            return Some(e);
        }
        #[cfg(feature = "beam")]
        if let Some(ref e) = self.kernel_app {
            return Some(e);
        }
        if let Some((_, ref e)) = self.invalid_app_name {
            return Some(e);
        }
        if let Some(ref e) = self.child_commands {
            return Some(e);
        }
        if let Some(ref e) = self.custom_source {
            return Some(e.as_ref());
        }
        None
    }
}
