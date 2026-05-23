//! Input shape: HcrSafetyInput.

/// Whether the current operation is an upgrade or a downgrade, and which
/// base version is being transitioned from (upgrade) or to (downgrade).
///
/// This mirrors the distinction OTP's `systools_relup:get_script_from_appup`
/// makes at `lib/sasl/src/systools_relup.erl:475-503`: it selects either
/// `UpVsnRUs` or `DnVsnRUs` based on direction, then matches the base
/// version against the appup's `from_or_to` field via
/// `appup_search_for_version/2` at `:505-517`.
///
/// When the caller does not know the direction, leave `HcrSafetyInput::upgrade`
/// as `None`; the analyzer falls back to the conservative aggregate (see
/// that field's documentation for details).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpgradeDirection {
    /// Upgrading from `base_vsn` to the current version.
    Up {
        /// The version being upgraded from (the `UpFromVsn` key in the appup).
        base_vsn: rizer_appup::Version,
    },
    /// Downgrading to `base_vsn` from the current version.
    Down {
        /// The version being downgraded to (the `DownToVsn` key in the appup).
        base_vsn: rizer_appup::Version,
    },
}

/// One supervisor module's extracted child specs, paired with the
/// supervisor's module name (so a finding can name the supervisor).
///
/// The consumer extracts child specs from each supervisor module via
/// `rizer_childspec::extract_child_specs` and collects the results here.
pub struct SupervisorModuleSpecs {
    /// The supervisor module these specs were extracted from.
    pub supervisor: rizer_symbols::Atom,
    /// The child specs extracted from that supervisor's `init/1`.
    pub specs: rizer_childspec::SupervisorChildSpecs,
}

/// All inputs to the HCR safety analyzer.
///
/// The two required fields are `old_module` and `new_module`. Every other
/// field is optional; when absent the corresponding class of findings is
/// skipped and a single `CheckSkippedMissingInput` finding is emitted in
/// its place.
pub struct HcrSafetyInput<'a> {
    /// The pre-upgrade compiled BEAM.
    pub old_module: &'a rizer_beam_format::ParsedBeam<'a>,
    /// The post-upgrade compiled BEAM.
    pub new_module: &'a rizer_beam_format::ParsedBeam<'a>,
    /// The application upgrade plan, if available.
    pub appup: Option<&'a rizer_appup::Appup>,
    /// The compiled release upgrade script, if available.
    pub relup: Option<&'a rizer_relup::Relup>,
    /// The release tarball context, if available.
    pub release: Option<&'a rizer_release::Release<'a>>,
    /// A snapshot of a live cluster's code-server state, if available.
    pub code_server: Option<&'a rizer_code_server_model::Snapshot>,

    /// The upgrade direction and base version, if known.
    ///
    /// When `Some`, `pre_purge_for_module` walks only the matching direction's
    /// instruction sequences (OTP-faithful: `systools_relup.erl:475-503`
    /// picks `UpVsnRUs` for Up and `DnVsnRUs` for Dn, then matches the base
    /// version against the appup's `from_or_to` field).
    ///
    /// When `None`, the analyzer uses a conservative aggregate: it walks
    /// instructions in BOTH upgrade and downgrade sequences and returns the
    /// most pessimistic `PurgeKind` found (`BrutalPurge` > `SoftPurge`).
    /// This ensures existing callers without direction information still
    /// receive a safe (maximally-cautious) result.
    pub upgrade: Option<UpgradeDirection>,

    /// The parsed `.app` resource for the application that owns the module
    /// under upgrade, if available.
    ///
    /// When present the analyzer checks whether the module being upgraded is
    /// the application's `{mod, {Module, Args}}` callback module (the entry
    /// declared in the `mod` property of the `.app` file). If so, an
    /// [`crate::report::FindingKind::ApplicationCallbackModuleUpgraded`]
    /// finding is emitted.
    ///
    /// Library applications omit the `mod` property (`mod_callback` is
    /// `None` on the parsed `App`); in that case no finding is emitted
    /// even though the input was provided. When this field is `None` the
    /// check is skipped with a `CheckSkippedMissingInput` finding.
    pub app_resource: Option<&'a rizer_app_resource::App>,

    /// The project's supervisor child specs, extracted from each supervisor
    /// module's Core Erlang via `rizer_childspec::extract_child_specs`. When
    /// present, the analyzer checks whether the module under upgrade is named
    /// in any supervisor's child spec (as a child's start module, or in a
    /// child's `modules` list). When `None` the check is skipped with a
    /// `CheckSkippedMissingInput` finding.
    pub supervisor_child_specs: Option<&'a [SupervisorModuleSpecs]>,
}
