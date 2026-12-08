#![forbid(unsafe_code)]

//! Auto-persisted private (`0o700`) `PrevalidatedBootImage` disk cache for
//! standard embedded OTP and Elixir CLI launches.

use std::fs::{self, File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use dreamvm_core_code::{EMBEDDED_ELIXIR_LIB, RuntimeBundle, RuntimeProfile};
use dreamvm_host_runtime::config::{EnvTuple, VmConfig, VmFlags};
use dreamvm_host_runtime::core_vm::PrevalidatedBootImage;
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;
use sha2::{Digest as _, Sha256};

use super::DaemonArgs;
use super::DaemonLaunchState;
use super::config::effective_beam_environment_value;
use super::guest_args::{GuestArgs, escaped};
use crate::core_engine::{
    dev_mode_hooks_active, has_static_boot_snapshot, runner_support_modules_fingerprint,
};
use crate::release_layout::ReleaseLayout;

const MAX_BOOT_CACHE_ENTRIES: usize = 8;
/// Largest snapshot persisted or admitted for reading; real images are a few MiB.
const MAX_BOOT_SNAPSHOT_BYTES: u64 = 256 << 20;
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum BootCacheProfile {
    Otp,
    Elixir,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum ErlStartInstruction {
    S {
        module: String,
        function: String,
        args: Vec<String>,
    },
    TerminalS {
        module: String,
        function: String,
        args: Vec<String>,
    },
    Run {
        module: String,
        function: String,
        args: Vec<String>,
    },
    Eval(String),
}

#[derive(Clone, Debug, Default)]
pub(super) struct ParsedBootArgs {
    pub(super) raw_flags: Vec<(String, Vec<String>)>,
    pub(super) start_instructions: Vec<ErlStartInstruction>,
    pub(super) plain_args: Vec<String>,
}

pub(super) struct BootCacheSelection {
    pub(super) profile: BootCacheProfile,
    pub(super) cache_dir: PathBuf,
    pub(super) snap_path: PathBuf,
    pub(super) parsed: ParsedBootArgs,
    /// The arguments the image at `snap_path` is captured with.
    pub(super) capture_args: GuestArgs,
}

pub(super) fn boot_cache_disabled() -> bool {
    std::env::var("DREAMVM_NO_BOOT_CACHE").as_deref() == Ok("1")
}

pub(super) fn current_uid() -> u32 {
    #[cfg(unix)]
    {
        rustix::process::getuid().as_raw()
    }
    #[cfg(not(unix))]
    {
        0
    }
}

pub(super) fn private_cache_subdir(leaf: &str) -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|home| PathBuf::from(home).join(".cache"))
        })?;
    Some(
        base.join("dreamvm")
            .join(leaf)
            .join(format!("u{}", current_uid())),
    )
}

pub(super) fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

        let meta = fs::symlink_metadata(dir)?;
        if !meta.is_dir() {
            return Err(std::io::Error::other(
                "cache directory path is not a directory",
            ));
        }
        let uid = current_uid();
        if meta.uid() != uid {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "cache directory is not owned by the current user",
            ));
        }
        if (meta.mode() & 0o777) != 0o700 {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(())
}

pub(super) fn next_unique_tmp_path(dir: &Path, stem: &str) -> PathBuf {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    dir.join(format!(
        "{stem}.tmp.{}.{}.{}",
        std::process::id(),
        seq,
        nanos & 0xFFFF_FFFF
    ))
}

pub(super) fn write_bytes_atomic(
    dir: &Path,
    final_path: &Path,
    bytes: &[u8],
) -> std::io::Result<()> {
    ensure_private_dir(dir)?;
    let stem = final_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("cache");
    let tmp_path = next_unique_tmp_path(dir, stem);
    write_bytes_atomic_via(final_path, &tmp_path, bytes)
}

/// Create `tmp_path` exclusively, fill it and rename it onto `final_path`.
fn write_bytes_atomic_via(final_path: &Path, tmp_path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    // A failed exclusive create means the path is not ours: leave it alone.
    let mut file = opts.open(tmp_path)?;
    let write_res = (|| -> std::io::Result<()> {
        file.write_all(bytes)?;
        file.flush()?;
        fs::rename(tmp_path, final_path)?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(tmp_path);
    }
    write_res
}

pub(super) fn enforce_bounded_cache(
    dir: &Path,
    ext: &str,
    max_entries: usize,
    keep_path: Option<&Path>,
) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<(SystemTime, PathBuf)> = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        if keep_path.is_some_and(|keep| keep == path) {
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some(ext) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
        entries.push((mtime, path));
    }
    let target_existing = if keep_path.is_some() {
        max_entries.saturating_sub(1)
    } else {
        max_entries
    };
    if entries.len() <= target_existing {
        return;
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let to_remove = entries.len().saturating_sub(target_existing);
    for (_, path) in entries.into_iter().take(to_remove) {
        let _ = fs::remove_file(path);
    }
}

pub(super) fn boot_cache_key(
    profile: BootCacheProfile,
    bundle: &RuntimeBundle,
    unicode_stdio: bool,
    capture_args: &GuestArgs,
) -> Option<String> {
    let otp = bundle.otp_archive()?;
    let elixir_sha = match profile {
        BootCacheProfile::Otp => bundle.elixir_archive().map(|elx| elx.sha256()),
        BootCacheProfile::Elixir => Some(bundle.elixir_archive()?.sha256()),
    };
    let mut hasher = Sha256::new();
    hasher.update(b"boot-cache-v5\0");
    hasher.update(dreamvm_host_runtime::core_vm::SNAPSHOT_FORMAT_VERSION.to_le_bytes());
    hasher.update([match profile {
        BootCacheProfile::Otp => b'O',
        BootCacheProfile::Elixir => b'E',
    }]);
    hasher.update([u8::from(unicode_stdio)]);
    hasher.update([std::mem::size_of::<usize>() as u8]);
    hasher.update([u8::from(cfg!(target_endian = "little"))]);
    hasher.update(std::env::consts::ARCH.as_bytes());
    hasher.update([0]);
    hasher.update(runner_support_modules_fingerprint());
    for arg in capture_args.boot_args() {
        hasher.update(arg.as_os_str().as_encoded_bytes());
        hasher.update([0]);
    }
    // The image holds modules as loaded, with the Erlang functions a native
    // BIF replaces patched to call it, so another BIF set must not reuse it.
    let registry = dreamvm_core_bif::CoreBifRegistry::static_slot_count();
    for slot in 0..registry {
        if let Some((m, f, arity)) = dreamvm_core_bif::CoreBifRegistry::slot_mfa(slot) {
            let declines = dreamvm_core_bif::CoreBifRegistry::declines_to_erlang(m, f, arity);
            hasher.update(m.as_bytes());
            hasher.update([0]);
            hasher.update(f.as_bytes());
            hasher.update([0, arity, u8::from(declines)]);
        }
    }
    hasher.update(otp.sha256().as_bytes());
    hasher.update([0]);
    if let Some(es) = elixir_sha {
        hasher.update(es.as_bytes());
    }
    let digest: [u8; 32] = hasher.finalize().into();
    Some(encode_hex(&digest))
}

pub(super) fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// What `init:parse_boot_args/1` makes of `guest`, or `None` when an argument is
/// not UTF-8, a `-S` names no module, or an `-eval` does not have exactly one
/// operand: `init` itself handles those. It folds one operand to the expression
/// and several to a list, which `init:start_it/1` cannot scan, so a launch that
/// splits an expression fails there and must do so on a cached boot too.
pub(super) fn parse_guest_args(guest: &GuestArgs) -> Option<ParsedBootArgs> {
    fn mfa(mut words: Vec<String>) -> Option<(String, String, Vec<String>)> {
        let args = words.split_off(words.len().min(2));
        let mut words = words.into_iter();
        let module = words.next()?;
        Some((
            module,
            words.next().unwrap_or_else(|| "start".to_owned()),
            args,
        ))
    }

    let mut parsed = ParsedBootArgs::default();
    for (name, values) in &guest.flags {
        let values: Option<Vec<String>> = values
            .iter()
            .map(|value| value.as_os_str().to_str().map(str::to_owned))
            .collect();
        let values = values?;
        match name.as_str() {
            "-s" => {
                if let Some((module, function, args)) = mfa(values) {
                    parsed.start_instructions.push(ErlStartInstruction::S {
                        module,
                        function,
                        args,
                    });
                }
            }
            "-run" => {
                if let Some((module, function, args)) = mfa(values) {
                    parsed.start_instructions.push(ErlStartInstruction::Run {
                        module,
                        function,
                        args,
                    });
                }
            }
            "-eval" => {
                let [expression] = values.as_slice() else {
                    return None;
                };
                parsed
                    .start_instructions
                    .push(ErlStartInstruction::Eval(expression.clone()));
            }
            name => parsed
                .raw_flags
                .push((name.strip_prefix('-')?.to_owned(), values)),
        }
    }
    if let Some(arguments) = guest.running_s() {
        let words: Option<Vec<String>> = arguments
            .iter()
            .map(|word| escaped(word).into_string().ok())
            .collect();
        let (module, function, mut args) = mfa(words?)?;
        // `init` turns `\--` back into `--` in the function's arguments only.
        for arg in args.iter_mut().filter(|arg| *arg == "\\--") {
            "--".clone_into(arg);
        }
        parsed
            .start_instructions
            .push(ErlStartInstruction::TerminalS {
                module,
                function,
                args,
            });
    }
    let plain: Result<Vec<String>, _> = guest
        .plain_args()
        .into_iter()
        .map(std::ffi::OsString::into_string)
        .collect();
    parsed.plain_args = plain.ok()?;
    Some(parsed)
}

/// Whether a `.erlang` file would run on a boot that has not disabled it.
///
/// `c:erlangrc/0` (the boot script's `{apply, {c, erlangrc, []}}`) reads
/// `.erlang` from the `-home` directory and from
/// `filename:basedir(user_config, "erlang")`. The working directory is checked
/// too, which the pinned OTP no longer reads; looking at more places than OTP
/// does only keeps a boot out of the cache.
fn dot_erlang_exists_for_clean_boot(
    args: &DaemonArgs,
    raw_flags: &[(String, Vec<String>)],
) -> bool {
    let home = raw_flags
        .iter()
        .rfind(|(flag, vals)| flag == "home" && !vals.is_empty())
        .and_then(|(_, vals)| vals.last())
        .filter(|v| !v.is_empty())
        .map(std::ffi::OsString::from)
        .or_else(|| effective_beam_environment_value(args, "HOME"));
    let environment = |name: &str| effective_beam_environment_value(args, name);
    startup_file_dirs(
        Platform::HOST,
        home,
        environment("HOME"),
        environment("XDG_CONFIG_HOME"),
        environment("APPDATA"),
    )
    .iter()
    .any(|dir| dir.join(".erlang").is_file())
}

/// The operating-system families `filename:basedir/3` distinguishes.
#[derive(Clone, Copy)]
enum Platform {
    Linux,
    Macos,
    Windows,
}

impl Platform {
    const HOST: Self = if cfg!(windows) {
        Self::Windows
    } else if cfg!(target_os = "macos") {
        Self::Macos
    } else {
        Self::Linux
    };
}

/// The directories `.erlang` is searched in: the working directory, the
/// `-home` value, and `filename:basedir(user_config, "erlang")`.
///
/// The user config base follows `filename.erl`: `XDG_CONFIG_HOME` on Linux and
/// `APPDATA` on Windows when set, otherwise (and always on macOS) a directory
/// under `HOME`, which is the first `-home` value when `HOME` is unset.
fn startup_file_dirs(
    platform: Platform,
    home: Option<std::ffi::OsString>,
    env_home: Option<std::ffi::OsString>,
    xdg_config_home: Option<std::ffi::OsString>,
    appdata: Option<std::ffi::OsString>,
) -> Vec<PathBuf> {
    let under_home = |dir: &str| {
        env_home
            .as_ref()
            .or(home.as_ref())
            .map(|home| Path::new(home).join(dir))
    };
    let user_config = match platform {
        Platform::Windows => appdata.map(PathBuf::from).or_else(|| under_home("Roaming")),
        Platform::Macos => under_home("Library/Application Support"),
        Platform::Linux => xdg_config_home
            .map(PathBuf::from)
            .or_else(|| under_home(".config")),
    };
    [
        Some(PathBuf::new()),
        home.as_ref().map(PathBuf::from),
        user_config.map(|dir| dir.join("erlang")),
    ]
    .into_iter()
    .flatten()
    .collect()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn select_boot_cache(
    args: &DaemonArgs,
    launch_state: &DaemonLaunchState,
    config: &VmConfig,
    release_layout: Option<&ReleaseLayout>,
    vm_flags: &VmFlags,
    env_tuples: &[EnvTuple],
    bundle: &RuntimeBundle,
    bindir: &Path,
    guest: &GuestArgs,
    unicode_stdio: bool,
) -> Option<BootCacheSelection> {
    if boot_cache_disabled() || has_static_boot_snapshot() || dev_mode_hooks_active() {
        return None;
    }
    if !launch_state.erlexec_prepared || args.check || args.shell {
        return None;
    }
    if release_layout.is_some() || args.vm_args.is_some() {
        return None;
    }
    if args.otp_root.is_some()
        || config.toolchain_otp_root.is_some()
        || config.toolchain_elixir_root.is_some()
        || std::env::var_os("DREAMVM_OTP_ROOT").is_some_and(|v| !v.is_empty())
        || std::env::var_os("DREAMVM_ELIXIR_ROOT").is_some_and(|v| !v.is_empty())
        || effective_beam_environment_value(args, "ERL_LIBS").is_some()
    {
        return None;
    }
    if bundle.otp_archive().is_none() || !bundle.applications().is_empty() {
        return None;
    }
    if !config.code_paths.is_empty()
        || config.node.is_some()
        || config.cookie.is_some()
        || !config.boot.start_apps.is_empty()
        || config.health.enabled
        || config.logging.level != "notice"
    {
        return None;
    }
    if !args.start.is_empty()
        || !args.sys_config.is_empty()
        || !args.boot_app.is_empty()
        || !args.boot_var.is_empty()
    {
        return None;
    }
    if env_tuples.len() != 1 {
        return None;
    }
    if config.scheduler.scheduler_count.is_some()
        || config.scheduler.scheduler_online_count.is_some()
        || config.scheduler.scheduler_percentages.is_some()
        || config.scheduler.max_processes.is_some()
        || config.scheduler.max_atoms.is_some()
        || config.scheduler.max_ets_tables.is_some()
        || config.scheduler.max_ports.is_some()
        || config.scheduler.max_memory.is_some()
        || config.scheduler.default_max_heap_words != 0
        || config.scheduler.dirty_cpu_schedulers.is_some()
        || config.scheduler.dirty_cpu_schedulers_online.is_some()
        || config.scheduler.dirty_cpu_percentages.is_some()
        || config.scheduler.async_threads.is_some()
        || config.dirty_io_schedulers != 10
        || config.scheduler.slice_reductions
            != dreamvm_host_runtime::config::SlicePolicyConfig::default()
        || std::env::var_os("DREAMVM_SCHEDULERS").is_some_and(|v| !v.is_empty())
        || std::env::var_os("ERL_MAX_PORTS").is_some_and(|v| !v.is_empty())
        || std::env::var_os("ERL_MAX_ETS_TABLES").is_some_and(|v| !v.is_empty())
        || std::env::var_os("ERL_THREAD_POOL_SIZE").is_some_and(|v| !v.is_empty())
    {
        return None;
    }
    if vm_flags.debugger_enabled
        || vm_flags.debugger_line_breakpoints.is_some()
        || vm_flags.coverage_mode.is_some()
        || vm_flags.max_ports.is_some()
        || vm_flags.max_tables.is_some()
        || vm_flags.dirty_io_schedulers.is_some()
        || vm_flags.dirty_cpu_schedulers.is_some()
        || vm_flags.dirty_cpu_schedulers_online.is_some()
        || vm_flags.dirty_cpu_percentages.is_some()
        || vm_flags.dist_buf_busy_limit.is_some()
        || vm_flags.warning_map.is_some()
        || vm_flags.filename_encoding.is_some()
        || vm_flags.filename_warning_mode.is_some()
        || vm_flags.printable_range.is_some()
        || vm_flags.atom_table_size.is_some()
        || vm_flags.async_threads.is_some()
    {
        return None;
    }

    let parsed = parse_guest_args(guest)?;

    let mut saw_elixir_root = false;
    let mut saw_noshell_or_noinput = false;
    let mut has_no_dot_erlang = false;
    let mut saw_boot = false;
    let root_flag = parsed
        .raw_flags
        .iter()
        .find(|(flag, _)| flag == "root")
        .and_then(|(_, vals)| vals.first().map(String::as_str));

    for (flag, vals) in &parsed.raw_flags {
        match flag.as_str() {
            "root" | "bindir" | "progname" | "home" => {}
            "noshell" | "noinput" => {
                saw_noshell_or_noinput = true;
            }
            "boot" => {
                // `init` uses the first `-boot` occurrence (`lists:keyfind`), so
                // later ones cannot change which script boots.
                if saw_boot {
                    continue;
                }
                saw_boot = true;
                let [val] = vals.as_slice() else {
                    return None;
                };
                let shadowed = Path::new(&format!("{val}.boot")).is_file();
                match boot_script_name(val, root_flag, shadowed) {
                    Some("no_dot_erlang") => has_no_dot_erlang = true,
                    Some("start_clean") => {}
                    _ => return None,
                }
            }
            "elixir_root" => {
                let [val] = vals.as_slice() else {
                    return None;
                };
                if val != EMBEDDED_ELIXIR_LIB {
                    return None;
                }
                saw_elixir_root = true;
            }
            // Validated below by exact `-pa` group parity against the capture.
            "pa" => {}
            _ => return None,
        }
    }

    if !has_no_dot_erlang && dot_erlang_exists_for_clean_boot(args, &parsed.raw_flags) {
        return None;
    }
    if !saw_noshell_or_noinput {
        return None;
    }

    let profile = if saw_elixir_root {
        let [first, second] = parsed.start_instructions.as_slice() else {
            return None;
        };
        let is_dreamvm_boot = matches!(
            first,
            ErlStartInstruction::S { module, function, args }
                if module == "dreamvm_boot" && function == "start" && args.is_empty()
        );
        let is_elixir_cli = matches!(
            second,
            ErlStartInstruction::S { module, function, args }
                if module == "elixir" && function == "start_cli" && args.is_empty()
        );
        if !is_dreamvm_boot
            || !is_elixir_cli
            || !matches!(bundle.profile(), RuntimeProfile::Elixir)
            || bundle.elixir_archive().is_none()
        {
            return None;
        }
        BootCacheProfile::Elixir
    } else {
        let first = parsed.start_instructions.first()?;
        let is_dreamvm_boot = matches!(
            first,
            ErlStartInstruction::S { module, function, args }
                if module == "dreamvm_boot" && function == "start" && args.is_empty()
        );
        if !is_dreamvm_boot {
            return None;
        }
        BootCacheProfile::Otp
    };

    let capture_args = super::core_daemon::standard_boot_capture_args(profile, bundle, bindir)?;
    // Require exact `-pa` group parity between the launch and the snapshot
    // capture so cached boots always observe the same `code:get_path/0` and
    // `code:lib_dir/1` as uncached boots.
    if !guest.groups("pa").eq(capture_args.groups("pa")) {
        return None;
    }

    let cache_dir = std::env::var_os("DREAMVM_BOOT_CACHE_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| private_cache_subdir("boot-cache"))?;
    let key = boot_cache_key(profile, bundle, unicode_stdio, &capture_args)?;
    let snap_path = cache_dir.join(format!("{key}.snap"));
    Some(BootCacheSelection {
        profile,
        cache_dir,
        snap_path,
        parsed,
        capture_args,
    })
}

/// Load a cached snapshot from `cache_dir`, which must pass the same private
/// directory check as a write because the snapshot carries code.
///
/// A rejected snapshot is left in place for the cold boot's atomic
/// [`store_cached_snapshot`] to replace: removing it here would race a writer
/// publishing a valid replacement at the same path.
pub(super) fn try_load_cached_snapshot(
    cache_dir: &Path,
    snap_path: &Path,
) -> Option<PrevalidatedBootImage> {
    ensure_private_dir(cache_dir).ok()?;
    decode_snapshot(snap_path, &read_snapshot_bounded(snap_path)?)
}

fn decode_snapshot(snap_path: &Path, bytes: &[u8]) -> Option<PrevalidatedBootImage> {
    match PrevalidatedBootImage::from_bytes(bytes) {
        Ok(image) => Some(image),
        Err(err) => {
            tracing::debug!(
                path = %snap_path.display(),
                error = %err,
                "ignoring invalid or corrupt boot cache snapshot"
            );
            None
        }
    }
}

/// Read a regular snapshot file through one handle, never past the size limit.
fn read_snapshot_bounded(snap_path: &Path) -> Option<Vec<u8>> {
    use std::io::Read as _;
    let file = File::open(snap_path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_BOOT_SNAPSHOT_BYTES {
        return None;
    }
    let mut bytes = Vec::with_capacity(usize::try_from(meta.len()).ok()?);
    file.take(MAX_BOOT_SNAPSHOT_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= MAX_BOOT_SNAPSHOT_BYTES).then_some(bytes)
}

/// Persist encoded snapshot `bytes`. Pruning deletes files, so the directory
/// must pass the private-directory check before either step.
pub(super) fn store_cached_snapshot(cache_dir: &Path, snap_path: &Path, bytes: &[u8]) {
    if bytes.len() as u64 > MAX_BOOT_SNAPSHOT_BYTES {
        tracing::debug!(
            len = bytes.len(),
            "not persisting an oversized boot snapshot"
        );
        return;
    }
    if let Err(err) = ensure_private_dir(cache_dir) {
        tracing::debug!(
            path = %cache_dir.display(),
            error = %err,
            "not persisting a boot cache snapshot outside a private directory"
        );
        return;
    }
    if let Err(err) = write_bytes_atomic(cache_dir, snap_path, bytes) {
        tracing::debug!(
            path = %snap_path.display(),
            error = %err,
            "failed to persist boot cache snapshot"
        );
        return;
    }
    enforce_bounded_cache(cache_dir, "snap", MAX_BOOT_CACHE_ENTRIES, Some(snap_path));
}

/// Name of the stock boot script `-boot` selects, or `None` for any other
/// file. Init reads `<operand>.boot` as given first (relative to the working
/// directory) and only then falls back to `<root>/bin/`, so a bare name is the
/// stock script only when no such local file exists (`shadowed`). A `$ROOT/`
/// operand or a path under the runtime root's `bin` names the script directly.
fn boot_script_name<'a>(value: &'a str, root: Option<&str>, shadowed: bool) -> Option<&'a str> {
    let name = if let Some(name) = value.strip_prefix("$ROOT/") {
        name
    } else if let Some(name) = root
        .and_then(|root| value.strip_prefix(root))
        .and_then(|rest| rest.strip_prefix("/bin/"))
    {
        name
    } else if shadowed {
        return None;
    } else {
        value
    };
    matches!(name, "no_dot_erlang" | "start_clean").then_some(name)
}

pub(super) fn raw_flags_to_etf(raw_flags: &[(String, Vec<String>)]) -> EtfTerm {
    let items = raw_flags
        .iter()
        .map(|(flag, vals)| {
            let atom =
                Atom::from_utf8(flag.as_bytes()).unwrap_or_else(|_| Atom::known("undefined"));
            let val_terms = vals
                .iter()
                .map(|v| EtfTerm::Binary(v.as_bytes().to_vec()))
                .collect();
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(atom),
                EtfTerm::List {
                    elements: val_terms,
                    tail: Box::new(EtfTerm::Nil),
                },
            ])
        })
        .collect();
    EtfTerm::List {
        elements: items,
        tail: Box::new(EtfTerm::Nil),
    }
}

pub(super) fn plain_args_to_etf(plain_args: &[String]) -> EtfTerm {
    let items = plain_args
        .iter()
        .map(|a| EtfTerm::Binary(a.as_bytes().to_vec()))
        .collect();
    EtfTerm::List {
        elements: items,
        tail: Box::new(EtfTerm::Nil),
    }
}

pub(super) fn erl_instructions_to_etf(instructions: &[ErlStartInstruction]) -> EtfTerm {
    let items = instructions
        .iter()
        .map(|instr| match instr {
            ErlStartInstruction::S {
                module,
                function,
                args,
            } => mfa_instr_etf("s", module, function, args),
            ErlStartInstruction::TerminalS {
                module,
                function,
                args,
            } => mfa_instr_etf("terminal_s", module, function, args),
            ErlStartInstruction::Run {
                module,
                function,
                args,
            } => mfa_instr_etf("run", module, function, args),
            ErlStartInstruction::Eval(expr) => EtfTerm::Tuple(vec![
                EtfTerm::Atom(Atom::known("eval")),
                EtfTerm::Binary(expr.as_bytes().to_vec()),
            ]),
        })
        .collect();
    EtfTerm::List {
        elements: items,
        tail: Box::new(EtfTerm::Nil),
    }
}

fn mfa_instr_etf(tag: &str, module: &str, function: &str, args: &[String]) -> EtfTerm {
    let tag_atom = Atom::from_utf8(tag.as_bytes()).unwrap_or_else(|_| Atom::known("s"));
    let mod_atom = Atom::from_utf8(module.as_bytes()).unwrap_or_else(|_| Atom::known("undefined"));
    let fun_atom =
        Atom::from_utf8(function.as_bytes()).unwrap_or_else(|_| Atom::known("undefined"));
    let arg_terms = args
        .iter()
        .map(|a| EtfTerm::Binary(a.as_bytes().to_vec()))
        .collect();
    EtfTerm::Tuple(vec![
        EtfTerm::Atom(tag_atom),
        EtfTerm::Atom(mod_atom),
        EtfTerm::Atom(fun_atom),
        EtfTerm::List {
            elements: arg_terms,
            tail: Box::new(EtfTerm::Nil),
        },
    ])
}

#[cfg(test)]
mod tests {
    use super::super::guest_args::guest_flag;
    use super::*;

    #[test]
    fn guest_args_split_into_flags_instructions_and_plain_args() {
        let mut guest = GuestArgs {
            flags: vec![
                guest_flag("-root", ["/otp"]),
                guest_flag("-noshell", [""; 0]),
                guest_flag("-", ["beta"]),
                guest_flag("-s", ["dreamvm_boot"]),
                guest_flag("-run", ["my_mod", "go", "arg1"]),
                guest_flag("-eval", ["io:format(\"hi~n\"), halt(0)."]),
            ],
            bare: vec!["alpha".into()],
            ..GuestArgs::default()
        };
        let text = |words: &[&str]| words.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
        let parsed = parse_guest_args(&guest).unwrap();
        assert_eq!(
            parsed.raw_flags,
            [
                ("root".to_owned(), text(&["/otp"])),
                ("noshell".to_owned(), vec![]),
                (String::new(), text(&["beta"])),
            ]
        );
        assert_eq!(
            parsed.start_instructions,
            [
                ErlStartInstruction::S {
                    module: "dreamvm_boot".to_owned(),
                    function: "start".to_owned(),
                    args: vec![],
                },
                ErlStartInstruction::Run {
                    module: "my_mod".to_owned(),
                    function: "go".to_owned(),
                    args: text(&["arg1"]),
                },
                ErlStartInstruction::Eval("io:format(\"hi~n\"), halt(0).".to_owned()),
            ]
        );
        assert_eq!(parsed.plain_args, ["alpha"]);

        guest.terminal_s = Some(
            ["tool", "run", "--", "\\--", "-extra"]
                .map(Into::into)
                .into(),
        );
        let parsed = parse_guest_args(&guest).unwrap();
        assert_eq!(
            parsed.start_instructions.last(),
            Some(&ErlStartInstruction::TerminalS {
                module: "tool".to_owned(),
                function: "run".to_owned(),
                // As in OTP, both literals reach the program as `--`.
                args: text(&["--", "--", "-extra"]),
            })
        );

        // In the function's place, both name the atom `'\\--'`.
        for separator in ["--", "\\--"] {
            let guest = GuestArgs {
                terminal_s: Some(["tool", separator, separator].map(Into::into).into()),
                ..GuestArgs::default()
            };
            assert_eq!(
                parse_guest_args(&guest).unwrap().start_instructions,
                [ErlStartInstruction::TerminalS {
                    module: "tool".to_owned(),
                    function: "\\--".to_owned(),
                    args: text(&["--"]),
                }]
            );
        }

        guest.extra = vec!["x".into()];
        let parsed = parse_guest_args(&guest).unwrap();
        assert_eq!(parsed.start_instructions.len(), 3);
        assert_eq!(
            parsed.plain_args,
            ["alpha", "x", "++S", "tool", "run", "\\--", "\\--", "-extra"]
        );

        guest.extra.clear();
        guest.terminal_s = Some(Vec::new());
        assert!(parse_guest_args(&guest).is_none());
    }

    /// An image captured with other arguments holds another code path, so it
    /// is another cache entry.
    #[test]
    fn boot_cache_key_follows_the_capture_arguments() {
        let otp = dreamvm_core_code::EmbeddedArchive::from_files(
            dreamvm_core_code::EMBEDDED_OTP_ROOT,
            &[("lib/kernel-1.0/ebin/kernel.app", b"app")],
        );
        let bundle = RuntimeBundle::from_archives(
            RuntimeProfile::Otp,
            Some(otp),
            None,
            dreamvm_core_code::ApplicationBundle::empty(),
        )
        .expect("OTP bundle");
        let key = |args: &[&str]| {
            let args = GuestArgs {
                flags: vec![guest_flag(args[0], &args[1..])],
                ..GuestArgs::default()
            };
            boot_cache_key(BootCacheProfile::Otp, &bundle, false, &args).expect("key")
        };
        assert_eq!(key(&["-pa", "a/ebin"]), key(&["-pa", "a/ebin"]));
        assert_ne!(key(&["-pa", "a/ebin"]), key(&["-pa", "a/bin/../ebin"]));
        assert_ne!(key(&["-pa", "ab"]), key(&["-pa", "a", "b"]));
    }

    /// Launch and capture `-pa` groups must match exactly: an OTP launch on an
    /// Elixir bundle captures the bundle's Elixir `-pa` group, while an extra
    /// `-pa` group that does not belong to the OTP capture rejects caching.
    #[test]
    fn select_boot_cache_enforces_pa_group_parity_with_capture() {
        let otp = dreamvm_core_code::EmbeddedArchive::from_files(
            dreamvm_core_code::EMBEDDED_OTP_ROOT,
            &[("lib/kernel-1.0/ebin/kernel.app", b"app")],
        );
        let elixir = dreamvm_core_code::EmbeddedArchive::from_files(
            dreamvm_core_code::EMBEDDED_ELIXIR_ROOT,
            &[("lib/elixir/ebin/elixir.app", b"app")],
        );
        let bundle = RuntimeBundle::from_archives(
            RuntimeProfile::Elixir,
            Some(otp),
            Some(elixir),
            dreamvm_core_code::ApplicationBundle::empty(),
        )
        .expect("Elixir bundle");
        let bindir = Path::new("/__dream_embedded_otp__/erts-16.0/bin");
        let args = DaemonArgs::default();
        let launch_state = DaemonLaunchState {
            erlexec_prepared: true,
            ..DaemonLaunchState::default()
        };
        let config = VmConfig::default();
        let vm_flags = VmFlags::default();
        let env_tuples: [EnvTuple; 1] = [(
            "kernel".to_owned(),
            EtfTerm::Atom(Atom::from_static("logger_level")),
            EtfTerm::Atom(Atom::from_static("notice")),
        )];
        let embedded_elixir_ebin = format!("{EMBEDDED_ELIXIR_LIB}/elixir/ebin");
        let mut guest = GuestArgs {
            flags: vec![
                guest_flag("-pa", [&embedded_elixir_ebin]),
                guest_flag("-root", [dreamvm_core_code::EMBEDDED_OTP_ROOT]),
                guest_flag("-bindir", [bindir]),
                guest_flag("-progname", ["erl"]),
                guest_flag("-noshell", [""; 0]),
                guest_flag("-boot", ["$ROOT/no_dot_erlang"]),
                guest_flag("-s", ["dreamvm_boot", "start"]),
            ],
            ..GuestArgs::default()
        };
        let sel = select_boot_cache(
            &args,
            &launch_state,
            &config,
            None,
            &vm_flags,
            &env_tuples,
            &bundle,
            bindir,
            &guest,
            true,
        )
        .expect("matching OTP launch with bundle Elixir -pa is cacheable");
        assert_eq!(sel.profile, BootCacheProfile::Otp);
        assert!(sel.capture_args.groups("pa").any(|dirs| {
            dirs.iter()
                .any(|dir| dir.as_os_str() == &*embedded_elixir_ebin)
        }));

        guest
            .flags
            .insert(1, guest_flag("-pa", [&embedded_elixir_ebin]));
        assert!(
            select_boot_cache(
                &args,
                &launch_state,
                &config,
                None,
                &vm_flags,
                &env_tuples,
                &bundle,
                bindir,
                &guest,
                true,
            )
            .is_none(),
            "mismatched -pa groups must reject boot caching"
        );
    }

    #[test]
    fn bounded_cache_evicts_oldest_entries_above_cap() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path().join("u1000");
        ensure_private_dir(&dir).expect("create private dir");

        // Seed ten entries whose modification times run opposite to their
        // file names, so the assertion distinguishes mtime-ordered eviction
        // from a filename sort.
        for i in 0..10u64 {
            let p = dir.join(format!("entry_{i:02}.snap"));
            write_bytes_atomic(&dir, &p, b"stub").expect("write entry");
            let modified = std::time::SystemTime::UNIX_EPOCH
                + std::time::Duration::from_secs(60 * (9 - i) + 1);
            let handle = std::fs::OpenOptions::new()
                .write(true)
                .open(&p)
                .expect("open entry to set its modification time");
            handle
                .set_modified(modified)
                .expect("set explicit modification time");
        }

        let keep = dir.join("entry_09.snap");
        enforce_bounded_cache(&dir, "snap", MAX_BOOT_CACHE_ENTRIES, Some(&keep));
        let remaining: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("snap"))
            .map(|e| e.path())
            .collect();
        assert!(remaining.len() <= MAX_BOOT_CACHE_ENTRIES);
        assert!(keep.exists());
        // The oldest modification times go first even though they carry the
        // largest file names: the keep file plus the seven newest-mtime
        // seeded entries survive.
        for i in 0..10u64 {
            let entry = dir.join(format!("entry_{i:02}.snap"));
            let survives = matches!(i, 0..=6 | 9);
            assert_eq!(
                entry.exists(),
                survives,
                "entry_{i:02} retention contradicts oldest-first eviction"
            );
        }
    }

    /// A rejected snapshot is not unlinked: the cold boot that follows
    /// replaces it by atomic rename.
    #[test]
    fn a_corrupt_snapshot_is_rejected_and_replaced_by_the_next_store() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path().join("u1000");
        let snap = dir.join("bad.snap");
        write_bytes_atomic(&dir, &snap, b"NOT_A_VALID_SNAPSHOT").expect("write bad snap");
        assert!(try_load_cached_snapshot(&dir, &snap).is_none());
        assert_eq!(fs::read(&snap).expect("kept"), b"NOT_A_VALID_SNAPSHOT");
        store_cached_snapshot(&dir, &snap, b"REPLACEMENT");
        assert_eq!(fs::read(&snap).expect("replaced"), b"REPLACEMENT");
    }

    #[cfg(unix)]
    #[test]
    fn try_load_cached_snapshot_ignores_a_directory_that_fails_custody() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let real = tmp.path().join("elsewhere");
        fs::create_dir(&real).expect("real dir");
        fs::write(real.join("planted.snap"), b"NOT_A_VALID_SNAPSHOT").expect("planted snap");
        let link = tmp.path().join("u1000");
        std::os::unix::fs::symlink(&real, &link).expect("symlinked cache dir");

        assert!(try_load_cached_snapshot(&link, &link.join("planted.snap")).is_none());
        assert!(
            real.join("planted.snap").exists(),
            "a directory that fails custody is not read or modified"
        );

        // Storing a fresh snapshot there neither prunes nor publishes.
        for index in 0..=MAX_BOOT_CACHE_ENTRIES {
            fs::write(real.join(format!("other-{index}.snap")), b"x").expect("unrelated snap");
        }
        store_cached_snapshot(&link, &link.join("fresh.snap"), b"snapshot");
        for index in 0..=MAX_BOOT_CACHE_ENTRIES {
            assert!(real.join(format!("other-{index}.snap")).exists());
        }
        assert!(!real.join("fresh.snap").exists());
    }

    #[test]
    fn boot_script_name_accepts_only_the_stock_scripts_under_the_root() {
        assert_eq!(
            boot_script_name("no_dot_erlang", None, false),
            Some("no_dot_erlang")
        );
        assert_eq!(boot_script_name("no_dot_erlang", None, true), None);
        assert_eq!(
            boot_script_name("$ROOT/start_clean", None, true),
            Some("start_clean")
        );
        assert_eq!(
            boot_script_name("/otp/bin/start_clean", Some("/otp"), false),
            Some("start_clean")
        );
        assert_eq!(
            boot_script_name("/evil/start_clean", Some("/otp"), false),
            None
        );
        assert_eq!(boot_script_name("./start_clean", None, false), None);
        assert_eq!(
            boot_script_name("/otp/bin/other", Some("/otp"), false),
            None
        );
    }

    #[test]
    fn failed_snapshot_publication_keeps_existing_entries() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path().join("u1000");
        ensure_private_dir(&dir).expect("create private dir");
        for i in 0..MAX_BOOT_CACHE_ENTRIES {
            write_bytes_atomic(&dir, &dir.join(format!("e{i}.snap")), b"x").expect("seed");
        }
        // A non-empty directory at the final path makes the rename fail.
        let blocked = dir.join("new.snap");
        fs::create_dir_all(blocked.join("child")).expect("block path");
        store_cached_snapshot(&dir, &blocked, b"image");
        for i in 0..MAX_BOOT_CACHE_ENTRIES {
            assert!(dir.join(format!("e{i}.snap")).exists(), "entry {i} evicted");
        }
    }

    #[test]
    fn oversized_snapshot_entry_is_not_read() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path().join("u1000");
        ensure_private_dir(&dir).expect("create private dir");
        let snap = dir.join("big.snap");
        let file = File::create(&snap).expect("create sparse entry");
        file.set_len(MAX_BOOT_SNAPSHOT_BYTES + 1).expect("extend");
        assert!(read_snapshot_bounded(&snap).is_none());
        assert!(try_load_cached_snapshot(&dir, &snap).is_none());
        let sub = dir.join("dir.snap");
        fs::create_dir(&sub).expect("dir entry");
        assert!(read_snapshot_bounded(&sub).is_none());
    }

    #[test]
    fn snapshot_temporary_name_collision_leaves_the_incumbent() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path().join("u1000");
        ensure_private_dir(&dir).expect("create private dir");
        let occupied = dir.join("x.snap.tmp.occupied");
        fs::write(&occupied, b"incumbent").expect("incumbent");
        let result = write_bytes_atomic_via(&dir.join("x.snap"), &occupied, b"payload");
        assert!(result.is_err(), "exclusive create must refuse");
        assert_eq!(fs::read(&occupied).expect("incumbent kept"), b"incumbent");
    }

    /// `init` folds several `-eval` operands to a list its scanner rejects
    /// (`{not_character, Fragment}`), so such a launch is not served from the
    /// cache, which would join the fragments and run what `init` refuses.
    #[test]
    fn an_eval_split_into_fragments_is_left_to_init() {
        let guest = |operands: &[&str]| GuestArgs {
            flags: vec![guest_flag("-eval", operands.iter().copied())],
            ..GuestArgs::default()
        };
        assert!(parse_guest_args(&guest(&["halt()."])).is_some());
        assert!(parse_guest_args(&guest(&["io:format(\"a\"),", "halt()."])).is_none());
        assert!(parse_guest_args(&guest(&[])).is_none());
    }

    /// `c:erlangrc/0` searches `-home` and `filename:basedir(user_config, "erlang")`.
    #[test]
    fn startup_file_search_includes_the_user_config_directory() {
        let os = |text: &str| Some(std::ffi::OsString::from(text));
        let dirs = startup_file_dirs;
        let paths = |dirs: &[&str]| -> Vec<PathBuf> {
            std::iter::once(PathBuf::new())
                .chain(dirs.iter().map(PathBuf::from))
                .collect()
        };
        assert_eq!(
            dirs(
                Platform::Linux,
                os("/boot-home"),
                os("/env-home"),
                os("/xdg"),
                None
            ),
            paths(&["/boot-home", "/xdg/erlang"])
        );
        assert_eq!(
            dirs(Platform::Linux, None, os("/env-home"), None, None),
            paths(&["/env-home/.config/erlang"])
        );
        assert_eq!(dirs(Platform::Linux, None, None, None, None), paths(&[]));
        assert_eq!(
            dirs(
                Platform::Macos,
                os("/boot-home"),
                os("/env-home"),
                os("/xdg"),
                None
            ),
            paths(&["/boot-home", "/env-home/Library/Application Support/erlang"])
        );
        assert_eq!(
            dirs(
                Platform::Windows,
                None,
                os("/env-home"),
                None,
                os("/appdata")
            ),
            paths(&["/appdata/erlang"])
        );
    }

    /// With `HOME` unset, `filename:basedir/2` falls back to the `-home`
    /// argument (`basedir_join_home`), so `-home` alone also names the user
    /// config directory.
    #[test]
    fn an_explicit_home_alone_names_the_user_config_directory() {
        let home = || Some(std::ffi::OsString::from("/boot-home"));
        let paths = |dirs: &[&str]| -> Vec<PathBuf> {
            std::iter::once(PathBuf::new())
                .chain(dirs.iter().map(PathBuf::from))
                .collect()
        };
        assert_eq!(
            startup_file_dirs(Platform::Linux, home(), None, None, None),
            paths(&["/boot-home", "/boot-home/.config/erlang"])
        );
        assert_eq!(
            startup_file_dirs(Platform::Macos, home(), None, None, None),
            paths(&[
                "/boot-home",
                "/boot-home/Library/Application Support/erlang"
            ])
        );
        assert_eq!(
            startup_file_dirs(Platform::Windows, home(), None, None, None),
            paths(&["/boot-home", "/boot-home/Roaming/erlang"])
        );
    }

    /// A reader that rejects the snapshot it read leaves the path alone, so a
    /// snapshot published there in the meantime survives.
    #[test]
    fn rejecting_an_older_snapshot_keeps_a_concurrently_published_replacement() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path().join("u1000");
        let snap = dir.join("bad.snap");
        write_bytes_atomic(&dir, &snap, b"NOT_A_VALID_SNAPSHOT").expect("write bad snap");
        let older = read_snapshot_bounded(&snap).expect("read");

        // A concurrent writer publishes a snapshot of the same size.
        write_bytes_atomic(&dir, &snap, b"ANOTHER_VALID_SNAP!!").expect("replace");
        assert!(decode_snapshot(&snap, &older).is_none());
        assert_eq!(
            fs::read(&snap).expect("replacement survives"),
            b"ANOTHER_VALID_SNAP!!"
        );
    }
}
