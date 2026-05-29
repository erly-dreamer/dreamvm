//! Public types for the release walker.
//!
//! All types that carry a lifetime `'a` borrow from the decompressed tarball
//! bytes supplied to [`crate::from_tarball_bytes`].  Callers must keep those
//! bytes alive for as long as they hold any [`Release`] or slice derived from
//! it.  No payload bytes are cloned; the trade-off is an explicit lifetime
//! rather than owned storage.

use std::collections::BTreeMap;

use erly_appup::ApplicationStartType;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Top-level release value
// ---------------------------------------------------------------------------

/// A typed view over an OTP release tarball.
///
/// All `Option<&'a [u8]>` fields and `BTreeMap<_, &'a [u8]>` fields borrow
/// from the decompressed bytes passed to [`crate::from_tarball_bytes`].
/// See the module-level note in `lib.rs` about the two-step construction
/// pattern and lifetime obligations.
///
/// The `Release` value is concerned with *shape*, not *consistency*. It does
/// not verify that every application in `.rel` has a matching `lib/` directory,
/// or that any two `.beam` files agree on module attributes. Consistency
/// analysis belongs one level up in a higher-layer HCR safety analyser or a
/// hypothetical `erly-release-validator`.
#[derive(Debug)]
pub struct Release<'a> {
    /// The release name from the `.rel` file.
    pub name: String,
    /// The release version (also the `releases/<RelVsn>/` directory name).
    pub vsn: String,
    /// The parsed `.rel` file.
    pub rel: RelSpec,
    /// Per-application directory contents, keyed by application name.
    pub applications: BTreeMap<Atom, ApplicationDir<'a>>,
    /// Raw bytes of the `relup` file, if present.
    pub relup_bytes: Option<&'a [u8]>,
    /// Raw bytes of a `.script` file, if present.
    ///
    /// `systools:make_tar` does NOT include `.script` files in OTP release
    /// tarballs -- only the binary `start.boot` is written.  This field is
    /// populated when a non-OTP tool includes a `.script` entry; callers using
    /// the standard OTP toolchain should expect this to always be `None`.
    pub script_bytes: Option<&'a [u8]>,
    /// Raw bytes of the compiled boot file (`.boot`), if present.
    pub boot_bytes: Option<&'a [u8]>,
    /// Raw bytes of `sys.config`, if present.
    pub sys_config_bytes: Option<&'a [u8]>,
    /// Raw bytes of `vm.args`, if present.
    pub vm_args_bytes: Option<&'a [u8]>,
    /// Path -> bytes for tarball entries that did not match any known role.
    ///
    /// Includes Mix-specific files (`releases/COOKIE`, `releases/start_erl.data`),
    /// any `erts-<Vsn>/` contents, and anything else at the tarball root or
    /// nested under a path that does not match the OTP layout.
    pub extras: BTreeMap<String, &'a [u8]>,
}

// ---------------------------------------------------------------------------
// Per-application directory
// ---------------------------------------------------------------------------

/// The contents of a single `lib/<App>-<Vsn>/` directory inside the tarball.
#[derive(Debug)]
pub struct ApplicationDir<'a> {
    /// The application name atom (from the directory name, not the `.app` file).
    pub name: Atom,
    /// The application version string (from the directory name).
    pub vsn: String,
    /// The directory prefix inside the tarball (e.g. `"lib/kernel-10.5"`).
    pub path: String,
    /// Bytes of `<App>.app` if present (typically always present).
    pub app_file_bytes: Option<&'a [u8]>,
    /// Bytes of `<App>.appup` if present.
    pub appup_bytes: Option<&'a [u8]>,
    /// Module name -> compiled `.beam` bytes.
    ///
    /// Keys are the module name atoms derived from the filename stem (e.g.
    /// `lists`, `gen_server`). Consumers wanting to parse the bytes into a
    /// typed [`erly_beam_format::ParsedBeam`] call `ParsedBeam::from_bytes`
    /// on each value.
    pub beams: BTreeMap<Atom, &'a [u8]>,
    /// Path -> bytes for any `lib/<App>-<Vsn>/` entry that did not match
    /// `ebin/*.beam`, `ebin/<App>.app`, or `ebin/<App>.appup`.
    ///
    /// Includes `priv/`, `src/` (if shipped), custom files.
    pub extras: BTreeMap<String, &'a [u8]>,
}

// ---------------------------------------------------------------------------
// Parsed .rel specification
// ---------------------------------------------------------------------------

/// Warnings produced by [`crate::from_rel_term`] that mirror OTP's
/// `systools_make:mandatory_applications/4` return value.
///
/// Foundation crates return data, not logs.  Callers decide how to surface
/// these to users.  A relup-context consumer (one building a hot-code upgrade
/// with `systools:make_relup/3,4`) should treat [`RelWarning::MissingSasl`]
/// as a fatal error: `systools_relup` promotes the `missing_sasl` warning to
/// a hard error when the old or new release lacks `sasl`.  See
/// `lib/sasl/src/systools_make.erl`, `mandatory_applications/4`, line 551-552.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelWarning {
    /// The application list does not include `sasl`.
    ///
    /// OTP's `systools_make:mandatory_applications/4` returns
    /// `{ok, [{warning, missing_sasl}]}` in this case.  Hot-code upgrade
    /// generation via `systools:make_relup` treats this as a hard error;
    /// plain release assembly (`systools:make_tar`) proceeds with the
    /// warning.
    MissingSasl,
}

/// The typed contents of a `.rel` release resource file.
///
/// A `.rel` file contains exactly one Erlang term:
/// `{release, {Name, Vsn}, {erts, EVsn}, [Application]}`.
///
/// OTP requires that the application list contains `kernel` and `stdlib`
/// both with start type `permanent`.  `from_rel_term` enforces this and
/// returns [`ReleaseError::RelMissingCoreApp`](crate::ReleaseError::RelMissingCoreApp) if either is absent or
/// [`ReleaseError::RelMandatoryAppType`](crate::ReleaseError::RelMandatoryAppType) if either has a non-permanent type.
///
/// Structural warnings (e.g. missing `sasl`) are collected in `warnings`
/// rather than surfaced as errors so that callers can decide severity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelSpec {
    /// The release name (OTP `string()`).
    pub name: String,
    /// The release version (OTP `string()`).
    pub vsn: String,
    /// The ERTS version the release targets (OTP `string()`).
    pub erts_vsn: String,
    /// Applications listed in the `.rel`, in source order.
    pub applications: Vec<RelApplication>,
    /// Non-fatal structural warnings.  Empty when the `.rel` is fully valid
    /// for both release assembly and relup generation.  Check for
    /// [`RelWarning::MissingSasl`] before attempting hot-code upgrade
    /// workflows.
    pub warnings: Vec<RelWarning>,
}

/// One application entry within a `.rel` application list.
///
/// The `.rel` grammar supports four wire forms:
/// - `{App, Vsn}` -- two-element tuple; type defaults to `Permanent`, included_apps to `[]`.
/// - `{App, Vsn, Type}` -- three-element tuple with explicit start type.
/// - `{App, Vsn, IncApps}` -- three-element tuple with included_apps list (no explicit type).
/// - `{App, Vsn, Type, IncApps}` -- four-element tuple with both.
///
/// `from_rel_term` normalises all four forms into this struct.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelApplication {
    /// The application name atom.
    pub name: Atom,
    /// The application version string.
    pub vsn: String,
    /// The start type (defaults to `Permanent` per OTP spec when not specified).
    pub start_type: ApplicationStartType,
    /// Applications included by this one (empty when the `.rel` did not specify;
    /// the `.app` file-derived value is available via `ApplicationDir::app_file_bytes`).
    pub included_apps: Vec<Atom>,
}
