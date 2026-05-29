//! `dream.toml` -> [`VmConfig`] and the precedence resolver.
//!
//! `dream.toml` is DREAM's ergonomic single-file front door for the VM's own
//! knobs (node name, cookie, code paths, logging, scheduler/dist settings).
//! C BEAM has no equivalent single file -- it spreads the same knobs across
//! `vm.args` + `sys.config` + `-args_file`. `dream.toml` configures *the VM*;
//! `sys.config` (see [`crate::seed`]) configures *the applications running on
//! the VM*. Conflating them is a known footgun and is kept separate here.
//!
//! ## Precedence
//!
//! Highest wins: **CLI flags > environment variables > `dream.toml` >
//! built-in defaults.** There is exactly one documented merge order and each
//! field resolves independently (a node name from a CLI flag does not force
//! the cookie to also come from the CLI). [`resolve`] implements this as a
//! per-field first-`Some` fold over `[cli, env, file]`, falling back to the
//! built-in default.

use std::path::PathBuf;

use serde::Deserialize;

/// The fully-resolved VM configuration: every field concrete, defaults filled.
///
/// This is the post-precedence view the rest of the VM consumes. Use
/// [`resolve`] to build it from the layered sources; [`VmConfig::default`]
/// gives the built-in defaults alone (each field's own `Default`, which for
/// the logging/crashdump knobs carries OTP-faithful values, not blank ones).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VmConfig {
    /// The Erlang node name (`-name` / `-sname` in `vm.args`; `node` in
    /// `dream.toml`). `None` means a non-distributed node (`nonode@nohost`).
    pub node: Option<String>,
    /// The distribution cookie (`-setcookie`; `cookie` in `dream.toml`).
    /// `None` means use the `~/.erlang.cookie` default at dist start.
    pub cookie: Option<String>,
    /// File-level code-path directories (`[code] paths`). These feed the same
    /// `dreamvm-code-server` resolver D1 fills from `-pa`/`-pz`/`ERL_LIBS`;
    /// `dream.toml` sits at precedence rung 3 of ADR 0010's path order
    /// (below the flags + `ERL_LIBS`, above the `.boot` `{path,...}`).
    pub code_paths: Vec<PathBuf>,
    /// Logging configuration consumed by `dreamvm-logging::configure`.
    pub logging: LoggingConfig,
    /// Crashdump configuration.
    pub crashdump: CrashdumpConfig,
    /// Scheduler knobs.
    pub scheduler: SchedulerConfig,
    /// Distribution knobs.
    pub dist: DistConfig,
}

/// Logging knobs. Seeds `dreamvm-logging::configure(capacity, level)` at boot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoggingConfig {
    /// The primary log level (OTP `logger` primary level). Default `notice`,
    /// matching `logger_server.erl` and `dreamvm-logging`'s `Threshold`
    /// default.
    pub level: String,
    /// The ring-buffer capacity (recent-event history). Default mirrors
    /// `dreamvm-logging::ring::DEFAULT_CAPACITY` (1024).
    pub ring_capacity: usize,
}

/// Crashdump knobs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrashdumpConfig {
    /// Whether crashdumps are written on a fatal fault. Default `true`,
    /// matching `erl`'s behaviour when `ERL_CRASH_DUMP` is unset (it writes
    /// `erl_crash.dump` in the cwd).
    pub enabled: bool,
    /// The crashdump output path. `None` -> `erl_crash.dump` in the cwd, the
    /// `erl` default.
    pub path: Option<PathBuf>,
}

/// Scheduler knobs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SchedulerConfig {
    /// Number of scheduler threads. `None` (the default) -> one per logical
    /// CPU, the `erl +S` default behaviour.
    pub schedulers: Option<usize>,
}

/// Distribution knobs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DistConfig {
    /// The distribution listen-port range. `None` (the default) -> ephemeral
    /// (`inet_dist` chooses), the OTP default. A `(lo, hi)` pins
    /// `inet_dist_listen_min`/`max`.
    pub port_range: Option<(u16, u16)>,
}

impl Default for LoggingConfig {
    fn default() -> Self {
        // OTP's default primary level is `notice` (logger_server.erl:420);
        // the ring capacity mirrors dreamvm-logging::ring::DEFAULT_CAPACITY.
        LoggingConfig {
            level: "notice".to_string(),
            ring_capacity: 1024,
        }
    }
}

impl Default for CrashdumpConfig {
    fn default() -> Self {
        CrashdumpConfig {
            enabled: true,
            path: None,
        }
    }
}

// ---------------------------------------------------------------------------
// dream.toml (the file-level source, all fields optional)
// ---------------------------------------------------------------------------

/// The parsed `dream.toml` file. Every field is optional: an absent field
/// contributes nothing to the precedence fold (it does not override a
/// higher-precedence source, and it falls through to a lower one).
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct DreamToml {
    /// `node = "name@host"`.
    pub node: Option<String>,
    /// `cookie = "secret"`.
    pub cookie: Option<String>,
    /// `[code]` table.
    pub code: CodeTable,
    /// `[logging]` table.
    pub logging: LoggingTable,
    /// `[crashdump]` table.
    pub crashdump: CrashdumpTable,
    /// `[scheduler]` table.
    pub scheduler: SchedulerTable,
    /// `[dist]` table.
    pub dist: DistTable,
}

/// `[code]` table: `paths = ["a/ebin", "b/ebin"]`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct CodeTable {
    /// File-level code-path directories.
    pub paths: Vec<PathBuf>,
}

/// `[logging]` table.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct LoggingTable {
    /// `level = "info"`.
    pub level: Option<String>,
    /// `ring_capacity = 4096`.
    pub ring_capacity: Option<usize>,
}

/// `[crashdump]` table.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct CrashdumpTable {
    /// `enabled = false`.
    pub enabled: Option<bool>,
    /// `path = "/var/log/dream.dump"`.
    pub path: Option<PathBuf>,
}

/// `[scheduler]` table.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SchedulerTable {
    /// `schedulers = 8`.
    pub schedulers: Option<usize>,
}

/// `[dist]` table.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct DistTable {
    /// `port_min = 9100`.
    pub port_min: Option<u16>,
    /// `port_max = 9200`.
    pub port_max: Option<u16>,
}

/// Error parsing a `dream.toml`.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// The TOML did not parse, or carried an unknown key / wrong type.
    #[error("dream.toml parse error: {0}")]
    Toml(#[from] toml::de::Error),
    /// `[dist] port_min`/`port_max` were not a valid range
    /// (`min` present without `max` or vice-versa, or `min > max`).
    #[error("dream.toml [dist]: port_min/port_max must both be set with min <= max")]
    BadPortRange,
}

impl DreamToml {
    /// Parse a `dream.toml` from its file bytes.
    ///
    /// Sans-io: the caller reads the file; this validates the shape. Unknown
    /// keys are rejected (`deny_unknown_fields`) so a typo'd knob is a loud
    /// error rather than a silently-ignored setting.
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let parsed: DreamToml = toml::from_str(text)?;
        // Validate the port-range shape eagerly so a half-specified range is a
        // config error, not a surprise None at resolve time.
        match (parsed.dist.port_min, parsed.dist.port_max) {
            (None, None) => {}
            (Some(lo), Some(hi)) if lo <= hi => {}
            _ => return Err(ConfigError::BadPortRange),
        }
        Ok(parsed)
    }
}

// ---------------------------------------------------------------------------
// Environment-variable source (precedence rung 2)
// ---------------------------------------------------------------------------

/// Overrides drawn from process environment variables. Precedence rung 2
/// (above `dream.toml`, below CLI flags). Each field is `None` when its
/// variable is unset, so it does not override the file or the default.
///
/// The variable names mirror the OTP / `erl` conventions where one exists
/// (`RELX_REPLACE_OS_VARS`-style `DREAM_*` names otherwise).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnvOverrides {
    /// `DREAM_NODE` -> node name.
    pub node: Option<String>,
    /// `ERL_COOKIE` / `DREAM_COOKIE` -> cookie.
    pub cookie: Option<String>,
    /// `DREAM_LOG_LEVEL` -> primary log level.
    pub log_level: Option<String>,
}

impl EnvOverrides {
    /// Read the recognised environment variables from the process environment.
    pub fn from_env() -> Self {
        EnvOverrides {
            node: std::env::var("DREAM_NODE").ok().filter(|s| !s.is_empty()),
            cookie: std::env::var("DREAM_COOKIE")
                .or_else(|_| std::env::var("ERL_COOKIE"))
                .ok()
                .filter(|s| !s.is_empty()),
            log_level: std::env::var("DREAM_LOG_LEVEL")
                .ok()
                .filter(|s| !s.is_empty()),
        }
    }
}

// ---------------------------------------------------------------------------
// CLI source (precedence rung 1, highest)
// ---------------------------------------------------------------------------

/// Overrides drawn from CLI flags. Precedence rung 1 (highest). The CLI crate
/// (`dreamvm-cli`) owns the clap-flag definitions; this struct is the
/// flag-to-config seam so the CLI stays a thin shell and the precedence logic
/// lives in one place. Each field is `None` when the flag was not passed.
///
/// Code paths are split out: `-pa`/`-pz` feed `dreamvm-code-server` directly
/// (D1's resolver) and are NOT folded into [`VmConfig::code_paths`], which
/// carries only the `dream.toml [code] paths` file-level rung. See
/// [`crate::cli`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CliOverrides {
    /// `--name` / `--sname` -> node name.
    pub node: Option<String>,
    /// `--cookie` -> cookie.
    pub cookie: Option<String>,
    /// `--log-level` -> primary log level.
    pub log_level: Option<String>,
}

// ---------------------------------------------------------------------------
// Precedence resolution
// ---------------------------------------------------------------------------

/// The first `Some` across the precedence-ordered sources (highest first).
fn first_some<T: Clone>(sources: [&Option<T>; 3]) -> Option<T> {
    sources.into_iter().find_map(|s| s.clone())
}

/// Pick the first `Some` across the precedence-ordered sources, else `default`.
/// The order of `sources` is the precedence order (highest first).
fn pick<T: Clone>(sources: [&Option<T>; 3], default: T) -> T {
    first_some(sources).unwrap_or(default)
}

/// Resolve the layered sources into a concrete [`VmConfig`].
///
/// Precedence, highest first: `cli` > `env` > `file` > built-in defaults.
/// Each field is resolved independently via [`pick`]; there is no
/// "all-or-nothing" coupling between fields.
pub fn resolve(cli: &CliOverrides, env: &EnvOverrides, file: &DreamToml) -> VmConfig {
    let defaults = VmConfig::default();

    // node / cookie are themselves Option<String>: first-Some across the
    // precedence-ordered sources, else the default (None).
    let node = first_some([&cli.node, &env.node, &file.node]).or(defaults.node);
    let cookie = first_some([&cli.cookie, &env.cookie, &file.cookie]).or(defaults.cookie);

    // Code paths come only from dream.toml (the file-level rung of ADR 0010);
    // the CLI/env code-path rungs (-pa/-pz/ERL_LIBS) go straight to the
    // code-server resolver, not through VmConfig.
    let code_paths = file.code.paths.clone();

    // Logging: level folds CLI > env > file > default; ring capacity is
    // file-or-default (no CLI/env knob -- it is a deployment tuning value).
    let level = pick(
        [&cli.log_level, &env.log_level, &file.logging.level],
        defaults.logging.level,
    );
    let ring_capacity = file
        .logging
        .ring_capacity
        .unwrap_or(defaults.logging.ring_capacity);

    let crashdump = CrashdumpConfig {
        enabled: file.crashdump.enabled.unwrap_or(defaults.crashdump.enabled),
        path: file.crashdump.path.clone().or(defaults.crashdump.path),
    };

    let scheduler = SchedulerConfig {
        schedulers: file.scheduler.schedulers.or(defaults.scheduler.schedulers),
    };

    let dist = DistConfig {
        port_range: match (file.dist.port_min, file.dist.port_max) {
            (Some(lo), Some(hi)) => Some((lo, hi)),
            _ => defaults.dist.port_range,
        },
    };

    VmConfig {
        node,
        cookie,
        code_paths,
        logging: LoggingConfig {
            level,
            ring_capacity,
        },
        crashdump,
        scheduler,
        dist,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_otp_faithful() {
        let cfg = VmConfig::default();
        assert_eq!(cfg.node, None);
        assert_eq!(cfg.cookie, None);
        assert!(cfg.code_paths.is_empty());
        assert_eq!(cfg.logging.level, "notice");
        assert_eq!(cfg.logging.ring_capacity, 1024);
        assert!(cfg.crashdump.enabled);
        assert_eq!(cfg.crashdump.path, None);
        assert_eq!(cfg.scheduler.schedulers, None);
        assert_eq!(cfg.dist.port_range, None);
    }

    #[test]
    fn parses_a_full_dream_toml() {
        let toml = r#"
            node = "dream@host"
            cookie = "s3cret"

            [code]
            paths = ["lib/foo/ebin", "lib/bar/ebin"]

            [logging]
            level = "debug"
            ring_capacity = 4096

            [crashdump]
            enabled = false
            path = "/var/log/dream.dump"

            [scheduler]
            schedulers = 8

            [dist]
            port_min = 9100
            port_max = 9200
        "#;
        let parsed = DreamToml::parse(toml).expect("parses");
        assert_eq!(parsed.node.as_deref(), Some("dream@host"));
        assert_eq!(parsed.cookie.as_deref(), Some("s3cret"));
        assert_eq!(parsed.code.paths.len(), 2);
        assert_eq!(parsed.logging.level.as_deref(), Some("debug"));
        assert_eq!(parsed.logging.ring_capacity, Some(4096));
        assert_eq!(parsed.crashdump.enabled, Some(false));
        assert_eq!(parsed.scheduler.schedulers, Some(8));
        assert_eq!(parsed.dist.port_min, Some(9100));
        assert_eq!(parsed.dist.port_max, Some(9200));
    }

    #[test]
    fn empty_dream_toml_is_all_none() {
        let parsed = DreamToml::parse("").expect("empty parses");
        assert_eq!(parsed, DreamToml::default());
    }

    #[test]
    fn unknown_key_is_a_loud_error() {
        // A typo'd knob must be a parse error, not a silently-ignored setting.
        let err = DreamToml::parse("noad = \"oops\"\n").unwrap_err();
        assert!(matches!(err, ConfigError::Toml(_)));
    }

    #[test]
    fn half_specified_port_range_is_an_error() {
        let err = DreamToml::parse("[dist]\nport_min = 9100\n").unwrap_err();
        assert!(matches!(err, ConfigError::BadPortRange));
        let err = DreamToml::parse("[dist]\nport_max = 9200\n").unwrap_err();
        assert!(matches!(err, ConfigError::BadPortRange));
        let err = DreamToml::parse("[dist]\nport_min = 9200\nport_max = 9100\n").unwrap_err();
        assert!(matches!(err, ConfigError::BadPortRange));
    }

    // -- precedence: each field independent ----------------------------------

    fn file_with_node_and_cookie() -> DreamToml {
        DreamToml::parse("node = \"file@host\"\ncookie = \"file_cookie\"\n").unwrap()
    }

    #[test]
    fn defaults_win_when_nothing_set() {
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &DreamToml::default(),
        );
        assert_eq!(cfg, VmConfig::default());
    }

    #[test]
    fn file_overrides_default() {
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &file_with_node_and_cookie(),
        );
        assert_eq!(cfg.node.as_deref(), Some("file@host"));
        assert_eq!(cfg.cookie.as_deref(), Some("file_cookie"));
    }

    #[test]
    fn env_overrides_file() {
        let env = EnvOverrides {
            cookie: Some("env_cookie".into()),
            ..EnvOverrides::default()
        };
        let cfg = resolve(&CliOverrides::default(), &env, &file_with_node_and_cookie());
        // cookie comes from env; node still from file (independent fields).
        assert_eq!(cfg.cookie.as_deref(), Some("env_cookie"));
        assert_eq!(cfg.node.as_deref(), Some("file@host"));
    }

    #[test]
    fn cli_overrides_env_and_file() {
        let cli = CliOverrides {
            node: Some("cli@host".into()),
            ..CliOverrides::default()
        };
        let env = EnvOverrides {
            node: Some("env@host".into()),
            cookie: Some("env_cookie".into()),
            ..EnvOverrides::default()
        };
        let cfg = resolve(&cli, &env, &file_with_node_and_cookie());
        // node: CLI wins over env and file.
        assert_eq!(cfg.node.as_deref(), Some("cli@host"));
        // cookie: no CLI -> env wins over file.
        assert_eq!(cfg.cookie.as_deref(), Some("env_cookie"));
    }

    #[test]
    fn each_field_resolves_from_its_own_highest_source() {
        // node from CLI, cookie from env, log level from file -- one resolve,
        // three different winning rungs, proving per-field independence.
        let cli = CliOverrides {
            node: Some("cli@host".into()),
            ..CliOverrides::default()
        };
        let env = EnvOverrides {
            cookie: Some("env_cookie".into()),
            ..EnvOverrides::default()
        };
        let file = DreamToml::parse("[logging]\nlevel = \"debug\"\n").unwrap();
        let cfg = resolve(&cli, &env, &file);
        assert_eq!(cfg.node.as_deref(), Some("cli@host"));
        assert_eq!(cfg.cookie.as_deref(), Some("env_cookie"));
        assert_eq!(cfg.logging.level, "debug");
    }

    #[test]
    fn ring_capacity_comes_from_file_or_default() {
        let file = DreamToml::parse("[logging]\nring_capacity = 50\n").unwrap();
        let cfg = resolve(&CliOverrides::default(), &EnvOverrides::default(), &file);
        assert_eq!(cfg.logging.ring_capacity, 50);
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &DreamToml::default(),
        );
        assert_eq!(cfg.logging.ring_capacity, 1024);
    }

    #[test]
    fn code_paths_come_from_file() {
        let file = DreamToml::parse("[code]\npaths = [\"a/ebin\", \"b/ebin\"]\n").unwrap();
        let cfg = resolve(&CliOverrides::default(), &EnvOverrides::default(), &file);
        assert_eq!(
            cfg.code_paths,
            vec![PathBuf::from("a/ebin"), PathBuf::from("b/ebin")]
        );
    }
}
