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

use std::net::SocketAddr;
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
    /// Cluster-formation knobs (the seed nodes the daemon dials on boot).
    pub cluster: ClusterConfig,
    /// Boot-path selector (ADR 0011: dual application-controller).
    pub boot: BootConfig,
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
    /// TLS material for node-to-node distribution (the `-proto_dist inet_tls`
    /// equivalent, v0.5 C5). `None` -> plaintext dist (the default). `Some`
    /// carries the cert/key/CA PEM paths + verify posture; the boot path
    /// (`dreamvm-cli daemon`, an L9 consumer) builds a
    /// `dreamvm_distribution::DistTlsConfig` from it and calls
    /// `DreamNode::with_tls`. This crate deliberately does not depend on
    /// `dreamvm-distribution`, so it carries the parsed material forward as
    /// plain data rather than constructing the transport config itself --
    /// the same out-of-domain stance it takes for `[code] paths`.
    pub tls: Option<DistTlsParams>,
    /// The EPMD daemon address (`[dist] epmd = "host:port"`; `--epmd-address`).
    /// `None` (the default) -> the standard `127.0.0.1:4369`, matching OTP's
    /// `ERL_EPMD_ADDRESS`/`ERL_EPMD_PORT` defaults. A non-default value lets a
    /// node register with a private EPMD on an ephemeral port -- the knob the
    /// acceptance harness and parallel dist tests use to stop contending for the
    /// well-known port (#53). Carried forward as a resolved [`SocketAddr`] so the
    /// boot path threads it straight into `DreamNode::with_epmd`.
    pub epmd: Option<SocketAddr>,
}

/// Cluster-formation knobs.
///
/// `dream.toml`'s `[cluster]` table. Today it carries the seed-node list the
/// daemon dials on boot (and reconnects to on drop) to form the dist mesh --
/// the distributed-Elixir / `libcluster` static-seed pattern, and the BEAM
/// analogue of `-kernel sync_nodes_optional`/`sync_nodes_mandatory`. An empty
/// list (the default) is a node that forms no mesh on its own: it still
/// *accepts* inbound peers, it just does not *dial* any.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ClusterConfig {
    /// Node names (`name@host`) the daemon dials on boot and keeps reconnecting
    /// to while it runs. Order is preserved but not significant -- every seed is
    /// dialed. A node's own name appearing here is dialed-and-ignored (the dial
    /// resolves to self; OTP's `sync_nodes` lists likewise tolerate self).
    pub seed_nodes: Vec<String>,
}

/// Boot-path selector: which application-controller path runs at node boot.
///
/// ADR 0011 (dual application-controller): DREAM ships two coexisting paths.
/// The OTP path runs the real OTP `application_controller.erl` / `init` in the
/// interpreter, driven by the `.boot`-script executor in
/// `dreamvm-code-server::boot.rs`; the Rust path runs `dreamvm-application`'s
/// native controller. The OTP path is the BEAM-faithful default and the v0.5
/// headline boot driver. The selector is a boot-time decision (the controller
/// identity is fixed for the life of the node), not a per-application toggle.
///
/// When the OTP-interp boot path is compiled out (the pure-Rust single-binary
/// build, gated by the `otp-interp-boot` Cargo feature on `dreamvm-sched`),
/// `"otp"` falls back to the Rust path with a startup diagnostic. A default
/// build has both compiled in and honours the selector as written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BootController {
    /// Run OTP's `application_controller.erl` / `init` via the `.boot`-script
    /// executor. The BEAM-faithful v0.5 default.
    #[default]
    Otp,
    /// Run `dreamvm-application`'s Rust-native `ApplicationController`. The
    /// pure-Rust single-binary substrate; selected for benchmarking and for the
    /// build that excludes the OTP-interp boot path.
    Rust,
}

/// `[boot]` config: which application-controller path drives node boot.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BootConfig {
    /// `[boot] controller = "otp" | "rust"`. Default `"otp"` (ADR 0011).
    pub controller: BootController,
    /// `[boot] start_apps = ["kernel", "my_app"]`. OTP application names to
    /// boot via `application:ensure_all_started/1` after the `.boot` script
    /// (if any) has run. Executed in order; each call blocks until the
    /// application tree is fully started. An empty list (the default) is a
    /// no-op -- the lazy-load-only path (apps must be started over the wire
    /// or by the `.boot` script itself).
    pub start_apps: Vec<String>,
}

/// Verify posture for TLS distribution, parsed from `dream.toml`
/// (`[dist] tls_verify`). Mirrors `dreamvm_distribution::PeerVerifyMode` as
/// plain config data, without depending on that crate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DistTlsVerify {
    /// Mutual TLS: both ends present and verify certs against the CA. The
    /// production clustered posture and the default when a `[dist]` TLS
    /// section is present.
    #[default]
    MutualAuth,
    /// One-way TLS: the initiator verifies the acceptor's cert; the acceptor
    /// does not require a client cert.
    ServerAuth,
}

/// Parsed TLS-distribution material: PEM paths + verify posture.
///
/// Carried forward by [`VmConfig`] for the boot path to turn into a
/// `dreamvm_distribution::DistTlsConfig`. All three PEM paths are required
/// once a `[dist]` TLS section is present (validated at [`DreamToml::parse`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DistTlsParams {
    /// This node's certificate chain (PEM).
    pub cert: PathBuf,
    /// This node's private key (PEM) matching `cert`.
    pub key: PathBuf,
    /// The CA bundle (PEM) used to verify the peer's certificate chain.
    pub ca: PathBuf,
    /// Verify posture (mutual vs one-way).
    pub verify: DistTlsVerify,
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
    /// `[cluster]` table.
    pub cluster: ClusterTable,
    /// `[boot]` table.
    pub boot: BootTable,
}

/// `[boot]` table: `controller = "otp" | "rust"`, `start_apps = ["app"]`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct BootTable {
    /// `controller = "otp"` (default) | `"rust"`. ADR 0011.
    pub controller: Option<String>,
    /// `start_apps = ["kernel", "my_app"]`. OTP application names to boot via
    /// `application:ensure_all_started/1` after the `.boot` script (if any).
    /// An absent / empty list is a no-op (apps started over the wire or by the
    /// `.boot` script itself).
    pub start_apps: Vec<String>,
}

/// `[cluster]` table: `seed_nodes = ["n1@h", "n2@h"]`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ClusterTable {
    /// Seed node names the daemon dials on boot + reconnects to on drop.
    pub seed_nodes: Vec<String>,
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
    /// `tls_cert = "node.pem"` -- this node's certificate chain (PEM).
    pub tls_cert: Option<PathBuf>,
    /// `tls_key = "node.key"` -- this node's private key (PEM).
    pub tls_key: Option<PathBuf>,
    /// `tls_ca = "ca.pem"` -- the CA bundle (PEM) peers must chain to.
    pub tls_ca: Option<PathBuf>,
    /// `tls_verify = "mutual" | "server"` -- verify posture. Defaults to
    /// `mutual` when the cert/key/CA are present.
    pub tls_verify: Option<String>,
    /// `epmd = "127.0.0.1:4369"` -- the EPMD daemon address. A bare `"host"`
    /// (no `:port`) is rejected at parse time; supply `host:port`. Absent ->
    /// the standard `127.0.0.1:4369`.
    pub epmd: Option<String>,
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
    /// A `[dist]` TLS section was partially specified: the cert/key/CA are
    /// all-or-nothing (a half-configured TLS posture would leave the node
    /// listening plaintext while believing it was secured -- fail loud).
    #[error(
        "dream.toml [dist]: TLS requires tls_cert, tls_key, and tls_ca to all be set (or none)"
    )]
    IncompleteTls,
    /// `[dist] tls_verify` was neither `mutual` nor `server`.
    #[error("dream.toml [dist]: tls_verify must be \"mutual\" or \"server\", got {0:?}")]
    BadTlsVerify(String),
    /// `[dist] epmd` did not parse as a `host:port` socket address.
    #[error("dream.toml [dist]: epmd must be a \"host:port\" address, got {0:?}")]
    BadEpmdAddress(String),
    /// `[boot] controller` was neither `"otp"` nor `"rust"`.
    #[error("dream.toml [boot]: controller must be \"otp\" or \"rust\", got {0:?}")]
    BadBootController(String),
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
        // TLS cert/key/CA are all-or-nothing: a half-specified posture is a
        // loud error, never a silent fall-back to plaintext.
        let d = &parsed.dist;
        match (
            d.tls_cert.is_some(),
            d.tls_key.is_some(),
            d.tls_ca.is_some(),
        ) {
            (false, false, false) => {
                // No TLS material; a stray tls_verify without it is still a
                // mistake worth flagging rather than silently ignoring.
                if d.tls_verify.is_some() {
                    return Err(ConfigError::IncompleteTls);
                }
            }
            (true, true, true) => {
                // Validate the verify posture eagerly so an unknown value is a
                // parse-time error, not a surprise at boot.
                if let Some(v) = &d.tls_verify
                    && parse_tls_verify(v).is_none()
                {
                    return Err(ConfigError::BadTlsVerify(v.clone()));
                }
            }
            _ => return Err(ConfigError::IncompleteTls),
        }
        // Validate the EPMD address shape eagerly so a typo'd `host:port` is a
        // parse-time error, not a surprise fall-back to the default at boot.
        if let Some(epmd) = &parsed.dist.epmd
            && parse_epmd_address(epmd).is_none()
        {
            return Err(ConfigError::BadEpmdAddress(epmd.clone()));
        }
        // Validate the boot controller eagerly: an unrecognised value is a
        // parse-time error, not a surprise fall-back at boot.
        if let Some(c) = &parsed.boot.controller
            && parse_boot_controller(c).is_none()
        {
            return Err(ConfigError::BadBootController(c.clone()));
        }
        Ok(parsed)
    }
}

/// Parse a `[dist] epmd` string into a [`SocketAddr`]. Returns `None` for a
/// value that is not a `host:port` address (the caller maps that to
/// [`ConfigError::BadEpmdAddress`]).
fn parse_epmd_address(s: &str) -> Option<SocketAddr> {
    s.parse().ok()
}

/// Parse a `[dist] tls_verify` string into a [`DistTlsVerify`]. Returns `None`
/// for an unrecognised value (the caller maps that to [`ConfigError::BadTlsVerify`]).
fn parse_tls_verify(s: &str) -> Option<DistTlsVerify> {
    match s {
        "mutual" => Some(DistTlsVerify::MutualAuth),
        "server" => Some(DistTlsVerify::ServerAuth),
        _ => None,
    }
}

/// Parse a `[boot] controller` string into a [`BootController`]. Returns `None`
/// for an unrecognised value (the caller maps that to
/// [`ConfigError::BadBootController`]).
fn parse_boot_controller(s: &str) -> Option<BootController> {
    match s {
        "otp" => Some(BootController::Otp),
        "rust" => Some(BootController::Rust),
        _ => None,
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
    /// `--epmd-address` -> the EPMD daemon `host:port`. Highest precedence;
    /// beats the `dream.toml [dist] epmd`. A bad value is dropped at resolve
    /// time (the file value, then the default, then takes over) -- the CLI
    /// layer surfaces the parse error before it reaches here.
    pub epmd_address: Option<String>,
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

    // TLS material comes only from dream.toml (no CLI/env rung -- PEM paths are
    // a deployment-file concern). `parse` already validated the all-or-nothing
    // shape and the verify-posture string, so the triple is either all present
    // (with a known verify posture) or all absent here.
    let dist_tls = match (
        file.dist.tls_cert.clone(),
        file.dist.tls_key.clone(),
        file.dist.tls_ca.clone(),
    ) {
        (Some(cert), Some(key), Some(ca)) => Some(DistTlsParams {
            cert,
            key,
            ca,
            verify: file
                .dist
                .tls_verify
                .as_deref()
                .and_then(parse_tls_verify)
                .unwrap_or_default(),
        }),
        _ => defaults.dist.tls,
    };

    // EPMD address: CLI flag wins over the file value, else the default (None,
    // which the boot path maps to the standard 127.0.0.1:4369). Both rungs are
    // already-validated shapes by the time they reach here -- the CLI layer and
    // `parse` reject a malformed `host:port` -- so a stray unparseable value
    // falls through rather than poisoning the resolve.
    let epmd = cli
        .epmd_address
        .as_deref()
        .and_then(parse_epmd_address)
        .or_else(|| file.dist.epmd.as_deref().and_then(parse_epmd_address))
        .or(defaults.dist.epmd);

    let dist = DistConfig {
        port_range: match (file.dist.port_min, file.dist.port_max) {
            (Some(lo), Some(hi)) => Some((lo, hi)),
            _ => defaults.dist.port_range,
        },
        tls: dist_tls,
        epmd,
    };

    // Seed nodes come only from dream.toml (a deployment-topology concern, like
    // the code paths and TLS material -- no CLI/env rung).
    let cluster = ClusterConfig {
        seed_nodes: file.cluster.seed_nodes.clone(),
    };

    // Boot controller + start_apps: file-only (no CLI/env rung -- a
    // deployment-time decision). `parse` already validated the string shape,
    // so an unknown value cannot reach here; an absent value falls through to
    // the default ("otp"). `start_apps` is taken verbatim from the file;
    // CLI-supplied apps are appended + deduped later in the daemon layer.
    let boot = BootConfig {
        controller: file
            .boot
            .controller
            .as_deref()
            .and_then(parse_boot_controller)
            .unwrap_or_default(),
        start_apps: file.boot.start_apps.clone(),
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
        cluster,
        boot,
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
        assert_eq!(cfg.dist.epmd, None);
        assert!(cfg.cluster.seed_nodes.is_empty());
        // ADR 0011: the OTP path is the BEAM-faithful default.
        assert_eq!(cfg.boot.controller, BootController::Otp);
    }

    // -- [boot] controller (ADR 0011) ----------------------------------------

    #[test]
    fn boot_controller_defaults_to_otp() {
        let parsed = DreamToml::parse("").expect("parses");
        let cfg = resolve(&CliOverrides::default(), &EnvOverrides::default(), &parsed);
        assert_eq!(cfg.boot.controller, BootController::Otp);
    }

    #[test]
    fn boot_controller_rust_is_honoured() {
        let parsed = DreamToml::parse("[boot]\ncontroller = \"rust\"\n").expect("parses");
        let cfg = resolve(&CliOverrides::default(), &EnvOverrides::default(), &parsed);
        assert_eq!(cfg.boot.controller, BootController::Rust);
    }

    #[test]
    fn boot_controller_otp_is_honoured() {
        let parsed = DreamToml::parse("[boot]\ncontroller = \"otp\"\n").expect("parses");
        let cfg = resolve(&CliOverrides::default(), &EnvOverrides::default(), &parsed);
        assert_eq!(cfg.boot.controller, BootController::Otp);
    }

    #[test]
    fn boot_controller_unknown_is_a_loud_error() {
        let err = DreamToml::parse("[boot]\ncontroller = \"java\"\n").unwrap_err();
        match err {
            ConfigError::BadBootController(s) => assert_eq!(s, "java"),
            other => panic!("expected BadBootController, got {other:?}"),
        }
    }

    #[test]
    fn start_apps_empty_by_default() {
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &DreamToml::default(),
        );
        assert!(cfg.boot.start_apps.is_empty());
    }

    #[test]
    fn start_apps_come_from_file() {
        let parsed =
            DreamToml::parse("[boot]\nstart_apps = [\"kernel\", \"myapp\"]\n").expect("parses");
        let cfg = resolve(&CliOverrides::default(), &EnvOverrides::default(), &parsed);
        assert_eq!(cfg.boot.start_apps, vec!["kernel", "myapp"]);
    }

    #[test]
    fn start_apps_and_controller_coexist() {
        let parsed = DreamToml::parse(
            "[boot]\ncontroller = \"rust\"\nstart_apps = [\"dream_acceptance\"]\n",
        )
        .expect("parses");
        let cfg = resolve(&CliOverrides::default(), &EnvOverrides::default(), &parsed);
        assert_eq!(cfg.boot.controller, BootController::Rust);
        assert_eq!(cfg.boot.start_apps, vec!["dream_acceptance"]);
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

    // -- dist TLS (v0.5 C5 seam, wired by Z1) ---------------------------------

    #[test]
    fn full_dist_tls_section_resolves_to_params() {
        let toml = r#"
            [dist]
            tls_cert = "node.pem"
            tls_key = "node.key"
            tls_ca = "ca.pem"
            tls_verify = "mutual"
        "#;
        let file = DreamToml::parse(toml).expect("parses");
        let cfg = resolve(&CliOverrides::default(), &EnvOverrides::default(), &file);
        let tls = cfg.dist.tls.expect("TLS params present");
        assert_eq!(tls.cert, PathBuf::from("node.pem"));
        assert_eq!(tls.key, PathBuf::from("node.key"));
        assert_eq!(tls.ca, PathBuf::from("ca.pem"));
        assert_eq!(tls.verify, DistTlsVerify::MutualAuth);
    }

    #[test]
    fn dist_tls_verify_defaults_to_mutual_when_omitted() {
        let toml = r#"
            [dist]
            tls_cert = "node.pem"
            tls_key = "node.key"
            tls_ca = "ca.pem"
        "#;
        let file = DreamToml::parse(toml).expect("parses");
        let cfg = resolve(&CliOverrides::default(), &EnvOverrides::default(), &file);
        assert_eq!(cfg.dist.tls.unwrap().verify, DistTlsVerify::MutualAuth);
    }

    #[test]
    fn dist_tls_server_verify_parses() {
        let toml = r#"
            [dist]
            tls_cert = "node.pem"
            tls_key = "node.key"
            tls_ca = "ca.pem"
            tls_verify = "server"
        "#;
        let file = DreamToml::parse(toml).expect("parses");
        let cfg = resolve(&CliOverrides::default(), &EnvOverrides::default(), &file);
        assert_eq!(cfg.dist.tls.unwrap().verify, DistTlsVerify::ServerAuth);
    }

    #[test]
    fn no_dist_section_means_plaintext_dist() {
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &DreamToml::default(),
        );
        assert_eq!(cfg.dist.tls, None);
    }

    #[test]
    fn half_specified_dist_tls_is_an_error() {
        // cert without key/ca: a half-secured posture must fail loud, never
        // silently fall back to plaintext.
        let err = DreamToml::parse("[dist]\ntls_cert = \"node.pem\"\n").unwrap_err();
        assert!(matches!(err, ConfigError::IncompleteTls));
        // verify without any cert material is also a mistake worth flagging.
        let err = DreamToml::parse("[dist]\ntls_verify = \"mutual\"\n").unwrap_err();
        assert!(matches!(err, ConfigError::IncompleteTls));
    }

    #[test]
    fn unknown_dist_tls_verify_is_an_error() {
        let toml = r#"
            [dist]
            tls_cert = "node.pem"
            tls_key = "node.key"
            tls_ca = "ca.pem"
            tls_verify = "paranoid"
        "#;
        let err = DreamToml::parse(toml).unwrap_err();
        assert!(matches!(err, ConfigError::BadTlsVerify(v) if v == "paranoid"));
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

    // -- cluster seed nodes (C9 #49) -----------------------------------------

    #[test]
    fn seed_nodes_come_from_file_in_order() {
        let file =
            DreamToml::parse("[cluster]\nseed_nodes = [\"n2@h\", \"n3@h\"]\n").expect("parses");
        let cfg = resolve(&CliOverrides::default(), &EnvOverrides::default(), &file);
        assert_eq!(
            cfg.cluster.seed_nodes,
            vec!["n2@h".to_string(), "n3@h".to_string()]
        );
    }

    #[test]
    fn no_cluster_section_means_no_seeds() {
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &DreamToml::default(),
        );
        assert!(cfg.cluster.seed_nodes.is_empty());
    }

    // -- EPMD address knob (#53) ---------------------------------------------

    #[test]
    fn epmd_address_parses_from_file() {
        let file = DreamToml::parse("[dist]\nepmd = \"127.0.0.1:9999\"\n").expect("parses");
        let cfg = resolve(&CliOverrides::default(), &EnvOverrides::default(), &file);
        assert_eq!(
            cfg.dist.epmd,
            Some("127.0.0.1:9999".parse::<SocketAddr>().unwrap())
        );
    }

    #[test]
    fn epmd_address_cli_beats_file() {
        let file = DreamToml::parse("[dist]\nepmd = \"127.0.0.1:9999\"\n").expect("parses");
        let cli = CliOverrides {
            epmd_address: Some("127.0.0.1:7000".into()),
            ..CliOverrides::default()
        };
        let cfg = resolve(&cli, &EnvOverrides::default(), &file);
        assert_eq!(
            cfg.dist.epmd,
            Some("127.0.0.1:7000".parse::<SocketAddr>().unwrap())
        );
    }

    #[test]
    fn malformed_epmd_address_is_a_loud_parse_error() {
        let err = DreamToml::parse("[dist]\nepmd = \"not-an-address\"\n").unwrap_err();
        assert!(matches!(err, ConfigError::BadEpmdAddress(v) if v == "not-an-address"));
        // A bare host without a port is also rejected.
        let err = DreamToml::parse("[dist]\nepmd = \"127.0.0.1\"\n").unwrap_err();
        assert!(matches!(err, ConfigError::BadEpmdAddress(_)));
    }
}
