//! `erlang:system_info/1` handler.
//!
//! Memory-related BIFs (memory/0, memory/1) and their shared helpers live in
//! the selected allocator capability producer. `system_info(memory)` is not an OTP key;
//! use `erlang:memory/0` instead.

// ---------------------------------------------------------------------------
// erlang:system_info/1
// ---------------------------------------------------------------------------

/// The major release of the `mise.toml`-pinned OTP. Bump together with
/// [`PINNED_OTP_VERSION`] and [`PINNED_ERTS_VERSION`] on every OTP bump
/// (the OTP-bump parity checklist names these constants -- the
/// otp_release value sat at "28" for a full release cycle once).
const PINNED_OTP_MAJOR: &str = "29";

/// The full `mise.toml`-pinned OTP version, for the `system_version`
/// banner string.
pub(crate) const PINNED_OTP_VERSION: &str = "29.0.5";

/// Return the build type reported by this compiled interpreter.
///
/// OTP selects `debug` when ERTS is built with `DEBUG` and `opt` otherwise.
/// Rust's `debug_assertions` is DREAM's corresponding instrumentation switch.
/// Keeping this decision in the interpreter crate ensures launchers describe
/// the same binary capability even when a custom Cargo profile uses
/// package-specific settings.
pub const fn compiled_emulator_type() -> &'static str {
    if cfg!(debug_assertions) {
        "debug"
    } else {
        "opt"
    }
}

/// Prepare one interpreter-owned version or term word ABI answer.
///
/// # Errors
/// Returns a typed planning allocation or capacity refusal before publication.
///
/// # Panics
/// Panics if the platform word width cannot be represented as a signed integer.
pub fn prepare_system_info_identity(
    query: dreamvm_process::process_bif::SelectedSystemInfoIdentityQuery,
) -> Result<dreamvm_term::PreparedTermBuildPlan, dreamvm_term::RegionSetTermBuildRejection> {
    use dreamvm_process::process_bif::SelectedSystemInfoIdentityQuery as Query;
    use dreamvm_term::PreparedTermBuildPlan;
    let banner_parts = [
        "DREAM ",
        env!("CARGO_PKG_VERSION"),
        " -- BEAM-compatible VM (OTP-",
        PINNED_OTP_VERSION,
        " compatible)\n",
    ];
    let text: &[&str] = match query {
        Query::OtpRelease => &[PINNED_OTP_MAJOR],
        Query::SystemVersion => &banner_parts,
        Query::ErtsVersion => &[PINNED_ERTS_VERSION],
        Query::DriverVersion => &[DRIVER_VERSION],
        Query::NifVersion => &[NIF_VERSION],
        Query::Machine => &["BEAM"],
        Query::InternalWordSize | Query::ExternalWordSize | Query::CompatRel => &[],
    };
    PreparedTermBuildPlan::build(0, |builder, _roots| {
        let result = if matches!(query, Query::InternalWordSize | Query::ExternalWordSize) {
            let bytes = if matches!(query, Query::InternalWordSize) {
                core::mem::size_of::<dreamvm_term::ExecutionWord>()
            } else {
                core::mem::size_of::<usize>()
            };
            builder.small(i64::try_from(bytes).expect("word width fits a BEAM small"))?
        } else if matches!(query, Query::CompatRel) {
            builder.small(PINNED_OTP_MAJOR.parse::<i64>().unwrap_or(29))?
        } else {
            let mut result = builder.nil()?;
            for part in text.iter().rev() {
                for codepoint in part.chars().rev() {
                    let codepoint = builder.small(i64::from(u32::from(codepoint)))?;
                    result = builder.cons(codepoint, result)?;
                }
            }
            result
        };
        builder.select_result(result)
    })
}

/// Prepare a host observation without the retired owning-term renderer.
///
/// # Errors
/// Returns a typed caller-plan storage refusal before publication.
pub fn prepare_system_info_host(
    query: dreamvm_process::process_bif::SelectedSystemInfoHostQuery,
) -> Result<dreamvm_term::PreparedTermBuildPlan, dreamvm_term::RegionSetTermBuildRejection> {
    use dreamvm_process::process_bif::SelectedSystemInfoHostQuery as Query;
    use erly_symbols::Atom;
    dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _roots| {
        let result = match query {
            Query::LogicalProcessors => builder.small(host_system_info().logical_processors)?,
            Query::AvailableProcessors => {
                let count = std::thread::available_parallelism()
                    .map(|parallelism| parallelism.get() as i64)
                    .unwrap_or(1);
                builder.small(count)?
            }
            Query::OsType => {
                let (family, name) = if cfg!(target_os = "windows") {
                    ("win32", "nt")
                } else if cfg!(target_os = "linux") {
                    ("unix", "linux")
                } else if cfg!(target_os = "macos") {
                    ("unix", "darwin")
                } else {
                    ("unix", "unknown")
                };
                let family = builder.atom(Atom::known(family))?;
                let name = builder.atom(Atom::known(name))?;
                builder.tuple(&[family, name])?
            }
            Query::OsVersion => {
                let (major, minor, release) = dreamvm_bif_erlang::os_info::os_version_triple();
                let major = builder.small(major)?;
                let minor = builder.small(minor)?;
                let release = builder.small(release)?;
                builder.tuple(&[major, minor, release])?
            }
            Query::Endian => builder.atom(Atom::known(if cfg!(target_endian = "little") {
                "little"
            } else {
                "big"
            }))?,
            Query::SystemArchitecture => {
                let parts = [
                    std::env::consts::ARCH,
                    "-unknown-",
                    std::env::consts::OS,
                    "-gnu",
                ];
                let mut result = builder.nil()?;
                for part in parts.iter().rev() {
                    for byte in part.bytes().rev() {
                        let byte = builder.small(i64::from(byte))?;
                        result = builder.cons(byte, result)?;
                    }
                }
                result
            }
            Query::Compiler => {
                let compiler = builder.atom(Atom::known("rustc"))?;
                let version = builder.atom(Atom::known("undefined"))?;
                builder.tuple(&[compiler, version])?
            }
            Query::HeapType => builder.atom(Atom::known("private"))?,
            Query::DynamicTrace => builder.atom(Atom::known("none"))?,
            Query::DynamicTraceProbes => builder.atom(Atom::known("false"))?,
            Query::DecentralizedCounterGroupsMap | Query::ReaderGroupsMap => {
                let mut list = builder.nil()?;
                if let Some(topology) = host_system_info().cpu_topology.as_ref() {
                    for coord in topology.coords().iter().rev() {
                        if coord.logical >= 0 {
                            let logical = builder.signed_integer(i64::from(coord.logical))?;
                            let group = builder.signed_integer(1)?;
                            let pair = builder.tuple(&[logical, group])?;
                            list = builder.cons(pair, list)?;
                        }
                    }
                }
                list
            }
            Query::CpuQuota => builder.atom(Atom::known("unknown"))?,
            Query::CheckIo => {
                let max_fds = host_system_info().nofile_limit;
                let zero = builder.small(0)?;
                let false_atom = builder.atom(Atom::known("false"))?;
                let true_atom = builder.atom(Atom::known("true"))?;
                let max_fds_val = builder.signed_integer(max_fds)?;

                let pairs = [
                    (
                        builder.atom(Atom::known("name"))?,
                        builder.atom(Atom::known("erts_poll"))?,
                    ),
                    (
                        builder.atom(Atom::known("primary"))?,
                        builder.atom(Atom::known("epoll"))?,
                    ),
                    (builder.atom(Atom::known("kernel_poll"))?, false_atom),
                    (builder.atom(Atom::known("memory_size"))?, zero),
                    (builder.atom(Atom::known("total_poll_set_size"))?, zero),
                    (builder.atom(Atom::known("lazy_updates"))?, false_atom),
                    (builder.atom(Atom::known("pending_updates"))?, zero),
                    (builder.atom(Atom::known("batch_updates"))?, false_atom),
                    (builder.atom(Atom::known("concurrent_updates"))?, true_atom),
                    (builder.atom(Atom::known("fallback"))?, false_atom),
                    (builder.atom(Atom::known("max_fds"))?, max_fds_val),
                    (builder.atom(Atom::known("active_fds"))?, zero),
                    (builder.atom(Atom::known("poll_threads"))?, zero),
                ];
                let mut proplist = builder.nil()?;
                for (k, v) in pairs.into_iter().rev() {
                    let tuple = builder.tuple(&[k, v])?;
                    proplist = builder.cons(tuple, proplist)?;
                }
                let nil = builder.nil()?;
                builder.cons(proplist, nil)?
            }
        };
        builder.select_result(result)
    })
}

/// The ERTS version shipped by the pinned OTP (OTP 29.0.5 -> erts-17.0.5;
/// authority: the mise install's `releases/*/start_erl.data`, the same
/// mapping `xtask/src/install.rs::erts_vsn_for_otp` reads when it creates
/// the `erts-17.0.5/` install symlinks).
///
/// `system_info(version)` MUST report this, not a DREAM version: real
/// programs build paths and tokens from it -- `peer:start/1` resolves
/// `$ROOT/erts-VSN/bin/erlexec`, rebar3 exports `ERLANG_ERTS_VER` and
/// computes NIF include dirs from `erts-VSN/include`, `mix release` /
/// relx stamp `erts-VSN` into release boot data, mnesia keys dets
/// bchunk transfers on the exact string, and `erl_boot_server` refuses
/// mismatched network boots. Nothing in OTP parses it numerically
/// (survey 2026-06-12: only ancient-version prefix matches in merl and
/// rebar3, benign for 17.x). DREAM identity lives in `system_version`
/// and the CLI banners instead -- the same posture as the `"machine"`
/// arm returning `"BEAM"`.
pub(crate) const PINNED_ERTS_VERSION: &str = "17.0.5";

/// The driver ABI version, reported by `system_info(driver_version)` as a
/// charlist `"MAJOR.MINOR"`. Tracks ERTS, not OTP: OTP 29 pins
/// `ERL_DRV_EXTENDED_{MAJOR,MINOR}_VERSION = 3.3`
/// (`erl_driver.h`). Bump with the OTP version
/// when `mise.toml` moves.
const DRIVER_VERSION: &str = "3.3";

/// The NIF ABI version, reported by `system_info(nif_version)` as a charlist
/// `"MAJOR.MINOR"`. OTP 29 pins `ERL_NIF_{MAJOR,MINOR}_VERSION = 2.18`
/// (`erl_nif.h`). Bump with the OTP version.
const NIF_VERSION: &str = "2.18";

fn read_nofile_limit() -> Option<i64> {
    #[cfg(target_os = "linux")]
    {
        let contents = std::fs::read_to_string("/proc/self/limits").ok()?;
        for line in contents.lines() {
            if line.starts_with("Max open files") {
                let val = line
                    .split_whitespace()
                    .skip(3)
                    .find(|s| s.chars().all(|c| c.is_ascii_digit()))
                    .and_then(|s| s.parse::<i64>().ok())?;
                return Some(val);
            }
        }
        None
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

struct HostSystemInfo {
    cpu_topology: Option<crate::cpu_topology::CpuTopology>,
    logical_processors: i64,
    nofile_limit: i64,
}

impl HostSystemInfo {
    fn detect() -> Self {
        let logical_processors = crate::cpu_topology::online_count()
            .map(|count| count as i64)
            .unwrap_or_else(|| {
                std::thread::available_parallelism()
                    .map(|parallelism| parallelism.get() as i64)
                    .unwrap_or(1)
            });
        Self {
            cpu_topology: crate::cpu_topology::detect(),
            logical_processors,
            nofile_limit: read_nofile_limit().unwrap_or(524_288),
        }
    }
}

/// Prepare the detected topology directly from the existing host cache.
///
/// # Errors
/// Returns a build capacity refusal before any caller or VM state changes.
pub fn prepare_detected_cpu_topology()
-> Result<dreamvm_term::PreparedTermBuildPlan, dreamvm_term::RegionSetTermBuildRejection> {
    match host_system_info().cpu_topology.as_ref() {
        Some(topology) => topology.prepare_term_plan(),
        None => dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _roots| {
            let value = builder.atom(erly_symbols::Atom::known("undefined"))?;
            builder.select_result(value)
        }),
    }
}

/// Prepare the detected internal CPU topology coordinates from the existing host cache.
///
/// # Errors
/// Returns a build capacity refusal before any caller or VM state changes.
pub fn prepare_detected_internal_cpu_topology()
-> Result<dreamvm_term::PreparedTermBuildPlan, dreamvm_term::RegionSetTermBuildRejection> {
    match host_system_info().cpu_topology.as_ref() {
        Some(topology) => topology.prepare_internal_term_plan(),
        None => dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _roots| {
            let value = builder.atom(erly_symbols::Atom::known("undefined"))?;
            builder.select_result(value)
        }),
    }
}

fn host_system_info() -> &'static HostSystemInfo {
    static HOST_SYSTEM_INFO: std::sync::OnceLock<HostSystemInfo> = std::sync::OnceLock::new();
    HOST_SYSTEM_INFO.get_or_init(HostSystemInfo::detect)
}

pub(crate) fn warm_host_system_info() {
    let _ = host_system_info();
}

#[cfg(test)]
mod tests {
    #[test]
    fn host_system_info_reuses_the_warmed_snapshot() {
        super::warm_host_system_info();
        let first = super::host_system_info();
        let second = super::host_system_info();
        assert!(std::ptr::eq(first, second));
        assert!(first.logical_processors > 0);
    }
}
