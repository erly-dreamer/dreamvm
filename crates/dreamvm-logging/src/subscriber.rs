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
//!
//! `DREAM_LOG_FILE=<path>` routes the fmt layer to a file instead of the
//! default stderr (the file target also disables ANSI escapes). The file is
//! opened append-or-create -- the same stance as OTP's `logger_std_h` file
//! handler (default modes `[raw,append,delayed_write]`, see OTP
//! `lib/kernel/src/logger_std_h.erl`) -- so a VM restart never destroys the
//! previous run's log. An unwritable path degrades gracefully: warn on stderr
//! and fall back to stderr, because a bad operator-supplied path must not
//! crash or mute the VM. Unset (or empty), output goes to STDERR -- never the
//! program's stdout, which is its output contract (an `escript`/`-eval` result,
//! a compat-tool's emitted bytes). This mirrors OTP, which writes progress +
//! error logs to stderr / `standard_error`, never the program's stdout.

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::writer::BoxMakeWriter;
use tracing_subscriber::prelude::*;

use crate::rolling::RollingFile;

/// Output format for the default subscriber.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Format {
    /// Human-readable text (the default).
    #[default]
    Text,
    /// One JSON object per event (for log shippers).
    Json,
}

/// Size-based rotation policy for a [`FileTarget`].
///
/// Knob names mirror OTP's `logger_std_h` wrap-log mode. Both fields must be
/// `> 0` to mean anything; the resolver in `dreamvm-config` only constructs
/// this when both knobs are present and positive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rotation {
    /// Roll the active file once it reaches this many bytes.
    pub max_no_bytes: u64,
    /// Keep at most this many files total (active + archives).
    pub max_no_files: u32,
}

/// A resolved file target for the tracing fmt layer.
///
/// Built by `dreamvm-cli` from the resolved `VmConfig` (the env >
/// `dream.toml` > default fold lives in `dreamvm-config`). `rotation = None`
/// is an unbounded single append file (the historical behaviour);
/// `Some(_)` arms size-based rolling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileTarget {
    /// The active log file path (append-or-create).
    pub path: PathBuf,
    /// Optional size-based rotation. `None` = unbounded single file.
    pub rotation: Option<Rotation>,
}

/// Initialise the global `tracing` subscriber with no explicit file target.
///
/// Convenience wrapper over [`init_with_target`] that resolves the file target
/// from `DREAM_LOG_FILE` alone (no `dream.toml` rung). Callers that have a
/// resolved `VmConfig` should use [`init_with_target`] so the `[logging] file`
/// rung is honoured.
pub fn init(format: Format, default_directive: &str) -> bool {
    init_with_target(format, default_directive, None)
}

/// Initialise the global `tracing` subscriber.
///
/// - `format` selects text or JSON output.
/// - `default_directive` is the env-filter directive used when neither
///   `DREAM_LOG` nor `RUST_LOG` is set (e.g. `"info"`).
/// - `file` is the resolved file target (built by the CLI from `VmConfig`,
///   which folds `DREAM_LOG_FILE` > `dream.toml [logging] file` > stderr).
///   `None` falls back to reading `DREAM_LOG_FILE` directly so callers without
///   a resolved config (and the legacy env-only path) still route to a file.
///   An unwritable path warns and falls back to stderr (degrade, never crash).
///   When the target carries a rotation policy, the file is size-rolled.
///
/// Returns `true` if this call installed the subscriber, `false` if a global
/// subscriber was already set (idempotent no-op). Never panics on the
/// already-set case, so embedders that install their own subscriber are
/// unaffected.
pub fn init_with_target(format: Format, default_directive: &str, file: Option<FileTarget>) -> bool {
    let filter = build_filter(default_directive);
    let registry = tracing_subscriber::registry().with(filter);

    let target = file.or_else(file_target_from_env);
    // ANSI escapes are for terminals; a file target gets plain text. The
    // stdout path keeps the fmt layer's default (ANSI on), unchanged.
    let ansi = target.is_none();
    let writer = match target {
        Some(t) => open_writer(&t),
        // Default to STDERR, not stdout: stdout is the running program's output
        // contract (an `escript`/`-eval` result, a compat-tool's emitted bytes),
        // and VM/error logs must never pollute it. This mirrors OTP, which sends
        // its progress + error logs to stderr (the tty / `standard_error`), never
        // the program's stdout. `DREAM_LOG_FILE` / `[logging] file` still redirect
        // to a file; only the no-file default moved off stdout.
        None => BoxMakeWriter::new(std::io::stderr),
    };

    let result = match format {
        Format::Text => registry
            .with(
                tracing_subscriber::fmt::layer()
                    .with_ansi(ansi)
                    .with_writer(writer),
            )
            .try_init(),
        Format::Json => registry
            .with(tracing_subscriber::fmt::layer().json().with_writer(writer))
            .try_init(),
    };
    result.is_ok()
}

/// Open the resolved [`FileTarget`] into a boxed `MakeWriter`.
///
/// With a rotation policy, a [`RollingFile`] size-rolls the target; without
/// one, a plain append `Arc<File>` (the historical unbounded behaviour). An
/// unwritable path degrades to stderr with a warning -- a bad operator path
/// must not crash or mute the VM.
fn open_writer(target: &FileTarget) -> BoxMakeWriter {
    match target.rotation {
        Some(Rotation {
            max_no_bytes,
            max_no_files,
        }) => match RollingFile::new(&target.path, max_no_bytes, max_no_files) {
            Ok(roller) => BoxMakeWriter::new(roller),
            Err(e) => {
                eprintln!(
                    "dreamvm: log file {} is not writable ({e}); logging to stderr instead",
                    target.path.display()
                );
                BoxMakeWriter::new(std::io::stderr)
            }
        },
        None => match open_log_file(&target.path) {
            Some(f) => BoxMakeWriter::new(f),
            None => BoxMakeWriter::new(std::io::stderr),
        },
    }
}

/// Resolve `DREAM_LOG_FILE` into an unrotated file target, if configured.
///
/// Unset or empty: `None` (stderr default). The env rung never carries rotation
/// (rotation is a `dream.toml`-only deployment knob), so the legacy
/// `DREAM_LOG_FILE` quick-knob stays an unbounded single file -- unchanged.
fn file_target_from_env() -> Option<FileTarget> {
    let path = std::env::var_os("DREAM_LOG_FILE")?;
    if path.is_empty() {
        return None;
    }
    Some(FileTarget {
        path: PathBuf::from(path),
        rotation: None,
    })
}

/// Open `path` append-or-create for the fmt layer.
///
/// Append (not truncate) matches OTP's `logger_std_h` default file modes
/// (`[raw,append,delayed_write]`): a restart extends the log rather than
/// erasing the previous run. `Arc<File>` implements `MakeWriter`; each event
/// is written straight through (no userspace buffer to lose on a crash).
fn open_log_file(path: &Path) -> Option<Arc<File>> {
    match OpenOptions::new().create(true).append(true).open(path) {
        Ok(f) => Some(Arc::new(f)),
        Err(e) => {
            // The subscriber is not installed yet, so eprintln! is the only
            // channel that reliably reaches the operator here.
            eprintln!(
                "dreamvm: DREAM_LOG_FILE={} is not writable ({e}); logging to stderr instead",
                path.display()
            );
            None
        }
    }
}

/// Build the env filter: `DREAM_LOG` > `RUST_LOG` > `default_directive`.
fn build_filter(default_directive: &str) -> EnvFilter {
    if let Ok(dream_log) = std::env::var("DREAM_LOG")
        && let Ok(f) = EnvFilter::try_new(&dream_log)
    {
        return f;
    }
    let directive = otp_level_directive(default_directive).unwrap_or(default_directive);
    let directive = default_filter_directive(directive);
    EnvFilter::try_from_default_env()
        .or_else(|_| EnvFilter::try_new(&directive))
        .unwrap_or_else(|_| EnvFilter::new("info"))
}

/// Add default target filters for noisy third-party internals.
///
/// The default VM level is an OTP level such as `notice`, which maps to tracing
/// `info`. That is correct for DREAM and OTP logger events, but Cranelift's JIT
/// backend logs the full CLIF body at INFO for every compiled function. That
/// is diagnostic compiler chatter, not an operator notice, and it pollutes
/// `dream run` stderr and cold-run timing. Keep the default quiet while leaving
/// `DREAM_LOG` / `RUST_LOG` explicit overrides untouched.
fn default_filter_directive(directive: &str) -> String {
    let lower = directive.to_ascii_lowercase();
    if lower == "off" || lower.contains("cranelift_jit::backend") {
        return directive.to_owned();
    }
    let global = lower.split(',').next().unwrap_or("").trim();
    if !matches!(global, "info" | "debug" | "trace") {
        return directive.to_owned();
    }
    format!("{directive},cranelift_jit::backend=warn")
}

/// Map an OTP logger level name to the tracing level directive it means.
///
/// The default directive comes from `VmConfig::logging.level`, which speaks
/// OTP level names (`"notice"` by default). `EnvFilter` parses a bare
/// unknown word as a TARGET directive -- `"notice"` became "events under a
/// target literally named `notice`, at TRACE", which matches nothing real,
/// so the default boot dropped every tracing event including `warn!` /
/// `error!`. The mapping mirrors the OTP-logger bridge in `backend.rs`
/// (emergency/alert/critical -> error, notice -> info). `None` passes a
/// genuine tracing directive (e.g. `"dreamvm_interp=trace"`, `"warn"`)
/// through untouched.
fn otp_level_directive(level: &str) -> Option<&'static str> {
    Some(match level.to_ascii_lowercase().as_str() {
        "emergency" | "alert" | "critical" => "error",
        "warning" => "warn",
        "notice" => "info",
        "all" => "trace",
        "none" => "off",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// This is the ONLY test in the crate that installs a process-global
    /// `tracing` subscriber (`init` -> `try_init` ->
    /// `set_global_default`). That registration is sticky and process-wide --
    /// once it lands, tracing's global callsite-interest cache shadows the
    /// scoped `with_default` subscriber that
    /// `backend::tests::bridge_maps_levels_and_preserves_otp_level_field`
    /// relies on, so the two cannot share a test process (a mutex cannot undo a
    /// global registration). cargo-nextest runs each test in its OWN process,
    /// so the global-subscriber contamination vanishes automatically: this test
    /// no longer needs to be `#[ignore]`d. Running it in its own process is
    /// also the only honest way to assert "the FIRST init wins".
    #[test]
    fn second_init_is_a_no_op() {
        // The first init in this process installs the subscriber; a subsequent
        // init must report false and not panic. We call twice here to guarantee
        // at least one already-set observation even if some other test in a
        // future shared process installed it first.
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

    #[test]
    fn default_filter_suppresses_cranelift_backend_info() {
        assert_eq!(
            default_filter_directive("info"),
            "info,cranelift_jit::backend=warn"
        );
        assert_eq!(
            default_filter_directive("info,cranelift_jit::backend=trace"),
            "info,cranelift_jit::backend=trace"
        );
        assert_eq!(default_filter_directive("warn"), "warn");
        assert_eq!(default_filter_directive("error"), "error");
        assert_eq!(default_filter_directive("off"), "off");
    }

    /// The config default level is the OTP name "notice". EnvFilter parses a
    /// bare "notice" as a TARGET directive (events under a target literally
    /// named `notice`, at TRACE) -- which matches nothing real, so the
    /// default boot dropped EVERY tracing event including warn!/error!.
    /// OTP level names must map to tracing level directives first
    /// (notice -> info, the same mapping the OTP-logger bridge uses).
    #[test]
    fn build_filter_maps_otp_level_names_to_tracing_levels() {
        use tracing_subscriber::Layer;
        use tracing_subscriber::filter::LevelFilter;
        use tracing_subscriber::layer::SubscriberExt;

        // max_level_hint exposes the parsed shape: a target-directive parse
        // of "notice" hints TRACE; the correct level mapping hints INFO.
        let registry = tracing_subscriber::registry();
        let filter = build_filter("notice");
        let layered = tracing_subscriber::fmt::layer().with_filter(filter);
        let _ = registry.with(layered); // type-check only
        assert_eq!(
            build_filter("notice").max_level_hint(),
            Some(LevelFilter::INFO),
            "OTP 'notice' must become a tracing level directive (info), \
             not a target filter"
        );
        assert_eq!(
            build_filter("warning").max_level_hint(),
            Some(LevelFilter::WARN)
        );
        assert_eq!(
            build_filter("critical").max_level_hint(),
            Some(LevelFilter::ERROR)
        );
        // Real tracing directives pass through untouched.
        assert_eq!(
            build_filter("dreamvm_interp=trace").max_level_hint(),
            Some(LevelFilter::TRACE)
        );
    }

    // `open_log_file` is tested directly with explicit paths (the crate's
    // pattern for env-sensitive code: factor the env read out so the logic
    // is testable without mutating process-global env). The DREAM_LOG_FILE
    // env plumbing itself is covered end-to-end by
    // `tests/log_file_target.rs`, which re-execs the test binary with the
    // env set on the child `Command`.

    #[test]
    fn open_log_file_creates_a_missing_file() {
        let path = std::env::temp_dir().join(format!(
            "dream-subscriber-create-{}.log",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);

        let opened = open_log_file(&path);
        assert!(opened.is_some(), "a creatable path must open");
        assert!(path.exists(), "the log file must be created");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn open_log_file_appends_to_an_existing_file() {
        use std::io::Write;

        let path = std::env::temp_dir().join(format!(
            "dream-subscriber-append-{}.log",
            std::process::id()
        ));
        std::fs::write(&path, "previous run\n").expect("seed file");

        let file = open_log_file(&path).expect("existing file must open");
        writeln!(&*file, "this run").expect("write through the target");

        let contents = std::fs::read_to_string(&path).expect("read back");
        let _ = std::fs::remove_file(&path);
        assert_eq!(
            contents, "previous run\nthis run\n",
            "open must append, not truncate"
        );
    }

    #[test]
    fn open_log_file_degrades_to_none_on_an_unwritable_path() {
        let path = std::env::temp_dir()
            .join(format!("dream-subscriber-no-dir-{}", std::process::id()))
            .join("vm.log");
        assert!(
            open_log_file(&path).is_none(),
            "an unwritable path must degrade to None (stdout fallback), not error"
        );
        assert!(!path.exists());
    }
}
