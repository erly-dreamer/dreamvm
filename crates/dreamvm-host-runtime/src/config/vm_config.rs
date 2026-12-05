#![forbid(unsafe_code)]
//! `dreamvm.toml` parsing and layered VM configuration.
//!
//! `dreamvm.toml` is DREAM's single-file front door for the VM's own knobs
//! (node name, cookie, code paths, logging, scheduler/dist settings). OTP's
//! launcher has no equivalent single file; it spreads related knobs across
//! `vm.args`, `sys.config`, and `-args_file`. `dreamvm.toml` configures the VM;
//! `sys.config` configures the applications running on the VM.
//!
//! ## Precedence
//!
//! Highest wins: **CLI flags > environment variables > `dreamvm.toml` >
//! built-in defaults.** Each field resolves independently (a node name from a
//! CLI flag does not force the cookie to also come from the CLI). [`resolve_from_unified`]
//! implements this as a per-field first-`Some` fold over `[cli, env, file]`,
//! falling back to the built-in default.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};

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

/// Resolved runtime metadata from the `[native]` table.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NativeConfig {
    /// Elixir wrapper package names and the versions native crates were built
    /// against.
    pub verified_against: BTreeMap<String, String>,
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
    substitute_env_vars_with(s, |var_name| std::env::var(var_name).ok())
}

/// [`substitute_env_vars`] over a caller-supplied lookup, so tests can control
/// the expansion source instead of the ambient process environment.
fn substitute_env_vars_with(raw: &str, lookup: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(dollar) = rest.find("${") {
        // Emit everything before `${` verbatim (UTF-8 safe: `find` operates on
        // char boundaries, and `${` is pure ASCII so the slice is valid).
        out.push_str(&rest[..dollar]);
        let after_open = &rest[dollar + 2..]; // skip `${`
        if let Some(close) = after_open.find('}') {
            let var_name = &after_open[..close];
            match lookup(var_name) {
                Some(val) => out.push_str(&val),
                // Unknown var: preserve the literal `${VAR}`.
                None => {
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
fn name_domain_forced_by(node: &str) -> Option<NodeNameMode> {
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
/// [`resolve_from_unified`] to build it from the layered sources; [`VmConfig::default`]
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
    /// `None` means use the `~/.erlang.cookie` default at dist start.
    pub cookie: Option<String>,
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
    pub heart_command: Option<String>,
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
    /// Native-wrapper version metadata from `[native]`.
    pub native: NativeConfig,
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
            native,
            dirty_io_schedulers,
            toolchain_otp_root,
            toolchain_elixir_root,
        } = self;
        f.debug_struct("VmConfig")
            .field("node", node)
            .field("node_name_mode", node_name_mode)
            .field("cookie", &cookie.as_ref().map(|_| "<redacted>"))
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
            .field("native", native)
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
            native: NativeConfig::default(),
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

/// Largest accepted `[logging] ring_capacity`. The ring holds every retained
/// event in memory, so an unbounded value reads as an operator typo rather than
/// a retention policy.
#[cfg(test)]
const MAX_LOG_RING_CAPACITY: usize = 1 << 20;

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

    /// `+A <N>`, async thread pool size (`DREAMVM_ASYNC_THREADS`, `[vm] async_threads`).
    ///
    /// `None` uses the default of 1.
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
    pub vsn: Option<String>,
    /// `RELEASE_ROOT`, the release root directory.
    pub root: Option<String>,
    /// `RELEASE_TMP`, the release temporary directory.
    pub tmp: Option<String>,
    /// `RELEASE_PROG`, the release launcher name.
    pub prog: Option<String>,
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

// ---------------------------------------------------------------------------
// dreamvm.toml (the file-level source, all fields optional)
// ---------------------------------------------------------------------------

/// Internal file-rung projection structure populated from [`crate::config::unified::ResolvedDreamConfig`].
///
/// Parse user-facing `dreamvm.toml` files via [`crate::config::UnifiedDreamToml::parse`].
/// Its `Debug` output redacts the distribution cookie.
#[derive(Clone, Default, PartialEq)]
#[cfg_attr(test, derive(Deserialize))]
#[cfg_attr(test, serde(deny_unknown_fields, default))]
pub(crate) struct DreamToml {
    /// `node = "name@host"`.
    pub node: Option<String>,
    /// `cookie = "secret"`.
    pub cookie: Option<String>,
    /// Internal code-path projection (`[project] code_paths` / `[beam]`).
    pub code: CodeTable,
    /// `[logging]` table.
    pub logging: LoggingTable,
    /// Internal crashdump projection (`[observability.crashdump]`).
    pub crashdump: CrashdumpTable,
    /// `[scheduler]` / `[vm]` / `[limits]` projection.
    pub scheduler: SchedulerTable,
    /// Internal distribution projection (`[node]` / `[node.tls]`).
    pub dist: DistTable,
    /// Internal seed-nodes projection (`[node] seed_nodes`).
    pub cluster: ClusterTable,
    /// Internal startup-apps projection (`[project] start_apps`).
    pub boot: BootTable,
    /// Internal health-probe projection (`[observability] health_bind`).
    pub health: HealthTable,
    /// Internal cookie-mode projection (`[node] cookie_mode`).
    pub security: SecurityTable,
    /// `[native]` table.
    pub native: NativeTable,
    /// Resolved `[toolchain] otp_root` from `dreamvm.toml`.
    #[cfg_attr(test, serde(skip))]
    pub toolchain_otp_root: Option<PathBuf>,
    /// Resolved `[toolchain] elixir_root` from `dreamvm.toml`.
    #[cfg_attr(test, serde(skip))]
    pub toolchain_elixir_root: Option<PathBuf>,
}

impl fmt::Debug for DreamToml {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            node,
            cookie,
            code,
            logging,
            crashdump,
            scheduler,
            dist,
            cluster,
            boot,
            health,
            security,
            native,
            toolchain_otp_root,
            toolchain_elixir_root,
        } = self;
        f.debug_struct("DreamToml")
            .field("node", node)
            .field("cookie", &cookie.as_ref().map(|_| "<redacted>"))
            .field("code", code)
            .field("logging", logging)
            .field("crashdump", crashdump)
            .field("scheduler", scheduler)
            .field("dist", dist)
            .field("cluster", cluster)
            .field("boot", boot)
            .field("health", health)
            .field("security", security)
            .field("native", native)
            .field("toolchain_otp_root", toolchain_otp_root)
            .field("toolchain_elixir_root", toolchain_elixir_root)
            .finish()
    }
}

/// `[native]` runtime metadata.
#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(test, derive(Deserialize))]
#[cfg_attr(test, serde(deny_unknown_fields, default))]
pub(crate) struct NativeTable {
    /// Wrapper package names and the versions native crates were built against.
    pub verified_against: BTreeMap<String, String>,
}

/// Internal health-probe projection (`[observability] health_bind`).
#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(test, derive(Deserialize))]
#[cfg_attr(test, serde(deny_unknown_fields, default))]
pub(crate) struct HealthTable {
    /// `enabled = true`, start the health probe listener. Default `false`.
    pub enabled: Option<bool>,
    /// `bind = "127.0.0.1:9090"`, address to bind the listener.
    /// Default `127.0.0.1:9090` when the probe is enabled.
    pub bind: Option<String>,
}

/// Internal startup-apps projection (`[project] start_apps`).
#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(test, derive(Deserialize))]
#[cfg_attr(test, serde(deny_unknown_fields, default))]
pub(crate) struct BootTable {
    /// `start_apps = ["kernel", "my_app"]`. OTP application names to boot via
    /// `application:ensure_all_started/1` after the `.boot` script (if any).
    /// An absent / empty list is a no-op (apps started over the wire or by the
    /// `.boot` script itself).
    pub start_apps: Vec<String>,
}

/// Internal cookie-mode projection (`[node] cookie_mode`).
#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(test, derive(Deserialize))]
#[cfg_attr(test, serde(deny_unknown_fields, default))]
pub(crate) struct SecurityTable {
    /// `cookie_mode = "auto_mint" | "warn_if_missing" | "fail_if_missing"`.
    ///
    /// Controls what happens when the daemon needs a cookie and
    /// `~/.erlang.cookie` is absent (no explicit cookie from `--cookie`,
    /// `DREAMVM_COOKIE`, or `[node] cookie`).
    ///
    /// `None` means the key was not present in `dreamvm.toml`; the resolver
    /// falls back to the env rung (`DREAMVM_COOKIE_MODE`), then the built-in
    /// default (`auto_mint`).
    pub cookie_mode: Option<String>,
}

/// Internal seed-nodes projection (`[node] seed_nodes`).
#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(test, derive(Deserialize))]
#[cfg_attr(test, serde(deny_unknown_fields, default))]
pub(crate) struct ClusterTable {
    /// Seed node names the daemon dials on boot + reconnects to on drop.
    pub seed_nodes: Vec<String>,
}

/// Internal code-path projection (`[project] code_paths` / `[beam]`).
#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(test, derive(Deserialize))]
#[cfg_attr(test, serde(deny_unknown_fields, default))]
pub(crate) struct CodeTable {
    /// File-level code-path directories.
    pub paths: Vec<PathBuf>,
}

/// `[logging]` table.
#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(test, derive(Deserialize))]
#[cfg_attr(test, serde(deny_unknown_fields, default))]
pub(crate) struct LoggingTable {
    /// `level = "info"`.
    pub level: Option<String>,
    /// `ring_capacity = 4096`.
    pub ring_capacity: Option<usize>,
    /// `format = "json"`, structured JSON output for log shippers.
    pub format: Option<String>,
    /// `file = "/var/log/dream/vm.log"`, route the tracing log to a file.
    /// The env rung `DREAMVM_LOG_FILE` takes precedence over this.
    pub file: Option<PathBuf>,
    /// `max_no_bytes = 10485760`, roll the file once it reaches this size.
    /// Only armed when both this and `max_no_files` are `> 0`.
    pub max_no_bytes: Option<u64>,
    /// `max_no_files = 5`, keep at most this many rolled files.
    /// Only armed when both this and `max_no_bytes` are `> 0`.
    pub max_no_files: Option<u32>,
}

/// Internal crashdump projection (`[observability.crashdump]`).
#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(test, derive(Deserialize))]
#[cfg_attr(test, serde(deny_unknown_fields, default))]
pub(crate) struct CrashdumpTable {
    /// `enabled = false`.
    pub enabled: Option<bool>,
    /// `path = "/var/log/dream.dump"`.
    pub path: Option<PathBuf>,
    /// `dump_seconds = 30`, budget cap for crashdump write (seconds).
    pub dump_seconds: Option<u64>,
    /// `format = "text" | "cbor" | "both"`, on-disk format(s) to emit.
    /// Absent: `"both"` (the default).
    pub format: Option<String>,
}

/// Internal scheduler/limits projection (`[vm]` / `[limits]`).
#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(test, derive(Deserialize))]
#[cfg_attr(test, serde(deny_unknown_fields, default))]
pub(crate) struct SchedulerTable {
    /// `schedulers = 8`.
    pub schedulers: Option<usize>,
    /// `dirty_cpu_schedulers = 4`.
    #[cfg_attr(test, serde(skip))]
    pub dirty_cpu_schedulers: Option<usize>,
    /// `dirty_io_schedulers = 10`.
    #[cfg_attr(test, serde(skip))]
    pub dirty_io_schedulers: Option<usize>,
    /// `async_threads = 4`.
    #[cfg_attr(test, serde(skip))]
    pub async_threads: Option<u32>,
    /// `max_processes = 524288`.
    pub max_processes: Option<u64>,
    /// `max_atoms = 1048576`.
    #[cfg_attr(test, serde(skip))]
    pub max_atoms: Option<u64>,
    /// `max_ets_tables = 65536`.
    pub max_ets_tables: Option<u32>,
    /// `max_ports = 65536`.
    #[cfg_attr(test, serde(skip))]
    pub max_ports: Option<u64>,
    /// `max_memory = 2147483648`.
    #[cfg_attr(test, serde(skip))]
    pub max_memory: Option<u64>,
    /// `slice_reductions = 4000` or `"cooperative"`.
    pub slice_reductions: Option<SlicePolicyConfig>,
}

/// Internal distribution projection (`[node]` / `[node.tls]`).
#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(test, derive(Deserialize))]
#[cfg_attr(test, serde(deny_unknown_fields, default))]
pub(crate) struct DistTable {
    /// `port_min = 9100`.
    pub port_min: Option<u16>,
    /// `port_max = 9200`.
    pub port_max: Option<u16>,
    /// `tls_cert = "node.pem"`, this node's certificate chain (PEM).
    pub tls_cert: Option<PathBuf>,
    /// `tls_key = "node.key"`, this node's private key (PEM).
    pub tls_key: Option<PathBuf>,
    /// `tls_ca = "ca.pem"`, the CA bundle (PEM) peers must chain to.
    pub tls_ca: Option<PathBuf>,
    /// `tls_verify = "mutual" | "server"`, verify posture. Defaults to
    /// `mutual` when the cert/key/CA are present.
    pub tls_verify: Option<String>,
    /// `epmd = "127.0.0.1:4369"`, the EPMD daemon address. A bare `"host"`
    /// (no `:port`) is rejected at parse time; supply an `ip:port` socket
    /// address. Absent selects the standard `127.0.0.1:4369`.
    pub epmd: Option<String>,
    /// `epmd_mode = "auto" | "embedded" | "external"`, whether to embed the
    /// in-process EPMD daemon. Absent selects `auto`. An unrecognised value is
    /// a loud parse error. See [`EpmdMode`].
    pub epmd_mode: Option<String>,
}

/// Error parsing a `dreamvm.toml`.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// The TOML did not parse, or carried an unknown key / wrong type.
    #[error("dreamvm.toml parse error: {0}")]
    Toml(#[from] toml::de::Error),
    /// `[logging] level` was not an OTP logger level.
    #[error(
        "dreamvm.toml [logging]: level must be one of emergency, alert, critical, error, warning, notice, info, debug, all, or none; got {0:?}"
    )]
    BadLogLevel(String),
    /// `[logging] format` was neither `text` nor `json`.
    #[error("dreamvm.toml [logging]: format must be \"text\" or \"json\", got {0:?}")]
    BadLogFormat(String),
    /// `[logging] ring_capacity` was zero or above 1048576.
    #[error("dreamvm.toml [logging]: ring_capacity must be an integer from 1 to 1048576")]
    BadRingCapacity,
    /// The log rotation policy was incomplete or contained a zero value.
    #[error(
        "dreamvm.toml [logging]: max_no_bytes and max_no_files must both be set to values greater than zero"
    )]
    BadLogRotation,
    /// `[crashdump] format` was not a supported output format.
    #[error("dreamvm.toml [crashdump]: format must be \"text\", \"cbor\", or \"both\", got {0:?}")]
    BadCrashdumpFormat(String),
    /// `[observability] health_bind` did not parse as a socket address.
    #[error("dreamvm.toml [observability]: health_bind must be an \"ip:port\" address, got {0:?}")]
    BadHealthAddress(String),
    /// `[vm] schedulers` was outside DREAM's supported range.
    #[error("dreamvm.toml [vm]: schedulers must be between 1 and 1024, got {0}")]
    BadSchedulerCount(usize),
    /// `[limits] max_processes` was outside OTP's supported range.
    #[error("dreamvm.toml [limits]: max_processes must be between 1024 and 134217727, got {0}")]
    BadProcessLimit(u64),
    /// A recognized environment variable contained an invalid value.
    #[error("{variable} must be {expected}, got {value:?}")]
    BadEnvironmentValue {
        /// The environment variable name.
        variable: &'static str,
        /// The value supplied by the operator.
        value: String,
        /// A short description of the accepted values.
        expected: &'static str,
    },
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
    /// `[node] dist_port_min`/`dist_port_max` were not a valid range
    /// (`min` present without `max` or vice-versa, or `min > max`).
    #[error("dreamvm.toml [node]: dist_port_min/dist_port_max must both be set with min <= max")]
    BadPortRange,
    /// Distribution TLS was partially specified: cert, key, and CA are
    /// all-or-nothing (a half-configured TLS posture would leave the node
    /// listening plaintext while believing it was secured; fail loud).
    #[error(
        "incomplete distribution TLS configuration: cert, key, and ca must all be set (via [node.tls] or DREAMVM_TLS_CERT, DREAMVM_TLS_KEY, and DREAMVM_TLS_CA), or all omitted"
    )]
    IncompleteTls,
    /// `[node.tls] verify` was neither `mutual` nor `server`.
    #[error("tls verify must be \"mutual\" or \"server\", got {0:?}")]
    BadTlsVerify(String),
    /// EPMD address did not parse as an `ip:port` socket address.
    #[error("epmd must be an \"ip:port\" address, got {0:?}")]
    BadEpmdAddress(String),
    /// `epmd_mode` was not one of the recognised variants.
    #[error(
        "epmd_mode must be \"auto\", \"embedded\", \"external\", \"private\", or \"none\", got {0:?}"
    )]
    BadEpmdMode(String),
    /// `[node] cookie_mode` was not one of the recognised variants.
    #[error(
        "dreamvm.toml [node]: cookie_mode must be \
         \"auto_mint\", \"warn_if_missing\", or \"fail_if_missing\", got {0:?}"
    )]
    BadCookieMode(String),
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
    /// A `[native.verified_against]` entry had a blank package or version.
    #[error("dreamvm.toml [native.verified_against]: {0}")]
    BadVerifiedAgainst(String),
}

impl DreamToml {
    #[cfg(test)]
    pub(super) fn parse(text: &str) -> Result<Self, ConfigError> {
        let parsed: DreamToml = toml::from_str(text)?;
        if let Some(level) = &parsed.logging.level
            && !is_log_level(level)
        {
            return Err(ConfigError::BadLogLevel(level.clone()));
        }
        if let Some(format) = &parsed.logging.format
            && !is_log_format(format)
        {
            return Err(ConfigError::BadLogFormat(format.clone()));
        }
        if let Some(capacity) = parsed.logging.ring_capacity
            && !(1..=MAX_LOG_RING_CAPACITY).contains(&capacity)
        {
            return Err(ConfigError::BadRingCapacity);
        }
        match (parsed.logging.max_no_bytes, parsed.logging.max_no_files) {
            (None, None) => {}
            (Some(bytes), Some(files)) if bytes > 0 && files > 0 => {}
            _ => return Err(ConfigError::BadLogRotation),
        }
        if let Some(format) = &parsed.crashdump.format
            && CrashdumpFormat::parse(format).is_none()
        {
            return Err(ConfigError::BadCrashdumpFormat(format.clone()));
        }
        if let Some(bind) = &parsed.health.bind
            && bind.parse::<SocketAddr>().is_err()
        {
            return Err(ConfigError::BadHealthAddress(bind.clone()));
        }
        if let Some(count) = parsed.scheduler.schedulers
            && !(1..=1024).contains(&count)
        {
            return Err(ConfigError::BadSchedulerCount(count));
        }
        if let Some(limit) = parsed.scheduler.max_processes
            && !(1_024..=134_217_727).contains(&limit)
        {
            return Err(ConfigError::BadProcessLimit(limit));
        }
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
        // Validate the EPMD address shape eagerly so a typo'd socket address is a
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
        for (package, version) in &parsed.native.verified_against {
            if package.trim().is_empty() {
                return Err(ConfigError::BadVerifiedAgainst(
                    "package name must not be empty".to_owned(),
                ));
            }
            if version.trim().is_empty() {
                return Err(ConfigError::BadVerifiedAgainst(format!(
                    "version for {package:?} must not be empty"
                )));
            }
        }
        Ok(parsed)
    }
}

fn is_log_level(value: &str) -> bool {
    matches!(
        value,
        "emergency"
            | "alert"
            | "critical"
            | "error"
            | "warning"
            | "notice"
            | "info"
            | "debug"
            | "all"
            | "none"
    )
}

fn is_log_format(value: &str) -> bool {
    matches!(value, "text" | "json")
}

/// Parse a `[dist] epmd` string into a [`SocketAddr`]. Returns `None` for a
/// value that is not an `ip:port` socket address (the caller maps that to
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
/// (above `dreamvm.toml`, below CLI flags). Each field is `None` when its
/// variable is unset, so it does not override the file or the default.
///
/// The variable names mirror the OTP / `erl` conventions where one exists
/// (`RELX_REPLACE_OS_VARS`-style `DREAMVM_*` names otherwise).
/// Its `Debug` output redacts the distribution cookie.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct EnvOverrides {
    /// `DREAMVM_NODE` -> node name.
    pub node: Option<String>,
    /// `ERL_COOKIE` / `DREAMVM_COOKIE` -> cookie.
    pub cookie: Option<String>,
    /// `DREAMVM_LOG_LEVEL` -> primary log level.
    pub log_level: Option<String>,
    /// `ERL_CRASH_DUMP` -> crashdump output path.
    ///
    /// OTP standard: when set, crash dumps are written to this path instead
    /// of the default `erl_crash.dump` in the current working directory.
    /// `dreamvm.toml [observability.crashdump] path` is the file-level rung; this env var
    /// sits at the environment rung (below CLI, above file).
    pub erl_crash_dump: Option<PathBuf>,
    /// `ERL_CRASH_DUMP_SECONDS` -> timeout budget (seconds) for crashdump write.
    ///
    /// OTP standard: the number of seconds the emulator is allowed to spend
    /// writing a crash dump before it is truncated. `0` means the dump is
    /// skipped entirely (OTP semantics). Default (env unset) maps to `None`
    /// here, which the daemon interprets as uncapped (no timeout).
    pub erl_crash_dump_seconds: Option<u64>,
    /// `DREAMVM_LOG_FORMAT` -> output format override (`"text"` or `"json"`).
    ///
    /// Sits at the env rung (above `dreamvm.toml [logging] format`, below any
    /// future CLI `--log-format` flag). [`Self::from_env`] reports an
    /// unrecognized value.
    pub log_format: Option<String>,
    /// `DREAMVM_LOG_FILE` -> route the tracing log to this file path.
    ///
    /// Sits at the env rung (above `dreamvm.toml [logging] file`). Mirrors
    /// `DREAMVM_LOG` / `DREAMVM_LOG_FORMAT`: an operator quick-knob that overrides
    /// the file-level config. Unset / empty -> `None` (stderr, or the file
    /// rung if it supplies one).
    pub log_file: Option<PathBuf>,
    /// `ERL_EPMD_ADDRESS` / `ERL_EPMD_PORT` -> EPMD daemon address override.
    ///
    /// OTP reads these to locate the EPMD daemon. `ERL_EPMD_ADDRESS` sets the
    /// single raw IPv4 or IPv6 address (default `127.0.0.1`);
    /// `ERL_EPMD_PORT` sets the port independently (default 4369). When present,
    /// the resolved `ip:port` overrides `dreamvm.toml [node] epmd` at the
    /// environment rung.
    pub epmd_address: Option<String>,
    /// `ERL_DIST_PORT` -> bypass EPMD and use this port for distribution.
    ///
    /// An additive DREAM extension for the container pattern (not an OTP env
    /// var: OTP 29 has none, and OTP's own EPMD-less mechanism is a pluggable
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
    /// set to `"none"`, it disables a node name from the environment or file
    /// rung. An explicit CLI node remains higher precedence. `"name"` and
    /// `"sname"` select the corresponding [`NodeNameMode`] when that release
    /// node wins.
    pub release_distribution: Option<String>,
    /// `HEART_COMMAND`, the command used by an eventual heart watchdog.
    pub heart_command: Option<String>,
    /// `DREAMVM_HEALTH_BIND` -> health probe bind address.
    ///
    /// An `ip:port` socket address, parsed as a numeric `SocketAddr` (no DNS
    /// lookup). When set, the health probe listener is enabled
    /// on the specified address (implies `enabled = true`). Takes precedence
    /// over `dreamvm.toml [observability] health_bind` at the environment rung.
    ///
    /// Kubernetes pattern: set via pod `env:` field so each pod binds the
    /// probe on a known address without needing a per-pod `dreamvm.toml`.
    ///
    /// ```sh
    /// DREAMVM_HEALTH_BIND=0.0.0.0:9090
    /// ```
    pub health_bind: Option<String>,

    /// `DREAMVM_COOKIE_MODE` -> cookie-missing behaviour override.
    ///
    /// Accepted values: `"auto_mint"` (default), `"warn_if_missing"`,
    /// `"fail_if_missing"`. Sits at the env rung (above `dreamvm.toml
    /// [node] cookie_mode`, below any future CLI flag). [`Self::from_env`]
    /// reports an unrecognized value.
    pub cookie_mode: Option<CookieMode>,

    /// `DREAMVM_EPMD_MODE`, embedded / external / auto EPMD policy.
    ///
    /// Accepted values: `"auto"` (default), `"embedded"`, `"external"`,
    /// `"private"`, `"none"`. Sits at the env rung (above `dreamvm.toml
    /// [node] epmd_mode`, below the `--epmd-mode` CLI flag). [`Self::from_env`]
    /// reports an unrecognized value.
    pub epmd_mode: Option<EpmdMode>,
    /// `RELEASE_VSN`, the release version.
    pub release_vsn: Option<String>,
    /// `RELEASE_ROOT`, the release root directory.
    pub release_root: Option<String>,
    /// `RELEASE_TMP`, the release temporary directory.
    pub release_tmp: Option<String>,
    /// `RELEASE_PROG`, the release launcher name.
    pub release_prog: Option<String>,
    /// `DREAMVM_SLICE_REDUCTIONS` -> preemption slice reductions (`>= 1` or `"cooperative"`).
    pub slice_reductions: Option<SlicePolicyConfig>,
    /// `DREAMVM_TLS_CERT` -> distribution TLS certificate file path.
    pub tls_cert: Option<PathBuf>,
    /// `DREAMVM_TLS_KEY` -> distribution TLS private key file path.
    pub tls_key: Option<PathBuf>,
    /// `DREAMVM_TLS_CA` -> distribution TLS CA bundle file path.
    pub tls_ca: Option<PathBuf>,
}

impl fmt::Debug for EnvOverrides {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            node,
            cookie,
            log_level,
            erl_crash_dump,
            erl_crash_dump_seconds,
            log_format,
            log_file,
            epmd_address,
            erl_dist_port,
            release_distribution,
            heart_command,
            health_bind,
            cookie_mode,
            epmd_mode,
            release_vsn,
            release_root,
            release_tmp,
            release_prog,
            slice_reductions,
            tls_cert,
            tls_key,
            tls_ca,
        } = self;
        f.debug_struct("EnvOverrides")
            .field("node", node)
            .field("cookie", &cookie.as_ref().map(|_| "<redacted>"))
            .field("log_level", log_level)
            .field("erl_crash_dump", erl_crash_dump)
            .field("erl_crash_dump_seconds", erl_crash_dump_seconds)
            .field("log_format", log_format)
            .field("log_file", log_file)
            .field("epmd_address", epmd_address)
            .field("erl_dist_port", erl_dist_port)
            .field("release_distribution", release_distribution)
            .field("heart_command", heart_command)
            .field("health_bind", health_bind)
            .field("cookie_mode", cookie_mode)
            .field("epmd_mode", epmd_mode)
            .field("release_vsn", release_vsn)
            .field("release_root", release_root)
            .field("release_tmp", release_tmp)
            .field("release_prog", release_prog)
            .field("slice_reductions", slice_reductions)
            .field("tls_cert", tls_cert)
            .field("tls_key", tls_key)
            .field("tls_ca", tls_ca)
            .finish()
    }
}

impl EnvOverrides {
    /// Read and validate recognized process-environment variables.
    ///
    /// Empty variables are treated as unset. A malformed recognized value is
    /// returned as [`ConfigError::BadEnvironmentValue`] instead of quietly
    /// selecting a lower-precedence value.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::BadEnvironmentValue`] naming the offending
    /// variable when: a set variable is not valid UTF-8; `DREAMVM_LOG_LEVEL`
    /// is not an OTP logger level; `DREAMVM_LOG_FORMAT` is not `text` or
    /// `json`; `ERL_CRASH_DUMP_SECONDS`, `ERL_DIST_PORT`, or
    /// `ERL_EPMD_PORT` does not parse as the expected integer type;
    /// `ERL_EPMD_ADDRESS` is not a single raw IPv4 or IPv6 address;
    /// `RELEASE_DISTRIBUTION` is not `name`, `sname`, or `none`;
    /// `DREAMVM_HEALTH_BIND` does not parse as an `ip:port` socket address;
    /// or `DREAMVM_COOKIE_MODE` /
    /// `DREAMVM_EPMD_MODE` does not match a recognized mode name.
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_env_with(|name| std::env::var_os(name))
    }

    fn from_env_with<F>(get: F) -> Result<Self, ConfigError>
    where
        F: Fn(&str) -> Option<OsString>,
    {
        let node = env_text(&get, "DREAMVM_NODE")?
            .map(|value| substitute_env_vars(&value))
            .filter(|value| !value.is_empty());
        let cookie = ["DREAMVM_COOKIE", "ERL_COOKIE"]
            .into_iter()
            .find_map(|name| get(name).map(|value| (name, value)))
            .map(|(name, value)| {
                value
                    .into_string()
                    .map_err(|_| bad_env(name, "<redacted>", "valid UTF-8 text"))
            })
            .transpose()?;
        let log_level = env_text(&get, "DREAMVM_LOG_LEVEL")?;
        if let Some(value) = &log_level
            && !is_log_level(value)
        {
            return Err(bad_env(
                "DREAMVM_LOG_LEVEL",
                value,
                "an OTP logger level (emergency through debug, all, or none)",
            ));
        }

        let log_format = env_text(&get, "DREAMVM_LOG_FORMAT")?;
        if let Some(value) = &log_format
            && !is_log_format(value)
        {
            return Err(bad_env("DREAMVM_LOG_FORMAT", value, "text or json"));
        }

        let erl_crash_dump = env_os(&get, "ERL_CRASH_DUMP").map(PathBuf::from);
        let log_file = env_os(&get, "DREAMVM_LOG_FILE").map(PathBuf::from);
        let erl_crash_dump_seconds = parse_env_number::<u64, _>(
            &get,
            "ERL_CRASH_DUMP_SECONDS",
            "a non-negative integer number of seconds",
        )?;
        let erl_dist_port =
            parse_env_number::<u16, _>(&get, "ERL_DIST_PORT", "a TCP port from 0 to 65535")?;

        let epmd_address = if let Some(raw) = env_text(&get, "DREAMVM_EPMD_ADDRESS")? {
            raw.parse::<SocketAddr>()
                .map_err(|_| bad_env("DREAMVM_EPMD_ADDRESS", &raw, "an ip:port socket address"))?;
            Some(raw)
        } else {
            let epmd_host = env_text(&get, "ERL_EPMD_ADDRESS")?;
            let dreamvm_epmd_port = parse_env_number::<u16, _>(
                &get,
                "DREAMVM_EPMD_PORT",
                "a TCP port from 1 to 65535",
            )?;
            if dreamvm_epmd_port == Some(0) {
                return Err(bad_env(
                    "DREAMVM_EPMD_PORT",
                    "0",
                    "a TCP port from 1 to 65535",
                ));
            }
            let erl_epmd_port =
                parse_env_number::<u16, _>(&get, "ERL_EPMD_PORT", "a TCP port from 0 to 65535")?;
            let epmd_port = dreamvm_epmd_port.or(erl_epmd_port);
            if epmd_host.is_some() || epmd_port.is_some() {
                let host = epmd_host.as_deref().unwrap_or("127.0.0.1");
                let port = epmd_port.unwrap_or(4369);
                let ip = host.parse::<IpAddr>().map_err(|_| {
                    bad_env(
                        "ERL_EPMD_ADDRESS",
                        host,
                        "an IPv4 or IPv6 address; use DREAMVM_EPMD_PORT or ERL_EPMD_PORT for the port",
                    )
                })?;
                Some(SocketAddr::new(ip, port).to_string())
            } else {
                None
            }
        };

        let release_distribution = env_text(&get, "RELEASE_DISTRIBUTION")?;
        if let Some(value) = &release_distribution
            && !matches!(value.as_str(), "name" | "sname" | "none")
        {
            return Err(bad_env(
                "RELEASE_DISTRIBUTION",
                value,
                "name, sname, or none",
            ));
        }

        let health_bind = env_text(&get, "DREAMVM_HEALTH_BIND")?;
        if let Some(value) = &health_bind
            && value.parse::<SocketAddr>().is_err()
        {
            return Err(bad_env(
                "DREAMVM_HEALTH_BIND",
                value,
                "an ip:port socket address",
            ));
        }

        let cookie_mode = parse_env_choice(
            &get,
            "DREAMVM_COOKIE_MODE",
            "auto_mint, warn_if_missing, or fail_if_missing",
            CookieMode::parse_mode,
        )?;
        let epmd_mode = parse_env_choice(
            &get,
            "DREAMVM_EPMD_MODE",
            "auto, embedded, external, private, or none",
            EpmdMode::parse_mode,
        )?;
        let heart_command = env_text(&get, "HEART_COMMAND")?;
        let release_vsn = env_text(&get, "RELEASE_VSN")?;
        let release_root = env_text(&get, "RELEASE_ROOT")?;
        let release_tmp = env_text(&get, "RELEASE_TMP")?;
        let release_prog = env_text(&get, "RELEASE_PROG")?;
        let slice_reductions = env_text(&get, "DREAMVM_SLICE_REDUCTIONS")?
            .map(|value| {
                SlicePolicyConfig::parse(&value).map_err(|_| {
                    bad_env(
                        "DREAMVM_SLICE_REDUCTIONS",
                        &value,
                        "an integer >= 1 or \"cooperative\"",
                    )
                })
            })
            .transpose()?;

        let tls_cert = env_os(&get, "DREAMVM_TLS_CERT").map(PathBuf::from);
        let tls_key = env_os(&get, "DREAMVM_TLS_KEY").map(PathBuf::from);
        let tls_ca = env_os(&get, "DREAMVM_TLS_CA").map(PathBuf::from);

        Ok(EnvOverrides {
            node,
            cookie,
            log_level,
            erl_crash_dump,
            erl_crash_dump_seconds,
            epmd_address,
            erl_dist_port,
            release_distribution,
            log_format,
            log_file,
            heart_command,
            health_bind,
            cookie_mode,
            epmd_mode,
            release_vsn,
            release_root,
            release_tmp,
            release_prog,
            slice_reductions,
            tls_cert,
            tls_key,
            tls_ca,
        })
    }
}

fn env_os<F>(get: &F, name: &str) -> Option<OsString>
where
    F: Fn(&str) -> Option<OsString>,
{
    get(name).filter(|value| !value.is_empty())
}

fn env_text<F>(get: &F, name: &'static str) -> Result<Option<String>, ConfigError>
where
    F: Fn(&str) -> Option<OsString>,
{
    env_os(get, name)
        .map(|value| {
            value
                .into_string()
                .map_err(|value| bad_env(name, &value.to_string_lossy(), "valid UTF-8 text"))
        })
        .transpose()
}

fn parse_env_number<T, F>(
    get: &F,
    name: &'static str,
    expected: &'static str,
) -> Result<Option<T>, ConfigError>
where
    T: std::str::FromStr,
    F: Fn(&str) -> Option<OsString>,
{
    env_text(get, name)?
        .map(|value| value.parse().map_err(|_| bad_env(name, &value, expected)))
        .transpose()
}

fn parse_env_choice<T, F, P>(
    get: &F,
    name: &'static str,
    expected: &'static str,
    parse: P,
) -> Result<Option<T>, ConfigError>
where
    F: Fn(&str) -> Option<OsString>,
    P: Fn(&str) -> Option<T>,
{
    env_text(get, name)?
        .map(|value| parse(&value).ok_or_else(|| bad_env(name, &value, expected)))
        .transpose()
}

fn bad_env(variable: &'static str, value: &str, expected: &'static str) -> ConfigError {
    ConfigError::BadEnvironmentValue {
        variable,
        value: value.to_owned(),
        expected,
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
/// Code paths are split out: `-pa`/`-pz` feed the `CodeServer` path resolver
/// directly and are NOT folded into [`VmConfig::code_paths`], which
/// carries only the `dreamvm.toml [project] code_paths` file-level rung.
/// Its `Debug` output redacts the distribution cookie.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct CliOverrides {
    /// `--name` / `--sname` -> node name.
    pub node: Option<String>,
    /// The hostname qualification mode paired with [`Self::node`].
    ///
    /// `None` means the node source did not distinguish `-name` from `-sname`;
    /// resolution then uses [`NodeNameMode::Short`].
    pub node_name_mode: Option<NodeNameMode>,
    /// `--cookie` -> cookie.
    pub cookie: Option<String>,
    /// `--log-level` -> primary log level.
    pub log_level: Option<String>,
    /// `--epmd-address`, the EPMD daemon `ip:port`. Highest precedence;
    /// beats the `dreamvm.toml [node] epmd`. A bad value is dropped at resolve
    /// time (the file value, then the default, then takes over); the CLI
    /// layer surfaces the parse error before it reaches here.
    pub epmd_address: Option<String>,
    /// `--epmd-mode` -> embedded / external / auto EPMD policy. Highest
    /// precedence; beats `DREAMVM_EPMD_MODE` and `dreamvm.toml [node] epmd_mode`.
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
    /// `--healthz-addr <ip:port>` -> health probe bind address. Highest
    /// precedence for the health probe (beats `DREAMVM_HEALTH_BIND` and
    /// `dreamvm.toml [observability] health_bind`). `None` means the flag was absent.
    /// When set, the health probe is implicitly enabled.
    pub health_bind: Option<String>,
    /// `--crashdump-format text|cbor|both` -> the on-disk format(s) to emit.
    /// Highest precedence; beats `dreamvm.toml [observability.crashdump] format` and the
    /// built-in default (`both`). `None` means the flag was absent.
    pub crashdump_format: Option<CrashdumpFormat>,
    /// `--slice-reductions <N|cooperative>` -> scheduler preemption slice policy.
    /// Highest precedence; beats `DREAMVM_SLICE_REDUCTIONS`, `dreamvm.toml [vm] slice_reductions`,
    /// and the built-in default (`4000`).
    pub slice_reductions: Option<SlicePolicyConfig>,
}

impl fmt::Debug for CliOverrides {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            node,
            node_name_mode,
            cookie,
            log_level,
            epmd_address,
            epmd_mode,
            boot_mode,
            health_bind,
            crashdump_format,
            slice_reductions,
        } = self;
        f.debug_struct("CliOverrides")
            .field("node", node)
            .field("node_name_mode", node_name_mode)
            .field("cookie", &cookie.as_ref().map(|_| "<redacted>"))
            .field("log_level", log_level)
            .field("epmd_address", epmd_address)
            .field("epmd_mode", epmd_mode)
            .field("boot_mode", boot_mode)
            .field("health_bind", health_bind)
            .field("crashdump_format", crashdump_format)
            .field("slice_reductions", slice_reductions)
            .finish()
    }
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

fn unified_resolved_to_dream_toml(
    resolved: &crate::config::unified::ResolvedDreamConfig,
    manifest_dir: &Path,
) -> DreamToml {
    use crate::config::unified::ConfigRung;
    let e = &resolved.effective;
    let is_non_default = |key: &str| {
        resolved
            .provenance_of(key)
            .is_some_and(|r| !matches!(r, ConfigRung::Default | ConfigRung::Env(_)))
    };
    let is_non_default_any_rung = |key: &str| {
        resolved
            .provenance_of(key)
            .is_some_and(|r| !matches!(r, ConfigRung::Default))
    };
    let anchor = |key: &str, p: &Path| resolved.anchor_path(key, p, manifest_dir);
    let mut dt = DreamToml::default();
    if is_non_default("node.name") {
        dt.node = e.node_name.clone();
    }
    if is_non_default("node.cookie") {
        dt.cookie = e.cookie.clone();
    }
    dt.code.paths = e
        .code_paths
        .iter()
        .map(|p| anchor("project.code_paths", p))
        .collect();
    dt.logging.level = is_non_default("logging.level").then(|| e.log_level.clone());
    dt.logging.ring_capacity =
        is_non_default("logging.ring_capacity").then_some(e.log_ring_capacity);
    dt.logging.format = is_non_default("logging.format").then(|| e.log_format.clone());
    dt.logging.file = is_non_default("logging.file")
        .then(|| e.log_file.as_deref().map(|p| anchor("logging.file", p)))
        .flatten();
    dt.logging.max_no_bytes = e.log_rotation.map(|r| r.max_no_bytes);
    dt.logging.max_no_files = e.log_rotation.map(|r| r.max_no_files);
    dt.crashdump.enabled =
        is_non_default("observability.crashdump.enabled").then_some(e.crashdump.enabled);
    dt.crashdump.path = is_non_default("observability.crashdump.path")
        .then(|| {
            e.crashdump
                .path
                .as_deref()
                .map(|p| anchor("observability.crashdump.path", p))
        })
        .flatten();
    dt.crashdump.dump_seconds = is_non_default("observability.crashdump.timeout")
        .then_some(e.crashdump.dump_seconds)
        .flatten();
    dt.crashdump.format = is_non_default("observability.crashdump.format")
        .then(|| e.crashdump.format.as_str().to_owned());
    dt.scheduler.schedulers = is_non_default_any_rung("vm.schedulers")
        .then_some(e.schedulers)
        .flatten();
    dt.scheduler.dirty_cpu_schedulers = is_non_default_any_rung("vm.dirty_cpu_schedulers")
        .then_some(e.dirty_cpu_schedulers)
        .flatten();
    dt.scheduler.dirty_io_schedulers =
        is_non_default_any_rung("vm.dirty_io_schedulers").then_some(e.dirty_io_schedulers);
    dt.scheduler.async_threads = is_non_default_any_rung("vm.async_threads")
        .then(|| u32::try_from(e.async_threads).unwrap_or(1024));
    dt.scheduler.slice_reductions =
        is_non_default("vm.slice_reductions").then_some(e.slice_reductions);
    dt.scheduler.max_memory = is_non_default_any_rung("limits.max_memory")
        .then(|| e.max_memory.map(|b| b.as_bytes()))
        .flatten();
    dt.scheduler.max_processes =
        is_non_default_any_rung("limits.max_processes").then_some(e.max_processes as u64);
    dt.scheduler.max_atoms =
        is_non_default_any_rung("limits.max_atoms").then_some(e.max_atoms as u64);
    dt.scheduler.max_ets_tables = is_non_default_any_rung("limits.max_ets_tables")
        .then(|| u32::try_from(e.max_ets_tables).unwrap_or(u32::MAX));
    dt.scheduler.max_ports =
        is_non_default_any_rung("limits.max_ports").then_some(e.max_ports as u64);
    dt.dist.port_min = e.port_range.map(|(lo, _)| lo);
    dt.dist.port_max = e.port_range.map(|(_, hi)| hi);
    dt.dist.tls_cert = is_non_default("node.tls.cert")
        .then(|| {
            e.node_tls
                .as_ref()
                .map(|tls| anchor("node.tls.cert", &tls.cert))
        })
        .flatten();
    dt.dist.tls_key = is_non_default("node.tls.key")
        .then(|| {
            e.node_tls
                .as_ref()
                .map(|tls| anchor("node.tls.key", &tls.key))
        })
        .flatten();
    dt.dist.tls_ca = is_non_default("node.tls.ca")
        .then(|| {
            e.node_tls
                .as_ref()
                .map(|tls| anchor("node.tls.ca", &tls.ca))
        })
        .flatten();
    dt.dist.tls_verify = is_non_default("node.tls.verify")
        .then(|| {
            e.node_tls.as_ref().map(|tls| match tls.verify {
                DistTlsVerify::MutualAuth => "mutual".to_owned(),
                DistTlsVerify::ServerAuth => "server".to_owned(),
            })
        })
        .flatten();
    dt.dist.epmd = e.epmd.map(|a| a.to_string());
    dt.dist.epmd_mode = is_non_default("node.epmd_mode")
        .then(|| e.epmd_mode.to_legacy_epmd_mode().as_str().to_owned());
    dt.cluster.seed_nodes = e.seed_nodes.clone();
    dt.boot.start_apps = e.start_apps.clone();
    dt.health.enabled =
        is_non_default("observability.health_bind").then_some(e.health_bind.is_some());
    dt.health.bind = e.health_bind.map(|a| a.to_string());
    dt.security.cookie_mode =
        is_non_default("node.cookie_mode").then(|| e.cookie_mode.as_str().to_owned());
    dt.toolchain_otp_root = is_non_default("toolchain.otp_root")
        .then(|| {
            e.toolchain_otp_root
                .as_deref()
                .map(|p| anchor("toolchain.otp_root", p))
        })
        .flatten();
    dt.toolchain_elixir_root = is_non_default("toolchain.elixir_root")
        .then(|| {
            e.toolchain_elixir_root
                .as_deref()
                .map(|p| anchor("toolchain.elixir_root", p))
        })
        .flatten();
    dt
}

/// Validate that the merged distribution TLS material across `env` (`DREAMVM_TLS_*`)
/// and `file` (`dreamvm.toml`) is all-or-nothing, rejecting partial configurations
/// with [`ConfigError::IncompleteTls`] before booting.
pub(crate) fn validate_tls_completeness(
    env: &EnvOverrides,
    file: &DreamToml,
) -> Result<(), ConfigError> {
    let cert = env.tls_cert.as_ref().or(file.dist.tls_cert.as_ref());
    let key = env.tls_key.as_ref().or(file.dist.tls_key.as_ref());
    let ca = env.tls_ca.as_ref().or(file.dist.tls_ca.as_ref());
    match (cert.is_some(), key.is_some(), ca.is_some()) {
        (true, true, true) => Ok(()),
        (false, false, false) => {
            if file.dist.tls_verify.is_some() {
                Err(ConfigError::IncompleteTls)
            } else {
                Ok(())
            }
        }
        _ => Err(ConfigError::IncompleteTls),
    }
}

/// Resolve a concrete [`VmConfig`] by layering `vm_flags` > `cli` > `env` >
/// an optional unified `dreamvm.toml` (`resolved` + `manifest_dir`) > defaults,
/// validating distribution TLS completeness across `env` and `resolved`.
///
/// # Errors
///
/// Returns [`ConfigError::IncompleteTls`] when distribution TLS credentials are
/// only partially configured across `env` and `resolved`.
pub fn resolve_from_unified(
    cli: &CliOverrides,
    env: &EnvOverrides,
    resolved: Option<(&crate::config::unified::ResolvedDreamConfig, &Path)>,
    erlexec_tool_defaults: bool,
    fallback_log_level: Option<String>,
    vm_flags: &VmFlags,
) -> Result<VmConfig, ConfigError> {
    let mut file = match resolved {
        Some((res, dir)) => unified_resolved_to_dream_toml(res, dir),
        None => DreamToml::default(),
    };
    if erlexec_tool_defaults {
        file.boot.start_apps.clear();
        file.logging.level = None;
    }
    if cli.log_level.is_none() && env.log_level.is_none() && file.logging.level.is_none() {
        file.logging.level = fallback_log_level;
    }
    validate_tls_completeness(env, &file)?;
    Ok(resolve(cli, env, &file, vm_flags))
}

/// Resolve the layered sources into a concrete [`VmConfig`].
pub(crate) fn resolve(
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
    // The env rung's DREAMVM_NODE is already substituted in EnvOverrides::from_env;
    // the CLI and file rungs are substituted here at resolve time (sans-io:
    // DreamToml::parse does not read env vars).
    //
    // RELEASE_DISTRIBUTION=none disables distribution at the environment rung:
    // it beats DREAMVM_NODE and dreamvm.toml, but an explicit CLI node still wins.
    // The "name" and "sname" release values also select the hostname
    // qualification applied when the resolved node name is bare.
    let cli_node = subst_opt(cli.node.clone());
    let file_node = subst_opt(file.node.clone());
    // Each arm resolves the node and the domain its SOURCE selected, if any.
    // `None` means the source named a node without choosing an OTP flag form
    // (`dreamvm.toml`'s `node`, `DREAMVM_NODE`, or a CLI node that carried no
    // `-name`/`-sname`); the name itself then gets to decide before the default
    // applies. Sources that DID choose keep winning, unchanged.
    let (node, selected_mode) = match (&cli_node, env.release_distribution.as_deref()) {
        (Some(node), _) => (Some(node.clone()), cli.node_name_mode),
        (None, Some("none")) => (None, Some(defaults.node_name_mode)),
        (None, release_distribution) => (
            env.node.clone().or(file_node).or(defaults.node),
            match release_distribution {
                Some("name") => Some(NodeNameMode::Long),
                Some("sname") => Some(NodeNameMode::Short),
                None => None,
                Some(_) => Some(defaults.node_name_mode),
            },
        ),
    };
    // An unselected domain is derived from the resolved name, because a dotted
    // host part has only one domain OTP will run it under (see
    // `name_domain_forced_by`). Without this, `node = "n@127.0.0.1"` in
    // `dreamvm.toml` resolved to `shortnames` while the node ran a long name, and
    // `net_kernel:longnames/0` then contradicted the name in use -- which OTP
    // code reads and acts on. `peer:start/1` is the sharpest case: `name_arg/3`
    // (`lib/stdlib/src/peer.erl`) takes `net_kernel:longnames()` when the caller
    // passes no `longnames` option and emits `-sname` for `false`, so the child
    // was launched with a short name on a dotted host and could never connect
    // back to its long-named origin.
    let node_name_mode = selected_mode
        .or_else(|| node.as_deref().and_then(name_domain_forced_by))
        .unwrap_or(defaults.node_name_mode);
    let cookie = first_some([&cli.cookie, &env.cookie, &file.cookie]).or(defaults.cookie);

    // Code paths come only from dreamvm.toml (the file-level rung of ADR 0010);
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
    // Log format: env rung (`DREAMVM_LOG_FORMAT`) > file rung (`[logging] format`).
    // Accepted values: "text" (default), "json". DreamToml::parse validates
    // the file rung. EnvOverrides::from_env validates the environment rung.
    let log_format = pick(
        // cli has no format flag yet (deferred per scope doc); env and file only.
        [&None::<String>, &env.log_format, &file.logging.format],
        defaults.logging.format,
    );
    // Log file target: env rung (`DREAMVM_LOG_FILE`) > file rung (`[logging]
    // file`) > default (None = stderr). Mirrors `DREAMVM_LOG_FORMAT`. There is
    // no CLI rung yet (an operator routing to a file does it via env or
    // dreamvm.toml, consistent with `DREAMVM_LOG`).
    let log_file = env
        .log_file
        .clone()
        .or_else(|| file.logging.file.clone())
        .or(defaults.logging.file);
    // Rotation comes only from the file rung (`[logging] max_no_bytes` +
    // `max_no_files`): it is a deployment-tuning value, not an operator
    // runtime switch (the same stance ring_capacity takes). Both knobs must be
    // present and `> 0` to arm rotation. DreamToml::parse rejects partial and
    // zero-valued policies. A file target may come from DREAMVM_LOG_FILE, so the
    // policy is resolved independently from the target.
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
        // A zero budget turns dumps off, as `ERL_CRASH_DUMP_SECONDS=0` does.
        enabled: file.crashdump.enabled.unwrap_or(defaults.crashdump.enabled)
            && dump_seconds != Some(0),
        path: crashdump_path,
        dump_seconds,
        format: crashdump_format,
    };

    // Scheduler knobs: vm_flags takes highest precedence (CLI rung), then the
    // dreamvm.toml file rung. The signed `+S` values are retained until daemon
    // startup, where the host-relative zero and negative forms can be resolved.
    let file_scheduler_count = file.scheduler.schedulers.map(|n| n as i32);
    let file_dirty_cpu_count = file
        .scheduler
        .dirty_cpu_schedulers
        .and_then(|n| i32::try_from(n).ok());
    let scheduler = SchedulerConfig {
        schedulers: file.scheduler.schedulers.or(defaults.scheduler.schedulers),
        max_processes: vm_flags
            .max_processes
            .or(file.scheduler.max_processes)
            .or(defaults.scheduler.max_processes),
        max_atoms: vm_flags
            .atom_table_size
            .or(file.scheduler.max_atoms)
            .or(defaults.scheduler.max_atoms),
        max_ets_tables: vm_flags
            .max_tables
            .or(file.scheduler.max_ets_tables)
            .or(defaults.scheduler.max_ets_tables),
        max_ets_tables_quota: file
            .scheduler
            .max_ets_tables
            .or(defaults.scheduler.max_ets_tables_quota),
        max_ports: vm_flags
            .max_ports
            .map(|n| {
                n.clamp(1024, (1 << 27) - 1)
                    .next_power_of_two()
                    .min(1 << 27)
            })
            .or(file.scheduler.max_ports)
            .or(defaults.scheduler.max_ports),
        max_memory: file.scheduler.max_memory.or(defaults.scheduler.max_memory),
        async_threads: vm_flags
            .async_threads
            .or(file.scheduler.async_threads)
            .or(defaults.scheduler.async_threads),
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
        scheduler_percentages: vm_flags
            .scheduler_percentages
            .or(defaults.scheduler.scheduler_percentages),
        dirty_cpu_schedulers: vm_flags
            .dirty_cpu_schedulers
            .or(file_dirty_cpu_count)
            .or(defaults.scheduler.dirty_cpu_schedulers),
        dirty_cpu_schedulers_online: vm_flags
            .dirty_cpu_schedulers_online
            .or(defaults.scheduler.dirty_cpu_schedulers_online),
        dirty_cpu_percentages: vm_flags
            .dirty_cpu_percentages
            .or(defaults.scheduler.dirty_cpu_percentages),
        slice_reductions: cli
            .slice_reductions
            .or(env.slice_reductions)
            .or(file.scheduler.slice_reductions)
            .unwrap_or(defaults.scheduler.slice_reductions),
    };

    // TLS material layers `DREAMVM_TLS_{CERT,KEY,CA}` (env rung) over
    // `dreamvm.toml [node.tls]` (file rung). Callers validate all-or-nothing
    // completeness across the merged rungs via `validate_tls_completeness`.
    let dist_tls = match (
        env.tls_cert.clone().or_else(|| file.dist.tls_cert.clone()),
        env.tls_key.clone().or_else(|| file.dist.tls_key.clone()),
        env.tls_ca.clone().or_else(|| file.dist.tls_ca.clone()),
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
    // and the environment reader reject malformed addresses before they reach
    // here. Manually constructed overrides fall through when malformed.
    let epmd = cli
        .epmd_address
        .as_deref()
        .and_then(parse_epmd_address)
        .or_else(|| env.epmd_address.as_deref().and_then(parse_epmd_address))
        .or_else(|| file.dist.epmd.as_deref().and_then(parse_epmd_address))
        .or(defaults.dist.epmd);

    // EPMD mode precedence: CLI > env (DREAMVM_EPMD_MODE) > file
    // (`[dist] epmd_mode`) > default (Auto). The file value is validated in
    // `parse`; the environment reader and CLI report their own invalid values.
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
        // dreamvm.toml for a file pin).
        erl_dist_port: env.erl_dist_port.or(defaults.dist.erl_dist_port),
        // epmd_module is a vm.args-only knob (`-epmd_module` / `-kernel
        // epmd_module`) with no dreamvm.toml / env / CLI-flag rung, so it does not
        // flow through this precedence fold. The boot path projects it from the
        // parsed `VmArgs` via `resolve_epmd_module` and deposits the result
        // here -- the same split `report_unrecognized_vm_flags` uses. Default
        // (`None`) means the OTP default `erl_epmd`.
        epmd_module: defaults.dist.epmd_module.clone(),
    };

    // Seed nodes come only from dreamvm.toml (a deployment-topology concern, like
    // the code paths and TLS material -- no CLI/env rung).
    let cluster = ClusterConfig {
        seed_nodes: file.cluster.seed_nodes.clone(),
    };

    // Boot start_apps: file-only (no CLI/env rung -- a deployment-time
    // decision). CLI-supplied apps are appended + deduped later in the daemon.
    // ADR 0012: the `controller` knob is gone; OTP path is the only path.
    //
    // boot_mode: cli rung only (the `-mode` flag from erl_flags / vm.args).
    // There is no dreamvm.toml knob or env-var equivalent: this is a
    // release-script flag, not an operator file-config knob. Default: Interactive.
    let boot = BootConfig {
        start_apps: file.boot.start_apps.clone(),
        boot_mode: cli.boot_mode.unwrap_or_default(),
    };

    // Health probe: cli rung (`--healthz-addr`) > env rung (`DREAMVM_HEALTH_BIND`)
    // > file rung (`[health] enabled` or `[health] bind`).
    //
    // Bind-address precedence (highest first):
    //   cli (--healthz-addr) > env (DREAMVM_HEALTH_BIND) > file ([health] bind)
    //   > default (127.0.0.1:9090)
    //
    // Any valid address source implicitly enables the probe. The file and
    // process-environment readers reject malformed addresses. A manually
    // constructed override with an invalid address does not unexpectedly bind
    // the default port.
    let health = {
        let default_bind: SocketAddr = "127.0.0.1:9090".parse().expect("static default");
        let cli_bind: Option<SocketAddr> = cli.health_bind.as_deref().and_then(|s| s.parse().ok());
        let env_bind: Option<SocketAddr> = env.health_bind.as_deref().and_then(|s| s.parse().ok());
        let file_bind: Option<SocketAddr> =
            file.health.bind.as_deref().and_then(|s| s.parse().ok());
        // Enabled when any of: --healthz-addr set, DREAMVM_HEALTH_BIND set,
        // [health] bind set, or [health] enabled = true.
        let enabled = cli_bind.is_some()
            || env_bind.is_some()
            || file_bind.is_some()
            || file.health.enabled.unwrap_or(false);
        let bind = if enabled {
            Some(cli_bind.or(env_bind).or(file_bind).unwrap_or(default_bind))
        } else {
            None
        };
        HealthConfig { enabled, bind }
    };

    // Security: cookie_mode. Env rung beats file rung beats default (auto_mint).
    // The file value is validated at parse time (DreamToml::parse rejects
    // unrecognised strings); absent keys produce None and fall through to the
    // next rung. EnvOverrides::from_env reports unrecognized values.
    let cookie_mode = env
        .cookie_mode
        .or_else(|| {
            file.security
                .cookie_mode
                .as_deref()
                .and_then(CookieMode::parse_mode)
        })
        .unwrap_or_default();

    let release = ReleaseConfig {
        vsn: env.release_vsn.clone(),
        root: env.release_root.clone(),
        tmp: env.release_tmp.clone(),
        prog: env.release_prog.clone(),
    };

    VmConfig {
        node,
        node_name_mode,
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
        health,
        security: SecurityConfig { cookie_mode },
        release,
        native: NativeConfig {
            verified_against: file.native.verified_against.clone(),
        },
        dirty_io_schedulers: vm_flags
            .dirty_io_schedulers
            .or(file.scheduler.dirty_io_schedulers)
            .unwrap_or(defaults.dirty_io_schedulers),
        toolchain_otp_root: file.toolchain_otp_root.clone(),
        toolchain_elixir_root: file.toolchain_elixir_root.clone(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    // -- substitute_env_vars (#co-1) -----------------------------------------

    #[test]
    fn substitute_env_vars_replaces_known_var() {
        // HOME is exported in every normal test environment; a stripped
        // environment only changes which branch asserts, never skips it.
        let result = substitute_env_vars("prefix-${HOME}-suffix");
        match std::env::var("HOME") {
            Ok(home) => assert_eq!(result, format!("prefix-{home}-suffix")),
            Err(_) => assert_eq!(result, "prefix-${HOME}-suffix"),
        }
    }

    #[test]
    fn substitute_env_vars_known_var_produces_correct_value() {
        // PATH is exported in every normal test environment; a stripped
        // environment only changes which branch asserts, never skips it.
        let result = substitute_env_vars("before-${PATH}-after");
        match std::env::var("PATH") {
            Ok(path_val) => assert_eq!(result, format!("before-{path_val}-after")),
            Err(_) => assert_eq!(result, "before-${PATH}-after"),
        }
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
        assert_eq!(cfg.native, NativeConfig::default());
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
        assert_eq!(
            parsed.code.paths,
            ["lib/foo/ebin", "lib/bar/ebin"].map(PathBuf::from),
            "code paths parse in order"
        );
        assert_eq!(parsed.logging.level.as_deref(), Some("debug"));
        assert_eq!(parsed.logging.ring_capacity, Some(4096));
        assert_eq!(parsed.crashdump.enabled, Some(false));
        assert_eq!(
            parsed.crashdump.path,
            Some(PathBuf::from("/var/log/dream.dump"))
        );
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
    fn malformed_operator_values_are_reported_at_parse_time() {
        assert!(matches!(
            DreamToml::parse("[logging]\nlevel = \"verbose\"\n"),
            Err(ConfigError::BadLogLevel(value)) if value == "verbose"
        ));
        assert!(matches!(
            DreamToml::parse("[logging]\nformat = \"yaml\"\n"),
            Err(ConfigError::BadLogFormat(value)) if value == "yaml"
        ));
        assert!(matches!(
            DreamToml::parse("[logging]\nring_capacity = 0\n"),
            Err(ConfigError::BadRingCapacity)
        ));
        assert!(matches!(
            DreamToml::parse("[logging]\nring_capacity = 4000000000000000000\n"),
            Err(ConfigError::BadRingCapacity)
        ));
        assert!(
            DreamToml::parse(&format!(
                "[logging]\nring_capacity = {MAX_LOG_RING_CAPACITY}\n"
            ))
            .is_ok()
        );
        assert!(matches!(
            DreamToml::parse("[crashdump]\nformat = \"binary\"\n"),
            Err(ConfigError::BadCrashdumpFormat(value)) if value == "binary"
        ));
        assert!(matches!(
            DreamToml::parse("[health]\nbind = \"localhost\"\n"),
            Err(ConfigError::BadHealthAddress(value)) if value == "localhost"
        ));
        assert!(matches!(
            DreamToml::parse("[scheduler]\nschedulers = 0\n"),
            Err(ConfigError::BadSchedulerCount(0))
        ));
        assert!(matches!(
            DreamToml::parse("[scheduler]\nmax_processes = 1023\n"),
            Err(ConfigError::BadProcessLimit(1023))
        ));
    }

    #[test]
    fn retained_metadata_fields_still_parse_and_resolve() {
        let file = DreamToml::parse("[native.verified_against]\nmy_wrapper = \"1.2.3\"\n")
            .expect("valid metadata");
        let env = EnvOverrides {
            heart_command: Some("restart-dream".to_owned()),
            release_vsn: Some("2.0.0".to_owned()),
            release_root: Some("/srv/myapp".to_owned()),
            release_tmp: Some("/srv/myapp/tmp".to_owned()),
            release_prog: Some("myapp".to_owned()),
            ..EnvOverrides::default()
        };

        let config = resolve(&CliOverrides::default(), &env, &file, &VmFlags::default());

        assert_eq!(
            config.native.verified_against.get("my_wrapper"),
            Some(&"1.2.3".to_owned())
        );
        assert_eq!(config.heart_command.as_deref(), Some("restart-dream"));
        assert_eq!(config.release.vsn.as_deref(), Some("2.0.0"));
        assert_eq!(config.release.root.as_deref(), Some("/srv/myapp"));
        assert_eq!(config.release.tmp.as_deref(), Some("/srv/myapp/tmp"));
        assert_eq!(config.release.prog.as_deref(), Some("myapp"));

        assert!(matches!(
            DreamToml::parse("[native.verified_against]\nmy_wrapper = \"\"\n"),
            Err(ConfigError::BadVerifiedAgainst(_))
        ));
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

    // -- dist TLS configuration -----------------------------------------------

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
    fn no_dist_section_resolves_to_unconfigured_tls() {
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
            node_name_mode: Some(NodeNameMode::Long),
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
        assert_eq!(cfg.node_name_mode, NodeNameMode::Long);
        // cookie: no CLI -> env wins over file.
        assert_eq!(cfg.cookie.as_deref(), Some("env_cookie"));
    }

    #[test]
    fn release_distribution_selects_the_node_name_mode() {
        for (distribution, expected) in
            [("sname", NodeNameMode::Short), ("name", NodeNameMode::Long)]
        {
            let env = EnvOverrides {
                node: Some("release_node".into()),
                release_distribution: Some(distribution.into()),
                ..EnvOverrides::default()
            };
            let cfg = resolve(
                &CliOverrides::default(),
                &env,
                &DreamToml::default(),
                &VmFlags::default(),
            );
            assert_eq!(cfg.node.as_deref(), Some("release_node"));
            assert_eq!(cfg.node_name_mode, expected);
        }
    }

    /// A node name whose host part is dotted has exactly ONE domain OTP will
    /// run it under, so a source that supplies such a name has decided the
    /// domain even without naming a flag.
    ///
    /// `net_kernel:create_hostpart/2` rejects a dotted host under `shortnames`
    /// outright (`lists:member($., Host) -> {error,short}`), which surfaces as
    /// `Can't set short node name!` and `{error, badarg}`.
    ///
    /// Before this, `node = "n@127.0.0.1"` in `dreamvm.toml` resolved to
    /// `shortnames` while the node ran a long name, so `net_kernel:longnames/0`
    /// contradicted the name actually in use. OTP code reads that answer and
    /// acts on it: `peer:start/1`'s `name_arg/3` takes it when the caller passes
    /// no `longnames` option and emits `-sname` for `false`, launching a child
    /// that can never connect back to its long-named origin.
    #[test]
    fn an_unflagged_dotted_node_name_resolves_to_longnames() {
        for source in ["file", "env"] {
            let (env, file) = match source {
                "env" => (
                    EnvOverrides {
                        node: Some("n@127.0.0.1".into()),
                        ..EnvOverrides::default()
                    },
                    DreamToml::default(),
                ),
                _ => (
                    EnvOverrides::default(),
                    DreamToml {
                        node: Some("n@127.0.0.1".into()),
                        ..DreamToml::default()
                    },
                ),
            };
            let cfg = resolve(&CliOverrides::default(), &env, &file, &VmFlags::default());
            assert_eq!(cfg.node.as_deref(), Some("n@127.0.0.1"));
            assert_eq!(
                cfg.node_name_mode,
                NodeNameMode::Long,
                "a dotted host part from the {source} rung cannot be a shortnames node"
            );
        }
    }

    /// The converse is NOT decisive, so nothing else moves.
    ///
    /// A dotless explicit host is valid under both domains, and a bare name is
    /// qualified from the local hostname under both, so both keep the
    /// established `Short` default.
    #[test]
    fn an_unflagged_dotless_or_bare_node_name_keeps_the_short_default() {
        for name in ["n@myhost", "bare_name"] {
            let file = DreamToml {
                node: Some(name.into()),
                ..DreamToml::default()
            };
            let cfg = resolve(
                &CliOverrides::default(),
                &EnvOverrides::default(),
                &file,
                &VmFlags::default(),
            );
            assert_eq!(
                cfg.node_name_mode,
                NodeNameMode::Short,
                "{name} is valid under both domains and must keep the default"
            );
        }
    }

    /// Every source that DOES select a domain keeps winning over the
    /// derivation, including when it selects the domain the name cannot run
    /// under -- reproducing a configuration OTP would also reject beats
    /// silently repairing it. The pair it produces is the one
    /// [`node_name_contradicts_domain`] then refuses, so the reproduction
    /// carries the rejection with it.
    #[test]
    fn an_explicitly_selected_domain_still_wins_over_a_dotted_name() {
        // `-sname` / `--sname` through the CLI rung.
        let cli = CliOverrides {
            node: Some("n@127.0.0.1".into()),
            node_name_mode: Some(NodeNameMode::Short),
            ..CliOverrides::default()
        };
        let cfg = resolve(
            &cli,
            &EnvOverrides::default(),
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert_eq!(cfg.node_name_mode, NodeNameMode::Short);

        // `RELEASE_DISTRIBUTION=sname` through the environment rung.
        let env = EnvOverrides {
            node: Some("n@127.0.0.1".into()),
            release_distribution: Some("sname".into()),
            ..EnvOverrides::default()
        };
        let cfg = resolve(
            &CliOverrides::default(),
            &env,
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert_eq!(cfg.node_name_mode, NodeNameMode::Short);

        // `--name` still selects long names for a name the rule would not force.
        let cli = CliOverrides {
            node: Some("n@myhost".into()),
            node_name_mode: Some(NodeNameMode::Long),
            ..CliOverrides::default()
        };
        let cfg = resolve(
            &cli,
            &EnvOverrides::default(),
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert_eq!(cfg.node_name_mode, NodeNameMode::Long);
        assert!(
            !node_name_contradicts_domain("n@myhost", NodeNameMode::Long),
            "a dotless host under longnames is what `erl -name n@bare` boots"
        );
        assert!(node_name_contradicts_domain(
            "n@127.0.0.1",
            NodeNameMode::Short
        ));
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

    // [logging] file target + rotation (DREAMVM_LOG_FILE residuals)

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
        // env > file, mirroring DREAMVM_LOG / DREAMVM_LOG_FORMAT precedence.
        let file = DreamToml::parse("[logging]\nfile = \"/etc/dream/file.log\"\n").unwrap();
        let env = EnvOverrides {
            log_file: Some(PathBuf::from("/run/dream/env.log")),
            ..EnvOverrides::default()
        };
        let cfg = resolve(&CliOverrides::default(), &env, &file, &VmFlags::default());
        assert_eq!(cfg.logging.file, Some(PathBuf::from("/run/dream/env.log")));
    }

    #[test]
    fn log_file_default_is_none_stderr() {
        let cfg = resolve(
            &CliOverrides::default(),
            &EnvOverrides::default(),
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert_eq!(cfg.logging.file, None, "no file rung -> stderr");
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
    fn incomplete_or_zero_rotation_is_an_error() {
        assert!(matches!(
            DreamToml::parse("[logging]\nmax_no_bytes = 1048576\n"),
            Err(ConfigError::BadLogRotation)
        ));
        assert!(matches!(
            DreamToml::parse("[logging]\nmax_no_bytes = 0\nmax_no_files = 5\n"),
            Err(ConfigError::BadLogRotation)
        ));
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
        // DREAMVM_NODE is set: the mix release script explicitly opted out of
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

    #[test]
    fn explicit_cli_node_beats_release_distribution_none() {
        let cli = CliOverrides {
            node: Some("explicit@host".to_owned()),
            ..CliOverrides::default()
        };
        let env = EnvOverrides {
            node: Some("release@host".to_owned()),
            release_distribution: Some("none".to_owned()),
            ..EnvOverrides::default()
        };
        let cfg = resolve(&cli, &env, &DreamToml::default(), &VmFlags::default());
        assert_eq!(cfg.node.as_deref(), Some("explicit@host"));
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
    fn health_bind_file_implies_enabled() {
        for enabled in ["", "enabled = false\n"] {
            let file = DreamToml::parse(&format!("[health]\n{enabled}bind = \"127.0.0.1:9092\"\n"))
                .unwrap();
            let cfg = resolve(
                &CliOverrides::default(),
                &EnvOverrides::default(),
                &file,
                &VmFlags::default(),
            );
            assert!(cfg.health.enabled);
            assert_eq!(
                cfg.health.bind,
                Some("127.0.0.1:9092".parse::<SocketAddr>().unwrap())
            );
        }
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
        assert!(cfg.health.enabled, "DREAMVM_HEALTH_BIND implies enabled");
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
            "env DREAMVM_HEALTH_BIND must beat the file bind"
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
            "--healthz-addr (CLI) must beat DREAMVM_HEALTH_BIND and [health] bind"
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
        // A malformed DREAMVM_HEALTH_BIND must not crash the daemon; it is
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
    fn malformed_manual_health_override_does_not_enable_default_listener() {
        let env = EnvOverrides {
            health_bind: Some("not-an-address".to_owned()),
            ..EnvOverrides::default()
        };
        let cfg = resolve(
            &CliOverrides::default(),
            &env,
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert_eq!(cfg.health, HealthConfig::default());
    }

    #[test]
    fn environment_cookie_preserves_empty_values_and_precedence() {
        let file = DreamToml::parse("cookie = \"file_cookie\"\n").unwrap();
        for (primary, fallback, expected) in [
            (None, None, None),
            (Some(""), Some("fallback"), Some("")),
            (None, Some(""), Some("")),
            (Some("primary"), Some(""), Some("primary")),
        ] {
            let mut values = BTreeMap::new();
            if let Some(value) = primary {
                values.insert("DREAMVM_COOKIE", OsString::from(value));
            }
            if let Some(value) = fallback {
                values.insert("ERL_COOKIE", OsString::from(value));
            }
            let env = EnvOverrides::from_env_with(|name| values.get(name).cloned()).unwrap();
            assert_eq!(env.cookie.as_deref(), expected);
            let resolved = resolve(&CliOverrides::default(), &env, &file, &VmFlags::default());
            assert_eq!(resolved.cookie.as_deref(), expected.or(Some("file_cookie")));
        }
    }

    #[test]
    fn environment_reader_accepts_raw_ipv6_epmd_address_and_port_override() {
        for (host, port, expected) in [
            ("::1", None, "[::1]:4369"),
            ("::1", Some("4370"), "[::1]:4370"),
            ("127.0.0.1", Some("4370"), "127.0.0.1:4370"),
        ] {
            let mut values = BTreeMap::from([("ERL_EPMD_ADDRESS", OsString::from(host))]);
            if let Some(port) = port {
                values.insert("ERL_EPMD_PORT", OsString::from(port));
            }
            let env = EnvOverrides::from_env_with(|name| values.get(name).cloned()).unwrap();
            assert_eq!(env.epmd_address.as_deref(), Some(expected));
        }
    }

    #[test]
    fn environment_reader_rejects_malformed_recognized_values() {
        let values = BTreeMap::from([("DREAMVM_LOG_FORMAT", OsString::from("yaml"))]);
        let error = EnvOverrides::from_env_with(|name| values.get(name).cloned()).unwrap_err();
        assert!(matches!(
            error,
            ConfigError::BadEnvironmentValue {
                variable: "DREAMVM_LOG_FORMAT",
                ..
            }
        ));

        let values = BTreeMap::from([("DREAMVM_HEALTH_BIND", OsString::from("missing-port"))]);
        let error = EnvOverrides::from_env_with(|name| values.get(name).cloned()).unwrap_err();
        assert!(matches!(
            error,
            ConfigError::BadEnvironmentValue {
                variable: "DREAMVM_HEALTH_BIND",
                ..
            }
        ));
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
        // vm.args +P (CLI rung) wins over dreamvm.toml [scheduler] max_processes.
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

    #[test]
    fn slice_reductions_resolves_cli_env_file_defaults_and_rejects_invalid() {
        assert_eq!(
            SlicePolicyConfig::default(),
            SlicePolicyConfig::Preemptive(NonZeroU32::new(4000).unwrap())
        );
        assert!(SlicePolicyConfig::parse("0").is_err());
        assert!(SlicePolicyConfig::parse("-1").is_err());
        assert!(SlicePolicyConfig::parse("never").is_err());
        assert_eq!(
            SlicePolicyConfig::parse("cooperative").unwrap(),
            SlicePolicyConfig::Cooperative
        );

        let env = EnvOverrides::from_env_with(|k| {
            (k == "DREAMVM_SLICE_REDUCTIONS").then(|| OsString::from("cooperative"))
        })
        .unwrap();
        let cfg = resolve(
            &CliOverrides::default(),
            &env,
            &DreamToml::default(),
            &VmFlags::default(),
        );
        assert_eq!(
            cfg.scheduler.slice_reductions,
            SlicePolicyConfig::Cooperative
        );

        let cli = CliOverrides {
            slice_reductions: Some(SlicePolicyConfig::Preemptive(NonZeroU32::new(500).unwrap())),
            ..CliOverrides::default()
        };
        let cfg_cli = resolve(&cli, &env, &DreamToml::default(), &VmFlags::default());
        assert_eq!(
            cfg_cli.scheduler.slice_reductions,
            SlicePolicyConfig::Preemptive(NonZeroU32::new(500).unwrap())
        );
    }

    #[test]
    fn vm_config_types_redact_cookies_in_debug_and_env_errors() {
        let secret = "super-secret-vm-cookie";
        let toml = DreamToml {
            cookie: Some(secret.to_owned()),
            ..DreamToml::default()
        };
        let env = EnvOverrides {
            cookie: Some(secret.to_owned()),
            ..EnvOverrides::default()
        };
        let cli = CliOverrides {
            cookie: Some(secret.to_owned()),
            ..CliOverrides::default()
        };
        let cfg = resolve(&cli, &env, &toml, &VmFlags::default());

        for (label, dbg) in [
            ("DreamToml", format!("{toml:?}")),
            ("EnvOverrides", format!("{env:?}")),
            ("CliOverrides", format!("{cli:?}")),
            ("VmConfig", format!("{cfg:?}")),
        ] {
            assert!(!dbg.contains(secret), "{label} leaked cookie: {dbg}");
            assert!(
                dbg.contains("cookie: Some(\"<redacted>\")"),
                "{label} missing redaction marker: {dbg}"
            );
        }

        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            let mut bad_bytes = b"secret-bad-utf8-cookie-".to_vec();
            bad_bytes.push(0xFF);
            for var in ["DREAMVM_COOKIE", "ERL_COOKIE"] {
                let err = EnvOverrides::from_env_with(|k| {
                    (k == var).then(|| OsString::from_vec(bad_bytes.clone()))
                })
                .expect_err("non-UTF-8 cookie env var must fail");
                let disp = format!("{err}");
                let dbg = format!("{err:?}");
                assert!(!disp.contains("secret-bad-utf8-cookie"), "{disp}");
                assert!(!dbg.contains("secret-bad-utf8-cookie"), "{dbg}");
                assert!(disp.contains("<redacted>"), "{disp}");
            }
        }
    }
}
