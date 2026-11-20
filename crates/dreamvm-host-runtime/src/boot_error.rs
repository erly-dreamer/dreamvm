//! Feature-invariant errors for embedded runtime startup.

use std::fmt;

use crate::ChildCommandInstallError;
use crate::core_host::CoreBootError;

/// Why [`crate::Vm::start`] refused to boot.
#[derive(Debug, thiserror::Error)]
pub enum BootError {
    /// Invalid node name supplied to `VmConfig`.
    #[error("invalid node name '{0}'")]
    InvalidNodeName(String),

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

    /// Startup reached a BEAM-specific configuration or runtime failure.
    #[error("{0}")]
    Beam(#[source] BeamBootError),
}

impl From<CoreBootError> for BootError {
    fn from(err: CoreBootError) -> Self {
        match err {
            CoreBootError::InvalidNodeName(name) => Self::InvalidNodeName(name),
            #[cfg(feature = "beam")]
            CoreBootError::BeamLoad(load_err) => Self::Beam(BeamBootError::new(
                BeamBootStage::ApplicationBoot,
                format!("failed to load .beam module: {load_err:?}"),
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
    missing_imports: Vec<&'static dreamvm_nif::imports::BeamImportRegistration>,
    child_commands: Option<ChildCommandInstallError>,
}

impl BeamBootError {
    /// Construct a `BeamBootError` for `stage` with `detail`.
    #[must_use]
    pub fn new(stage: BeamBootStage, detail: impl Into<String>) -> Self {
        Self {
            stage,
            detail: detail.into(),
            missing_imports: Vec::new(),
            child_commands: None,
        }
    }

    /// Construct a missing-imports boot error.
    #[must_use]
    pub fn missing_imports(
        missing: Vec<&'static dreamvm_nif::imports::BeamImportRegistration>,
    ) -> Self {
        let joined = missing
            .iter()
            .map(|r| format!("{}:{}/{}", r.module, r.function, r.arity))
            .collect::<Vec<_>>()
            .join(", ");
        Self {
            stage: BeamBootStage::MissingNativeImports,
            detail: format!("missing declared BEAM imports: {joined}"),
            missing_imports: missing,
            child_commands: None,
        }
    }

    /// Construct a child-commands installation failure.
    #[must_use]
    pub fn child_commands(err: ChildCommandInstallError) -> Self {
        let detail = err.to_string();
        Self {
            stage: BeamBootStage::ChildCommands,
            detail,
            missing_imports: Vec::new(),
            child_commands: Some(err),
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
    pub fn missing_native_imports(
        &self,
    ) -> &[&'static dreamvm_nif::imports::BeamImportRegistration] {
        &self.missing_imports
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
        self.child_commands
            .as_ref()
            .map(|e| e as &(dyn std::error::Error + 'static))
    }
}
