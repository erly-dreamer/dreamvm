//! Feature-invariant errors for embedded runtime startup.

use std::fmt;

use crate::scheduler_runtime::SchedulerRuntimeError;

/// Why [`crate::Vm::start`] refused to boot.
///
/// This enum has the same variants with and without the `beam` Cargo feature,
/// so Cargo feature unification cannot change an application's exhaustive
/// matches. BEAM-specific failures are grouped under [`Self::Beam`] and can be
/// classified through [`BeamBootError::stage`].
#[derive(Debug, thiserror::Error)]
pub enum BootError {
    /// The binary was compiled with `panic = "abort"`, but native panic
    /// isolation requires unwinding at the call boundary.
    #[error(
        "DREAM requires panic=unwind for native-call isolation. Remove \
         `-C panic=abort` from RUSTFLAGS and set `panic = \"unwind\"` in \
         your binary's release profile."
    )]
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

    /// The scheduler's Tokio runtime or owning thread could not start.
    #[error("DREAM could not start its scheduler runtime: {source}")]
    Runtime {
        /// The runtime infrastructure failure.
        #[source]
        source: SchedulerRuntimeError,
    },

    /// Startup reached a BEAM-specific configuration or runtime failure.
    #[error("{0}")]
    Beam(#[source] BeamBootError),
}

/// The BEAM startup stage that failed.
///
/// This classification remains available in native-only builds so code can
/// use one feature-invariant error-handling path. A native-only VM cannot
/// produce [`BootError::Beam`].
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum BeamBootStage {
    /// OTP's application controller could not start an application.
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
///
/// The representation is private so enabling `beam` does not change this
/// type's public shape. Use [`Self::stage`] for feature-independent
/// classification. With `beam` enabled, the typed accessors expose the exact
/// source retained for each stage.
#[derive(Debug)]
pub struct BeamBootError {
    inner: beam_error::Repr,
}

impl BeamBootError {
    /// Classify the failed BEAM startup stage.
    #[must_use]
    pub fn stage(&self) -> BeamBootStage {
        self.inner.stage()
    }

    /// Return the application boot executor failure, when this is that stage.
    #[cfg(feature = "beam")]
    #[must_use]
    pub fn as_application_boot_source(&self) -> Option<&crate::embed::BootExecError> {
        match &self.inner {
            beam_error::Repr::ApplicationBoot(source) => Some(source),
            _ => None,
        }
    }

    /// Return the `kernel.app` lookup or parse failure, when applicable.
    #[cfg(feature = "beam")]
    #[must_use]
    pub fn as_kernel_application_source(&self) -> Option<&crate::embed::AppKeysLoadError> {
        match &self.inner {
            beam_error::Repr::KernelApplication(source) => Some(source),
            _ => None,
        }
    }

    /// Return the rejected application name, when applicable.
    #[cfg(feature = "beam")]
    #[must_use]
    pub fn invalid_application_name(&self) -> Option<&str> {
        match &self.inner {
            beam_error::Repr::InvalidApplicationName { name, .. } => Some(name.as_str()),
            _ => None,
        }
    }

    /// Return the application-name atom failure, when applicable.
    #[cfg(feature = "beam")]
    #[must_use]
    pub fn as_invalid_application_name_source(&self) -> Option<&erly_symbols::AtomError> {
        match &self.inner {
            beam_error::Repr::InvalidApplicationName { source, .. } => Some(source),
            _ => None,
        }
    }

    /// Return the missing native import targets, when this is that stage.
    #[cfg(feature = "beam")]
    #[must_use]
    pub fn missing_native_imports(&self) -> Option<&crate::embed::NativeImportTargets> {
        match &self.inner {
            beam_error::Repr::MissingNativeImports(targets) => Some(targets),
            _ => None,
        }
    }

    /// Return the child-command installation failure, when applicable.
    #[cfg(feature = "beam")]
    #[must_use]
    pub fn as_child_commands_source(&self) -> Option<&crate::ChildCommandInstallError> {
        match &self.inner {
            beam_error::Repr::ChildCommands(source) => Some(source),
            _ => None,
        }
    }

    /// Return the VM-local runtime service failure, when applicable.
    #[cfg(feature = "beam")]
    #[must_use]
    pub fn as_runtime_service_source(
        &self,
    ) -> Option<&(dyn std::error::Error + Send + Sync + 'static)> {
        match &self.inner {
            beam_error::Repr::RuntimeService(source) => Some(source.as_ref()),
            _ => None,
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn from_application_boot(source: crate::embed::BootExecError) -> Self {
        Self {
            inner: beam_error::Repr::ApplicationBoot(source),
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn from_kernel_application(source: crate::embed::AppKeysLoadError) -> Self {
        Self {
            inner: beam_error::Repr::KernelApplication(source),
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn from_invalid_application_name(
        name: String,
        source: erly_symbols::AtomError,
    ) -> Self {
        Self {
            inner: beam_error::Repr::InvalidApplicationName { name, source },
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn from_missing_native_imports(targets: crate::embed::NativeImportTargets) -> Self {
        Self {
            inner: beam_error::Repr::MissingNativeImports(targets),
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn from_child_commands(source: crate::ChildCommandInstallError) -> Self {
        Self {
            inner: beam_error::Repr::ChildCommands(source),
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn from_runtime_service(source: Box<dyn std::error::Error + Send + Sync>) -> Self {
        Self {
            inner: beam_error::Repr::RuntimeService(source),
        }
    }
}

impl fmt::Display for BeamBootError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.inner.fmt(formatter)
    }
}

impl std::error::Error for BeamBootError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.inner.source()
    }
}

impl From<BeamBootError> for BootError {
    fn from(source: BeamBootError) -> Self {
        Self::Beam(source)
    }
}

mod beam_error {
    use std::fmt;

    use super::BeamBootStage;

    #[derive(Debug)]
    pub(super) enum Repr {
        #[cfg(feature = "beam")]
        ApplicationBoot(crate::embed::BootExecError),
        #[cfg(feature = "beam")]
        KernelApplication(crate::embed::AppKeysLoadError),
        #[cfg(feature = "beam")]
        InvalidApplicationName {
            name: String,
            source: erly_symbols::AtomError,
        },
        #[cfg(feature = "beam")]
        MissingNativeImports(crate::embed::NativeImportTargets),
        #[cfg(feature = "beam")]
        ChildCommands(crate::ChildCommandInstallError),
        #[cfg(feature = "beam")]
        RuntimeService(Box<dyn std::error::Error + Send + Sync>),
    }

    impl Repr {
        pub(super) fn stage(&self) -> BeamBootStage {
            match self {
                #[cfg(not(feature = "beam"))]
                _ => unreachable!("BEAM boot errors require the `beam` feature"),
                #[cfg(feature = "beam")]
                Self::ApplicationBoot(_) => BeamBootStage::ApplicationBoot,
                #[cfg(feature = "beam")]
                Self::KernelApplication(_) => BeamBootStage::KernelApplication,
                #[cfg(feature = "beam")]
                Self::InvalidApplicationName { .. } => BeamBootStage::InvalidApplicationName,
                #[cfg(feature = "beam")]
                Self::MissingNativeImports(_) => BeamBootStage::MissingNativeImports,
                #[cfg(feature = "beam")]
                Self::ChildCommands(_) => BeamBootStage::ChildCommands,
                #[cfg(feature = "beam")]
                Self::RuntimeService(_) => BeamBootStage::RuntimeService,
            }
        }
    }

    impl fmt::Display for Repr {
        fn fmt(&self, _formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self {
                #[cfg(not(feature = "beam"))]
                _ => unreachable!("BEAM boot errors require the `beam` feature"),
                #[cfg(feature = "beam")]
                Self::ApplicationBoot(source) => {
                    write!(
                        _formatter,
                        "DREAM could not start its embedded applications: {source}"
                    )
                }
                #[cfg(feature = "beam")]
                Self::KernelApplication(source) => {
                    write!(
                        _formatter,
                        "DREAM could not prepare the kernel application: {source}"
                    )
                }
                #[cfg(feature = "beam")]
                Self::InvalidApplicationName { name, source } => {
                    write!(
                        _formatter,
                        "DREAM cannot start application {name:?}: {source}"
                    )
                }
                #[cfg(feature = "beam")]
                Self::MissingNativeImports(targets) => {
                    write!(
                        _formatter,
                        "DREAM boot found missing native import targets: {targets}"
                    )
                }
                #[cfg(feature = "beam")]
                Self::ChildCommands(source) => write!(
                    _formatter,
                    "DREAM could not prepare child commands for the embedded VM: {source}"
                ),
                #[cfg(feature = "beam")]
                Self::RuntimeService(source) => write!(
                    _formatter,
                    "DREAM could not start a VM-local runtime service: {source}"
                ),
            }
        }
    }

    impl std::error::Error for Repr {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            match self {
                #[cfg(not(feature = "beam"))]
                _ => None,
                #[cfg(feature = "beam")]
                Self::ApplicationBoot(source) => Some(source),
                #[cfg(feature = "beam")]
                Self::KernelApplication(source) => Some(source),
                #[cfg(feature = "beam")]
                Self::InvalidApplicationName { source, .. } => Some(source),
                #[cfg(feature = "beam")]
                Self::MissingNativeImports(_) => None,
                #[cfg(feature = "beam")]
                Self::ChildCommands(source) => Some(source),
                #[cfg(feature = "beam")]
                Self::RuntimeService(source) => Some(source.as_ref()),
            }
        }
    }
}

#[cfg(all(test, feature = "beam"))]
mod tests {
    use std::error::Error;
    use std::fmt;

    use super::{BeamBootError, BeamBootStage, BootError};
    use crate::{AppKeysLoadError, BootExecError, ChildCommandInstallError};

    #[derive(Debug)]
    struct RuntimeServiceFailure;

    impl fmt::Display for RuntimeServiceFailure {
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("runtime service failed")
        }
    }

    impl Error for RuntimeServiceFailure {}

    fn beam_source(error: &BootError) -> &BeamBootError {
        error
            .source()
            .and_then(|source| source.downcast_ref::<BeamBootError>())
            .expect("BootError::Beam retains the typed BeamBootError source")
    }

    #[test]
    fn every_beam_stage_preserves_its_typed_source_chain() {
        let error = BootError::from(BeamBootError::from_application_boot(
            BootExecError::ApplyWedged {
                module: "application".to_owned(),
                function: "ensure_all_started".to_owned(),
                arity: 1,
                budget: 1,
            },
        ));
        let beam = beam_source(&error);
        assert_eq!(beam.stage(), BeamBootStage::ApplicationBoot);
        assert!(
            beam.source()
                .and_then(|source| source.downcast_ref::<BootExecError>())
                .is_some()
        );
        assert!(beam.as_application_boot_source().is_some());

        let error = BootError::from(BeamBootError::from_kernel_application(
            AppKeysLoadError::NotOnPath("kernel".to_owned()),
        ));
        let beam = beam_source(&error);
        assert_eq!(beam.stage(), BeamBootStage::KernelApplication);
        assert!(
            beam.source()
                .and_then(|source| source.downcast_ref::<AppKeysLoadError>())
                .is_some()
        );
        assert!(beam.as_kernel_application_source().is_some());

        let invalid_name = "x".repeat(256);
        let error = BootError::from(BeamBootError::from_invalid_application_name(
            invalid_name.clone(),
            erly_symbols::AtomError::TooLong,
        ));
        let beam = beam_source(&error);
        assert_eq!(beam.stage(), BeamBootStage::InvalidApplicationName);
        assert!(
            beam.source()
                .and_then(|source| source.downcast_ref::<erly_symbols::AtomError>())
                .is_some()
        );
        assert_eq!(beam.invalid_application_name(), Some(invalid_name.as_str()));
        assert!(beam.as_invalid_application_name_source().is_some());

        let error = BootError::from(BeamBootError::from_missing_native_imports(
            crate::NativeImportTargets::from_registrations(std::iter::empty::<
                &'static dreamvm_nif::imports::BeamImportRegistration,
            >()),
        ));
        let beam = beam_source(&error);
        assert_eq!(beam.stage(), BeamBootStage::MissingNativeImports);
        assert!(beam.source().is_none());
        assert!(beam.missing_native_imports().is_some());

        let error = BootError::from(BeamBootError::from_child_commands(
            ChildCommandInstallError::CurrentExecutable {
                source: std::io::Error::other("current executable unavailable"),
            },
        ));
        let beam = beam_source(&error);
        assert_eq!(beam.stage(), BeamBootStage::ChildCommands);
        assert!(
            beam.source()
                .and_then(|source| source.downcast_ref::<ChildCommandInstallError>())
                .is_some()
        );
        assert!(beam.as_child_commands_source().is_some());

        let error = BootError::from(BeamBootError::from_runtime_service(Box::new(
            RuntimeServiceFailure,
        )));
        let beam = beam_source(&error);
        assert_eq!(beam.stage(), BeamBootStage::RuntimeService);
        assert!(
            beam.source()
                .and_then(|source| source.downcast_ref::<RuntimeServiceFailure>())
                .is_some()
        );
        assert!(beam.as_runtime_service_source().is_some());
    }
}
