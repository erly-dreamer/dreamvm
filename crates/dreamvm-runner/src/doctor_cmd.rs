//! `dreamvm doctor`: runtime and local configuration checks.
//!
//! Runs a battery of environment checks and prints `PASS` / `FAIL` with a
//! one-line reason for each. Exits non-zero if any check fails. `--compat`
//! prints the compatibility report instead and runs no checks.
//!
//! Checks:
//! 1. The selected runtime profile and its validated embedded archives.
//! 2. `DREAMVM_OTP_ROOT` / `DREAMVM_ELIXIR_ROOT` runtime overrides, when set:
//!    each must have the expected `ebin` directory layout.
//! 3. Stock or assembled-executable build provenance.
//! 4. EPMD available: external reachable at the configured / default
//!    `127.0.0.1:4369`, or DREAM embeds its own on boot (`--epmd-mode`).
//! 5. The default cookie files are valid, or DREAM can create one on first
//!    distributed boot.
//! 6. Service-name lookup configuration: `nsswitch.conf` and `/etc/services`
//!    inspected statically (required for `getservbyname(3)` in `inet` BIFs).
//! 7. The checkout development toolchain, only when `--mise-toml` requests it.

use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::time::Duration;

use clap::Args;

/// Arguments for `dreamvm doctor`.
#[derive(Args, Debug)]
pub struct DoctorArgs {
    /// EPMD daemon address to probe (default: `127.0.0.1:4369`).
    ///
    /// Override when EPMD is on a non-standard port (e.g. `127.0.0.1:14369`
    /// for a parallel test cluster, or the value of `ERL_EPMD_PORT`).
    #[arg(
        long = "epmd-address",
        value_name = "IP:PORT",
        default_value = "127.0.0.1:4369"
    )]
    pub epmd_address: String,
    /// Also check the source-development toolchain pinned by this `mise.toml`.
    ///
    /// This is an explicit development check. Embedded and assembled
    /// executables do not need `mise.toml` or an external `erl` at runtime.
    #[arg(long = "mise-toml", value_name = "FILE")]
    pub mise_toml: Option<PathBuf>,
    /// Print the build-embedded OTP/Elixir/Gleam compatibility report,
    /// BIF/module matrix counts, the runtime capabilities compiled into this
    /// executable, and architectural boundaries (`dreamvm:compat_report/0`).
    /// Prints only the report: the health checks and their options do not
    /// apply.
    #[arg(long = "compat", conflicts_with_all = ["epmd_address", "mise_toml"])]
    pub compat: bool,
    /// Emit machine-readable JSON instead of human-readable text.
    #[arg(long = "json")]
    pub json: bool,
}

/// One health check result.
#[derive(serde::Serialize)]
struct Check {
    name: &'static str,
    pass: bool,
    reason: String,
}

#[derive(serde::Serialize)]
struct JsonDoctorHealthReport<'a> {
    ok: bool,
    checks: &'a [Check],
}

#[derive(serde::Serialize)]
struct JsonCompatReport<'a> {
    toolchain: JsonToolchainPins<'a>,
    matrix: JsonMatrixCounts,
    capabilities: JsonRuntimeCapabilities<'a>,
    boundaries: JsonArchitecturalBoundaries<'a>,
}

#[derive(serde::Serialize)]
struct JsonToolchainPins<'a> {
    dreamvm_version: &'a str,
    otp_release: &'a str,
    erts_version: &'a str,
    elixir_version: &'a str,
    gleam_version: &'a str,
    rebar3_version: &'a str,
    rust_toolchain: &'a str,
}

#[derive(serde::Serialize)]
struct JsonMatrixCounts {
    documented_modules: usize,
    faithful_or_partial_modules: usize,
    auto_loaded_modules: usize,
    internal_or_unimplemented_modules: usize,
    registered_native_bifs: usize,
    native_bif_modules: usize,
    dreamvm_extension_bifs: usize,
}

#[derive(serde::Serialize)]
struct JsonRuntimeCapabilities<'a> {
    jit: bool,
    aot: bool,
    distribution: bool,
    rustler: bool,
    native_processes: bool,
    c_openssl: bool,
    pcre2: bool,
    runtime_profile: &'a str,
}

#[derive(serde::Serialize)]
struct JsonArchitecturalBoundaries<'a> {
    c_nif_dlopen: bool,
    erl_ddll_dlopen: bool,
    hostile_tenant_in_process_sandbox: bool,
    small_integer_bits: u8,
    bucket2_unspecified_orderings: &'a [&'a str],
    compat_matrix_doc: &'a str,
    parity_gaps_doc: &'a str,
}

impl Check {
    fn pass(name: &'static str, msg: impl Into<String>) -> Self {
        Self {
            name,
            pass: true,
            reason: msg.into(),
        }
    }
    fn fail(name: &'static str, msg: impl Into<String>) -> Self {
        Self {
            name,
            pass: false,
            reason: msg.into(),
        }
    }
}

fn runtime_profile_label(profile: dreamvm_core_code::RuntimeProfile) -> &'static str {
    match profile {
        dreamvm_core_code::RuntimeProfile::Minimal => "minimal",
        dreamvm_core_code::RuntimeProfile::Otp => "otp",
        dreamvm_core_code::RuntimeProfile::Elixir => "elixir",
    }
}

fn build_cli_compat_report(
    bundle: &dreamvm_core_code::RuntimeBundle,
) -> dreamvm_host_runtime::compat_report::CompatReport {
    let _ = dreamvm_host_runtime::core_vm::retain_core_bif_registrations()
        + dreamvm_host_runtime::compat_report::retain_host_bif_registrations();
    let native_target = cfg!(any(target_arch = "x86_64", target_arch = "aarch64"));
    dreamvm_host_runtime::compat_report::CompatReport::with_capabilities(
        dreamvm_host_runtime::compat_report::RuntimeCapabilities {
            jit: cfg!(feature = "jit") && native_target,
            aot: cfg!(feature = "aot") && native_target,
            distribution: cfg!(feature = "distribution"),
            rustler: cfg!(feature = "rustler-compat"),
            native_processes: cfg!(feature = "actors"),
            c_openssl: cfg!(feature = "c-openssl"),
            pcre2: cfg!(feature = "beam-core"),
            runtime_profile: runtime_profile_label(bundle.profile()).to_owned(),
        },
    )
}

fn format_compat_report_human(
    report: &dreamvm_host_runtime::compat_report::CompatReport,
) -> String {
    use std::fmt::Write as _;
    let mut s = String::with_capacity(1024);
    let _ = writeln!(
        s,
        "DREAM compatibility report (dreamvm {})",
        report.toolchain.dreamvm_version
    );
    let _ = writeln!(s, "Toolchain pins:");
    let _ = writeln!(
        s,
        "  OTP release:                     {} (erts-{})",
        report.toolchain.otp_release, report.toolchain.erts_version
    );
    let _ = writeln!(
        s,
        "  Elixir:                          {}",
        report.toolchain.elixir_version
    );
    let _ = writeln!(
        s,
        "  Gleam:                           {}",
        report.toolchain.gleam_version
    );
    let _ = writeln!(
        s,
        "  rebar3:                          {}",
        report.toolchain.rebar3_version
    );
    let _ = writeln!(
        s,
        "  Rust toolchain:                  {}",
        report.toolchain.rust_toolchain
    );
    let _ = writeln!(s, "Runtime capabilities:");
    let _ = writeln!(
        s,
        "  runtime_profile:                 {}",
        report.capabilities.runtime_profile
    );
    let _ = writeln!(
        s,
        "  jit:                             {}",
        report.capabilities.jit
    );
    let _ = writeln!(
        s,
        "  aot:                             {}",
        report.capabilities.aot
    );
    let _ = writeln!(
        s,
        "  distribution:                    {}",
        report.capabilities.distribution
    );
    let _ = writeln!(
        s,
        "  rustler:                         {}",
        report.capabilities.rustler
    );
    let _ = writeln!(
        s,
        "  native_processes:                {}",
        report.capabilities.native_processes
    );
    let _ = writeln!(
        s,
        "  c_openssl:                       {}",
        report.capabilities.c_openssl
    );
    let _ = writeln!(
        s,
        "  pcre2:                           {}",
        report.capabilities.pcre2
    );
    let _ = writeln!(s, "Compatibility matrix & BIF surface:");
    let _ = writeln!(
        s,
        "  documented_modules:              {}",
        report.matrix.documented_modules
    );
    let _ = writeln!(
        s,
        "  faithful_or_partial_modules:     {}",
        report.matrix.faithful_or_partial_modules
    );
    let _ = writeln!(
        s,
        "  auto_loaded_modules:             {}",
        report.matrix.auto_loaded_modules
    );
    let _ = writeln!(
        s,
        "  internal_or_unimplemented:       {}",
        report.matrix.internal_or_unimplemented_modules
    );
    let _ = writeln!(
        s,
        "  registered_native_bifs:          {}",
        report.matrix.registered_native_bifs
    );
    let _ = writeln!(
        s,
        "  native_bif_modules:              {}",
        report.matrix.native_bif_modules
    );
    let _ = writeln!(
        s,
        "  dreamvm_extension_bifs:          {}",
        report.matrix.dreamvm_extension_bifs
    );
    let _ = writeln!(s, "Architectural boundaries:");
    let _ = writeln!(
        s,
        "  c_nif_dlopen:                    {} (no C ErlNifEnv .so loading; link Rust via dreamvm or rustler)",
        report.boundaries.c_nif_dlopen
    );
    let _ = writeln!(
        s,
        "  erl_ddll_dlopen:                 {}",
        report.boundaries.erl_ddll_dlopen
    );
    let _ = writeln!(
        s,
        "  hostile_tenant_in_process:       {}",
        report.boundaries.hostile_tenant_in_process_sandbox
    );
    let _ = writeln!(
        s,
        "  small_integer_bits:              {}",
        report.boundaries.small_integer_bits
    );
    let _ = writeln!(
        s,
        "  unspecified_orderings:           {}",
        report.boundaries.bucket2_unspecified_orderings.join(", ")
    );
    let _ = writeln!(
        s,
        "  compat_matrix_doc:               {}",
        report.boundaries.compat_matrix_doc
    );
    let _ = writeln!(
        s,
        "  parity_gaps_doc:                 {}",
        report.boundaries.parity_gaps_doc
    );
    s
}

fn format_compat_report_json(report: &dreamvm_host_runtime::compat_report::CompatReport) -> String {
    let payload = JsonCompatReport {
        toolchain: JsonToolchainPins {
            dreamvm_version: report.toolchain.dreamvm_version,
            otp_release: report.toolchain.otp_release,
            erts_version: report.toolchain.erts_version,
            elixir_version: report.toolchain.elixir_version,
            gleam_version: report.toolchain.gleam_version,
            rebar3_version: report.toolchain.rebar3_version,
            rust_toolchain: report.toolchain.rust_toolchain,
        },
        matrix: JsonMatrixCounts {
            documented_modules: report.matrix.documented_modules,
            faithful_or_partial_modules: report.matrix.faithful_or_partial_modules,
            auto_loaded_modules: report.matrix.auto_loaded_modules,
            internal_or_unimplemented_modules: report.matrix.internal_or_unimplemented_modules,
            registered_native_bifs: report.matrix.registered_native_bifs,
            native_bif_modules: report.matrix.native_bif_modules,
            dreamvm_extension_bifs: report.matrix.dreamvm_extension_bifs,
        },
        capabilities: JsonRuntimeCapabilities {
            jit: report.capabilities.jit,
            aot: report.capabilities.aot,
            distribution: report.capabilities.distribution,
            rustler: report.capabilities.rustler,
            native_processes: report.capabilities.native_processes,
            c_openssl: report.capabilities.c_openssl,
            pcre2: report.capabilities.pcre2,
            runtime_profile: &report.capabilities.runtime_profile,
        },
        boundaries: JsonArchitecturalBoundaries {
            c_nif_dlopen: report.boundaries.c_nif_dlopen,
            erl_ddll_dlopen: report.boundaries.erl_ddll_dlopen,
            hostile_tenant_in_process_sandbox: report.boundaries.hostile_tenant_in_process_sandbox,
            small_integer_bits: report.boundaries.small_integer_bits,
            bucket2_unspecified_orderings: report.boundaries.bucket2_unspecified_orderings,
            compat_matrix_doc: report.boundaries.compat_matrix_doc,
            parity_gaps_doc: report.boundaries.parity_gaps_doc,
        },
    };
    let mut s = serde_json::to_string_pretty(&payload).expect("serialize compat report JSON");
    s.push('\n');
    s
}

/// Run all doctor checks, or print the `--compat` compatibility report.
///
/// Exit status: for the checks, success when every check passes and failure
/// when any fails; for `--compat`, success once the report is written. Either
/// mode fails when stdout rejects the report with an error other than a
/// closed pipe.
///
/// # Panics
///
/// Panics only if serializing the static doctor JSON report struct fails.
pub fn run(args: DoctorArgs, bundle: &dreamvm_core_code::RuntimeBundle) -> std::process::ExitCode {
    if args.compat {
        let report = build_cli_compat_report(bundle);
        let rendered = if args.json {
            format_compat_report_json(&report)
        } else {
            format_compat_report_human(&report)
        };
        if let Err(error) = crate::write_stdout_report(rendered.as_bytes()) {
            eprintln!("error: cannot write doctor compat report to stdout: {error}");
            return std::process::ExitCode::FAILURE;
        }
        return std::process::ExitCode::SUCCESS;
    }

    let checks = vec![
        check_runtime_profile(bundle),
        check_runtime_overrides(),
        check_build_provenance(bundle, dreamvm_resources::build_info()),
        check_epmd(&args.epmd_address),
        check_cookie_file(),
        check_etc_services(),
        check_development_toolchain(args.mise_toml.as_deref()),
    ];

    let any_fail = checks.iter().any(|c| !c.pass);
    let rendered = if args.json {
        let payload = JsonDoctorHealthReport {
            ok: !any_fail,
            checks: &checks,
        };
        let mut rendered =
            serde_json::to_string_pretty(&payload).expect("serialize doctor health JSON");
        rendered.push('\n');
        rendered
    } else {
        format_checks_human(&checks)
    };
    if let Err(error) = crate::write_stdout_report(rendered.as_bytes()) {
        eprintln!("error: cannot write doctor report to stdout: {error}");
        return std::process::ExitCode::FAILURE;
    }

    if any_fail {
        std::process::ExitCode::FAILURE
    } else {
        std::process::ExitCode::SUCCESS
    }
}

fn format_checks_human(checks: &[Check]) -> String {
    use std::fmt::Write as _;
    let mut s = String::new();
    for c in checks {
        let status = if c.pass { "PASS" } else { "FAIL" };
        let _ = writeln!(s, "{status:4}  {}: {}", c.name, c.reason);
    }
    s
}

// ---------------------------------------------------------------------------
// Individual checks
// ---------------------------------------------------------------------------

fn check_runtime_profile(bundle: &dreamvm_core_code::RuntimeBundle) -> Check {
    use dreamvm_core_code::RuntimeProfile;

    match bundle.profile() {
        RuntimeProfile::Minimal => Check::pass(
            "runtime profile",
            "minimal; no OTP or Elixir runtime archive selected",
        ),
        RuntimeProfile::Otp => {
            let app_count = bundle
                .otp_archive()
                .map(|archive| archive.lib_ebin_dirs().len())
                .unwrap_or_default();
            Check::pass(
                "runtime profile",
                format!("otp; validated embedded OTP archive ({app_count} application ebins)"),
            )
        }
        RuntimeProfile::Elixir => {
            let otp_apps = bundle
                .otp_archive()
                .map(|archive| archive.lib_ebin_dirs().len())
                .unwrap_or_default();
            let elixir_apps = bundle
                .elixir_archive()
                .map(|archive| archive.lib_ebin_dirs().len())
                .unwrap_or_default();
            Check::pass(
                "runtime profile",
                format!(
                    "elixir; validated embedded OTP and Elixir archives \
                     ({otp_apps} OTP and {elixir_apps} Elixir application ebins)"
                ),
            )
        }
    }
}

fn check_runtime_overrides() -> Check {
    let otp = std::env::var_os("DREAMVM_OTP_ROOT").map(PathBuf::from);
    let elixir = std::env::var_os("DREAMVM_ELIXIR_ROOT").map(PathBuf::from);
    check_runtime_override_paths(otp.as_deref(), elixir.as_deref())
}

fn check_runtime_override_paths(
    otp: Option<&std::path::Path>,
    elixir: Option<&std::path::Path>,
) -> Check {
    if otp.is_none() && elixir.is_none() {
        return Check::pass(
            "runtime overrides",
            "none; using the executable's selected runtime profile",
        );
    }

    let mut selected = Vec::new();
    if let Some(root) = otp {
        let lib = root.join("lib");
        let ebin_count = std::fs::read_dir(&lib)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|entry| entry.path().join("ebin"))
            .filter(|path| path.is_dir())
            .count();
        if ebin_count == 0 {
            return Check::fail(
                "runtime overrides",
                format!(
                    "DREAMVM_OTP_ROOT={} has no lib/*/ebin runtime tree",
                    root.display()
                ),
            );
        }
        selected.push(format!(
            "OTP {} ({ebin_count} application ebins)",
            root.display()
        ));
    }

    if let Some(root) = elixir {
        if !root.join("lib/elixir/ebin").is_dir() {
            return Check::fail(
                "runtime overrides",
                format!(
                    "DREAMVM_ELIXIR_ROOT={} has no lib/elixir/ebin runtime tree",
                    root.display()
                ),
            );
        }
        selected.push(format!("Elixir {}", root.display()));
    }

    Check::pass(
        "runtime overrides",
        format!(
            "explicit on-disk override(s) with the expected ebin layout: {}",
            selected.join(", ")
        ),
    )
}

fn check_build_provenance(
    bundle: &dreamvm_core_code::RuntimeBundle,
    build_info: Option<&dreamvm_resources::BuildInfo>,
) -> Check {
    let Some(build_info) = build_info else {
        return Check::pass("build provenance", "no `dreamvm build` provenance stamp");
    };

    if build_info.runtime_profile != bundle.profile().as_str() {
        return Check::fail(
            "build provenance",
            format!(
                "stamp declares profile {:?}, but the executable selected {:?}",
                build_info.runtime_profile,
                bundle.profile().as_str()
            ),
        );
    }

    // Metadata provenance, not a byte-level verification: both sides carry
    // the digest recorded when the executable was assembled
    // (`EmbeddedArchive::sha256`), so agreement proves the stamp describes the
    // archive this executable was built to carry. The embedded bytes are not
    // re-hashed here.
    let otp_archive_sha256 = bundle.otp_archive().map(|archive| archive.sha256());
    if build_info.otp_archive_sha256.as_deref() != otp_archive_sha256.as_deref() {
        return Check::fail(
            "build provenance",
            "stamped OTP archive digest does not match the embedded archive's recorded digest",
        );
    }
    let elixir_archive_sha256 = bundle.elixir_archive().map(|archive| archive.sha256());
    if build_info.elixir_archive_sha256.as_deref() != elixir_archive_sha256.as_deref() {
        return Check::fail(
            "build provenance",
            "stamped Elixir archive digest does not match the embedded archive's recorded digest",
        );
    }

    // Identity check: name and version, the fields the bundled application
    // archives expose. The stamp's per-application `sha256` fields are report
    // metadata only; the bundle surface has no per-app digest to compare
    // them against.
    let bundled_apps = bundle.applications().applications();
    let app_identity_matches = build_info.applications.len() == bundled_apps.len()
        && build_info
            .applications
            .iter()
            .zip(bundled_apps)
            .all(|(stamped, bundled)| {
                stamped.name == bundled.name() && stamped.version == bundled.version()
            });
    if !app_identity_matches {
        return Check::fail(
            "build provenance",
            "stamped application identities do not match the validated runtime bundle",
        );
    }

    // The bundle digest hashes the stamped application rows at build time and
    // the runtime bundle keeps no digest of its own, so this side can only
    // check that the stamp carries a well-formed one when applications exist.
    let bundle_digest = match application_bundle_digest(
        build_info.application_bundle_sha256.as_deref(),
        bundled_apps.len(),
    ) {
        Ok(digest) => digest,
        Err(reason) => return Check::fail("build provenance", reason),
    };

    // The target, manifest, lockfile and native-crate fields have nothing in
    // the bundle to compare against; they are reported as the stamp records
    // them.
    Check::pass(
        "build provenance",
        format!(
            "assembled executable; profile, {} and {} application(s) match \
             the stamp; stamp also records target {}, manifest {}, lockfile {}, \
             {} native crate(s){}",
            runtime_archive_summary(
                otp_archive_sha256.as_deref(),
                elixir_archive_sha256.as_deref()
            ),
            bundled_apps.len(),
            build_info.rust_target,
            abbreviated_hash(&build_info.manifest_sha256),
            abbreviated_hash(&build_info.lockfile_sha256),
            build_info.natives.len(),
            bundle_digest.map_or_else(String::new, |digest| format!(
                "; application bundle digest {} is as stamped, not re-verified",
                abbreviated_hash(digest)
            )),
        ),
    )
}

/// The stamp's application bundle digest when the executable bundles
/// applications: it must be absent for none and a SHA-256 hex digest otherwise.
fn application_bundle_digest(
    stamped: Option<&str>,
    applications: usize,
) -> Result<Option<&str>, String> {
    match (stamped, applications) {
        (None, 0) => Ok(None),
        (Some(_), 0) | (None, _) => Err(
            "application bundle hash presence does not match the bundled applications".to_owned(),
        ),
        (Some(digest), _) => {
            let well_formed = digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit());
            if well_formed {
                Ok(Some(digest))
            } else {
                Err("stamped application bundle digest is not a SHA-256 hex digest".to_owned())
            }
        }
    }
}

fn runtime_archive_summary(otp: Option<&str>, elixir: Option<&str>) -> String {
    match (otp, elixir) {
        (None, None) => "no runtime archives".to_string(),
        (Some(otp), None) => format!("OTP archive {}", abbreviated_hash(otp)),
        (Some(otp), Some(elixir)) => format!(
            "OTP archive {}, Elixir archive {}",
            abbreviated_hash(otp),
            abbreviated_hash(elixir)
        ),
        (None, Some(elixir)) => format!("Elixir archive {} without OTP", abbreviated_hash(elixir)),
    }
}

fn abbreviated_hash(hash: &str) -> &str {
    hash.get(..12).unwrap_or(hash)
}

/// EPMD available (embedded or external).
///
/// Attempts a TCP connect to the EPMD address with a 2-second timeout.
/// A successful TCP connect means an external EPMD is up and accepting
/// connections; we do not send the NAMES_REQ so no auth or protocol version
/// matters.
///
/// A DREAM daemon self-hosts EPMD by default (`--epmd-mode auto`):
/// when no external EPMD answers at the address, the first node binds its own
/// in-process EPMD daemon -- mirroring OTP `erl`'s first-node-starts-epmd
/// behaviour. So an unreachable external EPMD is not a FAIL: DREAM will embed
/// one. The check reports which path applies (external reachable, or
/// embedded-on-boot) and only FAILs on a malformed address.
///
/// OTP reference: `lib/kernel/src/erl_epmd.erl` -- connects to `{EpmdHost, EpmdPort}`
/// for every node registration / lookup; `erts/etc/common/erlexec.c` --
/// `erl` starts `epmd -daemon` on first node when none is running.
fn check_epmd(addr_str: &str) -> Check {
    let addr: SocketAddr = match addr_str.parse() {
        Ok(a) => a,
        Err(e) => {
            return Check::fail("EPMD available", format!("bad address {addr_str:?}: {e}"));
        }
    };

    match TcpStream::connect_timeout(&addr, Duration::from_secs(2)) {
        Ok(_) => Check::pass(
            "EPMD available",
            format!("external EPMD reachable at {addr} (TCP connect succeeded)"),
        ),
        Err(_) => Check::pass(
            "EPMD available",
            format!(
                "no external EPMD at {addr}; DREAM will embed its own on boot \
                 (--epmd-mode auto). Use --epmd-mode external to require an \
                 external `epmd -daemon`."
            ),
        ),
    }
}

/// Check the default cookie files, or confirm one can be created.
///
/// DREAM falls back to OTP's two-tier cookie search when no cookie is supplied
/// via `--cookie` / `DREAMVM_COOKIE` / `dreamvm.toml`: first `$HOME/.erlang.cookie`,
/// then the XDG path (`$XDG_CONFIG_HOME/erlang/.erlang.cookie`, falling back to
/// `$HOME/.config/erlang/.erlang.cookie`). This probe searches the same files
/// in the same order as `erly_epmd::cookie::read_default()`, so an XDG-only
/// cookie the daemon finds passes here too.
///
/// It checks those files only. An explicitly configured cookie bypasses them
/// and is not inspected, and the verdict applies OTP's strict rules rather
/// than the configured `cookie_mode`: a file with any group or other permission
/// bit set is a FAIL although the default mode only warns about the mode bits
/// and boots. Absence is a PASS only while the default mode could create the
/// owner-only cookie on first distributed boot, which needs a writable
/// directory to put it in; the check is of the filesystem only, since the
/// selected `cookie_mode` is config the doctor does not load (`warn-if-missing`
/// starts with the empty cookie and `fail-if-missing` refuses to start).
///
/// Permission check mirrors OTP `auth:check_attributes/4`
/// (`lib/kernel/src/auth.erl`): the file must be regular and, on Unix, satisfy
/// `mode & 0o077 == 0`. OTP refuses to start `net_kernel` when group or other bits are
/// set. DREAM surfaces the same condition as a `FAIL` here so operators
/// catch it with `dreamvm doctor` before runtime.
///
/// OTP reference: `lib/kernel/src/auth.erl:432-477` -- the two-tier
/// `$HOME/.erlang.cookie` then XDG search.
fn check_cookie_file() -> Check {
    let home = home_dir();
    let xdg = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
    let candidates = cookie_search_paths(home.as_deref(), xdg.as_deref());
    check_cookie_at(&candidates)
}

/// Build the ordered cookie search-path list, mirroring
/// `erly_epmd::cookie::read_default()`'s OTP two-tier resolution.
///
/// 1. `$HOME/.erlang.cookie` (when `$HOME` is set and not empty).
/// 2. The XDG path: `$XDG_CONFIG_HOME/erlang/.erlang.cookie` when
///    `$XDG_CONFIG_HOME` is set and not empty, else
///    `$HOME/.config/erlang/.erlang.cookie`.
///
/// An empty root is unusable, as in `read_default()`: joining it would name a
/// path relative to the working directory.
///
/// Pulling the env reads into this pure helper lets the doctor check be tested
/// with explicit paths -- `#![forbid(unsafe_code)]` blocks `set_var`, so we
/// cannot swap `$HOME` inside a test.
fn cookie_search_paths(
    home: Option<&std::path::Path>,
    xdg: Option<&std::path::Path>,
) -> Vec<PathBuf> {
    let home = home.filter(|h| !h.as_os_str().is_empty());
    let mut paths = Vec::with_capacity(2);
    if let Some(h) = home {
        paths.push(h.join(".erlang.cookie"));
    }
    let xdg_base = match (xdg, home) {
        (Some(x), _) if !x.as_os_str().is_empty() => Some(x.to_path_buf()),
        (_, Some(h)) => Some(h.join(".config")),
        _ => None,
    };
    if let Some(base) = xdg_base {
        paths.push(base.join("erlang").join(".erlang.cookie"));
    }
    paths
}

/// Probe the ordered cookie candidates and report the doctor `Check`.
///
/// Resolution mirrors `erly_epmd::cookie::read_default()`: try each candidate in
/// order, returning the first non-`NotFound` outcome (an existing file with a
/// permission or content problem is reported, not skipped). If every candidate
/// is absent the check passes and explains the daemon's creation behavior.
fn check_cookie_at(candidates: &[PathBuf]) -> Check {
    if candidates.is_empty() {
        return Check::fail(
            "cookie file",
            "no usable cookie path ($HOME and $XDG_CONFIG_HOME are unset or empty)",
        );
    }

    for (i, path) in candidates.iter().enumerate() {
        let is_last = i + 1 == candidates.len();
        match erly_epmd::cookie::read_from_path(path) {
            Ok(cookie) => {
                let len = cookie.as_atom().as_str().len();
                let access = if cfg!(unix) {
                    "owner-only permissions"
                } else {
                    "no Unix permission check on this platform"
                };
                return Check::pass(
                    "cookie file",
                    format!("{} present, {access} ({len} chars)", path.display()),
                );
            }
            // Absent here: fall through to the next candidate, matching
            // read_default's enoent-only fall-through. Only when the *last*
            // candidate is also absent do we report the creation behavior.
            Err(erly_epmd::cookie::CookieError::NotFound) if !is_last => continue,
            Err(erly_epmd::cookie::CookieError::NotFound) => {
                let searched = candidates
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                // The daemon creates the cookie at the first candidate, `$HOME`
                // before XDG (`ensure_default`), so that is the place to vouch for.
                let create_at = &candidates[0];
                if let Some(blocker) = cookie_creation_blocker(create_at) {
                    return Check::fail(
                        "cookie file",
                        format!(
                            "none found (searched: {searched}) and one cannot be created at {}: \
                             {blocker}",
                            create_at.display()
                        ),
                    );
                }
                // Only the filesystem is checked: the cookie mode is resolved
                // from config the doctor does not load, so say what each mode
                // does instead of promising the default's behavior.
                return Check::pass(
                    "cookie file",
                    format!(
                        "none found (searched: {searched}); an owner-only cookie can be \
                         created at {} (cookie_mode = auto-mint, the default, creates it on \
                         first distributed boot; warn-if-missing starts with the empty \
                         cookie and fail-if-missing refuses to start)",
                        create_at.display()
                    ),
                );
            }
            Err(erly_epmd::cookie::CookieError::BadPermissions { mode }) => {
                return Check::fail(
                    "cookie file",
                    format!(
                        "{} has group or other permission bits set (mode {mode:#o}); \
                         OTP requires owner-only access; fix with: chmod 0600 {}",
                        path.display(),
                        path.display()
                    ),
                );
            }
            Err(erly_epmd::cookie::CookieError::EmptyCookie) => {
                return Check::fail(
                    "cookie file",
                    format!(
                        "{} exists but is empty or contains only whitespace",
                        path.display()
                    ),
                );
            }
            Err(e) => return Check::fail("cookie file", format!("{}: {e}", path.display())),
        }
    }

    // Unreachable: the loop always returns on the last candidate.
    Check::fail("cookie file", "no cookie path could be probed")
}

/// Why a cookie file cannot be created at `path`, or `None` when it can: the
/// nearest directory that already exists must accept new entries, since the
/// daemon creates the missing directories below it.
fn cookie_creation_blocker(path: &std::path::Path) -> Option<String> {
    // The cookie read reports a dangling symlink as absent, but the daemon
    // creates the file exclusively and finds the link already there, and the
    // link still reads as absent afterwards.
    if std::fs::symlink_metadata(path).is_ok() {
        return Some(format!(
            "{} is a symbolic link to a path that does not exist",
            path.display()
        ));
    }
    let mut dir = path.parent().unwrap_or(std::path::Path::new("."));
    loop {
        let probe = if dir.as_os_str().is_empty() {
            std::path::Path::new(".")
        } else {
            dir
        };
        // Inspect the entry itself: a dangling symbolic link must stop the
        // walk, not be passed over for a writable ancestor the link hides.
        match std::fs::symlink_metadata(probe) {
            Ok(link) if link.is_symlink() => match std::fs::metadata(probe) {
                Ok(target) if !target.is_dir() => {
                    return Some(format!("{} is not a directory", probe.display()));
                }
                Ok(_) if !directory_accepts_new_entries(probe) => {
                    return Some(format!("{} is not writable", probe.display()));
                }
                Ok(_) => return None,
                Err(_) => {
                    return Some(format!(
                        "{} is a symbolic link to a path that does not exist",
                        probe.display()
                    ));
                }
            },
            Ok(metadata) if !metadata.is_dir() => {
                return Some(format!("{} is not a directory", probe.display()));
            }
            Ok(_) if !directory_accepts_new_entries(probe) => {
                return Some(format!("{} is not writable", probe.display()));
            }
            Ok(_) => return None,
            // A path below a regular file is "not a directory", not "not found";
            // either way the question moves up to the parent.
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                match dir.parent() {
                    Some(parent) => dir = parent,
                    None => return Some("no parent directory exists".to_owned()),
                }
            }
            Err(error) => return Some(format!("cannot inspect {}: {error}", probe.display())),
        }
    }
}

#[cfg(unix)]
fn directory_accepts_new_entries(dir: &std::path::Path) -> bool {
    use rustix::fs::{Access, access};
    access(dir, Access::WRITE_OK | Access::EXEC_OK).is_ok()
}

#[cfg(not(unix))]
fn directory_accepts_new_entries(dir: &std::path::Path) -> bool {
    std::fs::metadata(dir).is_ok_and(|metadata| !metadata.permissions().readonly())
}

/// Check the source-development toolchain only when explicitly requested.
fn check_development_toolchain(mise_toml: Option<&std::path::Path>) -> Check {
    let Some(mise_toml) = mise_toml else {
        return Check::pass(
            "development toolchain",
            "not requested; pass --mise-toml to check an external BEAM toolchain",
        );
    };
    check_otp_toolchain(mise_toml)
}

/// Check a `mise.toml` OTP version against the external development toolchain.
///
/// Reads the `[tools]` table in `mise.toml` for the `erlang` key (the pinned
/// OTP version). Verifies that `erl` is on PATH and its reported major version
/// matches the pinned one.
///
/// Only the OTP major release is compared: `erlang:system_info(otp_release)`
/// reports the major alone, so a patch-level mismatch is not detected.
fn check_otp_toolchain(mise_toml: &std::path::Path) -> Check {
    // Parse the pinned version from mise.toml.
    let pinned_version = match read_mise_erlang_version(mise_toml) {
        Ok(v) => v,
        Err(e) => {
            return Check::fail(
                "development toolchain",
                format!("{}: {e}", mise_toml.display()),
            );
        }
    };

    // Check that `erl` is on PATH.
    let erl_output = match std::process::Command::new("erl")
        .args([
            "-noshell",
            "-eval",
            "io:format(\"~s~n\", [erlang:system_info(otp_release)]), halt().",
        ])
        .output()
    {
        Ok(o) => o,
        Err(e) => {
            return Check::fail(
                "development toolchain",
                format!(
                    "pinned OTP {pinned_version} but `erl` not found on PATH: {e} \
                     (run `mise install` to fetch the pinned toolchain)"
                ),
            );
        }
    };

    let active_release = String::from_utf8_lossy(&erl_output.stdout)
        .trim()
        .to_owned();

    if active_release.is_empty() {
        return Check::fail(
            "development toolchain",
            format!("pinned OTP {pinned_version}: `erl` on PATH but could not read OTP release"),
        );
    }

    // Compare major version: pinned may be "29.0.5" or "29"; erl reports "29".
    let pinned_major = pinned_version.split('.').next().unwrap_or(&pinned_version);

    if active_release == pinned_major {
        Check::pass(
            "development toolchain",
            format!(
                "pinned OTP {pinned_version}, active `erl` reports OTP {active_release} \
                 (major release compared)"
            ),
        )
    } else {
        Check::fail(
            "development toolchain",
            format!(
                "pinned OTP {pinned_version} (major {pinned_major}), but active `erl` \
                 reports OTP {active_release} (run `mise install` to switch)"
            ),
        )
    }
}

/// Static inspection of the files that configure service-name lookups
/// (`inet:getservbyname/2` goes through `getservbyname(3)`).
///
/// This does not perform a lookup. On Unix it reads the `services` entry of
/// `nsswitch.conf` (the lookup's built-in `files` order applies without one) and,
/// when `files` is enabled there, checks that `/etc/services` is readable.
/// Other providers are reported by name only: whether their modules load or
/// answer is not checked. Other platforms have no such file to read.
fn check_etc_services() -> Check {
    #[cfg(unix)]
    {
        let nsswitch = std::fs::read_to_string("/etc/nsswitch.conf").ok();
        services_file_check(std::path::Path::new("/etc/services"), nsswitch.as_deref())
    }
    #[cfg(not(unix))]
    {
        Check::pass(
            NSS_SERVICES_NAME,
            "not applicable: service names do not come from /etc/services on this platform",
        )
    }
}

const NSS_SERVICES_NAME: &str = "service lookup configuration";

/// One source on the `services:` line of `nsswitch.conf`.
#[derive(Debug, PartialEq, Eq)]
struct NssSource<'a> {
    name: &'a str,
    /// A `[STATUS=action]` modifier that can end the search before later
    /// sources are consulted (`UNAVAIL=return` or `NOTFOUND=return`).
    returns_early: bool,
}

/// The sources of the `services:` line, in order. `None` when the line is
/// absent.
fn nss_services_sources(nsswitch: &str) -> Option<Vec<NssSource<'_>>> {
    let line = nsswitch.lines().find_map(|line| {
        let line = line.split('#').next().unwrap_or("").trim();
        line.strip_prefix("services:")
    })?;
    let mut sources: Vec<NssSource<'_>> = Vec::new();
    let mut rest = line;
    while !rest.is_empty() {
        // Outside brackets every word names a provider; a `[...]` group, which
        // may hold spaces around its `=`, belongs to the provider before it.
        let (names, group, after) = match rest.split_once('[') {
            Some((names, inside)) => match inside.split_once(']') {
                Some((group, after)) => (names, Some(group), after),
                None => (names, Some(inside), ""),
            },
            None => (rest, None, ""),
        };
        sources.extend(names.split_whitespace().map(|name| NssSource {
            name,
            returns_early: false,
        }));
        if let (Some(group), Some(last)) = (group, sources.last_mut())
            && bracket_returns_early(group)
        {
            last.returns_early = true;
        }
        rest = after;
    }
    Some(sources)
}

/// Whether a `[STATUS=action ...]` group makes `UNAVAIL` or `NOTFOUND` return
/// without consulting later sources. Statuses and actions are matched without
/// regard to case, and spaces may surround each `=`.
fn bracket_returns_early(group: &str) -> bool {
    let words: Vec<&str> = group
        .split(|c: char| c.is_whitespace() || c == '=')
        .filter(|word| !word.is_empty())
        .collect();
    words.as_chunks::<2>().0.iter().any(|pair| {
        (pair[0].eq_ignore_ascii_case("UNAVAIL") || pair[0].eq_ignore_ascii_case("NOTFOUND"))
            && pair[1].eq_ignore_ascii_case("return")
    })
}

#[cfg_attr(not(unix), allow(dead_code))]
fn services_file_check(path: &std::path::Path, nsswitch: Option<&str>) -> Check {
    // Without a `services:` line (or a readable nsswitch.conf) the lookup uses
    // its built-in order, whose only source this check can inspect is `files`.
    let sources = nsswitch.and_then(nss_services_sources).unwrap_or_else(|| {
        vec![NssSource {
            name: "files",
            returns_early: false,
        }]
    });
    let files_at = sources.iter().position(|source| source.name == "files");
    let others: Vec<&str> = sources
        .iter()
        .filter(|source| source.name != "files")
        .map(|source| source.name)
        .collect();

    let Some(files_at) = files_at else {
        return if others.is_empty() {
            Check::fail(
                NSS_SERVICES_NAME,
                "nsswitch.conf lists no source for `services`, so \
                 inet:getservbyname/2 has nothing to read",
            )
        } else {
            Check::pass(
                NSS_SERVICES_NAME,
                format!(
                    "configuration only: `services` in nsswitch.conf names {} and not \
                     `files`, so {} is not consulted; provider availability was not checked",
                    others.join(", "),
                    path.display()
                ),
            )
        };
    };
    let shadowed = if sources[..files_at]
        .iter()
        .any(|source| source.returns_early)
    {
        "; a preceding provider is configured to return early, so `files` may not be reached"
    } else {
        ""
    };

    match std::fs::metadata(path).and_then(|metadata| {
        if metadata.is_file() {
            std::fs::File::open(path)
        } else {
            Err(std::io::Error::other("not a regular file"))
        }
    }) {
        Ok(_) => Check::pass(
            NSS_SERVICES_NAME,
            format!(
                "configuration only: {} present and readable (no lookup performed){shadowed}",
                path.display()
            ),
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !others.is_empty() => Check::pass(
            NSS_SERVICES_NAME,
            format!(
                "configuration only: {} not found; `services` in nsswitch.conf also names {}, \
                 whose availability was not checked{shadowed}",
                path.display(),
                others.join(", ")
            ),
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Check::fail(
            NSS_SERVICES_NAME,
            format!(
                "{} not found (inet:getservbyname/2 will fail; install `netbase` on Debian/Ubuntu)",
                path.display()
            ),
        ),
        Err(e) => Check::fail(
            NSS_SERVICES_NAME,
            format!(
                "{} not readable: {e} (inet:getservbyname/2 will fail)",
                path.display()
            ),
        ),
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Return the user's home directory from `$HOME` (POSIX).
fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// Read the pinned `erlang` version from the `[tools]` table of `mise.toml`.
///
/// The file is parsed as TOML, so any spelling of the table and key works
/// (`tools.erlang = ...`, a quoted `"erlang"` key, a trailing comment). mise
/// accepts the tool as a version string, a list of versions (the first is the
/// primary), or a table with a `version` field; all three are read.
fn read_mise_erlang_version(path: &std::path::Path) -> Result<String, String> {
    let content = std::fs::read_to_string(path).map_err(|e| format!("{e}"))?;
    let document: toml::Table = content
        .parse()
        .map_err(|e: toml::de::Error| format!("not valid TOML: {e}"))?;

    let missing = || {
        format!(
            "could not find `erlang = \"...\"` under `[tools]` in {}",
            path.display()
        )
    };
    let tool = document
        .get("tools")
        .and_then(toml::Value::as_table)
        .and_then(|tools| tools.get("erlang"))
        .ok_or_else(missing)?;
    let version = match tool {
        toml::Value::String(version) => Some(version.as_str()),
        toml::Value::Array(versions) => versions.first().and_then(toml::Value::as_str),
        toml::Value::Table(table) => table.get("version").and_then(toml::Value::as_str),
        _ => None,
    };
    match version.map(str::trim) {
        Some(version) if !version.is_empty() => Ok(version.to_owned()),
        _ => Err(missing()),
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    #[cfg(all(feature = "embedded-otp", feature = "embedded-elixir"))]
    fn embedded_profile_reports_the_validated_runtime_archives() {
        let bundle = crate::compiled_runtime_bundle(
            dreamvm_core_code::RuntimeProfile::Elixir,
            dreamvm_core_code::ApplicationBundle::empty(),
        )
        .expect("default test build embeds OTP and Elixir");

        let check = check_runtime_profile(&bundle);
        assert!(check.pass, "{}", check.reason);
        assert!(check.reason.starts_with("elixir;"), "{}", check.reason);
        assert!(
            check.reason.contains("validated embedded OTP and Elixir"),
            "{}",
            check.reason
        );
    }

    #[test]
    fn runtime_override_paths_validate_named_filesystem_trees() {
        let temp = tempfile::tempdir().unwrap();
        let otp = temp.path().join("otp");
        let elixir = temp.path().join("elixir");
        std::fs::create_dir_all(otp.join("lib/kernel-10.0/ebin")).unwrap();
        std::fs::create_dir_all(elixir.join("lib/elixir/ebin")).unwrap();

        let check = check_runtime_override_paths(Some(&otp), Some(&elixir));
        assert!(check.pass, "{}", check.reason);
        assert!(check.reason.contains("expected ebin layout"));

        let invalid = check_runtime_override_paths(Some(&temp.path().join("missing")), None);
        assert!(!invalid.pass);
        assert!(invalid.reason.contains("DREAMVM_OTP_ROOT"));
    }

    #[test]
    fn assembled_provenance_must_match_the_selected_profile() {
        let bundle = dreamvm_core_code::RuntimeBundle::minimal(
            dreamvm_core_code::ApplicationBundle::empty(),
        );
        let info = dreamvm_resources::BuildInfo {
            runtime_profile: "minimal".into(),
            otp_archive_sha256: None,
            elixir_archive_sha256: None,
            rust_target: "x86_64-unknown-linux-gnu".into(),
            manifest_sha256: "aaaaaaaaaaaaaaaa".into(),
            lockfile_sha256: "bbbbbbbbbbbbbbbb".into(),
            applications: vec![],
            application_bundle_sha256: None,
            natives: vec![dreamvm_resources::NativeCrate {
                name: "myapp-native".into(),
                source: "1.0.0".into(),
                rustler_shim: false,
            }],
        };

        let check = check_build_provenance(&bundle, Some(&info));
        assert!(check.pass, "{}", check.reason);
        assert!(check.reason.contains("assembled executable"));
        assert!(check.reason.contains("x86_64-unknown-linux-gnu"));
        assert!(check.reason.contains("no runtime archives"));
        assert!(check.reason.contains("1 native crate(s)"));
        assert!(check.reason.contains("0 application(s)"));

        let mut wrong_digest = info.clone();
        wrong_digest.otp_archive_sha256 = Some("not-present".into());
        let check = check_build_provenance(&bundle, Some(&wrong_digest));
        assert!(!check.pass);
        assert!(check.reason.contains("OTP archive digest"));

        let mut wrong_profile = info;
        wrong_profile.runtime_profile = "otp".into();
        let check = check_build_provenance(&bundle, Some(&wrong_profile));
        assert!(!check.pass);
        assert!(check.reason.contains("stamp declares profile"));
    }

    #[test]
    fn application_bundle_digest_must_fit_the_bundled_applications() {
        let digest = "ab".repeat(32);
        assert_eq!(application_bundle_digest(None, 0), Ok(None));
        assert_eq!(
            application_bundle_digest(Some(&digest), 2),
            Ok(Some(digest.as_str()))
        );
        for (stamped, apps) in [(Some(digest.as_str()), 0), (None, 2)] {
            let reason = application_bundle_digest(stamped, apps).unwrap_err();
            assert!(reason.contains("presence"), "{reason}");
        }
        for malformed in ["", "abc", &"zz".repeat(32), &"ab".repeat(33)] {
            let reason = application_bundle_digest(Some(malformed), 1).unwrap_err();
            assert!(reason.contains("not a SHA-256"), "{reason}");
        }
    }

    #[test]
    #[cfg(all(feature = "embedded-otp", feature = "embedded-elixir"))]
    fn assembled_provenance_verifies_the_exact_compiled_archives() {
        let bundle = crate::compiled_runtime_bundle(
            dreamvm_core_code::RuntimeProfile::Elixir,
            dreamvm_core_code::ApplicationBundle::empty(),
        )
        .expect("default test build embeds OTP and Elixir");
        let otp_sha256 = bundle.otp_archive().unwrap().sha256();
        let elixir_sha256 = bundle.elixir_archive().unwrap().sha256();
        let info = dreamvm_resources::BuildInfo {
            runtime_profile: "elixir".into(),
            otp_archive_sha256: Some(otp_sha256.clone()),
            elixir_archive_sha256: Some(elixir_sha256.clone()),
            rust_target: "x86_64-unknown-linux-gnu".into(),
            manifest_sha256: "aaaaaaaaaaaaaaaa".into(),
            lockfile_sha256: "bbbbbbbbbbbbbbbb".into(),
            applications: vec![],
            application_bundle_sha256: None,
            natives: vec![],
        };

        let check = check_build_provenance(&bundle, Some(&info));
        assert!(check.pass, "{}", check.reason);
        assert!(check.reason.contains(abbreviated_hash(&otp_sha256)));
        assert!(check.reason.contains(abbreviated_hash(&elixir_sha256)));

        let mut changed = info;
        changed.elixir_archive_sha256 = Some("different".into());
        let check = check_build_provenance(&bundle, Some(&changed));
        assert!(!check.pass);
        assert!(check.reason.contains("Elixir archive digest"));
    }

    #[test]
    fn compat_report_rejects_health_check_options() {
        use clap::Parser;

        #[derive(Parser)]
        struct Cli {
            #[command(flatten)]
            doctor: DoctorArgs,
        }

        assert!(Cli::try_parse_from(["doctor", "--compat", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["doctor", "--compat", "--mise-toml", "mise.toml"]).is_err());
        assert!(
            Cli::try_parse_from(["doctor", "--compat", "--epmd-address", "127.0.0.1:1"]).is_err()
        );
        // The EPMD default alone does not conflict.
        let cli = Cli::try_parse_from(["doctor", "--epmd-address", "127.0.0.1:1"]).unwrap();
        assert!(!cli.doctor.compat);
    }

    #[test]
    fn development_toolchain_probe_is_opt_in() {
        let check = check_development_toolchain(None);
        assert!(check.pass);
        assert_eq!(
            check.reason,
            "not requested; pass --mise-toml to check an external BEAM toolchain"
        );
    }

    #[test]
    fn read_mise_erlang_version_fails_for_nonexistent_file() {
        // Verify the helpers do not panic and return an error for missing files.
        assert!(read_mise_erlang_version(std::path::Path::new("nonexistent.toml")).is_err());
    }

    #[test]
    fn home_dir_returns_something_on_test_host() {
        // Tests run in an environment where $HOME is set.
        assert!(home_dir().is_some() || std::env::var_os("HOME").is_none());
    }

    #[test]
    fn mise_toml_parser_extracts_erlang_version() {
        // Write a minimal mise.toml to a temp file and verify parsing.
        let mut tmp = tempfile::NamedTempFile::new().unwrap();
        writeln!(tmp, "[tools]").unwrap();
        writeln!(tmp, "erlang = \"29.0.5\"").unwrap();
        writeln!(tmp, "elixir = \"1.17.0\"").unwrap();
        let version = read_mise_erlang_version(tmp.path()).unwrap();
        assert_eq!(version, "29.0.5");
    }

    fn mise_version(text: &str) -> Result<String, String> {
        let mut tmp = tempfile::NamedTempFile::new().unwrap();
        write!(tmp, "{text}").unwrap();
        read_mise_erlang_version(tmp.path())
    }

    #[test]
    fn mise_toml_parser_accepts_every_toml_spelling_of_the_tool() {
        for text in [
            "[tools]\nerlang = \"29.1.2\"\n",
            "  [ tools ]  # pins\n  erlang   =   '29.1.2'\n",
            "tools.erlang = \"29.1.2\"\n",
            "[tools]\n\"erlang\" = \"29.1.2\"\n",
            "[tools]\nerlang = [\"29.1.2\", \"28.0\"]\n",
            "[tools]\nerlang = { version = \"29.1.2\", os = [\"linux\"] }\n",
            "tools = { erlang = \"29.1.2\" }\n",
            "[tools]\nelixir = \"1.17\"\nerlang = \"29.1.2\"\n",
        ] {
            assert_eq!(mise_version(text).as_deref(), Ok("29.1.2"), "{text}");
        }
    }

    #[test]
    fn mise_toml_version_stops_at_the_end_of_the_value() {
        // Trailing text after the closing quote is a comment, not version.
        assert_eq!(
            mise_version("[tools]\nerlang = \"29.1.2\" # pinned\n").as_deref(),
            Ok("29.1.2")
        );
        assert!(
            mise_version("[tools]\nerlang = \"29.1.2\" \"extra\"\n").is_err(),
            "text after the value is invalid TOML"
        );
        // A key outside `[tools]`, an unrelated table, or no usable value is absent.
        for text in [
            "erlang = \"29.1.2\"\n",
            "[other]\nerlang = \"29.1.2\"\n",
            "[tools]\nerlang = \"\"\n",
            "[tools]\nerlang = 29\n",
            "[tools]\nerlang = []\n",
        ] {
            assert!(mise_version(text).is_err(), "{text}");
        }
    }

    #[test]
    fn services_check_reports_configuration_not_a_live_lookup() {
        let missing = std::path::Path::new("/nonexistent/services");
        let files_only = "# comment\nhosts: files dns\nservices: files\n";
        assert!(!services_file_check(missing, Some(files_only)).pass);
        // Without nsswitch.conf only `files` can be inspected.
        assert!(!services_file_check(missing, None).pass);

        let ldap = "services: files [NOTFOUND=return] sss # directory\n";
        let check = services_file_check(missing, Some(ldap));
        assert!(check.pass, "{}", check.reason);
        assert!(check.reason.contains("sss"), "{}", check.reason);
        assert!(check.reason.contains("not checked"), "{}", check.reason);

        assert!(!services_file_check(missing, Some("services:\n")).pass);
    }

    #[test]
    fn services_file_alone_does_not_pass_when_nss_excludes_files() {
        let dir = tempfile::TempDir::new().unwrap();
        let services = dir.path().join("services");
        std::fs::write(&services, "http 80/tcp\n").unwrap();

        let check = services_file_check(&services, Some("services: files\n"));
        assert!(check.pass, "{}", check.reason);
        assert!(
            check.reason.contains("no lookup performed"),
            "{}",
            check.reason
        );

        let check = services_file_check(&services, Some("services: sss\n"));
        assert!(check.pass, "{}", check.reason);
        assert!(check.reason.contains("not consulted"), "{}", check.reason);

        let check = services_file_check(&services, Some("services: sss [UNAVAIL=return] files\n"));
        assert!(
            check.reason.contains("may not be reached"),
            "{}",
            check.reason
        );
    }

    #[test]
    fn nss_services_line_is_parsed_in_order() {
        assert_eq!(nss_services_sources("hosts: dns\n"), None);
        let sources = nss_services_sources("services: db [UNAVAIL=return] files # c\n").unwrap();
        assert_eq!(
            sources,
            [
                NssSource {
                    name: "db",
                    returns_early: true
                },
                NssSource {
                    name: "files",
                    returns_early: false
                },
            ]
        );
    }

    #[test]
    fn spaced_bracket_actions_are_not_provider_names() {
        let sources =
            nss_services_sources("services: sss [ unavail = return ] [NOTFOUND=continue] files\n")
                .unwrap();
        assert_eq!(
            sources,
            [
                NssSource {
                    name: "sss",
                    returns_early: true
                },
                NssSource {
                    name: "files",
                    returns_early: false
                },
            ]
        );
    }

    #[test]
    fn a_directory_at_the_services_path_is_not_a_services_file() {
        let dir = tempfile::TempDir::new().unwrap();
        let check = services_file_check(dir.path(), Some("services: files\n"));
        assert!(!check.pass, "{}", check.reason);
    }

    #[test]
    fn mise_toml_parser_fails_gracefully_on_missing_key() {
        let mut tmp = tempfile::NamedTempFile::new().unwrap();
        writeln!(tmp, "[tools]").unwrap();
        writeln!(tmp, "elixir = \"1.17.0\"").unwrap();
        let result = read_mise_erlang_version(tmp.path());
        assert!(result.is_err(), "should fail when erlang key absent");
    }

    #[test]
    fn etc_services_check_does_not_panic() {
        // On Linux this should pass; we just ensure no panic.
        let _check = check_etc_services();
    }

    // -- check_cookie_file: permission-aware cookie check ----------------------
    //
    // These tests exercise `check_cookie_file` via the underlying
    // `erly_epmd::cookie::read_from_path` call, which is now the single source of
    // truth for both content and Unix permission validation.
    //
    // `check_cookie_file` reads $HOME/.erlang.cookie by default; we cannot
    // swap HOME in these tests (forbid(unsafe_code) blocks set_var/remove_var).
    // Instead we drive `erly_epmd::cookie::read_from_path` directly -- the function
    // that `check_cookie_file` calls -- to assert the contract the doctor check
    // relies on.

    /// A cookie file with mode 0600 is accepted by `read_from_path` --
    /// the underlying call in `check_cookie_file`.
    #[cfg(unix)]
    #[test]
    fn doctor_cookie_check_0600_is_accepted_by_erly_cookie() {
        use std::io::Write as _;
        use std::os::unix::fs::PermissionsExt;

        let mut tmp = tempfile::NamedTempFile::new().expect("tempfile");
        tmp.write_all(b"TESTCOOKIE").expect("write cookie");
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o600))
            .expect("chmod 0600");

        let result = erly_epmd::cookie::read_from_path(tmp.path());
        assert!(
            result.is_ok(),
            "mode 0600 must pass the erly_cookie read that check_cookie_file uses: {result:?}"
        );
    }

    /// A cookie file with mode 0644 (group-readable) is rejected with
    /// `CookieError::BadPermissions`, which `check_cookie_at` maps to a FAIL.
    ///
    /// OTP reference: `auth:check_attributes/4` refuses the cookie when
    /// `mode & 0o077 != 0`.
    #[cfg(unix)]
    #[test]
    fn doctor_cookie_check_0644_returns_bad_permissions() {
        use std::io::Write as _;
        use std::os::unix::fs::PermissionsExt;

        let mut tmp = tempfile::NamedTempFile::new().expect("tempfile");
        tmp.write_all(b"INSECURECOOKIE").expect("write cookie");
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o644))
            .expect("chmod 0644");

        let result = erly_epmd::cookie::read_from_path(tmp.path());
        assert!(
            matches!(result, Err(erly_epmd::cookie::CookieError::BadPermissions { mode }) if mode & 0o077 != 0),
            "mode 0644 must produce BadPermissions, got: {result:?}"
        );
    }

    /// The FAIL message for `BadPermissions` names the rejected mode and the
    /// chmod remedy, so operators are told how to fix it. Mode 0610 sets only a
    /// group execute bit: OTP rejects any group or other bit, not just reads.
    #[cfg(unix)]
    #[test]
    fn doctor_cookie_check_bad_perm_fail_message_is_actionable() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(".erlang.cookie");
        std::fs::write(&path, b"COOKIE").expect("write cookie");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o610))
            .expect("chmod 0610");

        let check = check_cookie_at(std::slice::from_ref(&path));
        assert!(!check.pass, "bad-perm must be a FAIL");
        assert!(
            check.reason.contains("group or other permission bits")
                && check.reason.contains("610)"),
            "FAIL reason must describe the problem: {:?}",
            check.reason
        );
        assert!(
            check.reason.contains("chmod"),
            "FAIL reason must include the fix command: {:?}",
            check.reason
        );
    }

    /// On non-Unix platforms `read_from_path` has no permission check, so a
    /// readable cookie passes without an owner-only claim.
    #[cfg(not(unix))]
    #[test]
    fn doctor_cookie_check_non_unix_skips_perm_check() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(".erlang.cookie");
        std::fs::write(&path, b"COOKIE").expect("write cookie");

        let check = check_cookie_at(std::slice::from_ref(&path));
        assert!(check.pass, "{}", check.reason);
        assert!(
            check
                .reason
                .contains("no Unix permission check on this platform (6 chars)"),
            "{}",
            check.reason
        );
    }

    // -- cookie search-path resolution (XDG fallback parity with the daemon) ---
    //
    // These drive `cookie_search_paths` / `check_cookie_at` with explicit paths.
    // `#![forbid(unsafe_code)]` blocks `set_var`, so the env reads are factored
    // into `cookie_search_paths`; the probe core takes the resolved candidates.

    #[test]
    fn cookie_search_paths_home_first_then_xdg() {
        let home = PathBuf::from("/home/u");
        let xdg = PathBuf::from("/cfg");
        let paths = cookie_search_paths(Some(&home), Some(&xdg));
        assert_eq!(
            paths,
            vec![
                PathBuf::from("/home/u/.erlang.cookie"),
                PathBuf::from("/cfg/erlang/.erlang.cookie"),
            ]
        );
    }

    #[test]
    fn empty_cookie_roots_leave_no_usable_cookie_path() {
        let empty = PathBuf::new();
        let paths = cookie_search_paths(Some(&empty), Some(&empty));
        assert!(paths.is_empty(), "{paths:?}");
        let check = check_cookie_at(&paths);
        assert!(!check.pass);
        assert!(
            check.reason.contains("no usable cookie path"),
            "{}",
            check.reason
        );
    }

    #[test]
    fn cookie_search_paths_xdg_defaults_to_home_config() {
        let home = PathBuf::from("/home/u");
        let paths = cookie_search_paths(Some(&home), None);
        assert_eq!(
            paths,
            vec![
                PathBuf::from("/home/u/.erlang.cookie"),
                PathBuf::from("/home/u/.config/erlang/.erlang.cookie"),
            ]
        );
    }

    /// Regression: a node configured with an XDG-only cookie (no
    /// `$HOME/.erlang.cookie`) boots fine via the daemon's `read_default()`.
    /// The doctor probe must PASS that same setup -- not FAIL it because the
    /// `$HOME` file is missing.
    ///
    /// Before the fix, `check_cookie_file` hard-coded `$HOME/.erlang.cookie`
    /// and reported `<home>/.erlang.cookie not found`, contradicting the live
    /// daemon resolver.
    #[cfg(unix)]
    #[test]
    fn doctor_cookie_check_accepts_xdg_only_cookie() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().expect("tempdir");
        // $HOME has no cookie at all.
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        // XDG config holds an owner-only cookie.
        let xdg = tmp.path().join("xdg");
        let erlang_dir = xdg.join("erlang");
        std::fs::create_dir_all(&erlang_dir).unwrap();
        let cookie_path = erlang_dir.join(".erlang.cookie");
        std::fs::write(&cookie_path, b"XDGONLYCOOKIE").unwrap();
        std::fs::set_permissions(&cookie_path, std::fs::Permissions::from_mode(0o600)).unwrap();

        let candidates = cookie_search_paths(Some(&home), Some(&xdg));
        let check = check_cookie_at(&candidates);
        assert!(
            check.pass,
            "an XDG-only cookie the daemon accepts must PASS the doctor probe: {:?}",
            check.reason
        );
    }

    /// A dangling `$HOME/.erlang.cookie` symlink reads as absent, but the
    /// daemon's exclusive create finds the link in the way, so doctor must not
    /// promise a cookie will be created there.
    #[cfg(unix)]
    #[test]
    fn doctor_cookie_check_fails_on_a_dangling_symlink_at_the_creation_path() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::os::unix::fs::symlink(tmp.path().join("missing"), home.join(".erlang.cookie"))
            .expect("dangling symlink");
        let xdg = tmp.path().join("xdg");
        let candidates = cookie_search_paths(Some(&home), Some(&xdg));
        let check = check_cookie_at(&candidates);
        assert!(!check.pass, "{}", check.reason);
        assert!(
            check.reason.contains("symbolic link") && check.reason.contains(".erlang.cookie"),
            "{}",
            check.reason
        );
    }

    /// The pass states what it verified, not which cookie mode will run.
    #[test]
    fn doctor_cookie_check_pass_is_conditional_on_the_cookie_mode() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        let candidates = cookie_search_paths(Some(&home), Some(&tmp.path().join("xdg")));
        let check = check_cookie_at(&candidates);
        assert!(check.pass, "{}", check.reason);
        assert!(check.reason.contains("fail-if-missing refuses to start"));
    }

    /// When neither candidate exists, doctor explains the automatic creation
    /// path rather than failing a setup the daemon can bootstrap.
    #[test]
    fn doctor_cookie_check_not_found_reports_bootstrap_behavior() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        let xdg = tmp.path().join("xdg");
        let candidates = cookie_search_paths(Some(&home), Some(&xdg));
        let check = check_cookie_at(&candidates);
        assert!(check.pass, "the daemon creates a missing cookie");
        assert!(
            check.reason.contains("erlang/.erlang.cookie"),
            "result must name the XDG candidate it searched: {:?}",
            check.reason
        );
        assert!(check.reason.contains("first distributed boot"));
        assert!(
            check
                .reason
                .contains(&home.join(".erlang.cookie").display().to_string()),
            "the creation path is named: {:?}",
            check.reason
        );
    }

    /// "DREAM will create one" is only true where a cookie can be created: the
    /// nearest existing ancestor of the creation path has to be a directory.
    #[test]
    fn cookie_creation_needs_an_existing_directory_ancestor() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let file = tmp.path().join("not-a-dir");
        std::fs::write(&file, b"x").expect("write file");
        let blocker = cookie_creation_blocker(&file.join("home").join(".erlang.cookie"));
        assert!(
            blocker
                .as_deref()
                .is_some_and(|b| b.contains("is not a directory")),
            "{blocker:?}"
        );
        // Missing directories below a real one are fine: the daemon creates them.
        assert_eq!(
            cookie_creation_blocker(&tmp.path().join("a").join("b").join(".erlang.cookie")),
            None
        );
    }

    /// A `$HOME` that is a dangling symbolic link is the blocker; the walk must
    /// not pass it over for the writable directory that holds the link.
    #[cfg(unix)]
    #[test]
    fn cookie_creation_stops_at_a_dangling_directory_symlink() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        std::os::unix::fs::symlink(tmp.path().join("missing"), &home).expect("symlink");
        let blocker = cookie_creation_blocker(&home.join(".erlang.cookie"));
        assert!(
            blocker.as_deref().is_some_and(|b| {
                b.contains("is a symbolic link to a path that does not exist")
                    && b.contains(&home.display().to_string())
            }),
            "{blocker:?}"
        );
        // A link to a real directory is followed, as the daemon does.
        let real = tmp.path().join("real");
        std::fs::create_dir(&real).expect("real dir");
        let live = tmp.path().join("live");
        std::os::unix::fs::symlink(&real, &live).expect("symlink");
        assert_eq!(cookie_creation_blocker(&live.join(".erlang.cookie")), None);
    }

    #[cfg(unix)]
    #[test]
    fn doctor_cookie_check_fails_when_the_home_directory_is_read_only() {
        use std::os::unix::fs::PermissionsExt as _;
        if rustix::process::geteuid().is_root() {
            return; // root writes anywhere, so there is nothing to refuse.
        }
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        std::fs::create_dir(&home).expect("home");
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o500)).expect("chmod");
        let check = check_cookie_at(&cookie_search_paths(Some(&home), None));
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        assert!(!check.pass, "{:?}", check.reason);
        assert!(
            check.reason.contains("is not writable"),
            "{:?}",
            check.reason
        );
    }

    /// A `$HOME` cookie still takes precedence over XDG (read_default order).
    #[cfg(unix)]
    #[test]
    fn doctor_cookie_check_prefers_home_cookie() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let home_cookie = home.join(".erlang.cookie");
        std::fs::write(&home_cookie, b"HOMECOOKIE").unwrap();
        std::fs::set_permissions(&home_cookie, std::fs::Permissions::from_mode(0o600)).unwrap();

        let candidates = cookie_search_paths(Some(&home), None);
        let check = check_cookie_at(&candidates);
        assert!(check.pass, "home cookie must PASS: {:?}", check.reason);
        assert!(
            check.reason.contains(".erlang.cookie"),
            "PASS reason names the cookie path: {:?}",
            check.reason
        );
    }
}
