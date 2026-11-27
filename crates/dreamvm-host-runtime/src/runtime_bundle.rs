#![forbid(unsafe_code)]

//! Runtime bundle facade adding opt-in `embedded-otp` and `embedded-elixir`
//! constructors backed by `dreamvm-embedded-bundles`.

use std::borrow::Cow;
use std::ops::Deref;

use dreamvm_core_code::{
    ApplicationBundle, EmbeddedArchive, RuntimeBundle as CoreRuntimeBundle, RuntimeBundleError,
    RuntimeProfile,
};

/// Immutable, per-VM runtime bundle (`Minimal`, `Otp`, or `Elixir`).
///
/// Wraps [`dreamvm_core_code::RuntimeBundle`] and exposes opt-in
/// [`RuntimeBundle::embedded_otp`] and [`RuntimeBundle::embedded_elixir`]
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

    /// Unwrap the inner [`dreamvm_core_code::RuntimeBundle`].
    #[must_use]
    pub fn into_inner(self) -> CoreRuntimeBundle {
        self.0
    }
}

impl Deref for RuntimeBundle {
    type Target = CoreRuntimeBundle;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl From<CoreRuntimeBundle> for RuntimeBundle {
    fn from(inner: CoreRuntimeBundle) -> Self {
        Self(inner)
    }
}

impl From<RuntimeBundle> for CoreRuntimeBundle {
    fn from(bundle: RuntimeBundle) -> Self {
        bundle.0
    }
}
