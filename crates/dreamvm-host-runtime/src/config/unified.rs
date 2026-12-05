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

#[cfg(test)]
use super::vm_config::{
    BootConfig, ClusterConfig, DistConfig, HealthConfig, LoggingConfig, NativeConfig,
    SchedulerConfig, SecurityConfig, VmConfig, VmFlags,
};
use super::vm_config::{
    BootMode, CookieMode, CrashdumpConfig, CrashdumpFormat, DistTlsParams, DistTlsVerify, EpmdMode,
    LogRotation, NodeNameMode, SlicePolicyConfig, substitute_env_vars,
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
const DEFAULT_ASYNC_THREADS: usize = 4;
const DEFAULT_SHUTDOWN_TIMEOUT_MS: u64 = 10_000;
const DEFAULT_NET_TICKTIME_MS: u64 = 60_000;
const DEFAULT_LOG_RING_CAPACITY: usize = 1_024;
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

    /// Whole milliseconds.
    #[must_use]
    pub const fn as_millis(self) -> u64 {
        self.0.as_millis() as u64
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
    /// Path to `Cargo.toml` (auto-discovered at `./Cargo.toml` or `./native/Cargo.toml` when unset).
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
    /// Pure-Rust `#[bif]` module names for which `.beam` discovery stubs are synthesized.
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

/// Typed errors produced while parsing, loading, initializing, or validating unified `dreamvm.toml`.
#[derive(Debug, thiserror::Error)]
pub enum UnifiedConfigError {
    /// Underlying TOML syntax or `deny_unknown_fields` schema error.
    #[error("invalid dreamvm.toml: {0}")]
    Toml(#[from] toml::de::Error),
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

impl UnifiedDreamToml {
    /// Parse and validate a unified `dreamvm.toml` text document.
    ///
    /// # Errors
    ///
    /// Returns [`UnifiedConfigError`] if TOML syntax is invalid, an unknown key is present, or a
    /// setting value violates schema invariants.
    pub fn parse(src: &str) -> Result<Self, UnifiedConfigError> {
        let doc: Self = toml::from_str(src)?;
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
        return Err(UnifiedConfigError::InvalidSetting {
            field: format!("{prefix}.project"),
            value: String::new(),
            expected: "a non-empty directory path",
        });
    }
    if let Some(tool) = &spec.tool
        && tool.as_os_str().is_empty()
    {
        return Err(UnifiedConfigError::InvalidSetting {
            field: format!("{prefix}.tool"),
            value: String::new(),
            expected: "a non-empty producer tool executable",
        });
    }
    if let Some(profile) = &spec.profile
        && !valid_app_or_profile_ident(profile)
    {
        return Err(UnifiedConfigError::InvalidSetting {
            field: format!("{prefix}.profile"),
            value: profile.clone(),
            expected: "a simple profile name such as `default` or `prod`",
        });
    }
    if spec.timeout_seconds == Some(0) {
        return Err(UnifiedConfigError::InvalidSetting {
            field: format!("{prefix}.timeout_seconds"),
            value: "0".to_owned(),
            expected: "at least 1 second",
        });
    }
    Ok(())
}

fn validate_overlay(ov: &ConfigOverlay) -> Result<(), UnifiedConfigError> {
    if let Some(name) = &ov.project.name
        && name.trim().is_empty()
    {
        return Err(UnifiedConfigError::InvalidSetting {
            field: "project.name".to_owned(),
            value: name.clone(),
            expected: "a non-empty project name",
        });
    }
    if let Some(entry) = &ov.project.entry
        && entry.trim().is_empty()
    {
        return Err(UnifiedConfigError::InvalidSetting {
            field: "project.entry".to_owned(),
            value: entry.clone(),
            expected: "a non-empty MFA or Mix task entrypoint",
        });
    }
    if let Some(bin) = &ov.rust.bin
        && bin.trim().is_empty()
    {
        return Err(UnifiedConfigError::InvalidSetting {
            field: "rust.bin".to_owned(),
            value: bin.clone(),
            expected: "a non-empty Cargo binary target name",
        });
    }
    if let Some(output) = &ov.build.output
        && output.as_os_str().is_empty()
    {
        return Err(UnifiedConfigError::InvalidSetting {
            field: "build.output".to_owned(),
            value: String::new(),
            expected: "a non-empty output path",
        });
    }
    if let Some(otp_root) = &ov.toolchain.otp_root
        && otp_root.as_os_str().is_empty()
    {
        return Err(UnifiedConfigError::InvalidSetting {
            field: "toolchain.otp_root".to_owned(),
            value: String::new(),
            expected: "a non-empty OTP root directory path",
        });
    }
    if let Some(elixir_root) = &ov.toolchain.elixir_root
        && elixir_root.as_os_str().is_empty()
    {
        return Err(UnifiedConfigError::InvalidSetting {
            field: "toolchain.elixir_root".to_owned(),
            value: String::new(),
            expected: "a non-empty Elixir root directory path",
        });
    }
    if let Some(scenarios) = &ov.test.sim {
        for scenario in scenarios {
            if scenario.module.trim().is_empty() {
                return Err(UnifiedConfigError::InvalidSetting {
                    field: "test.sim.module".to_owned(),
                    value: scenario.module.clone(),
                    expected: "a non-empty BEAM module name",
                });
            }
            if let Some(func) = &scenario.function
                && func.trim().is_empty()
            {
                return Err(UnifiedConfigError::InvalidSetting {
                    field: "test.sim.function".to_owned(),
                    value: func.clone(),
                    expected: "a non-empty function name",
                });
            }
            if scenario.seeds == Some(0) {
                return Err(UnifiedConfigError::InvalidSetting {
                    field: "test.sim.seeds".to_owned(),
                    value: "0".to_owned(),
                    expected: "at least 1 seed",
                });
            }
            if scenario.nodes == Some(0) {
                return Err(UnifiedConfigError::InvalidSetting {
                    field: "test.sim.nodes".to_owned(),
                    value: "0".to_owned(),
                    expected: "at least 1 node",
                });
            }
            if let Some(scheds) = scenario.schedulers
                && !(1..=MAX_SCHEDULER_THREADS).contains(&scheds)
            {
                return Err(UnifiedConfigError::InvalidSetting {
                    field: "test.sim.schedulers".to_owned(),
                    value: scheds.to_string(),
                    expected: "1..=1024",
                });
            }
            if scenario.max_turns == Some(0) {
                return Err(UnifiedConfigError::InvalidSetting {
                    field: "test.sim.max_turns".to_owned(),
                    value: "0".to_owned(),
                    expected: "at least 1 turn",
                });
            }
        }
    }
    // One spelling per table, even `beam_projects = []`: the pair would be
    // ambiguous when layers resolve them as one setting.
    if ov.project.beam.is_some() && ov.project.beam_projects.is_some() {
        return Err(UnifiedConfigError::InvalidSetting {
            field: "project.beam_projects".to_owned(),
            value: "both `beam` and `beam_projects`".to_owned(),
            expected: "either `project.beam` or `[[project.beam_projects]]`, not both",
        });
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
                return Err(UnifiedConfigError::InvalidSetting {
                    field: "project.applications.name".to_owned(),
                    value: app.name.clone(),
                    expected: "a valid OTP application name",
                });
            }
            if let Some(vsn) = &app.version
                && !valid_app_or_profile_ident(vsn)
            {
                return Err(UnifiedConfigError::InvalidSetting {
                    field: "project.applications.version".to_owned(),
                    value: vsn.clone(),
                    expected: "a valid literal application version",
                });
            }
            if app.path.as_os_str().is_empty() {
                return Err(UnifiedConfigError::InvalidSetting {
                    field: "project.applications.path".to_owned(),
                    value: String::new(),
                    expected: "a non-empty directory path",
                });
            }
            if !seen.insert(app.name.as_str()) {
                return Err(UnifiedConfigError::InvalidSetting {
                    field: "project.applications.name".to_owned(),
                    value: app.name.clone(),
                    expected: "unique application names (declared more than once)",
                });
            }
        }
    }
    if let Some(profile) = &ov.rust.cargo_profile
        && profile.trim().is_empty()
    {
        return Err(UnifiedConfigError::InvalidSetting {
            field: "rust.cargo_profile".to_owned(),
            value: profile.clone(),
            expected: "a non-empty Cargo profile name",
        });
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
            return Err(UnifiedConfigError::InvalidSetting {
                field: field.to_owned(),
                value: n.to_string(),
                expected: "1..=1024",
            });
        }
    }
    if let Some(n) = ov.limits.max_processes
        && !(MIN_PROCESS_LIMIT..=MAX_PROCESS_LIMIT).contains(&n)
    {
        return Err(UnifiedConfigError::InvalidSetting {
            field: "limits.max_processes".to_owned(),
            value: n.to_string(),
            expected: "1024..=134217727",
        });
    }
    if let Some(n) = ov.limits.max_atoms
        && !(MIN_ATOM_LIMIT..=MAX_ATOM_LIMIT).contains(&n)
    {
        return Err(UnifiedConfigError::InvalidSetting {
            field: "limits.max_atoms".to_owned(),
            value: n.to_string(),
            expected: "8192..=2147483647",
        });
    }
    if let Some(n) = ov.limits.max_ets_tables
        && !(1..=MAX_ETS_LIMIT).contains(&n)
    {
        return Err(UnifiedConfigError::InvalidSetting {
            field: "limits.max_ets_tables".to_owned(),
            value: n.to_string(),
            expected: "1..=2147483647",
        });
    }
    if let Some(n) = ov.limits.max_ports
        && !(MIN_PORT_LIMIT..=MAX_PORT_LIMIT).contains(&n)
    {
        return Err(UnifiedConfigError::InvalidSetting {
            field: "limits.max_ports".to_owned(),
            value: n.to_string(),
            expected: "1024..=134217727",
        });
    }
    if let Some(cm) = &ov.node.cookie_mode
        && parse_cookie_mode(cm).is_none()
    {
        return Err(UnifiedConfigError::InvalidSetting {
            field: "node.cookie_mode".to_owned(),
            value: cm.clone(),
            expected: "\"auto-mint\", \"warn-if-missing\", or \"fail-if-missing\"",
        });
    }
    if let Some(epmd) = &ov.node.epmd
        && epmd.parse::<SocketAddr>().is_err()
    {
        return Err(UnifiedConfigError::InvalidSetting {
            field: "node.epmd".to_owned(),
            value: epmd.clone(),
            expected: "an IP:port socket address such as \"127.0.0.1:4369\" or \"[::1]:4369\"",
        });
    }
    if let Some([lo, hi]) = ov.node.port_range
        && (lo == 0 || lo > hi)
    {
        return Err(UnifiedConfigError::InvalidSetting {
            field: "node.port_range".to_owned(),
            value: format!("[{lo}, {hi}]"),
            expected: "[min, max] with 1 <= min <= max",
        });
    }
    if let Some(tls) = &ov.node.tls
        && let Some(verify) = &tls.verify
        && parse_dist_tls_verify(verify).is_none()
    {
        return Err(UnifiedConfigError::InvalidSetting {
            field: "node.tls.verify".to_owned(),
            value: verify.clone(),
            expected: "\"mutual\" or \"server\"",
        });
    }
    if let Some(level) = &ov.logging.level
        && !VALID_LOG_LEVELS.contains(&level.as_str())
    {
        return Err(UnifiedConfigError::InvalidSetting {
            field: "logging.level".to_owned(),
            value: level.clone(),
            expected: "an OTP log level (emergency..debug, all, or none)",
        });
    }
    if let Some(fmt_str) = &ov.logging.format
        && !matches!(fmt_str.as_str(), "text" | "json")
    {
        return Err(UnifiedConfigError::InvalidSetting {
            field: "logging.format".to_owned(),
            value: fmt_str.clone(),
            expected: "\"text\" or \"json\"",
        });
    }
    if let Some(cap) = ov.logging.ring_capacity
        && !(1..=MAX_LOG_RING_CAPACITY).contains(&cap)
    {
        return Err(UnifiedConfigError::InvalidSetting {
            field: "logging.ring_capacity".to_owned(),
            value: cap.to_string(),
            expected: "1..=1048576",
        });
    }
    if let Some(bind) = &ov.observability.health_bind
        && bind.parse::<SocketAddr>().is_err()
    {
        return Err(UnifiedConfigError::InvalidSetting {
            field: "observability.health_bind".to_owned(),
            value: bind.clone(),
            expected: "an IP:port socket address such as \"127.0.0.1:8080\" or \"[::1]:8080\"",
        });
    }
    if let Some(cd) = &ov.observability.crashdump
        && let Some(fmt_str) = &cd.format
        && CrashdumpFormat::parse(fmt_str).is_none()
    {
        return Err(UnifiedConfigError::InvalidSetting {
            field: "observability.crashdump.format".to_owned(),
            value: fmt_str.clone(),
            expected: "\"both\", \"cbor\", or \"text\"",
        });
    }
    // The dump budget is whole seconds, like `ERL_CRASH_DUMP_SECONDS`, and 0
    // turns dumps off, so a subsecond remainder would truncate silently.
    if let Some(cd) = &ov.observability.crashdump
        && let Some(timeout) = cd.timeout
        && !timeout.as_millis().is_multiple_of(1_000)
    {
        return Err(UnifiedConfigError::InvalidSetting {
            field: "observability.crashdump.timeout".to_owned(),
            value: timeout.to_string(),
            expected: "a whole number of seconds such as \"30s\" (\"0s\" disables crashdumps)",
        });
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
    /// Rung 8: Built-in VM default.
    Default,
}

impl ConfigRung {
    /// Canonical provenance tag printed by `dreamvm config effective`.
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Cli => "cli".to_owned(),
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
    /// `-mode interactive|embedded|minimal`.
    pub boot_mode: Option<BootMode>,
    /// `--slice-reductions <N|cooperative>`.
    pub slice_reductions: Option<SlicePolicyConfig>,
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
            boot_mode,
            slice_reductions,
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
            .field("boot_mode", boot_mode)
            .field("slice_reductions", slice_reductions)
            .finish()
    }
}

/// Rung 2: Recognized `DREAMVM_*`, `ERL_*`, and `RELEASE_*` environment variables with source var names.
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
    /// `DREAMVM_NODE` / `RELEASE_NODE` (or disabled by `RELEASE_DISTRIBUTION=none`).
    pub node_name: Option<(Option<String>, &'static str)>,
    /// `DREAMVM_COOKIE` / `RELEASE_COOKIE`.
    pub cookie: Option<(String, &'static str)>,
    /// `DREAMVM_COOKIE_MODE`.
    pub cookie_mode: Option<(CookieMode, &'static str)>,
    /// `DREAMVM_EPMD_MODE`.
    pub epmd_mode: Option<(UnifiedEpmdMode, &'static str)>,
    /// `DREAMVM_EPMD_ADDRESS`.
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
            cookie,
            cookie_mode,
            epmd_mode,
            epmd,
            erl_dist_port,
            log_level,
            log_format,
            log_file,
            health_bind,
            crashdump_path,
            crashdump_timeout,
            slice_reductions,
            tls_cert,
            tls_key,
            tls_ca,
            otp_root,
            elixir_root,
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
            .field(
                "cookie",
                &cookie.as_ref().map(|(_, src)| ("<redacted>", *src)),
            )
            .field("cookie_mode", cookie_mode)
            .field("epmd_mode", epmd_mode)
            .field("epmd", epmd)
            .field("erl_dist_port", erl_dist_port)
            .field("log_level", log_level)
            .field("log_format", log_format)
            .field("log_file", log_file)
            .field("health_bind", health_bind)
            .field("crashdump_path", crashdump_path)
            .field("crashdump_timeout", crashdump_timeout)
            .field("slice_reductions", slice_reductions)
            .field("tls_cert", tls_cert)
            .field("tls_key", tls_key)
            .field("tls_ca", tls_ca)
            .field("otp_root", otp_root)
            .field("elixir_root", elixir_root)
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
        let text =
            |var: &'static str| -> Result<Option<String>, UnifiedConfigError> {
                match get(var) {
                    None => Ok(None),
                    Some(v) if v.is_empty() => Ok(None),
                    Some(v) => v.into_string().map(Some).map_err(|bad| {
                        UnifiedConfigError::InvalidSetting {
                            field: var.to_owned(),
                            value: bad.to_string_lossy().into_owned(),
                            expected: "valid UTF-8 text",
                        }
                    }),
                }
            };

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
                    .ok_or_else(|| UnifiedConfigError::InvalidSetting {
                        field: var.to_owned(),
                        value: raw,
                        expected,
                    })?;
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

        let release_dist = text("RELEASE_DISTRIBUTION")?;
        let node_name = if release_dist.as_deref() == Some("none") {
            Some((None, "RELEASE_DISTRIBUTION"))
        } else if let Some(n) = text("DREAMVM_NODE")? {
            Some((Some(subst_from_lookup(&n)), "DREAMVM_NODE"))
        } else {
            text("RELEASE_NODE")?.map(|n| (Some(subst_from_lookup(&n)), "RELEASE_NODE"))
        };

        let cookie_text =
            |var: &'static str, allow_empty: bool| -> Result<Option<String>, UnifiedConfigError> {
                match get(var) {
                    None => Ok(None),
                    Some(v) if !allow_empty && v.is_empty() => Ok(None),
                    Some(v) => {
                        v.into_string()
                            .map(Some)
                            .map_err(|_| UnifiedConfigError::InvalidSetting {
                                field: var.to_owned(),
                                value: "<redacted>".to_owned(),
                                expected: "valid UTF-8 text",
                            })
                    }
                }
            };
        let cookie = if let Some(raw) = cookie_text("DREAMVM_COOKIE", true)? {
            Some((subst_from_lookup(&raw), "DREAMVM_COOKIE"))
        } else if let Some(c) = cookie_text("RELEASE_COOKIE", false)? {
            Some((subst_from_lookup(&c), "RELEASE_COOKIE"))
        } else {
            cookie_text("ERL_COOKIE", false)?.map(|c| (subst_from_lookup(&c), "ERL_COOKIE"))
        };

        let cookie_mode = if let Some(raw) = text("DREAMVM_COOKIE_MODE")? {
            let mode = parse_cookie_mode(&raw).ok_or(UnifiedConfigError::InvalidSetting {
                field: "DREAMVM_COOKIE_MODE".to_owned(),
                value: raw,
                expected: "auto-mint, warn-if-missing, or fail-if-missing",
            })?;
            Some((mode, "DREAMVM_COOKIE_MODE"))
        } else {
            None
        };

        let epmd_mode = if let Some(raw) = text("DREAMVM_EPMD_MODE")? {
            let mode =
                UnifiedEpmdMode::parse_mode(&raw).ok_or(UnifiedConfigError::InvalidSetting {
                    field: "DREAMVM_EPMD_MODE".to_owned(),
                    value: raw,
                    expected: "auto, embedded, external, private, or none",
                })?;
            Some((mode, "DREAMVM_EPMD_MODE"))
        } else {
            None
        };

        let epmd = if let Some(raw) = text("DREAMVM_EPMD_ADDRESS")? {
            let addr =
                raw.parse::<SocketAddr>()
                    .map_err(|_| UnifiedConfigError::InvalidSetting {
                        field: "DREAMVM_EPMD_ADDRESS".to_owned(),
                        value: raw,
                        expected: "an IP:port socket address such as \"127.0.0.1:4369\" or \"[::1]:4369\"",
                    })?;
            Some((addr, "DREAMVM_EPMD_ADDRESS"))
        } else if let Some(raw_port) = text("DREAMVM_EPMD_PORT")? {
            let port = raw_port.parse::<u16>().ok().filter(|&p| p > 0).ok_or(
                UnifiedConfigError::InvalidSetting {
                    field: "DREAMVM_EPMD_PORT".to_owned(),
                    value: raw_port,
                    expected: "a TCP port in 1..=65535",
                },
            )?;
            let host = text("ERL_EPMD_ADDRESS")?;
            let ip: IpAddr =
                match host.as_deref() {
                    Some(raw_host) => raw_host.parse::<IpAddr>().map_err(|_| {
                        UnifiedConfigError::InvalidSetting {
                            field: "ERL_EPMD_ADDRESS".to_owned(),
                            value: raw_host.to_owned(),
                            expected: "an IPv4 or IPv6 address",
                        }
                    })?,
                    None => IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                };
            Some((SocketAddr::new(ip, port), "DREAMVM_EPMD_PORT"))
        } else {
            None
        };

        let erl_dist_port = if let Some(raw) = text("ERL_DIST_PORT")? {
            let p = raw.parse::<u16>().ok().filter(|&p| p > 0).ok_or(
                UnifiedConfigError::InvalidSetting {
                    field: "ERL_DIST_PORT".to_owned(),
                    value: raw,
                    expected: "a TCP port in 1..=65535",
                },
            )?;
            Some((p, "ERL_DIST_PORT"))
        } else {
            None
        };

        let log_level = if let Some(raw) = text("DREAMVM_LOG_LEVEL")? {
            if !VALID_LOG_LEVELS.contains(&raw.as_str()) {
                return Err(UnifiedConfigError::InvalidSetting {
                    field: "DREAMVM_LOG_LEVEL".to_owned(),
                    value: raw,
                    expected: "an OTP log level (emergency..debug, all, or none)",
                });
            }
            Some((raw, "DREAMVM_LOG_LEVEL"))
        } else {
            None
        };

        let log_format = if let Some(raw) = text("DREAMVM_LOG_FORMAT")? {
            if !matches!(raw.as_str(), "text" | "json") {
                return Err(UnifiedConfigError::InvalidSetting {
                    field: "DREAMVM_LOG_FORMAT".to_owned(),
                    value: raw,
                    expected: "\"text\" or \"json\"",
                });
            }
            Some((raw, "DREAMVM_LOG_FORMAT"))
        } else {
            None
        };

        let log_file = path_var("DREAMVM_LOG_FILE");

        let health_bind = if let Some(raw) = text("DREAMVM_HEALTH_BIND")? {
            let addr =
                raw.parse::<SocketAddr>()
                    .map_err(|_| UnifiedConfigError::InvalidSetting {
                        field: "DREAMVM_HEALTH_BIND".to_owned(),
                        value: raw,
                        expected: "an IP:port socket address such as \"127.0.0.1:8080\" or \"[::1]:8080\"",
                    })?;
            Some((addr, "DREAMVM_HEALTH_BIND"))
        } else {
            None
        };

        // Filesystem paths are OS strings, so non-UTF-8 paths are preserved verbatim.
        let crashdump_path = path_var("ERL_CRASH_DUMP");
        let crashdump_timeout = if let Some(raw) = text("ERL_CRASH_DUMP_SECONDS")? {
            let secs: u64 = raw
                .parse()
                .map_err(|_| UnifiedConfigError::InvalidSetting {
                    field: "ERL_CRASH_DUMP_SECONDS".to_owned(),
                    value: raw,
                    expected: "a non-negative integer number of seconds",
                })?;
            Some((
                DurationSpec::from_millis(secs.saturating_mul(1_000)),
                "ERL_CRASH_DUMP_SECONDS",
            ))
        } else {
            None
        };
        let slice_reductions = if let Some(raw) = text("DREAMVM_SLICE_REDUCTIONS")? {
            let policy =
                SlicePolicyConfig::parse(&raw).map_err(|_| UnifiedConfigError::InvalidSetting {
                    field: "DREAMVM_SLICE_REDUCTIONS".to_owned(),
                    value: raw,
                    expected: "an integer >= 1 or \"cooperative\"",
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
            cookie,
            cookie_mode,
            epmd_mode,
            epmd,
            erl_dist_port,
            log_level,
            log_format,
            log_file,
            health_bind,
            crashdump_path,
            crashdump_timeout,
            slice_reductions,
            tls_cert,
            tls_key,
            tls_ca,
            otp_root,
            elixir_root,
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
    /// Synthesized `.beam` companion module stubs.
    pub rust_companion_modules: Vec<String>,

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
    /// Distribution cookie.
    pub cookie: Option<String>,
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

    /// Bridge [`EffectiveDreamConfig`] into [`VmConfig`] so unit tests can inspect
    /// layered projections directly.
    #[cfg(test)]
    #[must_use]
    pub fn to_vm_config(&self, vm_flags: &VmFlags) -> VmConfig {
        let e = &self.effective;
        let cwd_base = Path::new(".");
        let sched_count = vm_flags
            .schedulers
            .or_else(|| e.schedulers.and_then(|n| i32::try_from(n).ok()));
        let dirty_cpu = vm_flags
            .dirty_cpu_schedulers
            .or_else(|| e.dirty_cpu_schedulers.and_then(|n| i32::try_from(n).ok()));
        let max_procs = vm_flags.max_processes.unwrap_or(e.max_processes as u64);
        let max_ets = vm_flags
            .max_tables
            .unwrap_or_else(|| u32::try_from(e.max_ets_tables).unwrap_or(u32::MAX));
        let dirty_io = vm_flags
            .dirty_io_schedulers
            .unwrap_or(e.dirty_io_schedulers);
        let mut crashdump = e.crashdump.clone();
        crashdump.path = crashdump
            .path
            .as_deref()
            .map(|p| self.anchor_path("observability.crashdump.path", p, cwd_base));
        let node_tls = e.node_tls.as_ref().map(|tls| DistTlsParams {
            cert: self.anchor_path("node.tls.cert", &tls.cert, cwd_base),
            key: self.anchor_path("node.tls.key", &tls.key, cwd_base),
            ca: self.anchor_path("node.tls.ca", &tls.ca, cwd_base),
            verify: tls.verify,
        });

        VmConfig {
            node: e.node_name.clone(),
            node_name_mode: e.node_name_mode,
            cookie: e.cookie.clone(),
            code_paths: e
                .code_paths
                .iter()
                .map(|p| self.anchor_path("project.code_paths", p, cwd_base))
                .collect(),
            logging: LoggingConfig {
                level: e.log_level.clone(),
                ring_capacity: e.log_ring_capacity,
                format: e.log_format.clone(),
                file: e
                    .log_file
                    .as_deref()
                    .map(|p| self.anchor_path("logging.file", p, cwd_base)),
                rotation: e.log_rotation,
            },
            crashdump,
            scheduler: SchedulerConfig {
                schedulers: e.schedulers,
                max_processes: Some(max_procs),
                max_atoms: Some(vm_flags.atom_table_size.unwrap_or(e.max_atoms as u64)),
                max_ets_tables: Some(max_ets),
                max_ets_tables_quota: self
                    .provenance_of("limits.max_ets_tables")
                    .is_some_and(|r| !matches!(r, ConfigRung::Default))
                    .then(|| u32::try_from(e.max_ets_tables).unwrap_or(u32::MAX)),
                max_ports: Some(
                    vm_flags
                        .max_ports
                        .map(|n| {
                            n.clamp(1024, (1 << 27) - 1)
                                .next_power_of_two()
                                .min(1 << 27)
                        })
                        .unwrap_or(e.max_ports as u64),
                ),
                max_memory: e.max_memory.map(|b| b.as_bytes()),
                async_threads: Some(
                    vm_flags
                        .async_threads
                        .unwrap_or_else(|| u32::try_from(e.async_threads).unwrap_or(1024)),
                ),
                scheduler_count: sched_count,
                scheduler_online_count: vm_flags.schedulers_online,
                scheduler_percentages: vm_flags.scheduler_percentages,
                dirty_cpu_schedulers: dirty_cpu,
                dirty_cpu_schedulers_online: vm_flags.dirty_cpu_schedulers_online,
                dirty_cpu_percentages: vm_flags.dirty_cpu_percentages,
                kernel_poll: vm_flags.kernel_poll,
                scheduler_bind_type: vm_flags.scheduler_bind_type.clone(),
                slice_reductions: e.slice_reductions,
            },
            dist: DistConfig {
                port_range: e.port_range,
                tls: node_tls,
                epmd: e.epmd,
                epmd_mode: e.epmd_mode.to_legacy_epmd_mode(),
                erl_dist_port: e.erl_dist_port,
                epmd_module: None,
            },
            cluster: ClusterConfig {
                seed_nodes: e.seed_nodes.clone(),
            },
            boot: BootConfig {
                start_apps: e.start_apps.clone(),
                boot_mode: e.boot_mode,
            },
            heart_command: None,
            health: HealthConfig {
                enabled: e.health_bind.is_some(),
                bind: e.health_bind,
            },
            security: SecurityConfig {
                cookie_mode: e.cookie_mode,
            },
            release: Default::default(),
            native: NativeConfig::default(),
            dirty_io_schedulers: dirty_io,
            toolchain_otp_root: e
                .toolchain_otp_root
                .as_deref()
                .map(|p| self.anchor_path("toolchain.otp_root", p, cwd_base)),
            toolchain_elixir_root: e
                .toolchain_elixir_root
                .as_deref()
                .map(|p| self.anchor_path("toolchain.elixir_root", p, cwd_base)),
        }
    }
}

// ---------------------------------------------------------------------------
// Deterministic 8-Rung Resolver
// ---------------------------------------------------------------------------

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
        |o| o.project.start_apps.clone(),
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
        |o| o.rust.companion_modules.clone(),
        Vec::new(),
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
    let boot_mode = cli.boot_mode.unwrap_or_default();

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
    let (node_name, r_node_name) = if let Some(n) = &cli.node_name {
        (Some(substitute_env_vars(n)), ConfigRung::Cli)
    } else if let Some((opt_n, var)) = &env.node_name {
        (opt_n.clone(), ConfigRung::Env(var))
    } else {
        pick_layered(
            None,
            None,
            &layers,
            |o| o.node.name.as_deref().map(|n| Some(substitute_env_vars(n))),
            None,
        )
    };

    let node_name_mode = cli.node_name_mode.unwrap_or_else(|| {
        if let Some(n) = &node_name
            && let Some((_, host)) = n.split_once('@')
            && host.contains('.')
        {
            return NodeNameMode::Long;
        }
        NodeNameMode::Short
    });

    let (cookie, r_cookie) = pick_layered(
        cli.cookie.as_deref().map(|c| Some(substitute_env_vars(c))),
        env.cookie.as_ref().map(|(c, v)| (Some(c.clone()), *v)),
        &layers,
        |o| {
            o.node
                .cookie
                .as_deref()
                .map(|c| Some(substitute_env_vars(c)))
        },
        None,
    );
    let (cookie_file, r_cookie_file) = pick_layered(
        None,
        None,
        &layers,
        |o| o.node.cookie_file.clone().map(Some),
        None,
    );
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
        |o| o.logging.level.clone(),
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
        None,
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
        list_entry(
            "rust.companion_modules",
            rust_companion_modules,
            r_companions,
        ),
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
        opt_str_entry(
            "node.cookie",
            cookie.map(|_| "<redacted>".to_owned()),
            r_cookie,
        ),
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
/// working directory cannot be read.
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
        if manifest_path.is_file() {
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
    if !local_path.is_file() {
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
    UnifiedDreamToml::parse(raw).map_err(|source| UnifiedConfigError::InvalidFile {
        path: path.to_path_buf(),
        source: Box::new(source),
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
                path.is_file().then(|| ProjectRoot {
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

    let resolved = resolve_unified(&UnifiedResolveInputs {
        subcommand,
        cli: cli.clone(),
        env: env.clone(),
        runtime_file,
        local_file,
        base_file,
        host_target: None,
    })?;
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
    /// Discovered `native/Cargo.toml` companion crate directory in a BEAM-first project.
    pub has_native_cargo: bool,
    /// Discovered root `Cargo.toml` in a Rust-first project.
    pub has_root_cargo: bool,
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

/// Auto-detect Mix (`mix.exs`), Gleam (`gleam.toml`), rebar3 (`rebar.config`), and Cargo
/// (`./Cargo.toml`, `./native/Cargo.toml`) manifests in `project_root`.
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
    let native_cargo = project_root.join("native").join("Cargo.toml");

    let has_native_cargo = native_cargo.is_file();
    let has_root_cargo = root_cargo.is_file();

    if mix_path.is_file() {
        let name = std::fs::read_to_string(&mix_path)
            .ok()
            .and_then(|s| extract_mix_app_name(&s))
            .unwrap_or(fallback_name);
        return DetectedProjectLayout {
            name,
            runtime: ProjectRuntime::Elixir,
            beam_kind: Some(BeamProjectKind::Mix),
            has_native_cargo,
            has_root_cargo,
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
            has_native_cargo,
            has_root_cargo,
        };
    }

    if rebar_path.is_file() {
        return DetectedProjectLayout {
            name: fallback_name,
            runtime: ProjectRuntime::Otp,
            beam_kind: Some(BeamProjectKind::Rebar3),
            has_native_cargo,
            has_root_cargo,
        };
    }

    let name = if has_root_cargo {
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
        has_native_cargo,
        has_root_cargo,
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
    let _ = writeln!(out, "name = {:?}", layout.name);
    let _ = writeln!(out, "runtime = {:?}", layout.runtime.as_str());
    if let Some(beam_kind) = layout.beam_kind {
        let _ = writeln!(out, "beam = {{ kind = {:?} }}", beam_kind.as_str());
        let _ = writeln!(out, "start_apps = [{:?}]", layout.name);
    }

    let _ = writeln!(out, "\n[rust]");
    let _ = writeln!(
        out,
        "# Auto-discovers ./Cargo.toml (Rust-first) or ./native/Cargo.toml and ./native/service/Cargo.toml (BEAM-first) via `cargo metadata`."
    );
    if layout.has_native_cargo {
        let _ = writeln!(out, "manifest = \"native/Cargo.toml\"");
    } else {
        let _ = writeln!(out, "# manifest = \"Cargo.toml\"");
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
    let target_path = project_root.join("dreamvm.toml");
    if target_path.exists() && !force {
        return Err(UnifiedConfigError::AlreadyExists(target_path));
    }
    let starter = generate_starter_dream_toml(project_root);
    UnifiedDreamToml::parse(&starter)?;
    let gitignore_path = project_root.join(".gitignore");
    let existing = if gitignore_path.exists() {
        std::fs::read_to_string(&gitignore_path).map_err(|source| UnifiedConfigError::Io {
            path: gitignore_path.clone(),
            source,
        })?
    } else {
        String::new()
    };
    let mut updated = existing;
    let mut changed = false;
    for (canonical, alt) in [
        ("/dreamvm.local.toml", "dreamvm.local.toml"),
        ("/.dreamvm/", ".dreamvm/"),
        ("/build/", "build/"),
    ] {
        let already_ignored = updated
            .lines()
            .any(|line| matches!(line.trim(), trimmed if trimmed == canonical || trimmed == alt));
        if !already_ignored {
            if !updated.is_empty() && !updated.ends_with('\n') {
                updated.push('\n');
            }
            updated.push_str(canonical);
            updated.push('\n');
            changed = true;
        }
    }
    if changed {
        std::fs::write(&gitignore_path, updated).map_err(|source| UnifiedConfigError::Io {
            path: gitignore_path,
            source,
        })?;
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

        let vm_cfg = resolved.to_vm_config(&VmFlags::default());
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
            host_target: None,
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
        // Explicit empty DREAMVM_COOKIE="" beats RELEASE_COOKIE.
        assert_eq!(resolved.effective.cookie.as_deref(), Some(""));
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
            Some((Some("edge@10.42.0.9".to_owned()), "DREAMVM_NODE"))
        );
        assert_eq!(
            env.cookie,
            Some(("ck-staging-${UNSET_VAR}".to_owned(), "DREAMVM_COOKIE"))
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
        let zero = UnifiedDreamToml::parse("[vm]\nslice_reductions = 0\n").unwrap_err();
        assert!(zero.to_string().contains("slice_reductions"), "{zero}");
        assert!(zero.to_string().contains("cannot be 0"), "{zero}");
        let unknown = UnifiedDreamToml::parse("[vm]\nslice_reductions = \"fast\"\n").unwrap_err();
        assert!(
            unknown
                .to_string()
                .contains("invalid slice_reductions value"),
            "{unknown}"
        );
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
