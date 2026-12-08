#![forbid(unsafe_code)]

//! Errors for embedded runtime startup, shared by every feature set. The
//! matchable shape follows the selected feature graph: builds without the
//! `tokio` feature omit the `HostTaskCancelled` / `HostTaskPanicked` variants.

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
    /// OS thread creation failed while starting scheduler workers.
    #[error("failed to spawn scheduler thread: {0}")]
    ThreadSpawn(String),
    /// The VM's own Tokio runtime could not start.
    #[error("failed to start the VM's Tokio runtime: {0}")]
    TokioRuntime(String),
}

/// Concrete failure while executing an OTP boot script or application start at VM boot.
#[derive(Debug, thiserror::Error)]
pub enum BootExecError {
    /// A boot `apply` step raised or returned an error.
    #[error("boot apply {mfa} failed: {}", reason.display_limited(1024))]
    ApplyFailed {
        /// Failed `M:F/A`.
        mfa: Mfa,
        /// Detached failure reason term.
        reason: OwnedTerm,
    },
    /// An application to start has no `.app` file on the code path, usually
    /// because its BEAM project has not been compiled yet.
    #[error(
        "the `{application}` application is not on the code path; compile its BEAM project \
         first (for example with `dreamvm run`, `dreamvm test`, or `mix compile`), or add its \
         `ebin` directory with `VmConfig::library_dir`"
    )]
    MissingApplication {
        /// The application that could not be found.
        application: Atom,
    },
    /// Starting a kernel process (`application_controller`, `logger`, etc.) failed.
    #[error("boot kernel_process '{name}' at {mfa} failed: {}", reason.display_limited(1024))]
    KernelProcess {
        /// Kernel process registered name.
        name: Atom,
        /// The `M:F/A` the boot driver started the process with.
        mfa: Mfa,
        /// Detached failure reason term.
        reason: OwnedTerm,
    },
    /// Boot script or `.beam` module loading failed before execution, or the
    /// embedded boot driver failed in a way without a more specific variant.
    #[error("boot script failed: {0}")]
    Script(#[source] Box<dyn std::error::Error + Send + Sync + 'static>),
}

/// Why [`crate::Vm::start`] refused to boot.
#[derive(Debug, thiserror::Error)]
pub enum BootError {
    /// Host binary was compiled with `panic = "abort"`, preventing panic containment.
    #[error("DREAM requires panic = \"unwind\" to contain process panics")]
    PanicAbort,

    /// Runtime construction panicked anywhere inside DREAM's boot boundary.
    /// This covers the whole `Vm::start` construction path, not only
    /// pre-scheduler work; the no-Tokio async bridge also maps a lost startup
    /// task here. The panic payload itself is not preserved.
    #[error("DREAM boot panicked before the VM came up")]
    BootPanicked,

    /// Tokio cancelled the blocking task which was constructing the VM.
    #[cfg(feature = "tokio")]
    #[error("Tokio cancelled DREAM's startup task")]
    HostTaskCancelled {
        /// The original Tokio task failure.
        #[source]
        source: tokio::task::JoinError,
    },

    /// The blocking startup task panicked outside DREAM's boot boundary.
    #[cfg(feature = "tokio")]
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
    /// A configured VM extension failed its initializer.
    #[error(transparent)]
    ExtensionInit(#[from] crate::ExtensionInitError),
    /// `VmConfig::os_signals(true)` could not claim the process's OS signals:
    /// another VM in this process owns them ([`ClaimError::AlreadyOwned`]),
    /// or the signal dispatcher could not start.
    ///
    /// [`ClaimError::AlreadyOwned`]: dreamvm_resources::os_signal::ClaimError::AlreadyOwned
    #[error("cannot claim OS signals: {0}")]
    OsSignals(#[source] dreamvm_resources::os_signal::ClaimError),
}

impl From<CoreBootError> for BootError {
    fn from(err: CoreBootError) -> Self {
        match err {
            CoreBootError::ExtensionInit(error) => Self::ExtensionInit(error),
            CoreBootError::InvalidNodeName(name) => Self::Runtime {
                source: SchedulerRuntimeError::InvalidNodeName(name),
            },
            CoreBootError::OsSignals(source) => Self::OsSignals(source),
            CoreBootError::TokioRuntime(source) => Self::Runtime {
                source: SchedulerRuntimeError::TokioRuntime(source.to_string()),
            },
            #[cfg(feature = "beam-core")]
            CoreBootError::BeamLoad(load_err) => Self::Beam(Box::new(
                BeamBootError::application_boot(BootExecError::Script(Box::new(
                    std::io::Error::other(format!("failed to load .beam module: {load_err:?}")),
                ))),
            )),
            #[cfg(feature = "beam-core")]
            CoreBootError::SupportModuleLoad { module, error } => Self::Beam(Box::new(
                BeamBootError::runtime_service(SupportModuleLoadError { module, error }),
            )),
            CoreBootError::NativeChildHostAlreadyAttached => Self::Beam(Box::new(
                BeamBootError::new(BeamBootStage::RuntimeService, err.to_string()),
            )),
            CoreBootError::MemoryLimitExceeded {
                used_bytes,
                limit_bytes,
            } => Self::Beam(Box::new(BeamBootError::new(
                BeamBootStage::RuntimeService,
                format!(
                    "VM memory usage ({used_bytes} bytes) exceeds configured max_memory limit ({limit_bytes} bytes)"
                ),
            ))),
        }
    }
}

/// An embedded support module failed to load at VM boot. It is the source of a
/// [`BeamBootStage::RuntimeService`] error; recover it with
/// [`BeamBootError::downcast_runtime_service_ref`].
#[cfg(feature = "beam-core")]
#[derive(Debug)]
pub struct SupportModuleLoadError {
    /// The support module's name.
    pub module: &'static str,
    /// The loader's failure.
    pub error: dreamvm_core_code::beam_loader::BeamLoadError,
}

#[cfg(feature = "beam-core")]
impl fmt::Display for SupportModuleLoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "failed to load embedded support module `{}`: {:?}",
            self.module, self.error
        )
    }
}

#[cfg(feature = "beam-core")]
impl std::error::Error for SupportModuleLoadError {}

/// The BEAM startup stage that failed.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum BeamBootStage {
    /// OTP's application controller or boot script could not start an application.
    ApplicationBoot,
    /// DREAM could not load or decode `kernel.app`.
    KernelApplication,
    /// An application name could not be represented as a BEAM atom.
    InvalidApplicationName,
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
    application_boot: Option<BootExecError>,
    #[cfg(feature = "beam-core")]
    kernel_app: Option<dreamvm_core_code::AppKeysLoadError>,
    invalid_app_name: Option<(String, AtomError)>,
    child_commands: Option<ChildCommandInstallError>,
    custom_source: Option<Box<dyn std::error::Error + Send + Sync + 'static>>,
}

impl BeamBootError {
    /// Construct a `BeamBootError` for `stage` with `detail`.
    ///
    /// Detail-only: the typed source accessors return `None` unless the error
    /// was built through the matching typed constructor, which also sets that
    /// constructor's stage.
    #[must_use]
    pub fn new(stage: BeamBootStage, detail: impl Into<String>) -> Self {
        Self {
            stage,
            detail: detail.into(),
            application_boot: None,
            #[cfg(feature = "beam-core")]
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
            application_boot: None,
            #[cfg(feature = "beam-core")]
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
            application_boot: Some(err),
            #[cfg(feature = "beam-core")]
            kernel_app: None,
            invalid_app_name: None,
            child_commands: None,
            custom_source: None,
        }
    }

    /// Construct a `KernelApplication` failure (`feature = "beam-core"`).
    #[cfg(feature = "beam-core")]
    #[must_use]
    pub fn kernel_application(err: dreamvm_core_code::AppKeysLoadError) -> Self {
        let detail = err.to_string();
        Self {
            stage: BeamBootStage::KernelApplication,
            detail,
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
            application_boot: None,
            #[cfg(feature = "beam-core")]
            kernel_app: None,
            invalid_app_name: Some((name_str, err)),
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
            application_boot: None,
            #[cfg(feature = "beam-core")]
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

    /// Application boot source, when the error was built through
    /// [`Self::application_boot`] (which also sets that stage). A
    /// detail-only [`Self::new`] value with the same stage carries none.
    #[must_use]
    pub const fn as_application_boot_source(&self) -> Option<&BootExecError> {
        self.application_boot.as_ref()
    }

    /// Kernel `.app` load source, when the error was built through
    /// [`Self::kernel_application`] (`feature = "beam-core"`, which also sets
    /// that stage). A detail-only [`Self::new`] value with the same stage
    /// carries none.
    #[cfg(feature = "beam-core")]
    #[must_use]
    pub const fn as_kernel_application_source(
        &self,
    ) -> Option<&dreamvm_core_code::AppKeysLoadError> {
        self.kernel_app.as_ref()
    }

    /// Rejected application name string, when the error was built through
    /// [`Self::invalid_application_name_err`] (which also sets that stage). A
    /// detail-only [`Self::new`] value with the same stage carries none.
    #[must_use]
    pub fn invalid_application_name(&self) -> Option<&str> {
        self.invalid_app_name.as_ref().map(|(s, _)| s.as_str())
    }

    /// Atom error for rejected application name, when the error was built
    /// through [`Self::invalid_application_name_err`]. A detail-only
    /// [`Self::new`] value with the same stage carries none.
    #[must_use]
    pub const fn as_invalid_application_name_source(&self) -> Option<&AtomError> {
        match &self.invalid_app_name {
            Some((_, e)) => Some(e),
            None => None,
        }
    }

    /// Child-command installation error source, when the error was built
    /// through [`Self::child_commands`]. A detail-only [`Self::new`] value
    /// with the same stage carries none.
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
        #[cfg(feature = "beam-core")]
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

#[cfg(all(test, feature = "beam-core"))]
mod tests {
    use super::*;
    use dreamvm_core_code::beam_loader::BeamLoadError;

    #[test]
    fn a_support_module_load_failure_keeps_its_module_and_loader_error() {
        let BootError::Beam(beam) = BootError::from(CoreBootError::SupportModuleLoad {
            module: "dreamvm_native",
            error: BeamLoadError::ObsoleteAtomTable,
        }) else {
            panic!("a support module failure is a BEAM boot error");
        };
        assert_eq!(beam.stage(), BeamBootStage::RuntimeService);
        let source = beam
            .downcast_runtime_service_ref::<SupportModuleLoadError>()
            .expect("the typed source survives the SDK boundary");
        assert_eq!(source.module, "dreamvm_native");
        assert!(matches!(source.error, BeamLoadError::ObsoleteAtomTable));
        assert!(
            beam.detail().contains("dreamvm_native"),
            "{}",
            beam.detail()
        );
    }

    #[test]
    fn a_second_native_child_host_is_a_runtime_service_error() {
        let BootError::Beam(beam) = BootError::from(CoreBootError::NativeChildHostAlreadyAttached)
        else {
            panic!("an attach conflict is a BEAM boot error");
        };
        assert_eq!(beam.stage(), BeamBootStage::RuntimeService);
    }
}
