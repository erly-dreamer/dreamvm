//! Public types for the release walker.
//!
//! All types that carry a lifetime `'a` borrow from the decompressed tarball
//! bytes supplied to `crate::from_tarball_bytes`.  Callers must keep those
//! bytes alive for as long as they hold any [`Release`] or slice derived from
//! it.  No payload bytes are cloned; the trade-off is an explicit lifetime
//! rather than owned storage.

use std::collections::BTreeMap;

use crate::app_resource::App;
use crate::appup::ApplicationStartType;
use crate::boot_script::BootScript;
use crate::config::{SysConfig, VmArgs};
use crate::relup::Relup;
use erly_symbols::Atom;

use crate::error::ReleaseError;

// ---------------------------------------------------------------------------
// Top-level release value
// ---------------------------------------------------------------------------

/// A typed view over an OTP release tarball.
///
/// All `Option<&'a [u8]>` fields and `BTreeMap<_, &'a [u8]>` fields borrow
/// from the decompressed bytes passed to `crate::from_tarball_bytes`.
/// Those bytes must remain alive for as long as the `Release` (or any
/// slice derived from it) is held; no payload bytes are cloned.
///
/// The `Release` value is concerned with *shape*, not *consistency*. It does
/// not verify that every application in `.rel` has a matching `lib/` directory,
/// or that any two `.beam` files agree on module attributes. Consistency
/// analysis belongs to a higher-layer validator.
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

impl Release<'_> {
    /// Parse the `relup` upgrade script into a typed [`Relup`], if present.
    ///
    /// Returns `None` when the release has no `relup` entry.  When present,
    /// the raw [`Self::relup_bytes`] are parsed via
    /// [`crate::relup::from_source_bytes`] -- OTP writes `relup` as
    /// period-terminated Erlang source text (`systools_relup:write_relup_file/2`
    /// emits it with `io:format(Fd, "%% ~s~n~tp.~n", ...)`), not ETF.  Parse
    /// failures surface as [`ReleaseError::Relup`] carrying the typed
    /// `erly_release::relup` error.
    ///
    /// The parse runs on each call; callers that need the value repeatedly
    /// should cache the result themselves.
    pub fn relup(&self) -> Option<Result<Relup, ReleaseError>> {
        self.relup_bytes.map(|bytes| {
            crate::relup::from_source_bytes(bytes).map_err(|source| ReleaseError::Relup { source })
        })
    }

    /// Parse the compiled boot file (`.boot`) into a typed [`BootScript`], if
    /// present.
    ///
    /// Returns `None` when the release has no `.boot` entry.  When present, the
    /// raw [`Self::boot_bytes`] are parsed via [`crate::boot_script::parse_bytes`]
    /// -- OTP writes `.boot` files as ETF (`systools_make.erl` calls
    /// `file:write_file(BootFile, term_to_binary(Script))`).  Parse failures
    /// surface as [`ReleaseError::BootScript`] carrying the typed
    /// `boot_script` error.
    ///
    /// The parse runs on each call; callers that need the value repeatedly
    /// should cache the result themselves.
    pub fn boot(&self) -> Option<Result<BootScript, ReleaseError>> {
        self.boot_bytes.map(|bytes| {
            crate::boot_script::parse_bytes(bytes)
                .map_err(|source| ReleaseError::BootScript { source })
        })
    }

    /// Parse the boot-script source file (`.script`) into a typed
    /// [`BootScript`], if present.
    ///
    /// Returns `None` when the release has no `.script` entry.  `.script` is
    /// the rendered source-text twin of `.boot`: the same
    /// `{script, {Name, Vsn}, Instructions}` term written as period-terminated
    /// Erlang source (`systools_make.erl` writes both forms).  The raw
    /// [`Self::script_bytes`] are parsed by composing
    /// [`erly_etf::consult::parse_term`] (source text -> `Term`) with
    /// [`crate::boot_script::from_term`].  Parse failures surface as
    /// [`ReleaseError::BootScript`] carrying the typed `boot_script` error;
    /// source-text lexing failures surface as [`ReleaseError::SourceParse`].
    ///
    /// `systools:make_tar` does NOT ship `.script` files -- only the binary
    /// `start.boot` -- so this is `None` for standard OTP tarballs and only
    /// populated when a non-OTP tool includes a `.script` entry.
    ///
    /// The parse runs on each call; callers that need the value repeatedly
    /// should cache the result themselves.
    pub fn script(&self) -> Option<Result<BootScript, ReleaseError>> {
        self.script_bytes.map(|bytes| {
            let term = erly_etf::consult::parse_term(bytes)
                .map_err(|source| ReleaseError::SourceParse { source })?;
            crate::boot_script::from_term(term)
                .map_err(|source| ReleaseError::BootScript { source })
        })
    }

    /// Parse the runtime configuration (`sys.config`) into a typed
    /// [`SysConfig`], if present.
    ///
    /// Returns `None` when the release has no `sys.config` (or `sys.config.src`)
    /// entry.  When present, the raw [`Self::sys_config_bytes`] are parsed via
    /// [`crate::config::parse_sys_config`] -- `sys.config` is a single
    /// period-terminated Erlang term (`[{App, [{Key, Val}, ...]}, ...]`) read by
    /// OTP's `application_controller:scan_file/1`.  Parse failures surface as
    /// [`ReleaseError::SysConfig`] carrying the typed `erly_release::config` error.
    ///
    /// The walker maps both `sys.config` and `sys.config.src` to
    /// [`Self::sys_config_bytes`] and parses `.src` bytes as-is: a placeholder
    /// inside a quoted string such as `"${VAR}"` survives as literal text, and
    /// a template that is not valid Erlang source surfaces as a parse error.
    ///
    /// The parse runs on each call; callers that need the value repeatedly
    /// should cache the result themselves.
    pub fn sys_config(&self) -> Option<Result<SysConfig, ReleaseError>> {
        self.sys_config_bytes.map(|bytes| {
            crate::config::parse_sys_config(bytes)
                .map_err(|source| ReleaseError::SysConfig { source })
        })
    }

    /// Parse the VM startup flags (`vm.args`) into a typed [`VmArgs`], if
    /// present.
    ///
    /// Returns `None` when the release has no `vm.args` entry.  When present,
    /// the raw [`Self::vm_args_bytes`] are parsed via
    /// [`crate::config::parse_vm_args`] -- `vm.args` is a line-oriented flag file
    /// tokenised the way `erts/etc/common/erlexec.c` reads an `-args_file`.
    /// Parse failures surface as [`ReleaseError::VmArgs`] carrying the typed
    /// `erly_release::config` error.
    ///
    /// The parse runs on each call; callers that need the value repeatedly
    /// should cache the result themselves.
    pub fn vm_args(&self) -> Option<Result<VmArgs, ReleaseError>> {
        self.vm_args_bytes.map(|bytes| {
            crate::config::parse_vm_args(bytes).map_err(|source| ReleaseError::VmArgs { source })
        })
    }
}

// ---------------------------------------------------------------------------
// Per-application directory
// ---------------------------------------------------------------------------

/// The contents of a single `lib/<App>-<Vsn>/` directory inside the tarball.
#[derive(Debug)]
pub struct ApplicationDir<'a> {
    /// The application name atom, using the `.rel` identity when available.
    pub name: Atom,
    /// The full version string from the directory's application identity.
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
    /// `lists`, `gen_server`). Callers wanting to parse the bytes into a
    /// typed [`erly_beam::ParsedBeam`] call `ParsedBeam::parse`
    /// on each value.
    pub beams: BTreeMap<Atom, &'a [u8]>,
    /// Path -> bytes for any `lib/<App>-<Vsn>/` entry that did not match
    /// `ebin/*.beam`, `ebin/<App>.app`, or `ebin/<App>.appup`.
    ///
    /// Includes `priv/`, `src/` (if shipped), custom files.
    pub extras: BTreeMap<String, &'a [u8]>,
}

impl ApplicationDir<'_> {
    /// Parse the `<App>.app` resource file into a typed [`App`], if present.
    ///
    /// Returns `None` when the directory has no `<App>.app` entry (rare; OTP
    /// ships one per application).  When present, the raw
    /// [`Self::app_file_bytes`] are parsed via
    /// [`crate::app_resource::from_source_bytes`] -- `.app` files are
    /// `file:consult/1` source text (`{application, Name, Properties}`).  Parse
    /// failures surface as [`ReleaseError::AppResource`].
    ///
    /// The parse runs on each call; callers that need the value repeatedly
    /// should cache the result themselves.
    pub fn app(&self) -> Option<Result<App, ReleaseError>> {
        self.app_file_bytes.map(|bytes| {
            crate::app_resource::from_source_bytes(bytes)
                .map_err(|source| ReleaseError::AppResource { source })
        })
    }
}

// ---------------------------------------------------------------------------
// Parsed .rel specification
// ---------------------------------------------------------------------------

/// Warnings produced by [`crate::from_rel_term`] that mirror OTP's
/// `systools_make:mandatory_applications/4` return value.
///
/// Warnings are returned as data, not logged.  Callers decide how to surface
/// these to users.  A relup-context caller (one building a hot-code upgrade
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
/// - `{App, Vsn}` -- two-element tuple; type defaults to `Permanent`, no
///   included_apps list.
/// - `{App, Vsn, Type}` -- three-element tuple with explicit start type.
/// - `{App, Vsn, IncApps}` -- three-element tuple with included_apps list (no explicit type).
/// - `{App, Vsn, Type, IncApps}` -- four-element tuple with both.
///
/// `from_rel_term` maps all four forms into this struct, preserving
/// whether the entry carried an included_apps list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelApplication {
    /// The application name atom.
    pub name: Atom,
    /// The application version string.
    pub vsn: String,
    /// The start type (defaults to `Permanent` per OTP spec when not specified).
    pub start_type: ApplicationStartType,
    /// The applications included by this one, when the `.rel` entry
    /// carries an inclusion list.
    ///
    /// `None` means the entry did not specify included applications
    /// (`{App, Vsn}` or `{App, Vsn, Type}`), so the `included_applications`
    /// of the application's `.app` file apply (as `systools_make`
    /// `override_include/3` reads them; the `.app` bytes are available via
    /// `ApplicationDir::app_file_bytes`). `Some(list)` is the explicit
    /// override, which may be empty: `{App, Vsn, []}` overrides to no
    /// included applications at all, while `{App, Vsn}` defers to the
    /// `.app` file.
    pub included_apps: Option<Vec<Atom>>,
}
