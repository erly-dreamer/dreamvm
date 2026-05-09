//! Stable machine-routable diagnostic identifier.

/// Stable machine-routable identifier for a diagnostic.
///
/// Two-part: [`namespace`](Self::namespace) identifies the producing
/// analyzer (e.g. `"hcr-safety"`, `"callgraph"`); [`slug`](Self::slug) is
/// the analyzer-internal kind (e.g. `"export-removed"`). Rendered as
/// `"namespace/slug"` via [`Display`](std::fmt::Display).
///
/// Both fields are `&'static str` so codes are allocation-free at
/// construction. The string forms are part of the public contract: tools
/// suppress, route, or filter diagnostics by code, and renaming a code is
/// a breaking change for those tools (post-1.0; pre-1.0 we are free per
/// ADR 0007).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DiagnosticCode {
    /// Producing-analyzer namespace, e.g. `"hcr-safety"`.
    pub namespace: &'static str,
    /// Analyzer-internal slug, e.g. `"export-removed"`.
    pub slug: &'static str,
}

impl DiagnosticCode {
    /// Construct a diagnostic code. Both halves are `&'static str` so this
    /// is a `const fn` and codes can be declared as module-level constants.
    pub const fn new(namespace: &'static str, slug: &'static str) -> Self {
        Self { namespace, slug }
    }
}

impl std::fmt::Display for DiagnosticCode {
    /// Renders as `"namespace/slug"`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.namespace, self.slug)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: DiagnosticCode = DiagnosticCode::new("hcr-safety", "export-removed");

    #[test]
    fn display_format_is_namespace_slash_slug() {
        assert_eq!(format!("{SAMPLE}"), "hcr-safety/export-removed");
    }

    #[test]
    fn equality_is_field_wise() {
        assert_eq!(SAMPLE, DiagnosticCode::new("hcr-safety", "export-removed"));
        assert_ne!(SAMPLE, DiagnosticCode::new("hcr-safety", "export-added"));
        assert_ne!(SAMPLE, DiagnosticCode::new("callgraph", "export-removed"));
    }

    #[test]
    fn copy_and_hash_round_trip() {
        let copied = SAMPLE;
        assert_eq!(SAMPLE, copied);

        use std::collections::HashSet;
        let set: HashSet<DiagnosticCode> = [SAMPLE, copied].into_iter().collect();
        assert_eq!(set.len(), 1);
    }
}
