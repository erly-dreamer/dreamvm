//! Input shape: HcrSafetyInput.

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
}
