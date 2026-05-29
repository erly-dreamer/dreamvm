//! `tracing-subscriber` initialisation.
//!
//! The VM/CLI calls [`init`] once at startup to install a global `tracing`
//! subscriber. It is idempotent and library-friendly: if a global subscriber
//! is already set (e.g. the operator installed their own, or `init` was already
//! called), it is a no-op and returns `false` rather than panicking.
//!
//! The env filter honours `DREAM_LOG` first, then `RUST_LOG`, then falls back
//! to the supplied default directive. `DREAM_LOG` is the DREAM-specific knob so
//! an operator can tune VM log verbosity without disturbing an embedding
//! application's `RUST_LOG`.

use tracing_subscriber::EnvFilter;
use tracing_subscriber::prelude::*;

/// Output format for the default subscriber.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Format {
    /// Human-readable text (the default).
    #[default]
    Text,
    /// One JSON object per event (for log shippers).
    Json,
}

/// Initialise the global `tracing` subscriber.
///
/// - `format` selects text or JSON output.
/// - `default_directive` is the env-filter directive used when neither
///   `DREAM_LOG` nor `RUST_LOG` is set (e.g. `"info"`).
///
/// Returns `true` if this call installed the subscriber, `false` if a global
/// subscriber was already set (idempotent no-op). Never panics on the
/// already-set case, so embedders that install their own subscriber are
/// unaffected.
pub fn init(format: Format, default_directive: &str) -> bool {
    let filter = build_filter(default_directive);
    let registry = tracing_subscriber::registry().with(filter);

    let result = match format {
        Format::Text => registry.with(tracing_subscriber::fmt::layer()).try_init(),
        Format::Json => registry
            .with(tracing_subscriber::fmt::layer().json())
            .try_init(),
    };
    result.is_ok()
}

/// Build the env filter: `DREAM_LOG` > `RUST_LOG` > `default_directive`.
fn build_filter(default_directive: &str) -> EnvFilter {
    if let Ok(dream_log) = std::env::var("DREAM_LOG")
        && let Ok(f) = EnvFilter::try_new(&dream_log)
    {
        return f;
    }
    EnvFilter::try_from_default_env()
        .or_else(|_| EnvFilter::try_new(default_directive))
        .unwrap_or_else(|_| EnvFilter::new("info"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_init_is_a_no_op() {
        // The first init in the whole test process wins; whichever test runs
        // first installs the subscriber. A subsequent init must report false
        // and not panic. We call twice here to guarantee at least one
        // already-set observation regardless of test ordering.
        let _ = init(Format::Text, "info");
        assert!(
            !init(Format::Text, "info"),
            "a second init must be a no-op once a global subscriber is set"
        );
    }

    #[test]
    fn build_filter_falls_back_to_default_when_env_unset() {
        // With no DREAM_LOG / RUST_LOG, the default directive applies. We can
        // only assert it constructs without panicking; EnvFilter has no public
        // accessor for the parsed directives.
        let _ = build_filter("warn");
    }
}
