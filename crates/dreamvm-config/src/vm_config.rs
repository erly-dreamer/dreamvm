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

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;

use serde::Deserialize;

// ---------------------------------------------------------------------------
// CookieMode: how the daemon handles a missing ~/.erlang.cookie
// ---------------------------------------------------------------------------

/// How the daemon handles a missing `~/.erlang.cookie` when no cookie is
/// configured via `--cookie` / `DREAM_COOKIE` / `dream.toml cookie`.
///
/// Controlled by `dream.toml [security] cookie_mode` (file rung) and the
/// `DREAM_COOKIE_MODE` environment variable (env rung, beats the file).
///
/// | Mode              | Missing-cookie behaviour                           |
/// |-------------------|----------------------------------------------------|
/// | `auto_mint`       | Call `erly_cookie::ensure_default` -- silently     |
/// |                   | mint (or reuse) `~/.erlang.cookie`. The historical |
/// |                   | default; zero operator friction.                   |
/// | `warn_if_missing` | Log WARN and proceed with the empty-string cookie  |
/// |                   | sentinel. Distribution will reject all connections |
/// |                   | from peers that have a real cookie set.            |
/// | `fail_if_missing` | Log ERROR and refuse to start. Suitable for        |
/// |                   | production deployments where a missing cookie is   |
/// |                   | an operator error, not a first-boot scenario.      |
///
/// The default is `auto_mint` so existing deployments see no change in
/// behaviour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CookieMode {
    /// Silently call `ensure_default` (mint or reuse the cookie file).
    #[default]
    AutoMint,
    /// Warn and continue with an empty cookie (distribution will fail).
    WarnIfMissing,
    /// Error and refuse to start.
    FailIfMissing,
}

impl CookieMode {
    /// Parse a `cookie_mode` string as it appears in `dream.toml` or
    /// `DREAM_COOKIE_MODE`. Returns `None` for an unrecognised value.
    pub fn parse_mode(s: &str) -> Option<Self> {
        match s {
            "auto_mint" => Some(Self::AutoMint),
            "warn_if_missing" => Some(Self::WarnIfMissing),
            "fail_if_missing" => Some(Self::FailIfMissing),
            _ => None,
        }
    }

    /// Serialise back to the canonical TOML/env-var string.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AutoMint => "auto_mint",
            Self::WarnIfMissing => "warn_if_missing",
            Self::FailIfMissing => "fail_if_missing",
        }
    }
}

// ---------------------------------------------------------------------------
// EpmdMode: embedded vs external EPMD daemon
// ---------------------------------------------------------------------------

/// How the daemon sources its EPMD (Erlang Port Mapper Daemon).
///
/// Controlled by `dream.toml [dist] epmd_mode` (file rung) and the
/// `DREAM_EPMD_MODE` environment variable (env rung, beats the file).
///
/// | Mode       | Behaviour                                                   |
/// |------------|-------------------------------------------------------------|
/// | `auto`     | Mirror OTP `erl`'s first-node-starts-epmd semantics: if no  |
/// |            | external EPMD answers at the configured address, bind an    |
/// |            | embedded one; otherwise register against the running        |
/// |            | external EPMD. The default.                                 |
/// | `embedded` | Always bind the in-process erly EPMD daemon. Fails to boot  |
/// |            | if the address is already taken (a real EPMD is running).   |
/// | `external` | Never embed; require an external EPMD at the address (the    |
/// |            | historical pre-embed behaviour).                            |
///
/// The bypass mode (`ERL_DIST_PORT`) skips EPMD entirely and ignores this
/// knob -- there is no EPMD in that path to embed or reach.
///
/// OTP reference: `erts/etc/common/erlexec.c` + `lib/kernel/src/erl_epmd.erl`
/// -- `erl` starts `epmd -daemon` on first node when none is running.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EpmdMode {
    /// Embed if the configured EPMD address is free, else use the external one.
    #[default]
    Auto,
    /// Always bind the in-process erly EPMD daemon.
    Embedded,
    /// Never embed; require an external EPMD daemon at the address.
    External,
}

impl EpmdMode {
    /// Parse an `epmd_mode` string as it appears in `dream.toml` or
    /// `DREAM_EPMD_MODE`. Returns `None` for an unrecognised value.
    pub fn parse_mode(s: &str) -> Option<Self> {
        match s {
            "auto" => Some(Self::Auto),
            "embedded" => Some(Self::Embedded),
            "external" => Some(Self::External),
            _ => None,
        }
    }

    /// Serialise back to the canonical TOML/env-var string.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Embedded => "embedded",
            Self::External => "external",
        }
    }
}

/// Security-related configuration resolved from `dream.toml [security]` and
/// the `DREAM_COOKIE_MODE` environment variable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SecurityConfig {
    /// How to handle a missing `~/.erlang.cookie`. Default: `AutoMint`.
    pub cookie_mode: CookieMode,
}

/// Resolved `[native]` runtime knobs from `dream.toml`.
///
/// The build-time crate manifest lives in `dream.build.toml`, NOT here (E1
/// assembly, `docs/rust-interop/07-assembly.md`): mixing build-time trust
/// declarations into the boot-consumed runtime config would cost the
/// loud-typo discipline. The one genuinely-runtime `[native]` knob is
/// `verified_against` -- the two-sided version binding recording which Elixir
/// wrapper version each compiled-in native crate was built against, so a boot
/// consumer can warn when the running wrapper app has drifted.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NativeConfig {
    /// `wrapper_package => version_built_against`, in sorted order. Empty when
    /// the `[native.verified_against]` table is absent -- the common case for a
    /// binary with no third-party natives.
    pub verified_against: BTreeMap<String, String>,
}

/// Resolved TLS knobs from the `[tls]` table in `dream.toml`.
///
/// These apply to Erlang-visible TLS sockets (`ssl:listen/2`,
/// `ssl:connect/3,4`), distinct from the distribution-channel TLS material
/// carried in `DistTlsParams`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TlsConfig {
    /// Whether OCSP stapling is requested by the operator.
    ///
    /// When `true`, DREAM emits a `tracing::warn!` once per listen/connect
    /// call noting that stapling is requested but not yet implemented.
    /// The knob exists now so operators can assert the policy in their
    /// `dream.toml` and see the warning rather than silently deploying
    /// without stapling in a PCI-DSS environment.
    ///
    /// OTP analogue: `{stapling, staple | no_staple | map()}` option in
    /// `ssl:listen/2` and `ssl:connect/3,4` --
    /// `lib/ssl/src/ssl.erl` line 1550.
    ///
    /// Implementation path: `rustls::ServerConfig::with_cert_resolver` + a
    /// custom `ResolvesServerCert` that attaches a cached `OcspResponse`
    /// DER blob at handshake time; a background task polls the OCSP responder
    /// URL from the cert's AIA extension and refreshes the cache before the
    /// staple expires. See the "OCSP stapling" backlog entry for details.
    pub stapling: bool,
}

// ---------------------------------------------------------------------------
// Environment-variable substitution (#co-1)
// ---------------------------------------------------------------------------

/// Substitute `${VAR}` references in `s` against the process environment.
///
/// Each `${VAR}` in the string is replaced with the value of the environment
/// variable named `VAR`. Unknown or unset variables are left as the literal
/// `${VAR}` -- the substitution never crashes and never replaces with an empty
/// string for a missing variable. Nested or malformed patterns (`$VAR`,
/// `${VAR` without a closing brace) are left verbatim.
///
/// This is applied to node-name configuration sources at the point of ingestion
/// so that the standard k8s downward-API pattern works out of the box:
///
/// ```toml
/// # dream.toml
/// node = "myapp-${POD_IP}@myapp.example.com"
/// ```
///
/// ```sh
/// DREAM_NODE="myapp-${POD_IP}@myapp.example.com"  # also works
/// ```
///
/// OTP's `relx` / mix-release `RELEASE_NODE` uses a similar `${VAR}` expansion
/// convention (`relx` calls it "overlay variables").  The `{}` braces are
/// required; bare `$VAR` is NOT substituted (ambiguous in hostnames).
pub fn substitute_env_vars(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(dollar) = rest.find("${") {
        // Emit everything before `${` verbatim (UTF-8 safe: `find` operates on
        // char boundaries, and `${` is pure ASCII so the slice is valid).
        out.push_str(&rest[..dollar]);
        let after_open = &rest[dollar + 2..]; // skip `${`
        if let Some(close) = after_open.find('}') {
            let var_name = &after_open[..close];
            match std::env::var(var_name) {
                Ok(val) => out.push_str(&val),
                // Unknown var: preserve the literal `${VAR}`.
                Err(_) => {
                    out.push_str("${");
                    out.push_str(var_name);
                    out.push('}');
                }
            }
            rest = &after_open[close + 1..]; // skip `VAR}`
        } else {
            // No closing brace -- emit `${` verbatim and continue scanning.
            out.push_str("${");
            rest = after_open;
        }
    }
    // Emit any tail with no more `${` references.
    out.push_str(rest);
    out
}

/// Apply [`substitute_env_vars`] to an `Option<String>` in place.
fn subst_opt(s: Option<String>) -> Option<String> {
    s.map(|v| substitute_env_vars(&v))
}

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
    /// Boot config: auto-start list (ADR 0012: OTP path is the only path).
    pub boot: BootConfig,
    /// The `HEART_COMMAND` value read at startup.
    ///
    /// The shell command DREAM's future heart watchdog would invoke to restart
    /// the emulator after a heartbeat timeout. Read from the `HEART_COMMAND`
    /// environment variable (OTP standard). `None` when the variable is unset
    /// or empty. Stored here so a future implementation can consume it without
    /// a second env scan; unused today (v0.7 target: real heart process).
    ///
    /// Reference: `erts/etc/common/heart.c::HEART_COMMAND_ENV` and
    /// `lib/kernel/src/heart.erl`.
    pub heart_command: Option<String>,

    /// Hostnames from `~/.hosts.erlang`, cached at boot (#co-2).
    ///
    /// Read from the OTP search path (`[cwd, $HOME]`) at resolve time by
    /// [`crate::read_hosts_erlang`]. This is the Rust-level cache of the list
    /// that `net_adm:host_file/0` reads at the BEAM level. An empty vec means
    /// either no file was found or the file was empty; a successful read of
    /// an empty file is indistinguishable from a missing file at this level.
    ///
    /// The BEAM-level `net_adm:host_file/0` is authoritative for runtime
    /// cluster discovery; this field is for Rust-level tooling and
    /// boot-time initialisation that needs the host list before the
    /// interpreter starts.
    pub erlang_hosts: Vec<String>,

    /// `kernel` application `sync_nodes_optional` / `sync_nodes_mandatory` /
    /// `sync_nodes_timeout` -- the OTP-native cluster-join-wait mechanism (#co-3).
    ///
    /// These are read from the `kernel` application environment at boot (from
    /// `sys.config` or equivalent). DREAM carries them here so the boot path
    /// can dial the listed nodes with the appropriate wait semantics, without
    /// duplicating the OTP `sync_nodes_wait` logic in Erlang.
    pub sync_nodes: SyncNodesConfig,

    /// HTTP health probe configuration (`[health]` table + `DREAM_HEALTH_BIND`
    /// env var). When `enabled = true`, the daemon binds a minimal HTTP listener
    /// that serves:
    ///
    /// - `GET /healthz` -> 200 OK (liveness: the listener is bound, the daemon
    ///   is up). Sufficient for a k8s liveness probe.
    /// - `GET /readyz`  -> 200 OK when all OTP applications in `start_apps`
    ///   have reached the `running` state; 503 Service Unavailable otherwise.
    ///   Sufficient for a k8s readiness probe.
    ///
    /// Disabled by default (`enabled = false`) to avoid binding an unexpected
    /// port in non-k8s deployments.
    pub health: HealthConfig,

    /// Security knobs: how to handle a missing `~/.erlang.cookie` (and future
    /// security-related options). See [`CookieMode`].
    pub security: SecurityConfig,

    /// TLS knobs applying to `ssl:listen/2` and `ssl:connect/3,4`
    /// (`[tls]` table in `dream.toml`). Distinct from `dist.tls` which
    /// carries the distribution-channel cert material.
    pub tls: TlsConfig,

    /// OTP release environment variables, set by `mix release` / relx scripts
    /// before starting the emulator. `None` for each field when the corresponding
    /// variable was not set in the process environment.
    pub release: ReleaseConfig,

    /// `[native]` runtime knobs: the `verified_against` two-sided version
    /// binding. Empty for a binary with no third-party natives.
    pub native: NativeConfig,
}

/// Logging knobs resolved from DREAM-native configuration sources.
///
/// The CLI composition root also accepts `kernel.logger_level` from
/// `sys.config` as a lower-precedence compatibility source, then applies the
/// result to OTP's primary logger and the VM-local Rust backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoggingConfig {
    /// The initial primary threshold. Default `notice`, matching
    /// `logger_server.erl` and `dreamvm-logging`'s `Threshold` default.
    pub level: String,
    /// The ring-buffer capacity (recent-event history). Default mirrors
    /// `dreamvm-logging::ring::DEFAULT_CAPACITY` (1024).
    pub ring_capacity: usize,
    /// Output format: `"text"` (default) or `"json"`.
    ///
    /// `"json"` selects `tracing_subscriber::fmt::layer().json()` output for
    /// structured log shipping. Controlled by `DREAM_LOG_FORMAT=json` (env
    /// rung) or `dream.toml [logging] format = "json"` (file rung). The
    /// `tracing-subscriber` JSON feature is compiled in unconditionally.
    pub format: String,
    /// File target for the `tracing` subscriber. `None` (the default) routes
    /// output to stderr. `Some(path)` routes the fmt layer to that file
    /// (append-or-create, no ANSI), the same target `DREAM_LOG_FILE` selects.
    ///
    /// Precedence: `DREAM_LOG_FILE` (env rung) > `dream.toml [logging] file`
    /// (file rung) > `None` (stdout). The env rung mirrors `DREAM_LOG` /
    /// `DREAM_LOG_FORMAT` -- an operator can route the VM log to a file
    /// without disturbing a `dream.toml`.
    pub file: Option<PathBuf>,
    /// Optional size-based rotation for the file target. `None` (the default)
    /// means an unbounded single file -- the historical behaviour, fine for
    /// trace sessions. `Some(_)` arms size-based rolling for long-lived daemon
    /// logging. Only meaningful when `file` is `Some`; ignored for stdout.
    ///
    /// Knob names mirror OTP's `logger_std_h` (`max_no_bytes`,
    /// `max_no_files`, see `lib/kernel/src/logger_h_common.erl`).
    pub rotation: Option<LogRotation>,
}

/// Size-based rotation policy for the file log target.
///
/// Mirrors OTP `logger_std_h`'s wrap-log knobs: when the active file reaches
/// `max_no_bytes`, it is rolled aside and a fresh file opened, keeping at most
/// `max_no_files` rolled files (oldest deleted). Both must be `> 0` to arm
/// rotation; a zero in either field is treated as "unset" by the resolver
/// (rotation OFF) so a half-specified `dream.toml` never silently bounds the
/// log in a surprising way.
///
/// Reference: OTP `lib/kernel/src/logger_std_h.erl` `{max_no_bytes,
/// max_no_files}` (the `logger_std_h` file handler's wrap mode).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogRotation {
    /// Roll the active file once it reaches this many bytes. OTP analogue:
    /// `max_no_bytes`.
    pub max_no_bytes: u64,
    /// Keep at most this many rolled files (the active file plus this many
    /// `.1`, `.2`, ... archives). OTP analogue: `max_no_files`.
    pub max_no_files: u32,
}

/// The format in which a crashdump is written to disk.
///
/// Controlled by `--crashdump-format` on the `daemon` subcommand, or by
/// `dream.toml [crashdump] format` (the file rung). Absent: `both`.
///
/// | Variant | Files written                                             |
/// |---------|-----------------------------------------------------------|
/// | `Cbor`  | `<path>` (CBOR, the DREAM-native format)                  |
/// | `Text`  | `erl_crash.dump` (OTP text, parseable by                 |
/// |         | `crashdump_viewer:start/1`)                               |
/// | `Both`  | Both files side-by-side (the default). The CBOR file      |
/// |         | keeps the full structured data; the text file enables     |
/// |         | `crashdump_viewer` and `:recon` compatibility out of the  |
/// |         | box.                                                      |
///
/// ## Text path derivation
///
/// The CBOR path is resolved from `ERL_CRASH_DUMP` / `dream.toml
/// [crashdump] path` / the built-in default `erl_crash.dump`. The OTP text
/// path is always `erl_crash.dump` in the same directory as the CBOR file
/// (or in the cwd when using the built-in default). When `format = text`,
/// the CBOR file is not written; when `format = cbor`, the text file is not
/// written; when `format = both` (the default) both files are written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CrashdumpFormat {
    /// Write only the DREAM CBOR dump.
    Cbor,
    /// Write only the OTP-compatible text dump (`erl_crash.dump`).
    Text,
    /// Write both (the default).
    #[default]
    Both,
}

impl CrashdumpFormat {
    /// Parse a `format` string as used in `dream.toml` or `--crashdump-format`.
    /// Returns `None` for an unrecognised value.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "cbor" => Some(Self::Cbor),
            "text" => Some(Self::Text),
            "both" => Some(Self::Both),
            _ => None,
        }
    }

    /// Serialise back to the canonical string.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cbor => "cbor",
            Self::Text => "text",
            Self::Both => "both",
        }
    }

    /// Whether to write the CBOR file.
    pub fn write_cbor(self) -> bool {
        matches!(self, Self::Cbor | Self::Both)
    }

    /// Whether to write the OTP text file.
    pub fn write_text(self) -> bool {
        matches!(self, Self::Text | Self::Both)
    }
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
    /// Maximum seconds to spend writing the crashdump before truncation.
    ///
    /// OTP's `ERL_CRASH_DUMP_SECONDS` (default 30 seconds in OTP; `None` here
    /// = no timeout, which is DREAM's default -- large crashdumps are not yet
    /// a concern). When `Some(0)`, the dump is attempted but truncated
    /// immediately if writing takes any time (OTP semantics: `0` disables the
    /// dump entirely -- DREAM follows the OTP interpretation of `0` as "no
    /// dump" when the value is 0; a `None` means uncapped).
    pub dump_seconds: Option<u64>,
    /// The on-disk format(s) to emit when a crashdump is triggered.
    /// Default: [`CrashdumpFormat::Both`].
    pub format: CrashdumpFormat,
}

/// Scheduler bind type (`+stbt` / `+sbt`).
///
/// Controls how the emulator binds scheduler threads to CPU cores. DREAM
/// accepts the value for forward-compatibility with stock OTP `vm.args` files
/// but does not yet implement CPU affinity (tokio owns the thread pool). The
/// stored value is surfaced via `erlang:system_info(scheduler_bind_type)`.
///
/// OTP reference: `erts/emulator/beam/erl_cpu_topology.c:erts_init_scheduler_bind_type_string`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SchedulerBindType {
    /// `u` -- no binding (the OTP default when no topology info is available).
    #[default]
    Unbound,
    /// `db` -- default bind (OTP chooses based on detected topology).
    DefaultBind,
    /// `s` -- spread across cores.
    Spread,
    /// `ps` -- processor spread.
    ProcessorSpread,
    /// `ts` -- thread spread.
    ThreadSpread,
    /// `tnnps` -- thread-no-node-processor spread.
    ThreadNoNodeProcessorSpread,
    /// `nnps` -- no-node-processor spread.
    NoNodeProcessorSpread,
    /// `nnts` -- no-node-thread spread.
    NoNodeThreadSpread,
    /// `ns` -- no spread.
    NoSpread,
}

impl SchedulerBindType {
    /// Parse an OTP bind-type string. Returns `None` for unrecognised values.
    ///
    /// Accepted strings match `erts_init_scheduler_bind_type_string` in
    /// `erl_cpu_topology.c`.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "u" => Some(Self::Unbound),
            "db" => Some(Self::DefaultBind),
            "s" => Some(Self::Spread),
            "ps" => Some(Self::ProcessorSpread),
            "ts" => Some(Self::ThreadSpread),
            "tnnps" => Some(Self::ThreadNoNodeProcessorSpread),
            "nnps" => Some(Self::NoNodeProcessorSpread),
            "nnts" => Some(Self::NoNodeThreadSpread),
            "ns" => Some(Self::NoSpread),
            _ => None,
        }
    }
}

/// Scheduler knobs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SchedulerConfig {
    /// Number of scheduler threads. `None` (the default) -> one per logical
    /// CPU, the `erl +S` default behaviour.
    pub schedulers: Option<usize>,

    /// `+P <N>` -- maximum number of simultaneously existing processes.
    ///
    /// OTP default: 262 144 (2^18). The `erl` default is actually 1 048 576
    /// (2^20) but DREAM's process table starts at 262 144 unless the operator
    /// raises it. Range: 1 024 -- 134 217 727 (2^7 -- 2^27).
    pub max_processes: Option<u64>,

    /// `+e <N>` -- maximum number of ETS tables.
    ///
    /// OTP 29 defaults to 8 192. Smaller values are accepted by the argument
    /// parser and clamped to that minimum when ETS is configured, matching
    /// `erl`. Wired into `EtsRegistry::set_max_tables`.
    pub max_ets_tables: Option<u32>,

    /// `+S <N>` / `+S <N>:<M>` -- scheduler thread count (total).
    ///
    /// Distinct from [`Self::schedulers`], which is the `dream.toml` file-rung knob;
    /// this field carries the `+S` flag value (the highest-precedence source).
    /// A value of `0` means the host default and a negative value is an offset
    /// from that default, matching OTP. Resolution needs the host topology, so
    /// the signed startup value is retained here for the daemon to resolve.
    pub scheduler_count: Option<i32>,

    /// The optional initially-online half (`M`) of `+S N:M` or `+S :M`.
    ///
    /// `None` preserves ordinary `+S N` behavior: start at the smaller of the
    /// requested total and the host's default online count. Like the total,
    /// zero selects the host default and negative values are default-relative.
    pub scheduler_online_count: Option<i32>,

    /// `+K true|false` -- kernel-poll mode.
    ///
    /// No-op on tokio/Linux (epoll is always active); accepted and stored for
    /// `erlang:system_info(kernel_poll)` readback and stock `vm.args`
    /// compatibility. `None` (the default) means the operator did not set it;
    /// the effective value on Linux/tokio is always `true`.
    pub kernel_poll: Option<bool>,

    /// `+stbt` / `+sbt` -- scheduler bind type.
    ///
    /// No-op in DREAM (tokio owns thread placement); stored for
    /// `erlang:system_info(scheduler_bind_type)` readback and stock `vm.args`
    /// compatibility. `None` means the operator did not set it; the effective
    /// value is `Unbound` (tokio does not pin threads to cores).
    pub scheduler_bind_type: Option<SchedulerBindType>,

    /// `[resilience] max_message_queue_len` -- DREAM-only hard cap on a
    /// process's mailbox length.
    ///
    /// `None` (the default, and the `0` sentinel) means OFF / unbounded: the
    /// mailbox path is byte-for-byte the C BEAM path, so a conforming program
    /// observes BEAM semantics unchanged. This is the *only* provably-additive
    /// default (Hyrum's Law: any non-zero default changes the observable
    /// semantics for some legitimate burst-and-drain workload).
    ///
    /// `Some(N)` (N > 0) arms the additive resilience bound: when a process's
    /// mailbox length reaches `N`, the owning process is terminated with the
    /// trappable exit reason `{message_queue_overflow, N}` at its next
    /// scheduler slot boundary (see `dreamvm-sched`'s O3-colocated check).
    /// Messages are never dropped or reordered -- the whole mailbox is
    /// reclaimed by the normal exit cascade, exactly as a `max_heap_size` kill
    /// reclaims it.
    ///
    /// There is no OTP `+`-flag analogue (OTP has no mailbox cap of any kind),
    /// so this is a DREAM-only `dream.toml` knob, not a `vm.args` passthrough.
    /// See `docs/design/mailbox-oom-resilience.md`.
    pub max_message_queue_len: Option<u64>,

    /// `[resilience] max_signal_queue_len` -- DREAM-only hard cap on a
    /// process's off-heap (in-transit) signal-queue length (M5).
    ///
    /// `None` (the default, and the `0` sentinel) means OFF / unbounded: the
    /// signal-queue path is byte-for-byte C BEAM. OTP places no length bound on
    /// the in-transit signal queue, so like [`Self::max_message_queue_len`]
    /// the only provably-additive default is OFF.
    ///
    /// `Some(N)` (N > 0) arms the additive resilience bound: when a process's
    /// typed signal queue (not-yet-folded Exit / Down / Monitor / Link / Unlink
    /// signals) reaches `N`, the owning process is terminated with the trappable
    /// exit reason `{signal_queue_overflow, N}` at its next scheduler slot
    /// boundary (see `dreamvm-sched`'s M3-colocated check). Signals are never
    /// dropped or reordered.
    pub max_signal_queue_len: Option<u64>,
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
    /// (`dreamvm daemon`, an L9 consumer) builds a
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
    /// Whether the daemon embeds its own EPMD daemon, uses an external one, or
    /// auto-detects (the default). See [`EpmdMode`]. Resolved from
    /// `[dist] epmd_mode` (file), `DREAM_EPMD_MODE` (env), and the
    /// `--epmd-mode` CLI flag. Ignored in the `ERL_DIST_PORT` bypass path,
    /// which skips EPMD entirely.
    pub epmd_mode: EpmdMode,
    /// Fixed distribution listen port from `ERL_DIST_PORT`, an ADDITIVE DREAM
    /// extension for the container pattern (NOT an OTP env var -- OTP 29 has
    /// none; OTP's own EPMD-less mechanism is a pluggable `epmd_module`, see
    /// [`DistConfig::epmd_module`]). When `Some`, the daemon binds this exact
    /// port and EPMD registration is bypassed (peers that also know the port can
    /// connect directly without EPMD lookup). Takes precedence over `port_range`
    /// and `--listen-port`. `None` = use `port_range` / ephemeral + EPMD.
    pub erl_dist_port: Option<u16>,
    /// The resolved distribution `epmd_module` (OTP parity for
    /// `net_kernel:epmd_module/0`). `None` = the default `erl_epmd` (contact an
    /// `epmd` daemon); `Some(mod)` names a custom module supplied via
    /// `-epmd_module Mod` or `-kernel epmd_module Mod` in `vm.args`. Resolved by
    /// with OTP's precedence and its both-specified error. Read
    /// [`DistConfig::effective_epmd_module`] for the effective name.
    ///
    /// OTP source: `net_kernel:epmd_module/0`
    /// (`lib/kernel/src/net_kernel.erl:2509`) reads exactly these two sources --
    /// `application:get_env(kernel, epmd_module)` and
    /// `init:get_argument(epmd_module)` -- and defaults to `erl_epmd`.
    pub epmd_module: Option<String>,
}

impl DistConfig {
    /// The effective distribution `epmd_module`: the configured module, or the
    /// OTP default `erl_epmd` when none is set.
    ///
    /// Mirrors `net_kernel:epmd_module/0`'s `{undefined, undefined} -> erl_epmd`
    /// arm (`lib/kernel/src/net_kernel.erl:2509`).
    pub fn effective_epmd_module(&self) -> &str {
        self.epmd_module.as_deref().unwrap_or("erl_epmd")
    }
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

/// The `-mode interactive | embedded | minimal` boot mode from OTP's `erl`
/// launcher.
///
/// Controls how the VM resolves cross-module calls for modules that are not
/// yet loaded.
///
/// | Mode          | Behaviour                                                 |
/// |---------------|-----------------------------------------------------------|
/// | `interactive` | On-demand code loading (the default). When a module is   |
/// |               | referenced but not loaded, the code server searches the  |
/// |               | code path and loads it automatically.                    |
/// | `embedded`    | No on-demand loading. All modules must be preloaded by   |
/// |               | the `.boot` script. Referencing an unloaded module raises |
/// |               | `undef` immediately rather than triggering a disk search. |
/// | `minimal`     | OTP's minimal kernel supervision tree (no distribution,  |
/// |               | no `user_drv`). *Not* a code-loading mode -- code loading |
/// |               | stays on-demand like `interactive`. Accepted so a release |
/// |               | `vm.args` with `-mode minimal` boots instead of being    |
/// |               | rejected; the supervision-tree shaping is a kernel-boot   |
/// |               | concern outside this crate.                               |
///
/// OTP reference: `code.erl` boot-mode check; `code_server.erl::do_get_object_code`
/// for the on-demand load gate; `lib/kernel/src/kernel.erl` consumes
/// `-mode minimal` via `init:get_argument(mode)` for the supervision tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BootMode {
    /// `-mode interactive` -- on-demand code loading (the OTP default).
    #[default]
    Interactive,
    /// `-mode embedded` -- no on-demand loading; all modules must be
    /// preloaded by the boot script.
    Embedded,
    /// `-mode minimal` -- OTP's minimal kernel supervision tree (no
    /// distribution, no `user_drv`). Consumed by `kernel.erl` via the
    /// `init:get_argument(mode)` -> `["minimal"]` branch; it is *not* a
    /// code-loading mode, so code loading stays on-demand exactly like
    /// `Interactive`. Accepted here so a release `vm.args` carrying
    /// `-mode minimal` boots instead of being rejected with `BadBootMode`;
    /// the supervision-tree shaping itself is a kernel-boot concern outside
    /// this crate.
    Minimal,
}

impl BootMode {
    /// Parse a `-mode` string as it appears on the command line or in `vm.args`.
    /// Returns `None` for an unrecognised value.
    ///
    /// OTP recognises `interactive`, `embedded`, and `minimal`. `minimal`
    /// selects a minimal kernel supervision tree in `kernel.erl`, not a
    /// code-loading strategy; DREAM accepts all three so a release `vm.args`
    /// that OTP starts does not fail with `BadBootMode`.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "interactive" => Some(Self::Interactive),
            "embedded" => Some(Self::Embedded),
            "minimal" => Some(Self::Minimal),
            _ => None,
        }
    }

    /// Serialise back to the canonical OTP flag value string.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Interactive => "interactive",
            Self::Embedded => "embedded",
            Self::Minimal => "minimal",
        }
    }
}

/// `[boot]` config: OTP application names to auto-start after the `.boot`
/// script (if any) has run.
///
/// ADR 0012: the `controller = "otp" | "rust"` knob is removed. The OTP path
/// is the canonical and only boot path.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BootConfig {
    /// `[boot] start_apps = ["kernel", "my_app"]`. OTP application names to
    /// boot via `application:ensure_all_started/1` after the `.boot` script
    /// (if any) has run. Executed in order; each call blocks until the
    /// application tree is fully started. An empty list (the default) is a
    /// no-op -- the lazy-load-only path (apps must be started over the wire
    /// or by the `.boot` script itself).
    pub start_apps: Vec<String>,

    /// The code-loading strategy for this node (`-mode interactive | embedded`).
    ///
    /// `Interactive` (the default) enables on-demand loading: a cross-module
    /// call into an unloaded module triggers `code:ensure_loaded/1` to search
    /// the code path. `Embedded` disables on-demand loading: all modules must
    /// be preloaded by the `.boot` script; an unloaded-module reference raises
    /// `undef` immediately.
    ///
    /// Parsed from the `-mode` flag in the `erl_flags` / `vm.args` input at the
    /// CLI rung.
    pub boot_mode: BootMode,
}

/// `kernel` application `sync_nodes_*` configuration (#co-3).
///
/// OTP's `kernel` application reads three env keys at start to implement
/// the cluster-join-wait mechanism used in production release scripts:
///
/// - `sync_nodes_optional`: a list of node names DREAM will attempt to
///   connect to. If any node fails to connect within the timeout, boot
///   continues.
/// - `sync_nodes_mandatory`: a list of node names DREAM must connect to.
///   If any fails to connect within the timeout, DREAM aborts boot.
/// - `sync_nodes_timeout`: the wait budget in milliseconds (default:
///   `infinity`, i.e. wait forever -- the OTP default, which is rarely
///   useful in practice). `None` means infinity.
///
/// These are the BEAM analogue of Elixir's `libcluster` gossip/topology
/// callbacks but are OTP-native and synchronous. DREAM reads them from
/// the `kernel` app env that `sys.config` seeds into `ac_tab` and stores
/// them here so the boot path can implement the wait loop in Rust.
///
/// ## OTP reference
///
/// `lib/kernel/src/kernel.erl::sync_nodes_optional/0` and
/// `lib/kernel/src/dist_ac.erl::init/1` (synchronisation state machine).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SyncNodesConfig {
    /// Nodes that DREAM should attempt to connect to; failures are tolerated
    /// (boot continues whether or not they respond within the timeout).
    ///
    /// Corresponds to `-kernel sync_nodes_optional [Node, ...]` or
    /// `{kernel, [{sync_nodes_optional, [Node]}]}` in `sys.config`.
    pub optional: Vec<String>,

    /// Nodes that DREAM must connect to; boot aborts if any fail to respond
    /// within the timeout.
    ///
    /// Corresponds to `-kernel sync_nodes_mandatory [Node, ...]` or
    /// `{kernel, [{sync_nodes_mandatory, [Node]}]}` in `sys.config`.
    pub mandatory: Vec<String>,

    /// Maximum milliseconds to wait for synchronisation. `None` = infinity
    /// (the OTP default, rarely appropriate in k8s -- set a finite timeout
    /// to prevent indefinite boot hangs).
    ///
    /// Corresponds to `{kernel, [{sync_nodes_timeout, Ms}]}` in `sys.config`.
    pub timeout_ms: Option<u64>,
}

/// OTP release environment: the `RELEASE_*` variables set by mix release /
/// relx scripts before starting the emulator.
///
/// These are the standard env vars that OTP release scripts export so that
/// downstream code (relup callbacks, `observer_cli`, `sasl`, user application
/// supervisors) can read the release context without knowing where the release
/// root is at compile time. DREAM reads them at startup and stores them here
/// so they are accessible to Rust-level code without a second env scan.
///
/// The same values are also forwarded as `init_args` flags
/// (`-release_vsn`, `-release_root`, etc.) by `dreamvm-cli` so that
/// `init:get_argument(release_vsn)` etc. work at the BEAM level.
///
/// All fields are `None` when the corresponding variable was not set.
///
/// OTP / mix release references:
/// - `lib/mix/lib/mix/release.ex` -- the canonical mix release boot script
///   that exports these variables before starting the BEAM.
/// - `lib/sasl/src/release_handler.erl` -- consumes `RELEASE_ROOT` / version
///   context during relup.
/// - `lib/kernel/src/application.erl` -- `application:get_key(vsn)` is the
///   app-level peer; `RELEASE_VSN` is the release-level peer.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReleaseConfig {
    /// `RELEASE_VSN` -- the release version string (e.g. `"1.2.3"`).
    ///
    /// Set by mix release to the `version:` field in `mix.exs`; relx sets it
    /// to the relx release version. Used by `sasl` relup and `observer_cli`
    /// to display the running release version.
    pub vsn: Option<String>,

    /// `RELEASE_ROOT` -- absolute path to the release root directory.
    ///
    /// The top-level directory that contains `bin/`, `lib/`, `releases/`, and
    /// `erts-*/`. Used by `sasl`'s release handler, relup scripts, and any
    /// Erlang code that needs to locate release artefacts at runtime.
    pub root: Option<String>,

    /// `RELEASE_TMP` -- directory for temporary files created by the release.
    ///
    /// mix release defaults to `$RELEASE_ROOT/tmp`; operators may override it
    /// to a writable path on a larger filesystem (e.g. `/tmp` or a dedicated
    /// volume). SASL uses this for the crash-dump staging path on some
    /// configurations.
    pub tmp: Option<String>,

    /// `RELEASE_PROG` -- the release program / entry-point script name.
    ///
    /// Typically the base name of the release launcher script (e.g. `"myapp"`
    /// for a mix release built for application `MyApp`). Mix release sets this
    /// so that `peer.erl` and release management scripts can locate the
    /// entry-point without hard-coding the application name.
    pub prog: Option<String>,
}

/// HTTP health probe configuration.
///
/// The daemon binds a minimal HTTP listener when `enabled = true`. The
/// listener serves `/healthz` (liveness) and `/readyz` (readiness) for k8s
/// probes. Disabled by default to avoid surprising users who are not running
/// under k8s.
///
/// Configured via `dream.toml [health]` or the `DREAM_HEALTH_BIND`
/// environment variable. `DREAM_HEALTH_BIND` implies `enabled = true`; it
/// is the preferred k8s deployment knob (set via a pod `env:` field).
///
/// Default bind address when enabled: `127.0.0.1:9090`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HealthConfig {
    /// Whether to start the health probe listener. Default `false`.
    pub enabled: bool,
    /// The address to bind the health probe listener on. Default
    /// `127.0.0.1:9090` when enabled.
    pub bind: Option<SocketAddr>,
}

// ---------------------------------------------------------------------------
// VmFlags -- parsed `+`-prefixed VM-capacity flags from vm.args / erl flags
// ---------------------------------------------------------------------------

/// VM-capacity flags parsed from `+`-prefixed `erl`/`vm.args` entries.
///
/// OTP's `erl` launcher passes these through to the ERTS emulator as
/// `-P <N>`, `-Q <N>`, etc. (it rewrites `+P` to `-P` before forking
/// `beam.smp`; see `erlexec.c`). DREAM uses the same flag names at the
/// CLI surface for operator compatibility. The values wire into the
/// scheduler and subsystem limits at boot.
///
/// All fields are `None` when not supplied; the daemon applies OTP-matching
/// defaults for any absent field. Future milestones hook each field into the
/// relevant subsystem; until the subsystem honours a field, the daemon
/// `tracing::warn!`s the unsupported flag so the operator sees it was
/// received but not yet applied.
///
/// OTP references:
/// - `erts/etc/common/erlexec.c` -- the flag-to-emulator-arg translation
/// - `erts/emulator/beam/erl_init.c` -- the emulator-side flag parsing
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VmFlags {
    /// `+P <N>` -- maximum number of simultaneously existing processes.
    ///
    /// OTP default: 1 048 576 (2^20). The OTP range is 1 024 -- 134 217 727
    /// (2^7 -- 2^27); `erl` rounds up to the next power-of-two minus one.
    pub max_processes: Option<u64>,

    /// `+Q <N>` -- maximum number of simultaneously existing ports.
    ///
    /// OTP default: 65 536. The OTP range is 1 024 -- 134 217 727.
    pub max_ports: Option<u64>,

    /// Total half of `+S N`, `+S N:M`, or `+S N:`.
    ///
    /// Zero selects the host default. Negative values subtract from the host
    /// default. `None` means the total was omitted (`+S :M`) or no `+S` flag
    /// was supplied; [`Self::schedulers_online`] distinguishes those cases.
    pub schedulers: Option<i32>,

    /// Initially-online half of `+S N:M` or `+S :M`.
    ///
    /// This uses the same zero/default and negative/default-offset semantics as
    /// [`Self::schedulers`]. `None` with a total present is ordinary `+S N`.
    pub schedulers_online: Option<i32>,

    /// `+t <N>` -- atom table capacity.
    ///
    /// OTP default: 1 048 576. DREAM's `AtomTable` uses a hard cap; this
    /// field lets the operator raise it (pre-boot only).
    pub atom_table_size: Option<u64>,

    /// `+A <N>` -- async thread pool size (Tokio blocking threads at v0.6).
    ///
    /// OTP default: 1. Exposed here so `vm.args` from existing OTP releases
    /// is accepted without a warning.
    pub async_threads: Option<u32>,

    /// `+e <N>` -- maximum number of ETS tables.
    ///
    /// OTP default: 8 192 (`DB_DEF_MAX_TABS` in `erts/emulator/beam/erl_db.h`).
    /// The argument parser accepts any non-negative integer. ETS clamps values
    /// below the default back to 8 192 during initialization, as OTP does.
    pub max_tables: Option<u32>,

    /// `+zdbbl <N>` -- distribution buffer busy limit (KB).
    ///
    /// OTP default: 1 024 KB (1 048 576 bytes). `ERTS_DE_BUSY_LIMIT` in
    /// `erts/emulator/beam/dist.h`. Governs when the dist sender backs off due
    /// to buffer pressure. The `+zdbbl` flag value is in KB; DREAM stores it
    /// in bytes (multiplied by 1 024 at parse time). Not yet wired into the
    /// dist layer; surfaced via `erlang:system_info(dist_buf_busy_limit)`.
    pub dist_buf_busy_limit: Option<u64>,

    /// `+Bd` / `+Bi` / `+Bc` -- Ctrl-C / break-handler mode.
    ///
    /// `d` = default (Ctrl-C drops to the break-handler); `i` = ignore
    /// (Ctrl-C ignored, clean SIGTERM still shuts down); `c` = cooperative
    /// (the VM installs its own handler). DREAM normalises to `BreakMode` so
    /// future wiring is typesafe.
    pub break_mode: Option<BreakMode>,

    /// `+W w|e|i` -- the `error_logger` warning-map mode.
    ///
    /// OTP's `+W` sets how warning-level events are mapped for the legacy
    /// `error_logger` surface, read back via `error_logger:warning_map/0`:
    /// `w` = `warning` (default), `e` = `error`, `i` = `info`. Wired into the
    /// `error_logger:warning_map/0` BIF at node boot (`configure_vm_flags`).
    pub warning_map: Option<WarningMap>,

    /// `+K true|false` -- kernel-poll enable/disable.
    ///
    /// No-op on modern OTP/tokio (epoll is always active); stored for
    /// `erlang:system_info(kernel_poll)` readback. `true` = request
    /// kernel-poll; `false` = disable (ignored by DREAM on Linux/tokio).
    pub kernel_poll: Option<bool>,

    /// `+stbt BindType` / `+sbt BindType` -- scheduler bind type.
    ///
    /// No-op in DREAM (tokio owns thread placement); stored for
    /// `erlang:system_info(scheduler_bind_type)` readback. `+stbt` is the
    /// "try" variant that silently ignores unsupported values; `+sbt` is the
    /// strict variant that errors on unsupported values. DREAM accepts both
    /// and stores the resolved [`SchedulerBindType`].
    pub scheduler_bind_type: Option<SchedulerBindType>,

    /// `+fnl` / `+fnu[wie]` / `+fna[wie]` -- filename encoding at the OS
    /// boundary.
    ///
    /// `None` (the default) means the operator did not request an encoding;
    /// the effective value is the locale-auto detection (equivalent to
    /// `+fna`), which is `utf8` on a UTF-8 Linux locale. Surfaced to BEAM via
    /// `file:native_name_encoding/0`. The companion `w|i|e` warning-mode suffix
    /// is carried separately in [`VmFlags::filename_warning_mode`].
    pub filename_encoding: Option<FilenameEncoding>,

    /// `+fnu[wie]` / `+fna[wie]` -- the wrongly-coded-name warning mode glued
    /// onto the `+fnu`/`+fna` flag.
    ///
    /// Selects how the emulator reports a filename it cannot decode under the
    /// chosen encoding: `w` warn (the OTP default), `i` ignore silently, `e`
    /// error. `None` means either no `+fn*` flag was given or the base was
    /// `+fnl` (latin-1 has no wrongly-coded concept, so OTP's `case 'l':` never
    /// consults a warning mode).
    ///
    /// Parsed and carried; the honoring (skip/warn/error on wrongly-coded names
    /// in directory listings) is a deferred sub-chunk: it needs a
    /// wrongly-coded-name channel DREAM does not yet surface, rooted in the
    /// latent erly `fs_ops` decodable-vs-undecodable gap (see
    /// `docs/crates/dreamvm-bif-file.md` Deferred). On the supported UTF-8
    /// target no wrongly-coded name arises, so the mode is unobservable today.
    /// Mirrors the parsed-and-stored posture of other filename-mode flags.
    ///
    /// OTP reference: `erts/emulator/beam/erl_init.c` (`case 'f':`,
    /// `ERL_FILENAME_WARNING_{WARNING,IGNORE,ERROR}`).
    pub filename_warning_mode: Option<FilenameWarningMode>,

    /// `+pc latin1|unicode` -- the node-wide printable-character range.
    ///
    /// `None` (no flag) means the OTP default (`latin1`); the daemon installs
    /// the resolved range so `io:printable_range/0` reports it and `~tp`/`~tP`
    /// honour it. See [`PrintableRange`].
    pub printable_range: Option<PrintableRange>,

    /// `+C no_time_warp | single_time_warp | multi_time_warp` -- the node's
    /// time-warp mode, read back by `erlang:system_info(time_warp_mode)`.
    ///
    /// `None` (no flag) means OTP 29's default, `multi_time_warp` (verified
    /// live vs the mise-pinned OTP 29.0.1; `erl_init.c::set_default_time_adj`
    /// sets `ERTS_MULTI_TIME_WARP_MODE`). The daemon installs the resolved mode
    /// via `dreamvm_process::set_time_warp_mode` so `system_info` reports it and
    /// the coupled `time_offset` / `tolerant_timeofday` reads follow. See
    /// [`TimeWarpMode`].
    pub time_warp_mode: Option<TimeWarpMode>,
}

/// The Ctrl-C / break-handler mode (`+Bd` / `+Bi` / `+Bc`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreakMode {
    /// `+Bd` -- default OTP break-handler (Ctrl-C prompts abort/continue).
    Default,
    /// `+Bi` -- ignore Ctrl-C; the VM shuts down only on SIGTERM.
    Ignore,
    /// `+Bc` -- cooperative: the VM installs its own break handler.
    Cooperative,
}

/// The `error_logger` warning-map mode (`+W`).
///
/// OTP's `+W` flag sets how warning-level `error_logger` events are mapped,
/// read back via `error_logger:warning_map/0`
/// (`erts/emulator/beam/erl_init.c::erl_start` `case 'W'` ->
/// `erts_error_logger_warnings`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WarningMap {
    /// `+W w` -- warnings stay `warning` (the OTP default).
    Warning,
    /// `+W e` -- warnings are mapped to `error`.
    Error,
    /// `+W i` -- warnings are mapped to `info`.
    Info,
}

/// Printable-character range (`+pc latin1|unicode`).
///
/// Sets the node-wide range `io:printable_range/0` reports and the `~tp`/`~tP`
/// string-vs-list heuristic consults. OTP defaults to `latin1`
/// (`erts/emulator/beam/erl_init.c`); `+pc unicode` widens printable-list
/// detection to the full Unicode set. Plain `~p`/`~P` ignore the range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrintableRange {
    /// `+pc latin1` (the OTP default) -- only Latin-1 codepoints are printable.
    Latin1,
    /// `+pc unicode` -- the full Unicode printable set is printable.
    Unicode,
}

/// Time-warp mode (`+C no_time_warp | single_time_warp | multi_time_warp`).
///
/// Selects the mode `erlang:system_info(time_warp_mode)` reports and tightens
/// the monotonic-time / time-offset guarantees. OTP 29's default (no `+C`) is
/// `multi_time_warp` (`erts/emulator/beam/erl_init.c::set_default_time_adj` ->
/// `ERTS_MULTI_TIME_WARP_MODE`; verified live vs OTP 29.0.1). DREAM's offset is
/// stable at boot, which every mode permits, so DREAM honours the selected
/// label and derives the coupled `time_offset` / `tolerant_timeofday` states
/// from it in `dreamvm-interp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeWarpMode {
    /// `+C no_time_warp` -- the offset is fixed for the node's lifetime
    /// (`time_offset` -> `final`, `tolerant_timeofday` -> `enabled`).
    NoTimeWarp,
    /// `+C single_time_warp` -- one offset adjustment permitted at boot
    /// finalisation (`time_offset` -> `preliminary`,
    /// `tolerant_timeofday` -> `disabled`).
    SingleTimeWarp,
    /// `+C multi_time_warp` (the OTP 29 default) -- the offset may change at any
    /// time (`time_offset` -> `volatile`, `tolerant_timeofday` -> `disabled`).
    MultiTimeWarp,
}

impl TimeWarpMode {
    /// The OTP atom name for this mode, as accepted by `+C` and reported by
    /// `erlang:system_info(time_warp_mode)`.
    #[must_use]
    pub fn as_atom_name(self) -> &'static str {
        match self {
            TimeWarpMode::NoTimeWarp => "no_time_warp",
            TimeWarpMode::SingleTimeWarp => "single_time_warp",
            TimeWarpMode::MultiTimeWarp => "multi_time_warp",
        }
    }
}

/// Filename-encoding request (`+fnl` / `+fnu[wie]` / `+fna[wie]`).
///
/// Selects how the emulator interprets bytes at the filesystem / OS boundary,
/// surfaced to BEAM code via `file:native_name_encoding/0` (`latin1 | utf8`).
///
/// OTP's `erl_init.c` (`case 'f':`) maps the base letter to a "user requested"
/// encoding and the optional `w|i|e` suffix to a wrongly-coded-name *warning
/// mode* (warning / ignore / error). The base letter, not the suffix, decides
/// `native_name_encoding/0`:
///
/// - `l` -> `ERL_FILENAME_LATIN1` -> reports `latin1`.
/// - `u[wie]` -> `ERL_FILENAME_UTF8` -> reports `utf8`.
/// - `a[wie]` -> `ERL_FILENAME_UNKNOWN` -> auto: `erts_init_sys_common_misc`
///   resolves it from the locale (`LC_ALL`/`LC_CTYPE`/`LANG` containing
///   `UTF-8` -> `utf8`, else `latin1`). This is also the behaviour when no
///   `+fn*` flag is given (the default `user_filename_encoding` is `UNKNOWN`
///   on non-Windows).
///
/// The companion `w|i|e` warning-mode suffix is carried separately as a
/// [`FilenameWarningMode`] (see [`FilenameEncoding::parse`]).
///
/// OTP reference: `erts/emulator/beam/erl_init.c` (`+fn` parse) +
/// `erts/emulator/sys/common/erl_sys_common_misc.c`
/// (`erts_init_sys_common_misc`, the auto resolution).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilenameEncoding {
    /// `+fnl` -- latin-1. `native_name_encoding/0` reports `latin1`.
    Latin1,
    /// `+fnu[wie]` -- UTF-8. `native_name_encoding/0` reports `utf8`.
    Utf8,
    /// `+fna[wie]` -- auto (locale-detected). Resolves to `utf8` on a UTF-8
    /// locale, `latin1` otherwise. Equivalent to supplying no `+fn*` flag.
    Auto,
}

/// The wrongly-coded-name warning mode glued onto a `+fnu`/`+fna` flag.
///
/// OTP's `erl_init.c` `case 'f':` maps the `w|i|e` suffix to
/// `ERL_FILENAME_WARNING_{WARNING,IGNORE,ERROR}`, defaulting to `WARNING` when
/// the suffix is omitted. It governs how a filename that cannot be decoded
/// under the chosen encoding is surfaced in directory listings
/// (`file:list_dir/1`): warn-and-skip, skip-silently, or error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilenameWarningMode {
    /// `w` (or no suffix) -- emit a warning when a wrongly-coded filename is
    /// skipped in a directory listing. The OTP default.
    Warning,
    /// `i` -- silently ignore (skip) wrongly-coded filenames, no warning.
    Ignore,
    /// `e` -- report an error when a wrongly-coded filename is encountered.
    Error,
}

impl FilenameEncoding {
    /// Parse the argument *after* the `+fn` prefix (OTP's `argv[i]+3`),
    /// returning the base encoding and, for `u`/`a`, the warning mode.
    ///
    /// Mirrors `erl_init.c`'s `case 'f':` exactly:
    /// - `l<anything>` -> [`Latin1`](Self::Latin1) with no warning mode. OTP's
    ///   `case 'l':` sets the encoding without reading a suffix and ignores any
    ///   trailing characters (`+fnl`, `+fnlw`, `+fnlx` all resolve to latin1).
    /// - `u` / `uw` / `ui` / `ue` -> [`Utf8`](Self::Utf8) with warning mode
    ///   `Warning` (default / `w`), `Ignore` (`i`), or `Error` (`e`).
    /// - `a` / `aw` / `ai` / `ae` -> [`Auto`](Self::Auto) with the same warning
    ///   modes.
    ///
    /// Returns `None` for anything else -- a base that is not `l|u|a`, or a
    /// `u`/`a` suffix that is not `w|i|e` (e.g. `+fnz`, `+fnuz`). OTP's matching
    /// arms print a usage error and `erts_usage()`-abort; DREAM downgrades the
    /// abort to an unrecognised-flag warning at the call site.
    pub fn parse(arg: &str) -> Option<(Self, Option<FilenameWarningMode>)> {
        let mut chars = arg.chars();
        let base = chars.next()?;
        let suffix = chars.as_str();
        match base {
            // `case 'l':` ignores any trailing characters.
            'l' => Some((Self::Latin1, None)),
            'u' => parse_warning_mode(suffix).map(|m| (Self::Utf8, Some(m))),
            'a' => parse_warning_mode(suffix).map(|m| (Self::Auto, Some(m))),
            _ => None,
        }
    }
}

/// Parse the `w|i|e` warning-mode suffix following a `+fnu`/`+fna` base.
///
/// An empty suffix is the OTP default `Warning`
/// (`erl_init.c`: `warning_type = ERL_FILENAME_WARNING_WARNING`). Any other
/// string is rejected (OTP's `default:` arm aborts via `erts_usage()`).
fn parse_warning_mode(suffix: &str) -> Option<FilenameWarningMode> {
    match suffix {
        "" | "w" => Some(FilenameWarningMode::Warning),
        "i" => Some(FilenameWarningMode::Ignore),
        "e" => Some(FilenameWarningMode::Error),
        _ => None,
    }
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
            format: "text".to_string(),
            file: None,
            rotation: None,
        }
    }
}

impl Default for CrashdumpConfig {
    fn default() -> Self {
        CrashdumpConfig {
            enabled: true,
            path: None,
            dump_seconds: None, // uncapped by default
            format: CrashdumpFormat::Both,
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
    /// `[resilience]` table.
    pub resilience: ResilienceTable,
    /// `[dist]` table.
    pub dist: DistTable,
    /// `[cluster]` table.
    pub cluster: ClusterTable,
    /// `[boot]` table.
    pub boot: BootTable,
    /// `[health]` table.
    pub health: HealthTable,
    /// `[security]` table.
    pub security: SecurityTable,
    /// `[tls]` table.
    pub tls: TlsTable,
    /// `[native]` table.
    pub native: NativeTable,
}

/// `[native]` table: the runtime half of the native-assembly manifest split.
///
/// The build-time crate list lives in `dream.build.toml`; the only knob here
/// is the boot-time version binding.
///
/// ```toml
/// [native.verified_against]
/// ex_tokenize = "1.3.0"
/// acme_hsm = "0.9.2"
/// ```
///
/// Each key is a wrapper-package name; each value is the version the
/// compiled-in native crate was built against. A boot consumer compares these
/// to the running wrapper apps and warns on drift (the mismatch is app-visible
/// and app-owned; DREAM only surfaces it).
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct NativeTable {
    /// `[native.verified_against]` sub-table: `package = "version"` entries.
    pub verified_against: BTreeMap<String, String>,
}

/// `[health]` table: HTTP health probe for k8s deployments.
///
/// ```toml
/// [health]
/// enabled = true
/// bind = "127.0.0.1:9090"
/// ```
///
/// Alternatively set `DREAM_HEALTH_BIND=127.0.0.1:9090` at the env rung (no
/// file entry required; the env var implies enabled).
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct HealthTable {
    /// `enabled = true` -- start the health probe listener. Default `false`.
    pub enabled: Option<bool>,
    /// `bind = "127.0.0.1:9090"` -- address to bind the listener.
    /// Default `127.0.0.1:9090` when the probe is enabled.
    pub bind: Option<String>,
}

/// `[boot]` table: `start_apps = ["app"]`.
///
/// ADR 0012: the `controller` knob is removed; the OTP path is canonical.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct BootTable {
    /// `start_apps = ["kernel", "my_app"]`. OTP application names to boot via
    /// `application:ensure_all_started/1` after the `.boot` script (if any).
    /// An absent / empty list is a no-op (apps started over the wire or by the
    /// `.boot` script itself).
    pub start_apps: Vec<String>,
}

/// `[security]` table: cookie and future security-related knobs.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SecurityTable {
    /// `cookie_mode = "auto_mint" | "warn_if_missing" | "fail_if_missing"`.
    ///
    /// Controls what happens when the daemon needs a cookie and
    /// `~/.erlang.cookie` is absent (no explicit cookie from `--cookie`,
    /// `DREAM_COOKIE`, or the top-level `cookie` key).
    ///
    /// `None` means the key was not present in `dream.toml`; the resolver
    /// falls back to the env rung (`DREAM_COOKIE_MODE`), then the built-in
    /// default (`auto_mint`).
    pub cookie_mode: Option<String>,
}

/// `[tls]` table: TLS policy knobs for `ssl:listen/2` and `ssl:connect/3,4`.
///
/// Distinct from the `[dist]` TLS cert material (which configures the
/// distribution channel). These knobs apply to application-level TLS sockets.
///
/// ```toml
/// [tls]
/// stapling = true
/// ```
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct TlsTable {
    /// `stapling = true` -- request OCSP stapling on TLS sockets.
    ///
    /// Default `false` (no stapling). When `true`, DREAM logs a warning that
    /// stapling is requested but not yet implemented; the connection proceeds
    /// without stapling. This is a no-op until the rustls OCSP integration
    /// lands (see backlog "OCSP stapling" entry).
    ///
    /// OTP analogue: `{stapling, staple}` in `ssl:listen/2` options --
    /// `lib/ssl/src/ssl.erl` line 1550.
    pub stapling: bool,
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
///
/// ```toml
/// [logging]
/// level = "info"
/// format = "json"
/// # Route the Rust-side tracing log to a file (append-or-create). The env
/// # rung `DREAM_LOG_FILE` overrides this. Absent: stdout.
/// file = "/var/log/dream/vm.log"
/// # Optional size-based rotation (OTP logger_std_h knob names). Both must be
/// # > 0 to arm rotation; absent / zero = unbounded single file (the default).
/// max_no_bytes = 10485760
/// max_no_files = 5
/// ```
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct LoggingTable {
    /// `level = "info"`.
    pub level: Option<String>,
    /// `ring_capacity = 4096`.
    pub ring_capacity: Option<usize>,
    /// `format = "json"` -- structured JSON output for log shippers.
    pub format: Option<String>,
    /// `file = "/var/log/dream/vm.log"` -- route the tracing log to a file.
    /// The env rung `DREAM_LOG_FILE` takes precedence over this.
    pub file: Option<PathBuf>,
    /// `max_no_bytes = 10485760` -- roll the file once it reaches this size.
    /// Only armed when both this and `max_no_files` are `> 0`.
    pub max_no_bytes: Option<u64>,
    /// `max_no_files = 5` -- keep at most this many rolled files.
    /// Only armed when both this and `max_no_bytes` are `> 0`.
    pub max_no_files: Option<u32>,
}

/// `[crashdump]` table.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct CrashdumpTable {
    /// `enabled = false`.
    pub enabled: Option<bool>,
    /// `path = "/var/log/dream.dump"`.
    pub path: Option<PathBuf>,
    /// `dump_seconds = 30` -- budget cap for crashdump write (seconds).
    pub dump_seconds: Option<u64>,
    /// `format = "text" | "cbor" | "both"` -- on-disk format(s) to emit.
    /// Absent: `"both"` (the default).
    pub format: Option<String>,
}

/// `[scheduler]` table.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SchedulerTable {
    /// `schedulers = 8`.
    pub schedulers: Option<usize>,
    /// `max_processes = 524288`.
    pub max_processes: Option<u64>,
    /// `max_ets_tables = 65536`.
    pub max_ets_tables: Option<u32>,
}

/// `[resilience]` table: DREAM-only hard caps that bound runtime growth
/// surfaces OTP leaves unbounded.
///
/// ```toml
/// [resilience]
/// # Kill a process whose mailbox reaches this many messages. 0 / absent =
/// # OFF (unbounded -- the C BEAM default). DREAM-only; OTP has no analogue.
/// max_message_queue_len = 100000
/// # Kill a process whose off-heap (in-transit) signal queue reaches this many
/// # signals. 0 / absent = OFF (unbounded). DREAM-only; OTP has no analogue.
/// max_signal_queue_len = 50000
/// ```
///
/// See `docs/design/mailbox-oom-resilience.md`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ResilienceTable {
    /// `max_message_queue_len = N`. Hard cap on a process's mailbox length.
    /// `0` and absent both mean OFF (unbounded); any `N > 0` arms the cap.
    pub max_message_queue_len: Option<u64>,

    /// `max_signal_queue_len = N`. Hard cap on a process's off-heap
    /// (in-transit) signal-queue length (M5). `0` and absent both mean OFF
    /// (unbounded); any `N > 0` arms the cap.
    pub max_signal_queue_len: Option<u64>,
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
    /// `epmd_mode = "auto" | "embedded" | "external"` -- whether to embed the
    /// in-process EPMD daemon. Absent -> `auto`. An unrecognised value is a
    /// loud parse error. See [`EpmdMode`].
    pub epmd_mode: Option<String>,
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
    /// `[dist] epmd_mode` was not one of the recognised variants.
    #[error(
        "dream.toml [dist]: epmd_mode must be \"auto\", \"embedded\", or \"external\", got {0:?}"
    )]
    BadEpmdMode(String),
    /// `[security] cookie_mode` was not one of the recognised variants.
    #[error(
        "dream.toml [security]: cookie_mode must be \
         \"auto_mint\", \"warn_if_missing\", or \"fail_if_missing\", got {0:?}"
    )]
    BadCookieMode(String),
    /// The `-mode` flag value was not `interactive` or `embedded`.
    #[error("-mode must be \"interactive\" or \"embedded\", got {0:?}")]
    BadBootMode(String),
    /// A `+`-prefixed vm.args / erl flag was not recognised, and
    /// `DREAM_STRICT_VM_FLAGS=1` is set.
    ///
    /// In normal (non-strict) mode the flag is logged at WARN and ignored.
    /// In strict mode (`DREAM_STRICT_VM_FLAGS=1`) this error is returned so
    /// the operator catches typos before the node starts.
    #[error(
        "unrecognised vm.args +flag: {0:?} \
         (hint: set DREAM_STRICT_VM_FLAGS=1 to turn any unrecognised flag into an error)"
    )]
    UnrecognizedVmFlag(String),
    /// Both `-epmd_module Mod` and `-kernel epmd_module Mod` were given.
    ///
    /// Mirrors `net_kernel:epmd_module/0`'s
    /// `error({invalid_configuration, "either -epmd_module or kernel epmd_module
    /// should be specified, not both"})` arm
    /// (`lib/kernel/src/net_kernel.erl:2530`). The message is byte-identical to
    /// OTP's so a differential harness matches on it.
    #[error(
        "invalid_configuration: either -epmd_module or kernel epmd_module should be specified, not both"
    )]
    EpmdModuleConflict,
    /// A `[native.verified_against]` entry had an empty package name or an empty
    /// version string. A blank version silently defeats the drift check, so it
    /// is a loud parse-time error rather than a mismatch that never fires.
    #[error("dream.toml [native.verified_against]: {0}")]
    BadVerifiedAgainst(String),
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
        // Validate [dist] epmd_mode eagerly: an unrecognised value is a loud
        // error, never a silent fall-back to `auto` (operator typo must not
        // silently re-enable embedding when they asked for external, etc.).
        if let Some(mode) = &parsed.dist.epmd_mode
            && EpmdMode::parse_mode(mode).is_none()
        {
            return Err(ConfigError::BadEpmdMode(mode.clone()));
        }
        // Validate [security] cookie_mode eagerly: an unrecognised value is a
        // loud error, never a silent fall-back (operator typo must not silently
        // select the wrong security posture).
        if let Some(mode) = &parsed.security.cookie_mode
            && CookieMode::parse_mode(mode).is_none()
        {
            return Err(ConfigError::BadCookieMode(mode.clone()));
        }
        // Validate [native.verified_against] eagerly: an empty package name or
        // an empty version defeats the drift check silently, so it is a loud
        // parse-time error rather than a binding that never fires.
        for (pkg, version) in &parsed.native.verified_against {
            if pkg.trim().is_empty() {
                return Err(ConfigError::BadVerifiedAgainst(
                    "package name must not be empty".to_string(),
                ));
            }
            if version.trim().is_empty() {
                return Err(ConfigError::BadVerifiedAgainst(format!(
                    "version for {pkg:?} must not be empty"
                )));
            }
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
    /// `ERL_CRASH_DUMP` -> crashdump output path.
    ///
    /// OTP standard: when set, crash dumps are written to this path instead
    /// of the default `erl_crash.dump` in the current working directory.
    /// `dream.toml [crashdump] path` is the file-level rung; this env var
    /// sits at the environment rung (below CLI, above file).
    pub erl_crash_dump: Option<PathBuf>,
    /// `ERL_CRASH_DUMP_SECONDS` -> timeout budget (seconds) for crashdump write.
    ///
    /// OTP standard: the number of seconds the emulator is allowed to spend
    /// writing a crash dump before it is truncated. `0` means the dump is
    /// skipped entirely (OTP semantics). Default (env unset) maps to `None`
    /// here, which the daemon interprets as uncapped (no timeout).
    pub erl_crash_dump_seconds: Option<u64>,
    /// `DREAM_LOG_FORMAT` -> output format override (`"text"` or `"json"`).
    ///
    /// Sits at the env rung (above `dream.toml [logging] format`, below any
    /// future CLI `--log-format` flag). Unrecognised values are silently
    /// ignored (keep the current format rather than failing startup).
    pub log_format: Option<String>,
    /// `DREAM_LOG_FILE` -> route the tracing log to this file path.
    ///
    /// Sits at the env rung (above `dream.toml [logging] file`). Mirrors
    /// `DREAM_LOG` / `DREAM_LOG_FORMAT`: an operator quick-knob that overrides
    /// the file-level config. Unset / empty -> `None` (stdout, or the file
    /// rung if it supplies one).
    pub log_file: Option<PathBuf>,
    /// `ERL_EPMD_ADDRESS` / `ERL_EPMD_PORT` -> EPMD daemon address override.
    ///
    /// OTP reads these to locate the EPMD daemon. `ERL_EPMD_ADDRESS` sets the
    /// host (default `127.0.0.1`); `ERL_EPMD_PORT` sets the port (default
    /// 4369). When present, the resolved `host:port` overrides `dream.toml
    /// [dist] epmd` at the environment rung.
    pub epmd_address: Option<String>,
    /// `ERL_DIST_PORT` -> bypass EPMD and use this port for distribution.
    ///
    /// An ADDITIVE DREAM extension for the container pattern (NOT an OTP env var
    /// -- OTP 29 has none; OTP's own EPMD-less mechanism is a pluggable
    /// `epmd_module`). When set, the node binds the dist listener on this exact
    /// port and does NOT register with EPMD (peers that also set the var can
    /// find each other directly). The env var is the environment-rung
    /// equivalent of `--listen-port`.
    pub erl_dist_port: Option<u16>,
    /// `RELEASE_DISTRIBUTION` -> distribution mode from a mix release.
    ///
    /// Values: `"name"` (full node name), `"sname"` (short node name),
    /// `"none"` (no distribution). Mix/Elixir release boot scripts export
    /// this so the node runner knows whether to start as distributed. When
    /// set to `"none"`, the resolved node name is forced to `None` (no dist)
    /// even if `DREAM_NODE` or `dream.toml node` are set. DREAM currently
    /// does not distinguish `name` vs `sname` (both are full-name mode); the
    /// value is stored for `init:get_argument(release_distribution)` readback.
    pub release_distribution: Option<String>,
    /// `HEART_COMMAND` -> the shell command `heart(1)` would invoke to restart
    /// the emulator.
    ///
    /// OTP: when `HEART_COMMAND` is set, the external `heart` watchdog binary
    /// invokes this command (rather than rebooting the OS) to restart the node
    /// after a heartbeat timeout. DREAM does not implement the heart protocol
    /// yet (v0.7 target); this field is read at startup and stored so that a
    /// future implementation can consume it without another env scan, and so
    /// that an operator can verify the value is correctly set via a debug dump.
    /// A warning is logged at daemon startup when `HEART_COMMAND` is set but
    /// the `-heart` flag was not passed (mismatched configuration); a separate
    /// warning fires when `-heart` is present but `HEART_COMMAND` is unset
    /// (no restart command -- systemd/Docker policies are needed).
    ///
    /// Reference: `erts/etc/common/heart.c::HEART_COMMAND_ENV`.
    pub heart_command: Option<String>,

    /// `DREAM_HEALTH_BIND` -> health probe bind address.
    ///
    /// A `host:port` string. When set, the health probe listener is enabled
    /// on the specified address (implies `enabled = true`). Takes precedence
    /// over `dream.toml [health] bind` at the environment rung.
    ///
    /// Kubernetes pattern: set via pod `env:` field so each pod binds the
    /// probe on a known address without needing a per-pod `dream.toml`.
    ///
    /// ```sh
    /// DREAM_HEALTH_BIND=0.0.0.0:9090
    /// ```
    pub health_bind: Option<String>,

    /// `DREAM_COOKIE_MODE` -> cookie-missing behaviour override.
    ///
    /// Accepted values: `"auto_mint"` (default), `"warn_if_missing"`,
    /// `"fail_if_missing"`. Sits at the env rung (above `dream.toml
    /// [security] cookie_mode`, below any future CLI flag). An unrecognised
    /// value is silently ignored so a typo does not prevent startup (the
    /// file-level or default value takes over).
    pub cookie_mode: Option<CookieMode>,

    /// `DREAM_EPMD_MODE` -- embedded / external / auto EPMD policy.
    ///
    /// Accepted values: `"auto"` (default), `"embedded"`, `"external"`. Sits
    /// at the env rung (above `dream.toml [dist] epmd_mode`, below the
    /// `--epmd-mode` CLI flag). An unrecognised value is silently ignored so a
    /// typo does not prevent startup (the file-level or default value takes
    /// over).
    pub epmd_mode: Option<EpmdMode>,

    /// `RELEASE_VSN` -- release version string from a mix/relx release.
    ///
    /// `None` when the variable is not set (non-release deployments).
    pub release_vsn: Option<String>,

    /// `RELEASE_ROOT` -- absolute path to the release root directory.
    ///
    /// `None` when the variable is not set (non-release deployments).
    pub release_root: Option<String>,

    /// `RELEASE_TMP` -- directory for temporary files created by the release.
    ///
    /// `None` when the variable is not set (non-release deployments).
    pub release_tmp: Option<String>,

    /// `RELEASE_PROG` -- the release program / entry-point script name.
    ///
    /// `None` when the variable is not set (non-release deployments).
    pub release_prog: Option<String>,
}

impl EnvOverrides {
    /// Read the recognised environment variables from the process environment.
    pub fn from_env() -> Self {
        let erl_crash_dump = std::env::var("ERL_CRASH_DUMP")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);

        // ERL_EPMD_ADDRESS + ERL_EPMD_PORT: compose into a host:port string
        // using OTP's defaults when only one is set.
        let epmd_address = {
            let host = std::env::var("ERL_EPMD_ADDRESS")
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "127.0.0.1".to_owned());
            let port = std::env::var("ERL_EPMD_PORT")
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "4369".to_owned());
            // Only produce a non-None value when at least one variable is set,
            // so an unset environment yields `None` (no override).
            let host_set = std::env::var("ERL_EPMD_ADDRESS")
                .map(|v| !v.is_empty())
                .unwrap_or(false);
            let port_set = std::env::var("ERL_EPMD_PORT")
                .map(|v| !v.is_empty())
                .unwrap_or(false);
            if host_set || port_set {
                Some(format!("{host}:{port}"))
            } else {
                None
            }
        };

        let erl_dist_port = std::env::var("ERL_DIST_PORT")
            .ok()
            .filter(|s| !s.is_empty())
            .and_then(|s| s.parse::<u16>().ok());

        let release_distribution = std::env::var("RELEASE_DISTRIBUTION")
            .ok()
            .filter(|s| !s.is_empty());

        let erl_crash_dump_seconds = std::env::var("ERL_CRASH_DUMP_SECONDS")
            .ok()
            .filter(|s| !s.is_empty())
            .and_then(|s| s.parse::<u64>().ok());

        let log_format = std::env::var("DREAM_LOG_FORMAT")
            .ok()
            .filter(|s| !s.is_empty());

        // DREAM_LOG_FILE: env-rung override for the tracing file target.
        // `std::env::var_os` (not `var`) so a non-UTF-8 path survives.
        let log_file = std::env::var_os("DREAM_LOG_FILE")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);

        let heart_command = std::env::var("HEART_COMMAND")
            .ok()
            .filter(|s| !s.is_empty());

        // DREAM_COOKIE_MODE: env-rung override for the cookie-missing policy.
        // Unrecognised values are silently dropped (a typo must not prevent
        // startup; the file-level or default value takes over).
        let cookie_mode = std::env::var("DREAM_COOKIE_MODE")
            .ok()
            .filter(|s| !s.is_empty())
            .and_then(|s| CookieMode::parse_mode(&s));

        // DREAM_EPMD_MODE: env-rung override for the embedded/external EPMD
        // policy. Unrecognised values are silently dropped (a typo must not
        // prevent startup; the file-level or default value takes over).
        let epmd_mode = std::env::var("DREAM_EPMD_MODE")
            .ok()
            .filter(|s| !s.is_empty())
            .and_then(|s| EpmdMode::parse_mode(&s));

        EnvOverrides {
            // DREAM_NODE supports ${VAR} substitution for the k8s downward-API
            // pattern (e.g. `DREAM_NODE=myapp-${POD_IP}@cluster.local`).
            node: std::env::var("DREAM_NODE")
                .ok()
                .filter(|s| !s.is_empty())
                .map(|s| substitute_env_vars(&s))
                .filter(|s| !s.is_empty()),
            cookie: std::env::var("DREAM_COOKIE")
                .or_else(|_| std::env::var("ERL_COOKIE"))
                .ok()
                .filter(|s| !s.is_empty()),
            log_level: std::env::var("DREAM_LOG_LEVEL")
                .ok()
                .filter(|s| !s.is_empty()),
            erl_crash_dump,
            erl_crash_dump_seconds,
            epmd_address,
            erl_dist_port,
            release_distribution,
            log_format,
            log_file,
            heart_command,
            health_bind: std::env::var("DREAM_HEALTH_BIND")
                .ok()
                .filter(|s| !s.is_empty()),
            cookie_mode,
            epmd_mode,
            release_vsn: std::env::var("RELEASE_VSN").ok().filter(|s| !s.is_empty()),
            release_root: std::env::var("RELEASE_ROOT").ok().filter(|s| !s.is_empty()),
            release_tmp: std::env::var("RELEASE_TMP").ok().filter(|s| !s.is_empty()),
            release_prog: std::env::var("RELEASE_PROG").ok().filter(|s| !s.is_empty()),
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
/// carries only the `dream.toml [code] paths` file-level rung.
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
    /// `--epmd-mode` -> embedded / external / auto EPMD policy. Highest
    /// precedence; beats `DREAM_EPMD_MODE` and `dream.toml [dist] epmd_mode`.
    /// `None` means the flag was absent. An unrecognised value surfaces as a
    /// usage error in the CLI layer before it reaches here.
    pub epmd_mode: Option<EpmdMode>,
    /// `-mode interactive | embedded` from the `erl_flags` / `vm.args` input.
    ///
    /// `None` means the flag was absent; the resolver falls back to the
    /// built-in default (`Interactive`). An unrecognised value surfaces as
    /// [`ConfigError::BadBootMode`] at resolve time.
    ///
    /// OTP sets this via the release boot script; DREAM carries it forward as
    /// a typed field so the code-loading gate can consult it without re-parsing
    /// `init_args` strings at dispatch time.
    pub boot_mode: Option<BootMode>,
    /// `--healthz-addr <host:port>` -> health probe bind address. Highest
    /// precedence for the health probe (beats `DREAM_HEALTH_BIND` and
    /// `dream.toml [health] bind`). `None` means the flag was absent.
    /// When set, the health probe is implicitly enabled.
    pub health_bind: Option<String>,
    /// `--crashdump-format text|cbor|both` -> the on-disk format(s) to emit.
    /// Highest precedence; beats `dream.toml [crashdump] format` and the
    /// built-in default (`both`). `None` means the flag was absent.
    pub crashdump_format: Option<CrashdumpFormat>,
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
/// Precedence, highest first: `vm_flags` (`+P`/`+e`/`+S`/`+K`/`+stbt` from
/// `vm.args`) > `cli` > `env` > `file` > built-in defaults.
///
/// `vm_flags` sits at the CLI rung together with the explicit flags: a `+P`
/// in `vm.args` is as authoritative as a CLI `--flag`. Pass
/// `&VmFlags::default()` when no `vm.args` is present (all fields are
/// `None`, which contributes nothing to the fold).
///
/// Each field is resolved independently; there is no
/// "all-or-nothing" coupling between fields.
pub fn resolve(
    cli: &CliOverrides,
    env: &EnvOverrides,
    file: &DreamToml,
    vm_flags: &VmFlags,
) -> VmConfig {
    let defaults = VmConfig::default();

    // node / cookie are themselves Option<String>: first-Some across the
    // precedence-ordered sources, else the default (None).
    //
    // ${VAR} substitution is applied to each source's node string before the
    // first-Some fold so all three rungs support the k8s downward-API pattern.
    // The env rung's DREAM_NODE is already substituted in EnvOverrides::from_env;
    // the CLI and file rungs are substituted here at resolve time (sans-io:
    // DreamToml::parse does not read env vars).
    //
    // RELEASE_DISTRIBUTION=none forces the node name to None (no distribution)
    // even when DREAM_NODE / dream.toml node are set. The "name" and "sname"
    // values preserve the resolved name as-is (DREAM does not yet distinguish
    // name vs sname internally; both use full-name mode).
    let cli_node = subst_opt(cli.node.clone());
    let file_node = subst_opt(file.node.clone());
    let node_raw = first_some([&cli_node, &env.node, &file_node]).or(defaults.node);
    let node = match env.release_distribution.as_deref() {
        Some("none") => None,
        _ => node_raw,
    };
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
    // Log format: env rung (`DREAM_LOG_FORMAT`) > file rung (`[logging] format`).
    // Accepted values: "text" (default), "json". Unrecognised values fall back
    // to the default so a typo does not prevent startup.
    let log_format = pick(
        // cli has no format flag yet (deferred per scope doc); env and file only.
        [&None::<String>, &env.log_format, &file.logging.format],
        defaults.logging.format,
    );
    // Log file target: env rung (`DREAM_LOG_FILE`) > file rung (`[logging]
    // file`) > default (None = stdout). Mirrors `DREAM_LOG_FORMAT`. There is
    // no CLI rung yet (an operator routing to a file does it via env or
    // dream.toml, consistent with `DREAM_LOG`).
    let log_file = env
        .log_file
        .clone()
        .or_else(|| file.logging.file.clone())
        .or(defaults.logging.file);
    // Rotation comes only from the file rung (`[logging] max_no_bytes` +
    // `max_no_files`): it is a deployment-tuning value, not an operator
    // runtime switch (the same stance ring_capacity takes). Both knobs must be
    // present and `> 0` to arm rotation; otherwise None (unbounded single
    // file, the historical behaviour). A file target is required for rotation
    // to mean anything, but we resolve it unconditionally and let the file
    // target gate it -- a `[logging]` with rotation but no file is a no-op.
    let rotation = match (file.logging.max_no_bytes, file.logging.max_no_files) {
        (Some(bytes), Some(files)) if bytes > 0 && files > 0 => Some(LogRotation {
            max_no_bytes: bytes,
            max_no_files: files,
        }),
        _ => defaults.logging.rotation,
    };

    // Crashdump path precedence: env (ERL_CRASH_DUMP) > file > default.
    // The file rung carries its own `enabled` knob; the env var only overrides
    // the path (it does not toggle enabled -- setting ERL_CRASH_DUMP means the
    // operator wants a dump, which implicitly means enabled).
    let crashdump_path = env
        .erl_crash_dump
        .clone()
        .or_else(|| file.crashdump.path.clone())
        .or(defaults.crashdump.path);
    // ERL_CRASH_DUMP_SECONDS: env rung > file rung > default (None = uncapped).
    let dump_seconds = env
        .erl_crash_dump_seconds
        .or(file.crashdump.dump_seconds)
        .or(defaults.crashdump.dump_seconds);
    // Crashdump format: cli rung > file rung > default (Both).
    let crashdump_format = cli
        .crashdump_format
        .or_else(|| {
            file.crashdump
                .format
                .as_deref()
                .and_then(CrashdumpFormat::parse)
        })
        .unwrap_or(defaults.crashdump.format);
    let crashdump = CrashdumpConfig {
        enabled: file.crashdump.enabled.unwrap_or(defaults.crashdump.enabled),
        path: crashdump_path,
        dump_seconds,
        format: crashdump_format,
    };

    // Scheduler knobs: vm_flags takes highest precedence (CLI rung), then the
    // dream.toml file rung. The signed `+S` values are retained until daemon
    // startup, where the host-relative zero and negative forms can be resolved.
    let file_scheduler_count = file
        .scheduler
        .schedulers
        .map(|n| i32::try_from(n).unwrap_or(i32::MAX));
    let scheduler = SchedulerConfig {
        schedulers: file.scheduler.schedulers.or(defaults.scheduler.schedulers),
        max_processes: vm_flags
            .max_processes
            .or(file.scheduler.max_processes)
            .or(defaults.scheduler.max_processes),
        max_ets_tables: vm_flags
            .max_tables
            .or(file.scheduler.max_ets_tables)
            .or(defaults.scheduler.max_ets_tables),
        scheduler_count: vm_flags
            .schedulers
            .or(file_scheduler_count)
            .or(defaults.scheduler.scheduler_count),
        scheduler_online_count: vm_flags
            .schedulers_online
            .or(defaults.scheduler.scheduler_online_count),
        kernel_poll: vm_flags.kernel_poll.or(defaults.scheduler.kernel_poll),
        scheduler_bind_type: vm_flags
            .scheduler_bind_type
            .clone()
            .or(defaults.scheduler.scheduler_bind_type),
        // DREAM-only mailbox hard cap. File rung only (no CLI/env/vm.args
        // analogue -- OTP has no such flag). The `0` sentinel normalises to
        // None (OFF) so `max_message_queue_len = 0` and an absent key are
        // indistinguishable, matching the documented contract.
        max_message_queue_len: file
            .resilience
            .max_message_queue_len
            .filter(|&n| n > 0)
            .or(defaults.scheduler.max_message_queue_len),
        // DREAM-only signal-queue hard cap (M5). Same file-rung-only contract
        // and `0`-normalises-to-None semantics as the mailbox cap above.
        max_signal_queue_len: file
            .resilience
            .max_signal_queue_len
            .filter(|&n| n > 0)
            .or(defaults.scheduler.max_signal_queue_len),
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

    // EPMD address precedence: CLI > env (ERL_EPMD_ADDRESS/ERL_EPMD_PORT) >
    // file > default (None -> 127.0.0.1:4369 at boot time). The CLI layer
    // and `parse` reject malformed `host:port` values before they reach here;
    // env values are validated here -- a malformed value is silently dropped
    // (operator env typo must not crash node startup; the default takes over).
    let epmd = cli
        .epmd_address
        .as_deref()
        .and_then(parse_epmd_address)
        .or_else(|| env.epmd_address.as_deref().and_then(parse_epmd_address))
        .or_else(|| file.dist.epmd.as_deref().and_then(parse_epmd_address))
        .or(defaults.dist.epmd);

    // EPMD mode precedence: CLI > env (DREAM_EPMD_MODE) > file
    // (`[dist] epmd_mode`) > default (Auto). The file value is validated in
    // `parse` (a typo is a loud error); env/CLI typos are dropped earlier
    // (env in `from_env`, CLI in the cli layer).
    let epmd_mode = cli
        .epmd_mode
        .or(env.epmd_mode)
        .or_else(|| {
            file.dist
                .epmd_mode
                .as_deref()
                .and_then(EpmdMode::parse_mode)
        })
        .unwrap_or(defaults.dist.epmd_mode);

    let dist = DistConfig {
        port_range: match (file.dist.port_min, file.dist.port_max) {
            (Some(lo), Some(hi)) => Some((lo, hi)),
            _ => defaults.dist.port_range,
        },
        tls: dist_tls,
        epmd,
        epmd_mode,
        // ERL_DIST_PORT bypasses EPMD entirely; env-rung only (no CLI/file
        // equivalent -- use --listen-port for a CLI pin, or port_range in
        // dream.toml for a file pin).
        erl_dist_port: env.erl_dist_port.or(defaults.dist.erl_dist_port),
        // epmd_module is a vm.args-only knob (`-epmd_module` / `-kernel
        // epmd_module`) with no dream.toml / env / CLI-flag rung, so it does not
        // flow through this precedence fold. The boot path projects it from the
        // parsed `VmArgs` via `resolve_epmd_module` and deposits the result
        // here -- the same split `report_unrecognized_vm_flags` uses. Default
        // (`None`) means the OTP default `erl_epmd`.
        epmd_module: defaults.dist.epmd_module.clone(),
    };

    // Seed nodes come only from dream.toml (a deployment-topology concern, like
    // the code paths and TLS material -- no CLI/env rung).
    let cluster = ClusterConfig {
        seed_nodes: file.cluster.seed_nodes.clone(),
    };

    // Boot start_apps: file-only (no CLI/env rung -- a deployment-time
    // decision). CLI-supplied apps are appended + deduped later in the daemon.
    // ADR 0012: the `controller` knob is gone; OTP path is the only path.
    //
    // boot_mode: cli rung only (the `-mode` flag from erl_flags / vm.args).
    // There is no dream.toml knob or env-var equivalent -- this is a
    // release-script flag, not an operator file-config knob. Default: Interactive.
    let boot = BootConfig {
        start_apps: file.boot.start_apps.clone(),
        boot_mode: cli.boot_mode.unwrap_or_default(),
    };

    // Health probe: cli rung (`--healthz-addr`) > env rung (`DREAM_HEALTH_BIND`)
    // > file rung (`[health] enabled` + `[health] bind`).
    //
    // Bind-address precedence (highest first):
    //   cli (--healthz-addr) > env (DREAM_HEALTH_BIND) > file ([health] bind)
    //   > default (127.0.0.1:9090)
    //
    // Any of the three sources implicitly enables the probe. A malformed bind
    // address in the env var is silently dropped (matching the EPMD env-rung
    // posture: a typo must not crash the daemon). The file rung is already
    // validated by `DreamToml::parse`. The probe is still enabled if the env
    // value was malformed but `[health] enabled = true` is set in the file;
    // the file bind (or the default) is used in that case.
    let health = {
        let default_bind: SocketAddr = "127.0.0.1:9090".parse().expect("static default");
        let cli_bind: Option<SocketAddr> = cli.health_bind.as_deref().and_then(|s| s.parse().ok());
        let env_bind: Option<SocketAddr> = env.health_bind.as_deref().and_then(|s| s.parse().ok());
        let file_bind: Option<SocketAddr> =
            file.health.bind.as_deref().and_then(|s| s.parse().ok());
        // Enabled when any of: --healthz-addr set, DREAM_HEALTH_BIND set,
        // [health] enabled = true.
        let enabled = cli.health_bind.is_some()
            || env.health_bind.is_some()
            || file.health.enabled.unwrap_or(false);
        let bind = if enabled {
            Some(cli_bind.or(env_bind).or(file_bind).unwrap_or(default_bind))
        } else {
            None
        };
        HealthConfig { enabled, bind }
    };

    // ~/.hosts.erlang is cached at boot from the OTP search path so Rust-level
    // tooling has the host list without needing a running interpreter (#co-2).
    // Errors are silently dropped (a missing or unreadable file is not fatal;
    // the BEAM-side net_adm:host_file/0 path is authoritative at runtime).
    let erlang_hosts = crate::read_hosts_erlang().unwrap_or_default();

    // Security: cookie_mode. Env rung beats file rung beats default (auto_mint).
    // The file value is validated at parse time (DreamToml::parse rejects
    // unrecognised strings); absent keys produce None and fall through to the
    // next rung. The env rung silently ignores unrecognised values at read time
    // (EnvOverrides::from_env) so startup is not blocked by a typo.
    let cookie_mode = env
        .cookie_mode
        .or_else(|| {
            file.security
                .cookie_mode
                .as_deref()
                .and_then(CookieMode::parse_mode)
        })
        .unwrap_or_default();

    // Release env vars: env-only (no CLI/file rung -- these are set by the
    // release script before starting the emulator; they are not knobs the
    // operator configures in dream.toml). None in non-release deployments.
    let release = ReleaseConfig {
        vsn: env.release_vsn.clone(),
        root: env.release_root.clone(),
        tmp: env.release_tmp.clone(),
        prog: env.release_prog.clone(),
    };

    VmConfig {
        node,
        cookie,
        code_paths,
        logging: LoggingConfig {
            level,
            ring_capacity,
            format: log_format,
            file: log_file,
            rotation,
        },
        crashdump,
        scheduler,
        dist,
        cluster,
        boot,
        heart_command: env.heart_command.clone(),
        erlang_hosts,
        sync_nodes: SyncNodesConfig::default(), // populated from kernel app env by seed_sys_config
        health,
        security: SecurityConfig { cookie_mode },
        release,
        // [tls] table: file rung only (no CLI/env equivalent -- a deployment-
        // configuration knob, not an operator runtime switch). The resolved
        // bool is a direct copy of the file field; absent defaults to false.
        tls: TlsConfig {
            stapling: file.tls.stapling,
        },
        // [native] table: file rung only. The verified_against binding is a
        // build-provenance knob the operator sets alongside the manifest, not
        // an operator runtime switch. Validated at parse time.
        native: NativeConfig {
            verified_against: file.native.verified_against.clone(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // -- substitute_env_vars (#co-1) -----------------------------------------

    #[test]
    fn substitute_env_vars_replaces_known_var() {
        // Use HOME which is guaranteed to be set in the test environment.
        // The test asserts that the result is NOT the literal `${HOME}` (i.e.
        // substitution happened) without knowing the exact value.
        let raw = "prefix-${HOME}-suffix";
        let result = substitute_env_vars(raw);
        // If HOME is set, the substitution happened and the result has no `${`.
        if std::env::var("HOME").is_ok() {
            assert!(
                !result.contains("${HOME}"),
                "HOME should have been substituted"
            );
            assert!(result.starts_with("prefix-"));
            assert!(result.ends_with("-suffix"));
        }
    }

    #[test]
    fn substitute_env_vars_known_var_produces_correct_value() {
        // Use PATH (always set) and verify the substituted value matches.
        if let Ok(path_val) = std::env::var("PATH") {
            let result = substitute_env_vars("before-${PATH}-after");
            let expected = format!("before-{path_val}-after");
            assert_eq!(result, expected);
        }
    }

    #[test]
    fn substitute_env_vars_unknown_var_stays_literal() {
        // An unset var must remain as the literal ${VAR}, never empty.
        let result = substitute_env_vars("myapp-${_DREAM_DEFINITELY_NOT_SET_XYZ}@host");
        assert_eq!(result, "myapp-${_DREAM_DEFINITELY_NOT_SET_XYZ}@host");
    }

    #[test]
    fn substitute_env_vars_passthrough_no_vars() {
        assert_eq!(substitute_env_vars("dream@host"), "dream@host");
    }

    #[test]
    fn substitute_env_vars_multiple_unknown_refs() {
        // When multiple unknown vars appear, all stay literal.
        let result = substitute_env_vars("${_UNSET_A}@${_UNSET_B}");
        assert_eq!(result, "${_UNSET_A}@${_UNSET_B}");
    }

    #[test]
    fn substitute_env_vars_bare_dollar_not_substituted() {
        // Bare `$VAR` (no braces) is NOT substituted -- braces are required.
        let result = substitute_env_vars("$POD_IP");
        assert_eq!(result, "$POD_IP");
    }

    #[test]
    fn substitute_env_vars_unclosed_brace_stays_literal() {
        // `${VAR` without closing brace: leave it as-is, don't crash.
        let result = substitute_env_vars("${UNCLOSED");
        assert_eq!(result, "${UNCLOSED");
    }

    #[test]
    fn file_node_unknown_var_preserved_through_resolve() {
        // When the var is not set, the literal stays as-is through resolve.
        let file =
            DreamToml::parse("node = \"app-${_DREAM_NOT_SET_EVER_XY7Z}@svc.local\"\n").unwrap();
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &file,
            &VmFlags::default(),
        );
        // Unknown var => literal preserved.
        assert_eq!(
            cfg.node.as_deref(),
            Some("app-${_DREAM_NOT_SET_EVER_XY7Z}@svc.local")
        );
    }

    #[test]
    fn env_node_unknown_var_preserved_through_resolve() {
        // An unresolvable ${VAR} in EnvOverrides.node stays as the literal.
        let env = EnvOverrides {
            node: Some("app-${_DREAM_NOT_SET_EVER_XY7Z2}@cluster.local".to_owned()),
            ..EnvOverrides::default()
        };
        let cfg = resolve(
            &CliOverrides::default(),
            &env,
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert_eq!(
            cfg.node.as_deref(),
            Some("app-${_DREAM_NOT_SET_EVER_XY7Z2}@cluster.local")
        );
    }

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
        // ADR 0012: OTP path is canonical; no controller field.
        assert!(cfg.boot.start_apps.is_empty());
        // boot_mode defaults to Interactive (the OTP default).
        assert_eq!(cfg.boot.boot_mode, BootMode::Interactive);
        // HEART_COMMAND defaults to None (not set).
        assert_eq!(cfg.heart_command, None);
        // sync_nodes defaults to all-empty (populated from kernel app env at boot).
        assert!(cfg.sync_nodes.optional.is_empty());
        assert!(cfg.sync_nodes.mandatory.is_empty());
        assert_eq!(cfg.sync_nodes.timeout_ms, None);
        // Health probe is disabled by default.
        assert!(!cfg.health.enabled);
        assert_eq!(cfg.health.bind, None);
        // Release env vars default to None (not set in a bare process).
        assert_eq!(cfg.release.vsn, None);
        assert_eq!(cfg.release.root, None);
        assert_eq!(cfg.release.tmp, None);
        assert_eq!(cfg.release.prog, None);
    }

    // -- HEART_COMMAND env var (#h-2) ----------------------------------------

    #[test]
    fn heart_command_comes_from_env() {
        let env = EnvOverrides {
            heart_command: Some("/bin/sh restart.sh".to_owned()),
            ..EnvOverrides::default()
        };
        let cfg = resolve(
            &CliOverrides::default(),
            &env,
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert_eq!(cfg.heart_command.as_deref(), Some("/bin/sh restart.sh"));
    }

    #[test]
    fn heart_command_absent_when_env_not_set() {
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert_eq!(cfg.heart_command, None);
    }

    // -- [boot] start_apps (ADR 0012: controller knob removed) ---------------

    #[test]
    fn start_apps_empty_by_default() {
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert!(cfg.boot.start_apps.is_empty());
    }

    #[test]
    fn start_apps_come_from_file() {
        let parsed =
            DreamToml::parse("[boot]\nstart_apps = [\"kernel\", \"myapp\"]\n").expect("parses");
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &parsed,
            &VmFlags::default(),
        );
        assert_eq!(cfg.boot.start_apps, vec!["kernel", "myapp"]);
    }

    #[test]
    fn start_apps_parse_with_no_controller_field() {
        // ADR 0012: controller knob removed; start_apps still works.
        let parsed =
            DreamToml::parse("[boot]\nstart_apps = [\"dream_acceptance\"]\n").expect("parses");
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &parsed,
            &VmFlags::default(),
        );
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
    fn native_verified_against_parses_and_resolves() {
        let toml = r#"
            [native.verified_against]
            ex_tokenize = "1.3.0"
            acme_hsm = "0.9.2"
        "#;
        let parsed = DreamToml::parse(toml).expect("parses");
        assert_eq!(
            parsed
                .native
                .verified_against
                .get("ex_tokenize")
                .map(String::as_str),
            Some("1.3.0")
        );
        assert_eq!(
            parsed
                .native
                .verified_against
                .get("acme_hsm")
                .map(String::as_str),
            Some("0.9.2")
        );

        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &parsed,
            &VmFlags::default(),
        );
        assert_eq!(
            cfg.native
                .verified_against
                .get("ex_tokenize")
                .map(String::as_str),
            Some("1.3.0")
        );
    }

    #[test]
    fn native_unknown_key_is_a_loud_error() {
        // The [native] table split is strict too: only verified_against is a
        // runtime knob; the crate list belongs in dream.build.toml.
        let err = DreamToml::parse("[native]\ncrates = []\n").unwrap_err();
        assert!(matches!(err, ConfigError::Toml(_)));
    }

    #[test]
    fn native_empty_version_is_a_loud_error() {
        // A blank version silently defeats the drift check -- reject it loud.
        let err = DreamToml::parse("[native.verified_against]\nex_tokenize = \"\"\n").unwrap_err();
        assert!(matches!(err, ConfigError::BadVerifiedAgainst(_)));
    }

    #[test]
    fn native_absent_defaults_to_empty() {
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert!(cfg.native.verified_against.is_empty());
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
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &file,
            &VmFlags::default(),
        );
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
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &file,
            &VmFlags::default(),
        );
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
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &file,
            &VmFlags::default(),
        );
        assert_eq!(cfg.dist.tls.unwrap().verify, DistTlsVerify::ServerAuth);
    }

    #[test]
    fn no_dist_section_means_plaintext_dist() {
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &DreamToml::default(),
            &VmFlags::default(),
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
            &VmFlags::default(),
        );
        assert_eq!(cfg, VmConfig::default());
    }

    #[test]
    fn file_overrides_default() {
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &file_with_node_and_cookie(),
            &VmFlags::default(),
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
        let cfg = resolve(
            &CliOverrides::default(),
            &env,
            &file_with_node_and_cookie(),
            &VmFlags::default(),
        );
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
        let cfg = resolve(
            &cli,
            &env,
            &file_with_node_and_cookie(),
            &VmFlags::default(),
        );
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
        let cfg = resolve(&cli, &env, &file, &VmFlags::default());
        assert_eq!(cfg.node.as_deref(), Some("cli@host"));
        assert_eq!(cfg.cookie.as_deref(), Some("env_cookie"));
        assert_eq!(cfg.logging.level, "debug");
    }

    #[test]
    fn ring_capacity_comes_from_file_or_default() {
        let file = DreamToml::parse("[logging]\nring_capacity = 50\n").unwrap();
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &file,
            &VmFlags::default(),
        );
        assert_eq!(cfg.logging.ring_capacity, 50);
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert_eq!(cfg.logging.ring_capacity, 1024);
    }

    // -- [logging] file target + rotation (DREAM_LOG_FILE residuals) ----------

    #[test]
    fn log_file_resolves_from_the_file_rung() {
        let file = DreamToml::parse("[logging]\nfile = \"/var/log/dream/vm.log\"\n").unwrap();
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &file,
            &VmFlags::default(),
        );
        assert_eq!(
            cfg.logging.file,
            Some(PathBuf::from("/var/log/dream/vm.log"))
        );
        // No rotation knobs -> unbounded single file (the historical default).
        assert_eq!(cfg.logging.rotation, None);
    }

    #[test]
    fn dream_log_file_env_beats_the_file_rung() {
        // env > file, mirroring DREAM_LOG / DREAM_LOG_FORMAT precedence.
        let file = DreamToml::parse("[logging]\nfile = \"/etc/dream/file.log\"\n").unwrap();
        let env = EnvOverrides {
            log_file: Some(PathBuf::from("/run/dream/env.log")),
            ..EnvOverrides::default()
        };
        let cfg = resolve(&CliOverrides::default(), &env, &file, &VmFlags::default());
        assert_eq!(cfg.logging.file, Some(PathBuf::from("/run/dream/env.log")));
    }

    #[test]
    fn log_file_default_is_none_stdout() {
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert_eq!(cfg.logging.file, None, "no file rung -> stdout");
    }

    #[test]
    fn rotation_arms_only_when_both_knobs_are_positive() {
        let file = DreamToml::parse(
            "[logging]\nfile = \"vm.log\"\nmax_no_bytes = 1048576\nmax_no_files = 5\n",
        )
        .unwrap();
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &file,
            &VmFlags::default(),
        );
        assert_eq!(
            cfg.logging.rotation,
            Some(LogRotation {
                max_no_bytes: 1_048_576,
                max_no_files: 5,
            })
        );
    }

    #[test]
    fn half_specified_or_zero_rotation_is_off() {
        // Only max_no_bytes: rotation OFF (a half-spec must not silently bound).
        let file = DreamToml::parse("[logging]\nmax_no_bytes = 1048576\n").unwrap();
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &file,
            &VmFlags::default(),
        );
        assert_eq!(cfg.logging.rotation, None);

        // Both present but a zero: OFF (zero = unset, the resilience-cap stance).
        let file = DreamToml::parse("[logging]\nmax_no_bytes = 0\nmax_no_files = 5\n").unwrap();
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &file,
            &VmFlags::default(),
        );
        assert_eq!(cfg.logging.rotation, None);
    }

    #[test]
    fn parses_full_logging_section() {
        let toml = r#"
            [logging]
            level = "info"
            format = "json"
            file = "/var/log/dream/vm.log"
            max_no_bytes = 10485760
            max_no_files = 3
        "#;
        let parsed = DreamToml::parse(toml).expect("parses");
        assert_eq!(parsed.logging.format.as_deref(), Some("json"));
        assert_eq!(
            parsed.logging.file,
            Some(PathBuf::from("/var/log/dream/vm.log"))
        );
        assert_eq!(parsed.logging.max_no_bytes, Some(10_485_760));
        assert_eq!(parsed.logging.max_no_files, Some(3));
    }

    #[test]
    fn code_paths_come_from_file() {
        let file = DreamToml::parse("[code]\npaths = [\"a/ebin\", \"b/ebin\"]\n").unwrap();
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &file,
            &VmFlags::default(),
        );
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
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &file,
            &VmFlags::default(),
        );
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
            &VmFlags::default(),
        );
        assert!(cfg.cluster.seed_nodes.is_empty());
    }

    // -- EPMD address knob (#53) ---------------------------------------------

    #[test]
    fn epmd_address_parses_from_file() {
        let file = DreamToml::parse("[dist]\nepmd = \"127.0.0.1:9999\"\n").expect("parses");
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &file,
            &VmFlags::default(),
        );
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
        let cfg = resolve(&cli, &EnvOverrides::default(), &file, &VmFlags::default());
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

    // -- env var batch: ERL_CRASH_DUMP, ERL_EPMD_*, ERL_DIST_PORT, RELEASE_DISTRIBUTION --

    #[test]
    fn erl_crash_dump_env_overrides_file_path() {
        let env = EnvOverrides {
            erl_crash_dump: Some(PathBuf::from("/var/log/crash.dump")),
            ..EnvOverrides::default()
        };
        let file = DreamToml::parse("[crashdump]\npath = \"/old/path.dump\"\n").unwrap();
        let cfg = resolve(&CliOverrides::default(), &env, &file, &VmFlags::default());
        assert_eq!(
            cfg.crashdump.path,
            Some(PathBuf::from("/var/log/crash.dump"))
        );
    }

    #[test]
    fn erl_crash_dump_env_uses_file_when_env_absent() {
        let file = DreamToml::parse("[crashdump]\npath = \"/from/file.dump\"\n").unwrap();
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &file,
            &VmFlags::default(),
        );
        assert_eq!(cfg.crashdump.path, Some(PathBuf::from("/from/file.dump")));
    }

    #[test]
    fn epmd_address_env_overrides_file() {
        let env = EnvOverrides {
            epmd_address: Some("192.168.1.1:5555".to_owned()),
            ..EnvOverrides::default()
        };
        let file = DreamToml::parse("[dist]\nepmd = \"127.0.0.1:4369\"\n").unwrap();
        let cfg = resolve(&CliOverrides::default(), &env, &file, &VmFlags::default());
        assert_eq!(
            cfg.dist.epmd,
            Some("192.168.1.1:5555".parse::<SocketAddr>().unwrap())
        );
    }

    #[test]
    fn erl_dist_port_env_is_resolved() {
        let env = EnvOverrides {
            erl_dist_port: Some(4200),
            ..EnvOverrides::default()
        };
        let cfg = resolve(
            &CliOverrides::default(),
            &env,
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert_eq!(cfg.dist.erl_dist_port, Some(4200));
    }

    #[test]
    fn release_distribution_none_forces_non_distributed() {
        // RELEASE_DISTRIBUTION=none must suppress the node name even when
        // DREAM_NODE is set -- the mix release script explicitly opted out of
        // distribution.
        let env = EnvOverrides {
            node: Some("mynode@host".to_owned()),
            release_distribution: Some("none".to_owned()),
            ..EnvOverrides::default()
        };
        let cfg = resolve(
            &CliOverrides::default(),
            &env,
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert_eq!(
            cfg.node, None,
            "RELEASE_DISTRIBUTION=none must zero out the node name"
        );
    }

    #[test]
    fn release_distribution_name_preserves_node() {
        let env = EnvOverrides {
            node: Some("mynode@host".to_owned()),
            release_distribution: Some("name".to_owned()),
            ..EnvOverrides::default()
        };
        let cfg = resolve(
            &CliOverrides::default(),
            &env,
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert_eq!(cfg.node.as_deref(), Some("mynode@host"));
    }

    // -- health probe config (#h-77) ------------------------------------------

    #[test]
    fn health_disabled_by_default() {
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert!(!cfg.health.enabled, "health probe must be off by default");
        assert_eq!(cfg.health.bind, None);
    }

    #[test]
    fn health_enabled_from_file() {
        let file = DreamToml::parse("[health]\nenabled = true\n").expect("parses");
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &file,
            &VmFlags::default(),
        );
        assert!(cfg.health.enabled);
        // Default bind address when enabled and no explicit bind.
        assert_eq!(
            cfg.health.bind,
            Some("127.0.0.1:9090".parse::<SocketAddr>().unwrap())
        );
    }

    #[test]
    fn health_bind_from_file_overrides_default() {
        let file = DreamToml::parse("[health]\nenabled = true\nbind = \"0.0.0.0:8080\"\n")
            .expect("parses");
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &file,
            &VmFlags::default(),
        );
        assert!(cfg.health.enabled);
        assert_eq!(
            cfg.health.bind,
            Some("0.0.0.0:8080".parse::<SocketAddr>().unwrap())
        );
    }

    #[test]
    fn health_bind_env_implies_enabled() {
        let env = EnvOverrides {
            health_bind: Some("127.0.0.1:9091".to_owned()),
            ..EnvOverrides::default()
        };
        let cfg = resolve(
            &CliOverrides::default(),
            &env,
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert!(cfg.health.enabled, "DREAM_HEALTH_BIND implies enabled");
        assert_eq!(
            cfg.health.bind,
            Some("127.0.0.1:9091".parse::<SocketAddr>().unwrap())
        );
    }

    #[test]
    fn health_bind_env_beats_file_bind() {
        let file = DreamToml::parse("[health]\nenabled = true\nbind = \"127.0.0.1:9090\"\n")
            .expect("parses");
        let env = EnvOverrides {
            health_bind: Some("0.0.0.0:9091".to_owned()),
            ..EnvOverrides::default()
        };
        let cfg = resolve(&CliOverrides::default(), &env, &file, &VmFlags::default());
        assert_eq!(
            cfg.health.bind,
            Some("0.0.0.0:9091".parse::<SocketAddr>().unwrap()),
            "env DREAM_HEALTH_BIND must beat the file bind"
        );
    }

    #[test]
    fn health_bind_cli_implies_enabled() {
        // --healthz-addr alone is enough to enable the probe.
        let cli = CliOverrides {
            health_bind: Some("127.0.0.1:9092".to_owned()),
            ..CliOverrides::default()
        };
        let cfg = resolve(
            &cli,
            &EnvOverrides::default(),
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert!(cfg.health.enabled, "--healthz-addr must imply enabled");
        assert_eq!(
            cfg.health.bind,
            Some("127.0.0.1:9092".parse::<SocketAddr>().unwrap())
        );
    }

    #[test]
    fn health_bind_cli_beats_env_and_file() {
        // CLI rung is highest-precedence for the health probe bind address.
        let cli = CliOverrides {
            health_bind: Some("127.0.0.1:9999".to_owned()),
            ..CliOverrides::default()
        };
        let env = EnvOverrides {
            health_bind: Some("0.0.0.0:9091".to_owned()),
            ..EnvOverrides::default()
        };
        let file = DreamToml::parse("[health]\nenabled = true\nbind = \"0.0.0.0:8080\"\n")
            .expect("parses");
        let cfg = resolve(&cli, &env, &file, &VmFlags::default());
        assert_eq!(
            cfg.health.bind,
            Some("127.0.0.1:9999".parse::<SocketAddr>().unwrap()),
            "--healthz-addr (CLI) must beat DREAM_HEALTH_BIND and [health] bind"
        );
    }

    #[test]
    fn health_probe_disabled_when_no_source_set() {
        // No CLI flag, no env var, no file config -> probe is off.
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert!(!cfg.health.enabled);
        assert_eq!(cfg.health.bind, None);
    }

    // -- [security] cookie_mode (#69) ----------------------------------------

    #[test]
    fn cookie_mode_default_is_auto_mint() {
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert_eq!(cfg.security.cookie_mode, CookieMode::AutoMint);
    }

    #[test]
    fn cookie_mode_parses_all_variants() {
        assert_eq!(
            CookieMode::parse_mode("auto_mint"),
            Some(CookieMode::AutoMint)
        );
        assert_eq!(
            CookieMode::parse_mode("warn_if_missing"),
            Some(CookieMode::WarnIfMissing)
        );
        assert_eq!(
            CookieMode::parse_mode("fail_if_missing"),
            Some(CookieMode::FailIfMissing)
        );
        assert_eq!(CookieMode::parse_mode("unknown"), None);
        assert_eq!(CookieMode::parse_mode(""), None);
    }

    #[test]
    fn cookie_mode_as_str_round_trips() {
        for mode in [
            CookieMode::AutoMint,
            CookieMode::WarnIfMissing,
            CookieMode::FailIfMissing,
        ] {
            assert_eq!(CookieMode::parse_mode(mode.as_str()), Some(mode));
        }
    }

    #[test]
    fn cookie_mode_from_file_rung() {
        let file =
            DreamToml::parse("[security]\ncookie_mode = \"warn_if_missing\"\n").expect("parses");
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &file,
            &VmFlags::default(),
        );
        assert_eq!(cfg.security.cookie_mode, CookieMode::WarnIfMissing);
    }

    #[test]
    fn cookie_mode_fail_if_missing_from_file() {
        let file =
            DreamToml::parse("[security]\ncookie_mode = \"fail_if_missing\"\n").expect("parses");
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &file,
            &VmFlags::default(),
        );
        assert_eq!(cfg.security.cookie_mode, CookieMode::FailIfMissing);
    }

    #[test]
    fn cookie_mode_from_env_rung_beats_file() {
        let file =
            DreamToml::parse("[security]\ncookie_mode = \"fail_if_missing\"\n").expect("parses");
        let env = EnvOverrides {
            cookie_mode: Some(CookieMode::WarnIfMissing),
            ..EnvOverrides::default()
        };
        let cfg = resolve(&CliOverrides::default(), &env, &file, &VmFlags::default());
        // env wins over file
        assert_eq!(cfg.security.cookie_mode, CookieMode::WarnIfMissing);
    }

    #[test]
    fn cookie_mode_env_absent_falls_back_to_file() {
        let file =
            DreamToml::parse("[security]\ncookie_mode = \"fail_if_missing\"\n").expect("parses");
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &file,
            &VmFlags::default(),
        );
        assert_eq!(cfg.security.cookie_mode, CookieMode::FailIfMissing);
    }

    #[test]
    fn cookie_mode_unknown_in_file_is_a_loud_error() {
        let err = DreamToml::parse("[security]\ncookie_mode = \"launch_missiles\"\n").unwrap_err();
        assert!(
            matches!(err, ConfigError::BadCookieMode(ref v) if v == "launch_missiles"),
            "expected BadCookieMode, got {err:?}"
        );
    }

    // -- [dist] epmd_mode (CB-5) ---------------------------------------------

    #[test]
    fn epmd_mode_default_is_auto() {
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert_eq!(cfg.dist.epmd_mode, EpmdMode::Auto);
    }

    #[test]
    fn epmd_mode_parse_round_trips() {
        for mode in [EpmdMode::Auto, EpmdMode::Embedded, EpmdMode::External] {
            assert_eq!(EpmdMode::parse_mode(mode.as_str()), Some(mode));
        }
        assert_eq!(EpmdMode::parse_mode("nonsense"), None);
        assert_eq!(EpmdMode::parse_mode(""), None);
    }

    #[test]
    fn epmd_mode_from_file_rung() {
        let file = DreamToml::parse("[dist]\nepmd_mode = \"embedded\"\n").expect("parses");
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &file,
            &VmFlags::default(),
        );
        assert_eq!(cfg.dist.epmd_mode, EpmdMode::Embedded);
    }

    #[test]
    fn epmd_mode_env_beats_file() {
        let file = DreamToml::parse("[dist]\nepmd_mode = \"embedded\"\n").expect("parses");
        let env = EnvOverrides {
            epmd_mode: Some(EpmdMode::External),
            ..EnvOverrides::default()
        };
        let cfg = resolve(&CliOverrides::default(), &env, &file, &VmFlags::default());
        assert_eq!(cfg.dist.epmd_mode, EpmdMode::External);
    }

    #[test]
    fn epmd_mode_cli_beats_env_and_file() {
        let file = DreamToml::parse("[dist]\nepmd_mode = \"embedded\"\n").expect("parses");
        let env = EnvOverrides {
            epmd_mode: Some(EpmdMode::External),
            ..EnvOverrides::default()
        };
        let cli = CliOverrides {
            epmd_mode: Some(EpmdMode::Auto),
            ..CliOverrides::default()
        };
        let cfg = resolve(&cli, &env, &file, &VmFlags::default());
        assert_eq!(cfg.dist.epmd_mode, EpmdMode::Auto);
    }

    #[test]
    fn epmd_mode_unknown_in_file_is_a_loud_error() {
        let err = DreamToml::parse("[dist]\nepmd_mode = \"telepathy\"\n").unwrap_err();
        assert!(
            matches!(err, ConfigError::BadEpmdMode(ref v) if v == "telepathy"),
            "expected BadEpmdMode, got {err:?}"
        );
    }

    #[test]
    fn health_malformed_env_bind_falls_back_to_file_bind() {
        // A malformed DREAM_HEALTH_BIND must not crash the daemon; it is
        // silently dropped and the file bind (or default) is used instead.
        let file = DreamToml::parse("[health]\nenabled = true\nbind = \"127.0.0.1:9090\"\n")
            .expect("parses");
        let env = EnvOverrides {
            health_bind: Some("not-an-address".to_owned()),
            ..EnvOverrides::default()
        };
        let cfg = resolve(&CliOverrides::default(), &env, &file, &VmFlags::default());
        // Still enabled (file says so), and the file bind is used.
        assert!(cfg.health.enabled);
        assert_eq!(
            cfg.health.bind,
            Some("127.0.0.1:9090".parse::<SocketAddr>().unwrap())
        );
    }

    #[test]
    fn security_section_absent_is_default() {
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &DreamToml::parse("").unwrap(),
            &VmFlags::default(),
        );
        assert_eq!(cfg.security.cookie_mode, CookieMode::AutoMint);
    }

    // -- VmFlags -> SchedulerConfig wiring (#98) --------------------------------

    #[test]
    fn vm_flags_plus_p_wires_to_scheduler_max_processes() {
        let flags = VmFlags {
            max_processes: Some(524_288),
            ..VmFlags::default()
        };
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &DreamToml::default(),
            &flags,
        );
        assert_eq!(cfg.scheduler.max_processes, Some(524_288));
    }

    #[test]
    fn vm_flags_plus_p_invalid_does_not_set_max_processes() {
        // When +P is absent, max_processes stays None (file-level default also None).
        let flags = VmFlags::default();
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &DreamToml::default(),
            &flags,
        );
        assert_eq!(cfg.scheduler.max_processes, None);
    }

    #[test]
    fn vm_flags_plus_e_wires_to_scheduler_max_ets_tables() {
        let flags = VmFlags {
            max_tables: Some(65_536),
            ..VmFlags::default()
        };
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &DreamToml::default(),
            &flags,
        );
        assert_eq!(cfg.scheduler.max_ets_tables, Some(65_536));
    }

    #[test]
    fn vm_flags_plus_e_absent_max_ets_tables_is_none() {
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert_eq!(cfg.scheduler.max_ets_tables, None);
    }

    #[test]
    fn vm_flags_plus_s_wires_to_scheduler_count() {
        let flags = VmFlags {
            schedulers: Some(4),
            schedulers_online: Some(2),
            ..VmFlags::default()
        };
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &DreamToml::default(),
            &flags,
        );
        assert_eq!(cfg.scheduler.scheduler_count, Some(4));
        assert_eq!(cfg.scheduler.scheduler_online_count, Some(2));
    }

    #[test]
    fn dream_toml_scheduler_count_is_the_plus_s_fallback() {
        let file = DreamToml::parse("[scheduler]\nschedulers = 6\n").unwrap();
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &file,
            &VmFlags::default(),
        );
        assert_eq!(cfg.scheduler.scheduler_count, Some(6));
        assert_eq!(cfg.scheduler.scheduler_online_count, None);
    }

    #[test]
    fn vm_flags_plus_k_true_wires_to_kernel_poll() {
        let flags = VmFlags {
            kernel_poll: Some(true),
            ..VmFlags::default()
        };
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &DreamToml::default(),
            &flags,
        );
        assert_eq!(cfg.scheduler.kernel_poll, Some(true));
    }

    #[test]
    fn vm_flags_plus_k_false_wires_to_kernel_poll() {
        let flags = VmFlags {
            kernel_poll: Some(false),
            ..VmFlags::default()
        };
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &DreamToml::default(),
            &flags,
        );
        assert_eq!(cfg.scheduler.kernel_poll, Some(false));
    }

    #[test]
    fn vm_flags_plus_k_absent_kernel_poll_is_none() {
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert_eq!(cfg.scheduler.kernel_poll, None);
    }

    #[test]
    fn vm_flags_plus_stbt_spread_wires_to_scheduler_bind_type() {
        let flags = VmFlags {
            scheduler_bind_type: Some(SchedulerBindType::Spread),
            ..VmFlags::default()
        };
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &DreamToml::default(),
            &flags,
        );
        assert_eq!(
            cfg.scheduler.scheduler_bind_type,
            Some(SchedulerBindType::Spread)
        );
    }

    #[test]
    fn vm_flags_plus_stbt_absent_scheduler_bind_type_is_none() {
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert_eq!(cfg.scheduler.scheduler_bind_type, None);
    }

    #[test]
    fn dream_toml_max_processes_wires_when_no_vm_flags() {
        // File-rung max_processes without vm.args override.
        let file = DreamToml::parse("[scheduler]\nmax_processes = 131072\n").expect("parses");
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &file,
            &VmFlags::default(),
        );
        assert_eq!(cfg.scheduler.max_processes, Some(131_072));
    }

    #[test]
    fn vm_flags_beats_dream_toml_for_max_processes() {
        // vm.args +P (CLI rung) wins over dream.toml [scheduler] max_processes.
        let file = DreamToml::parse("[scheduler]\nmax_processes = 131072\n").expect("parses");
        let flags = VmFlags {
            max_processes: Some(524_288),
            ..VmFlags::default()
        };
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &file,
            &flags,
        );
        assert_eq!(cfg.scheduler.max_processes, Some(524_288));
    }

    // -- M2: [resilience] max_message_queue_len round-trip ---------------------

    #[test]
    fn resilience_max_message_queue_len_absent_resolves_none() {
        // No [resilience] section: the cap defaults OFF (None).
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert_eq!(cfg.scheduler.max_message_queue_len, None);
    }

    #[test]
    fn resilience_max_message_queue_len_zero_normalises_to_none() {
        // The `0` sentinel means OFF, indistinguishable from an absent key.
        let file = DreamToml::parse("[resilience]\nmax_message_queue_len = 0\n").expect("parses");
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &file,
            &VmFlags::default(),
        );
        assert_eq!(cfg.scheduler.max_message_queue_len, None);
    }

    #[test]
    fn resilience_max_message_queue_len_positive_resolves_some() {
        // A non-zero value arms the cap.
        let file =
            DreamToml::parse("[resilience]\nmax_message_queue_len = 100000\n").expect("parses");
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &file,
            &VmFlags::default(),
        );
        assert_eq!(cfg.scheduler.max_message_queue_len, Some(100_000));
    }

    // -- M5: [resilience] max_signal_queue_len round-trip ----------------------

    #[test]
    fn resilience_max_signal_queue_len_absent_resolves_none() {
        // No [resilience] section: the signal-queue cap defaults OFF (None).
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert_eq!(cfg.scheduler.max_signal_queue_len, None);
    }

    #[test]
    fn resilience_max_signal_queue_len_zero_normalises_to_none() {
        // The `0` sentinel means OFF, indistinguishable from an absent key.
        let file = DreamToml::parse("[resilience]\nmax_signal_queue_len = 0\n").expect("parses");
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &file,
            &VmFlags::default(),
        );
        assert_eq!(cfg.scheduler.max_signal_queue_len, None);
    }

    #[test]
    fn resilience_max_signal_queue_len_positive_resolves_some() {
        // A non-zero value arms the cap.
        let file =
            DreamToml::parse("[resilience]\nmax_signal_queue_len = 50000\n").expect("parses");
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &file,
            &VmFlags::default(),
        );
        assert_eq!(cfg.scheduler.max_signal_queue_len, Some(50_000));
    }

    #[test]
    fn resilience_both_caps_resolve_independently() {
        // The mailbox cap and the signal-queue cap are independent knobs in the
        // same [resilience] table -- proof they compose at the config rung.
        let file = DreamToml::parse(
            "[resilience]\nmax_message_queue_len = 100000\nmax_signal_queue_len = 20000\n",
        )
        .expect("parses");
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &file,
            &VmFlags::default(),
        );
        assert_eq!(cfg.scheduler.max_message_queue_len, Some(100_000));
        assert_eq!(cfg.scheduler.max_signal_queue_len, Some(20_000));
    }

    // -- RELEASE_VSN / RELEASE_ROOT / RELEASE_TMP / RELEASE_PROG (#102) --------

    #[test]
    fn release_vsn_present_populates_config() {
        let env = EnvOverrides {
            release_vsn: Some("1.2.3".to_owned()),
            ..EnvOverrides::default()
        };
        let cfg = resolve(
            &CliOverrides::default(),
            &env,
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert_eq!(cfg.release.vsn.as_deref(), Some("1.2.3"));
    }

    #[test]
    fn release_vsn_absent_is_none() {
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert_eq!(cfg.release.vsn, None);
    }

    #[test]
    fn release_root_present_populates_config() {
        let env = EnvOverrides {
            release_root: Some("/opt/myapp".to_owned()),
            ..EnvOverrides::default()
        };
        let cfg = resolve(
            &CliOverrides::default(),
            &env,
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert_eq!(cfg.release.root.as_deref(), Some("/opt/myapp"));
    }

    #[test]
    fn release_root_absent_is_none() {
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert_eq!(cfg.release.root, None);
    }

    #[test]
    fn release_tmp_present_populates_config() {
        let env = EnvOverrides {
            release_tmp: Some("/opt/myapp/tmp".to_owned()),
            ..EnvOverrides::default()
        };
        let cfg = resolve(
            &CliOverrides::default(),
            &env,
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert_eq!(cfg.release.tmp.as_deref(), Some("/opt/myapp/tmp"));
    }

    #[test]
    fn release_tmp_absent_is_none() {
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert_eq!(cfg.release.tmp, None);
    }

    #[test]
    fn release_prog_present_populates_config() {
        let env = EnvOverrides {
            release_prog: Some("myapp".to_owned()),
            ..EnvOverrides::default()
        };
        let cfg = resolve(
            &CliOverrides::default(),
            &env,
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert_eq!(cfg.release.prog.as_deref(), Some("myapp"));
    }

    #[test]
    fn release_prog_absent_is_none() {
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert_eq!(cfg.release.prog, None);
    }

    #[test]
    fn all_release_fields_set_together() {
        // A full release environment: all four vars present simultaneously.
        let env = EnvOverrides {
            release_vsn: Some("2.0.0".to_owned()),
            release_root: Some("/srv/myapp-2.0.0".to_owned()),
            release_tmp: Some("/tmp/myapp".to_owned()),
            release_prog: Some("myapp".to_owned()),
            ..EnvOverrides::default()
        };
        let cfg = resolve(
            &CliOverrides::default(),
            &env,
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert_eq!(cfg.release.vsn.as_deref(), Some("2.0.0"));
        assert_eq!(cfg.release.root.as_deref(), Some("/srv/myapp-2.0.0"));
        assert_eq!(cfg.release.tmp.as_deref(), Some("/tmp/myapp"));
        assert_eq!(cfg.release.prog.as_deref(), Some("myapp"));
    }

    // -- BootMode (#104) --------------------------------------------------------

    #[test]
    fn boot_mode_default_is_interactive() {
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert_eq!(cfg.boot.boot_mode, BootMode::Interactive);
    }

    #[test]
    fn boot_mode_interactive_from_cli_rung() {
        let cli = CliOverrides {
            boot_mode: Some(BootMode::Interactive),
            ..CliOverrides::default()
        };
        let cfg = resolve(
            &cli,
            &EnvOverrides::default(),
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert_eq!(cfg.boot.boot_mode, BootMode::Interactive);
    }

    #[test]
    fn boot_mode_embedded_from_cli_rung() {
        let cli = CliOverrides {
            boot_mode: Some(BootMode::Embedded),
            ..CliOverrides::default()
        };
        let cfg = resolve(
            &cli,
            &EnvOverrides::default(),
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert_eq!(cfg.boot.boot_mode, BootMode::Embedded);
    }

    #[test]
    fn boot_mode_parse_all_variants() {
        assert_eq!(BootMode::parse("interactive"), Some(BootMode::Interactive));
        assert_eq!(BootMode::parse("embedded"), Some(BootMode::Embedded));
        // OTP's kernel.erl still recognises `-mode minimal`; DREAM must accept
        // it rather than reject a release vm.args that OTP starts.
        assert_eq!(BootMode::parse("minimal"), Some(BootMode::Minimal));
        assert_eq!(BootMode::parse("unknown"), None);
        assert_eq!(BootMode::parse(""), None);
    }

    #[test]
    fn boot_mode_as_str_round_trips() {
        for mode in [BootMode::Interactive, BootMode::Embedded, BootMode::Minimal] {
            assert_eq!(BootMode::parse(mode.as_str()), Some(mode));
        }
    }

    // -- [tls] stapling knob ---------------------------------------------------

    #[test]
    fn tls_stapling_true_parses_and_resolves() {
        let toml = "[tls]\nstapling = true\n";
        let file = DreamToml::parse(toml).expect("parses");
        assert!(file.tls.stapling, "file-rung stapling should be true");
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &file,
            &VmFlags::default(),
        );
        assert!(
            cfg.tls.stapling,
            "resolved TlsConfig::stapling should be true"
        );
    }

    #[test]
    fn tls_stapling_defaults_to_false_when_absent() {
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert!(!cfg.tls.stapling, "stapling must default to false");
    }
}
