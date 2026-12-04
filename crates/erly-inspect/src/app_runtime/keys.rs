//! Key enum for the `application` module's RPC surface.
//!
//! `ApplicationKey` is the closed set of well-known application-spec keys.
//! Long-tail keys a controller does report land in `AppKeys::other` from
//! `get_all_key`, not in this enum.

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
/// Long-tail keys are not in this enum. The `.app` resource file accepts
/// arbitrary vendor keys (`runtime_dependencies` and friends), but those
/// are resource metadata the controller does not track: `get_key/2`
/// answers `undefined` for them and `get_all_key/1` returns only the
/// controller's own fixed key set. Any non-catalogue key a controller
/// *does* return (OTP version drift, vendor controller patches) lands in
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
    /// `maxP`: `pos_integer() | infinity`. Maximum processes. Deprecated in
    /// OTP: the spec still accepts it and `get_key` still reports the
    /// configured value, but nothing in `kernel` enforces it.
    MaxP,
    /// `maxT`: `timeout()` (a non-negative integer or `infinity`), in
    /// milliseconds. Maximum time the application is allowed to run; after
    /// it elapses the application terminates automatically.
    MaxT,
    /// `registered`: `[atom()]`. Registered names.
    Registered,
    /// `included_applications`: `[atom()]`.
    IncludedApplications,
    /// `optional_applications`: `[atom()]`. Present in OTP 24+ controllers
    /// (absent in 23.x); an older peer surfaces it as a missing key, not
    /// an error.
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
