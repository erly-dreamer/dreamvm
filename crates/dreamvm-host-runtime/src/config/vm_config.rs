#![forbid(unsafe_code)]
//! The resolved configuration a VM boots with.
//!
//! `dreamvm.toml` is DREAM's single-file front door for the VM's own knobs
//! (node name, cookie, code paths, logging, scheduler/dist settings). OTP's
//! launcher has no equivalent single file; it spreads related knobs across
//! `vm.args`, `sys.config`, and `-args_file`. `dreamvm.toml` configures the VM;
//! `sys.config` configures the applications running on the VM.
//!
//! [`resolve_unified`](super::resolve_unified) applies precedence, and
//! [`ResolvedDreamConfig::to_vm_config`](super::ResolvedDreamConfig::to_vm_config)
//! turns its result into a [`VmConfig`].

use std::ffi::OsString;
use std::fmt;
use std::net::SocketAddr;
use std::num::NonZeroU32;
use std::path::PathBuf;

use serde::Deserialize;
use serde::de::{self, Deserializer, Visitor};

/// Default preemption slice reduction budget per scheduler turn (`4000`).
pub const DEFAULT_SLICE_REDUCTIONS: u32 = 4_000;

/// Preemption slice policy resolved from `[vm] slice_reductions`, `DREAMVM_SLICE_REDUCTIONS`,
/// or `--slice-reductions`.
///
/// Accepts either a positive integer (`>= 1`, e.g. `4000`) or `"cooperative"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlicePolicyConfig {
    /// Preempt after `N` reductions per scheduler turn (default `4000`).
    Preemptive(NonZeroU32),
    /// Run cooperatively until yield or completion without reduction preemption.
    Cooperative,
}

impl Default for SlicePolicyConfig {
    fn default() -> Self {
        Self::Preemptive(NonZeroU32::new(DEFAULT_SLICE_REDUCTIONS).expect("4000 is non-zero"))
    }
}

impl SlicePolicyConfig {
    /// Parse `"cooperative"` or an integer `>= 1` fitting in `u32`.
    ///
    /// # Errors
    ///
    /// Returns a human-readable error if `raw` is `"0"`, negative, overflows `u32`,
    /// or is not `"cooperative"`.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed == "cooperative" {
            return Ok(Self::Cooperative);
        }
        let n: u32 = trimmed.parse().map_err(|_| {
            format!("invalid slice_reductions value `{raw}`: expected an integer >= 1 or \"cooperative\"")
        })?;
        let nz = NonZeroU32::new(n).ok_or_else(|| {
            "invalid slice_reductions value `0`: expected an integer >= 1 or \"cooperative\""
                .to_owned()
        })?;
        Ok(Self::Preemptive(nz))
    }

    /// Return the configured turn budget (`u32::MAX` for cooperative scheduling).
    #[must_use]
    pub const fn turn_budget_or_max(self) -> u32 {
        match self {
            Self::Preemptive(n) => n.get(),
            Self::Cooperative => u32::MAX,
        }
    }
}

impl fmt::Display for SlicePolicyConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Preemptive(n) => write!(f, "{}", n.get()),
            Self::Cooperative => f.write_str("cooperative"),
        }
    }
}

impl<'de> Deserialize<'de> for SlicePolicyConfig {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct SliceVisitor;
        impl Visitor<'_> for SliceVisitor {
            type Value = SlicePolicyConfig;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an integer >= 1 or \"cooperative\"")
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                let n = u32::try_from(v).map_err(|_| {
                    E::custom(format!(
                        "slice_reductions `{v}` exceeds u32::MAX ({})",
                        u32::MAX
                    ))
                })?;
                let nz = NonZeroU32::new(n).ok_or_else(|| {
                    E::custom(
                        "slice_reductions cannot be 0; expected an integer >= 1 or \"cooperative\"",
                    )
                })?;
                Ok(SlicePolicyConfig::Preemptive(nz))
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
                let n = u32::try_from(v).map_err(|_| {
                    E::custom(format!(
                        "invalid slice_reductions `{v}`: expected an integer >= 1 or \"cooperative\""
                    ))
                })?;
                let nz = NonZeroU32::new(n).ok_or_else(|| {
                    E::custom(
                        "slice_reductions cannot be 0; expected an integer >= 1 or \"cooperative\"",
                    )
                })?;
                Ok(SlicePolicyConfig::Preemptive(nz))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                SlicePolicyConfig::parse(v).map_err(E::custom)
            }
        }
        deserializer.deserialize_any(SliceVisitor)
    }
}

// ---------------------------------------------------------------------------
// CookieMode: how the daemon handles a missing ~/.erlang.cookie
// ---------------------------------------------------------------------------

/// How the daemon handles a missing `~/.erlang.cookie` when no cookie is
/// configured via `--cookie` / `DREAMVM_COOKIE` / `dreamvm.toml cookie`.
///
/// Controlled by `dreamvm.toml [node] cookie_mode` (file rung) and the
/// `DREAMVM_COOKIE_MODE` environment variable (env rung, beats the file).
///
/// | Mode              | Missing-cookie behaviour                           |
/// |-------------------|----------------------------------------------------|
/// | `auto_mint`       | Call `erly_cookie::ensure_default` to silently     |
/// |                   | mint (or reuse) `~/.erlang.cookie`. The historical |
/// |                   | default; zero operator friction.                   |
/// | `warn_if_missing` | Log WARN and use the empty authentication cookie.  |
/// |                   | Only peers with the same cookie can connect.       |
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
    /// Warn and continue with the empty authentication cookie.
    WarnIfMissing,
    /// Error and refuse to start.
    FailIfMissing,
}

impl CookieMode {
    /// Parse a `cookie_mode` string as it appears in `dreamvm.toml` or
    /// `DREAMVM_COOKIE_MODE`. Returns `None` for an unrecognised value.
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
/// Controlled by `dreamvm.toml [node] epmd_mode` (file rung) and the
/// `DREAMVM_EPMD_MODE` environment variable (env rung, beats the file).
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
/// knob: there is no EPMD in that path to embed or reach.
///
/// OTP's `erl` starts `epmd -daemon` on first node when no external EPMD is
/// running; the `auto` mode mirrors that behaviour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EpmdMode {
    /// Embed if the configured EPMD address is free, else use the external one.
    #[default]
    Auto,
    /// Always bind the in-process erly EPMD daemon.
    Embedded,
    /// Never embed; require an external EPMD daemon at the address.
    External,
    /// Always host a private in-process EPMD bound strictly to the configured address.
    Private,
    /// Disable EPMD registration (`-no_epmd`).
    None,
}

impl EpmdMode {
    /// Parse an `epmd_mode` string as it appears in `dreamvm.toml` or
    /// `DREAMVM_EPMD_MODE`. Returns `None` for an unrecognised value.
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

    /// Serialise back to the canonical TOML/env-var string.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Embedded => "embedded",
            Self::External => "external",
            Self::Private => "private",
            Self::None => "none",
        }
    }
}

/// Security-related configuration resolved from `dreamvm.toml [node] cookie_mode`
/// and the `DREAMVM_COOKIE_MODE` environment variable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SecurityConfig {
    /// How to handle a missing `~/.erlang.cookie`. Default: `AutoMint`.
    pub cookie_mode: CookieMode,
}

// ---------------------------------------------------------------------------
// Environment-variable substitution (#co-1)
// ---------------------------------------------------------------------------

/// Substitute `${VAR}` references in `s` against the process environment.
///
/// Each `${VAR}` in the string is replaced with the value of the environment
/// variable named `VAR`. Unknown or unset variables are left as the literal
/// `${VAR}`: the substitution never crashes and never replaces with an empty
/// string for a missing variable. Nested or malformed patterns (`$VAR`,
/// `${VAR` without a closing brace) are left verbatim.
///
/// This is applied to node-name configuration sources at the point of ingestion
/// so that the standard k8s downward-API pattern works out of the box:
///
/// ```toml
/// # dreamvm.toml
/// node = "myapp-${POD_IP}@myapp.example.com"
/// ```
///
/// ```sh
/// DREAMVM_NODE="myapp-${POD_IP}@myapp.example.com"  # also works
/// ```
///
/// OTP's `relx` / mix-release `RELEASE_NODE` uses a similar `${VAR}` expansion
/// convention (`relx` calls it "overlay variables"). The `{}` braces are
/// required; bare `$VAR` is NOT substituted (ambiguous in hostnames).
pub fn substitute_env_vars(s: &str) -> String {
    super::unified::substitute_env_vars_with(s, |var_name| std::env::var(var_name).ok())
}

/// Where the distribution cookie of a [`VmConfig`] comes from.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum CookieSource {
    /// Nothing configured one: OTP's `~/.erlang.cookie` search decides.
    #[default]
    HomeFile,
    /// `erl -setcookie` or `-nocookie`, which the guest reads for itself.
    LaunchFlags,
    /// `--cookie`, an environment variable, or `dreamvm.toml` `[node] cookie`.
    Configured,
    /// `DREAMVM_COOKIE=""`: no cookie, as `erl -nocookie`.
    Disabled,
    /// `dreamvm.toml` `[node] cookie_file`.
    CookieFile,
    /// `releases/COOKIE` of the release being launched, at this path.
    ReleaseFile(PathBuf),
}

/// Hostname qualification mode selected for a distributed node name.
///
/// OTP's `-sname` uses the local short hostname, while `-name` uses the full
/// hostname. When both flags are present, OTP selects `-sname` regardless of
/// source order. Configuration sources that name a node without selecting an
/// OTP flag form use [`NodeNameMode::Short`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NodeNameMode {
    /// Qualify a bare node name with the local short hostname.
    #[default]
    Short,
    /// Qualify a bare node name with the local full hostname.
    Long,
}

impl NodeNameMode {
    /// Whether this mode uses the local full hostname.
    pub const fn is_long(self) -> bool {
        matches!(self, Self::Long)
    }
}

/// The name domain a node name can actually run under, when the name alone
/// decides it.
///
/// OTP does not treat this as a free choice. `net_kernel:create_hostpart/2`
/// (`lib/kernel/src/net_kernel.erl`) matches the host part against the selected
/// domain, and under `shortnames` a host containing a `.` is rejected outright:
///
/// ```erlang
/// {[$@,_|_],shortnames} ->
///     case lists:member($., Host) of
///         true -> {error,short};
///         _ -> validate_hostname(Host)
///     end;
/// ```
///
/// which surfaces as `Can't set short node name!` and `{error, badarg}`. So a
/// name whose explicit host part is dotted has exactly one valid domain, and a
/// source that supplies such a name has decided the domain whether or not it
/// also named a flag.
///
/// The converse is NOT decisive and deliberately returns `None`: a dotless
/// explicit host (`foo@myhost`) is accepted under both domains, and a bare name
/// with no host at all is qualified from the local hostname under both. Only
/// the dotted case is forced.
///
/// `Host` is everything from the FIRST `@` onward, matching OTP's
/// `split_node/1` (`lists:splitwith(fun(C) -> C =/= $@ end, ...)`).
pub(super) fn name_domain_forced_by(node: &str) -> Option<NodeNameMode> {
    let host = node.split_once('@')?.1;
    host.contains('.').then_some(NodeNameMode::Long)
}

/// Whether a node name and an explicitly selected domain contradict each other,
/// the way `net_kernel:create_hostpart/2` refuses the pair.
///
/// `name_domain_forced_by` describes the domain a name can run under;
/// selecting the OTHER one is not a preference OTP tolerates. Its `shortnames`
/// clause answers `{error, short}` for a dotted host, `create_name/3` turns that
/// into `{error, badarg}` after logging
///
/// ```text
/// Can't set short node name!
/// Please check your configuration
/// ```
///
/// and the `net_kernel` child's start error takes `net_sup` down with
/// `{'EXIT', nodistribution}`. The VM was started `clean_halt => true`, so the
/// node does not come up at all: `erl -sname n@127.0.0.1` exits 1 having run no
/// user code.
///
/// Nothing here fires on a derived domain -- a source that named no OTP flag
/// form has its domain taken FROM the name by `name_domain_forced_by`, and a
/// derived domain agrees with its name by construction. Only an explicit
/// `-sname` / `--sname` / `RELEASE_DISTRIBUTION=sname` over a dotted host
/// reaches this, which is exactly the pair OTP refuses.
///
/// The converse pair is deliberately absent, because OTP accepts it: under
/// `longnames` a dotless explicit host takes the `{[$@,_|_], longnames}` clause
/// straight to `validate_hostname/1`, so `erl -name n@bare` boots a long node
/// called `n@bare`. Verified against the pinned OTP, not inferred.
pub fn node_name_contradicts_domain(node: &str, mode: NodeNameMode) -> bool {
    !mode.is_long() && name_domain_forced_by(node) == Some(NodeNameMode::Long)
}

/// Why `net_kernel:create_hostpart/2` refused to build a host part for a bare
/// node name.
///
/// The two variants are OTP's own `{error, short}` and `{error, long}`, which
/// `create_name/3` renders as `Can't set short node name!` / `Can't set long
/// node name!` before answering `{error, badarg}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BareNameHostError {
    /// `{error, short}`: no hostname at all.
    Short,
    /// `{error, long}`: no hostname, or no resolver domain to qualify it with.
    Long,
}

impl BareNameHostError {
    /// The word OTP splices into `Can't set ~s node name!`
    /// (`lists:concat(["Can't set ", Type, " node name!\n" ...])`).
    pub const fn otp_name_domain_word(self) -> &'static str {
        match self {
            Self::Short => "short",
            Self::Long => "long",
        }
    }
}

/// The host part OTP builds for a node name that carries no `@`, or the error
/// it refuses with.
///
/// This is the other half of `net_kernel:create_hostpart/2` from
/// [`node_name_contradicts_domain`]: that function covers the clauses for a
/// name with an explicit host, this one covers the clauses for a bare name.
/// They are one OTP function and belong in one place -- splitting them is how
/// the long arm went missing while the short arm was enforced.
///
/// ```erlang
/// {_,shortnames} ->
///     case inet_db:gethostname() of
///         H when is_list(H), length(H)>0 -> {ok,"@" ++ H};
///         _ -> {error,short}
///     end;
/// {_,longnames} ->
///     case {inet_db:gethostname(),inet_db:res_option(domain)} of
///         {H,D} when is_list(D), is_list(H), length(D)> 0, length(H)>0 ->
///             {ok,"@" ++ H ++ "." ++ D};
///         _ -> {error,long}
///     end
/// ```
///
/// Note what the long clause does NOT do: it never falls back to the bare
/// hostname. Both `inet_db:gethostname()` and `inet_db:res_option(domain)` must
/// be non-empty, and a box with no resolver domain gets no long node name at
/// all. On a host whose `/etc/resolv.conf` carries `search` but no `domain`,
/// `erl -name n` therefore exits 1 having run no user code.
///
/// `hostname` is the SHORT hostname (`inet_db:gethostname/0` reports the OS
/// hostname up to the first dot), so the long arm rebuilds the fully-qualified
/// name as `Host ++ "." ++ Domain` rather than reusing an FQDN verbatim. The
/// two agree whenever the domain came from the hostname itself, and the
/// resolver's `domain` wins when it disagrees -- which is OTP's precedence, not
/// a choice made here.
///
/// The returned host part omits the leading `@` that OTP's string carries;
/// callers join it to the name themselves.
///
/// # Errors
///
/// [`BareNameHostError::Short`] when short names were selected and there is no
/// hostname, and [`BareNameHostError::Long`] when long names were selected and
/// either the hostname or the resolver domain is empty. These are OTP's own
/// `{error, short}` and `{error, long}`, which `create_name/3` turns into
/// `{error, badarg}` after logging `Can't set <type> node name!`.
pub fn bare_name_host_part(
    hostname: &str,
    resolver_domain: &str,
    mode: NodeNameMode,
) -> Result<String, BareNameHostError> {
    if mode.is_long() {
        if hostname.is_empty() || resolver_domain.is_empty() {
            return Err(BareNameHostError::Long);
        }
        return Ok(format!("{hostname}.{resolver_domain}"));
    }
    if hostname.is_empty() {
        return Err(BareNameHostError::Short);
    }
    Ok(hostname.to_owned())
}

/// The fully-resolved VM configuration: every field concrete, defaults filled.
///
/// This is the post-precedence view the rest of the VM consumes. Use
/// [`ResolvedDreamConfig::to_vm_config`](super::ResolvedDreamConfig::to_vm_config)
/// to build it from the layered sources; [`VmConfig::default`]
/// gives the built-in defaults alone (each field's own `Default`, which for
/// the logging/crashdump knobs carries OTP's own defaults, not blank ones).
///
/// Its `Debug` output redacts the distribution cookie.
#[derive(Clone, PartialEq, Eq)]
pub struct VmConfig {
    /// The Erlang node name (`-name` / `-sname` in `vm.args`; `node` in
    /// `dreamvm.toml`). `None` means a non-distributed node (`nonode@nohost`).
    pub node: Option<String>,
    /// Whether a bare [`Self::node`] uses OTP's short-name or long-name host
    /// qualification.
    pub node_name_mode: NodeNameMode,
    /// The distribution cookie (`-setcookie`; `cookie` in `dreamvm.toml`).
    /// `None` means use the `~/.erlang.cookie` default at dist start. A
    /// disabled cookie is the atom `nocookie`, as under `erl -nocookie`.
    pub cookie: Option<String>,
    /// Which configuration source selected [`Self::cookie`].
    pub cookie_source: CookieSource,
    /// File-level code-path directories (`[project] code_paths`, `[beam]` outputs).
    /// These feed the same `CodeServer` path resolver the CLI fills from
    /// `-pa`, `-pz`, and `ERL_LIBS`. `dreamvm.toml` sits below those flags and
    /// above the `.boot` `{path,...}` entries in the code-path order.
    pub code_paths: Vec<PathBuf>,
    /// Logging configuration consumed by [`crate::logging::backend::configure`].
    pub logging: LoggingConfig,
    /// Crashdump configuration.
    pub crashdump: CrashdumpConfig,
    /// Scheduler knobs.
    pub scheduler: SchedulerConfig,
    /// Distribution knobs.
    pub dist: DistConfig,
    /// Cluster-formation knobs (the seed nodes the daemon dials on boot).
    pub cluster: ClusterConfig,
    /// Boot config: the auto-start application list and code-loading mode.
    pub boot: BootConfig,
    /// The `HEART_COMMAND` value, when present in the environment.
    pub heart_command: Option<OsString>,
    /// HTTP health probe configuration (`[observability] health_bind` +
    /// `DREAMVM_HEALTH_BIND` env var). When `enabled = true`, the daemon binds a minimal HTTP listener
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
    /// Release metadata supplied by the standard `RELEASE_*` environment
    /// variables.
    pub release: ReleaseConfig,
    /// Number of dirty I/O schedulers (`+SDio`, `system_info(dirty_io_schedulers)`).
    ///
    /// OTP defaults to 10 (`ERTS_DIRTY_IO_SCHEDULERS`). Range: 1..=1024.
    pub dirty_io_schedulers: usize,
    /// Optional `[toolchain] otp_root` resolved from `dreamvm.toml`.
    pub toolchain_otp_root: Option<PathBuf>,
    /// Optional `[toolchain] elixir_root` resolved from `dreamvm.toml`.
    pub toolchain_elixir_root: Option<PathBuf>,
}

impl fmt::Debug for VmConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            node,
            node_name_mode,
            cookie,
            cookie_source,
            code_paths,
            logging,
            crashdump,
            scheduler,
            dist,
            cluster,
            boot,
            heart_command,
            health,
            security,
            release,
            dirty_io_schedulers,
            toolchain_otp_root,
            toolchain_elixir_root,
        } = self;
        f.debug_struct("VmConfig")
            .field("node", node)
            .field("node_name_mode", node_name_mode)
            .field("cookie", &cookie.as_ref().map(|_| "<redacted>"))
            .field("cookie_source", cookie_source)
            .field("code_paths", code_paths)
            .field("logging", logging)
            .field("crashdump", crashdump)
            .field("scheduler", scheduler)
            .field("dist", dist)
            .field("cluster", cluster)
            .field("boot", boot)
            .field("heart_command", heart_command)
            .field("health", health)
            .field("security", security)
            .field("release", release)
            .field("dirty_io_schedulers", dirty_io_schedulers)
            .field("toolchain_otp_root", toolchain_otp_root)
            .field("toolchain_elixir_root", toolchain_elixir_root)
            .finish()
    }
}

impl Default for VmConfig {
    fn default() -> Self {
        Self {
            node: None,
            node_name_mode: NodeNameMode::default(),
            cookie: None,
            cookie_source: CookieSource::default(),
            code_paths: Vec::new(),
            logging: LoggingConfig::default(),
            crashdump: CrashdumpConfig::default(),
            scheduler: SchedulerConfig::default(),
            dist: DistConfig::default(),
            cluster: ClusterConfig::default(),
            boot: BootConfig::default(),
            heart_command: None,
            health: HealthConfig::default(),
            security: SecurityConfig::default(),
            release: ReleaseConfig::default(),
            dirty_io_schedulers: 10,
            toolchain_otp_root: None,
            toolchain_elixir_root: None,
        }
    }
}

impl VmConfig {
    /// Set the number of dirty I/O schedulers.
    ///
    /// # Panics
    ///
    /// Panics if `count == 0`.
    #[must_use]
    pub fn with_dirty_io_schedulers(mut self, count: usize) -> Self {
        assert!(count > 0, "dirty_io_schedulers must be greater than zero");
        self.dirty_io_schedulers = count;
        self
    }
}

/// Logging knobs resolved from DREAM-native configuration sources.
///
/// The CLI composition root also accepts `kernel.logger_level` from
/// `sys.config` as a lower-precedence compatibility source, then applies the
/// result to OTP's primary logger and the VM-local Rust backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoggingConfig {
    /// The initial primary threshold. Default `notice`, matching
    /// `logger_server.erl` and the logging backend's `Threshold` default.
    pub level: String,
    /// The ring-buffer capacity (recent-event history). Default mirrors
    /// [`crate::logging::ring::DEFAULT_CAPACITY`] (1024).
    pub ring_capacity: usize,
    /// Output format: `"text"` (default) or `"json"`.
    ///
    /// `"json"` selects `tracing_subscriber::fmt::layer().json()` output for
    /// structured log shipping. Controlled by `DREAMVM_LOG_FORMAT=json` (env
    /// rung) or `dreamvm.toml [logging] format = "json"` (file rung). The
    /// `tracing-subscriber` JSON feature is compiled in unconditionally.
    pub format: String,
    /// File target for the `tracing` subscriber. `None` (the default) routes
    /// output to stderr. `Some(path)` routes the fmt layer to that file
    /// (append-or-create, no ANSI), the same target `DREAMVM_LOG_FILE` selects.
    ///
    /// Precedence: `DREAMVM_LOG_FILE` (env rung) > `dreamvm.toml [logging] file`
    /// (file rung) > `None` (stderr). The env rung mirrors `DREAMVM_LOG` /
    /// `DREAMVM_LOG_FORMAT`: an operator can route the VM log to a file
    /// without disturbing a `dreamvm.toml`.
    pub file: Option<PathBuf>,
    /// Optional size-based rotation for the file target. `None` (the default)
    /// means an unbounded single file, the historical behaviour, fine for
    /// trace sessions. `Some(_)` arms size-based rolling for long-lived daemon
    /// logging. Only meaningful when `file` is `Some`; ignored for stderr.
    ///
    /// Knob names mirror OTP's `logger_std_h` (`max_no_bytes`,
    /// `max_no_files`).
    pub rotation: Option<LogRotation>,
}

/// Size-based rotation policy for the file log target.
///
/// Mirrors OTP `logger_std_h`'s wrap-log knobs: when the active file reaches
/// `max_no_bytes`, it is rolled aside and a fresh file opened, keeping at most
/// `max_no_files` rolled files (oldest deleted). Both must be `> 0` to arm
/// rotation. [` crate::config::UnifiedDreamToml::parse`] rejects partial and zero-valued policies so
/// an operator does not request rotation and receive an unbounded file.
///
/// Reference: OTP `logger_std_h`'s `{max_no_bytes, max_no_files}` wrap mode.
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
/// `dreamvm.toml [observability.crashdump] format` (the file rung). Absent: `both`.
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
/// The CBOR path is resolved from `ERL_CRASH_DUMP` / `dreamvm.toml
/// [observability.crashdump] path` / the built-in default `erl_crash.dump`. The OTP text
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
    /// Parse a `format` string as used in `dreamvm.toml` or `--crashdump-format`.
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
    /// means no timeout, which is DREAM's default, since large crashdumps are
    /// not yet a concern). `Some(0)` disables the dump entirely, as OTP reads
    /// `0`, and resolution then also sets `enabled` to `false`.
    pub dump_seconds: Option<u64>,
    /// The on-disk format(s) to emit when a crashdump is triggered.
    /// Default: [`CrashdumpFormat::Both`].
    pub format: CrashdumpFormat,
}

/// Scheduler bind type (`+stbt` / `+sbt`).
///
/// Controls how the emulator binds scheduler threads to CPU cores. DREAM
/// applies the policy on its normal scheduler threads. The configured policy
/// is reported by `erlang:system_info(scheduler_bind_type)`; actual OS results
/// are reported by `erlang:system_info(scheduler_bindings)`. Safe affinity mask
/// restoration currently supports Linux. `+sbt` requires support and topology,
/// while `+stbt` tolerates their absence and leaves the VM unbound.
///
/// Accepted strings match OTP's `erts_init_scheduler_bind_type_string`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SchedulerBindType {
    /// `u`, no binding (the OTP default when no topology info is available).
    #[default]
    Unbound,
    /// `db`, default bind (OTP chooses based on detected topology).
    DefaultBind,
    /// `s`, spread across cores.
    Spread,
    /// `ps`, processor spread.
    ProcessorSpread,
    /// `ts`, thread spread.
    ThreadSpread,
    /// `tnnps`, thread-no-node-processor spread.
    ThreadNoNodeProcessorSpread,
    /// `nnps`, no-node-processor spread.
    NoNodeProcessorSpread,
    /// `nnts`, no-node-thread spread.
    NoNodeThreadSpread,
    /// `ns`, no spread.
    NoSpread,
}

impl SchedulerBindType {
    /// Parse an OTP bind-type string. Returns `None` for unrecognised values.
    ///
    /// Accepted strings match OTP's `erts_init_scheduler_bind_type_string`.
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

/// One `+S` or `+SDcpu` occurrence: `N`, `N:M`, `N:`, or `:M`.
///
/// Zero selects the host's count and a negative value subtracts from it. An
/// omitted total is the host's. An omitted online count keeps the previous one,
/// capped at a positive total, and otherwise equals the total as written: `+S -1`
/// takes one from each host count. Repeated flags therefore build on each other,
/// as `+S 4:2 +S 8` gives eight schedulers with two online.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SchedulerCountOp {
    /// Scheduler threads to create.
    pub total: Option<i32>,
    /// Scheduler threads online at startup.
    pub online: Option<i32>,
}

/// Scheduler knobs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SchedulerConfig {
    /// Number of scheduler threads requested by `dreamvm.toml`. `None` uses the
    /// host-derived default.
    pub schedulers: Option<usize>,

    /// `+P <N>`, maximum number of simultaneously existing processes.
    ///
    /// `None` keeps the default of 1 048 576. Range: 1 024 to 134 217 727; the
    /// VM rounds the value up to a power of two.
    pub max_processes: Option<u64>,

    /// `+t <N>`, atom table capacity (`DREAMVM_MAX_ATOMS`, `[limits] max_atoms`).
    ///
    /// `None` keeps the default of 1 048 576.
    pub max_atoms: Option<u64>,

    /// `+e <N>` or DREAM's ETS table limit.
    ///
    /// OTP 29 defaults to 8 192 as a sizing hint for `erlang:system_info(ets_limit)`.
    pub max_ets_tables: Option<u32>,

    /// Hard ETS table quota configured via `DREAMVM_MAX_ETS_TABLES` or
    /// `[limits] max_ets_tables` (distinct from OTP's `+e` / `ERL_MAX_ETS_TABLES`
    /// sizing hints, which allow dynamic growth past the reported hint).
    pub max_ets_tables_quota: Option<u32>,

    /// `+Q <N>`, maximum number of simultaneously open ports (`DREAMVM_MAX_PORTS`, `[limits] max_ports`).
    ///
    /// `None` uses the OS file-descriptor-derived default (`>= 65 536`).
    pub max_ports: Option<u64>,

    /// Optional VM memory ceiling in bytes (`DREAMVM_MAX_MEMORY`, `[limits] max_memory`).
    pub max_memory: Option<u64>,

    /// Default per-process heap ceiling in words. Zero leaves heaps unbounded.
    pub default_max_heap_words: u64,

    /// `+A <N>`, async thread pool size (`DREAMVM_ASYNC_THREADS`, `[vm] async_threads`).
    ///
    /// `None` leaves the default to the launcher.
    pub async_threads: Option<u32>,

    /// `+S <N>` / `+S <N>:<M>`, scheduler thread count (total).
    ///
    /// Distinct from [`Self::schedulers`], which records the file-level value;
    /// this field carries the effective `+S`-compatible value. Zero means the
    /// host default and negative values are offsets from it, matching OTP.
    pub scheduler_count: Option<i32>,

    /// The optional initially-online half (`M`) of `+S N:M` or `+S :M`.
    ///
    /// `None` preserves ordinary `+S N` behavior: start at the smaller of the
    /// requested total and the host's default online count. Like the total,
    /// zero selects the host default and negative values are default-relative.
    pub scheduler_online_count: Option<i32>,

    /// `+SP <P>` / `+SP <P1:P2>`, scheduler thread count percentages.
    pub scheduler_percentages: Option<(u32, u32)>,

    /// `+SDcpu <D>` / `+SDcpu <D1:D2>`, dirty CPU scheduler thread count.
    pub dirty_cpu_schedulers: Option<i32>,

    /// Initially-online half of `+SDcpu`.
    pub dirty_cpu_schedulers_online: Option<i32>,

    /// The `+S` operations to apply in order, or the configured count as one.
    /// [`Self::scheduler_count`] and [`Self::scheduler_online_count`] are the
    /// last of them.
    pub scheduler_ops: Vec<SchedulerCountOp>,

    /// The `+SDcpu` operations, as [`Self::scheduler_ops`].
    pub dirty_cpu_ops: Vec<SchedulerCountOp>,

    /// `+SDPcpu <P>` / `+SDPcpu <P1:P2>`, dirty CPU scheduler thread percentages.
    pub dirty_cpu_percentages: Option<(u32, u32)>,

    /// `+K true|false`, kernel-poll mode.
    ///
    /// No-op on tokio/Linux (epoll is always active); accepted and stored for
    /// `erlang:system_info(kernel_poll)` readback and stock `vm.args`
    /// compatibility. `None` (the default) means the operator did not set it;
    /// the effective value on Linux/tokio is always `true`.
    pub kernel_poll: Option<bool>,

    /// `+stbt` / `+sbt`, scheduler bind type.
    ///
    /// Applied to normal scheduler threads; safe affinity restoration currently
    /// supports Linux. `None` leaves the VM unbound. Requested policy and actual
    /// placement are reported through `scheduler_bind_type` and
    /// `scheduler_bindings` in `erlang:system_info/1`. `+sbt` requires support
    /// and topology; `+stbt` tolerates their absence. See [`SchedulerBindType`].
    pub scheduler_bind_type: Option<SchedulerBindType>,

    /// Whether the bind type came from `+sbt` rather than `+stbt`.
    pub scheduler_bind_strict: bool,

    /// Preemption slice reduction budget per scheduler turn (`slice_reductions`).
    ///
    /// Defaults to [`SlicePolicyConfig::Preemptive`] with `4000` reductions.
    pub slice_reductions: SlicePolicyConfig,
}

/// Distribution knobs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DistConfig {
    /// The distribution listen-port range. `None` (the default) -> ephemeral
    /// (`inet_dist` chooses), the OTP default. A `(lo, hi)` pins
    /// `inet_dist_listen_min`/`max`.
    pub port_range: Option<(u16, u16)>,
    /// TLS material for node-to-node distribution (the `-proto_dist inet_tls`
    /// equivalent). `None` means plaintext dist (the default). `Some`
    /// carries the cert/key/CA PEM paths and verify posture as plain data; the
    /// daemon's distribution bring-up builds the TLS transport from it.
    pub tls: Option<DistTlsParams>,
    /// The EPMD daemon address (`[node] epmd = "ip:port"`; `--epmd-address`).
    /// `None` (the default) selects the standard `127.0.0.1:4369`, matching
    /// OTP's `ERL_EPMD_ADDRESS`/`ERL_EPMD_PORT` defaults. A non-default value
    /// lets a node register with a private EPMD on an ephemeral port, which
    /// the acceptance harness and parallel dist tests use to avoid contending
    /// for the well-known port. Carried forward as a resolved [`SocketAddr`]
    /// so the boot path threads it straight into the node builder.
    pub epmd: Option<SocketAddr>,
    /// Whether the daemon embeds its own EPMD daemon, uses an external one, or
    /// auto-detects (the default). See [`EpmdMode`]. Resolved from
    /// `[node] epmd_mode` (file), `DREAMVM_EPMD_MODE` (env), and the
    /// `--epmd-mode` CLI flag. Ignored in the `ERL_DIST_PORT` bypass path,
    /// which skips EPMD entirely.
    pub epmd_mode: EpmdMode,
    /// Fixed distribution listen port from `ERL_DIST_PORT`, an additive DREAM
    /// extension for the container pattern (not an OTP env var: OTP 29 has
    /// none, and OTP's own EPMD-less mechanism is a pluggable `epmd_module`,
    /// see [`DistConfig::epmd_module`]). When `Some`, the daemon binds this
    /// exact port and EPMD registration is bypassed (peers that also know the
    /// port can connect directly without EPMD lookup). Takes precedence over
    /// `port_range` and `--listen-port`. `None` means use `port_range` or
    /// ephemeral plus EPMD.
    pub erl_dist_port: Option<u16>,
    /// The resolved distribution `epmd_module` (OTP parity for
    /// `net_kernel:epmd_module/0`). `None` means the default `erl_epmd`
    /// (contact an `epmd` daemon); `Some(mod)` names a custom module supplied
    /// via `-epmd_module Mod` or `-kernel epmd_module Mod` in `vm.args`,
    /// resolved with OTP's precedence and its both-specified error. Read
    /// [`DistConfig::effective_epmd_module`] for the effective name.
    ///
    /// OTP reads exactly two sources: `application:get_env(kernel,
    /// epmd_module)` and `init:get_argument(epmd_module)`, defaulting to
    /// `erl_epmd` when neither is set.
    pub epmd_module: Option<String>,
}

impl DistConfig {
    /// The effective distribution `epmd_module`: the configured module, or the
    /// OTP default `erl_epmd` when none is set.
    ///
    /// Mirrors `net_kernel:epmd_module/0`'s `{undefined, undefined} -> erl_epmd`
    /// arm.
    pub fn effective_epmd_module(&self) -> &str {
        self.epmd_module.as_deref().unwrap_or("erl_epmd")
    }
}

/// Cluster-formation knobs.
///
/// Resolved from `dreamvm.toml [node] seed_nodes`. Today it carries the seed-node list the
/// daemon dials on boot (and reconnects to on drop) to form the dist mesh --
/// the distributed-Elixir / `libcluster` static-seed pattern, and the BEAM
/// analogue of `-kernel sync_nodes_optional`/`sync_nodes_mandatory`. An empty
/// list (the default) is a node that forms no mesh on its own: it still
/// *accepts* inbound peers, it just does not *dial* any.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ClusterConfig {
    /// Node names (`name@host`) the daemon dials on boot and keeps reconnecting
    /// to while it runs. Order is preserved but not significant: every seed is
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
/// |               | no `user_drv`). Not a code-loading mode; code loading    |
/// |               | stays on-demand like `interactive`. Accepted so a release |
/// |               | `vm.args` with `-mode minimal` boots instead of being    |
/// |               | rejected; the supervision-tree shaping is a kernel-boot   |
/// |               | concern outside this crate.                               |
///
/// OTP's `code.erl` checks the boot mode; `code_server`'s
/// `do_get_object_code` gates the on-demand load; `kernel.erl` consumes
/// `-mode minimal` via `init:get_argument(mode)` for the supervision tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BootMode {
    /// `-mode interactive`, on-demand code loading (the OTP default).
    #[default]
    Interactive,
    /// `-mode embedded`, no on-demand loading; all modules must be
    /// preloaded by the boot script.
    Embedded,
    /// `-mode minimal`, OTP's minimal kernel supervision tree (no
    /// distribution, no `user_drv`). Consumed by `kernel.erl` via the
    /// `init:get_argument(mode)` `["minimal"]` branch; it is not a
    /// code-loading mode, so code loading stays on-demand exactly like
    /// [`Interactive`](Self::Interactive). Accepted here so a release
    /// `vm.args` carrying `-mode minimal` boots instead of being rejected
    /// with [`ConfigError::BadBootMode`]; the supervision-tree shaping itself
    /// is a kernel-boot concern outside this crate.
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

/// Boot configuration: OTP application names (`[project] start_apps`) to auto-start
/// after the `.boot` script (if any) has run.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BootConfig {
    /// `[project] start_apps = ["kernel", "my_app"]`. OTP application names to
    /// boot via `application:ensure_all_started/1` after the `.boot` script
    /// (if any) has run. Executed in order; each call blocks until the
    /// application tree is fully started. An empty list (the default) is a
    /// no-op, the lazy-load-only path (apps must be started over the wire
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

/// Release metadata exported by Mix and relx launchers.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReleaseConfig {
    /// `RELEASE_VSN`, the release version.
    pub vsn: Option<OsString>,
    /// `RELEASE_ROOT`, the release root directory.
    pub root: Option<OsString>,
    /// `RELEASE_TMP`, the release temporary directory.
    pub tmp: Option<OsString>,
    /// `RELEASE_PROG`, the release launcher name.
    pub prog: Option<OsString>,
}

impl ReleaseConfig {
    /// Fill every unset field from `defaults`.
    #[must_use]
    pub(super) fn or(self, defaults: Option<Self>) -> Self {
        let defaults = defaults.unwrap_or_default();
        Self {
            vsn: self.vsn.or(defaults.vsn),
            root: self.root.or(defaults.root),
            tmp: self.tmp.or(defaults.tmp),
            prog: self.prog.or(defaults.prog),
        }
    }
}

/// HTTP health probe configuration.
///
/// The daemon binds a minimal HTTP listener when `enabled = true`. The
/// listener serves `/healthz` (liveness) and `/readyz` (readiness) for k8s
/// probes. Disabled by default to avoid surprising users who are not running
/// under k8s.
///
/// Configured via `dreamvm.toml [observability] health_bind` or the
/// `DREAMVM_HEALTH_BIND` environment variable. `DREAMVM_HEALTH_BIND` implies `enabled = true`; it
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

/// How long disconnected, unreferenced node entries remain available.
///
/// The `+zdntgc` startup flag accepts seconds or `infinity`. Active identities,
/// connection setup, and connected peers retain their entries independently.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeTableGcDelay {
    /// Retire an unreferenced entry after this many seconds.
    Seconds(u32),
    /// Keep published entries for the VM's lifetime.
    Infinity,
}

/// VM-capacity flags parsed from `+`-prefixed `erl`/`vm.args` entries.
///
/// OTP's `erl` launcher passes these through to the ERTS emulator as
/// `-P <N>`, `-Q <N>`, etc. (it rewrites `+P` to `-P` before forking
/// `beam.smp`; see `erlexec.c`). DREAM uses the same flag names at the
/// CLI surface for operator compatibility. The values wire into the
/// scheduler and subsystem limits at boot.
///
/// All fields are `None` when not supplied; the daemon applies OTP-matching
/// defaults for any absent field. For a field whose owning subsystem does
/// not yet consume it, the daemon emits a `tracing::warn!` so the operator
/// sees the flag was received but not yet applied.
///
/// OTP translates the flag tokens in `erlexec.c` and parses them on the
/// emulator side in `erl_init.c`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VmFlags {
    /// `+D` enables OTP's process debugger for this VM at startup.
    pub debugger_enabled: bool,

    /// `+Dibpl true|false` toggles debugger line breakpoints (defaults to true).
    pub debugger_line_breakpoints: Option<bool>,

    /// `+JPcover true|false|function|function_counters|line|line_counters` sets the VM-wide coverage mode.
    pub coverage_mode: Option<VmCoverageMode>,

    /// `+P <N>`, maximum number of simultaneously existing processes.
    ///
    /// OTP default: 1 048 576. The OTP range is 1 024 to 134 217 727; the VM
    /// rounds the value up to a power of two.
    pub max_processes: Option<u64>,

    /// `+Q <N>`, maximum number of simultaneously existing ports.
    ///
    /// OTP default: 65 536. The OTP range is 1 024 to 134 217 727.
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

    /// Every `+S` in order. [`Self::schedulers`] and [`Self::schedulers_online`]
    /// are the last one's operands.
    pub scheduler_ops: Vec<SchedulerCountOp>,

    /// `+t <N>`, atom table capacity.
    ///
    /// OTP default: 1 048 576. The CLI checks the OTP range (8 192 to
    /// 2 147 483 647) and fixes the limit before boot.
    pub atom_table_size: Option<u64>,

    /// `+A <N>`, async thread pool size.
    ///
    /// OTP default: 1. Exposed here so `vm.args` from existing OTP releases
    /// is accepted without a warning.
    pub async_threads: Option<u32>,

    /// `+e <N>`, maximum number of ETS tables.
    ///
    /// OTP default: 8 192 (`DB_DEF_MAX_TABS`). The argument parser accepts
    /// any non-negative integer. ETS clamps values below the default back to
    /// 8 192 during initialization, as OTP does.
    pub max_tables: Option<u32>,

    /// `+zdbbl <N>`, distribution-buffer busy limit (KB).
    ///
    /// OTP default: 1 024 KB (1 048 576 bytes), the `ERTS_DE_BUSY_LIMIT`
    /// constant. Governs when the dist sender backs off due to buffer
    /// pressure. The `+zdbbl` flag value is in KB; DREAM stores it in bytes
    /// (multiplied by 1 024 at parse time). A distribution connection whose
    /// queued output reaches it is busy and suspends its senders; it is
    /// reported by `erlang:system_info(dist_buf_busy_limit)`.
    pub dist_buf_busy_limit: Option<u64>,

    /// `+SDio <N>`, dirty I/O scheduler count.
    ///
    /// OTP default: 10 (`ERTS_DIRTY_IO_SCHEDULERS`). Range: 1..=1024.
    pub dirty_io_schedulers: Option<usize>,

    /// `+SP <P>` / `+SP <P1:P2>`, scheduler percentage of configured/available logical CPUs.
    pub scheduler_percentages: Option<(u32, u32)>,

    /// `+SDcpu <D>` / `+SDcpu <D1:D2>`, dirty CPU scheduler count.
    pub dirty_cpu_schedulers: Option<i32>,

    /// Initially-online half of `+SDcpu`.
    pub dirty_cpu_schedulers_online: Option<i32>,

    /// Every `+SDcpu` in order, as [`Self::scheduler_ops`].
    pub dirty_cpu_ops: Vec<SchedulerCountOp>,

    /// `+SDPcpu <P>` / `+SDPcpu <P1:P2>`, dirty CPU scheduler percentage.
    pub dirty_cpu_percentages: Option<(u32, u32)>,

    /// `+zdntgc <SECONDS|infinity>`, unused node-entry retirement delay.
    ///
    /// OTP accepts zero through 100 000 000 seconds or `infinity`.
    /// The default is 60 seconds.
    pub node_table_gc_delay: Option<NodeTableGcDelay>,

    /// `+Bd` / `+Bi` / `+Bc`, the break-handler mode (`erl_init.c` `case 'B'`).
    ///
    /// Unset keeps the default: Ctrl-C raises the break menu. See [`BreakMode`].
    pub break_mode: Option<BreakMode>,

    /// `+W w|e|i`, the `error_logger` warning-map mode.
    ///
    /// OTP's `+W` sets how warning-level events are mapped for the legacy
    /// `error_logger` surface, read back via `error_logger:warning_map/0`:
    /// `w` = `warning` (default), `e` = `error`, `i` = `info`. Wired into the
    /// `error_logger:warning_map/0` BIF at node boot.
    pub warning_map: Option<WarningMap>,

    /// `+K true|false`, kernel-poll enable/disable.
    ///
    /// No-op on modern OTP/tokio (epoll is always active); stored for
    /// `erlang:system_info(kernel_poll)` readback. `true` = request
    /// kernel-poll; `false` = disable (ignored by DREAM on Linux/tokio).
    pub kernel_poll: Option<bool>,

    /// `+stbt BindType` / `+sbt BindType`, scheduler bind type.
    ///
    /// Applied to normal scheduler threads with the policy and platform
    /// contract described by [`SchedulerBindType`]. `+sbt` requires affinity
    /// support and topology at startup; `+stbt` tolerates their absence.
    /// `erlang:system_info/1` reports the requested policy through
    /// `scheduler_bind_type` and actual placement through `scheduler_bindings`.
    pub scheduler_bind_type: Option<SchedulerBindType>,

    /// Whether the bind type came from `+sbt`, which fails startup on a host
    /// that cannot bind, rather than `+stbt`.
    pub scheduler_bind_strict: bool,

    /// `+fnl` / `+fnu[wie]` / `+fna[wie]`, filename encoding at the OS
    /// boundary.
    ///
    /// `None` (the default) means the operator did not request an encoding;
    /// the effective value is the locale-auto detection (equivalent to
    /// `+fna`), which is `utf8` on a UTF-8 Linux locale. Surfaced to BEAM via
    /// `file:native_name_encoding/0`. The companion `w|i|e` warning-mode suffix
    /// is carried separately in [`VmFlags::filename_warning_mode`].
    pub filename_encoding: Option<FilenameEncoding>,

    /// `+fnu[wie]` / `+fna[wie]`, the wrongly-coded-name warning mode glued
    /// onto the `+fnu`/`+fna` flag.
    ///
    /// Selects how the emulator reports a filename it cannot decode under the
    /// chosen encoding: `w` warn (the OTP default), `i` ignore silently, `e`
    /// error. `None` means either no `+fn*` flag was given or the base was
    /// `+fnl` (latin-1 has no wrongly-coded concept, so OTP's `case 'l':` never
    /// consults a warning mode).
    ///
    /// Parsed and carried. The honoring path (skip/warn/error on wrongly-coded
    /// names in directory listings) is not yet wired: it needs a
    /// wrongly-coded-name channel DREAM does not yet surface. On the supported
    /// UTF-8 target no wrongly-coded name arises, so the mode is unobservable
    /// today.
    ///
    /// OTP's `erl_init.c` `case 'f':` maps the suffix to the
    /// `ERL_FILENAME_WARNING_{WARNING,IGNORE,ERROR}` constants.
    pub filename_warning_mode: Option<FilenameWarningMode>,

    /// `+pc latin1|unicode`, the node-wide printable-character range.
    ///
    /// `None` (no flag) means the OTP default (`latin1`); the daemon installs
    /// the resolved range so `io:printable_range/0` reports it and `~tp`/`~tP`
    /// honour it. See [`PrintableRange`].
    pub printable_range: Option<PrintableRange>,

    /// `+C no_time_warp | single_time_warp | multi_time_warp`, the node's
    /// time-warp mode, read back by `erlang:system_info(time_warp_mode)`.
    ///
    /// `None` (no flag) means OTP 29's default, `multi_time_warp`
    /// (`set_default_time_adj` sets `ERTS_MULTI_TIME_WARP_MODE`). The daemon
    /// installs the resolved mode so `system_info` reports it and the coupled
    /// `time_offset` / `tolerant_timeofday` reads follow. See
    /// [`TimeWarpMode`].
    pub time_warp_mode: Option<TimeWarpMode>,
}

/// Initial coverage mode configured via `+JPcover`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VmCoverageMode {
    /// Coverage tracking disabled.
    None,
    /// Boolean per-function coverage tracking (`+JPcover function`).
    Function,
    /// Execution counter per-function coverage tracking (`+JPcover function_counters`).
    FunctionCounters,
    /// Boolean per-line coverage tracking (`+JPcover line`).
    Line,
    /// Execution counter per-line coverage tracking (`+JPcover line_counters`).
    LineCounters,
}

/// A `+B` break-handler flag (`erts/emulator/beam/erl_init.c` `case 'B'`).
///
/// Without one, Ctrl-C raises the break menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreakMode {
    /// `+Bd`: no break handler (`have_break_handler = 0`).
    /// Ctrl-C and SIGQUIT keep their default actions and stop the emulator.
    Default,
    /// `+Bi`: ignore SIGINT, SIGQUIT and SIGTSTP (`erts_set_ignore_break`).
    Ignore,
    /// `+Bc`: keep the break handler but disable the terminal's interrupt
    /// character, so Ctrl-C reaches the shell (`erts_replace_intr`).
    Cooperative,
}

/// The `error_logger` warning-map mode (`+W`).
///
/// OTP's `+W` flag sets how warning-level `error_logger` events are mapped,
/// read back via `error_logger:warning_map/0` (the `erl_init.c` `case 'W'`
/// sets `erts_error_logger_warnings`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WarningMap {
    /// `+W w`, warnings stay `warning` (the OTP default).
    Warning,
    /// `+W e`, warnings are mapped to `error`.
    Error,
    /// `+W i`, warnings are mapped to `info`.
    Info,
}

/// Printable-character range (`+pc latin1|unicode`).
///
/// Sets the node-wide range `io:printable_range/0` reports and the `~tp`/`~tP`
/// string-vs-list heuristic consults. OTP defaults to `latin1` (set in
/// `erl_init.c`); `+pc unicode` widens printable-list detection to the full
/// Unicode set. Plain `~p`/`~P` ignore the range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrintableRange {
    /// `+pc latin1` (the OTP default), only Latin-1 codepoints are printable.
    Latin1,
    /// `+pc unicode`, the full Unicode printable set is printable.
    Unicode,
}

/// Time-warp mode (`+C no_time_warp | single_time_warp | multi_time_warp`).
///
/// Selects the mode `erlang:system_info(time_warp_mode)` reports and tightens
/// the monotonic-time / time-offset guarantees. OTP 29's default (no `+C`) is
/// `multi_time_warp` (`set_default_time_adj` sets
/// `ERTS_MULTI_TIME_WARP_MODE`). The launcher supplies this immutable policy
/// to the original paired VM clock before scheduler construction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeWarpMode {
    /// `+C no_time_warp`, the offset is fixed for the node's lifetime
    /// (`time_offset` becomes `final`, `tolerant_timeofday` becomes
    /// `enabled`).
    NoTimeWarp,
    /// `+C single_time_warp`, one offset adjustment permitted at boot
    /// finalisation (`time_offset` becomes `preliminary`,
    /// `tolerant_timeofday` becomes `disabled`).
    SingleTimeWarp,
    /// `+C multi_time_warp` (the OTP 29 default), the offset may change at
    /// any time (`time_offset` becomes `volatile`, `tolerant_timeofday`
    /// becomes `disabled`).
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
/// - `l` maps to `ERL_FILENAME_LATIN1`, which reports `latin1`.
/// - `u[wie]` maps to `ERL_FILENAME_UTF8`, which reports `utf8`.
/// - `a[wie]` maps to `ERL_FILENAME_UNKNOWN`, which is auto:
///   `erts_init_sys_common_misc` resolves it from the locale
///   (`LC_ALL`/`LC_CTYPE`/`LANG` containing `UTF-8` selects `utf8`, else
///   `latin1`). This is also the behaviour when no `+fn*` flag is given (the
///   default `user_filename_encoding` is `UNKNOWN` on non-Windows).
///
/// The companion `w|i|e` warning-mode suffix is carried separately as a
/// [`FilenameWarningMode`] (see [`FilenameEncoding::parse`]).
///
/// OTP parses `+fn` in `erl_init.c` and resolves the auto case in
/// `erts_init_sys_common_misc`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilenameEncoding {
    /// `+fnl`, latin-1. `native_name_encoding/0` reports `latin1`.
    Latin1,
    /// `+fnu[wie]`, UTF-8. `native_name_encoding/0` reports `utf8`.
    Utf8,
    /// `+fna[wie]`, auto (locale-detected). Resolves to `utf8` on a UTF-8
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
    /// `w` (or no suffix), emit a warning when a wrongly-coded filename is
    /// skipped in a directory listing. The OTP default.
    Warning,
    /// `i`, silently ignore (skip) wrongly-coded filenames, no warning.
    Ignore,
    /// `e`, report an error when a wrongly-coded filename is encountered.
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
    /// Returns `None` for anything else: a base that is not `l|u|a`, or a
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

/// Verify posture for TLS distribution, parsed from `dreamvm.toml`
/// (`[node.tls] verify`). Mirrors `dreamvm_cluster::PeerVerifyMode` as
/// plain config data, without depending on that crate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DistTlsVerify {
    /// Mutual TLS: both ends present and verify certs against the CA. The
    /// production clustered posture and the default when a `[node.tls]`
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
/// `dreamvm_cluster::DistTlsConfig`. All three PEM paths are required
/// once a `[node.tls]` section is present (validated at [`crate::config::UnifiedDreamToml::parse`]).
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
        // the ring capacity mirrors crate::logging::ring::DEFAULT_CAPACITY.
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

/// Error in an `erl` flag or `vm.args` setting.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// A recognized VM capacity flag carried a malformed or unsupported value.
    #[error("{flag} requires {expected}, got {value:?}")]
    BadVmFlag {
        /// The canonical flag name.
        flag: &'static str,
        /// The supplied value, or `<missing>` when no value followed the flag.
        value: String,
        /// A short description of the accepted range and shape.
        expected: &'static str,
    },
    /// The `-mode` flag value was not recognized by OTP.
    #[error("-mode must be \"interactive\", \"embedded\", or \"minimal\", got {0:?}")]
    BadBootMode(String),
    /// A `+`-prefixed vm.args / erl flag was not recognised, and
    /// `DREAMVM_STRICT_VM_FLAGS=1` is set.
    ///
    /// In normal (non-strict) mode the flag is logged at WARN and ignored.
    /// In strict mode (`DREAMVM_STRICT_VM_FLAGS=1`) this error is returned so
    /// the operator catches typos before the node starts.
    #[error(
        "unrecognised vm.args +flag: {0:?} \
         (hint: set DREAMVM_STRICT_VM_FLAGS=1 to turn any unrecognised flag into an error)"
    )]
    UnrecognizedVmFlag(String),
    /// Both `-epmd_module Mod` and `-kernel epmd_module Mod` were given.
    ///
    /// Mirrors `net_kernel:epmd_module/0`'s
    /// `error({invalid_configuration, "either -epmd_module or kernel epmd_module
    /// should be specified, not both"})` arm. The message is byte-identical to
    /// OTP's so a differential harness matches on it.
    #[error(
        "invalid_configuration: either -epmd_module or kernel epmd_module should be specified, not both"
    )]
    EpmdModuleConflict,
    /// The effective kernel registrar module is not an atom.
    #[error("invalid_parameter_value: kernel epmd_module must be an atom, got {0}")]
    InvalidEpmdModule(String),
}

#[cfg(test)]
mod tests {
    use crate::config::unified::substitute_env_vars_with;

    use super::*;

    #[test]
    fn substitute_env_vars_replaces_known_var() {
        // The controlled lookup pins a known value, so this fails if expansion
        // returns its input instead of replacing the reference.
        let result = substitute_env_vars_with("prefix-${HOME}-suffix", |n| {
            (n == "HOME").then(|| "/root".to_owned())
        });
        assert_eq!(result, "prefix-/root-suffix");
    }

    #[test]
    fn substitute_env_vars_known_var_produces_correct_value() {
        // Same controlled-lookup shape, and multiple references to one name
        // all expand:
        let result = substitute_env_vars_with("before-${PATH}-after-${PATH}", |n| {
            (n == "PATH").then(|| "/usr/bin".to_owned())
        });
        assert_eq!(result, "before-/usr/bin-after-/usr/bin");
    }

    #[test]
    fn substitute_env_vars_unknown_var_stays_literal() {
        // An unset var must remain as the literal ${VAR}, never empty. The
        // controlled lookup pins the unset-ness instead of assuming the
        // ambient environment omits the name.
        let result =
            substitute_env_vars_with("myapp-${_DREAM_DEFINITELY_NOT_SET_XYZ}@host", |_| None);
        assert_eq!(result, "myapp-${_DREAM_DEFINITELY_NOT_SET_XYZ}@host");
    }

    #[test]
    fn substitute_env_vars_passthrough_no_vars() {
        assert_eq!(substitute_env_vars("dream@host"), "dream@host");
    }

    #[test]
    fn substitute_env_vars_multiple_unknown_refs() {
        // When multiple unknown vars appear, all stay literal; the controlled
        // lookup pins both names as unset.
        let result = substitute_env_vars_with("${_UNSET_A}@${_UNSET_B}", |_| None);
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
    fn vm_defaults_pin_the_builtin_fields() {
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
        assert_eq!(cfg.heart_command, None);
        // Health probe is disabled by default.
        assert!(!cfg.health.enabled);
        assert_eq!(cfg.health.bind, None);
        assert_eq!(cfg.release, ReleaseConfig::default());
        assert_eq!(cfg.dirty_io_schedulers, 10);
    }

    #[test]
    fn with_dirty_io_schedulers_updates_config() {
        let cfg = VmConfig::default().with_dirty_io_schedulers(4);
        assert_eq!(cfg.dirty_io_schedulers, 4);
    }

    #[test]
    #[should_panic(expected = "dirty_io_schedulers must be greater than zero")]
    fn with_dirty_io_schedulers_panics_on_zero() {
        let _ = VmConfig::default().with_dirty_io_schedulers(0);
    }

    /// The rejection side of the derivation, against the pinned OTP's answers.
    ///
    /// `erl -sname n@127.0.0.1` and `erl -sname n@example.com` both print
    /// `Can't set short node name!` and exit 1 with `{'EXIT', nodistribution}`;
    /// `erl -sname n@bare`, `erl -name n@bare` and `erl -name n@127.0.0.1` all
    /// boot. So the refusal is exactly "dotted host, short domain" -- it is not
    /// symmetric, and a dotless host is never refused under either domain.
    #[test]
    fn only_a_dotted_host_under_the_short_domain_is_refused() {
        for name in ["n@127.0.0.1", "n@example.com", "n@a.b.c.d"] {
            assert!(
                node_name_contradicts_domain(name, NodeNameMode::Short),
                "{name} is the pair net_kernel:create_hostpart/2 answers {{error, short}} for"
            );
            assert!(
                !node_name_contradicts_domain(name, NodeNameMode::Long),
                "{name} is exactly what the long domain is for"
            );
        }
        for name in ["n@bare", "bare_name", "n@"] {
            for mode in [NodeNameMode::Short, NodeNameMode::Long] {
                assert!(
                    !node_name_contradicts_domain(name, mode),
                    "{name} boots on OTP under both domains"
                );
            }
        }
        // `split_node/1` splits at the FIRST `@`, so a dot after a later `@` is
        // still inside the host part and still decides.
        assert!(node_name_contradicts_domain("n@a@b.c", NodeNameMode::Short));
    }

    /// The bare-name clauses of the same OTP function. The long arm needs a
    /// resolver domain and never falls back to the bare hostname, which is what
    /// makes `erl -name n` exit 1 on a box whose `resolv.conf` carries `search`
    /// but no `domain`.
    ///
    /// Verified against the pinned OTP with `ERL_INET_ETC_DIR` pointed
    /// at each shape: with `domain example.test`, `erl -name n` boots
    /// `n@test-host.example.test`; with `search example.test` alone it
    /// exits 1 with `{'EXIT', nodistribution}` having run no user code.
    #[test]
    fn a_bare_long_name_needs_a_resolver_domain_and_a_short_one_does_not() {
        assert_eq!(
            bare_name_host_part("test-host", "example.test", NodeNameMode::Long).unwrap(),
            "test-host.example.test"
        );
        assert_eq!(
            bare_name_host_part("test-host", "example.test", NodeNameMode::Short).unwrap(),
            "test-host",
            "the short arm reads gethostname() alone and never appends the domain"
        );

        // No domain: the long arm refuses, the short arm does not care.
        assert_eq!(
            bare_name_host_part("test-host", "", NodeNameMode::Long),
            Err(BareNameHostError::Long)
        );
        assert_eq!(
            bare_name_host_part("test-host", "", NodeNameMode::Short).unwrap(),
            "test-host"
        );

        // No hostname: both arms refuse, each with its own word, because
        // `create_name/3` splices the error type into the logged message.
        assert_eq!(
            bare_name_host_part("", "example.test", NodeNameMode::Long),
            Err(BareNameHostError::Long)
        );
        assert_eq!(
            bare_name_host_part("", "", NodeNameMode::Short),
            Err(BareNameHostError::Short)
        );
        assert_eq!(BareNameHostError::Long.otp_name_domain_word(), "long");
        assert_eq!(BareNameHostError::Short.otp_name_domain_word(), "short");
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
    fn epmd_mode_parse_round_trips() {
        for mode in [EpmdMode::Auto, EpmdMode::Embedded, EpmdMode::External] {
            assert_eq!(EpmdMode::parse_mode(mode.as_str()), Some(mode));
        }
        assert_eq!(EpmdMode::parse_mode("nonsense"), None);
        assert_eq!(EpmdMode::parse_mode(""), None);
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
}
