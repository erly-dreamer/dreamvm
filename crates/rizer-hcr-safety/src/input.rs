//! Input shape: HcrSafetyInput.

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
