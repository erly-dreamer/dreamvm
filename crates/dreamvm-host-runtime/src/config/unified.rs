#![forbid(unsafe_code)]
//! Unified `dreamvm.toml` schema, `[profiles.<name>]` & `[targets.<target>]` overlays,
//! deterministic 8-rung precedence resolution with per-field provenance, effective JSON/table
//! formatting (`dreamvm config {check,effective}`), and starter generation (`dreamvm init`).
//!
//! Rust crate dependencies live exclusively in `Cargo.toml` and `Cargo.lock`; BEAM package
//! dependencies live in `mix.exs`, `gleam.toml`, or `rebar.config`. The `[rust]` section of
//! `dreamvm.toml` configures only how DREAM invokes Cargo.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt::{self, Write as _};
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use serde::de::{self, Deserializer, Visitor};
use unicode_width::UnicodeWidthStr as _;

use super::vm_config::{
    BootConfig, BootMode, ClusterConfig, CookieMode, CookieSource, CrashdumpConfig,
    CrashdumpFormat, DistConfig, DistTlsParams, DistTlsVerify, EpmdMode, HealthConfig, LogRotation,
    LoggingConfig, NodeNameMode, ReleaseConfig, SchedulerConfig, SchedulerCountOp, SecurityConfig,
    SlicePolicyConfig, VmConfig, VmFlags, name_domain_forced_by, substitute_env_vars,
};

// ---------------------------------------------------------------------------
// Validation bounds & defaults
// ---------------------------------------------------------------------------

const MIN_PROCESS_LIMIT: usize = 1_024;
const MAX_PROCESS_LIMIT: usize = 134_217_727;
const DEFAULT_MAX_PROCESSES: usize = 1_048_576;

const MIN_ATOM_LIMIT: usize = 8_192;
const MAX_ATOM_LIMIT: usize = 2_147_483_647;
const DEFAULT_MAX_ATOMS: usize = 1_048_576;

const MAX_ETS_LIMIT: usize = 2_147_483_647;
const DEFAULT_MAX_ETS_TABLES: usize = 65_536;

const MIN_PORT_LIMIT: usize = 1_024;
const MAX_PORT_LIMIT: usize = 134_217_727;
const DEFAULT_MAX_PORTS: usize = 65_536;

pub(crate) const MAX_SCHEDULER_THREADS: usize = 1_024;
const DEFAULT_DIRTY_IO_SCHEDULERS: usize = 10;
/// Default number of async worker threads for the Tokio runtime.
pub const DEFAULT_ASYNC_THREADS: usize = 4;
const DEFAULT_SHUTDOWN_TIMEOUT_MS: u64 = 10_000;
const DEFAULT_NET_TICKTIME_MS: u64 = 60_000;
const DEFAULT_LOG_RING_CAPACITY: usize = 1_024;
const DEFAULT_EPMD_PORT: u16 = 4_369;
const MAX_LOG_RING_CAPACITY: usize = 1 << 20;

const VALID_LOG_LEVELS: &[&str] = &[
    "emergency",
    "alert",
    "critical",
    "error",
    "warning",
    "notice",
    "info",
    "debug",
    "all",
    "none",
];

// ---------------------------------------------------------------------------
// Human-friendly ByteSize ("2GiB", "50MiB", 4096) & DurationSpec ("10s", "500ms")
// ---------------------------------------------------------------------------

/// Byte count parsed from either an unsigned integer or a human-unit string (`"2GiB"`, `"50MiB"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct ByteSize(pub u64);

impl ByteSize {
    /// Parse a human-friendly byte quantity (`"2GiB"`, `"50MiB"`, `"64KiB"`, `"10MB"`, `"4096"`).
    ///
    /// Underscores in the numeric part are stripped before parsing, so
    /// `"1_000_000"` and `"2_GiB"` parse like their plain forms.
    ///
    /// # Errors
    ///
    /// Returns an error message when `raw` is empty, contains a malformed number or unknown unit,
    /// or overflows `u64`.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("empty byte size".to_owned());
        }
        let split_at = trimmed
            .find(|c: char| !c.is_ascii_digit() && c != '_')
            .unwrap_or(trimmed.len());
        let num_part: String = trimmed[..split_at].chars().filter(|&c| c != '_').collect();
        if num_part.is_empty() {
            return Err(format!("invalid byte size `{raw}`"));
        }
        let base: u64 = num_part
            .parse()
            .map_err(|_| format!("invalid byte count in `{raw}`"))?;
        let unit = trimmed[split_at..].trim();
        let mult: u64 = match unit {
            "" | "B" | "b" => 1,
            "KiB" | "kib" => 1024,
            "MiB" | "mib" => 1024_u64.pow(2),
            "GiB" | "gib" => 1024_u64.pow(3),
            "TiB" | "tib" => 1024_u64.pow(4),
            "KB" | "kb" | "K" | "k" => 1_000,
            "MB" | "mb" | "M" | "m" => 1_000_u64.pow(2),
            "GB" | "gb" | "G" | "g" => 1_000_u64.pow(3),
            "TB" | "tb" | "T" | "t" => 1_000_u64.pow(4),
            _ => return Err(format!("unknown byte unit `{unit}` in `{raw}`")),
        };
        let bytes = base
            .checked_mul(mult)
            .ok_or_else(|| format!("byte size `{raw}` overflows u64"))?;
        Ok(Self(bytes))
    }

    /// Return the exact byte count.
    #[must_use]
    pub const fn as_bytes(self) -> u64 {
        self.0
    }
}

impl fmt::Display for ByteSize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let b = self.0;
        const GIB: u64 = 1024 * 1024 * 1024;
        const MIB: u64 = 1024 * 1024;
        const KIB: u64 = 1024;
        if b > 0 && b.is_multiple_of(GIB) {
            write!(f, "{}GiB", b / GIB)
        } else if b > 0 && b.is_multiple_of(MIB) {
            write!(f, "{}MiB", b / MIB)
        } else if b > 0 && b.is_multiple_of(KIB) {
            write!(f, "{}KiB", b / KIB)
        } else {
            write!(f, "{b}")
        }
    }
}

impl<'de> Deserialize<'de> for ByteSize {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ByteSizeVisitor;
        impl Visitor<'_> for ByteSizeVisitor {
            type Value = ByteSize;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a non-negative byte integer or human unit string such as \"2GiB\" or \"50MiB\"")
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(ByteSize(v))
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
                u64::try_from(v)
                    .map(ByteSize)
                    .map_err(|_| E::custom(format!("negative byte size `{v}`")))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                ByteSize::parse(v).map_err(E::custom)
            }
        }
        deserializer.deserialize_any(ByteSizeVisitor)
    }
}

/// Duration parsed from either integer seconds or a unit-suffixed string (`"10s"`, `"500ms"`, `"2m"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct DurationSpec(pub Duration);

impl DurationSpec {
    /// Construct from milliseconds.
    #[must_use]
    pub const fn from_millis(ms: u64) -> Self {
        Self(Duration::from_millis(ms))
    }

    /// Parse `"10s"`, `"500ms"`, `"2m"`, `"1h"`, or integer seconds `"30"`.
    ///
    /// Like [`ByteSize::parse`], underscores in the numeric part are stripped
    /// before parsing (`"1_000ms"`).
    ///
    /// # Errors
    ///
    /// Returns an error message when `raw` is empty, malformed, uses an unknown unit, or overflows.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("empty duration".to_owned());
        }
        let split_at = trimmed
            .find(|c: char| !c.is_ascii_digit() && c != '_')
            .unwrap_or(trimmed.len());
        let num_part: String = trimmed[..split_at].chars().filter(|&c| c != '_').collect();
        if num_part.is_empty() {
            return Err(format!("invalid duration `{raw}`"));
        }
        let n: u64 = num_part
            .parse()
            .map_err(|_| format!("invalid duration number in `{raw}`"))?;
        let unit = trimmed[split_at..].trim();
        let ms = match unit {
            "ms" => n,
            "" | "s" => n
                .checked_mul(1_000)
                .ok_or_else(|| format!("duration `{raw}` overflows"))?,
            "m" => n
                .checked_mul(60_000)
                .ok_or_else(|| format!("duration `{raw}` overflows"))?,
            "h" => n
                .checked_mul(3_600_000)
                .ok_or_else(|| format!("duration `{raw}` overflows"))?,
            _ => return Err(format!("unknown duration unit `{unit}` in `{raw}`")),
        };
        Ok(Self(Duration::from_millis(ms)))
    }

    /// Underlying `std::time::Duration`.
    #[must_use]
    pub const fn as_duration(self) -> Duration {
        self.0
    }

    /// Whole milliseconds, saturating at `u64::MAX` for a [`Duration`] longer
    /// than that many milliseconds (a value no setting can usefully exceed).
    #[must_use]
    pub const fn as_millis(self) -> u64 {
        let ms = self.0.as_millis();
        if ms > u64::MAX as u128 {
            u64::MAX
        } else {
            ms as u64
        }
    }
}

impl fmt::Display for DurationSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ms = self.as_millis();
        if ms > 0 && ms.is_multiple_of(1_000) {
            write!(f, "{}s", ms / 1_000)
        } else {
            write!(f, "{ms}ms")
        }
    }
}

impl<'de> Deserialize<'de> for DurationSpec {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct DurVisitor;
        impl Visitor<'_> for DurVisitor {
            type Value = DurationSpec;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("integer seconds or duration string such as \"10s\" or \"500ms\"")
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                v.checked_mul(1_000)
                    .map(DurationSpec::from_millis)
                    .ok_or_else(|| E::custom("duration overflows"))
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
                let secs =
                    u64::try_from(v).map_err(|_| E::custom(format!("negative duration `{v}`")))?;
                secs.checked_mul(1_000)
                    .map(DurationSpec::from_millis)
                    .ok_or_else(|| E::custom("duration overflows"))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                DurationSpec::parse(v).map_err(E::custom)
            }
        }
        deserializer.deserialize_any(DurVisitor)
    }
}

// ---------------------------------------------------------------------------
// Strongly-typed schema enums
// ---------------------------------------------------------------------------

/// Runtime boot level under `[project] runtime`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProjectRuntime {
    /// Pure Rust actor runtime without BEAM bytecode boot.
    None,
    /// Minimal `kernel` + `stdlib` BEAM boot.
    Minimal,
    /// Standard OTP application boot.
    #[default]
    Otp,
    /// OTP + Elixir application boot.
    Elixir,
}

impl ProjectRuntime {
    /// Canonical TOML string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Minimal => "minimal",
            Self::Otp => "otp",
            Self::Elixir => "elixir",
        }
    }
}

/// BEAM build-tool integration kind under `[project.beam] kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BeamProjectKind {
    /// Elixir Mix (`mix.exs`).
    Mix,
    /// Gleam (`gleam.toml`).
    Gleam,
    /// Erlang rebar3 (`rebar.config`).
    Rebar3,
}

impl BeamProjectKind {
    /// Canonical TOML string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mix => "mix",
            Self::Gleam => "gleam",
            Self::Rebar3 => "rebar3",
        }
    }
}

/// Cargo driver tool under `[rust] build_tool`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RustBuildTool {
    /// Standard `cargo`.
    #[default]
    Cargo,
    /// `cargo-zigbuild` cross-linker.
    Zigbuild,
    /// Containerized `cross`.
    Cross,
}

impl RustBuildTool {
    /// Canonical TOML string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cargo => "cargo",
            Self::Zigbuild => "zigbuild",
            Self::Cross => "cross",
        }
    }
}

/// Code-generation policy under `[build] codegen`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BuildCodegen {
    /// Runtime Tier-1/Tier-2 Cranelift JIT.
    #[default]
    Jit,
    /// Precompiled AOT `.text` plus open dynamic code reload.
    Aot,
    /// Precompiled AOT `.text` with zero runtime JIT/Cranelift/`PROT_EXEC` (iOS, tvOS, edge).
    AotOnly,
    /// Closed-world direct `call rel32` AOT (hot code reload disabled).
    AotClosed,
}

impl BuildCodegen {
    /// Canonical TOML string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Jit => "jit",
            Self::Aot => "aot",
            Self::AotOnly => "aot-only",
            Self::AotClosed => "aot-closed",
        }
    }
}

/// Whole-program reachability pruning policy under `[build] shake`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TreeShakeMode {
    /// Keep all bundled modules intact.
    #[default]
    None,
    /// Prune unreachable modules.
    Modules,
    /// Prune unreachable modules and strip non-runtime debug and documentation
    /// chunks (`Abst`, `Docs`, `ExDc`, and non-macro `Dbgi`), keeping `Code`
    /// and `LitT` whole.
    Deep,
}

impl TreeShakeMode {
    /// Canonical TOML string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Modules => "modules",
            Self::Deep => "deep",
        }
    }
}

/// Global backing allocator selected for assembled binaries under `[build] allocator`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BuildAllocator {
    /// `jemalloc` (server default).
    #[default]
    Jemalloc,
    /// `mimalloc` (compile-heavy opt-in).
    Mimalloc,
    /// Host OS `System` allocator (mobile, `wasm32`, minimal binaries).
    System,
}

impl BuildAllocator {
    /// Canonical TOML string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Jemalloc => "jemalloc",
            Self::Mimalloc => "mimalloc",
            Self::System => "system",
        }
    }
}

/// EPMD discovery policy under `[node] epmd_mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnifiedEpmdMode {
    /// Bind embedded EPMD when free, otherwise connect to running external EPMD.
    #[default]
    Auto,
    /// Always bind embedded in-process EPMD.
    Embedded,
    /// Require an external EPMD daemon.
    External,
    /// Bind an isolated private EPMD instance.
    Private,
    /// EPMD-less static port / custom discovery.
    None,
}

impl UnifiedEpmdMode {
    /// Parse a string representation.
    #[must_use]
    pub fn parse_mode(s: &str) -> Option<Self> {
        match s {
            "auto" => Some(Self::Auto),
            "embedded" => Some(Self::Embedded),
            "external" => Some(Self::External),
            "private" => Some(Self::Private),
            "none" => Some(Self::None),
            _ => None,
        }
    }

    /// Canonical TOML string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Embedded => "embedded",
            Self::External => "external",
            Self::Private => "private",
            Self::None => "none",
        }
    }

    /// Project onto `VmConfig`'s [`EpmdMode`].
    #[must_use]
    pub const fn to_legacy_epmd_mode(self) -> EpmdMode {
        match self {
            Self::Auto => EpmdMode::Auto,
            Self::Embedded => EpmdMode::Embedded,
            Self::External => EpmdMode::External,
            Self::Private => EpmdMode::Private,
            Self::None => EpmdMode::None,
        }
    }
}

/// Distribution wire transport under `[node] transport`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DistTransport {
    /// Plaintext TCP Erlang distribution (`inet_tcp_dist`).
    #[default]
    Tcp,
    /// Mutual/server TLS Erlang distribution (`inet_tls_dist`).
    Tls,
    /// Multi-stream QUIC Erlang distribution (`inet_quic_dist`).
    Quic,
}

impl DistTransport {
    /// Canonical TOML string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tcp => "tcp",
            Self::Tls => "tls",
            Self::Quic => "quic",
        }
    }
}

/// Cluster mesh topology under `[node] topology`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ClusterTopology {
    /// Standard full-mesh Erlang distribution.
    #[default]
    #[serde(alias = "full_mesh")]
    FullMesh,
    /// Hub-and-worker tiered topology (`O(N)` worker sockets).
    #[serde(alias = "hub_tier")]
    HubTier,
}

impl ClusterTopology {
    /// Canonical TOML string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FullMesh => "full-mesh",
            Self::HubTier => "hub-tier",
        }
    }
}

/// Parses `[node] cookie_mode` / `DREAMVM_COOKIE_MODE`, accepting canonical
/// kebab-case (`auto-mint`, `warn-if-missing`, `fail-if-missing`) and
/// snake_case aliases (`auto_mint`, `warn_if_missing`, `fail_if_missing`).
fn parse_cookie_mode(raw: &str) -> Option<CookieMode> {
    match raw {
        "auto-mint" | "auto_mint" => Some(CookieMode::AutoMint),
        "warn-if-missing" | "warn_if_missing" => Some(CookieMode::WarnIfMissing),
        "fail-if-missing" | "fail_if_missing" => Some(CookieMode::FailIfMissing),
        _ => CookieMode::parse_mode(raw),
    }
}

/// Deserializes `[[test.sim]] chaos` from either a TOML array of fault family
/// names (`["net", "vfs"]`) or a comma-separated string (`"net,vfs"`).
fn deserialize_chaos_opt<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum ChaosRaw {
        List(Vec<String>),
        Str(String),
    }

    match Option::<ChaosRaw>::deserialize(deserializer)? {
        None => Ok(None),
        Some(ChaosRaw::Str(s)) => Ok(Some(s)),
        Some(ChaosRaw::List(items)) => Ok(Some(items.join(","))),
    }
}

// ---------------------------------------------------------------------------
// Raw `#[serde(deny_unknown_fields)]` unified `dreamvm.toml` tables
// ---------------------------------------------------------------------------

/// `[project.beam]` or `[[project.beam_projects]]` build-tool specification.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BeamBuildSpec {
    /// `"mix"`, `"gleam"`, or `"rebar3"`.
    pub kind: BeamProjectKind,
    /// Optional project directory relative to `dreamvm.toml` (defaults to `.`).
    #[serde(default)]
    pub project: Option<PathBuf>,
    /// Optional explicit manifest path when non-root.
    #[serde(default)]
    pub manifest: Option<PathBuf>,
    /// Optional build-host producer executable override.
    #[serde(default)]
    pub tool: Option<PathBuf>,
    /// Optional rebar3 profile name (defaults to `"default"`).
    #[serde(default)]
    pub profile: Option<String>,
    /// Optional build-time Mix environment (defaults to `"prod"`).
    #[serde(default)]
    pub mix_env: Option<String>,
    /// Optional per-command producer timeout in seconds (`>= 1`).
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
}

impl BeamBuildSpec {
    /// The subproject directory: `project`, else the parent of `manifest`,
    /// else `project_dir`. Relative paths resolve against `project_dir`.
    #[must_use]
    pub fn project_dir(&self, project_dir: &Path) -> PathBuf {
        self.project
            .clone()
            .or_else(|| {
                self.manifest
                    .as_deref()
                    .and_then(Path::parent)
                    .filter(|parent| !parent.as_os_str().is_empty())
                    .map(Path::to_path_buf)
            })
            .map_or_else(|| project_dir.to_path_buf(), |dir| project_dir.join(dir))
    }
}

/// Explicit `[[project.applications]]` entry when embedding pre-built OTP application trees.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectApplicationSpec {
    /// OTP application name.
    pub name: String,
    /// Optional literal application version (auto-read from `ebin/<name>.app` when omitted).
    #[serde(default)]
    pub version: Option<String>,
    /// Application directory path.
    pub path: PathBuf,
}

/// `[project]` section of unified `dreamvm.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectTable {
    /// Project name.
    #[serde(default)]
    pub name: Option<String>,
    /// Runtime boot tier (`"none" | "minimal" | "otp" | "elixir"`).
    #[serde(default)]
    pub runtime: Option<ProjectRuntime>,
    /// Optional default entrypoint (`"my_app:main/0"` MFA or `"mix phx.server"`).
    #[serde(default)]
    pub entry: Option<String>,
    /// Single BEAM build-tool integration (`{ kind = "mix" | "gleam" | "rebar3" }`).
    #[serde(default)]
    pub beam: Option<BeamBuildSpec>,
    /// Ordered multi-project BEAM build-tool producers (`[[project.beam_projects]]`).
    #[serde(default)]
    pub beam_projects: Option<Vec<BeamBuildSpec>>,
    /// Explicit OTP application list (`[[project.applications]]`).
    #[serde(default)]
    pub applications: Option<Vec<ProjectApplicationSpec>>,
    /// Applications to start on boot.
    #[serde(default)]
    pub start_apps: Option<Vec<String>>,
    /// Extra `ebin` directories prepended to the code path.
    #[serde(default)]
    pub code_paths: Option<Vec<PathBuf>>,
}

/// `[rust]` section of unified `dreamvm.toml`: strictly Cargo invocation orchestration
/// (`Cargo.toml` and `Cargo.lock` own 100% of Rust crate dependencies).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RustTable {
    /// Path to `Cargo.toml`. When unset, discover manifests in the root, in `native/`, and in immediate children of `native/` and `crates/`.
    #[serde(default)]
    pub manifest: Option<PathBuf>,
    /// Optional Cargo binary target name when a workspace defines multiple binaries.
    #[serde(default)]
    pub bin: Option<String>,
    /// Optional subset of Cargo workspace member packages to link.
    #[serde(default)]
    pub packages: Option<Vec<String>>,
    /// Cargo `--features` list.
    #[serde(default)]
    pub features: Option<Vec<String>>,
    /// Whether Cargo `--no-default-features` is omitted (`true` by default).
    #[serde(default)]
    pub default_features: Option<bool>,
    /// Cargo `--profile` for `dreamvm build` (default `"release"`).
    #[serde(default)]
    pub cargo_profile: Option<String>,
    /// Cargo driver (`"cargo" | "zigbuild" | "cross"`).
    #[serde(default)]
    pub build_tool: Option<RustBuildTool>,
    /// Extra `RUSTFLAGS` tokens passed to Cargo.
    #[serde(default)]
    pub rustflags: Option<Vec<String>>,
    /// Pure-Rust `#[bif]` module names for which `.beam` discovery stubs are
    /// synthesized; see [`EffectiveDreamConfig::rust_companion_modules`].
    #[serde(default)]
    pub companion_modules: Option<Vec<String>>,
}

/// `[build]` section of unified `dreamvm.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuildTable {
    /// Optional default output path for `dreamvm build` (default `"build/<project.name>"`).
    #[serde(default)]
    pub output: Option<PathBuf>,
    /// Codegen strategy (`"jit" | "aot" | "aot-only" | "aot-closed"`).
    #[serde(default)]
    pub codegen: Option<BuildCodegen>,
    /// Emit prevalidated `.rodata` boot snapshot image (`true` by default).
    #[serde(default)]
    pub snapshot: Option<bool>,
    /// Whole-program tree-shaking mode (`"none" | "modules" | "deep"`).
    #[serde(default)]
    pub shake: Option<TreeShakeMode>,
    /// Dynamic `apply/3` module patterns retained when `shake != "none"`.
    #[serde(default)]
    pub keep_modules: Option<Vec<String>>,
    /// Global backing allocator (`"jemalloc" | "mimalloc" | "system"`).
    #[serde(default)]
    pub allocator: Option<BuildAllocator>,
    /// VM runtime feature presets or granular Cargo features (default `["server"]`).
    #[serde(default)]
    pub runtime_features: Option<Vec<String>>,
    /// Default target triple when `--target` is not passed.
    #[serde(default)]
    pub target: Option<String>,
}

/// `[toolchain]` section of unified `dreamvm.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolchainTable {
    /// Optional filesystem OTP installation root (overridden by `DREAMVM_OTP_ROOT`).
    #[serde(default)]
    pub otp_root: Option<PathBuf>,
    /// Optional filesystem Elixir installation root (overridden by `DREAMVM_ELIXIR_ROOT`).
    #[serde(default)]
    pub elixir_root: Option<PathBuf>,
}

/// One `[[test.sim]]` simulation scenario entry in unified `dreamvm.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TestSimScenarioSpec {
    /// BEAM module name implementing the simulation entrypoint.
    pub module: String,
    /// Optional entry function name (defaults to CLI default when omitted).
    #[serde(default)]
    pub function: Option<String>,
    /// Optional number of seeds to run (`>= 1`).
    #[serde(default)]
    pub seeds: Option<u64>,
    /// Optional simulated node count (`>= 1`).
    #[serde(default)]
    pub nodes: Option<usize>,
    /// Optional schedulers per simulated node (`1..=1024`).
    #[serde(default)]
    pub schedulers: Option<usize>,
    /// Optional maximum simulation turns (`>= 1`).
    #[serde(default)]
    pub max_turns: Option<u64>,
    /// Optional chaos fault classes (`["net", "vfs"]` or comma-separated `"net,vfs"`).
    #[serde(default, deserialize_with = "deserialize_chaos_opt")]
    pub chaos: Option<String>,
}

/// `[test]` section of unified `dreamvm.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TestTable {
    /// Optional default simulation scenarios executed by `dreamvm test --sim`.
    #[serde(default)]
    pub sim: Option<Vec<TestSimScenarioSpec>>,
}

/// `[dev]` section of unified `dreamvm.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DevTable {
    /// Browser + terminal root-cause error overlay on failed edits.
    #[serde(default)]
    pub error_overlay: Option<bool>,
    /// Live `config/*.exs` diffing without full VM restarts.
    #[serde(default)]
    pub reload_config: Option<bool>,
    /// Background fetch/compile + live `CodeServer` mount on manifest edits.
    #[serde(default)]
    pub reload_deps: Option<bool>,
    /// Automatic restart when struct/state layout changes incompatibly.
    #[serde(default)]
    pub restart_on_layout_change: Option<bool>,
    /// Block reload instead of warning on cross-module signature drift.
    #[serde(default)]
    pub strict_reload_types: Option<bool>,
}

/// `[vm]` section of unified `dreamvm.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VmRuntimeTable {
    /// Normal scheduler thread count (`1..=1024`; unset = logical CPU count).
    #[serde(default)]
    pub schedulers: Option<usize>,
    /// Dirty CPU scheduler thread count (`1..=1024`; unset = matches `schedulers`).
    #[serde(default)]
    pub dirty_cpu_schedulers: Option<usize>,
    /// Dirty I/O scheduler thread count (`1..=1024`; default `10`).
    #[serde(default)]
    pub dirty_io_schedulers: Option<usize>,
    /// Tokio worker thread count for `Async` process homes (`1..=1024`; default `4`).
    #[serde(default)]
    pub async_threads: Option<usize>,
    /// Graceful supervisor drain deadline on `SIGTERM`/`SIGINT` (default `"10s"`).
    #[serde(default)]
    pub shutdown_timeout: Option<DurationSpec>,
    /// Preemption slice reduction budget (`>= 1` integer or `"cooperative"`, default `4000`).
    #[serde(default)]
    pub slice_reductions: Option<SlicePolicyConfig>,
}

/// `[limits]` section of unified `dreamvm.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LimitsTable {
    /// Hard `OriginAlloc` ceiling across heaps, binaries, ETS, atoms, and code (`0` = unlimited).
    #[serde(default)]
    pub max_memory: Option<ByteSize>,
    /// Maximum concurrent processes (`1024..=134_217_727`, default `1_048_576`).
    #[serde(default)]
    pub max_processes: Option<usize>,
    /// Maximum interned atoms (`8192..=2_147_483_647`, default `1_048_576`).
    #[serde(default)]
    pub max_atoms: Option<usize>,
    /// Maximum ETS tables (`1..=2_147_483_647`, default `65_536`).
    #[serde(default)]
    pub max_ets_tables: Option<usize>,
    /// Maximum ports (`1024..=134_217_727`, default `65_536`).
    #[serde(default)]
    pub max_ports: Option<usize>,
    /// Default per-process `max_heap_size` in words (`0` = unbounded).
    #[serde(default)]
    pub default_max_heap_words: Option<usize>,
}

/// `[node.tls]` table for TLS/mTLS distribution material.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeTlsTable {
    /// PEM certificate chain path.
    #[serde(default)]
    pub cert: Option<PathBuf>,
    /// PEM private key path.
    #[serde(default)]
    pub key: Option<PathBuf>,
    /// PEM CA bundle path.
    #[serde(default)]
    pub ca: Option<PathBuf>,
    /// `"mutual"` (default) or `"server"`.
    #[serde(default)]
    pub verify: Option<String>,
}

/// `[node]` section of unified `dreamvm.toml`.
///
/// Its `Debug` output redacts the distribution cookie.
#[derive(Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeTable {
    /// Node name (`${VAR}` expanded from environment).
    #[serde(default)]
    pub name: Option<String>,
    /// Distribution cookie (`${VAR}` expanded from environment).
    #[serde(default)]
    pub cookie: Option<String>,
    /// Explicit cookie file path overriding `$HOME/.erlang.cookie`.
    #[serde(default)]
    pub cookie_file: Option<PathBuf>,
    /// `"auto_mint" | "warn_if_missing" | "fail_if_missing"`.
    #[serde(default)]
    pub cookie_mode: Option<String>,
    /// `"auto" | "embedded" | "external" | "private" | "none"`.
    #[serde(default)]
    pub epmd_mode: Option<UnifiedEpmdMode>,
    /// EPMD socket address (`IP:port`, parsed as [`SocketAddr`]; no DNS lookup).
    #[serde(default)]
    pub epmd: Option<String>,
    /// `"tcp" | "tls" | "quic"`.
    #[serde(default)]
    pub transport: Option<DistTransport>,
    /// `"full_mesh" | "hub_tier"`.
    #[serde(default)]
    pub topology: Option<ClusterTopology>,
    /// Seed peer nodes dialed on boot.
    #[serde(default)]
    pub seed_nodes: Option<Vec<String>>,
    /// Distribution net tick time (default `"60s"`).
    #[serde(default)]
    pub net_ticktime: Option<DurationSpec>,
    /// Distribution listen port `[min, max]`.
    #[serde(default)]
    pub port_range: Option<[u16; 2]>,
    /// Distribution TLS material.
    #[serde(default)]
    pub tls: Option<NodeTlsTable>,
}

impl fmt::Debug for NodeTable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            name,
            cookie,
            cookie_file,
            cookie_mode,
            epmd_mode,
            epmd,
            transport,
            topology,
            seed_nodes,
            net_ticktime,
            port_range,
            tls,
        } = self;
        f.debug_struct("NodeTable")
            .field("name", name)
            .field("cookie", &cookie.as_ref().map(|_| "<redacted>"))
            .field("cookie_file", cookie_file)
            .field("cookie_mode", cookie_mode)
            .field("epmd_mode", epmd_mode)
            .field("epmd", epmd)
            .field("transport", transport)
            .field("topology", topology)
            .field("seed_nodes", seed_nodes)
            .field("net_ticktime", net_ticktime)
            .field("port_range", port_range)
            .field("tls", tls)
            .finish()
    }
}

/// `[logging]` section of unified `dreamvm.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnifiedLoggingTable {
    /// Primary log level (`"info"`, `"notice"`, `"debug"`, ...).
    #[serde(default)]
    pub level: Option<String>,
    /// `"text"` or `"json"`.
    #[serde(default)]
    pub format: Option<String>,
    /// In-memory recent log ring capacity (`1..=1_048_576`, default `1024`).
    #[serde(default)]
    pub ring_capacity: Option<usize>,
    /// Optional file log target.
    #[serde(default)]
    pub file: Option<PathBuf>,
    /// Max bytes per rotated log file (`"50MiB"` or integer bytes).
    #[serde(default)]
    pub rotate_bytes: Option<ByteSize>,
    /// Number of rotated log archives retained.
    #[serde(default)]
    pub rotate_files: Option<u32>,
}

/// `[observability.crashdump]` inline or sub-table.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnifiedCrashdumpTable {
    /// Enable crashdumps on fatal VM fault (`true` by default).
    #[serde(default)]
    pub enabled: Option<bool>,
    /// `"both" | "cbor" | "text"`.
    #[serde(default)]
    pub format: Option<String>,
    /// Output dump file path.
    #[serde(default)]
    pub path: Option<PathBuf>,
    /// Dump write timeout in whole seconds (`"30s"`, `"2m"`, or integer seconds);
    /// `0` disables crashdumps.
    #[serde(default)]
    pub timeout: Option<DurationSpec>,
}

/// `[observability]` section of unified `dreamvm.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservabilityTable {
    /// HTTP `/healthz` and `/readyz` bind address (enables listener when set).
    #[serde(default)]
    pub health_bind: Option<String>,
    /// Crashdump configuration.
    #[serde(default)]
    pub crashdump: Option<UnifiedCrashdumpTable>,
}

/// Scoped configuration overlay used inside `[profiles.<name>]` and `[targets.<target>]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigOverlay {
    /// `[project]` overrides.
    #[serde(default)]
    pub project: ProjectTable,
    /// `[rust]` overrides.
    #[serde(default)]
    pub rust: RustTable,
    /// `[build]` overrides.
    #[serde(default)]
    pub build: BuildTable,
    /// `[dev]` overrides.
    #[serde(default)]
    pub dev: DevTable,
    /// `[vm]` overrides.
    #[serde(default)]
    pub vm: VmRuntimeTable,
    /// `[limits]` overrides.
    #[serde(default)]
    pub limits: LimitsTable,
    /// `[node]` overrides.
    #[serde(default)]
    pub node: NodeTable,
    /// `[logging]` overrides.
    #[serde(default)]
    pub logging: UnifiedLoggingTable,
    /// `[observability]` overrides.
    #[serde(default)]
    pub observability: ObservabilityTable,
    /// `[toolchain]` overrides.
    #[serde(default)]
    pub toolchain: ToolchainTable,
    /// `[test]` overrides.
    #[serde(default)]
    pub test: TestTable,
}

/// Parsed unified `dreamvm.toml` document (`#[serde(deny_unknown_fields)]`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnifiedDreamToml {
    /// `[project]` section.
    #[serde(default)]
    pub project: ProjectTable,
    /// `[rust]` Cargo invocation section.
    #[serde(default)]
    pub rust: RustTable,
    /// `[build]` section.
    #[serde(default)]
    pub build: BuildTable,
    /// `[dev]` section.
    #[serde(default)]
    pub dev: DevTable,
    /// `[vm]` section.
    #[serde(default)]
    pub vm: VmRuntimeTable,
    /// `[limits]` section.
    #[serde(default)]
    pub limits: LimitsTable,
    /// `[node]` section.
    #[serde(default)]
    pub node: NodeTable,
    /// `[logging]` section.
    #[serde(default)]
    pub logging: UnifiedLoggingTable,
    /// `[observability]` section.
    #[serde(default)]
    pub observability: ObservabilityTable,
    /// `[toolchain]` section.
    #[serde(default)]
    pub toolchain: ToolchainTable,
    /// `[test]` section (`[[test.sim]]`).
    #[serde(default)]
    pub test: TestTable,
    /// Named deployment/environment profiles (`[profiles.<name>]`).
    #[serde(default)]
    pub profiles: BTreeMap<String, ConfigOverlay>,
    /// Target-triple or target-family overrides (`[targets.<triple_or_family>]`).
    #[serde(default)]
    pub targets: BTreeMap<String, ConfigOverlay>,
}

pub use erly_release::config::is_sensitive_field;

/// What kind of mistake a [`RedactedTomlError`] reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TomlErrorClass {
    /// The text is not valid TOML.
    Syntax,
    /// A key is defined twice in one table.
    DuplicateKey,
    /// A value has the wrong TOML type.
    TypeMismatch {
        /// The accepted type.
        expected: &'static str,
    },
    /// A key is not part of the `dreamvm.toml` schema.
    UnknownField,
    /// A required key is missing from a table.
    MissingField,
    /// A value has the right type but is not accepted.
    InvalidValue,
}

/// Location and class of a `dreamvm.toml` mistake, without any file content.
///
/// The TOML parser's own error quotes the offending line, which may hold a
/// cookie, so it is dropped here: no message, `Debug` output, or
/// [`source`](std::error::Error::source) carries text from the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedactedTomlError {
    /// File that failed, when the text came from one.
    pub path: Option<PathBuf>,
    /// 1-based line.
    pub line: usize,
    /// 1-based column, counted in characters.
    pub col: usize,
    /// Kind of mistake.
    pub kind: TomlErrorClass,
    /// Schema key at the location, when it is one `dreamvm.toml` defines.
    pub classified_field: Option<&'static str>,
    /// For unknown fields: the enclosing schema table and its accepted keys.
    pub unknown_field: Option<Box<UnknownTomlField>>,
}

/// Schema context for an unknown TOML field. Profile and target names are redacted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownTomlField {
    /// Schema table path, with placeholders for user-supplied names.
    pub table: String,
    /// Available keys declared by that table.
    pub valid_keys: Vec<String>,
    /// Closest available key within edit distance 3.
    pub did_you_mean: Option<String>,
}

/// Schema keys a TOML diagnostic may name, with their accepted values when a
/// type name alone would not say.
const DIAGNOSTIC_FIELDS: &[(&str, Option<&str>)] = &[
    ("name", None),
    (
        "runtime",
        Some("\"none\", \"minimal\", \"otp\", or \"elixir\""),
    ),
    ("entry", None),
    ("beam", None),
    ("beam_projects", None),
    ("kind", Some("\"mix\", \"gleam\", or \"rebar3\"")),
    ("mix_env", None),
    ("applications", None),
    ("start_apps", None),
    ("code_paths", None),
    ("manifest", None),
    ("bin", None),
    ("packages", None),
    ("features", None),
    ("default_features", None),
    ("cargo_profile", None),
    ("build_tool", Some("\"cargo\", \"zigbuild\", or \"cross\"")),
    ("rustflags", None),
    ("output", None),
    ("target", None),
    (
        "codegen",
        Some("\"jit\", \"aot\", \"aot-only\", or \"aot-closed\""),
    ),
    ("snapshot", None),
    ("shake", Some("\"none\", \"modules\", or \"deep\"")),
    (
        "allocator",
        Some("\"jemalloc\", \"mimalloc\", or \"system\""),
    ),
    ("runtime_features", None),
    ("schedulers", None),
    ("dirty_cpu_schedulers", None),
    ("dirty_io_schedulers", None),
    ("async_threads", None),
    (
        "shutdown_timeout",
        Some("a duration such as \"10s\" or \"500ms\""),
    ),
    (
        "slice_reductions",
        Some("an integer >= 1 or \"cooperative\""),
    ),
    ("max_memory", Some("a byte size such as \"2GiB\"")),
    ("max_processes", None),
    ("max_atoms", None),
    ("max_ets_tables", None),
    ("max_ports", None),
    ("default_max_heap_words", None),
    ("cookie", None),
    ("cookie_file", None),
    ("cookie_mode", None),
    (
        "epmd_mode",
        Some("\"auto\", \"embedded\", \"external\", \"private\", or \"none\""),
    ),
    ("epmd", None),
    ("transport", Some("\"tcp\", \"tls\", or \"quic\"")),
    ("topology", Some("\"full_mesh\" or \"hub_tier\"")),
    ("seed_nodes", None),
    (
        "net_ticktime",
        Some("a duration such as \"60s\" or \"500ms\""),
    ),
    ("port_range", Some("[min, max]")),
    ("cert", None),
    ("key", None),
    ("ca", None),
    ("verify", None),
    ("level", None),
    ("format", None),
    ("ring_capacity", None),
    ("file", None),
    ("rotate_bytes", Some("a byte size such as \"50MiB\"")),
    ("rotate_files", None),
    ("health_bind", None),
    ("crashdump", None),
    ("enabled", None),
    ("path", None),
    ("timeout", Some("a duration such as \"30s\"")),
    ("otp_root", None),
    ("elixir_root", None),
];

impl RedactedTomlError {
    fn new(src: &str, error: &toml::de::Error) -> Self {
        let start = error.span().map_or(0, |span| span.start).min(src.len());
        let before = src.get(..start).unwrap_or("");
        let line_start = before.rfind('\n').map_or(0, |at| at + 1);
        let kind = Self::classify(src, error.message());
        let classified_field = (kind != TomlErrorClass::UnknownField)
            .then(|| Self::schema_field(&before[line_start..], src.get(start..).unwrap_or("")))
            .flatten();
        let unknown_field = (kind == TomlErrorClass::UnknownField)
            .then(|| Self::unknown_field(src, start, error.message()))
            .flatten()
            .map(Box::new);
        Self {
            path: None,
            line: before.matches('\n').count() + 1,
            col: before[line_start..].chars().count() + 1,
            kind,
            classified_field,
            unknown_field,
        }
    }

    /// Reads only the fixed words the parser puts around user text.
    fn classify(src: &str, message: &str) -> TomlErrorClass {
        if message.starts_with("duplicate key") {
            return TomlErrorClass::DuplicateKey;
        }
        if toml::from_str::<toml::Table>(src).is_err() {
            return TomlErrorClass::Syntax;
        }
        if message.starts_with("unknown field") {
            TomlErrorClass::UnknownField
        } else if message.starts_with("missing field") {
            TomlErrorClass::MissingField
        } else if message.starts_with("invalid type") {
            let expected = match message
                .rsplit_once("expected ")
                .map(|(_, tail)| tail.trim())
            {
                Some("a string" | "path string") => "a string",
                Some("a boolean") => "true or false",
                Some("a sequence") => "an array",
                Some("usize" | "u16" | "u32" | "u64") => "a non-negative integer",
                Some("a map") => "a table",
                Some(tail) if tail.starts_with("struct ") => "a table",
                _ => "a different type",
            };
            TomlErrorClass::TypeMismatch { expected }
        } else {
            TomlErrorClass::InvalidValue
        }
    }

    /// The schema key whose value starts here (`key = ` precedes the location)
    /// or the key at the location itself.
    fn schema_field(before: &str, after: &str) -> Option<&'static str> {
        let is_key = |c: char| c.is_ascii_alphanumeric() || c == '_';
        let word = match before.trim_end().strip_suffix('=') {
            Some(key) => {
                let key = key.trim_end();
                &key[key.trim_end_matches(is_key).len()..]
            }
            None => &after[..after.find(|c| !is_key(c)).unwrap_or(after.len())],
        };
        DIAGNOSTIC_FIELDS
            .iter()
            .map(|(name, _)| *name)
            .find(|name| *name == word)
    }

    fn unknown_field(src: &str, start: usize, message: &str) -> Option<UnknownTomlField> {
        // Serde appends its declared field names after the offending key.
        // Take only that final suffix, never the unknown key or file content.
        let (_, expected) = message.rsplit_once(", expected ")?;
        let valid_keys: Vec<_> = match expected.strip_prefix("one of ") {
            Some(list) => list.split(", ").collect::<Vec<_>>(),
            None => expected.split(" or ").collect::<Vec<_>>(),
        }
        .into_iter()
        .map(|key| key.strip_prefix('`')?.strip_suffix('`').map(str::to_owned))
        .collect::<Option<_>>()?;

        let doc = toml_edit::ImDocument::parse(src).ok()?;
        let mut path = Vec::new();
        let key = unknown_toml_key(doc.as_table(), start, &mut path)?;
        let did_you_mean = valid_keys
            .iter()
            .map(|candidate| (edit_distance(key, candidate), candidate))
            .min_by_key(|(distance, _)| *distance)
            .filter(|(distance, _)| *distance <= 3)
            .map(|(_, key)| key.clone());

        if matches!(path.first(), Some(&("profiles" | "targets"))) && path.len() > 1 {
            path[1] = if path[0] == "profiles" {
                "<name>"
            } else {
                "<target>"
            };
        }
        let table = if path.is_empty() {
            "the top level".to_owned()
        } else {
            format!("[{}]", path.join("."))
        };
        Some(UnknownTomlField {
            table,
            valid_keys,
            did_you_mean,
        })
    }
}

/// Find the offending key by its parser span. Its ancestors are schema keys,
/// except for the dynamic profile/target names redacted by the caller.
fn unknown_toml_key<'a>(
    table: &'a dyn toml_edit::TableLike,
    start: usize,
    path: &mut Vec<&'a str>,
) -> Option<&'a str> {
    for (name, value) in table.iter() {
        if table
            .key(name)?
            .span()
            .is_some_and(|span| span.contains(&start))
        {
            return Some(name);
        }
        path.push(name);
        let found = if let Some(table) = value.as_table_like() {
            unknown_toml_key(table, start, path)
        } else if let Some(tables) = value.as_array_of_tables() {
            tables
                .iter()
                .find_map(|table| unknown_toml_key(table, start, path))
        } else if let Some(values) = value.as_array() {
            values
                .iter()
                .filter_map(toml_edit::Value::as_inline_table)
                .find_map(|table| unknown_toml_key(table, start, path))
        } else {
            None
        };
        if found.is_some() {
            return found;
        }
        path.pop();
    }
    None
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = if ca == cb { 0 } else { 1 };
            curr[j + 1] = (prev[j] + cost).min(curr[j] + 1).min(prev[j + 1] + 1);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

impl fmt::Display for RedactedTomlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.path {
            Some(path) => write!(f, "dreamvm.toml parse error ({}): ", path.display())?,
            None => f.write_str("invalid dreamvm.toml: ")?,
        }
        write!(f, "line {}, column {}: ", self.line, self.col)?;
        f.write_str(match self.kind {
            TomlErrorClass::Syntax => "invalid TOML syntax",
            TomlErrorClass::DuplicateKey => "duplicate key",
            TomlErrorClass::TypeMismatch { .. } => "wrong value type",
            TomlErrorClass::UnknownField => "unknown field",
            TomlErrorClass::MissingField => "missing required field",
            TomlErrorClass::InvalidValue => "invalid value",
        })?;
        if let Some(field) = self.classified_field {
            write!(f, " at `{field}`")?;
        }
        if let Some(unknown) = &self.unknown_field {
            write!(
                f,
                " in {}. Valid keys: {}",
                unknown.table,
                unknown.valid_keys.join(", ")
            )?;
            if let Some(suggestion) = &unknown.did_you_mean {
                write!(f, " (did you mean `{suggestion}`?)")?;
            }
        }
        let accepted = self.classified_field.and_then(|field| {
            DIAGNOSTIC_FIELDS
                .iter()
                .find(|(name, _)| *name == field)
                .and_then(|(_, accepted)| *accepted)
        });
        match (self.kind, accepted) {
            (
                TomlErrorClass::TypeMismatch { .. } | TomlErrorClass::InvalidValue,
                Some(accepted),
            ) => {
                write!(f, ": expected {accepted}")
            }
            (TomlErrorClass::TypeMismatch { expected }, None) => write!(f, ": expected {expected}"),
            _ => Ok(()),
        }
    }
}

impl std::error::Error for RedactedTomlError {}

/// Typed errors produced while parsing, loading, initializing, or validating unified `dreamvm.toml`.
#[derive(Debug, thiserror::Error)]
pub enum UnifiedConfigError {
    /// TOML syntax or schema error, reported without file content.
    #[error("{0}")]
    Toml(RedactedTomlError),
    /// A configuration file failed to parse or validate.
    #[error("dreamvm.toml parse error ({}): {source}", path.display())]
    InvalidFile {
        /// File that failed.
        path: PathBuf,
        /// Parse or validation error.
        source: Box<UnifiedConfigError>,
    },
    /// Explicitly configured `--config` / `DREAMVM_CONFIG` file is missing or unreadable.
    #[error("explicit runtime config `{path}` could not be read: {source}")]
    MissingExplicitConfig {
        /// Configured path.
        path: PathBuf,
        /// Underlying I/O error.
        source: io::Error,
    },
    /// I/O failure reading or writing a config file.
    #[error("config file I/O error at `{path}`: {source}")]
    Io {
        /// File path.
        path: PathBuf,
        /// Underlying I/O error.
        source: io::Error,
    },
    /// `dreamvm init` refused to overwrite an existing `dreamvm.toml` without `--force`.
    #[error("`{0}` already exists (pass `--force` to overwrite)")]
    AlreadyExists(PathBuf),
    /// Validation failure on a concrete setting or environment variable.
    #[error("invalid `{field}` value `{value}`: expected {expected}")]
    InvalidSetting {
        /// Dotted config field or env var name.
        field: String,
        /// Rejected value.
        value: String,
        /// Human-readable expectation.
        expected: &'static str,
    },
    /// Validation failure whose parser reported why it rejected the value.
    #[error("invalid `{field}` value `{value}`: expected {expected} ({cause})")]
    InvalidSettingCause {
        /// Dotted config field or env var name.
        field: String,
        /// Rejected value.
        value: String,
        /// Human-readable expectation.
        expected: &'static str,
        /// The parser's own rejection reason.
        cause: String,
    },
    /// Incomplete TLS configuration (`cert`, `key`, and `ca` must all be supplied together).
    #[error("incomplete `[node.tls]` configuration: `cert`, `key`, and `ca` are all required")]
    IncompleteNodeTls,
    /// Incomplete log rotation policy (`rotate_bytes` and `rotate_files` must both be `> 0`).
    #[error(
        "incomplete `[logging]` rotation policy: both `rotate_bytes` and `rotate_files` must be positive"
    )]
    IncompleteLogRotation,
}

impl UnifiedConfigError {
    /// An [`InvalidSetting`](Self::InvalidSetting) error whose value is replaced
    /// by `<redacted>` when [`is_sensitive_field`] matches `field`.
    #[must_use]
    pub fn invalid_setting(
        field: impl Into<String>,
        value: impl Into<String>,
        expected: &'static str,
    ) -> Self {
        let field = field.into();
        let value = if is_sensitive_field(&field) {
            "<redacted>".to_owned()
        } else {
            value.into()
        };
        Self::InvalidSetting {
            field,
            value,
            expected,
        }
    }
}

impl UnifiedDreamToml {
    /// Parse and validate a unified `dreamvm.toml` text document.
    ///
    /// # Errors
    ///
    /// Returns [`UnifiedConfigError`] if TOML syntax is invalid, an unknown key is present, or a
    /// setting value violates schema invariants.
    pub fn parse(src: &str) -> Result<Self, UnifiedConfigError> {
        let doc: Self = toml::from_str(src)
            .map_err(|error| UnifiedConfigError::Toml(RedactedTomlError::new(src, &error)))?;
        doc.validate()?;
        Ok(doc)
    }

    /// Base tables viewed as a single [`ConfigOverlay`].
    #[must_use]
    pub fn base_overlay(&self) -> ConfigOverlay {
        ConfigOverlay {
            project: self.project.clone(),
            rust: self.rust.clone(),
            build: self.build.clone(),
            dev: self.dev.clone(),
            vm: self.vm.clone(),
            limits: self.limits.clone(),
            node: self.node.clone(),
            logging: self.logging.clone(),
            observability: self.observability.clone(),
            toolchain: self.toolchain.clone(),
            test: self.test.clone(),
        }
    }

    fn validate(&self) -> Result<(), UnifiedConfigError> {
        validate_overlay(&self.base_overlay())?;
        for overlay in self.profiles.values() {
            validate_overlay(overlay)?;
        }
        for overlay in self.targets.values() {
            validate_overlay(overlay)?;
        }
        Ok(())
    }
}

fn parse_dist_tls_verify(s: &str) -> Option<DistTlsVerify> {
    match s {
        "mutual" => Some(DistTlsVerify::MutualAuth),
        "server" => Some(DistTlsVerify::ServerAuth),
        _ => None,
    }
}

fn valid_app_or_profile_ident(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        && value != "."
        && value != ".."
}

fn validate_beam_build_spec(spec: &BeamBuildSpec, prefix: &str) -> Result<(), UnifiedConfigError> {
    if let Some(proj) = &spec.project
        && proj.as_os_str().is_empty()
    {
        return Err(UnifiedConfigError::invalid_setting(
            format!("{prefix}.project"),
            String::new(),
            "a non-empty directory path",
        ));
    }
    if let Some(tool) = &spec.tool
        && tool.as_os_str().is_empty()
    {
        return Err(UnifiedConfigError::invalid_setting(
            format!("{prefix}.tool"),
            String::new(),
            "a non-empty producer tool executable",
        ));
    }
    if let Some(profile) = &spec.profile
        && !valid_app_or_profile_ident(profile)
    {
        return Err(UnifiedConfigError::invalid_setting(
            format!("{prefix}.profile"),
            profile.clone(),
            "a simple profile name such as `default` or `prod`",
        ));
    }
    if let Some(mix_env) = &spec.mix_env
        && (spec.kind != BeamProjectKind::Mix || !valid_app_or_profile_ident(mix_env))
    {
        return Err(UnifiedConfigError::invalid_setting(
            format!("{prefix}.mix_env"),
            mix_env.clone(),
            "a simple environment name such as `prod`, on a Mix project",
        ));
    }
    if spec.timeout_seconds == Some(0) {
        return Err(UnifiedConfigError::invalid_setting(
            format!("{prefix}.timeout_seconds"),
            "0".to_owned(),
            "at least 1 second",
        ));
    }
    Ok(())
}

fn validate_overlay(ov: &ConfigOverlay) -> Result<(), UnifiedConfigError> {
    if let Some(name) = &ov.project.name
        && name.trim().is_empty()
    {
        return Err(UnifiedConfigError::invalid_setting(
            "project.name",
            name.clone(),
            "a non-empty project name",
        ));
    }
    if let Some(entry) = &ov.project.entry
        && entry.trim().is_empty()
    {
        return Err(UnifiedConfigError::invalid_setting(
            "project.entry",
            entry.clone(),
            "a non-empty MFA or Mix task entrypoint",
        ));
    }
    if let Some(bin) = &ov.rust.bin
        && bin.trim().is_empty()
    {
        return Err(UnifiedConfigError::invalid_setting(
            "rust.bin",
            bin.clone(),
            "a non-empty Cargo binary target name",
        ));
    }
    if let Some(output) = &ov.build.output
        && output.as_os_str().is_empty()
    {
        return Err(UnifiedConfigError::invalid_setting(
            "build.output",
            String::new(),
            "a non-empty output path",
        ));
    }
    if let Some(otp_root) = &ov.toolchain.otp_root
        && otp_root.as_os_str().is_empty()
    {
        return Err(UnifiedConfigError::invalid_setting(
            "toolchain.otp_root",
            String::new(),
            "a non-empty OTP root directory path",
        ));
    }
    if let Some(elixir_root) = &ov.toolchain.elixir_root
        && elixir_root.as_os_str().is_empty()
    {
        return Err(UnifiedConfigError::invalid_setting(
            "toolchain.elixir_root",
            String::new(),
            "a non-empty Elixir root directory path",
        ));
    }
    if let Some(scenarios) = &ov.test.sim {
        for scenario in scenarios {
            if scenario.module.trim().is_empty() {
                return Err(UnifiedConfigError::invalid_setting(
                    "test.sim.module",
                    scenario.module.clone(),
                    "a non-empty BEAM module name",
                ));
            }
            if let Some(func) = &scenario.function
                && func.trim().is_empty()
            {
                return Err(UnifiedConfigError::invalid_setting(
                    "test.sim.function",
                    func.clone(),
                    "a non-empty function name",
                ));
            }
            if scenario.seeds == Some(0) {
                return Err(UnifiedConfigError::invalid_setting(
                    "test.sim.seeds",
                    "0".to_owned(),
                    "at least 1 seed",
                ));
            }
            if scenario.nodes == Some(0) {
                return Err(UnifiedConfigError::invalid_setting(
                    "test.sim.nodes",
                    "0".to_owned(),
                    "at least 1 node",
                ));
            }
            if let Some(scheds) = scenario.schedulers
                && !(1..=MAX_SCHEDULER_THREADS).contains(&scheds)
            {
                return Err(UnifiedConfigError::invalid_setting(
                    "test.sim.schedulers",
                    scheds.to_string(),
                    "1..=1024",
                ));
            }
            if scenario.max_turns == Some(0) {
                return Err(UnifiedConfigError::invalid_setting(
                    "test.sim.max_turns",
                    "0".to_owned(),
                    "at least 1 turn",
                ));
            }
        }
    }
    // One spelling per table, even `beam_projects = []`: the pair would be
    // ambiguous when layers resolve them as one setting.
    if ov.project.beam.is_some() && ov.project.beam_projects.is_some() {
        return Err(UnifiedConfigError::invalid_setting(
            "project.beam_projects",
            "both `beam` and `beam_projects`".to_owned(),
            "either `project.beam` or `[[project.beam_projects]]`, not both",
        ));
    }
    if let Some(beam) = &ov.project.beam {
        validate_beam_build_spec(beam, "project.beam")?;
    }
    if let Some(beam_projects) = &ov.project.beam_projects {
        for spec in beam_projects {
            validate_beam_build_spec(spec, "project.beam_projects")?;
        }
    }
    if let Some(apps) = &ov.project.applications {
        let mut seen = std::collections::BTreeSet::new();
        for app in apps {
            if !valid_app_or_profile_ident(&app.name) {
                return Err(UnifiedConfigError::invalid_setting(
                    "project.applications.name",
                    app.name.clone(),
                    "a valid OTP application name",
                ));
            }
            if let Some(vsn) = &app.version
                && !valid_app_or_profile_ident(vsn)
            {
                return Err(UnifiedConfigError::invalid_setting(
                    "project.applications.version",
                    vsn.clone(),
                    "a valid literal application version",
                ));
            }
            if app.path.as_os_str().is_empty() {
                return Err(UnifiedConfigError::invalid_setting(
                    "project.applications.path",
                    String::new(),
                    "a non-empty directory path",
                ));
            }
            if !seen.insert(app.name.as_str()) {
                return Err(UnifiedConfigError::invalid_setting(
                    "project.applications.name",
                    app.name.clone(),
                    "unique application names (declared more than once)",
                ));
            }
        }
    }
    if let Some(profile) = &ov.rust.cargo_profile
        && profile.trim().is_empty()
    {
        return Err(UnifiedConfigError::invalid_setting(
            "rust.cargo_profile",
            profile.clone(),
            "a non-empty Cargo profile name",
        ));
    }
    for (field, val) in [
        ("vm.schedulers", ov.vm.schedulers),
        ("vm.dirty_cpu_schedulers", ov.vm.dirty_cpu_schedulers),
        ("vm.dirty_io_schedulers", ov.vm.dirty_io_schedulers),
        ("vm.async_threads", ov.vm.async_threads),
    ] {
        if let Some(n) = val
            && !(1..=MAX_SCHEDULER_THREADS).contains(&n)
        {
            return Err(UnifiedConfigError::invalid_setting(
                field,
                n.to_string(),
                "1..=1024",
            ));
        }
    }
    if let Some(n) = ov.limits.max_processes
        && !(MIN_PROCESS_LIMIT..=MAX_PROCESS_LIMIT).contains(&n)
    {
        return Err(UnifiedConfigError::invalid_setting(
            "limits.max_processes",
            n.to_string(),
            "1024..=134217727",
        ));
    }
    if let Some(n) = ov.limits.max_atoms
        && !(MIN_ATOM_LIMIT..=MAX_ATOM_LIMIT).contains(&n)
    {
        return Err(UnifiedConfigError::invalid_setting(
            "limits.max_atoms",
            n.to_string(),
            "8192..=2147483647",
        ));
    }
    if let Some(words) = ov.limits.default_max_heap_words
        && words as u64 > u64::MAX >> 3
    {
        return Err(UnifiedConfigError::invalid_setting(
            "limits.default_max_heap_words",
            words.to_string(),
            "a word count that fits in 61 bits",
        ));
    }
    if let Some(n) = ov.limits.max_ets_tables
        && !(1..=MAX_ETS_LIMIT).contains(&n)
    {
        return Err(UnifiedConfigError::invalid_setting(
            "limits.max_ets_tables",
            n.to_string(),
            "1..=2147483647",
        ));
    }
    if let Some(n) = ov.limits.max_ports
        && !(MIN_PORT_LIMIT..=MAX_PORT_LIMIT).contains(&n)
    {
        return Err(UnifiedConfigError::invalid_setting(
            "limits.max_ports",
            n.to_string(),
            "1024..=134217727",
        ));
    }
    if let Some(cm) = &ov.node.cookie_mode
        && parse_cookie_mode(cm).is_none()
    {
        return Err(UnifiedConfigError::invalid_setting(
            "node.cookie_mode",
            cm.clone(),
            "\"auto-mint\", \"warn-if-missing\", or \"fail-if-missing\"",
        ));
    }
    if let Some(epmd) = &ov.node.epmd
        && epmd.parse::<SocketAddr>().is_err()
    {
        return Err(UnifiedConfigError::invalid_setting(
            "node.epmd",
            epmd.clone(),
            "an IP:port socket address such as \"127.0.0.1:4369\" or \"[::1]:4369\"",
        ));
    }
    if let Some([lo, hi]) = ov.node.port_range
        && (lo == 0 || lo > hi)
    {
        return Err(UnifiedConfigError::invalid_setting(
            "node.port_range",
            format!("[{lo}, {hi}]"),
            "[min, max] with 1 <= min <= max",
        ));
    }
    if let Some(tls) = &ov.node.tls
        && let Some(verify) = &tls.verify
        && parse_dist_tls_verify(verify).is_none()
    {
        return Err(UnifiedConfigError::invalid_setting(
            "node.tls.verify",
            verify.clone(),
            "\"mutual\" or \"server\"",
        ));
    }
    if let Some(level) = &ov.logging.level
        && !VALID_LOG_LEVELS.contains(&level.as_str())
    {
        return Err(UnifiedConfigError::invalid_setting(
            "logging.level",
            level.clone(),
            "an OTP log level (emergency..debug, all, or none)",
        ));
    }
    if let Some(fmt_str) = &ov.logging.format
        && !matches!(fmt_str.as_str(), "text" | "json")
    {
        return Err(UnifiedConfigError::invalid_setting(
            "logging.format",
            fmt_str.clone(),
            "\"text\" or \"json\"",
        ));
    }
    if let Some(cap) = ov.logging.ring_capacity
        && !(1..=MAX_LOG_RING_CAPACITY).contains(&cap)
    {
        return Err(UnifiedConfigError::invalid_setting(
            "logging.ring_capacity",
            cap.to_string(),
            "1..=1048576",
        ));
    }
    if let Some(bind) = &ov.observability.health_bind
        && bind.parse::<SocketAddr>().is_err()
    {
        return Err(UnifiedConfigError::invalid_setting(
            "observability.health_bind",
            bind.clone(),
            "an IP:port socket address such as \"127.0.0.1:8080\" or \"[::1]:8080\"",
        ));
    }
    if let Some(cd) = &ov.observability.crashdump
        && let Some(fmt_str) = &cd.format
        && CrashdumpFormat::parse(fmt_str).is_none()
    {
        return Err(UnifiedConfigError::invalid_setting(
            "observability.crashdump.format",
            fmt_str.clone(),
            "\"both\", \"cbor\", or \"text\"",
        ));
    }
    // The dump budget is whole seconds, like `ERL_CRASH_DUMP_SECONDS`, and 0
    // turns dumps off, so a subsecond remainder would truncate silently.
    if let Some(cd) = &ov.observability.crashdump
        && let Some(timeout) = cd.timeout
        && !timeout.as_millis().is_multiple_of(1_000)
    {
        return Err(UnifiedConfigError::invalid_setting(
            "observability.crashdump.timeout",
            timeout.to_string(),
            "a whole number of seconds such as \"30s\" (\"0s\" disables crashdumps)",
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Subcommand defaults, target-family matching, CLI & Env rungs
// ---------------------------------------------------------------------------

/// CLI workflow context determining the default profile and `dreamvm.local.toml` eligibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SubcommandKind {
    /// `dreamvm dev`: defaults to `"dev"` profile, loads `dreamvm.local.toml`.
    #[default]
    Dev,
    /// `dreamvm run`: defaults to `"dev"` profile, loads `dreamvm.local.toml`.
    Run,
    /// `dreamvm test`: defaults to `"test"` profile, loads `dreamvm.local.toml`.
    Test,
    /// `dreamvm build`: defaults to `"prod"` profile, **never** loads `dreamvm.local.toml`.
    Build,
    /// `dreamvm daemon`: defaults to `"prod"` profile, loads `dreamvm.local.toml` unless `--locked`.
    Daemon,
}

impl SubcommandKind {
    /// Built-in profile name selected when neither `--profile` nor `DREAMVM_PROFILE` is set.
    #[must_use]
    pub const fn default_profile(self) -> &'static str {
        match self {
            Self::Dev | Self::Run => "dev",
            Self::Test => "test",
            Self::Build | Self::Daemon => "prod",
        }
    }

    /// Whether `dreamvm.local.toml` may participate (when `--locked` is false):
    /// every subcommand except [`SubcommandKind::Build`] — Dev, Run, Test, and
    /// unlocked Daemon each load it; Build never does.
    #[must_use]
    pub const fn allows_local_override(self) -> bool {
        !matches!(self, Self::Build)
    }
}

/// Host target triple for the compiled binary.
#[must_use]
pub const fn host_target_triple() -> &'static str {
    if cfg!(all(
        target_arch = "x86_64",
        target_os = "linux",
        target_env = "musl"
    )) {
        "x86_64-unknown-linux-musl"
    } else if cfg!(all(target_arch = "x86_64", target_os = "linux")) {
        "x86_64-unknown-linux-gnu"
    } else if cfg!(all(
        target_arch = "aarch64",
        target_os = "linux",
        target_env = "musl"
    )) {
        "aarch64-unknown-linux-musl"
    } else if cfg!(all(target_arch = "aarch64", target_os = "linux")) {
        "aarch64-unknown-linux-gnu"
    } else if cfg!(all(target_arch = "aarch64", target_os = "macos")) {
        "aarch64-apple-darwin"
    } else if cfg!(all(target_arch = "x86_64", target_os = "macos")) {
        "x86_64-apple-darwin"
    } else if cfg!(all(target_arch = "x86_64", target_os = "windows")) {
        "x86_64-pc-windows-msvc"
    } else if cfg!(target_arch = "wasm32") {
        "wasm32-wasip2"
    } else {
        "unknown-target"
    }
}

/// Specificity rank (`1..=4`) if `[targets.<key>]` applies to `active_target`, or `None` if disjoint.
///
/// Applied in ascending specificity order (`1 -> 4`) so exact target triples override family
/// aliases (`[targets."aarch64-apple-ios"]` beats `[targets.ios]`, which beats `[targets.unix]`).
#[must_use]
pub fn target_key_specificity(key: &str, active_target: &str) -> Option<u8> {
    if key == active_target {
        return Some(4);
    }
    let is_ios = active_target.contains("-apple-ios") || active_target == "ios";
    let is_tvos = active_target.contains("-apple-tvos") || active_target == "tvos";
    let is_macos = active_target.contains("-apple-darwin") || active_target == "macos";
    let is_wasm32 = active_target.starts_with("wasm32") || active_target == "wasm32";
    let is_musl = active_target.contains("linux-musl") || active_target == "musl-pid1";
    let is_linux = active_target.contains("-linux-") || is_musl || active_target == "linux";
    let is_windows = active_target.contains("-windows-") || active_target == "windows";
    let is_unix = is_linux || is_macos || is_ios || is_tvos || active_target.contains("bsd");

    match key {
        "linux-musl" if is_musl => Some(3),
        "ios" if is_ios => Some(2),
        "tvos" if is_tvos => Some(2),
        "macos" if is_macos => Some(2),
        "wasm32" if is_wasm32 => Some(2),
        "linux" if is_linux => Some(2),
        "windows" if is_windows => Some(2),
        "unix" if is_unix => Some(1),
        _ => None,
    }
}

/// Winning provenance rung in the deterministic 8-rung precedence ladder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigRung {
    /// Rung 1: CLI flags (`--schedulers`, `--log-level`, `--name`, ...).
    Cli,
    /// Rung 1, below DREAM's own flags: an `erl` flag such as `-sname` or
    /// `-setcookie` from the command line, `ERL_FLAGS`, or `vm.args`.
    LaunchFlags,
    /// Rung 2: Specific environment variable (`DREAMVM_LOG_LEVEL`, `DREAMVM_MAX_MEMORY`, ...).
    Env(&'static str),
    /// Rung 3: External operator file (`--config <path>` or `DREAMVM_CONFIG=<path>`).
    RuntimeFile(PathBuf),
    /// Rung 4: Local developer override (`dreamvm.local.toml`, skipped in `build` / `--locked`).
    LocalFile,
    /// Rung 5: Matching `[targets.<key>]` overlay in `dreamvm.toml`.
    Target(String),
    /// Rung 6: Active `[profiles.<name>]` overlay in `dreamvm.toml`.
    Profile(String),
    /// Rung 7: Base tables in `dreamvm.toml`.
    BaseFile,
    /// Between rungs 7 and 8: a file of the OTP release or application
    /// configuration being launched, such as `releases/COOKIE`.
    Discovered(&'static str),
    /// Rung 8: Built-in VM default.
    Default,
}

impl ConfigRung {
    /// Canonical provenance tag printed by `dreamvm config effective`.
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Cli => "cli".to_owned(),
            Self::LaunchFlags => "erl-flags".to_owned(),
            Self::Discovered(source) => format!("discovered:{source}"),
            Self::Env(var) => format!("env:{var}"),
            Self::RuntimeFile(p) => {
                if p.as_os_str().is_empty() {
                    "runtime-file".to_owned()
                } else {
                    format!("runtime-file:{}", p.display())
                }
            }
            Self::LocalFile => "local:dreamvm.local.toml".to_owned(),
            Self::Target(t) => format!("target:{t}"),
            Self::Profile(p) => format!("profile:{p}"),
            Self::BaseFile => "base:dreamvm.toml".to_owned(),
            Self::Default => "default".to_owned(),
        }
    }
}

impl fmt::Display for ConfigRung {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.label())
    }
}

/// Settings an `erl` flag stream selects, ranked directly below DREAM's own
/// command-line flags. [`project_launch_stream`](super::project_launch_stream)
/// builds one.
///
/// Its `Debug` output redacts the distribution cookie.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct LaunchOverrides {
    /// Node name and domain from `-sname`, else `-name`.
    pub node: Option<(String, NodeNameMode)>,
    /// This node's cookie from `-setcookie`, or `nocookie` from `-nocookie`.
    pub cookie: Option<String>,
    /// `-mode interactive|embedded|minimal`.
    pub boot_mode: Option<BootMode>,
}

impl fmt::Debug for LaunchOverrides {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            node,
            cookie,
            boot_mode,
        } = self;
        f.debug_struct("LaunchOverrides")
            .field("node", node)
            .field("cookie", &cookie.as_ref().map(|_| "<redacted>"))
            .field("boot_mode", boot_mode)
            .finish()
    }
}

/// Rung 1 (highest): CLI flags passed directly to `dreamvm`.
///
/// Its `Debug` output redacts the distribution cookie.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct UnifiedCliOverrides {
    /// `--profile <name>`.
    pub profile: Option<String>,
    /// `--target <triple>`.
    pub target: Option<String>,
    /// `--manifest <path>` explicit project manifest path (Rung 7 `base_file`,
    /// replacing automatic `dreamvm.toml` discovery).
    pub manifest_path: Option<PathBuf>,
    /// `--config <path>` external operator runtime overlay (Rung 3 `runtime_file`,
    /// layered over `base_file` when present or standalone when no manifest exists).
    pub config_path: Option<PathBuf>,
    /// `--locked` reproducible mode (ignores `dreamvm.local.toml`).
    pub locked: bool,
    /// `--schedulers <n>`.
    pub schedulers: Option<usize>,
    /// `--dirty-cpu-schedulers <n>`.
    pub dirty_cpu_schedulers: Option<usize>,
    /// `--dirty-io-schedulers <n>`.
    pub dirty_io_schedulers: Option<usize>,
    /// `--async-threads <n>`.
    pub async_threads: Option<usize>,
    /// `--max-memory <bytes>`.
    pub max_memory: Option<ByteSize>,
    /// `--max-processes <n>`.
    pub max_processes: Option<usize>,
    /// `--name` / `--sname`.
    pub node_name: Option<String>,
    /// Qualification mode paired with `node_name`.
    pub node_name_mode: Option<NodeNameMode>,
    /// `--cookie <value>`.
    pub cookie: Option<String>,
    /// `--epmd-mode <mode>`.
    pub epmd_mode: Option<UnifiedEpmdMode>,
    /// `--epmd-address <ip:port>` (parsed as [`SocketAddr`]).
    pub epmd: Option<SocketAddr>,
    /// `--log-level <level>`.
    pub log_level: Option<String>,
    /// `--log-format <text|json>`.
    pub log_format: Option<String>,
    /// `--healthz-addr <ip:port>` (parsed as [`SocketAddr`]).
    pub health_bind: Option<SocketAddr>,
    /// `--crashdump-format <both|cbor|text>`.
    pub crashdump_format: Option<CrashdumpFormat>,
    /// `--codegen <jit|aot|aot-only|aot-closed>`.
    pub codegen: Option<BuildCodegen>,
    /// `--snapshot`.
    pub snapshot: Option<bool>,
    /// `--shake <none|modules|deep>`.
    pub shake: Option<TreeShakeMode>,
    /// `--slice-reductions <N|cooperative>`.
    pub slice_reductions: Option<SlicePolicyConfig>,
    /// Settings from `erl` flags, below every explicit flag above.
    pub launch: LaunchOverrides,
}

impl fmt::Debug for UnifiedCliOverrides {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            profile,
            target,
            manifest_path,
            config_path,
            locked,
            schedulers,
            dirty_cpu_schedulers,
            dirty_io_schedulers,
            async_threads,
            max_memory,
            max_processes,
            node_name,
            node_name_mode,
            cookie,
            epmd_mode,
            epmd,
            log_level,
            log_format,
            health_bind,
            crashdump_format,
            codegen,
            snapshot,
            shake,
            slice_reductions,
            launch,
        } = self;
        f.debug_struct("UnifiedCliOverrides")
            .field("profile", profile)
            .field("target", target)
            .field("manifest_path", manifest_path)
            .field("config_path", config_path)
            .field("locked", locked)
            .field("schedulers", schedulers)
            .field("dirty_cpu_schedulers", dirty_cpu_schedulers)
            .field("dirty_io_schedulers", dirty_io_schedulers)
            .field("async_threads", async_threads)
            .field("max_memory", max_memory)
            .field("max_processes", max_processes)
            .field("node_name", node_name)
            .field("node_name_mode", node_name_mode)
            .field("cookie", &cookie.as_ref().map(|_| "<redacted>"))
            .field("epmd_mode", epmd_mode)
            .field("epmd", epmd)
            .field("log_level", log_level)
            .field("log_format", log_format)
            .field("health_bind", health_bind)
            .field("crashdump_format", crashdump_format)
            .field("codegen", codegen)
            .field("snapshot", snapshot)
            .field("shake", shake)
            .field("slice_reductions", slice_reductions)
            .field("launch", launch)
            .finish()
    }
}

/// `RELEASE_DISTRIBUTION`, as Mix release launchers export it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseDistribution {
    /// `name`: a long node name.
    Name,
    /// `sname`: a short node name.
    Sname,
    /// `none`: no distribution.
    None,
}

/// Rung 2: Recognized `DREAMVM_*`, `ERL_*`, and `RELEASE_*` environment variables with source var names.
///
/// An empty variable counts as unset, except `DREAMVM_COOKIE`, where an empty
/// value disables the configured cookie as `erl -nocookie` does.
///
/// Its `Debug` output redacts the distribution cookie.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct UnifiedEnvOverrides {
    /// `DREAMVM_PROFILE`.
    pub profile: Option<String>,
    /// `DREAMVM_TARGET`.
    pub target: Option<String>,
    /// `DREAMVM_MANIFEST`.
    pub manifest_path: Option<PathBuf>,
    /// `DREAMVM_CONFIG`.
    pub config_path: Option<PathBuf>,
    /// `DREAMVM_SCHEDULERS`.
    pub schedulers: Option<(usize, &'static str)>,
    /// `DREAMVM_DIRTY_CPU_SCHEDULERS`.
    pub dirty_cpu_schedulers: Option<(usize, &'static str)>,
    /// `DREAMVM_DIRTY_IO_SCHEDULERS`.
    pub dirty_io_schedulers: Option<(usize, &'static str)>,
    /// `DREAMVM_ASYNC_THREADS`.
    pub async_threads: Option<(usize, &'static str)>,
    /// `DREAMVM_MAX_MEMORY`.
    pub max_memory: Option<(ByteSize, &'static str)>,
    /// `DREAMVM_MAX_PROCESSES`.
    pub max_processes: Option<(usize, &'static str)>,
    /// `DREAMVM_MAX_ATOMS`.
    pub max_atoms: Option<(usize, &'static str)>,
    /// `DREAMVM_MAX_ETS_TABLES`.
    pub max_ets_tables: Option<(usize, &'static str)>,
    /// `DREAMVM_MAX_PORTS`.
    pub max_ports: Option<(usize, &'static str)>,
    /// `DREAMVM_NODE`.
    pub node_name: Option<(String, &'static str)>,
    /// `RELEASE_NODE`, below `DREAMVM_NODE`.
    pub release_node: Option<String>,
    /// `RELEASE_DISTRIBUTION`: the node name domain, or no distribution.
    pub release_distribution: Option<ReleaseDistribution>,
    /// `DREAMVM_COOKIE`, else `ERL_COOKIE`. `None` in the pair is
    /// `DREAMVM_COOKIE=""`, which disables the cookie.
    pub cookie: Option<(Option<String>, &'static str)>,
    /// `RELEASE_COOKIE`, a release default that ranks below `dreamvm.toml`.
    pub release_cookie: Option<String>,
    /// `DREAMVM_COOKIE_MODE`.
    pub cookie_mode: Option<(CookieMode, &'static str)>,
    /// `DREAMVM_EPMD_MODE`.
    pub epmd_mode: Option<(UnifiedEpmdMode, &'static str)>,
    /// `DREAMVM_EPMD_ADDRESS`, else `DREAMVM_EPMD_PORT` or `ERL_EPMD_PORT`
    /// (default 4369) at the first IP address in `ERL_EPMD_ADDRESS` (default
    /// `127.0.0.1`).
    ///
    /// `ERL_EPMD_ADDRESS` lists the addresses the `epmd` daemon listens on.
    /// Connecting to the first of them is DREAM's policy, not an OTP rule.
    pub epmd: Option<(SocketAddr, &'static str)>,
    /// `ERL_DIST_PORT`.
    pub erl_dist_port: Option<(u16, &'static str)>,
    /// `DREAMVM_LOG_LEVEL`.
    pub log_level: Option<(String, &'static str)>,
    /// `DREAMVM_LOG_FORMAT`.
    pub log_format: Option<(String, &'static str)>,
    /// `DREAMVM_LOG_FILE`.
    pub log_file: Option<(PathBuf, &'static str)>,
    /// `DREAMVM_HEALTH_BIND`.
    pub health_bind: Option<(SocketAddr, &'static str)>,
    /// `DREAMVM_CRASHDUMP_FORMAT`.
    pub crashdump_format: Option<(CrashdumpFormat, &'static str)>,
    /// `ERL_CRASH_DUMP`.
    pub crashdump_path: Option<(PathBuf, &'static str)>,
    /// `ERL_CRASH_DUMP_SECONDS`.
    pub crashdump_timeout: Option<(DurationSpec, &'static str)>,
    /// `DREAMVM_SLICE_REDUCTIONS`.
    pub slice_reductions: Option<(SlicePolicyConfig, &'static str)>,
    /// `DREAMVM_TLS_CERT`.
    pub tls_cert: Option<(PathBuf, &'static str)>,
    /// `DREAMVM_TLS_KEY`.
    pub tls_key: Option<(PathBuf, &'static str)>,
    /// `DREAMVM_TLS_CA`.
    pub tls_ca: Option<(PathBuf, &'static str)>,
    /// `DREAMVM_OTP_ROOT`.
    pub otp_root: Option<(PathBuf, &'static str)>,
    /// `DREAMVM_ELIXIR_ROOT`.
    pub elixir_root: Option<(PathBuf, &'static str)>,
    /// `HEART_COMMAND`.
    pub heart_command: Option<OsString>,
    /// `RELEASE_VSN`, `RELEASE_ROOT`, `RELEASE_TMP`, and `RELEASE_PROG`.
    pub release: ReleaseConfig,
}

impl fmt::Debug for UnifiedEnvOverrides {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            profile,
            target,
            manifest_path,
            config_path,
            schedulers,
            dirty_cpu_schedulers,
            dirty_io_schedulers,
            async_threads,
            max_memory,
            max_processes,
            max_atoms,
            max_ets_tables,
            max_ports,
            node_name,
            release_node,
            release_distribution,
            cookie,
            release_cookie,
            cookie_mode,
            epmd_mode,
            epmd,
            erl_dist_port,
            log_level,
            log_format,
            log_file,
            health_bind,
            crashdump_format,
            crashdump_path,
            crashdump_timeout,
            slice_reductions,
            tls_cert,
            tls_key,
            tls_ca,
            otp_root,
            elixir_root,
            heart_command,
            release,
        } = self;
        f.debug_struct("UnifiedEnvOverrides")
            .field("profile", profile)
            .field("target", target)
            .field("manifest_path", manifest_path)
            .field("config_path", config_path)
            .field("schedulers", schedulers)
            .field("dirty_cpu_schedulers", dirty_cpu_schedulers)
            .field("dirty_io_schedulers", dirty_io_schedulers)
            .field("async_threads", async_threads)
            .field("max_memory", max_memory)
            .field("max_processes", max_processes)
            .field("max_atoms", max_atoms)
            .field("max_ets_tables", max_ets_tables)
            .field("max_ports", max_ports)
            .field("node_name", node_name)
            .field("release_node", release_node)
            .field("release_distribution", release_distribution)
            .field(
                "cookie",
                &cookie.as_ref().map(|(_, src)| ("<redacted>", *src)),
            )
            .field(
                "release_cookie",
                &release_cookie.as_ref().map(|_| "<redacted>"),
            )
            .field("cookie_mode", cookie_mode)
            .field("epmd_mode", epmd_mode)
            .field("epmd", epmd)
            .field("erl_dist_port", erl_dist_port)
            .field("log_level", log_level)
            .field("log_format", log_format)
            .field("log_file", log_file)
            .field("health_bind", health_bind)
            .field("crashdump_format", crashdump_format)
            .field("crashdump_path", crashdump_path)
            .field("crashdump_timeout", crashdump_timeout)
            .field("slice_reductions", slice_reductions)
            .field("tls_cert", tls_cert)
            .field("tls_key", tls_key)
            .field("tls_ca", tls_ca)
            .field("otp_root", otp_root)
            .field("elixir_root", elixir_root)
            .field("heart_command", heart_command)
            .field("release", release)
            .finish()
    }
}

impl UnifiedEnvOverrides {
    /// Read and validate recognized environment variables from the process environment.
    ///
    /// # Errors
    ///
    /// Returns [`UnifiedConfigError::InvalidSetting`] when a recognized text variable has
    /// invalid UTF-8 or fails range/format validation. The `ERL_CRASH_DUMP` path may be any
    /// OS string.
    pub fn from_process_env() -> Result<Self, UnifiedConfigError> {
        Self::from_lookup(|k| std::env::var_os(k))
    }

    /// Read and validate recognized environment variables from a custom lookup closure (sans-I/O).
    ///
    /// # Errors
    ///
    /// Returns [`UnifiedConfigError::InvalidSetting`] when a recognized text variable has
    /// invalid UTF-8 or fails range/format validation. The `ERL_CRASH_DUMP` path may be any
    /// OS string.
    pub fn from_lookup<F>(get: F) -> Result<Self, UnifiedConfigError>
    where
        F: Fn(&str) -> Option<OsString>,
    {
        let env_text =
            |var: &'static str, keep_empty: bool| -> Result<Option<String>, UnifiedConfigError> {
                get(var)
                    .filter(|value| keep_empty || !value.is_empty())
                    .map(|value| {
                        value.into_string().map_err(|bad| {
                            UnifiedConfigError::invalid_setting(
                                var,
                                bad.to_string_lossy(),
                                "valid UTF-8 text",
                            )
                        })
                    })
                    .transpose()
            };
        let text = |var: &'static str| env_text(var, false);

        let parse_bounded_usize =
            |var: &'static str,
             min: usize,
             max: usize,
             expected: &'static str|
             -> Result<Option<(usize, &'static str)>, UnifiedConfigError> {
                let Some(raw) = text(var)? else {
                    return Ok(None);
                };
                let n: usize = raw
                    .parse()
                    .ok()
                    .filter(|&n| (min..=max).contains(&n))
                    .ok_or_else(|| UnifiedConfigError::invalid_setting(var, raw, expected))?;
                Ok(Some((n, var)))
            };

        let path_var = |var: &'static str| -> Option<(PathBuf, &'static str)> {
            get(var)
                .filter(|v| !v.is_empty())
                .map(|v| (PathBuf::from(v), var))
        };

        let profile = text("DREAMVM_PROFILE")?;
        let target = text("DREAMVM_TARGET")?;
        let manifest_path = get("DREAMVM_MANIFEST")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        let config_path = get("DREAMVM_CONFIG")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);

        let schedulers =
            parse_bounded_usize("DREAMVM_SCHEDULERS", 1, MAX_SCHEDULER_THREADS, "1..=1024")?;
        let dirty_cpu_schedulers = parse_bounded_usize(
            "DREAMVM_DIRTY_CPU_SCHEDULERS",
            1,
            MAX_SCHEDULER_THREADS,
            "1..=1024",
        )?;
        let dirty_io_schedulers = parse_bounded_usize(
            "DREAMVM_DIRTY_IO_SCHEDULERS",
            1,
            MAX_SCHEDULER_THREADS,
            "1..=1024",
        )?;
        let async_threads = parse_bounded_usize(
            "DREAMVM_ASYNC_THREADS",
            1,
            MAX_SCHEDULER_THREADS,
            "1..=1024",
        )?;

        let max_memory = if let Some(raw) = text("DREAMVM_MAX_MEMORY")? {
            let bs =
                ByteSize::parse(&raw).map_err(|cause| UnifiedConfigError::InvalidSettingCause {
                    field: "DREAMVM_MAX_MEMORY".to_owned(),
                    value: raw,
                    expected: "a non-negative byte integer or `<count><unit>` with unit \
                               B, KiB, MiB, GiB, TiB, KB, MB, GB, or TB",
                    cause,
                })?;
            Some((bs, "DREAMVM_MAX_MEMORY"))
        } else {
            None
        };

        let max_processes = parse_bounded_usize(
            "DREAMVM_MAX_PROCESSES",
            MIN_PROCESS_LIMIT,
            MAX_PROCESS_LIMIT,
            "1024..=134217727",
        )?;
        let max_atoms = parse_bounded_usize(
            "DREAMVM_MAX_ATOMS",
            MIN_ATOM_LIMIT,
            MAX_ATOM_LIMIT,
            "8192..=2147483647",
        )?;
        let max_ets_tables =
            parse_bounded_usize("DREAMVM_MAX_ETS_TABLES", 1, MAX_ETS_LIMIT, "1..=2147483647")?;
        let max_ports = parse_bounded_usize(
            "DREAMVM_MAX_PORTS",
            MIN_PORT_LIMIT,
            MAX_PORT_LIMIT,
            "1024..=134217727",
        )?;

        let subst_from_lookup = |raw: &str| -> String {
            substitute_env_vars_with(raw, |var_name| {
                get(var_name).and_then(|v| v.into_string().ok())
            })
        };

        let release_distribution = text("RELEASE_DISTRIBUTION")?
            .map(|raw| match raw.as_str() {
                "name" => Ok(ReleaseDistribution::Name),
                "sname" => Ok(ReleaseDistribution::Sname),
                "none" => Ok(ReleaseDistribution::None),
                _ => Err(UnifiedConfigError::invalid_setting(
                    "RELEASE_DISTRIBUTION",
                    raw,
                    "name, sname, or none",
                )),
            })
            .transpose()?;
        let node_text = |var: &'static str| -> Result<Option<String>, UnifiedConfigError> {
            Ok(text(var)?
                .map(|raw| subst_from_lookup(&raw))
                .filter(|name| !name.is_empty()))
        };
        let node_name = node_text("DREAMVM_NODE")?.map(|name| (name, "DREAMVM_NODE"));
        let release_node = node_text("RELEASE_NODE")?;

        let cookie = match env_text("DREAMVM_COOKIE", true)? {
            Some(raw) => Some((
                (!raw.is_empty()).then(|| subst_from_lookup(&raw)),
                "DREAMVM_COOKIE",
            )),
            None => text("ERL_COOKIE")?.map(|raw| (Some(subst_from_lookup(&raw)), "ERL_COOKIE")),
        };
        let release_cookie = text("RELEASE_COOKIE")?.map(|raw| subst_from_lookup(&raw));

        let cookie_mode = if let Some(raw) = text("DREAMVM_COOKIE_MODE")? {
            let mode = parse_cookie_mode(&raw).ok_or(UnifiedConfigError::invalid_setting(
                "DREAMVM_COOKIE_MODE",
                raw,
                "auto-mint, warn-if-missing, or fail-if-missing",
            ))?;
            Some((mode, "DREAMVM_COOKIE_MODE"))
        } else {
            None
        };

        let epmd_mode = if let Some(raw) = text("DREAMVM_EPMD_MODE")? {
            let mode =
                UnifiedEpmdMode::parse_mode(&raw).ok_or(UnifiedConfigError::invalid_setting(
                    "DREAMVM_EPMD_MODE",
                    raw,
                    "auto, embedded, external, private, or none",
                ))?;
            Some((mode, "DREAMVM_EPMD_MODE"))
        } else {
            None
        };

        let epmd = if let Some(raw) = text("DREAMVM_EPMD_ADDRESS")? {
            let addr = raw.parse::<SocketAddr>().map_err(|_| {
                UnifiedConfigError::invalid_setting(
                    "DREAMVM_EPMD_ADDRESS",
                    raw,
                    "an IP:port socket address such as \"127.0.0.1:4369\" or \"[::1]:4369\"",
                )
            })?;
            Some((addr, "DREAMVM_EPMD_ADDRESS"))
        } else {
            let mut port = None;
            for var in ["DREAMVM_EPMD_PORT", "ERL_EPMD_PORT"] {
                if let Some(raw) = text(var)? {
                    let parsed = raw.parse::<u16>().ok().filter(|&port| port > 0);
                    let parsed = parsed.ok_or_else(|| {
                        UnifiedConfigError::invalid_setting(var, raw, "a TCP port in 1..=65535")
                    })?;
                    port = port.or(Some((parsed, var)));
                }
            }
            let host = text("ERL_EPMD_ADDRESS")?
                .map(|list| {
                    list.split(',')
                        .find_map(|entry| entry.trim().parse::<IpAddr>().ok())
                        .ok_or_else(|| {
                            UnifiedConfigError::invalid_setting(
                                "ERL_EPMD_ADDRESS",
                                list.clone(),
                                "a comma-separated list with at least one IPv4 or IPv6 address",
                            )
                        })
                })
                .transpose()?;
            let localhost = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);
            match (port, host) {
                (Some((port, var)), host) => {
                    Some((SocketAddr::new(host.unwrap_or(localhost), port), var))
                }
                (None, Some(host)) => {
                    Some((SocketAddr::new(host, DEFAULT_EPMD_PORT), "ERL_EPMD_ADDRESS"))
                }
                (None, None) => None,
            }
        };

        let erl_dist_port = if let Some(raw) = text("ERL_DIST_PORT")? {
            let p = raw.parse::<u16>().ok().filter(|&p| p > 0).ok_or(
                UnifiedConfigError::invalid_setting(
                    "ERL_DIST_PORT",
                    raw,
                    "a TCP port in 1..=65535",
                ),
            )?;
            Some((p, "ERL_DIST_PORT"))
        } else {
            None
        };

        let log_level = if let Some(raw) = text("DREAMVM_LOG_LEVEL")? {
            if !VALID_LOG_LEVELS.contains(&raw.as_str()) {
                return Err(UnifiedConfigError::invalid_setting(
                    "DREAMVM_LOG_LEVEL",
                    raw,
                    "an OTP log level (emergency..debug, all, or none)",
                ));
            }
            Some((raw, "DREAMVM_LOG_LEVEL"))
        } else {
            None
        };

        let log_format = if let Some(raw) = text("DREAMVM_LOG_FORMAT")? {
            if !matches!(raw.as_str(), "text" | "json") {
                return Err(UnifiedConfigError::invalid_setting(
                    "DREAMVM_LOG_FORMAT",
                    raw,
                    "\"text\" or \"json\"",
                ));
            }
            Some((raw, "DREAMVM_LOG_FORMAT"))
        } else {
            None
        };

        let log_file = path_var("DREAMVM_LOG_FILE");

        let health_bind = if let Some(raw) = text("DREAMVM_HEALTH_BIND")? {
            let addr = raw.parse::<SocketAddr>().map_err(|_| {
                UnifiedConfigError::invalid_setting(
                    "DREAMVM_HEALTH_BIND",
                    raw,
                    "an IP:port socket address such as \"127.0.0.1:8080\" or \"[::1]:8080\"",
                )
            })?;
            Some((addr, "DREAMVM_HEALTH_BIND"))
        } else {
            None
        };

        let crashdump_format = text("DREAMVM_CRASHDUMP_FORMAT")?
            .map(|raw| {
                CrashdumpFormat::parse(&raw)
                    .map(|format| (format, "DREAMVM_CRASHDUMP_FORMAT"))
                    .ok_or_else(|| {
                        UnifiedConfigError::invalid_setting(
                            "DREAMVM_CRASHDUMP_FORMAT",
                            raw,
                            "\"both\", \"cbor\", or \"text\"",
                        )
                    })
            })
            .transpose()?;
        // Filesystem paths are OS strings, so non-UTF-8 paths are preserved verbatim.
        let crashdump_path = path_var("ERL_CRASH_DUMP");
        let crashdump_timeout = if let Some(raw) = text("ERL_CRASH_DUMP_SECONDS")? {
            let secs: u64 = raw.parse().map_err(|_| {
                UnifiedConfigError::invalid_setting(
                    "ERL_CRASH_DUMP_SECONDS",
                    raw,
                    "a non-negative integer number of seconds",
                )
            })?;
            Some((
                DurationSpec::from_millis(secs.saturating_mul(1_000)),
                "ERL_CRASH_DUMP_SECONDS",
            ))
        } else {
            None
        };
        let slice_reductions = if let Some(raw) = text("DREAMVM_SLICE_REDUCTIONS")? {
            let policy = SlicePolicyConfig::parse(&raw).map_err(|_| {
                UnifiedConfigError::invalid_setting(
                    "DREAMVM_SLICE_REDUCTIONS",
                    raw,
                    "an integer >= 1 or \"cooperative\"",
                )
            })?;
            Some((policy, "DREAMVM_SLICE_REDUCTIONS"))
        } else {
            None
        };

        let tls_cert = path_var("DREAMVM_TLS_CERT");
        let tls_key = path_var("DREAMVM_TLS_KEY");
        let tls_ca = path_var("DREAMVM_TLS_CA");
        let otp_root = path_var("DREAMVM_OTP_ROOT");
        let elixir_root = path_var("DREAMVM_ELIXIR_ROOT");
        let os_var = |var: &str| get(var).filter(|value| !value.is_empty());
        let heart_command = os_var("HEART_COMMAND");
        let release = ReleaseConfig {
            vsn: os_var("RELEASE_VSN"),
            root: os_var("RELEASE_ROOT"),
            tmp: os_var("RELEASE_TMP"),
            prog: os_var("RELEASE_PROG"),
        };

        Ok(Self {
            profile,
            target,
            manifest_path,
            config_path,
            schedulers,
            dirty_cpu_schedulers,
            dirty_io_schedulers,
            async_threads,
            max_memory,
            max_processes,
            max_atoms,
            max_ets_tables,
            max_ports,
            node_name,
            release_node,
            release_distribution,
            cookie,
            release_cookie,
            cookie_mode,
            epmd_mode,
            epmd,
            erl_dist_port,
            log_level,
            log_format,
            log_file,
            health_bind,
            crashdump_format,
            crashdump_path,
            crashdump_timeout,
            slice_reductions,
            tls_cert,
            tls_key,
            tls_ca,
            otp_root,
            elixir_root,
            heart_command,
            release,
        })
    }
}

// ---------------------------------------------------------------------------
// Concrete resolved `EffectiveDreamConfig` + per-field provenance
// ---------------------------------------------------------------------------

/// Concrete post-precedence unified DREAM configuration across build, dev, and VM runtime.
///
/// Its `Debug` output redacts the distribution cookie.
#[derive(Clone, PartialEq, Eq)]
pub struct EffectiveDreamConfig {
    // [project]
    /// Project name (`None` when unnamed).
    pub project_name: Option<String>,
    /// Runtime boot tier (`"none" | "minimal" | "otp" | "elixir"`).
    pub runtime: ProjectRuntime,
    /// Optional default entrypoint (`"my_app:main/0"` or `"mix phx.server"`).
    pub project_entry: Option<String>,
    /// Ordered BEAM build-tool producers from the highest layer that sets
    /// `[[project.beam_projects]]` or `[project.beam]` (a one-element list).
    pub beam_projects: Vec<BeamBuildSpec>,
    /// Explicit OTP application list (`[[project.applications]]`).
    pub applications: Vec<ProjectApplicationSpec>,
    /// Applications started automatically on boot.
    pub start_apps: Vec<String>,
    /// Extra `ebin` directories prepended at boot.
    pub code_paths: Vec<PathBuf>,

    // [rust]
    /// Cargo manifest path (`None` = auto-discover).
    pub rust_manifest: Option<PathBuf>,
    /// Optional Cargo binary target name when a workspace defines multiple binaries.
    pub rust_bin: Option<String>,
    /// Cargo package filter (`empty` = all SDK/Rustler workspace members).
    pub rust_packages: Vec<String>,
    /// Cargo `--features` list.
    pub rust_features: Vec<String>,
    /// Whether Cargo default features remain enabled.
    pub rust_default_features: bool,
    /// Cargo build profile (`"release"` by default).
    pub rust_cargo_profile: String,
    /// Cargo build driver (`cargo` / `zigbuild` / `cross`).
    pub rust_build_tool: RustBuildTool,
    /// Extra `RUSTFLAGS` tokens.
    pub rust_rustflags: Vec<String>,
    /// Modules that get a synthesized `.beam` companion stub. `None` (the key
    /// is absent) derives them from the functions the compiled Rust crates
    /// register, `Some` of an empty list turns stubs off, and any other list
    /// selects exactly those modules.
    pub rust_companion_modules: Option<Vec<String>>,

    // [build]
    /// Optional default output path for `dreamvm build`.
    pub build_output: Option<PathBuf>,
    /// Codegen mode (`jit` / `aot` / `aot-only` / `aot-closed`).
    pub codegen: BuildCodegen,
    /// Emit `.rodata` prevalidated boot snapshot.
    pub snapshot: bool,
    /// Whole-program reachability tree-shaking mode.
    pub shake: TreeShakeMode,
    /// Dynamic modules preserved under tree-shaking.
    pub keep_modules: Vec<String>,
    /// Global backing allocator (`jemalloc` / `mimalloc` / `system`).
    pub allocator: BuildAllocator,
    /// VM runtime feature presets / flags.
    pub runtime_features: Vec<String>,

    // [dev]
    /// Browser + terminal root-cause error overlay.
    pub error_overlay: bool,
    /// Live `config/*.exs` reload without VM restart.
    pub reload_config: bool,
    /// Background dependency fetch/compile + live mount.
    pub reload_deps: bool,
    /// Restart automatically on incompatible state layout change.
    pub restart_on_layout_change: bool,
    /// Block reload on cross-module type drift.
    pub strict_reload_types: bool,

    // [vm]
    /// Normal scheduler thread count (`None` = logical CPU count).
    pub schedulers: Option<usize>,
    /// Dirty CPU scheduler thread count (`None` = matches `schedulers`).
    pub dirty_cpu_schedulers: Option<usize>,
    /// Dirty I/O scheduler thread count.
    pub dirty_io_schedulers: usize,
    /// Tokio worker thread count for `Async` process homes.
    pub async_threads: usize,
    /// Graceful shutdown drain timeout.
    pub shutdown_timeout: DurationSpec,
    /// Code-loading boot mode (`Interactive` by default).
    pub boot_mode: BootMode,
    /// Preemption slice reduction budget (`Preemptive(4000)` by default).
    pub slice_reductions: SlicePolicyConfig,

    // [limits]
    /// Hard `OriginAlloc` memory ceiling (`None` = unlimited).
    pub max_memory: Option<ByteSize>,
    /// Maximum concurrent processes.
    pub max_processes: usize,
    /// Maximum interned atoms.
    pub max_atoms: usize,
    /// Maximum ETS tables.
    pub max_ets_tables: usize,
    /// Maximum open ports.
    pub max_ports: usize,
    /// Default per-process `max_heap_size` in words (`0` = unbounded).
    pub default_max_heap_words: usize,

    // [node]
    /// Distributed node name (`None` = `nonode@nohost`).
    pub node_name: Option<String>,
    /// Short vs long node qualification mode.
    pub node_name_mode: NodeNameMode,
    /// Distribution cookie text. `None` until a selected cookie file is read.
    pub cookie: Option<String>,
    /// Which step of the cookie search won.
    pub cookie_source: CookieSource,
    /// Explicit cookie file path.
    pub cookie_file: Option<PathBuf>,
    /// Missing-cookie policy.
    pub cookie_mode: CookieMode,
    /// EPMD policy.
    pub epmd_mode: UnifiedEpmdMode,
    /// EPMD daemon address.
    pub epmd: Option<SocketAddr>,
    /// Fixed EPMD-less listen port (`ERL_DIST_PORT`).
    pub erl_dist_port: Option<u16>,
    /// Distribution wire transport (`tcp` / `tls` / `quic`).
    pub transport: DistTransport,
    /// Cluster topology (`full_mesh` / `hub_tier`).
    pub topology: ClusterTopology,
    /// Seed peer nodes dialed at startup.
    pub seed_nodes: Vec<String>,
    /// Distribution net tick time.
    pub net_ticktime: DurationSpec,
    /// Distribution listen port range.
    pub port_range: Option<(u16, u16)>,
    /// Distribution TLS material.
    pub node_tls: Option<DistTlsParams>,

    // [logging]
    /// Primary log level.
    pub log_level: String,
    /// Log format (`"text"` or `"json"`).
    pub log_format: String,
    /// In-memory log ring capacity.
    pub log_ring_capacity: usize,
    /// Optional file log target.
    pub log_file: Option<PathBuf>,
    /// Optional size-based log rotation policy.
    pub log_rotation: Option<LogRotation>,

    // [observability]
    /// HTTP `/healthz` and `/readyz` bind address (`None` = disabled).
    pub health_bind: Option<SocketAddr>,
    /// Crashdump configuration.
    pub crashdump: CrashdumpConfig,

    // [toolchain]
    /// Optional filesystem OTP installation root.
    pub toolchain_otp_root: Option<PathBuf>,
    /// Optional filesystem Elixir installation root.
    pub toolchain_elixir_root: Option<PathBuf>,

    // [test]
    /// Optional default simulation scenarios (`[[test.sim]]`).
    pub test_sim: Vec<TestSimScenarioSpec>,
}

// Hand-written so `Debug` redacts the cookie, as the effective reports do.
impl fmt::Debug for EffectiveDreamConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            project_name,
            runtime,
            project_entry,
            beam_projects,
            applications,
            start_apps,
            code_paths,
            rust_manifest,
            rust_bin,
            rust_packages,
            rust_features,
            rust_default_features,
            rust_cargo_profile,
            rust_build_tool,
            rust_rustflags,
            rust_companion_modules,
            build_output,
            codegen,
            snapshot,
            shake,
            keep_modules,
            allocator,
            runtime_features,
            error_overlay,
            reload_config,
            reload_deps,
            restart_on_layout_change,
            strict_reload_types,
            schedulers,
            dirty_cpu_schedulers,
            dirty_io_schedulers,
            async_threads,
            shutdown_timeout,
            boot_mode,
            slice_reductions,
            max_memory,
            max_processes,
            max_atoms,
            max_ets_tables,
            max_ports,
            default_max_heap_words,
            node_name,
            node_name_mode,
            cookie,
            cookie_source,
            cookie_file,
            cookie_mode,
            epmd_mode,
            epmd,
            erl_dist_port,
            transport,
            topology,
            seed_nodes,
            net_ticktime,
            port_range,
            node_tls,
            log_level,
            log_format,
            log_ring_capacity,
            log_file,
            log_rotation,
            health_bind,
            crashdump,
            toolchain_otp_root,
            toolchain_elixir_root,
            test_sim,
        } = self;
        f.debug_struct("EffectiveDreamConfig")
            .field("project_name", project_name)
            .field("runtime", runtime)
            .field("project_entry", project_entry)
            .field("beam_projects", beam_projects)
            .field("applications", applications)
            .field("start_apps", start_apps)
            .field("code_paths", code_paths)
            .field("rust_manifest", rust_manifest)
            .field("rust_bin", rust_bin)
            .field("rust_packages", rust_packages)
            .field("rust_features", rust_features)
            .field("rust_default_features", rust_default_features)
            .field("rust_cargo_profile", rust_cargo_profile)
            .field("rust_build_tool", rust_build_tool)
            .field("rust_rustflags", rust_rustflags)
            .field("rust_companion_modules", rust_companion_modules)
            .field("build_output", build_output)
            .field("codegen", codegen)
            .field("snapshot", snapshot)
            .field("shake", shake)
            .field("keep_modules", keep_modules)
            .field("allocator", allocator)
            .field("runtime_features", runtime_features)
            .field("error_overlay", error_overlay)
            .field("reload_config", reload_config)
            .field("reload_deps", reload_deps)
            .field("restart_on_layout_change", restart_on_layout_change)
            .field("strict_reload_types", strict_reload_types)
            .field("schedulers", schedulers)
            .field("dirty_cpu_schedulers", dirty_cpu_schedulers)
            .field("dirty_io_schedulers", dirty_io_schedulers)
            .field("async_threads", async_threads)
            .field("shutdown_timeout", shutdown_timeout)
            .field("boot_mode", boot_mode)
            .field("slice_reductions", slice_reductions)
            .field("max_memory", max_memory)
            .field("max_processes", max_processes)
            .field("max_atoms", max_atoms)
            .field("max_ets_tables", max_ets_tables)
            .field("max_ports", max_ports)
            .field("default_max_heap_words", default_max_heap_words)
            .field("node_name", node_name)
            .field("node_name_mode", node_name_mode)
            .field("cookie", &cookie.as_ref().map(|_| "<redacted>"))
            .field("cookie_source", cookie_source)
            .field("cookie_file", cookie_file)
            .field("cookie_mode", cookie_mode)
            .field("epmd_mode", epmd_mode)
            .field("epmd", epmd)
            .field("erl_dist_port", erl_dist_port)
            .field("transport", transport)
            .field("topology", topology)
            .field("seed_nodes", seed_nodes)
            .field("net_ticktime", net_ticktime)
            .field("port_range", port_range)
            .field("node_tls", node_tls)
            .field("log_level", log_level)
            .field("log_format", log_format)
            .field("log_ring_capacity", log_ring_capacity)
            .field("log_file", log_file)
            .field("log_rotation", log_rotation)
            .field("health_bind", health_bind)
            .field("crashdump", crashdump)
            .field("toolchain_otp_root", toolchain_otp_root)
            .field("toolchain_elixir_root", toolchain_elixir_root)
            .field("test_sim", test_sim)
            .finish()
    }
}

/// Where Mix compiles a project: its environment (`MIX_ENV`) and build
/// directory (`MIX_BUILD_PATH`, else `_build/<env>` in the Mix project).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MixBuild {
    /// The Mix environment, such as `dev`, `test`, or `prod`.
    pub env: String,
    /// `MIX_BUILD_PATH`, relative to the Mix project when not absolute.
    pub build_path: Option<PathBuf>,
}

impl MixBuild {
    /// Mix environment `env`, building into `_build/<env>`.
    #[must_use]
    pub fn new(env: impl Into<String>) -> Self {
        Self {
            env: env.into(),
            build_path: None,
        }
    }

    /// This build, or the process's `MIX_BUILD_PATH` when that is set.
    #[must_use]
    pub fn with_process_build_path(self) -> Self {
        match std::env::var_os("MIX_BUILD_PATH").filter(|path| !path.is_empty()) {
            Some(path) => Self {
                build_path: Some(PathBuf::from(path)),
                ..self
            },
            None => self,
        }
    }

    /// The build this process selects for `profile`: the process's `MIX_ENV`,
    /// else `prod` and `test` for those profiles and `dev` for every other,
    /// and the process's `MIX_BUILD_PATH`.
    #[must_use]
    pub fn for_profile(profile: &str) -> Self {
        let env = std::env::var("MIX_ENV")
            .ok()
            .filter(|env| !env.is_empty())
            .unwrap_or_else(|| match profile {
                "prod" | "test" => profile.to_owned(),
                _ => "dev".to_owned(),
            });
        Self::new(env).with_process_build_path()
    }

    /// The build directory for the Mix project in `project`: `build_path`
    /// resolved against `project`, else `<project>/_build/<env>`.
    #[must_use]
    pub fn build_dir(&self, project: &Path) -> PathBuf {
        match &self.build_path {
            Some(build) => project.join(build),
            None => project.join("_build").join(&self.env),
        }
    }

    /// `<build>/lib` for the Mix project in `project`.
    #[must_use]
    pub fn lib_dir(&self, project: &Path) -> PathBuf {
        self.build_dir(project).join("lib")
    }
}

impl EffectiveDreamConfig {
    /// Library directories (each holding `<app>/ebin`) that Mix subprojects
    /// compile into under `mix`. Relative paths resolve against `project_dir`.
    #[must_use]
    pub fn mix_lib_dirs(&self, project_dir: &Path, mix: &MixBuild) -> Vec<PathBuf> {
        let mut dirs: Vec<PathBuf> = self
            .beam_projects
            .iter()
            .filter(|spec| spec.kind == BeamProjectKind::Mix)
            .map(|spec| mix.lib_dir(&spec.project_dir(project_dir)))
            .collect();
        dirs.dedup();
        dirs
    }

    /// Library directories for non-Mix BEAM subprojects (rebar3, Gleam) plus
    /// the parent of each `[[project.applications]]` path.
    #[must_use]
    pub fn non_mix_beam_lib_dirs(&self, project_dir: &Path, mix: &MixBuild) -> Vec<PathBuf> {
        let mut dirs: Vec<PathBuf> = self
            .beam_projects
            .iter()
            .filter_map(|spec| {
                let dir = spec.project_dir(project_dir);
                match spec.kind {
                    BeamProjectKind::Mix => None,
                    BeamProjectKind::Rebar3 => Some(
                        dir.join("_build")
                            .join(rebar3_profile(&mix.env))
                            .join("lib"),
                    ),
                    BeamProjectKind::Gleam => Some(dir.join("build/dev/erlang")),
                }
            })
            .collect();
        for app in &self.applications {
            if let Some(parent) = project_dir.join(&app.path).parent() {
                dirs.push(parent.to_path_buf());
            }
        }
        dirs.dedup();
        dirs
    }

    /// Library directories (each holding `<app>/ebin`) that the BEAM
    /// subprojects compile into under `mix` (rebar3 uses the matching
    /// profile), plus the parent of each `[[project.applications]]` path.
    /// Relative paths resolve against `project_dir`.
    #[must_use]
    pub fn beam_lib_dirs(&self, project_dir: &Path, mix: &MixBuild) -> Vec<PathBuf> {
        let mut dirs: Vec<PathBuf> = self
            .beam_projects
            .iter()
            .map(|spec| {
                let dir = spec.project_dir(project_dir);
                match spec.kind {
                    BeamProjectKind::Mix => mix.lib_dir(&dir),
                    BeamProjectKind::Rebar3 => dir
                        .join("_build")
                        .join(rebar3_profile(&mix.env))
                        .join("lib"),
                    BeamProjectKind::Gleam => dir.join("build/dev/erlang"),
                }
            })
            .collect();
        for app in &self.applications {
            if let Some(parent) = project_dir.join(&app.path).parent() {
                dirs.push(parent.to_path_buf());
            }
        }
        dirs.dedup();
        dirs
    }
}

/// The rebar3 profile that matches a Mix environment name.
#[must_use]
pub fn rebar3_profile(mix_env: &str) -> &str {
    match mix_env {
        "test" => "test",
        "prod" => "prod",
        _ => "default",
    }
}

/// JSON value representation for deterministic `dreamvm config effective --json` output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EffectiveJsonValue {
    /// JSON `null`.
    Null,
    /// JSON `true` / `false`.
    Bool(bool),
    /// JSON unsigned integer.
    Uint(u64),
    /// JSON string.
    Str(String),
    /// JSON array of strings.
    StrArray(Vec<String>),
    /// JSON 2-element port-range `[min, max]`.
    PortRange(u16, u16),
    /// JSON array of `[[test.sim]]` scenario objects.
    SimScenarios(Vec<TestSimScenarioSpec>),
}

impl EffectiveJsonValue {
    fn write_json(&self, out: &mut String) {
        match self {
            Self::Null => out.push_str("null"),
            Self::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Self::Uint(n) => {
                let _ = write!(out, "{n}");
            }
            Self::Str(s) => write_escaped_json_str(out, s),
            Self::StrArray(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    write_escaped_json_str(out, item);
                }
                out.push(']');
            }
            Self::PortRange(lo, hi) => {
                let _ = write!(out, "[{lo}, {hi}]");
            }
            Self::SimScenarios(scenarios) => {
                out.push('[');
                for (i, s) in scenarios.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    out.push_str("{ \"module\": ");
                    write_escaped_json_str(out, &s.module);
                    out.push_str(", \"function\": ");
                    match &s.function {
                        Some(f) => write_escaped_json_str(out, f),
                        None => out.push_str("null"),
                    }
                    out.push_str(", \"seeds\": ");
                    match s.seeds {
                        Some(n) => {
                            let _ = write!(out, "{n}");
                        }
                        None => out.push_str("null"),
                    }
                    out.push_str(", \"nodes\": ");
                    match s.nodes {
                        Some(n) => {
                            let _ = write!(out, "{n}");
                        }
                        None => out.push_str("null"),
                    }
                    out.push_str(", \"schedulers\": ");
                    match s.schedulers {
                        Some(n) => {
                            let _ = write!(out, "{n}");
                        }
                        None => out.push_str("null"),
                    }
                    out.push_str(", \"max_turns\": ");
                    match s.max_turns {
                        Some(n) => {
                            let _ = write!(out, "{n}");
                        }
                        None => out.push_str("null"),
                    }
                    out.push_str(", \"chaos\": ");
                    match &s.chaos {
                        Some(c) => write_escaped_json_str(out, c),
                        None => out.push_str("null"),
                    }
                    out.push_str(" }");
                }
                out.push(']');
            }
        }
    }
}

fn write_escaped_json_str(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// `text` with its control characters escaped (`\n`, `\u{1b}`), so it prints
/// on a single line.
fn one_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_control() {
            out.extend(c.escape_default());
        } else {
            out.push(c);
        }
    }
    out
}

/// One resolved setting and its winning 8-rung provenance entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveSettingEntry {
    /// Canonical dotted key path (e.g. `"logging.level"`, `"limits.max_memory"`).
    pub key: &'static str,
    /// Human-readable display value for table output.
    pub display: String,
    /// Typed JSON value for `--json` output.
    pub json: EffectiveJsonValue,
    /// Winning precedence rung.
    pub provenance: ConfigRung,
}

/// Result of resolving all 8 configuration rungs (`dreamvm config effective`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedDreamConfig {
    /// Active profile name (`--profile` > `DREAMVM_PROFILE` > subcommand default).
    pub active_profile: String,
    /// Active target triple (`--target` > `DREAMVM_TARGET` > `build.target` > host target).
    pub active_target: String,
    /// Concrete effective configuration.
    pub effective: EffectiveDreamConfig,
    /// Ordered per-field provenance ledger.
    pub entries: Vec<EffectiveSettingEntry>,
    /// Absolute path of the explicit Rung 3 runtime configuration overlay
    /// (`--config` / `DREAMVM_CONFIG`), when one was applied.
    pub runtime_config_path: Option<PathBuf>,
    /// `HEART_COMMAND` from the host environment.
    pub heart_command: Option<OsString>,
    /// Release metadata from `RELEASE_*`, else the release being launched.
    pub release: ReleaseConfig,
}

impl ResolvedDreamConfig {
    /// Look up the winning [`ConfigRung`] for a dotted setting key (e.g. `"logging.level"`).
    #[must_use]
    pub fn provenance_of(&self, key: &str) -> Option<&ConfigRung> {
        self.entries
            .iter()
            .find(|e| e.key == key)
            .map(|e| &e.provenance)
    }

    /// Use `level`, OTP's `kernel` `logger_level`, unless a DREAM setting
    /// already chose the log level. `source` names where it came from.
    pub fn set_otp_log_level(&mut self, level: &str, source: &'static str) {
        if let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| entry.key == "logging.level" && entry.provenance == ConfigRung::Default)
        {
            level.clone_into(&mut self.effective.log_level);
            level.clone_into(&mut entry.display);
            entry.json = EffectiveJsonValue::Str(level.to_owned());
            entry.provenance = ConfigRung::Discovered(source);
        }
    }

    /// Show the `+` emulator flags of a launch among the settings they replace.
    ///
    /// `schedulers` and `dirty_cpu_schedulers` are the totals the flags produce
    /// on this host. Call it after [`Self::to_vm_config`], which takes the flags
    /// themselves.
    pub fn record_vm_flags(
        &mut self,
        vm_flags: &VmFlags,
        schedulers: usize,
        dirty_cpu_schedulers: usize,
    ) {
        let scheduler_flags =
            !vm_flags.scheduler_ops.is_empty() || vm_flags.scheduler_percentages.is_some();
        // `+S` and `+SP` also cap the dirty CPU scheduler count. A configured
        // count they leave alone keeps its source.
        let dirty_cpu_flags = !vm_flags.dirty_cpu_ops.is_empty()
            || vm_flags.dirty_cpu_percentages.is_some()
            || scheduler_flags
                && self.entries.iter().any(|entry| {
                    entry.key == "vm.dirty_cpu_schedulers"
                        && entry.json != EffectiveJsonValue::Uint(dirty_cpu_schedulers as u64)
                });
        for (key, value) in [
            ("limits.max_processes", vm_flags.max_processes),
            ("limits.max_atoms", vm_flags.atom_table_size),
            ("limits.max_ports", vm_flags.max_ports),
            ("limits.max_ets_tables", vm_flags.max_tables.map(u64::from)),
            ("vm.async_threads", vm_flags.async_threads.map(u64::from)),
            (
                "vm.dirty_io_schedulers",
                vm_flags.dirty_io_schedulers.map(|n| n as u64),
            ),
            (
                "vm.schedulers",
                scheduler_flags.then_some(schedulers as u64),
            ),
            (
                "vm.dirty_cpu_schedulers",
                dirty_cpu_flags.then_some(dirty_cpu_schedulers as u64),
            ),
        ] {
            if let Some(value) = value
                && let Some(entry) = self.entries.iter_mut().find(|entry| entry.key == key)
            {
                entry.display = value.to_string();
                entry.json = EffectiveJsonValue::Uint(value);
                entry.provenance = ConfigRung::LaunchFlags;
            }
        }
    }

    /// Record the text read from the cookie file this resolution selected
    /// ([`CookieSource::CookieFile`] or [`CookieSource::ReleaseFile`]), or
    /// `None` when `releases/COOKIE` does not exist, which leaves the home
    /// directory's cookie file in charge.
    pub fn set_cookie_from_file(&mut self, cookie: Option<String>) {
        if cookie.is_none() {
            self.effective.cookie_source = CookieSource::HomeFile;
        }
        if let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| entry.key == "node.cookie")
        {
            let cleared = cookie_entry(cookie.as_ref(), &self.effective.cookie_source);
            (entry.display, entry.json) = cleared;
            if cookie.is_none() {
                entry.provenance = ConfigRung::Default;
            }
        }
        self.effective.cookie = cookie;
    }

    /// Format a clean aligned table for `dreamvm config effective`.
    ///
    /// Each setting takes one line: control characters in a value (a newline in
    /// a project name, say) print escaped. Columns are measured in terminal
    /// cells, so a double-width character counts twice. Values wider than 40
    /// cells push that row's source column right rather than being cut.
    #[must_use]
    pub fn format_table(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "# profile = {} | target = {}",
            one_line(&self.active_profile),
            one_line(&self.active_target)
        );
        let rows: Vec<(&str, String, String)> = self
            .entries
            .iter()
            .map(|e| (e.key, one_line(&e.display), one_line(&e.provenance.label())))
            .collect();
        let key_w = rows
            .iter()
            .map(|(key, _, _)| key.len())
            .max()
            .unwrap_or(16)
            .max(7);
        let val_w = rows
            .iter()
            .map(|(_, value, _)| value.width())
            .max()
            .unwrap_or(12)
            .clamp(8, 40);
        let _ = writeln!(out, "{:<key_w$}  {:<val_w$}  SOURCE", "SETTING", "VALUE");
        for (key, value, source) in &rows {
            // `{:<w$}` pads by `char` count, so pad to the cell width by hand.
            let pad = val_w.saturating_sub(value.width());
            let _ = writeln!(out, "{key:<key_w$}  {value}{:pad$}  {source}", "");
        }
        out
    }

    /// Format deterministic RFC-8259 JSON for `dreamvm config effective --json`.
    #[must_use]
    pub fn format_json(&self) -> String {
        let mut out = String::from("{\n  \"profile\": ");
        write_escaped_json_str(&mut out, &self.active_profile);
        out.push_str(",\n  \"target\": ");
        write_escaped_json_str(&mut out, &self.active_target);
        out.push_str(",\n  \"settings\": {\n");
        for (i, entry) in self.entries.iter().enumerate() {
            if i > 0 {
                out.push_str(",\n");
            }
            out.push_str("    ");
            write_escaped_json_str(&mut out, entry.key);
            out.push_str(": { \"value\": ");
            entry.json.write_json(&mut out);
            out.push_str(", \"source\": ");
            write_escaped_json_str(&mut out, &entry.provenance.label());
            out.push_str(" }");
        }
        out.push_str("\n  }\n}\n");
        out
    }

    /// Resolve `path` for setting `key` relative to the directory of the specific
    /// configuration file that supplied `key`:
    /// - [`ConfigRung::RuntimeFile`]: anchored to that runtime file's parent directory
    ///   (falling back to `.` when the path is a bare filename).
    /// - [`ConfigRung::LocalFile`], [`ConfigRung::BaseFile`], [`ConfigRung::Profile`],
    ///   or [`ConfigRung::Target`]: anchored to `project_dir`.
    /// - CLI, environment, or default values remain untouched (process-CWD-relative or absolute).
    #[must_use]
    pub fn anchor_path(&self, key: &str, path: &Path, project_dir: &Path) -> PathBuf {
        if path.is_absolute() {
            return path.to_path_buf();
        }
        match self.provenance_of(key) {
            Some(ConfigRung::RuntimeFile(rt_path)) => {
                let rt_dir = rt_path
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or_else(|| Path::new("."));
                if rt_dir == Path::new(".") {
                    path.to_path_buf()
                } else {
                    rt_dir.join(path)
                }
            }
            Some(
                ConfigRung::LocalFile
                | ConfigRung::BaseFile
                | ConfigRung::Profile(_)
                | ConfigRung::Target(_),
            ) => {
                if project_dir.as_os_str().is_empty() || project_dir == Path::new(".") {
                    path.to_path_buf()
                } else {
                    project_dir.join(path)
                }
            }
            _ => path.to_path_buf(),
        }
    }

    /// Build the [`VmConfig`] a VM boots with.
    ///
    /// `manifest_dir` anchors relative `dreamvm.toml` paths. `vm_flags` holds
    /// the `+` emulator flags, which outrank every other source of the settings
    /// they carry, and `epmd_module` is OTP's resolved registrar module.
    ///
    /// A limit or scheduler count nobody configured stays `None` rather than
    /// taking the default [`EffectiveDreamConfig`] displays, so `ERL_MAX_PORTS`
    /// and similar runtime fallbacks, and the boot cache, still apply.
    #[must_use]
    pub fn to_vm_config(
        &self,
        manifest_dir: &Path,
        vm_flags: &VmFlags,
        epmd_module: Option<String>,
    ) -> VmConfig {
        let e = &self.effective;
        let configured = |key: &str| {
            self.provenance_of(key)
                .is_some_and(|rung| *rung != ConfigRung::Default)
        };
        let from_file = |key: &str| {
            configured(key) && !matches!(self.provenance_of(key), Some(ConfigRung::Env(_)))
        };
        let anchor = |key: &str, path: &Path| self.anchor_path(key, path, manifest_dir);
        // `erl` flags replace a configured count.
        let count_ops = |flags: &[SchedulerCountOp], key: &str, value: Option<usize>| {
            if !flags.is_empty() {
                return flags.to_vec();
            }
            value
                .filter(|_| configured(key))
                .map(|n| SchedulerCountOp {
                    total: Some(i32::try_from(n).unwrap_or(i32::MAX)),
                    online: None,
                })
                .into_iter()
                .collect()
        };
        let scheduler_ops = count_ops(&vm_flags.scheduler_ops, "vm.schedulers", e.schedulers);
        let dirty_cpu_ops = count_ops(
            &vm_flags.dirty_cpu_ops,
            "vm.dirty_cpu_schedulers",
            e.dirty_cpu_schedulers,
        );
        let last_total = |ops: &[SchedulerCountOp]| ops.last().and_then(|op| op.total);
        let last_online = |ops: &[SchedulerCountOp]| ops.last().and_then(|op| op.online);
        let max_ets_tables = configured("limits.max_ets_tables")
            .then(|| u32::try_from(e.max_ets_tables).unwrap_or(u32::MAX));

        VmConfig {
            node: e.node_name.clone(),
            node_name_mode: e.node_name_mode,
            cookie: match e.cookie_source {
                CookieSource::Disabled => Some("nocookie".to_owned()),
                _ => e.cookie.clone(),
            },
            cookie_source: e.cookie_source.clone(),
            code_paths: e
                .code_paths
                .iter()
                .map(|p| anchor("project.code_paths", p))
                .collect(),
            logging: LoggingConfig {
                // `dreamvm dev` and `run` display `info` as their default; a VM
                // nobody configured starts at OTP's own.
                level: if configured("logging.level") {
                    e.log_level.clone()
                } else {
                    LoggingConfig::default().level
                },
                ring_capacity: e.log_ring_capacity,
                format: e.log_format.clone(),
                file: e.log_file.as_deref().map(|p| anchor("logging.file", p)),
                rotation: e.log_rotation,
            },
            crashdump: CrashdumpConfig {
                path: e
                    .crashdump
                    .path
                    .as_deref()
                    .map(|p| anchor("observability.crashdump.path", p)),
                ..e.crashdump.clone()
            },
            scheduler: SchedulerConfig {
                schedulers: e.schedulers,
                max_processes: vm_flags.max_processes.or_else(|| {
                    configured("limits.max_processes").then_some(e.max_processes as u64)
                }),
                max_atoms: vm_flags
                    .atom_table_size
                    .or_else(|| configured("limits.max_atoms").then_some(e.max_atoms as u64)),
                max_ets_tables: vm_flags.max_tables.or(max_ets_tables),
                max_ets_tables_quota: max_ets_tables,
                max_ports: vm_flags
                    .max_ports
                    .map(|n| {
                        n.clamp(1024, (1 << 27) - 1)
                            .next_power_of_two()
                            .min(1 << 27)
                    })
                    .or_else(|| configured("limits.max_ports").then_some(e.max_ports as u64)),
                max_memory: e.max_memory.map(|b| b.as_bytes()),
                default_max_heap_words: e.default_max_heap_words as u64,
                async_threads: vm_flags.async_threads.or_else(|| {
                    configured("vm.async_threads")
                        .then(|| u32::try_from(e.async_threads).unwrap_or(1024))
                }),
                scheduler_count: last_total(&scheduler_ops),
                scheduler_online_count: last_online(&scheduler_ops),
                scheduler_percentages: vm_flags.scheduler_percentages,
                dirty_cpu_schedulers: last_total(&dirty_cpu_ops),
                dirty_cpu_schedulers_online: last_online(&dirty_cpu_ops),
                scheduler_ops,
                dirty_cpu_ops,
                dirty_cpu_percentages: vm_flags.dirty_cpu_percentages,
                kernel_poll: vm_flags.kernel_poll,
                scheduler_bind_type: vm_flags.scheduler_bind_type.clone(),
                scheduler_bind_strict: vm_flags.scheduler_bind_strict,
                slice_reductions: e.slice_reductions,
            },
            dist: DistConfig {
                port_range: e.port_range,
                tls: e.node_tls.as_ref().map(|tls| DistTlsParams {
                    cert: anchor("node.tls.cert", &tls.cert),
                    key: anchor("node.tls.key", &tls.key),
                    ca: anchor("node.tls.ca", &tls.ca),
                    verify: tls.verify,
                }),
                epmd: e.epmd,
                epmd_mode: e.epmd_mode.to_legacy_epmd_mode(),
                erl_dist_port: e.erl_dist_port,
                epmd_module,
            },
            cluster: ClusterConfig {
                seed_nodes: e.seed_nodes.clone(),
            },
            boot: BootConfig {
                start_apps: e.start_apps.clone(),
                boot_mode: e.boot_mode,
            },
            heart_command: self.heart_command.clone(),
            health: HealthConfig {
                enabled: e.health_bind.is_some(),
                bind: e.health_bind,
            },
            security: SecurityConfig {
                cookie_mode: e.cookie_mode,
            },
            release: self.release.clone(),
            dirty_io_schedulers: vm_flags
                .dirty_io_schedulers
                .unwrap_or(e.dirty_io_schedulers),
            // `DREAMVM_OTP_ROOT` and `DREAMVM_ELIXIR_ROOT` have their own,
            // higher step in runtime discovery.
            toolchain_otp_root: e
                .toolchain_otp_root
                .as_deref()
                .filter(|_| from_file("toolchain.otp_root"))
                .map(|p| anchor("toolchain.otp_root", p)),
            toolchain_elixir_root: e
                .toolchain_elixir_root
                .as_deref()
                .filter(|_| from_file("toolchain.elixir_root"))
                .map(|p| anchor("toolchain.elixir_root", p)),
        }
    }
}

/// `node.cookie` as reports show it: whether a cookie is set, never its text.
fn cookie_entry(cookie: Option<&String>, source: &CookieSource) -> (String, EffectiveJsonValue) {
    let shown = match (cookie, source) {
        (Some(_), _) | (None, CookieSource::CookieFile) => "<redacted>",
        (None, CookieSource::Disabled) => "disabled",
        (None, _) => return ("none".to_owned(), EffectiveJsonValue::Null),
    };
    (shown.to_owned(), EffectiveJsonValue::Str(shown.to_owned()))
}

// ---------------------------------------------------------------------------
// Deterministic 8-Rung Resolver
// ---------------------------------------------------------------------------

/// Defaults an OTP release tree supplies below `dreamvm.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReleaseConfigDefaults {
    /// Node name used when nothing else names the node.
    pub node_name: String,
    /// `releases/COOKIE`, read only when nothing above it supplies a cookie.
    pub cookie_path: PathBuf,
    /// Metadata for `RELEASE_*` variables the environment leaves unset.
    pub release: ReleaseConfig,
}

/// How a VM launch differs from inspecting a project.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchContext {
    /// An `erl`-family tool is starting. Without an explicit `--manifest` or
    /// `--config` (or their variables), a `dreamvm.toml` that happens to be in
    /// the current directory then starts no applications and sets no log level.
    pub erl_tool: bool,
    /// The OTP release being launched.
    pub release: Option<ReleaseConfigDefaults>,
}

/// Sans-I/O inputs to [`resolve_unified`].
#[derive(Debug, Clone, Default)]
pub struct UnifiedResolveInputs {
    /// Subcommand workflow context (`dev`, `test`, `build`, `daemon`, `run`).
    pub subcommand: SubcommandKind,
    /// Rung 1: CLI flags.
    pub cli: UnifiedCliOverrides,
    /// Rung 2: Environment variables.
    pub env: UnifiedEnvOverrides,
    /// Rung 3: Optional external operator runtime config (`--config` / `DREAMVM_CONFIG`).
    pub runtime_file: Option<(PathBuf, UnifiedDreamToml)>,
    /// Rung 4: Optional local developer override (`dreamvm.local.toml`).
    pub local_file: Option<UnifiedDreamToml>,
    /// Rungs 5-7: Base `dreamvm.toml` (with its `[profiles.*]` and `[targets.*]` sections).
    pub base_file: Option<UnifiedDreamToml>,
    /// Host target triple fallback when no `--target` / `DREAMVM_TARGET` / `build.target` is set.
    pub host_target: Option<String>,
}

impl UnifiedResolveInputs {
    /// Whether the command line or environment named a configuration file.
    #[must_use]
    pub fn has_explicit_config(&self) -> bool {
        self.runtime_file.is_some()
            || self.cli.manifest_path.is_some()
            || self.cli.config_path.is_some()
            || self.env.manifest_path.is_some()
            || self.env.config_path.is_some()
    }
}

struct ScopedLayer {
    overlay: ConfigOverlay,
    rung: ConfigRung,
}

fn pick_layered<T: Clone, F: Fn(&ConfigOverlay) -> Option<T>>(
    cli_val: Option<T>,
    env_val: Option<(T, &'static str)>,
    layers: &[ScopedLayer],
    extract: F,
    default_val: T,
) -> (T, ConfigRung) {
    if let Some(v) = cli_val {
        return (v, ConfigRung::Cli);
    }
    if let Some((v, var)) = env_val {
        return (v, ConfigRung::Env(var));
    }
    for layer in layers {
        if let Some(v) = extract(&layer.overlay) {
            return (v, layer.rung.clone());
        }
    }
    (default_val, ConfigRung::Default)
}

fn matching_target_layers(
    doc: &UnifiedDreamToml,
    active_target: &str,
    make_rung: impl Fn(&str) -> ConfigRung,
) -> Vec<(u8, String, ConfigOverlay, ConfigRung)> {
    let mut matched: Vec<(u8, String, ConfigOverlay, ConfigRung)> = doc
        .targets
        .iter()
        .filter_map(|(k, ov)| {
            target_key_specificity(k, active_target)
                .map(|spec| (spec, k.clone(), ov.clone(), make_rung(k)))
        })
        .collect();
    // Sort by descending specificity (`4` exact triple first, `1` broad family last) because
    // `layers` is searched highest-precedence first!
    matched.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    matched
}

fn substitute_path_env_vars(path: &Path) -> PathBuf {
    match path.to_str() {
        Some(raw) => PathBuf::from(substitute_env_vars(raw)),
        None => path.to_path_buf(),
    }
}

/// [`substitute_env_vars`](super::vm_config::substitute_env_vars) over a
/// caller-supplied lookup, so callers (and tests) control the expansion
/// source instead of the ambient process environment.
pub(crate) fn substitute_env_vars_with(
    raw: &str,
    lookup: impl Fn(&str) -> Option<String>,
) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(dollar) = rest.find("${") {
        out.push_str(&rest[..dollar]);
        let after_open = &rest[dollar + 2..];
        if let Some(close) = after_open.find('}') {
            let var_name = &after_open[..close];
            if let Some(val) = lookup(var_name) {
                out.push_str(&val);
            } else {
                out.push_str("${");
                out.push_str(var_name);
                out.push('}');
            }
            rest = &after_open[close + 1..];
        } else {
            out.push_str("${");
            rest = after_open;
        }
    }
    out.push_str(rest);
    out
}

/// Resolve all 8 configuration rungs into [`ResolvedDreamConfig`].
///
/// `${VAR}` interpolation consults the live process environment at
/// resolution time. It applies to the `[node]` name and cookie, the TLS
/// cert/key/CA paths, and the `[toolchain]` roots, including values that
/// arrived through environment overrides (those already expanded once when
/// their [`UnifiedEnvOverrides`] carrier was built). Those values follow
/// the environment each run sees.
///
/// # Errors
///
/// Returns [`UnifiedConfigError`] if cross-layer TLS or log-rotation settings are incomplete.
pub fn resolve_unified(
    inputs: &UnifiedResolveInputs,
) -> Result<ResolvedDreamConfig, UnifiedConfigError> {
    resolve_launch(inputs, &LaunchContext::default())
}

/// [`resolve_unified`] for a VM launch, which may add a release's defaults.
///
/// # Errors
///
/// As [`resolve_unified`].
pub fn resolve_launch(
    inputs: &UnifiedResolveInputs,
    launch: &LaunchContext,
) -> Result<ResolvedDreamConfig, UnifiedConfigError> {
    let active_profile = inputs
        .cli
        .profile
        .clone()
        .or_else(|| inputs.env.profile.clone())
        .unwrap_or_else(|| inputs.subcommand.default_profile().to_owned());

    let allow_local = inputs.subcommand.allows_local_override() && !inputs.cli.locked;

    // Target value plus whether the file took it from the active profile table.
    let doc_build_target = |doc: &UnifiedDreamToml| -> Option<(String, bool)> {
        doc.profiles
            .get(&active_profile)
            .and_then(|p| p.build.target.clone())
            .map(|t| (t, true))
            .or_else(|| doc.build.target.clone().map(|t| (t, false)))
    };
    let file_build_target = inputs
        .runtime_file
        .as_ref()
        .and_then(|(path, doc)| {
            doc_build_target(doc).map(|(t, _)| (t, ConfigRung::RuntimeFile(path.clone())))
        })
        .or_else(|| {
            allow_local
                .then_some(inputs.local_file.as_ref())
                .flatten()
                .and_then(|doc| doc_build_target(doc).map(|(t, _)| (t, ConfigRung::LocalFile)))
        })
        .or_else(|| {
            inputs.base_file.as_ref().and_then(|doc| {
                doc_build_target(doc).map(|(t, from_profile)| {
                    if from_profile {
                        (t, ConfigRung::Profile(active_profile.clone()))
                    } else {
                        (t, ConfigRung::BaseFile)
                    }
                })
            })
        });

    let (active_target, target_rung) = inputs
        .cli
        .target
        .clone()
        .map(|t| (t, ConfigRung::Cli))
        .or_else(|| {
            inputs
                .env
                .target
                .clone()
                .map(|t| (t, ConfigRung::Env("DREAMVM_TARGET")))
        })
        .or(file_build_target)
        .unwrap_or_else(|| {
            (
                inputs
                    .host_target
                    .clone()
                    .unwrap_or_else(|| host_target_triple().to_owned()),
                ConfigRung::Default,
            )
        });

    // Build ordered file layers from highest precedence (Rung 3) down to lowest (Rung 7):
    // 3. External runtime file: matching [targets] > active [profiles] > base tables
    // 4. dreamvm.local.toml (when allowed): matching [targets] > active [profiles] > base tables
    // 5. Base dreamvm.toml matching [targets.<target>]
    // 6. Base dreamvm.toml active [profiles.<profile>]
    // 7. Base dreamvm.toml base tables
    let mut layers: Vec<ScopedLayer> = Vec::new();

    if let Some((rt_path, rt_doc)) = &inputs.runtime_file {
        let rt_rung = ConfigRung::RuntimeFile(rt_path.clone());
        for (_, _, ov, _) in matching_target_layers(rt_doc, &active_target, |_| rt_rung.clone()) {
            layers.push(ScopedLayer {
                overlay: ov,
                rung: rt_rung.clone(),
            });
        }
        if let Some(prof_ov) = rt_doc.profiles.get(&active_profile) {
            layers.push(ScopedLayer {
                overlay: prof_ov.clone(),
                rung: rt_rung.clone(),
            });
        }
        layers.push(ScopedLayer {
            overlay: rt_doc.base_overlay(),
            rung: rt_rung,
        });
    }

    if allow_local && let Some(local_doc) = &inputs.local_file {
        for (_, _, ov, _) in
            matching_target_layers(local_doc, &active_target, |_| ConfigRung::LocalFile)
        {
            layers.push(ScopedLayer {
                overlay: ov,
                rung: ConfigRung::LocalFile,
            });
        }
        if let Some(prof_ov) = local_doc.profiles.get(&active_profile) {
            layers.push(ScopedLayer {
                overlay: prof_ov.clone(),
                rung: ConfigRung::LocalFile,
            });
        }
        layers.push(ScopedLayer {
            overlay: local_doc.base_overlay(),
            rung: ConfigRung::LocalFile,
        });
    }

    if let Some(base_doc) = &inputs.base_file {
        for (_, _, ov, rung) in matching_target_layers(base_doc, &active_target, |k| {
            ConfigRung::Target(k.to_owned())
        }) {
            layers.push(ScopedLayer { overlay: ov, rung });
        }
        if let Some(prof_ov) = base_doc.profiles.get(&active_profile) {
            layers.push(ScopedLayer {
                overlay: prof_ov.clone(),
                rung: ConfigRung::Profile(active_profile.clone()),
            });
        }
        layers.push(ScopedLayer {
            overlay: base_doc.base_overlay(),
            rung: ConfigRung::BaseFile,
        });
    }

    let cli = &inputs.cli;
    let ignore_stray_manifest = launch.erl_tool && !inputs.has_explicit_config();
    let env = &inputs.env;

    // -- [project] --
    let (project_name, r_proj_name) = pick_layered(
        None,
        None,
        &layers,
        |o| o.project.name.clone().map(Some),
        None,
    );
    let (runtime, r_runtime) = pick_layered(
        None,
        None,
        &layers,
        |o| o.project.runtime,
        ProjectRuntime::Otp,
    );
    let (project_entry, r_proj_entry) = pick_layered(
        None,
        None,
        &layers,
        |o| o.project.entry.clone().map(Some),
        None,
    );
    // `beam` is shorthand for a one-element `beam_projects`, so the two resolve
    // as one setting: the highest layer that sets either decides the producers,
    // and an explicit `beam_projects = []` there means none.
    let (beam_projects, r_beam_projects) = pick_layered(
        None,
        None,
        &layers,
        |o| {
            o.project
                .beam
                .clone()
                .map(|spec| vec![spec])
                .or_else(|| o.project.beam_projects.clone())
        },
        Vec::new(),
    );
    let (applications, _) = pick_layered(
        None,
        None,
        &layers,
        |o| o.project.applications.clone(),
        Vec::new(),
    );
    let (start_apps, r_start_apps) = pick_layered(
        None,
        None,
        &layers,
        |o| {
            o.project
                .start_apps
                .clone()
                .filter(|_| !ignore_stray_manifest)
        },
        Vec::new(),
    );
    let (code_paths, r_code_paths) = pick_layered(
        None,
        None,
        &layers,
        |o| o.project.code_paths.clone(),
        Vec::new(),
    );

    // -- [rust] --
    let (rust_manifest, r_rust_manifest) = pick_layered(
        None,
        None,
        &layers,
        |o| o.rust.manifest.clone().map(Some),
        None,
    );
    let (rust_bin, r_rust_bin) =
        pick_layered(None, None, &layers, |o| o.rust.bin.clone().map(Some), None);
    let (rust_packages, r_rust_packages) =
        pick_layered(None, None, &layers, |o| o.rust.packages.clone(), Vec::new());
    let (rust_features, r_rust_features) =
        pick_layered(None, None, &layers, |o| o.rust.features.clone(), Vec::new());
    let (rust_default_features, r_rust_def_feat) =
        pick_layered(None, None, &layers, |o| o.rust.default_features, true);
    let (rust_cargo_profile, r_rust_profile) = pick_layered(
        None,
        None,
        &layers,
        |o| o.rust.cargo_profile.clone(),
        "release".to_owned(),
    );
    let (rust_build_tool, r_rust_tool) = pick_layered(
        None,
        None,
        &layers,
        |o| o.rust.build_tool,
        RustBuildTool::Cargo,
    );
    let (rust_rustflags, r_rustflags) = pick_layered(
        None,
        None,
        &layers,
        |o| o.rust.rustflags.clone(),
        Vec::new(),
    );
    let (rust_companion_modules, r_companions) = pick_layered(
        None,
        None,
        &layers,
        |o| o.rust.companion_modules.clone().map(Some),
        None,
    );

    // -- [build] --
    let (build_output, r_build_output) = pick_layered(
        None,
        None,
        &layers,
        |o| o.build.output.clone().map(Some),
        None,
    );
    let (codegen, r_codegen) = pick_layered(
        cli.codegen,
        None,
        &layers,
        |o| o.build.codegen,
        BuildCodegen::Jit,
    );
    let (snapshot, r_snapshot) =
        pick_layered(cli.snapshot, None, &layers, |o| o.build.snapshot, true);
    let (shake, r_shake) = pick_layered(
        cli.shake,
        None,
        &layers,
        |o| o.build.shake,
        TreeShakeMode::None,
    );
    let (keep_modules, r_keep_mods) = pick_layered(
        None,
        None,
        &layers,
        |o| o.build.keep_modules.clone(),
        Vec::new(),
    );
    let (allocator, r_allocator) = pick_layered(
        None,
        None,
        &layers,
        |o| o.build.allocator,
        BuildAllocator::Jemalloc,
    );
    let (runtime_features, r_rt_features) = pick_layered(
        None,
        None,
        &layers,
        |o| o.build.runtime_features.clone(),
        vec!["server".to_owned()],
    );

    // -- [dev] --
    let (error_overlay, r_err_ov) =
        pick_layered(None, None, &layers, |o| o.dev.error_overlay, true);
    let (reload_config, r_rel_cfg) =
        pick_layered(None, None, &layers, |o| o.dev.reload_config, true);
    let (reload_deps, r_rel_deps) = pick_layered(None, None, &layers, |o| o.dev.reload_deps, true);
    let (restart_on_layout_change, r_restart_layout) = pick_layered(
        None,
        None,
        &layers,
        |o| o.dev.restart_on_layout_change,
        true,
    );
    let (strict_reload_types, r_strict_types) =
        pick_layered(None, None, &layers, |o| o.dev.strict_reload_types, false);

    // -- [vm] --
    let (schedulers, r_schedulers) = pick_layered(
        cli.schedulers.map(Some),
        env.schedulers.map(|(n, v)| (Some(n), v)),
        &layers,
        |o| o.vm.schedulers.map(Some),
        None,
    );
    let (dirty_cpu_schedulers, r_dirty_cpu) = pick_layered(
        cli.dirty_cpu_schedulers.map(Some),
        env.dirty_cpu_schedulers.map(|(n, v)| (Some(n), v)),
        &layers,
        |o| o.vm.dirty_cpu_schedulers.map(Some),
        schedulers,
    );
    let (dirty_io_schedulers, r_dirty_io) = pick_layered(
        cli.dirty_io_schedulers,
        env.dirty_io_schedulers,
        &layers,
        |o| o.vm.dirty_io_schedulers,
        DEFAULT_DIRTY_IO_SCHEDULERS,
    );
    let (async_threads, r_async_threads) = pick_layered(
        cli.async_threads,
        env.async_threads,
        &layers,
        |o| o.vm.async_threads,
        DEFAULT_ASYNC_THREADS,
    );
    let (shutdown_timeout, r_shutdown) = pick_layered(
        None,
        None,
        &layers,
        |o| o.vm.shutdown_timeout,
        DurationSpec::from_millis(DEFAULT_SHUTDOWN_TIMEOUT_MS),
    );
    let (slice_reductions, r_slice_reductions) = pick_layered(
        cli.slice_reductions,
        env.slice_reductions,
        &layers,
        |o| o.vm.slice_reductions,
        SlicePolicyConfig::default(),
    );
    let boot_mode = cli.launch.boot_mode.unwrap_or_default();

    // -- [limits] --
    let (raw_max_mem, r_max_mem) = pick_layered(
        cli.max_memory.map(Some),
        env.max_memory.map(|(b, v)| (Some(b), v)),
        &layers,
        |o| o.limits.max_memory.map(Some),
        None,
    );
    let max_memory = raw_max_mem.filter(|b| b.as_bytes() > 0);

    let (max_processes, r_max_procs) = pick_layered(
        cli.max_processes,
        env.max_processes,
        &layers,
        |o| o.limits.max_processes,
        DEFAULT_MAX_PROCESSES,
    );
    let (max_atoms, r_max_atoms) = pick_layered(
        None,
        env.max_atoms,
        &layers,
        |o| o.limits.max_atoms,
        DEFAULT_MAX_ATOMS,
    );
    let (max_ets_tables, r_max_ets) = pick_layered(
        None,
        env.max_ets_tables,
        &layers,
        |o| o.limits.max_ets_tables,
        DEFAULT_MAX_ETS_TABLES,
    );
    let (max_ports, r_max_ports) = pick_layered(
        None,
        env.max_ports,
        &layers,
        |o| o.limits.max_ports,
        DEFAULT_MAX_PORTS,
    );
    let (default_max_heap_words, r_max_heap) =
        pick_layered(None, None, &layers, |o| o.limits.default_max_heap_words, 0);

    // -- [node] --
    // `erl` ignores `RELEASE_NODE` and `RELEASE_COOKIE`, which a release passes
    // down to every command it runs: an `erl` started from one must not take
    // over the release's node name.
    let release = launch.release.as_ref();
    let release_env = release.is_some() || !launch.erl_tool;
    let release_node = env.release_node.as_ref().filter(|_| release_env);
    let release_cookie = env.release_cookie.as_ref().filter(|_| release_env);

    // A source that picks a node name may also pick its domain; otherwise the
    // name decides (`name_domain_forced_by`).
    let env_domain = match env.release_distribution {
        Some(ReleaseDistribution::Name) => Some(NodeNameMode::Long),
        Some(ReleaseDistribution::Sname) => Some(NodeNameMode::Short),
        Some(ReleaseDistribution::None) => None,
        // `mix release` writes `RELEASE_DISTRIBUTION:-"sname"` into `env.sh`, so
        // a dotted release node fails here as it does under its own launcher.
        None => release.map(|_| NodeNameMode::Short),
    };
    let (node_name, r_node_name, selected_domain) = if let Some(n) = &cli.node_name {
        (
            Some(substitute_env_vars(n)),
            ConfigRung::Cli,
            cli.node_name_mode,
        )
    } else if let Some((n, mode)) = &cli.launch.node {
        (Some(n.clone()), ConfigRung::LaunchFlags, Some(*mode))
    } else if env.release_distribution == Some(ReleaseDistribution::None) {
        (None, ConfigRung::Env("RELEASE_DISTRIBUTION"), None)
    } else if let Some((n, var)) = &env.node_name {
        (Some(n.clone()), ConfigRung::Env(var), env_domain)
    } else if let Some(n) = release_node {
        (Some(n.clone()), ConfigRung::Env("RELEASE_NODE"), env_domain)
    } else {
        let (name, rung) = pick_layered(
            None,
            None,
            &layers,
            |o| o.node.name.as_deref().map(|n| Some(substitute_env_vars(n))),
            None,
        );
        match (name, release) {
            (None, Some(release)) => (
                Some(release.node_name.clone()),
                ConfigRung::Discovered("release name"),
                env_domain,
            ),
            (name, _) => (name, rung, env_domain),
        }
    };
    let node_name_mode = selected_domain
        .or_else(|| node_name.as_deref().and_then(name_domain_forced_by))
        .unwrap_or_default();

    let (cookie_file, r_cookie_file) = pick_layered(
        None,
        None,
        &layers,
        |o| o.node.cookie_file.clone().map(Some),
        None,
    );
    let file_cookie = layers.iter().find_map(|layer| {
        let cookie = layer.overlay.node.cookie.as_deref()?;
        Some((substitute_env_vars(cookie), layer.rung.clone()))
    });
    // Highest first. A configured cookie file ends the search even before it
    // is read: an unreadable one is an error, not a reason to use a weaker
    // source.
    let (cookie, cookie_source, r_cookie) = if let Some(cookie) = &cli.cookie {
        (
            Some(substitute_env_vars(cookie)),
            CookieSource::Configured,
            ConfigRung::Cli,
        )
    } else if let Some(cookie) = &cli.launch.cookie {
        (
            Some(cookie.clone()),
            CookieSource::LaunchFlags,
            ConfigRung::LaunchFlags,
        )
    } else if let Some((cookie, var)) = &env.cookie {
        let source = match cookie {
            Some(_) => CookieSource::Configured,
            None => CookieSource::Disabled,
        };
        (cookie.clone(), source, ConfigRung::Env(var))
    } else if let Some((cookie, rung)) = file_cookie {
        (Some(cookie), CookieSource::Configured, rung)
    } else if cookie_file.is_some() {
        (None, CookieSource::CookieFile, r_cookie_file.clone())
    } else if let Some(cookie) = release_cookie {
        (
            Some(cookie.clone()),
            CookieSource::Configured,
            ConfigRung::Env("RELEASE_COOKIE"),
        )
    } else if let Some(release) = release {
        (
            None,
            CookieSource::ReleaseFile(release.cookie_path.clone()),
            ConfigRung::Discovered("releases/COOKIE"),
        )
    } else {
        (None, CookieSource::HomeFile, ConfigRung::Default)
    };
    let (cookie_mode, r_cookie_mode) = pick_layered(
        None,
        env.cookie_mode,
        &layers,
        |o| o.node.cookie_mode.as_deref().and_then(parse_cookie_mode),
        CookieMode::AutoMint,
    );
    let (epmd_mode, r_epmd_mode) = pick_layered(
        cli.epmd_mode,
        env.epmd_mode,
        &layers,
        |o| o.node.epmd_mode,
        UnifiedEpmdMode::Auto,
    );
    let (epmd, r_epmd) = pick_layered(
        cli.epmd.map(Some),
        env.epmd.map(|(a, v)| (Some(a), v)),
        &layers,
        |o| {
            o.node
                .epmd
                .as_deref()
                .and_then(|s| s.parse::<SocketAddr>().ok())
                .map(Some)
        },
        None,
    );
    let erl_dist_port = env.erl_dist_port.map(|(p, _)| p);
    let (transport, r_transport) = pick_layered(
        None,
        None,
        &layers,
        |o| o.node.transport,
        DistTransport::Tcp,
    );
    let (topology, r_topology) = pick_layered(
        None,
        None,
        &layers,
        |o| o.node.topology,
        ClusterTopology::FullMesh,
    );
    let (seed_nodes, r_seeds) = pick_layered(
        None,
        None,
        &layers,
        |o| o.node.seed_nodes.clone(),
        Vec::new(),
    );
    let (net_ticktime, r_ticktime) = pick_layered(
        None,
        None,
        &layers,
        |o| o.node.net_ticktime,
        DurationSpec::from_millis(DEFAULT_NET_TICKTIME_MS),
    );
    let (port_range, r_port_range) = pick_layered(
        None,
        None,
        &layers,
        |o| o.node.port_range.map(|[lo, hi]| Some((lo, hi))),
        None,
    );

    let (tls_cert, r_tls_cert) = pick_layered(
        None,
        env.tls_cert
            .clone()
            .map(|(p, v)| (Some(substitute_path_env_vars(&p)), v)),
        &layers,
        |o| {
            o.node
                .tls
                .as_ref()
                .and_then(|t| t.cert.as_deref())
                .map(|p| Some(substitute_path_env_vars(p)))
        },
        None,
    );
    let (tls_key, r_tls_key) = pick_layered(
        None,
        env.tls_key
            .clone()
            .map(|(p, v)| (Some(substitute_path_env_vars(&p)), v)),
        &layers,
        |o| {
            o.node
                .tls
                .as_ref()
                .and_then(|t| t.key.as_deref())
                .map(|p| Some(substitute_path_env_vars(p)))
        },
        None,
    );
    let (tls_ca, r_tls_ca) = pick_layered(
        None,
        env.tls_ca
            .clone()
            .map(|(p, v)| (Some(substitute_path_env_vars(&p)), v)),
        &layers,
        |o| {
            o.node
                .tls
                .as_ref()
                .and_then(|t| t.ca.as_deref())
                .map(|p| Some(substitute_path_env_vars(p)))
        },
        None,
    );
    let (tls_verify, r_tls_verify) = pick_layered(
        None,
        None,
        &layers,
        |o| {
            o.node
                .tls
                .as_ref()
                .and_then(|t| t.verify.as_deref())
                .and_then(parse_dist_tls_verify)
        },
        DistTlsVerify::MutualAuth,
    );
    let node_tls = match (tls_cert, tls_key, tls_ca) {
        (Some(cert), Some(key), Some(ca)) => Some(DistTlsParams {
            cert,
            key,
            ca,
            verify: tls_verify,
        }),
        (None, None, None) => {
            if transport == DistTransport::Tls || r_tls_verify != ConfigRung::Default {
                return Err(UnifiedConfigError::IncompleteNodeTls);
            }
            None
        }
        _ => return Err(UnifiedConfigError::IncompleteNodeTls),
    };

    // -- [logging] --
    let default_log_level =
        if matches!(inputs.subcommand, SubcommandKind::Dev | SubcommandKind::Run) {
            "info"
        } else {
            "notice"
        };
    let (log_level, r_log_level) = pick_layered(
        cli.log_level.clone(),
        env.log_level.clone(),
        &layers,
        |o| o.logging.level.clone().filter(|_| !ignore_stray_manifest),
        default_log_level.to_owned(),
    );
    let (log_format, r_log_format) = pick_layered(
        cli.log_format.clone(),
        env.log_format.clone(),
        &layers,
        |o| o.logging.format.clone(),
        "text".to_owned(),
    );
    let (log_ring_capacity, r_log_ring) = pick_layered(
        None,
        None,
        &layers,
        |o| o.logging.ring_capacity,
        DEFAULT_LOG_RING_CAPACITY,
    );
    let (log_file, r_log_file) = pick_layered(
        None,
        env.log_file.clone().map(|(p, v)| (Some(p), v)),
        &layers,
        |o| o.logging.file.clone().map(Some),
        None,
    );
    let (rot_bytes, r_rot_bytes) = pick_layered(
        None,
        None,
        &layers,
        |o| o.logging.rotate_bytes.map(Some),
        None,
    );
    let (rot_files, r_rot_files) = pick_layered(
        None,
        None,
        &layers,
        |o| o.logging.rotate_files.map(Some),
        None,
    );
    let log_rotation = match (rot_bytes, rot_files) {
        (None, None) => None,
        (Some(b), Some(f)) if b.as_bytes() > 0 && f > 0 => Some(LogRotation {
            max_no_bytes: b.as_bytes(),
            max_no_files: f,
        }),
        _ => return Err(UnifiedConfigError::IncompleteLogRotation),
    };

    // -- [observability] --
    let (health_bind, r_health) = pick_layered(
        cli.health_bind.map(Some),
        env.health_bind.map(|(a, v)| (Some(a), v)),
        &layers,
        |o| {
            o.observability
                .health_bind
                .as_deref()
                .and_then(|s| s.parse::<SocketAddr>().ok())
                .map(Some)
        },
        None,
    );
    let (cd_enabled, r_cd_enabled) = pick_layered(
        None,
        None,
        &layers,
        |o| o.observability.crashdump.as_ref().and_then(|c| c.enabled),
        true,
    );
    let (cd_format, r_cd_format) = pick_layered(
        cli.crashdump_format,
        env.crashdump_format,
        &layers,
        |o| {
            o.observability
                .crashdump
                .as_ref()
                .and_then(|c| c.format.as_deref())
                .and_then(CrashdumpFormat::parse)
        },
        CrashdumpFormat::Both,
    );
    let (cd_path, r_cd_path) = pick_layered(
        None,
        env.crashdump_path.clone().map(|(p, v)| (Some(p), v)),
        &layers,
        |o| {
            o.observability
                .crashdump
                .as_ref()
                .and_then(|c| c.path.clone())
                .map(Some)
        },
        None,
    );
    let (cd_timeout, r_cd_timeout) = pick_layered(
        None,
        env.crashdump_timeout.map(|(d, v)| (Some(d), v)),
        &layers,
        |o| {
            o.observability
                .crashdump
                .as_ref()
                .and_then(|c| c.timeout)
                .map(Some)
        },
        None,
    );
    let dump_seconds = cd_timeout.map(|d| d.as_millis() / 1_000);
    let effective_cd_enabled = cd_enabled && dump_seconds != Some(0);

    // [toolchain]
    let (toolchain_otp_root, r_toolchain_otp) = pick_layered(
        None,
        env.otp_root
            .clone()
            .map(|(p, v)| (Some(substitute_path_env_vars(&p)), v)),
        &layers,
        |o| {
            o.toolchain
                .otp_root
                .as_deref()
                .map(|p| Some(substitute_path_env_vars(p)))
        },
        None,
    );
    let (toolchain_elixir_root, r_toolchain_elixir) = pick_layered(
        None,
        env.elixir_root
            .clone()
            .map(|(p, v)| (Some(substitute_path_env_vars(&p)), v)),
        &layers,
        |o| {
            o.toolchain
                .elixir_root
                .as_deref()
                .map(|p| Some(substitute_path_env_vars(p)))
        },
        None,
    );

    // [test]
    let (test_sim, r_test_sim) =
        pick_layered(None, None, &layers, |o| o.test.sim.clone(), Vec::new());

    let effective = EffectiveDreamConfig {
        project_name: project_name.clone(),
        runtime,
        project_entry: project_entry.clone(),
        beam_projects: beam_projects.clone(),
        applications,
        start_apps: start_apps.clone(),
        code_paths: code_paths.clone(),
        rust_manifest: rust_manifest.clone(),
        rust_bin: rust_bin.clone(),
        rust_packages: rust_packages.clone(),
        rust_features: rust_features.clone(),
        rust_default_features,
        rust_cargo_profile: rust_cargo_profile.clone(),
        rust_build_tool,
        rust_rustflags: rust_rustflags.clone(),
        rust_companion_modules: rust_companion_modules.clone(),
        build_output: build_output.clone(),
        codegen,
        snapshot,
        shake,
        keep_modules: keep_modules.clone(),
        allocator,
        runtime_features: runtime_features.clone(),
        error_overlay,
        reload_config,
        reload_deps,
        restart_on_layout_change,
        strict_reload_types,
        schedulers,
        dirty_cpu_schedulers,
        dirty_io_schedulers,
        async_threads,
        shutdown_timeout,
        boot_mode,
        slice_reductions,
        max_memory,
        max_processes,
        max_atoms,
        max_ets_tables,
        max_ports,
        default_max_heap_words,
        node_name: node_name.clone(),
        node_name_mode,
        cookie: cookie.clone(),
        cookie_source: cookie_source.clone(),
        cookie_file: cookie_file.clone(),
        cookie_mode,
        epmd_mode,
        epmd,
        erl_dist_port,
        transport,
        topology,
        seed_nodes: seed_nodes.clone(),
        net_ticktime,
        port_range,
        node_tls: node_tls.clone(),
        log_level: log_level.clone(),
        log_format: log_format.clone(),
        log_ring_capacity,
        log_file: log_file.clone(),
        log_rotation,
        health_bind,
        crashdump: CrashdumpConfig {
            enabled: effective_cd_enabled,
            path: cd_path.clone(),
            dump_seconds,
            format: cd_format,
        },
        toolchain_otp_root: toolchain_otp_root.clone(),
        toolchain_elixir_root: toolchain_elixir_root.clone(),
        test_sim,
    };

    let opt_str_entry =
        |key: &'static str, val: Option<String>, provenance: ConfigRung| EffectiveSettingEntry {
            key,
            display: val.clone().unwrap_or_else(|| "<unset>".to_owned()),
            json: val.map_or(EffectiveJsonValue::Null, EffectiveJsonValue::Str),
            provenance,
        };
    let str_entry = |key: &'static str, val: &str, provenance: ConfigRung| EffectiveSettingEntry {
        key,
        display: val.to_owned(),
        json: EffectiveJsonValue::Str(val.to_owned()),
        provenance,
    };
    let bool_entry = |key: &'static str, val: bool, provenance: ConfigRung| EffectiveSettingEntry {
        key,
        display: val.to_string(),
        json: EffectiveJsonValue::Bool(val),
        provenance,
    };
    let uint_entry = |key: &'static str, val: u64, provenance: ConfigRung| EffectiveSettingEntry {
        key,
        display: val.to_string(),
        json: EffectiveJsonValue::Uint(val),
        provenance,
    };
    let list_entry =
        |key: &'static str, vals: Vec<String>, provenance: ConfigRung| EffectiveSettingEntry {
            key,
            display: format!("[{}]", vals.join(", ")),
            json: EffectiveJsonValue::StrArray(vals),
            provenance,
        };

    let entries = vec![
        opt_str_entry("project.name", project_name, r_proj_name),
        str_entry("project.runtime", runtime.as_str(), r_runtime),
        opt_str_entry("project.entry", project_entry, r_proj_entry),
        list_entry(
            "project.beam_projects",
            beam_projects
                .iter()
                .map(|spec| spec.kind.as_str().to_owned())
                .collect(),
            r_beam_projects,
        ),
        list_entry("project.start_apps", start_apps, r_start_apps),
        list_entry(
            "project.code_paths",
            code_paths.iter().map(|p| p.display().to_string()).collect(),
            r_code_paths,
        ),
        opt_str_entry(
            "rust.manifest",
            rust_manifest.map(|p| p.display().to_string()),
            r_rust_manifest,
        ),
        opt_str_entry("rust.bin", rust_bin, r_rust_bin),
        list_entry("rust.packages", rust_packages, r_rust_packages),
        list_entry("rust.features", rust_features, r_rust_features),
        bool_entry(
            "rust.default_features",
            rust_default_features,
            r_rust_def_feat,
        ),
        str_entry("rust.cargo_profile", &rust_cargo_profile, r_rust_profile),
        str_entry("rust.build_tool", rust_build_tool.as_str(), r_rust_tool),
        list_entry("rust.rustflags", rust_rustflags, r_rustflags),
        match rust_companion_modules {
            Some(modules) => list_entry("rust.companion_modules", modules, r_companions),
            None => EffectiveSettingEntry {
                key: "rust.companion_modules",
                display: "auto".to_owned(),
                json: EffectiveJsonValue::Null,
                provenance: r_companions,
            },
        },
        str_entry("build.target", &active_target, target_rung),
        opt_str_entry(
            "build.output",
            build_output.map(|p| p.display().to_string()),
            r_build_output,
        ),
        str_entry("build.codegen", codegen.as_str(), r_codegen),
        bool_entry("build.snapshot", snapshot, r_snapshot),
        str_entry("build.shake", shake.as_str(), r_shake),
        list_entry("build.keep_modules", keep_modules, r_keep_mods),
        str_entry("build.allocator", allocator.as_str(), r_allocator),
        list_entry("build.runtime_features", runtime_features, r_rt_features),
        bool_entry("dev.error_overlay", error_overlay, r_err_ov),
        bool_entry("dev.reload_config", reload_config, r_rel_cfg),
        bool_entry("dev.reload_deps", reload_deps, r_rel_deps),
        bool_entry(
            "dev.restart_on_layout_change",
            restart_on_layout_change,
            r_restart_layout,
        ),
        bool_entry(
            "dev.strict_reload_types",
            strict_reload_types,
            r_strict_types,
        ),
        EffectiveSettingEntry {
            key: "vm.schedulers",
            display: schedulers.map_or_else(|| "auto".to_owned(), |n| n.to_string()),
            json: schedulers.map_or(EffectiveJsonValue::Null, |n| {
                EffectiveJsonValue::Uint(n as u64)
            }),
            provenance: r_schedulers,
        },
        EffectiveSettingEntry {
            key: "vm.dirty_cpu_schedulers",
            display: dirty_cpu_schedulers.map_or_else(|| "auto".to_owned(), |n| n.to_string()),
            json: dirty_cpu_schedulers.map_or(EffectiveJsonValue::Null, |n| {
                EffectiveJsonValue::Uint(n as u64)
            }),
            provenance: r_dirty_cpu,
        },
        uint_entry(
            "vm.dirty_io_schedulers",
            dirty_io_schedulers as u64,
            r_dirty_io,
        ),
        uint_entry("vm.async_threads", async_threads as u64, r_async_threads),
        str_entry(
            "vm.shutdown_timeout",
            &shutdown_timeout.to_string(),
            r_shutdown,
        ),
        EffectiveSettingEntry {
            key: "vm.slice_reductions",
            display: slice_reductions.to_string(),
            json: match slice_reductions {
                SlicePolicyConfig::Preemptive(n) => EffectiveJsonValue::Uint(u64::from(n.get())),
                SlicePolicyConfig::Cooperative => EffectiveJsonValue::Str("cooperative".to_owned()),
            },
            provenance: r_slice_reductions,
        },
        EffectiveSettingEntry {
            key: "limits.max_memory",
            display: max_memory.map_or_else(|| "unlimited".to_owned(), |b| b.to_string()),
            json: max_memory.map_or(EffectiveJsonValue::Null, |b| {
                EffectiveJsonValue::Uint(b.as_bytes())
            }),
            provenance: r_max_mem,
        },
        uint_entry("limits.max_processes", max_processes as u64, r_max_procs),
        uint_entry("limits.max_atoms", max_atoms as u64, r_max_atoms),
        uint_entry("limits.max_ets_tables", max_ets_tables as u64, r_max_ets),
        uint_entry("limits.max_ports", max_ports as u64, r_max_ports),
        uint_entry(
            "limits.default_max_heap_words",
            default_max_heap_words as u64,
            r_max_heap,
        ),
        opt_str_entry("node.name", node_name, r_node_name),
        {
            let (display, json) = cookie_entry(cookie.as_ref(), &cookie_source);
            EffectiveSettingEntry {
                key: "node.cookie",
                display,
                json,
                provenance: r_cookie,
            }
        },
        opt_str_entry(
            "node.cookie_file",
            cookie_file.map(|p| p.display().to_string()),
            r_cookie_file,
        ),
        str_entry("node.cookie_mode", cookie_mode.as_str(), r_cookie_mode),
        str_entry("node.epmd_mode", epmd_mode.as_str(), r_epmd_mode),
        opt_str_entry("node.epmd", epmd.map(|a| a.to_string()), r_epmd),
        str_entry("node.transport", transport.as_str(), r_transport),
        str_entry("node.topology", topology.as_str(), r_topology),
        list_entry("node.seed_nodes", seed_nodes, r_seeds),
        str_entry("node.net_ticktime", &net_ticktime.to_string(), r_ticktime),
        EffectiveSettingEntry {
            key: "node.port_range",
            display: port_range.map_or_else(
                || "<ephemeral>".to_owned(),
                |(lo, hi)| format!("[{lo}, {hi}]"),
            ),
            json: port_range.map_or(EffectiveJsonValue::Null, |(lo, hi)| {
                EffectiveJsonValue::PortRange(lo, hi)
            }),
            provenance: r_port_range,
        },
        opt_str_entry(
            "node.tls.cert",
            node_tls.as_ref().map(|t| t.cert.display().to_string()),
            r_tls_cert,
        ),
        opt_str_entry(
            "node.tls.key",
            node_tls.as_ref().map(|t| t.key.display().to_string()),
            r_tls_key,
        ),
        opt_str_entry(
            "node.tls.ca",
            node_tls.as_ref().map(|t| t.ca.display().to_string()),
            r_tls_ca,
        ),
        str_entry(
            "node.tls.verify",
            match tls_verify {
                DistTlsVerify::MutualAuth => "mutual",
                DistTlsVerify::ServerAuth => "server",
            },
            r_tls_verify,
        ),
        str_entry("logging.level", &log_level, r_log_level),
        str_entry("logging.format", &log_format, r_log_format),
        uint_entry(
            "logging.ring_capacity",
            log_ring_capacity as u64,
            r_log_ring,
        ),
        opt_str_entry(
            "logging.file",
            log_file.map(|p| p.display().to_string()),
            r_log_file,
        ),
        EffectiveSettingEntry {
            key: "logging.rotate_bytes",
            display: rot_bytes.map_or_else(|| "<unset>".to_owned(), |b| b.to_string()),
            json: rot_bytes.map_or(EffectiveJsonValue::Null, |b| {
                EffectiveJsonValue::Uint(b.as_bytes())
            }),
            provenance: r_rot_bytes,
        },
        EffectiveSettingEntry {
            key: "logging.rotate_files",
            display: rot_files.map_or_else(|| "<unset>".to_owned(), |n| n.to_string()),
            json: rot_files.map_or(EffectiveJsonValue::Null, |n| {
                EffectiveJsonValue::Uint(n as u64)
            }),
            provenance: r_rot_files,
        },
        opt_str_entry(
            "observability.health_bind",
            health_bind.map(|a| a.to_string()),
            r_health,
        ),
        bool_entry(
            "observability.crashdump.enabled",
            effective_cd_enabled,
            r_cd_enabled,
        ),
        str_entry(
            "observability.crashdump.format",
            cd_format.as_str(),
            r_cd_format,
        ),
        opt_str_entry(
            "observability.crashdump.path",
            cd_path.map(|p| p.display().to_string()),
            r_cd_path,
        ),
        opt_str_entry(
            "observability.crashdump.timeout",
            cd_timeout.map(|d| d.to_string()),
            r_cd_timeout,
        ),
        opt_str_entry(
            "toolchain.otp_root",
            toolchain_otp_root.map(|p| p.display().to_string()),
            r_toolchain_otp,
        ),
        opt_str_entry(
            "toolchain.elixir_root",
            toolchain_elixir_root.map(|p| p.display().to_string()),
            r_toolchain_elixir,
        ),
        EffectiveSettingEntry {
            key: "test.sim",
            display: format_sim_scenarios_display(&effective.test_sim),
            json: EffectiveJsonValue::SimScenarios(effective.test_sim.clone()),
            provenance: r_test_sim,
        },
    ];

    Ok(ResolvedDreamConfig {
        active_profile,
        active_target,
        effective,
        entries,
        runtime_config_path: inputs.runtime_file.as_ref().map(|(p, _)| p.clone()),
        heart_command: env.heart_command.clone(),
        release: env
            .release
            .clone()
            .or(release.map(|release| release.release.clone())),
    })
}

fn format_sim_scenarios_display(scenarios: &[TestSimScenarioSpec]) -> String {
    if scenarios.is_empty() {
        return "[]".to_owned();
    }
    let items: Vec<String> = scenarios
        .iter()
        .map(|s| {
            let mut parts = vec![format!("module={}", s.module)];
            if let Some(ref f) = s.function {
                parts.push(format!("function={f}"));
            }
            if let Some(n) = s.seeds {
                parts.push(format!("seeds={n}"));
            }
            if let Some(n) = s.nodes {
                parts.push(format!("nodes={n}"));
            }
            if let Some(n) = s.schedulers {
                parts.push(format!("schedulers={n}"));
            }
            if let Some(n) = s.max_turns {
                parts.push(format!("max_turns={n}"));
            }
            if let Some(ref c) = s.chaos {
                parts.push(format!("chaos={c}"));
            }
            format!("{{{}}}", parts.join(", "))
        })
        .collect();
    format!("[{}]", items.join(", "))
}

/// Discovered `dreamvm.toml` project root from an upward directory walk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectRoot {
    /// Directory containing `dreamvm.toml`.
    pub root_dir: PathBuf,
    /// Full path to `<root_dir>/dreamvm.toml`.
    pub manifest_path: PathBuf,
}

/// Walk upward from `start_dir` looking strictly for `dreamvm.toml`, stopping
/// after checking the first directory containing `.git` (or the filesystem root).
///
/// Only `dreamvm.toml` is checked; other filenames are ignored.
///
/// # Errors
///
/// Returns [`UnifiedConfigError::Io`] if `start_dir` is relative and the current
/// working directory cannot be read, if a `dreamvm.toml` candidate cannot be
/// inspected, or if one exists but is not a regular file (a directory or a
/// dangling symlink). Those cases never fall through to a parent manifest.
pub fn discover_project_root(start_dir: &Path) -> Result<Option<ProjectRoot>, UnifiedConfigError> {
    let abs_start = if start_dir.is_absolute() {
        start_dir.to_path_buf()
    } else {
        let cwd = std::env::current_dir().map_err(|source| UnifiedConfigError::Io {
            path: start_dir.to_path_buf(),
            source,
        })?;
        cwd.join(start_dir)
    };
    let mut current = if abs_start.is_file() {
        abs_start
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or(abs_start)
    } else {
        abs_start
    };
    loop {
        let manifest_path = current.join("dreamvm.toml");
        if manifest_file_present(&manifest_path)? {
            return Ok(Some(ProjectRoot {
                root_dir: current,
                manifest_path,
            }));
        }
        if current.join(".git").exists() {
            return Ok(None);
        }
        let Some(parent) = current.parent() else {
            return Ok(None);
        };
        if parent == current {
            return Ok(None);
        }
        current = parent.to_path_buf();
    }
}

/// Whether `path` names a readable manifest candidate: `Ok(false)` only when it
/// does not exist. A directory, a dangling symlink or a failed inspection is an
/// error naming the path, so the caller never skips past it to a parent
/// manifest or reports a project as missing.
fn manifest_file_present(path: &Path) -> Result<bool, UnifiedConfigError> {
    let io_error = |source| UnifiedConfigError::Io {
        path: path.to_path_buf(),
        source,
    };
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() => Ok(true),
        Ok(_) => Err(io_error(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ))),
        Err(source) if source.kind() == io::ErrorKind::NotFound => {
            match std::fs::symlink_metadata(path) {
                Ok(_) => Err(io_error(source)),
                Err(probe) if probe.kind() == io::ErrorKind::NotFound => Ok(false),
                Err(probe) => Err(io_error(probe)),
            }
        }
        Err(source) => Err(io_error(source)),
    }
}

fn parent_or_fallback(file_path: &Path, fallback: &Path) -> PathBuf {
    file_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| fallback.to_path_buf())
}

fn load_local_override_if_allowed(
    dir: &Path,
    subcommand: SubcommandKind,
    locked: bool,
) -> Result<Option<UnifiedDreamToml>, UnifiedConfigError> {
    if !subcommand.allows_local_override() || locked {
        return Ok(None);
    }
    let local_path = dir.join("dreamvm.local.toml");
    if !manifest_file_present(&local_path)? {
        return Ok(None);
    }
    read_config_file(&local_path).map(Some)
}

/// Where [`load_and_resolve_unified`] looks for `dreamvm.toml` when no explicit
/// `--config` / `DREAMVM_CONFIG` file is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManifestSearch {
    /// Check only `<start_dir>/dreamvm.toml`. Daemons and the Erlang and Elixir
    /// launchers use this, so a manifest in a parent directory never changes them.
    StartDirOnly,
    /// Walk upward from `start_dir` with [`discover_project_root`]. Project
    /// commands use this, so they work from any subdirectory of the project.
    Upward,
}

fn read_config_file(path: &Path) -> Result<UnifiedDreamToml, UnifiedConfigError> {
    let raw = std::fs::read_to_string(path).map_err(|source| UnifiedConfigError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    parse_config_file(path, &raw)
}

fn parse_config_file(path: &Path, raw: &str) -> Result<UnifiedDreamToml, UnifiedConfigError> {
    UnifiedDreamToml::parse(raw).map_err(|source| match source {
        UnifiedConfigError::Toml(error) => UnifiedConfigError::Toml(RedactedTomlError {
            path: Some(path.to_path_buf()),
            ..error
        }),
        source => UnifiedConfigError::InvalidFile {
            path: path.to_path_buf(),
            source: Box::new(source),
        },
    })
}

/// Configuration loaded by [`load_and_resolve_unified`].
#[derive(Debug, Clone)]
pub struct LoadedConfig {
    /// Absolute path of the file that was loaded: the explicit file or the
    /// `dreamvm.toml` found. `None` when no file was named or found.
    pub file: Option<PathBuf>,
    /// Directory that relative paths in the configuration resolve against.
    pub dir: PathBuf,
    /// Every setting with the layer that supplied it.
    pub resolved: ResolvedDreamConfig,
}

/// Load the configuration files for one command and resolve every setting.
///
/// Two distinct explicit file roles are supported and never inferred from the
/// filename:
///
/// - `--manifest <PATH>` / `DREAMVM_MANIFEST` (`cli.manifest_path`, else
///   `env.manifest_path`) loads `<PATH>` directly as the Rung 7 project
///   manifest (`base_file`), replacing `search` discovery. It must exist, and
///   may have a `dreamvm.local.toml` beside it when allowed.
/// - `--config <PATH>` / `DREAMVM_CONFIG` (`cli.config_path`, else
///   `env.config_path`) loads `<PATH>` as the Rung 3 runtime operator overlay
///   (`runtime_file`). It must exist and layers **on top of** any discovered or
///   `--manifest`-specified `base_file` (or runs standalone when no project
///   manifest exists). When it resolves to the exact same path as `base_file`,
///   Rung 3 is skipped so `dreamvm.toml` never shadows `dreamvm.local.toml`,
///   `[targets.*]`, or `[profiles.*]`.
///
/// # Errors
///
/// Returns [`UnifiedConfigError`] if an explicit file is missing, a loaded file
/// fails validation, or cross-layer policies are incomplete.
pub fn load_and_resolve_unified(
    start_dir: &Path,
    search: ManifestSearch,
    subcommand: SubcommandKind,
    cli: &UnifiedCliOverrides,
    env: &UnifiedEnvOverrides,
) -> Result<LoadedConfig, UnifiedConfigError> {
    load_and_resolve_launch(
        start_dir,
        search,
        subcommand,
        cli,
        env,
        LaunchContext::default(),
    )
}

/// [`load_and_resolve_unified`] for a VM launch described by `launch`.
///
/// # Errors
///
/// Returns [`UnifiedConfigError`] for the same reasons as
/// [`load_and_resolve_unified`].
pub fn load_and_resolve_launch(
    start_dir: &Path,
    search: ManifestSearch,
    subcommand: SubcommandKind,
    cli: &UnifiedCliOverrides,
    env: &UnifiedEnvOverrides,
    launch: LaunchContext,
) -> Result<LoadedConfig, UnifiedConfigError> {
    let explicit_manifest = cli.manifest_path.as_ref().or(env.manifest_path.as_ref());
    let (base_path, base_dir, base_file) = if let Some(path) = explicit_manifest {
        let missing = |source| UnifiedConfigError::MissingExplicitConfig {
            path: path.clone(),
            source,
        };
        let abs_path = std::path::absolute(path).map_err(missing)?;
        let raw = std::fs::read_to_string(&abs_path).map_err(missing)?;
        let parsed = parse_config_file(&abs_path, &raw)?;
        let dir = parent_or_fallback(&abs_path, start_dir);
        (Some(abs_path), dir, Some(parsed))
    } else {
        let manifest = match search {
            ManifestSearch::StartDirOnly => {
                let path = start_dir.join("dreamvm.toml");
                manifest_file_present(&path)?.then(|| ProjectRoot {
                    root_dir: start_dir.to_path_buf(),
                    manifest_path: path,
                })
            }
            ManifestSearch::Upward => discover_project_root(start_dir)?,
        };
        match manifest {
            Some(root) => {
                let base = read_config_file(&root.manifest_path)?;
                let file = std::path::absolute(&root.manifest_path).unwrap_or(root.manifest_path);
                (Some(file), root.root_dir, Some(base))
            }
            None => (None, start_dir.to_path_buf(), None),
        }
    };

    let explicit_runtime = cli.config_path.as_ref().or(env.config_path.as_ref());
    let runtime_file = if let Some(path) = explicit_runtime {
        let missing = |source| UnifiedConfigError::MissingExplicitConfig {
            path: path.clone(),
            source,
        };
        let abs_path = std::path::absolute(path).map_err(missing)?;
        if base_path.as_deref() == Some(abs_path.as_path()) {
            None
        } else {
            let raw = std::fs::read_to_string(&abs_path).map_err(missing)?;
            let parsed = parse_config_file(&abs_path, &raw)?;
            Some((abs_path, parsed))
        }
    } else {
        None
    };

    let (file, manifest_dir) = match (&base_path, &runtime_file) {
        (Some(manifest), _) => (Some(manifest.clone()), base_dir),
        (None, Some((rt_path, _))) => (
            Some(rt_path.clone()),
            parent_or_fallback(rt_path, start_dir),
        ),
        (None, None) => (None, base_dir),
    };

    let local_file = if base_file.is_some() {
        load_local_override_if_allowed(&manifest_dir, subcommand, cli.locked)?
    } else {
        None
    };

    let resolved = resolve_launch(
        &UnifiedResolveInputs {
            subcommand,
            cli: cli.clone(),
            env: env.clone(),
            runtime_file,
            local_file,
            base_file,
            host_target: None,
        },
        &launch,
    )?;
    Ok(LoadedConfig {
        file,
        dir: manifest_dir,
        resolved,
    })
}

// ---------------------------------------------------------------------------
// `dreamvm init` Project Auto-Detection & Starter `dreamvm.toml` Generator
// ---------------------------------------------------------------------------

/// Discovered project layout in an existing directory for `dreamvm init`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedProjectLayout {
    /// Discovered project/application name. Falls back to the directory name
    /// (with `-` replaced by `_`) when the manifest is unreadable or carries no
    /// extractable package name.
    pub name: String,
    /// Recommended `[project] runtime`.
    pub runtime: ProjectRuntime,
    /// Discovered BEAM build tool (`mix` / `gleam` / `rebar3`), when present.
    pub beam_kind: Option<BeamProjectKind>,
    /// Discovered Cargo manifest paths relative to the project root.
    pub cargo_manifests: Vec<PathBuf>,
}

fn extract_mix_app_name(src: &str) -> Option<String> {
    let idx = src.find("app:")?;
    let after = src[idx + 4..].trim_start();
    let atom = after.strip_prefix(':')?;
    let end = atom
        .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .unwrap_or(atom.len());
    let name = &atom[..end];
    (!name.is_empty()).then(|| name.to_owned())
}

fn extract_toml_package_name(src: &str, section: Option<&str>) -> Option<String> {
    let val: toml::Value = toml::from_str(src).ok()?;
    match section {
        Some(sec) => val.get(sec)?.get("name")?.as_str().map(str::to_owned),
        None => val.get("name")?.as_str().map(str::to_owned),
    }
}

/// Discover Cargo manifests in the conventional native, workspace, and root layouts.
#[must_use]
pub fn discover_cargo_manifests(project_root: &Path) -> Vec<PathBuf> {
    let mut manifests: Vec<_> = ["native/Cargo.toml", "native/service/Cargo.toml"]
        .into_iter()
        .map(PathBuf::from)
        .filter(|manifest| project_root.join(manifest).is_file())
        .collect();
    for dir in ["native", "crates"] {
        if dir == "crates" && project_root.join("Cargo.toml").is_file() {
            manifests.push(PathBuf::from("Cargo.toml"));
        }
        let start = manifests.len();
        manifests.extend(
            std::fs::read_dir(project_root.join(dir))
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
                .map(|entry| Path::new(dir).join(entry.file_name()).join("Cargo.toml"))
                .filter(|manifest| {
                    manifest != Path::new("native/service/Cargo.toml")
                        && project_root.join(manifest).is_file()
                }),
        );
        manifests[start..].sort();
    }
    manifests
}

/// Auto-detect Mix (`mix.exs`), Gleam (`gleam.toml`), rebar3 (`rebar.config`), and Cargo
/// manifests in `project_root` and its conventional Cargo directories.
///
/// When several BEAM manifests are present, the first match in `mix.exs` >
/// `gleam.toml` > `rebar.config` order wins; the root `Cargo.toml` is only
/// consulted when no BEAM manifest exists.
#[must_use]
pub fn detect_project_layout(project_root: &Path) -> DetectedProjectLayout {
    let fallback_name = project_root
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("my_app")
        .replace('-', "_");

    let mix_path = project_root.join("mix.exs");
    let gleam_path = project_root.join("gleam.toml");
    let rebar_path = project_root.join("rebar.config");
    let root_cargo = project_root.join("Cargo.toml");
    let cargo_manifests = discover_cargo_manifests(project_root);

    if mix_path.is_file() {
        let name = std::fs::read_to_string(&mix_path)
            .ok()
            .and_then(|s| extract_mix_app_name(&s))
            .unwrap_or(fallback_name);
        return DetectedProjectLayout {
            name,
            runtime: ProjectRuntime::Elixir,
            beam_kind: Some(BeamProjectKind::Mix),
            cargo_manifests,
        };
    }

    if gleam_path.is_file() {
        let name = std::fs::read_to_string(&gleam_path)
            .ok()
            .and_then(|s| extract_toml_package_name(&s, None))
            .unwrap_or(fallback_name);
        return DetectedProjectLayout {
            name,
            runtime: ProjectRuntime::Otp,
            beam_kind: Some(BeamProjectKind::Gleam),
            cargo_manifests,
        };
    }

    if rebar_path.is_file() {
        return DetectedProjectLayout {
            name: fallback_name,
            runtime: ProjectRuntime::Otp,
            beam_kind: Some(BeamProjectKind::Rebar3),
            cargo_manifests,
        };
    }

    let name = if root_cargo.is_file() {
        std::fs::read_to_string(&root_cargo)
            .ok()
            .and_then(|s| extract_toml_package_name(&s, Some("package")))
            .unwrap_or(fallback_name)
    } else {
        fallback_name
    };

    DetectedProjectLayout {
        name,
        runtime: ProjectRuntime::None,
        beam_kind: None,
        cargo_manifests,
    }
}

/// Render a clean, self-documenting unified `dreamvm.toml` starter for `layout`.
#[must_use]
pub fn render_starter_dream_toml(layout: &DetectedProjectLayout) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# dreamvm.toml - Project orchestration, dev workflow, profiles, and VM runtime configuration."
    );
    let _ = writeln!(
        out,
        "# Rust dependencies live in Cargo.toml + Cargo.lock; BEAM dependencies live in mix.exs / gleam.toml / rebar.config."
    );
    let _ = writeln!(
        out,
        "# Inspect resolved settings and winning sources anytime: `dreamvm config effective`\n"
    );

    let _ = writeln!(out, "[project]");
    // TOML escapes differ from Rust's: `{:?}` would write `\u{301}`.
    let toml_str = |text: &str| toml::Value::String(text.to_owned());
    let name = toml_str(&layout.name);
    let _ = writeln!(out, "name = {name}");
    let _ = writeln!(out, "runtime = {}", toml_str(layout.runtime.as_str()));
    if let Some(beam_kind) = layout.beam_kind {
        let _ = writeln!(out, "beam = {{ kind = {} }}", toml_str(beam_kind.as_str()));
        let _ = writeln!(out, "start_apps = [{name}]");
    }

    let _ = writeln!(out, "\n[rust]");
    let _ = writeln!(
        out,
        "# Auto-discovers Cargo.toml, native/Cargo.toml, native/*/Cargo.toml, and crates/*/Cargo.toml."
    );
    match layout.cargo_manifests.as_slice() {
        [manifest] if manifest != Path::new("Cargo.toml") => {
            let path = manifest
                .to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, "/");
            let _ = writeln!(out, "manifest = {}", toml_str(&path));
        }
        _ => {
            let _ = writeln!(out, "# manifest = \"Cargo.toml\"");
        }
    }
    let _ = writeln!(out, "# features = []");
    let _ = writeln!(
        out,
        "# build_tool = \"cargo\"          # \"cargo\" | \"zigbuild\" | \"cross\""
    );

    let _ = writeln!(out, "\n[build]");
    let _ = writeln!(
        out,
        "codegen = \"jit\"                 # \"jit\" | \"aot\" | \"aot-only\" | \"aot-closed\""
    );
    let _ = writeln!(out, "snapshot = true");
    let _ = writeln!(
        out,
        "shake = \"none\"                  # \"none\" | \"modules\" | \"deep\""
    );
    let _ = writeln!(
        out,
        "allocator = \"jemalloc\"          # \"jemalloc\" | \"mimalloc\" | \"system\""
    );

    let _ = writeln!(out, "\n[logging]");
    let _ = writeln!(out, "level = \"info\"");
    let _ = writeln!(out, "format = \"text\"");

    let _ = writeln!(out, "\n[observability]");
    let _ = writeln!(out, "crashdump = {{ enabled = true, format = \"both\" }}");

    let _ = writeln!(out, "\n[profiles.prod]");
    let _ = writeln!(out, "node = {{ cookie_mode = \"fail-if-missing\" }}");
    let _ = writeln!(out, "logging = {{ format = \"json\" }}");
    out
}

/// Auto-detect manifests in `project_root` and render a starter `dreamvm.toml`.
#[must_use]
pub fn generate_starter_dream_toml(project_root: &Path) -> String {
    let layout = detect_project_layout(project_root);
    render_starter_dream_toml(&layout)
}

/// Non-destructively initialize `dreamvm.toml` in `project_root` (refusing to overwrite an existing
/// `dreamvm.toml` unless `force == true`) and ensure `/dreamvm.local.toml`, `/.dreamvm/`, and
/// `/build/` are listed in `.gitignore`.
///
/// # Errors
///
/// Returns [`UnifiedConfigError::AlreadyExists`] if `dreamvm.toml` already exists and `force` is
/// `false`, or [`UnifiedConfigError::Io`] on filesystem errors.
pub fn init_dreamvm_toml_in_dir(
    project_root: &Path,
    force: bool,
) -> Result<PathBuf, UnifiedConfigError> {
    let layout = detect_project_layout(project_root);
    init_dreamvm_toml_for_layout(project_root, &layout, force)
}

/// Write the starter after the caller has resolved the project's layout.
///
/// # Errors
///
/// As [`init_dreamvm_toml_in_dir`].
pub fn init_dreamvm_toml_for_layout(
    project_root: &Path,
    layout: &DetectedProjectLayout,
    force: bool,
) -> Result<PathBuf, UnifiedConfigError> {
    let target_path = project_root.join("dreamvm.toml");
    if target_path.exists() && !force {
        return Err(UnifiedConfigError::AlreadyExists(target_path));
    }
    let starter = render_starter_dream_toml(layout);
    UnifiedDreamToml::parse(&starter)?;
    let gitignore_path = project_root.join(".gitignore");
    let existing = match std::fs::read(&gitignore_path) {
        Ok(bytes) => bytes,
        Err(source) if source.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(source) => {
            return Err(UnifiedConfigError::Io {
                path: gitignore_path,
                source,
            });
        }
    };
    // Only the missing rules are appended: truncating and rewriting the bytes
    // read above would drop edits another process made since the read, and the
    // file need not be UTF-8 to be a valid ignore list.
    let mut appended = String::new();
    let listed = String::from_utf8_lossy(&existing);
    let mut needs_separator = !existing.is_empty() && !existing.ends_with(b"\n");
    for (canonical, alt) in [
        ("/dreamvm.local.toml", "dreamvm.local.toml"),
        ("/.dreamvm/", ".dreamvm/"),
        ("/build/", "build/"),
    ] {
        let already_ignored = listed
            .lines()
            .any(|line| matches!(line.trim(), trimmed if trimmed == canonical || trimmed == alt));
        if !already_ignored {
            if needs_separator {
                appended.push('\n');
                needs_separator = false;
            }
            appended.push_str(canonical);
            appended.push('\n');
        }
    }
    if !appended.is_empty() {
        let io_error = |source| UnifiedConfigError::Io {
            path: gitignore_path.clone(),
            source,
        };
        std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(&gitignore_path)
            .and_then(|mut file| io::Write::write_all(&mut file, appended.as_bytes()))
            .map_err(io_error)?;
    }
    // The starter goes last: it is what makes a rerun refuse, so no earlier
    // failure may leave it behind. Stage into a uniquely named temp file beside
    // its destination (`create_new(true)` loop) and publish atomically: rename
    // over it with `force`, otherwise hard-link with a `create_new(true)` copy
    // fallback for filesystems without hard links (FAT32, exFAT, FUSE/SMB).
    static STAGE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    struct TempPathGuard(Option<PathBuf>);
    impl Drop for TempPathGuard {
        fn drop(&mut self) {
            if let Some(p) = self.0.take() {
                let _ = std::fs::remove_file(p);
            }
        }
    }
    let (staged_path, mut staged_file) = {
        let mut created = None;
        for _ in 0..64 {
            let seq = STAGE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let candidate =
                project_root.join(format!(".dreamvm.toml.{}.{seq}.tmp", std::process::id()));
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate)
            {
                Ok(file) => {
                    created = Some((candidate, file));
                    break;
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(source) => {
                    return Err(UnifiedConfigError::Io {
                        path: target_path,
                        source,
                    });
                }
            }
        }
        created.ok_or_else(|| UnifiedConfigError::Io {
            path: target_path.clone(),
            source: io::Error::new(
                io::ErrorKind::AlreadyExists,
                "could not allocate unique staging file for dreamvm.toml",
            ),
        })?
    };
    let mut stage_guard = TempPathGuard(Some(staged_path.clone()));
    let published = io::Write::write_all(&mut staged_file, starter.as_bytes())
        .and_then(|()| staged_file.sync_all())
        .and_then(|()| {
            drop(staged_file);
            if force {
                std::fs::rename(&staged_path, &target_path)?;
                stage_guard.0 = None;
                Ok(())
            } else {
                match std::fs::hard_link(&staged_path, &target_path) {
                    Ok(()) => Ok(()),
                    Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Err(err),
                    Err(_) => {
                        let mut file = std::fs::OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(&target_path)?;
                        io::Write::write_all(&mut file, starter.as_bytes())?;
                        file.sync_all()
                    }
                }
            }
        });
    drop(stage_guard);
    match published {
        Ok(()) => Ok(target_path),
        Err(source) if source.kind() == io::ErrorKind::AlreadyExists => {
            Err(UnifiedConfigError::AlreadyExists(target_path))
        }
        Err(source) => Err(UnifiedConfigError::Io {
            path: target_path,
            source,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mix_lib_dirs_follow_the_environment_or_mix_build_path() {
        let project = Path::new("/app/beam");
        let env = MixBuild {
            env: "test".to_owned(),
            build_path: None,
        };
        assert_eq!(env.lib_dir(project), project.join("_build/test/lib"));
        let relative = MixBuild {
            env: "test".to_owned(),
            build_path: Some(PathBuf::from("out/mix")),
        };
        assert_eq!(relative.lib_dir(project), project.join("out/mix/lib"));
        let absolute = MixBuild {
            env: "test".to_owned(),
            build_path: Some(PathBuf::from("/builds/beam")),
        };
        assert_eq!(absolute.lib_dir(project), Path::new("/builds/beam/lib"));
    }

    #[test]
    fn byte_size_and_duration_spec_parse_human_units_and_integers() {
        assert_eq!(
            ByteSize::parse("2GiB").unwrap().as_bytes(),
            2 * 1024 * 1024 * 1024
        );
        assert_eq!(
            ByteSize::parse("50MiB").unwrap().as_bytes(),
            50 * 1024 * 1024
        );
        assert_eq!(ByteSize::parse("64KiB").unwrap().as_bytes(), 64 * 1024);
        assert_eq!(ByteSize::parse("10MB").unwrap().as_bytes(), 10_000_000);
        assert_eq!(ByteSize::parse("4096").unwrap().as_bytes(), 4096);
        assert!(ByteSize::parse("-5").is_err());
        assert!(ByteSize::parse("12PiB").is_err());

        assert_eq!(DurationSpec::parse("10s").unwrap().as_millis(), 10_000);
        assert_eq!(DurationSpec::parse("500ms").unwrap().as_millis(), 500);
        assert_eq!(DurationSpec::parse("2m").unwrap().as_millis(), 120_000);
        assert_eq!(DurationSpec::parse("1h").unwrap().as_millis(), 3_600_000);
        assert!(DurationSpec::parse("10days").is_err());
    }

    #[test]
    fn duration_spec_millis_saturate_instead_of_wrapping() {
        let past_u64 = DurationSpec(Duration::from_secs(u64::MAX));
        assert_eq!(past_u64.as_millis(), u64::MAX);
        let exact = DurationSpec::from_millis(u64::MAX);
        assert_eq!(exact.as_millis(), u64::MAX);
        assert_eq!(DurationSpec::from_millis(1_500).as_millis(), 1_500);
    }

    #[test]
    fn every_unified_epmd_mode_keeps_its_own_legacy_mode() {
        for (unified, legacy) in [
            (UnifiedEpmdMode::Auto, EpmdMode::Auto),
            (UnifiedEpmdMode::Embedded, EpmdMode::Embedded),
            (UnifiedEpmdMode::External, EpmdMode::External),
            (UnifiedEpmdMode::Private, EpmdMode::Private),
            (UnifiedEpmdMode::None, EpmdMode::None),
        ] {
            assert_eq!(unified.to_legacy_epmd_mode(), legacy);
        }
    }

    #[test]
    fn an_explicit_tls_verify_policy_without_material_is_an_error() {
        let doc = UnifiedDreamToml::parse(
            r#"
            [project]
            name = "my_app"
            runtime = "elixir"
            beam = { kind = "mix" }
            start_apps = ["my_app"]

            [node.tls]
            verify = "server"
            "#,
        )
        .unwrap();

        let resolved = resolve_unified(&UnifiedResolveInputs {
            base_file: Some(doc),
            ..Default::default()
        });

        assert!(matches!(
            resolved,
            Err(UnifiedConfigError::IncompleteNodeTls)
        ));
    }

    #[test]
    fn unified_schema_rejects_unknown_keys_and_rust_dependencies_in_dream_toml() {
        // Putting Cargo dependencies inside `[rust]` must fail loudly (`deny_unknown_fields`).
        let bad_rust_deps = r#"
            [rust]
            dependencies = { serde = "1.0" }
        "#;
        assert!(matches!(
            UnifiedDreamToml::parse(bad_rust_deps),
            Err(UnifiedConfigError::Toml(_))
        ));
    }

    #[test]
    fn eight_rung_precedence_ladder_and_provenance_resolve_independently() {
        let base_toml = r#"
            [project]
            name = "my_app"
            runtime = "elixir"
            beam = { kind = "mix" }
            start_apps = ["my_app"]

            [rust]
            manifest = "native/Cargo.toml"
            build_tool = "cargo"

            [build]
            codegen = "jit"
            allocator = "jemalloc"

            [vm]
            schedulers = 4
            dirty_io_schedulers = 12
            shutdown_timeout = "15s"

            [limits]
            max_memory = "1GiB"
            max_processes = 262144

            [logging]
            level = "info"
            format = "text"

            [profiles.prod]
            node = { cookie_mode = "fail-if-missing" }
            logging = { format = "json", level = "warning" }

            [targets.ios.build]
            codegen = "aot-only"
            allocator = "system"
            runtime_features = ["mobile-aot"]

            [targets."aarch64-apple-ios".rust]
            rustflags = ["-C", "link-arg=-Wl,-dead_strip"]

            [targets."aarch64-apple-ios".build]
            allocator = "mimalloc"
        "#;

        let local_toml = r#"
            [vm]
            async_threads = 6
        "#;

        // The runtime file's own sublayers compete too: its exact-target overlay
        // outranks its profile overlay, which outranks its base tables, and
        // both precedence relationships have competing values on both sides.
        let runtime_toml = r#"
            [limits]
            max_processes = 524288

            [logging]
            level = "info"

            [profiles.prod.limits]
            max_processes = 262144

            [profiles.prod.logging]
            level = "debug"

            [targets."aarch64-apple-ios".logging]
            level = "notice"
        "#;

        let base = UnifiedDreamToml::parse(base_toml).unwrap();
        let local = UnifiedDreamToml::parse(local_toml).unwrap();
        let runtime = UnifiedDreamToml::parse(runtime_toml).unwrap();

        let env = UnifiedEnvOverrides::from_lookup(|k| match k {
            "DREAMVM_MAX_MEMORY" => Some(OsString::from("2GiB")),
            _ => None,
        })
        .unwrap();

        let cli = UnifiedCliOverrides {
            schedulers: Some(16),
            ..Default::default()
        };

        let resolved = resolve_unified(&UnifiedResolveInputs {
            subcommand: SubcommandKind::Daemon, // default profile = "prod", allows local unless locked
            cli,
            env,
            runtime_file: Some((PathBuf::from("/etc/dream/runtime.toml"), runtime)),
            local_file: Some(local),
            base_file: Some(base),
            host_target: Some("aarch64-apple-ios".to_owned()),
        })
        .unwrap();

        assert_eq!(resolved.active_profile, "prod");
        assert_eq!(resolved.active_target, "aarch64-apple-ios");
        // The host-target fallback reports its source on `build.target`:
        assert_eq!(
            resolved.provenance_of("build.target"),
            Some(&ConfigRung::Default)
        );

        // Rung 1: CLI
        assert_eq!(resolved.effective.schedulers, Some(16));
        assert_eq!(
            resolved.provenance_of("vm.schedulers"),
            Some(&ConfigRung::Cli)
        );

        // Rung 2: Env (`DREAMVM_MAX_MEMORY`)
        assert_eq!(
            resolved.effective.max_memory,
            Some(ByteSize(2 * 1024 * 1024 * 1024))
        );
        assert_eq!(
            resolved.provenance_of("limits.max_memory"),
            Some(&ConfigRung::Env("DREAMVM_MAX_MEMORY"))
        );

        // Rung 3: RuntimeFile (`/etc/dream/runtime.toml`). Both runtime-file
        // sublayer relationships are pinned: the profile table outranks the
        // file's base tables, and the exact-target overlay outranks the
        // profile table.
        assert_eq!(resolved.effective.max_processes, 262_144);
        assert_eq!(
            resolved.provenance_of("limits.max_processes"),
            Some(&ConfigRung::RuntimeFile(PathBuf::from(
                "/etc/dream/runtime.toml"
            )))
        );
        assert_eq!(resolved.effective.log_level, "notice");
        assert_eq!(
            resolved.provenance_of("logging.level"),
            Some(&ConfigRung::RuntimeFile(PathBuf::from(
                "/etc/dream/runtime.toml"
            )))
        );

        // Rung 4: LocalFile (`dreamvm.local.toml`)
        assert_eq!(resolved.effective.async_threads, 6);
        assert_eq!(
            resolved.provenance_of("vm.async_threads"),
            Some(&ConfigRung::LocalFile)
        );

        // Rung 5: Target (`[targets.ios]` family + `[targets."aarch64-apple-ios"]` exact triple)
        // `codegen` is family-only, so the family overlay supplies it; `allocator` is
        // set by both, so the more specific exact triple wins.
        assert_eq!(resolved.effective.codegen, BuildCodegen::AotOnly);
        assert_eq!(resolved.effective.allocator, BuildAllocator::Mimalloc);
        assert_eq!(
            resolved.provenance_of("build.codegen"),
            Some(&ConfigRung::Target("ios".to_owned()))
        );
        assert_eq!(
            resolved.provenance_of("build.allocator"),
            Some(&ConfigRung::Target("aarch64-apple-ios".to_owned()))
        );
        assert_eq!(
            resolved.effective.rust_rustflags,
            vec!["-C".to_owned(), "link-arg=-Wl,-dead_strip".to_owned()]
        );
        assert_eq!(
            resolved.provenance_of("rust.rustflags"),
            Some(&ConfigRung::Target("aarch64-apple-ios".to_owned()))
        );

        // Rung 6: Profile (`[profiles.prod]`)
        assert_eq!(resolved.effective.cookie_mode, CookieMode::FailIfMissing);
        assert_eq!(resolved.effective.log_format, "json");
        assert_eq!(
            resolved.provenance_of("logging.format"),
            Some(&ConfigRung::Profile("prod".to_owned()))
        );

        // Rung 7: Base (`dreamvm.toml`)
        assert_eq!(resolved.effective.dirty_io_schedulers, 12);
        assert_eq!(
            resolved.provenance_of("vm.dirty_io_schedulers"),
            Some(&ConfigRung::BaseFile)
        );

        // Rung 8: Default
        assert_eq!(resolved.effective.max_ports, DEFAULT_MAX_PORTS);
        assert_eq!(
            resolved.provenance_of("limits.max_ports"),
            Some(&ConfigRung::Default)
        );

        // Verify table, JSON, and `to_vm_config` bridge! Each checked key must
        // own its table row's whole setting column and the row's whole source
        // column, and the JSON must parse with the typed members at their own
        // keys, not merely appear somewhere in the report. Keys and source
        // labels contain no spaces, so the key is the row's first token and
        // the source its last; a longer key sharing the prefix lands on its
        // own row and cannot satisfy this lookup.
        let table = resolved.format_table();
        let table_columns = |key: &str| -> (String, String) {
            let line = table
                .lines()
                .find(|l| l.split_whitespace().next() == Some(key))
                .unwrap_or_else(|| panic!("no exact setting row for {key}: {table}"));
            let mut tokens: Vec<&str> = line.split_whitespace().collect();
            assert_eq!(tokens.first().copied(), Some(key), "row for {key}: {line}");
            let source = tokens.pop().unwrap_or_default().to_owned();
            let value = tokens[1..].join(" ");
            (value, source)
        };
        assert_eq!(table_columns("vm.schedulers").1, "cli");
        assert_eq!(
            table_columns("limits.max_memory").1,
            "env:DREAMVM_MAX_MEMORY"
        );
        assert_eq!(
            table_columns("limits.max_processes").1,
            "runtime-file:/etc/dream/runtime.toml"
        );
        assert_eq!(
            table_columns("vm.async_threads").1,
            "local:dreamvm.local.toml"
        );
        assert_eq!(
            table_columns("build.allocator").1,
            "target:aarch64-apple-ios"
        );
        assert_eq!(table_columns("build.codegen").1, "target:ios");
        assert_eq!(table_columns("logging.format").1, "profile:prod");
        assert_eq!(
            table_columns("vm.dirty_io_schedulers").1,
            "base:dreamvm.toml"
        );
        // The runtime-file sublayer rows carry their setting value as well:
        assert_eq!(
            table_columns("logging.level"),
            (
                "notice".to_owned(),
                "runtime-file:/etc/dream/runtime.toml".to_owned()
            )
        );
        assert_eq!(
            table_columns("limits.max_processes"),
            (
                "262144".to_owned(),
                "runtime-file:/etc/dream/runtime.toml".to_owned()
            )
        );

        let json = resolved.format_json();
        let parsed: serde_json::Value =
            serde_json::from_str(&json).expect("format_json emits valid JSON");
        assert_eq!(parsed["profile"], "prod");
        assert_eq!(parsed["target"], "aarch64-apple-ios");
        assert_eq!(
            parsed["settings"]["vm.schedulers"],
            serde_json::json!({ "value": 16, "source": "cli" })
        );
        assert_eq!(
            parsed["settings"]["limits.max_memory"],
            serde_json::json!({ "value": 2_147_483_648_u64, "source": "env:DREAMVM_MAX_MEMORY" })
        );
        assert_eq!(
            parsed["settings"]["build.target"],
            serde_json::json!({ "value": "aarch64-apple-ios", "source": "default" })
        );
        assert_eq!(
            parsed["settings"]["vm.async_threads"],
            serde_json::json!({ "value": 6, "source": "local:dreamvm.local.toml" })
        );
        assert_eq!(
            parsed["settings"]["logging.level"],
            serde_json::json!({ "value": "notice", "source": "runtime-file:/etc/dream/runtime.toml" })
        );
        assert_eq!(
            parsed["settings"]["limits.max_processes"],
            serde_json::json!({ "value": 262144, "source": "runtime-file:/etc/dream/runtime.toml" })
        );

        let vm_cfg = resolved.to_vm_config(Path::new("."), &VmFlags::default(), None);
        assert_eq!(vm_cfg.scheduler.schedulers, Some(16));
        assert_eq!(vm_cfg.logging.format, "json");
        assert_eq!(vm_cfg.security.cookie_mode, CookieMode::FailIfMissing);
    }

    #[test]
    fn build_and_locked_modes_ignore_dreamvm_local_toml_and_missing_dreamvm_config_fails_loudly() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("dreamvm.toml"), "[vm]\nasync_threads = 4\n").unwrap();
        std::fs::write(
            tmp.path().join("dreamvm.local.toml"),
            "[vm]\nasync_threads = 12\n",
        )
        .unwrap();

        // `dev` loads `dreamvm.local.toml`:
        let dev = load_and_resolve_unified(
            tmp.path(),
            ManifestSearch::StartDirOnly,
            SubcommandKind::Dev,
            &UnifiedCliOverrides::default(),
            &UnifiedEnvOverrides::default(),
        )
        .unwrap()
        .resolved;
        assert_eq!(dev.effective.async_threads, 12);
        assert_eq!(
            dev.provenance_of("vm.async_threads"),
            Some(&ConfigRung::LocalFile)
        );
        assert_eq!(
            dev.provenance_of("vm.async_threads").unwrap().label(),
            "local:dreamvm.local.toml"
        );

        // `build` ignores `dreamvm.local.toml`:
        let build = load_and_resolve_unified(
            tmp.path(),
            ManifestSearch::StartDirOnly,
            SubcommandKind::Build,
            &UnifiedCliOverrides::default(),
            &UnifiedEnvOverrides::default(),
        )
        .unwrap()
        .resolved;
        assert_eq!(build.effective.async_threads, 4);
        assert_eq!(
            build.provenance_of("vm.async_threads"),
            Some(&ConfigRung::BaseFile)
        );
        assert_eq!(
            build.provenance_of("vm.async_threads").unwrap().label(),
            "base:dreamvm.toml"
        );

        // `--locked` ignores `dreamvm.local.toml` even on subcommands that
        // would otherwise allow it:
        let locked = load_and_resolve_unified(
            tmp.path(),
            ManifestSearch::StartDirOnly,
            SubcommandKind::Dev,
            &UnifiedCliOverrides {
                locked: true,
                ..Default::default()
            },
            &UnifiedEnvOverrides::default(),
        )
        .unwrap()
        .resolved;
        assert_eq!(locked.effective.async_threads, 4);
        assert_eq!(
            locked.provenance_of("vm.async_threads"),
            Some(&ConfigRung::BaseFile)
        );

        // Explicit missing `DREAMVM_CONFIG` fails loudly instead of silently falling back:
        let missing_env = UnifiedEnvOverrides {
            config_path: Some(tmp.path().join("does_not_exist.toml")),
            ..Default::default()
        };
        let err = load_and_resolve_unified(
            tmp.path(),
            ManifestSearch::StartDirOnly,
            SubcommandKind::Daemon,
            &UnifiedCliOverrides::default(),
            &missing_env,
        )
        .unwrap_err();
        let UnifiedConfigError::MissingExplicitConfig { path, source } = err else {
            panic!("expected MissingExplicitConfig, got {err:?}")
        };
        assert_eq!(path, tmp.path().join("does_not_exist.toml"));
        assert_eq!(source.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn explicit_manifest_replaces_directory_manifest_and_config_layers_over_it() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("proj");
        std::fs::create_dir_all(proj.join(".git")).unwrap();
        std::fs::write(proj.join("dreamvm.toml"), "broken = [unclosed\n").unwrap();
        let external = tmp.path().join("external.toml");
        std::fs::write(
            &external,
            "[vm]\nschedulers = 3\n\n[profiles.prod.vm]\nasync_threads = 9\n",
        )
        .unwrap();
        let cli_manifest = UnifiedCliOverrides {
            manifest_path: Some(external.clone()),
            ..Default::default()
        };

        for search in [ManifestSearch::StartDirOnly, ManifestSearch::Upward] {
            let loaded = load_and_resolve_unified(
                &proj,
                search,
                SubcommandKind::Daemon,
                &cli_manifest,
                &UnifiedEnvOverrides::default(),
            )
            .expect("an explicit --manifest replaces the malformed directory manifest");
            assert_eq!(loaded.file.as_deref(), Some(external.as_path()));
            assert_eq!(loaded.dir, tmp.path());
            assert_eq!(loaded.resolved.effective.schedulers, Some(3));
            assert_eq!(loaded.resolved.effective.async_threads, 9);
            assert_eq!(
                loaded.resolved.provenance_of("vm.schedulers"),
                Some(&ConfigRung::BaseFile)
            );
            assert_eq!(
                loaded.resolved.provenance_of("vm.async_threads"),
                Some(&ConfigRung::Profile("prod".to_owned()))
            );
        }

        // Without the explicit manifest, both modes report the malformed manifest by path.
        for search in [ManifestSearch::StartDirOnly, ManifestSearch::Upward] {
            let err = load_and_resolve_unified(
                &proj,
                search,
                SubcommandKind::Daemon,
                &UnifiedCliOverrides::default(),
                &UnifiedEnvOverrides::default(),
            )
            .unwrap_err();
            assert!(
                err.to_string()
                    .contains(&proj.join("dreamvm.toml").display().to_string()),
                "{err}"
            );
        }

        // Only `Upward` finds the manifest from a subdirectory.
        std::fs::write(
            proj.join("dreamvm.toml"),
            "[project]\nname = \"base_app\"\n[vm]\nschedulers = 5\nasync_threads = 6\n",
        )
        .unwrap();
        let sub = proj.join("nested");
        std::fs::create_dir_all(&sub).unwrap();
        let resolve_from_sub = |search| {
            load_and_resolve_unified(
                &sub,
                search,
                SubcommandKind::Daemon,
                &UnifiedCliOverrides::default(),
                &UnifiedEnvOverrides::default(),
            )
            .unwrap()
        };
        let upward = resolve_from_sub(ManifestSearch::Upward);
        assert_eq!(upward.file, Some(proj.join("dreamvm.toml")));
        assert_eq!(upward.dir, proj);
        assert_eq!(upward.resolved.effective.schedulers, Some(5));
        let local = resolve_from_sub(ManifestSearch::StartDirOnly);
        assert_eq!(local.file, None);
        assert_eq!(local.dir, sub);
        assert_eq!(local.resolved.effective.schedulers, None);

        // `--config <PATH>` (even if named `dreamvm.toml`) layers at Rung 3 over the
        // discovered project manifest without dropping `[project]` or base `[vm]` settings.
        let overlay_dir = tmp.path().join("etc_overlay");
        std::fs::create_dir_all(&overlay_dir).unwrap();
        let overlay = overlay_dir.join("dreamvm.toml");
        std::fs::write(&overlay, "[vm]\nschedulers = 12\n").unwrap();
        let cli_overlay = UnifiedCliOverrides {
            config_path: Some(overlay.clone()),
            ..Default::default()
        };
        let layered = load_and_resolve_unified(
            &sub,
            ManifestSearch::Upward,
            SubcommandKind::Daemon,
            &cli_overlay,
            &UnifiedEnvOverrides::default(),
        )
        .expect("Rung 3 --config layers over discovered base dreamvm.toml");
        assert_eq!(layered.file, Some(proj.join("dreamvm.toml")));
        assert_eq!(layered.dir, proj);
        assert_eq!(
            layered.resolved.effective.project_name.as_deref(),
            Some("base_app")
        );
        assert_eq!(layered.resolved.effective.async_threads, 6);
        assert_eq!(layered.resolved.effective.schedulers, Some(12));
        assert_eq!(
            layered.resolved.provenance_of("vm.schedulers"),
            Some(&ConfigRung::RuntimeFile(overlay))
        );
    }

    #[test]
    fn anchor_path_and_explicit_manifest_never_walk_upward_into_parent_manifest() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("proj");
        let sub = proj.join("nested/sub");
        let ext_dir = tmp.path().join("external");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(proj.join(".git")).unwrap();
        std::fs::create_dir_all(&ext_dir).unwrap();

        std::fs::write(
            proj.join("dreamvm.toml"),
            "[project]\nname = \"host_proj\"\n\n[logging]\nfile = \"logs/app.log\"\n",
        )
        .unwrap();
        let custom_cfg = ext_dir.join("settings.toml");
        std::fs::write(
            &custom_cfg,
            "[project]\ncode_paths = [\"ebin\"]\n\n[toolchain]\notp_root = \"rel_otp\"\n",
        )
        .unwrap();

        // 1. Explicit `--manifest` never walks upward to `proj/dreamvm.toml`:
        let cli_manifest = UnifiedCliOverrides {
            manifest_path: Some(custom_cfg.clone()),
            ..Default::default()
        };
        let env = UnifiedEnvOverrides {
            crashdump_path: Some((PathBuf::from("cwd_crash.dump"), "ERL_CRASH_DUMP")),
            ..Default::default()
        };
        let LoadedConfig {
            dir: manifest_dir,
            resolved,
            ..
        } = load_and_resolve_unified(
            &sub,
            ManifestSearch::Upward,
            SubcommandKind::Run,
            &cli_manifest,
            &env,
        )
        .unwrap();
        assert_eq!(manifest_dir, ext_dir);
        assert_eq!(resolved.effective.project_name, None);
        assert_eq!(resolved.effective.log_file, None);
        assert_eq!(
            resolved.anchor_path(
                "project.code_paths",
                &resolved.effective.code_paths[0],
                &manifest_dir
            ),
            ext_dir.join("ebin")
        );
        assert_eq!(
            resolved.anchor_path(
                "toolchain.otp_root",
                resolved.effective.toolchain_otp_root.as_deref().unwrap(),
                &manifest_dir
            ),
            ext_dir.join("rel_otp")
        );
        assert_eq!(
            resolved.anchor_path(
                "observability.crashdump.path",
                resolved.effective.crashdump.path.as_deref().unwrap(),
                &manifest_dir
            ),
            PathBuf::from("cwd_crash.dump")
        );

        // 2. Explicit `--config` or `DREAMVM_CONFIG` layers over `proj/dreamvm.toml`,
        // anchoring base paths to `proj` and runtime-overlay paths to `ext_dir`:
        for (cli_cfg, env_cfg) in [
            (Some(custom_cfg.clone()), None),
            (None, Some(custom_cfg.clone())),
        ] {
            let cli = UnifiedCliOverrides {
                config_path: cli_cfg,
                ..Default::default()
            };
            let env = UnifiedEnvOverrides {
                config_path: env_cfg,
                crashdump_path: Some((PathBuf::from("cwd_crash.dump"), "ERL_CRASH_DUMP")),
                ..Default::default()
            };
            let LoadedConfig {
                dir: manifest_dir,
                resolved,
                ..
            } = load_and_resolve_unified(
                &sub,
                ManifestSearch::Upward,
                SubcommandKind::Run,
                &cli,
                &env,
            )
            .unwrap();
            assert_eq!(manifest_dir, proj);
            assert_eq!(
                resolved.effective.project_name.as_deref(),
                Some("host_proj")
            );
            assert_eq!(
                resolved.anchor_path(
                    "logging.file",
                    resolved.effective.log_file.as_deref().unwrap(),
                    &manifest_dir
                ),
                proj.join("logs/app.log")
            );
            assert_eq!(
                resolved.anchor_path(
                    "project.code_paths",
                    &resolved.effective.code_paths[0],
                    &manifest_dir
                ),
                ext_dir.join("ebin")
            );
            assert_eq!(
                resolved.anchor_path(
                    "toolchain.otp_root",
                    resolved.effective.toolchain_otp_root.as_deref().unwrap(),
                    &manifest_dir
                ),
                ext_dir.join("rel_otp")
            );
            assert_eq!(
                resolved.anchor_path(
                    "observability.crashdump.path",
                    resolved.effective.crashdump.path.as_deref().unwrap(),
                    &manifest_dir
                ),
                PathBuf::from("cwd_crash.dump")
            );
        }

        // 2. Direct `resolve_unified` with both `runtime_file` and `base_file` anchors each
        // setting against the specific file that supplied it:
        let base_doc =
            UnifiedDreamToml::parse("[logging]\nfile = \"logs/app.log\"\n").expect("parse base");
        let rt_doc =
            UnifiedDreamToml::parse("[project]\ncode_paths = [\"ebin\"]\n").expect("parse runtime");
        let mixed = resolve_unified(&UnifiedResolveInputs {
            subcommand: SubcommandKind::Run,
            cli: UnifiedCliOverrides::default(),
            env: UnifiedEnvOverrides::default(),
            runtime_file: Some((custom_cfg, rt_doc)),
            local_file: None,
            base_file: Some(base_doc),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            mixed.anchor_path("project.code_paths", Path::new("ebin"), &proj),
            ext_dir.join("ebin")
        );
        assert_eq!(
            mixed.anchor_path("logging.file", Path::new("logs/app.log"), &proj),
            proj.join("logs/app.log")
        );
    }

    #[test]
    fn dreamvm_init_detects_manifests_generates_valid_starter_and_updates_gitignore() {
        let mix_dir = tempfile::tempdir().unwrap();
        std::fs::write(
            mix_dir.path().join("mix.exs"),
            "defmodule DemoWeb.MixProject do\n  def project, do: [app: :demo_web, version: \"0.1.0\"]\nend\n",
        )
        .unwrap();
        std::fs::create_dir_all(mix_dir.path().join("native")).unwrap();
        std::fs::write(
            mix_dir.path().join("native").join("Cargo.toml"),
            "[package]\nname = \"demo_native\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        // Pre-existing rules survive the init append.
        std::fs::write(mix_dir.path().join(".gitignore"), "target/\n").unwrap();

        let created = init_dreamvm_toml_in_dir(mix_dir.path(), false).unwrap();
        assert_eq!(created, mix_dir.path().join("dreamvm.toml"));

        // Second `init` without `force` refuses to overwrite!
        assert!(matches!(
            init_dreamvm_toml_in_dir(mix_dir.path(), false),
            Err(UnifiedConfigError::AlreadyExists(_))
        ));

        // The normal init already produced a valid starter and the ignore
        // rules; the forced rerun below must not be able to introduce
        // anything the first run skipped.
        let text = std::fs::read_to_string(&created).unwrap();
        let parsed = UnifiedDreamToml::parse(&text).unwrap();
        assert_eq!(parsed.project.name.as_deref(), Some("demo_web"));
        assert_eq!(parsed.project.runtime, Some(ProjectRuntime::Elixir));
        assert_eq!(
            parsed.project.beam.as_ref().map(|b| b.kind),
            Some(BeamProjectKind::Mix)
        );
        assert_eq!(
            parsed.rust.manifest.as_deref(),
            Some(Path::new("native/Cargo.toml"))
        );

        let gitignore = std::fs::read_to_string(mix_dir.path().join(".gitignore")).unwrap();
        let count = |needle: &str| {
            gitignore
                .lines()
                .filter(|line| line.trim() == needle)
                .count()
        };
        assert_eq!(count("target/"), 1, "{gitignore}");
        assert_eq!(count("/dreamvm.local.toml"), 1, "{gitignore}");
        assert_eq!(count("/.dreamvm/"), 1, "{gitignore}");
        assert_eq!(count("/build/"), 1, "{gitignore}");

        // A forced rerun rewrites the starter but leaves the ignore file
        // byte-identical: every rule is already present, so nothing is
        // appended a second time.
        init_dreamvm_toml_in_dir(mix_dir.path(), true).unwrap();
        let after_force = std::fs::read_to_string(mix_dir.path().join(".gitignore")).unwrap();
        assert_eq!(
            after_force, gitignore,
            "forced rerun changed the ignore file"
        );
    }

    #[test]
    fn discover_project_root_walks_up_strictly_for_dreamvm_toml_and_stops_at_git() {
        let tmp = tempfile::tempdir().unwrap();
        let outer = tmp.path().join("outer");
        let repo = outer.join("repo");
        let nested = repo.join("apps").join("worker");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(outer.join("dreamvm.toml"), "[project]\nname = \"outer\"\n").unwrap();
        // `.git` at `repo` blocks inheriting `outer/dreamvm.toml`.
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        // A legacy `dream.toml` inside `repo` is ignored completely.
        std::fs::write(repo.join("dream.toml"), "[project]\nname = \"legacy\"\n").unwrap();

        assert_eq!(discover_project_root(&nested).unwrap(), None);

        // Placing `dreamvm.toml` inside `repo` is discovered from `nested`.
        let manifest = repo.join("dreamvm.toml");
        std::fs::write(&manifest, "[project]\nname = \"repo\"\n").unwrap();
        let found = discover_project_root(&nested).unwrap().unwrap();
        assert_eq!(found.root_dir, repo);
        assert_eq!(found.manifest_path, manifest);
    }

    #[test]
    fn discovery_reports_an_uninspectable_manifest_instead_of_walking_past_it() {
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().join("parent");
        let child = parent.join("child");
        std::fs::create_dir_all(&child).unwrap();
        std::fs::write(parent.join("dreamvm.toml"), "[project]\nname = \"p\"\n").unwrap();

        // A directory named `dreamvm.toml` is not a manifest and not "missing".
        std::fs::create_dir(child.join("dreamvm.toml")).unwrap();
        let err = discover_project_root(&child).unwrap_err();
        assert!(
            matches!(&err, UnifiedConfigError::Io { path, .. } if *path == child.join("dreamvm.toml")),
            "{err:?}"
        );
        std::fs::remove_dir(child.join("dreamvm.toml")).unwrap();

        // Without the directory the parent manifest is still found.
        let found = discover_project_root(&child).unwrap().unwrap();
        assert_eq!(found.root_dir, parent);

        // A dangling symlink is a broken manifest, not a missing one.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(tmp.path().join("gone"), child.join("dreamvm.toml"))
                .unwrap();
            let err = discover_project_root(&child).unwrap_err();
            assert!(
                matches!(&err, UnifiedConfigError::Io { path, .. } if *path == child.join("dreamvm.toml")),
                "{err:?}"
            );
        }
    }

    #[test]
    fn start_dir_only_search_reports_a_non_file_manifest() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join("dreamvm.toml")).unwrap();
        let err = load_and_resolve_unified(
            tmp.path(),
            ManifestSearch::StartDirOnly,
            SubcommandKind::Run,
            &UnifiedCliOverrides::default(),
            &UnifiedEnvOverrides::default(),
        )
        .unwrap_err();
        assert!(matches!(err, UnifiedConfigError::Io { .. }), "{err:?}");
    }

    #[test]
    fn init_appends_missing_ignore_rules_without_rewriting_existing_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        // Not UTF-8 and no trailing newline: a read-modify-write of the text
        // would fail or replace it; appending leaves every existing byte alone.
        let mut original = b"target/\n\xff\xfe-binary-entry".to_vec();
        std::fs::write(tmp.path().join(".gitignore"), &original).unwrap();
        init_dreamvm_toml_in_dir(tmp.path(), false).unwrap();
        let after = std::fs::read(tmp.path().join(".gitignore")).unwrap();
        assert!(after.starts_with(&original), "{after:?}");
        original.extend_from_slice(b"\n/dreamvm.local.toml\n/.dreamvm/\n/build/\n");
        assert_eq!(after, original);
    }

    #[test]
    fn new_schema_fields_and_env_overrides_resolve_cleanly() {
        let doc = UnifiedDreamToml::parse(
            r#"
            [project]
            name = "orders"
            runtime = "elixir"
            entry = "Elixir.Orders:main/0"

            [rust]
            bin = "orders-server"

            [build]
            output = "build/orders-bin"

            [toolchain]
            otp_root = "/opt/otp"
            elixir_root = "/opt/elixir"

            [[test.sim]]
            module = "orders_sim"
            function = "sim_entry"
            seeds = 50
            nodes = 3
            schedulers = 2
            max_turns = 10000
            chaos = "net,vfs"
            "#,
        )
        .unwrap();

        let env = UnifiedEnvOverrides::from_lookup(|k| match k {
            "DREAMVM_COOKIE" => Some(OsString::from("")),
            "RELEASE_COOKIE" => Some(OsString::from("ignored-release-cookie")),
            "DREAMVM_EPMD_PORT" => Some(OsString::from("14369")),
            "DREAMVM_TLS_CERT" => Some(OsString::from("/etc/tls/cert.pem")),
            "DREAMVM_TLS_KEY" => Some(OsString::from("/etc/tls/key.pem")),
            "DREAMVM_TLS_CA" => Some(OsString::from("/etc/tls/ca.pem")),
            "DREAMVM_OTP_ROOT" => Some(OsString::from("/env/otp")),
            _ => None,
        })
        .unwrap();

        let resolved = resolve_unified(&UnifiedResolveInputs {
            base_file: Some(doc),
            env,
            ..Default::default()
        })
        .unwrap();

        assert_eq!(
            resolved.effective.project_entry.as_deref(),
            Some("Elixir.Orders:main/0")
        );
        assert_eq!(
            resolved.effective.rust_bin.as_deref(),
            Some("orders-server")
        );
        assert_eq!(
            resolved.effective.build_output.as_deref(),
            Some(Path::new("build/orders-bin"))
        );
        assert_eq!(
            resolved.effective.toolchain_otp_root.as_deref(),
            Some(Path::new("/env/otp"))
        );
        assert_eq!(
            resolved.provenance_of("toolchain.otp_root"),
            Some(&ConfigRung::Env("DREAMVM_OTP_ROOT"))
        );
        assert_eq!(
            resolved.effective.toolchain_elixir_root.as_deref(),
            Some(Path::new("/opt/elixir"))
        );
        assert_eq!(resolved.effective.test_sim.len(), 1);
        assert_eq!(resolved.effective.test_sim[0].module, "orders_sim");
        assert_eq!(
            resolved.effective.test_sim[0].function.as_deref(),
            Some("sim_entry")
        );
        assert_eq!(resolved.effective.test_sim[0].seeds, Some(50));
        assert_eq!(resolved.effective.test_sim[0].nodes, Some(3));
        assert_eq!(resolved.effective.test_sim[0].schedulers, Some(2));
        assert_eq!(resolved.effective.test_sim[0].max_turns, Some(10_000));
        assert_eq!(
            resolved.effective.test_sim[0].chaos.as_deref(),
            Some("net,vfs")
        );
        // An empty DREAMVM_COOKIE disables the cookie, and beats RELEASE_COOKIE.
        assert_eq!(resolved.effective.cookie, None);
        assert_eq!(resolved.effective.cookie_source, CookieSource::Disabled);
        assert_eq!(
            resolved.provenance_of("node.cookie"),
            Some(&ConfigRung::Env("DREAMVM_COOKIE"))
        );
        assert_eq!(
            resolved.effective.epmd,
            Some("127.0.0.1:14369".parse().unwrap())
        );
        assert_eq!(
            resolved.provenance_of("node.epmd"),
            Some(&ConfigRung::Env("DREAMVM_EPMD_PORT"))
        );
        let tls = resolved.effective.node_tls.as_ref().unwrap();
        assert_eq!(tls.cert, Path::new("/etc/tls/cert.pem"));
        assert_eq!(tls.key, Path::new("/etc/tls/key.pem"));
        assert_eq!(tls.ca, Path::new("/etc/tls/ca.pem"));
    }

    #[test]
    fn absent_companion_modules_differ_from_an_empty_list() {
        let resolve = |rust: &str| {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(
                dir.path().join("dreamvm.toml"),
                format!("[project]\nname = \"app\"\n\n[rust]\n{rust}"),
            )
            .unwrap();
            load_and_resolve_unified(
                dir.path(),
                ManifestSearch::StartDirOnly,
                SubcommandKind::Run,
                &UnifiedCliOverrides::default(),
                &UnifiedEnvOverrides::default(),
            )
            .unwrap()
            .resolved
        };
        let modules = |rust: &str| resolve(rust).effective.rust_companion_modules;
        assert_eq!(modules(""), None);
        assert_eq!(modules("companion_modules = []\n"), Some(Vec::new()));
        assert_eq!(
            modules("companion_modules = [\"a\"]\n"),
            Some(vec!["a".to_owned()])
        );
        // A profile can turn off what the base derives or lists.
        assert_eq!(
            modules("companion_modules = [\"a\"]\n[profiles.dev.rust]\ncompanion_modules = []\n"),
            Some(Vec::new())
        );
        let shown = |rust: &str| {
            resolve(rust)
                .entries
                .into_iter()
                .find(|entry| entry.key == "rust.companion_modules")
                .unwrap()
                .display
        };
        assert_eq!(shown(""), "auto");
        assert_eq!(shown("companion_modules = []\n"), "[]");
    }

    #[test]
    fn from_lookup_interpolates_vars_solely_through_caller_closure() {
        let vars: BTreeMap<&str, &str> = BTreeMap::from([
            ("DREAMVM_NODE", "edge@${POD_IP}"),
            ("POD_IP", "10.42.0.9"),
            ("DREAMVM_COOKIE", "ck-${CLUSTER_ENV}-${UNSET_VAR}"),
            ("CLUSTER_ENV", "staging"),
        ]);
        let env = UnifiedEnvOverrides::from_lookup(|k| vars.get(k).map(OsString::from)).unwrap();
        assert_eq!(
            env.node_name,
            Some(("edge@10.42.0.9".to_owned(), "DREAMVM_NODE"))
        );
        assert_eq!(
            env.cookie,
            Some((Some("ck-staging-${UNSET_VAR}".to_owned()), "DREAMVM_COOKIE"))
        );
    }

    #[test]
    fn active_target_honors_runtime_file_and_allowed_local_file_build_targets() {
        let base = UnifiedDreamToml::parse(
            r#"
            [build]
            target = "x86_64-unknown-linux-gnu"
            [targets.linux-musl.rust]
            build_tool = "zigbuild"
            "#,
        )
        .unwrap();
        let local = UnifiedDreamToml::parse(
            r#"
            [build]
            target = "x86_64-unknown-linux-musl"
            "#,
        )
        .unwrap();

        // In `dev` / `run` (`allow_local == true`), `local_file` `build.target` selects `active_target`:
        let dev_resolved = resolve_unified(&UnifiedResolveInputs {
            subcommand: SubcommandKind::Dev,
            base_file: Some(base.clone()),
            local_file: Some(local.clone()),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(dev_resolved.active_target, "x86_64-unknown-linux-musl");
        assert_eq!(
            dev_resolved.provenance_of("build.target"),
            Some(&ConfigRung::LocalFile)
        );
        assert_eq!(
            dev_resolved.effective.rust_build_tool,
            RustBuildTool::Zigbuild
        );

        // In `build` (`allow_local == false`), `local_file` is ignored so `base_file` wins:
        let build_resolved = resolve_unified(&UnifiedResolveInputs {
            subcommand: SubcommandKind::Build,
            base_file: Some(base.clone()),
            local_file: Some(local.clone()),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(build_resolved.active_target, "x86_64-unknown-linux-gnu");
        assert_eq!(
            build_resolved.provenance_of("build.target"),
            Some(&ConfigRung::BaseFile)
        );
        assert_eq!(
            build_resolved.effective.rust_build_tool,
            RustBuildTool::Cargo
        );

        // External `runtime_file` outranks both `local_file` and `base_file`:
        let rt = UnifiedDreamToml::parse(
            r#"
            [profiles.dev.build]
            target = "aarch64-apple-ios"

            [targets."aarch64-apple-ios".rust]
            build_tool = "zigbuild"
            "#,
        )
        .unwrap();
        let rt_resolved = resolve_unified(&UnifiedResolveInputs {
            subcommand: SubcommandKind::Dev,
            runtime_file: Some((PathBuf::from("/etc/dream/rt.toml"), rt)),
            local_file: Some(local.clone()),
            base_file: Some(base.clone()),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(rt_resolved.active_target, "aarch64-apple-ios");
        assert_eq!(
            rt_resolved.provenance_of("build.target"),
            Some(&ConfigRung::RuntimeFile(PathBuf::from(
                "/etc/dream/rt.toml"
            )))
        );
        // The selected target's overlay in the same file applies with it:
        assert_eq!(
            rt_resolved.effective.rust_build_tool,
            RustBuildTool::Zigbuild
        );
        assert_eq!(
            rt_resolved.provenance_of("rust.build_tool"),
            Some(&ConfigRung::RuntimeFile(PathBuf::from(
                "/etc/dream/rt.toml"
            )))
        );

        // `DREAMVM_TARGET` outranks every file; `--target` outranks the env:
        let env = UnifiedEnvOverrides::from_lookup(|k| {
            (k == "DREAMVM_TARGET").then(|| OsString::from("arm-unknown-linux-musleabihf"))
        })
        .unwrap();
        let env_resolved = resolve_unified(&UnifiedResolveInputs {
            subcommand: SubcommandKind::Dev,
            env,
            local_file: Some(local.clone()),
            base_file: Some(base.clone()),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(env_resolved.active_target, "arm-unknown-linux-musleabihf");
        assert_eq!(
            env_resolved.provenance_of("build.target"),
            Some(&ConfigRung::Env("DREAMVM_TARGET"))
        );
        let cli_resolved = resolve_unified(&UnifiedResolveInputs {
            subcommand: SubcommandKind::Dev,
            cli: UnifiedCliOverrides {
                target: Some("aarch64-apple-ios".to_owned()),
                ..Default::default()
            },
            env: UnifiedEnvOverrides::from_lookup(|k| {
                (k == "DREAMVM_TARGET").then(|| OsString::from("arm-unknown-linux-musleabihf"))
            })
            .unwrap(),
            local_file: Some(local),
            base_file: Some(base),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(cli_resolved.active_target, "aarch64-apple-ios");
        assert_eq!(
            cli_resolved.provenance_of("build.target"),
            Some(&ConfigRung::Cli)
        );
        assert_eq!(
            cli_resolved.provenance_of("build.target").unwrap().label(),
            "cli"
        );
    }

    #[test]
    fn slice_reductions_parses_integers_and_cooperative_and_rejects_zero_or_unknown() {
        let base_num = UnifiedDreamToml::parse(
            r#"
            [vm]
            slice_reductions = 1000
            "#,
        )
        .unwrap();
        let res_num = resolve_unified(&UnifiedResolveInputs {
            base_file: Some(base_num),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            res_num.effective.slice_reductions,
            SlicePolicyConfig::Preemptive(std::num::NonZeroU32::new(1000).unwrap())
        );

        let base_coop = UnifiedDreamToml::parse(
            r#"
            [vm]
            slice_reductions = "cooperative"
            "#,
        )
        .unwrap();
        let res_coop = resolve_unified(&UnifiedResolveInputs {
            base_file: Some(base_coop.clone()),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            res_coop.effective.slice_reductions,
            SlicePolicyConfig::Cooperative
        );

        // Env overrides file:
        let env = UnifiedEnvOverrides::from_lookup(|k| {
            (k == "DREAMVM_SLICE_REDUCTIONS").then(|| OsString::from("2500"))
        })
        .unwrap();
        let res_env = resolve_unified(&UnifiedResolveInputs {
            env,
            base_file: Some(base_coop.clone()),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            res_env.effective.slice_reductions,
            SlicePolicyConfig::Preemptive(std::num::NonZeroU32::new(2500).unwrap())
        );
        assert_eq!(
            res_env.provenance_of("vm.slice_reductions"),
            Some(&ConfigRung::Env("DREAMVM_SLICE_REDUCTIONS"))
        );

        // CLI overrides env:
        let res_cli = resolve_unified(&UnifiedResolveInputs {
            cli: UnifiedCliOverrides {
                slice_reductions: Some(SlicePolicyConfig::Cooperative),
                ..Default::default()
            },
            env: UnifiedEnvOverrides::from_lookup(|k| {
                (k == "DREAMVM_SLICE_REDUCTIONS").then(|| OsString::from("2500"))
            })
            .unwrap(),
            base_file: Some(base_coop),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            res_cli.effective.slice_reductions,
            SlicePolicyConfig::Cooperative
        );
        assert_eq!(
            res_cli.provenance_of("vm.slice_reductions"),
            Some(&ConfigRung::Cli)
        );

        // Reject 0 and unknown strings, naming the rejected setting:
        for value in ["0", "\"fast\""] {
            let error = UnifiedDreamToml::parse(&format!("[vm]\nslice_reductions = {value}\n"))
                .unwrap_err()
                .to_string();
            assert!(
                error
                    .contains("at `slice_reductions`: expected an integer >= 1 or \"cooperative\""),
                "{error}"
            );
        }
        let env_err = UnifiedEnvOverrides::from_lookup(|k| {
            (k == "DREAMVM_SLICE_REDUCTIONS").then(|| OsString::from("0"))
        })
        .unwrap_err();
        assert!(
            matches!(
                env_err,
                UnifiedConfigError::InvalidSetting { ref field, .. }
                    if field == "DREAMVM_SLICE_REDUCTIONS"
            ),
            "{env_err:?}"
        );
    }

    /// The crash dump path is an OS path: non-UTF-8 bytes are kept, not rejected.
    #[cfg(unix)]
    #[test]
    fn crash_dump_path_keeps_non_utf8_bytes() {
        use std::os::unix::ffi::OsStrExt as _;
        let raw = std::ffi::OsStr::from_bytes(b"/var/dumps/node-\xff.dump");
        let env = UnifiedEnvOverrides::from_lookup(|k| {
            (k == "ERL_CRASH_DUMP").then(|| raw.to_os_string())
        })
        .unwrap();
        assert_eq!(
            env.crashdump_path,
            Some((PathBuf::from(raw), "ERL_CRASH_DUMP"))
        );
    }

    fn resolve_profile(toml: &str, profile: &str) -> ResolvedDreamConfig {
        resolve_unified(&UnifiedResolveInputs {
            cli: UnifiedCliOverrides {
                profile: Some(profile.to_owned()),
                ..Default::default()
            },
            base_file: Some(UnifiedDreamToml::parse(toml).unwrap()),
            ..Default::default()
        })
        .unwrap()
    }

    fn producer_kinds(resolved: &ResolvedDreamConfig) -> Vec<BeamProjectKind> {
        resolved
            .effective
            .beam_projects
            .iter()
            .map(|spec| spec.kind)
            .collect()
    }

    #[test]
    fn the_highest_layer_naming_beam_or_beam_projects_supplies_every_producer() {
        let base = r#"
            [project]
            beam_projects = [{ kind = "mix" }, { kind = "gleam" }]

            [profiles.single.project]
            beam = { kind = "rebar3" }

            [profiles.none.project]
            beam_projects = []

            [profiles.inherit.vm]
            async_threads = 2
        "#;
        let single = resolve_profile(base, "single");
        assert_eq!(producer_kinds(&single), [BeamProjectKind::Rebar3]);
        assert_eq!(
            single.provenance_of("project.beam_projects"),
            Some(&ConfigRung::Profile("single".to_owned()))
        );
        assert!(producer_kinds(&resolve_profile(base, "none")).is_empty());
        assert_eq!(
            producer_kinds(&resolve_profile(base, "inherit")),
            [BeamProjectKind::Mix, BeamProjectKind::Gleam]
        );

        let single_base = r#"
            [project]
            beam = { kind = "mix" }
            applications = [{ name = "extra", path = "vendor/extra" }]

            [profiles.multi.project]
            beam_projects = [{ kind = "gleam" }]
        "#;
        let multi = resolve_profile(single_base, "multi");
        assert_eq!(producer_kinds(&multi), [BeamProjectKind::Gleam]);
        assert_eq!(multi.effective.applications.len(), 1);
        assert!(multi.format_table().contains("[gleam]"));
        let cleared = format!("{single_base}\n[profiles.none.project]\nbeam_projects = []\n");
        assert!(producer_kinds(&resolve_profile(&cleared, "none")).is_empty());

        // One table may use only one spelling, even with an empty list.
        for both in [
            "[project]\nbeam = { kind = \"mix\" }\nbeam_projects = []\n",
            "[profiles.p.project]\nbeam = { kind = \"mix\" }\nbeam_projects = [{ kind = \"gleam\" }]\n",
        ] {
            assert!(
                matches!(
                    UnifiedDreamToml::parse(both),
                    Err(UnifiedConfigError::InvalidSetting { .. })
                ),
                "{both}"
            );
        }
    }

    #[test]
    fn crashdump_timeout_must_be_whole_seconds() {
        let err = UnifiedDreamToml::parse("[observability.crashdump]\ntimeout = \"500ms\"\n")
            .unwrap_err();
        assert!(
            err.to_string().contains("observability.crashdump.timeout"),
            "{err}"
        );
        assert!(
            UnifiedDreamToml::parse(
                "[profiles.prod.observability.crashdump]\ntimeout = \"1500ms\"\n"
            )
            .is_err()
        );
        for ok in ["\"0s\"", "\"2m\"", "30"] {
            let doc = format!("[observability.crashdump]\ntimeout = {ok}\n");
            assert!(UnifiedDreamToml::parse(&doc).is_ok(), "{ok}");
        }
    }

    #[test]
    fn effective_table_keeps_each_setting_on_one_aligned_row() {
        let resolved = resolve_unified(&UnifiedResolveInputs {
            base_file: Some(
                UnifiedDreamToml::parse("[project]\nname = \"first\\nsecond\"\n").unwrap(),
            ),
            ..Default::default()
        })
        .unwrap();
        let table = resolved.format_table();
        assert_eq!(table.lines().count(), resolved.entries.len() + 2, "{table}");
        let row = table
            .lines()
            .find(|line| line.starts_with("project.name "))
            .unwrap();
        assert!(row.contains("first\\nsecond"), "{row}");

        // The value column is as wide as its widest value in terminal cells:
        // 39 two-byte letters pad to 39 columns, not the 40 cap.
        let name = "\u{e4}".repeat(39);
        let wide = resolve_unified(&UnifiedResolveInputs {
            base_file: Some(
                UnifiedDreamToml::parse(&format!("[project]\nname = \"{name}\"\n")).unwrap(),
            ),
            ..Default::default()
        })
        .unwrap()
        .format_table();
        let row = wide
            .lines()
            .find(|line| line.starts_with("project.name "))
            .unwrap();
        assert!(row.contains(&format!("{name}  base")), "{wide}");

        // Ten double-width characters fill 20 cells: every row's source column
        // starts at the same terminal cell.
        let cjk = "\u{754c}".repeat(10);
        let table = resolve_unified(&UnifiedResolveInputs {
            base_file: Some(
                UnifiedDreamToml::parse(&format!("[project]\nname = \"{cjk}\"\n")).unwrap(),
            ),
            ..Default::default()
        })
        .unwrap()
        .format_table();
        let source_cell = |key: &str| {
            let line = table.lines().find(|l| l.starts_with(key)).unwrap();
            let source = line.rsplit("  ").next().unwrap();
            line[..line.len() - source.len()].width()
        };
        assert_eq!(
            source_cell("project.name "),
            source_cell("project.runtime "),
            "{table}"
        );
    }

    #[test]
    fn effective_config_debug_redacts_the_cookie() {
        let resolved = resolve_unified(&UnifiedResolveInputs {
            base_file: Some(
                UnifiedDreamToml::parse("[node]\ncookie = \"sekrit-cookie\"\n").unwrap(),
            ),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(resolved.effective.cookie.as_deref(), Some("sekrit-cookie"));
        let debug = format!("{resolved:?}");
        assert!(!debug.contains("sekrit-cookie"), "{debug}");
        assert!(debug.contains("cookie: Some(\"<redacted>\")"), "{debug}");
    }

    #[test]
    fn unified_config_inputs_redact_cookies_in_debug_and_errors() {
        let secret = "top-secret-unified-cookie";
        let toml = UnifiedDreamToml::parse(&format!("[node]\ncookie = \"{secret}\"\n")).unwrap();
        let toml_dbg = format!("{toml:?}");
        assert!(!toml_dbg.contains(secret), "{toml_dbg}");
        assert!(
            toml_dbg.contains("cookie: Some(\"<redacted>\")"),
            "{toml_dbg}"
        );

        let cli = UnifiedCliOverrides {
            cookie: Some(secret.to_owned()),
            ..Default::default()
        };
        let cli_dbg = format!("{cli:?}");
        assert!(!cli_dbg.contains(secret), "{cli_dbg}");
        assert!(
            cli_dbg.contains("cookie: Some(\"<redacted>\")"),
            "{cli_dbg}"
        );

        let env = UnifiedEnvOverrides::from_lookup(|k| {
            (k == "DREAMVM_COOKIE").then(|| OsString::from(secret))
        })
        .unwrap();
        let env_dbg = format!("{env:?}");
        assert!(!env_dbg.contains(secret), "{env_dbg}");
        assert!(
            env_dbg.contains("cookie: Some((\"<redacted>\", \"DREAMVM_COOKIE\"))"),
            "{env_dbg}"
        );

        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            let mut bad_bytes = b"secret-non-utf8-cookie-".to_vec();
            bad_bytes.push(0xFF);
            for var in ["DREAMVM_COOKIE", "RELEASE_COOKIE", "ERL_COOKIE"] {
                let err = UnifiedEnvOverrides::from_lookup(|k| {
                    (k == var).then(|| OsString::from_vec(bad_bytes.clone()))
                })
                .expect_err("non-UTF-8 cookie env var must fail");
                let disp = format!("{err}");
                let dbg = format!("{err:?}");
                assert!(!disp.contains("secret-non-utf8-cookie"), "{disp}");
                assert!(!dbg.contains("secret-non-utf8-cookie"), "{dbg}");
                assert!(disp.contains("<redacted>"), "{disp}");
            }
        }
    }

    #[test]
    fn env_diagnostics_preserve_the_parser_cause_and_numeric_syntax() {
        let socket_err = |var: &'static str, value: &str| {
            format!(
                "{}",
                UnifiedEnvOverrides::from_lookup(|k| (k == var).then(|| OsString::from(value)))
                    .expect_err("a hostname is not a numeric socket address")
            )
        };
        let epmd = socket_err("DREAMVM_EPMD_ADDRESS", "localhost:4369");
        assert!(
            epmd.contains("expected an IP:port socket address"),
            "{epmd}"
        );
        let health = socket_err("DREAMVM_HEALTH_BIND", "localhost:8080");
        assert!(
            health.contains("expected an IP:port socket address"),
            "{health}"
        );

        let memory_err = |value: &str| {
            format!(
                "{}",
                UnifiedEnvOverrides::from_lookup(|k| {
                    (k == "DREAMVM_MAX_MEMORY").then(|| OsString::from(value))
                })
                .expect_err("invalid byte size")
            )
        };
        let unknown_unit = memory_err("1XB");
        assert!(
            unknown_unit.contains("unknown byte unit `XB` in `1XB`"),
            "{unknown_unit}"
        );
        let overflow = memory_err("18446744073709551615GiB");
        assert!(overflow.contains("overflows u64"), "{overflow}");
        assert_ne!(
            unknown_unit, overflow,
            "the two failures must stay distinguishable"
        );
    }

    fn env_of(vars: &[(&str, &str)]) -> UnifiedEnvOverrides {
        UnifiedEnvOverrides::from_lookup(|key| {
            vars.iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| OsString::from(value))
        })
        .unwrap()
    }

    fn vm_config(inputs: &UnifiedResolveInputs, flags: &VmFlags) -> VmConfig {
        launch_config(inputs, &LaunchContext::default(), flags)
    }

    fn launch_config(
        inputs: &UnifiedResolveInputs,
        launch: &LaunchContext,
        flags: &VmFlags,
    ) -> VmConfig {
        resolve_launch(inputs, launch)
            .unwrap()
            .to_vm_config(Path::new("/proj"), flags, None)
    }

    /// Removes the winning source one rung at a time; the next must take over.
    #[test]
    fn the_cookie_ladder_has_one_winner_at_every_step() {
        let toml = |text: &str| Some(UnifiedDreamToml::parse(text).unwrap());
        let release_path = PathBuf::from("/rel/releases/COOKIE");
        let release = LaunchContext {
            release: Some(ReleaseConfigDefaults {
                cookie_path: release_path.clone(),
                ..Default::default()
            }),
            ..Default::default()
        };
        let mut inputs = UnifiedResolveInputs {
            cli: UnifiedCliOverrides {
                cookie: Some("cli".to_owned()),
                launch: LaunchOverrides {
                    cookie: Some("flag".to_owned()),
                    ..Default::default()
                },
                ..Default::default()
            },
            env: env_of(&[
                ("DREAMVM_COOKIE", "dream"),
                ("ERL_COOKIE", "erl"),
                ("RELEASE_COOKIE", "release"),
            ]),
            base_file: toml("[node]\ncookie = \"toml\"\ncookie_file = \"secret\"\n"),
            ..Default::default()
        };
        let winner = |inputs: &UnifiedResolveInputs| {
            let effective = resolve_launch(inputs, &release).unwrap().effective;
            (effective.cookie, effective.cookie_source)
        };
        let configured = |text: &str| (Some(text.to_owned()), CookieSource::Configured);

        assert_eq!(winner(&inputs), configured("cli"));
        inputs.cli.cookie = None;
        assert_eq!(
            winner(&inputs),
            (Some("flag".to_owned()), CookieSource::LaunchFlags)
        );
        inputs.cli.launch.cookie = None;
        assert_eq!(winner(&inputs), configured("dream"));
        inputs.env = env_of(&[
            ("DREAMVM_COOKIE", ""),
            ("ERL_COOKIE", "erl"),
            ("RELEASE_COOKIE", "release"),
        ]);
        assert_eq!(winner(&inputs), (None, CookieSource::Disabled));
        assert_eq!(
            vm_config(&inputs, &VmFlags::default()).cookie.as_deref(),
            Some("nocookie")
        );
        inputs.env = env_of(&[("ERL_COOKIE", "erl"), ("RELEASE_COOKIE", "release")]);
        assert_eq!(winner(&inputs), configured("erl"));
        // Only DREAMVM_COOKIE gives the empty string a meaning.
        inputs.env = env_of(&[("ERL_COOKIE", ""), ("RELEASE_COOKIE", "release")]);
        assert_eq!(winner(&inputs), configured("toml"));
        inputs.base_file = toml("[node]\ncookie_file = \"secret\"\n");
        assert_eq!(winner(&inputs), (None, CookieSource::CookieFile));
        inputs.base_file = None;
        assert_eq!(winner(&inputs), configured("release"));
        inputs.env = UnifiedEnvOverrides::default();
        assert_eq!(
            winner(&inputs),
            (None, CookieSource::ReleaseFile(release_path))
        );
        let effective = resolve_unified(&inputs).unwrap().effective;
        assert_eq!(
            (effective.cookie, effective.cookie_source),
            (None, CookieSource::HomeFile)
        );
    }

    /// Every way an error can print, including the causes it exposes.
    fn rendered(error: &dyn std::error::Error) -> String {
        let mut text = String::new();
        let mut next = Some(error);
        while let Some(error) = next {
            text.push_str(&format!("{error}\n{error:?}\n{error:#?}\n"));
            next = error.source();
        }
        text
    }

    #[test]
    fn toml_errors_locate_the_problem_without_repeating_file_content() {
        let secret = "hunter2-s3cr3t";
        for (text, line, kind) in [
            (
                format!("[node]\ncookie = \"{secret}\n"),
                2,
                TomlErrorClass::Syntax,
            ),
            (
                format!("[node]\ncookie = {secret}\n"),
                2,
                TomlErrorClass::Syntax,
            ),
            // The parser gives up on a later line than the secret's, or on a
            // line that names no known setting.
            (
                format!("[node]\ncookie = \"\"\"\n{secret}\n\n"),
                0,
                TomlErrorClass::Syntax,
            ),
            (
                format!("[node]\ncookie = \"ok\"\n{secret} {secret}\n"),
                3,
                TomlErrorClass::Syntax,
            ),
            (
                format!("[node]\n\"{secret}\" = 1\n"),
                2,
                TomlErrorClass::UnknownField,
            ),
            (
                format!("[vm]\nslice_reductions = \"{secret}\"\n"),
                2,
                TomlErrorClass::InvalidValue,
            ),
            (
                format!("[node]\nport_range = \"{secret}\"\n"),
                2,
                TomlErrorClass::TypeMismatch { expected: "" },
            ),
            (
                format!("[node]\n\"{secret}\" = 1\n\"{secret}\" = 2\n"),
                3,
                TomlErrorClass::DuplicateKey,
            ),
        ] {
            let error = UnifiedDreamToml::parse(&text).expect_err(&text);
            let shown = rendered(&error);
            assert!(!shown.contains("hunter2"), "{text}\n{shown}");
            let UnifiedConfigError::Toml(error) = error else {
                panic!("{text}: {error:?}");
            };
            assert_eq!(
                std::mem::discriminant(&error.kind),
                std::mem::discriminant(&kind),
                "{text}\n{error}"
            );
            if line != 0 {
                assert_eq!(error.line, line, "{text}");
            }
        }

        let error = UnifiedDreamToml::parse("[logging]\nlevel = 3\n").unwrap_err();
        assert_eq!(
            error.to_string(),
            "invalid dreamvm.toml: line 2, column 9: wrong value type at `level`: \
             expected a string"
        );
    }

    #[test]
    fn unknown_toml_field_names_only_its_table_and_valid_keys() {
        for (src, table, suggestion) in [
            ("[rust]\nmainfest = 'secret-value'", "[rust]", "manifest"),
            (
                "[profiles.'secret-profile'.rust]\nmainfest = 'secret-value'",
                "[profiles.<name>.rust]",
                "manifest",
            ),
            (
                "[project]\nbeam = { kind = 'mix', profiel = 'secret-value' }",
                "[project.beam]",
                "profile",
            ),
            (
                "[[project.beam_projects]]\nkind = 'mix'\nprofiel = 'secret-value'",
                "[project.beam_projects]",
                "profile",
            ),
            (
                "[toolchain]\notp_roto = 'secret-value'",
                "[toolchain]",
                "otp_root",
            ),
        ] {
            let error = UnifiedDreamToml::parse(src).unwrap_err();
            let shown = rendered(&error);
            assert!(!shown.contains("secret-"), "{shown}");
            assert!(
                error
                    .to_string()
                    .contains(&format!("in {table}. Valid keys:")),
                "{shown}"
            );
            assert!(
                error
                    .to_string()
                    .contains(&format!("did you mean `{suggestion}`?")),
                "{shown}"
            );
        }

        let error = UnifiedDreamToml::parse("[toolchain]\notp_roto = 'secret-value'").unwrap_err();
        let shown = rendered(&error);
        assert!(
            error
                .to_string()
                .contains("Valid keys: otp_root, elixir_root"),
            "{shown}"
        );
        assert!(!shown.contains("secret-"), "{shown}");

        let error = UnifiedDreamToml::parse("[logging]\ncookie = 'secret-value'").unwrap_err();
        let shown = rendered(&error);
        assert!(
            error.to_string().contains(
                "Valid keys: level, format, ring_capacity, file, rotate_bytes, rotate_files"
            ),
            "{shown}"
        );
        assert!(!shown.contains("cookie"), "{shown}");
    }

    #[test]
    fn sensitive_settings_are_redacted_before_a_diagnostic_is_built() {
        for field in [
            "DREAMVM_COOKIE",
            "node.cookie_file",
            "API_TOKEN",
            "db_password",
            "CLIENT_SECRET",
        ] {
            assert!(is_sensitive_field(field), "{field}");
            let error = UnifiedConfigError::invalid_setting(field, "hunter2", "something else");
            assert!(!rendered(&error).contains("hunter2"), "{field}");
        }
        for field in ["vm.schedulers", "DREAMVM_NODE", "logging.level"] {
            assert!(!is_sensitive_field(field), "{field}");
        }
    }

    /// `boot_cache` accepts a launch only while nobody configured a limit, so a
    /// built-in default must not look like a configured value.
    #[test]
    fn built_in_limits_stay_unset_in_the_vm_configuration() {
        let config = vm_config(&UnifiedResolveInputs::default(), &VmFlags::default());
        assert_eq!(config, VmConfig::default());

        let limits = UnifiedDreamToml::parse(
            "[limits]\nmax_processes = 5000\nmax_ets_tables = 600\n[vm]\nschedulers = 3\n",
        )
        .unwrap();
        let inputs = UnifiedResolveInputs {
            base_file: Some(limits),
            ..Default::default()
        };
        let scheduler = vm_config(&inputs, &VmFlags::default()).scheduler;
        assert_eq!(scheduler.max_processes, Some(5000));
        assert_eq!(scheduler.max_ets_tables, Some(600));
        assert_eq!(scheduler.scheduler_count, Some(3));
        assert_eq!(scheduler.max_ports, None);

        // `erl` flags outrank the file.
        let flags = VmFlags {
            max_processes: Some(9000),
            max_tables: Some(700),
            scheduler_ops: vec![SchedulerCountOp {
                total: Some(5),
                online: Some(2),
            }],
            kernel_poll: Some(true),
            ..Default::default()
        };
        let scheduler = vm_config(&inputs, &flags).scheduler;
        assert_eq!(scheduler.max_processes, Some(9000));
        assert_eq!(scheduler.max_ets_tables, Some(700));
        assert_eq!(scheduler.max_ets_tables_quota, Some(600));
        assert_eq!(scheduler.scheduler_ops, flags.scheduler_ops);
        assert_eq!(scheduler.scheduler_count, Some(5));
        assert_eq!(scheduler.scheduler_online_count, Some(2));
        assert_eq!(scheduler.kernel_poll, Some(true));
    }

    #[test]
    fn node_names_and_their_domain_resolve_from_each_source() {
        let resolve = |cli: UnifiedCliOverrides, vars: &[(&str, &str)]| {
            let effective = resolve_unified(&UnifiedResolveInputs {
                cli,
                env: env_of(vars),
                ..Default::default()
            })
            .unwrap()
            .effective;
            (effective.node_name, effective.node_name_mode)
        };
        let named = |name: &str, mode| (Some(name.to_owned()), mode);
        let none = UnifiedCliOverrides::default;
        let release = |distribution| {
            [
                ("RELEASE_NODE", "a@h"),
                ("RELEASE_DISTRIBUTION", distribution),
            ]
        };

        assert_eq!(
            resolve(none(), &release("name")),
            named("a@h", NodeNameMode::Long)
        );
        assert_eq!(
            resolve(none(), &release("sname")),
            named("a@h", NodeNameMode::Short)
        );
        assert_eq!(resolve(none(), &release("none")).0, None);
        assert!(
            UnifiedEnvOverrides::from_lookup(|key| {
                (key == "RELEASE_DISTRIBUTION").then(|| OsString::from("longnames"))
            })
            .is_err()
        );

        // A dotted host implies long names unless the source says otherwise.
        for (name, mode) in [
            ("a@h.example", NodeNameMode::Long),
            ("a@h", NodeNameMode::Short),
            ("a", NodeNameMode::Short),
        ] {
            assert_eq!(
                resolve(none(), &[("DREAMVM_NODE", name)]),
                named(name, mode)
            );
        }

        // Naming the node on the command line asks for distribution.
        let option = UnifiedCliOverrides {
            node_name: Some("cli@h".to_owned()),
            node_name_mode: Some(NodeNameMode::Short),
            ..none()
        };
        assert_eq!(
            resolve(option, &release("none")),
            named("cli@h", NodeNameMode::Short)
        );
        let flag = UnifiedCliOverrides {
            launch: LaunchOverrides {
                node: Some(("flag@h".to_owned(), NodeNameMode::Long)),
                ..Default::default()
            },
            ..none()
        };
        assert_eq!(
            resolve(flag, &release("none")),
            named("flag@h", NodeNameMode::Long)
        );
    }

    /// A release exports these to every program it runs; OTP's `erl` ignores them.
    #[test]
    fn an_erl_tool_outside_a_release_ignores_the_release_identity() {
        let inputs = UnifiedResolveInputs {
            env: env_of(&[("RELEASE_NODE", "a@h"), ("RELEASE_COOKIE", "c")]),
            ..Default::default()
        };
        let erl = LaunchContext {
            erl_tool: true,
            release: None,
        };
        let effective = resolve_launch(&inputs, &erl).unwrap().effective;
        assert_eq!((effective.node_name, effective.cookie), (None, None));
        let effective = resolve_unified(&inputs).unwrap().effective;
        assert_eq!(effective.node_name.as_deref(), Some("a@h"));
        assert_eq!(effective.cookie.as_deref(), Some("c"));
    }

    #[test]
    fn an_erl_tool_takes_apps_and_log_level_only_from_an_explicit_config() {
        let file = || {
            UnifiedDreamToml::parse(
                "[project]\nstart_apps = [\"orders\"]\n[logging]\nlevel = \"debug\"\n",
            )
            .unwrap()
        };
        let launch = LaunchContext {
            erl_tool: true,
            release: None,
        };
        let found = launch_config(
            &UnifiedResolveInputs {
                base_file: Some(file()),
                ..Default::default()
            },
            &launch,
            &VmFlags::default(),
        );
        assert!(found.boot.start_apps.is_empty());
        assert_eq!(found.logging.level, "notice");
        let named = launch_config(
            &UnifiedResolveInputs {
                runtime_file: Some((PathBuf::from("/etc/app.toml"), file())),
                ..Default::default()
            },
            &launch,
            &VmFlags::default(),
        );
        assert_eq!(named.boot.start_apps, ["orders"]);
        assert_eq!(named.logging.level, "debug");
    }

    #[test]
    fn epmd_environment_sets_the_address_and_port_independently() {
        let epmd = |vars: &[(&str, &str)]| {
            resolve_unified(&UnifiedResolveInputs {
                env: env_of(vars),
                ..Default::default()
            })
            .unwrap()
            .effective
            .epmd
            .map(|addr| addr.to_string())
        };
        assert_eq!(epmd(&[]), None);
        assert_eq!(
            epmd(&[("ERL_EPMD_PORT", "5000")]).as_deref(),
            Some("127.0.0.1:5000")
        );
        assert_eq!(
            epmd(&[("ERL_EPMD_ADDRESS", "::1"), ("ERL_EPMD_PORT", "5000")]).as_deref(),
            Some("[::1]:5000")
        );
        assert_eq!(
            epmd(&[("ERL_EPMD_ADDRESS", "10.0.0.1,10.0.0.2")]).as_deref(),
            Some("10.0.0.1:4369")
        );
        for (name, value) in [
            ("ERL_EPMD_PORT", "0"),
            ("ERL_EPMD_PORT", "70000"),
            ("ERL_EPMD_ADDRESS", "localhost"),
        ] {
            assert!(
                UnifiedEnvOverrides::from_lookup(|key| (key == name).then(|| value.into()))
                    .is_err(),
                "{name}={value}"
            );
        }
    }

    #[test]
    fn heart_and_release_metadata_reach_the_vm_configuration() {
        let config = launch_config(
            &UnifiedResolveInputs {
                env: env_of(&[("HEART_COMMAND", "restart-me"), ("RELEASE_VSN", "2.0")]),
                ..Default::default()
            },
            &LaunchContext {
                release: Some(ReleaseConfigDefaults {
                    release: ReleaseConfig {
                        vsn: Some("1.0".into()),
                        root: Some("/rel".into()),
                        ..Default::default()
                    },
                    ..Default::default()
                }),
                ..Default::default()
            },
            &VmFlags::default(),
        );
        assert_eq!(config.heart_command.as_deref(), Some("restart-me".as_ref()));
        // The environment wins per variable.
        assert_eq!(config.release.vsn.as_deref(), Some("2.0".as_ref()));
        assert_eq!(config.release.root.as_deref(), Some("/rel".as_ref()));
    }

    #[test]
    fn mix_starter_names_the_discovered_native_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("mix.exs"), "def project, do: [app: :store]").unwrap();
        let cargo = Path::new("native/my_nif/Cargo.toml");
        std::fs::create_dir_all(root.join(cargo).parent().unwrap()).unwrap();
        std::fs::write(root.join(cargo), "[package]\nname = \"my_nif\"\n").unwrap();

        let starter = generate_starter_dream_toml(root);
        let config = UnifiedDreamToml::parse(&starter).expect(&starter);
        assert_eq!(config.project.name.as_deref(), Some("store"));
        assert_eq!(config.rust.manifest.as_deref(), Some(cargo));
    }

    #[test]
    fn starter_toml_quotes_any_project_name() {
        for name in [
            "caf\u{e9}-\u{1f980}",
            "quote\"back\\slash",
            "e\u{301}\tline\u{1b}",
        ] {
            let mut layout = detect_project_layout(Path::new("/nonexistent"));
            layout.name = name.to_owned();
            let starter = render_starter_dream_toml(&layout);
            let parsed = UnifiedDreamToml::parse(&starter).expect(&starter);
            assert_eq!(parsed.project.name.as_deref(), Some(name));
        }
    }

    #[cfg(unix)]
    #[test]
    fn unforced_init_never_writes_through_an_existing_dreamvm_toml_entry() {
        // A dangling symlink is not `exists()`, but it is a directory entry an
        // unforced init must not replace or write through.
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = dir.path().join("elsewhere.toml");
        std::os::unix::fs::symlink(&elsewhere, dir.path().join("dreamvm.toml")).unwrap();
        assert!(matches!(
            init_dreamvm_toml_in_dir(dir.path(), false),
            Err(UnifiedConfigError::AlreadyExists(_))
        ));
        assert!(!elsewhere.exists());
    }
}
