use std::error::Error;

/// A runtime failure while reading OTP application configuration.
///
/// This error keeps the underlying runtime cause available through
/// [`Error::source`] without making the application-config API depend on the
/// interpreter's atom-table or ETS error types.
#[derive(Debug)]
pub struct AppEnvLookupError {
    source: Box<dyn Error + Send + Sync + 'static>,
}

impl AppEnvLookupError {
    /// Preserve a concrete runtime cause at the application-config boundary.
    pub fn new(source: impl Error + Send + Sync + 'static) -> Self {
        Self {
            source: Box::new(source),
        }
    }
}

impl std::fmt::Display for AppEnvLookupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.source.fmt(f)
    }
}

impl Error for AppEnvLookupError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.source.as_ref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_the_concrete_source() {
        let error = AppEnvLookupError::new(std::io::Error::other("ac_tab unavailable"));

        assert_eq!(error.to_string(), "ac_tab unavailable");
        assert!(
            error
                .source()
                .is_some_and(|source| source.is::<std::io::Error>())
        );
    }
}
