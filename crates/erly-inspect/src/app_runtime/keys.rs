//! Key enum for the `application` module's RPC surface.
//!
//! `ApplicationKey` is the closed set of well-known application-spec keys.
//! Vendor and long-tail keys land in `AppKeys::other` from `get_all_key`,
//! not in this enum.

// ---------------------------------------------------------------------------
// ApplicationKey
// ---------------------------------------------------------------------------

/// A single application-spec key for `application:get_key/2` and
/// `application:get_all_key/1`.
///
/// The closed set covers the OTP `.app` resource catalogue as documented in
/// `lib/kernel/src/application.erl::get_key/2` spec (lines 972-980) and
/// `lib/kernel/src/application.erl::get_all_key/1` spec (lines 996-1002).
///
/// Wire atoms are verbatim OTP. Most multi-word keys are underscore-cased
/// (`start_phases`, `included_applications`, `optional_applications`);
/// `maxP` and `maxT` are camelCase per the OTP `.app` resource catalogue
/// (see `application_controller.erl:387-390` and
/// `lib/kernel/doc/references/app.md:51-52`). Variant names CamelCase
/// the wire form regardless.
///
/// Long-tail and vendor keys (`runtime_dependencies` and other
/// non-catalogue keys) are not in this enum. They land in
/// `AppKeys::other` from `get_all_key`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplicationKey {
    /// `description`: `string()`.
    Description,
    /// `vsn`: `string()`.
    Vsn,
    /// `id`: `string()`.
    Id,
    /// `modules`: `[atom()]`.
    Modules,
    /// `maxP`: `integer() | infinity`. Maximum processes. Deprecated in
    /// OTP: the spec still accepts it and `get_key` still reports it, but
    /// nothing in `kernel` enforces the value.
    MaxP,
    /// `maxT`: `integer() | infinity`. Maximum time, in milliseconds, that
    /// the application is allowed to run. After the specified time, the
    /// application terminates automatically.
    MaxT,
    /// `registered`: `[atom()]`. Registered names.
    Registered,
    /// `included_applications`: `[atom()]`.
    IncludedApplications,
    /// `optional_applications`: `[atom()]`. OTP-26+; absent on older peers
    /// surfaces as a missing key, not an error.
    OptionalApplications,
    /// `applications`: `[atom()]`. Applications this one depends on.
    Applications,
    /// `env`: `[{atom(), term()}]`. The application environment.
    Env,
    /// `mod`: `[] | {atom(), term()}`. The application callback module;
    /// the start arguments are an opaque term per the OTP spec
    /// (`application.erl` `application_opt()`).
    Mod,
    /// `start_phases`: `undefined | [{atom(), term()}]`. The phase
    /// arguments are an opaque term per the OTP spec.
    StartPhases,
}

impl ApplicationKey {
    /// The atom name OTP expects for this key on the wire.
    pub(crate) fn atom_name(self) -> &'static str {
        match self {
            Self::Description => "description",
            Self::Vsn => "vsn",
            Self::Id => "id",
            Self::Modules => "modules",
            Self::MaxP => "maxP",
            Self::MaxT => "maxT",
            Self::Registered => "registered",
            Self::IncludedApplications => "included_applications",
            Self::OptionalApplications => "optional_applications",
            Self::Applications => "applications",
            Self::Env => "env",
            Self::Mod => "mod",
            Self::StartPhases => "start_phases",
        }
    }
}
