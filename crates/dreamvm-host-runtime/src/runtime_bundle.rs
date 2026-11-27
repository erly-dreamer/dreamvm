#![forbid(unsafe_code)]

//! Runtime bundle facade adding opt-in `embedded-otp` and `embedded-elixir`
//! constructors backed by `dreamvm-embedded-bundles`.

use std::borrow::Cow;

use dreamvm_core_code::{
    ApplicationBundle, CodePath, EmbeddedArchive, RuntimeBundle as CoreRuntimeBundle,
    RuntimeBundleError, RuntimeBundleProvenance, RuntimeProfile,
};

/// Immutable, per-VM runtime bundle (`Minimal`, `Otp`, or `Elixir`).
///
/// Packages the runtime profile, optional embedded OTP and Elixir archives,
/// and bundled [`ApplicationBundle`] payloads, with opt-in
/// `RuntimeBundle::embedded_otp` and `RuntimeBundle::embedded_elixir`
/// constructors when the corresponding Cargo features are enabled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeBundle(CoreRuntimeBundle);

impl RuntimeBundle {
    /// A runtime with application payloads but no bundled OTP or Elixir.
    #[must_use]
    pub fn minimal(applications: ApplicationBundle) -> Self {
        Self(CoreRuntimeBundle::minimal(applications))
    }

    /// Validate an OTP runtime archive and bind optional application payloads.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeBundleError`] if `otp_zip` is not a valid runtime archive.
    pub fn otp(
        otp_zip: impl Into<Cow<'static, [u8]>>,
        applications: ApplicationBundle,
    ) -> Result<Self, RuntimeBundleError> {
        CoreRuntimeBundle::otp(otp_zip, applications).map(Self)
    }

    /// Validate OTP + Elixir runtime archives and bind optional application payloads.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeBundleError`] if either archive is invalid.
    pub fn elixir(
        otp_zip: impl Into<Cow<'static, [u8]>>,
        elixir_zip: impl Into<Cow<'static, [u8]>>,
        applications: ApplicationBundle,
    ) -> Result<Self, RuntimeBundleError> {
        CoreRuntimeBundle::elixir(otp_zip, elixir_zip, applications).map(Self)
    }

    /// Validate a bundle assembled from [`EmbeddedArchive`] handles.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeBundleError`] if the supplied archives disagree with `profile`
    /// or fail validation.
    pub fn from_archives(
        profile: RuntimeProfile,
        otp: Option<EmbeddedArchive>,
        elixir: Option<EmbeddedArchive>,
        applications: ApplicationBundle,
    ) -> Result<Self, RuntimeBundleError> {
        CoreRuntimeBundle::from_archives(profile, otp, elixir, applications).map(Self)
    }

    /// Construct a validated OTP [`RuntimeBundle`] from the compiled-in embedded
    /// OTP archive (`feature = "embedded-otp"`).
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeBundleError`] if the embedded OTP archive is absent or
    /// fails validation.
    #[cfg(feature = "embedded-otp")]
    pub fn embedded_otp(applications: ApplicationBundle) -> Result<Self, RuntimeBundleError> {
        let otp = dreamvm_embedded_bundles::embedded_otp();
        Self::from_archives(RuntimeProfile::Otp, otp, None, applications)
    }

    /// Construct a validated Elixir [`RuntimeBundle`] from the compiled-in embedded
    /// OTP and Elixir archives (`feature = "embedded-elixir"`).
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeBundleError`] if either embedded archive is absent or
    /// fails validation.
    #[cfg(feature = "embedded-elixir")]
    pub fn embedded_elixir(applications: ApplicationBundle) -> Result<Self, RuntimeBundleError> {
        let otp = dreamvm_embedded_bundles::embedded_otp();
        let elixir = dreamvm_embedded_bundles::embedded_elixir();
        Self::from_archives(RuntimeProfile::Elixir, otp, elixir, applications)
    }

    /// Selected [`RuntimeProfile`] (`Minimal`, `Otp`, or `Elixir`).
    #[must_use]
    pub const fn profile(&self) -> RuntimeProfile {
        self.0.profile()
    }

    /// Canonical code-affecting provenance of this bundle.
    #[must_use]
    pub fn provenance(&self) -> RuntimeBundleProvenance {
        self.0.provenance()
    }

    /// Immutable assembled application payloads carried by this bundle.
    #[must_use]
    pub fn applications(&self) -> &ApplicationBundle {
        self.0.applications()
    }

    /// Whether this bundle carries an OTP runtime archive.
    #[must_use]
    pub const fn has_otp(&self) -> bool {
        self.0.has_otp()
    }

    /// Whether this bundle carries an Elixir runtime archive.
    #[must_use]
    pub const fn has_elixir(&self) -> bool {
        self.0.has_elixir()
    }

    /// The bundled OTP archive, if present.
    #[must_use]
    pub fn otp_archive(&self) -> Option<&EmbeddedArchive> {
        self.0.otp_archive()
    }

    /// The bundled Elixir archive, if present.
    #[must_use]
    pub fn elixir_archive(&self) -> Option<&EmbeddedArchive> {
        self.0.elixir_archive()
    }

    /// Install bundled code paths and archive handles onto `path`.
    pub fn install(&self, path: &mut CodePath) {
        self.0.install(path);
    }

    /// Register bundled immutable archives onto `path` without altering directory order.
    pub fn register_archives(&self, path: &mut CodePath) {
        self.0.register_archives(path);
    }

    #[allow(dead_code)]
    pub(crate) fn into_inner(self) -> CoreRuntimeBundle {
        self.0
    }
}

#[doc(hidden)]
impl From<CoreRuntimeBundle> for RuntimeBundle {
    fn from(inner: CoreRuntimeBundle) -> Self {
        Self(inner)
    }
}

#[doc(hidden)]
impl From<RuntimeBundle> for CoreRuntimeBundle {
    fn from(bundle: RuntimeBundle) -> Self {
        bundle.0
    }
}
