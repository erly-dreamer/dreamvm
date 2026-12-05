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

#[derive(Clone, Debug)]
pub(super) struct ParsedBootArgs {
    pub(super) raw_flags: Vec<(String, Vec<String>)>,
    pub(super) start_instructions: Vec<ErlStartInstruction>,
    pub(super) plain_args: Vec<String>,
    pub(super) empty_terminal_s: bool,
}

#[derive(Clone, Debug)]
pub(super) struct BootCacheSelection {
    pub(super) profile: BootCacheProfile,
    pub(super) cache_dir: PathBuf,
    pub(super) snap_path: PathBuf,
    pub(super) parsed: ParsedBootArgs,
    /// The arguments the image at `snap_path` is captured with.
    pub(super) capture_boot_args: Vec<String>,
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
    capture_boot_args: &[String],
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
    for arg in capture_boot_args {
        hasher.update(arg.as_bytes());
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

/// Parses `boot_args` identically to OTP `init:parse_boot_args/1`.
pub(super) fn parse_boot_args_for_cache(boot_args: &[String]) -> ParsedBootArgs {
    let mut raw_flags: Vec<(String, Vec<String>)> = Vec::new();
    let mut start_instructions: Vec<ErlStartInstruction> = Vec::new();
    let mut plain_args: Vec<String> = Vec::new();
    let mut empty_terminal_s = false;

    let mut i = 0usize;
    while i < boot_args.len() {
        let tok = boot_args[i].as_str();
        if tok == "-extra" {
            plain_args.extend(boot_args[i + 1..].iter().cloned());
            break;
        }
        if tok == "--" {
            i += 1;
            continue;
        }
        if tok == "-s" || tok == "-run" {
            let is_s = tok == "-s";
            let (vals, next) = collect_flag_values(boot_args, i + 1);
            if !vals.is_empty() {
                let module = vals[0].clone();
                let function = vals.get(1).cloned().unwrap_or_else(|| "start".to_owned());
                let args = if vals.len() > 2 {
                    vals[2..].to_vec()
                } else {
                    Vec::new()
                };
                start_instructions.push(if is_s {
                    ErlStartInstruction::S {
                        module,
                        function,
                        args,
                    }
                } else {
                    ErlStartInstruction::Run {
                        module,
                        function,
                        args,
                    }
                });
            }
            i = next;
            continue;
        }
        if tok == "-eval" {
            let (vals, next) = collect_flag_values(boot_args, i + 1);
            start_instructions.push(ErlStartInstruction::Eval(vals.join(" ")));
            i = next;
            continue;
        }
        if tok == "-S" {
            let has_end = boot_args[i + 1..].iter().any(|a| a.as_str() == "--");
            if has_end {
                let (vals, next) = collect_flag_values(boot_args, i + 1);
                raw_flags.push(("S".to_owned(), vals));
                i = next;
                continue;
            }
            let rest: Vec<String> = boot_args[i + 1..]
                .iter()
                .map(|arg| {
                    if arg == "\\--" {
                        "--".to_owned()
                    } else {
                        arg.clone()
                    }
                })
                .collect();
            if let Some(module) = rest.first() {
                let function = rest.get(1).cloned().unwrap_or_else(|| "start".to_owned());
                let args = if rest.len() > 2 {
                    rest[2..].to_vec()
                } else {
                    Vec::new()
                };
                start_instructions.push(ErlStartInstruction::TerminalS {
                    module: module.clone(),
                    function,
                    args,
                });
            } else {
                empty_terminal_s = true;
            }
            break;
        }
        if let Some(flag_name) = tok.strip_prefix('-') {
            let (vals, next) = collect_flag_values(boot_args, i + 1);
            raw_flags.push((flag_name.to_owned(), vals));
            i = next;
            continue;
        }
        plain_args.push(tok.to_owned());
        i += 1;
    }

    ParsedBootArgs {
        raw_flags,
        start_instructions,
        plain_args,
        empty_terminal_s,
    }
}

fn collect_flag_values(boot_args: &[String], mut i: usize) -> (Vec<String>, usize) {
    let mut vals = Vec::new();
    while i < boot_args.len() {
        let tok = boot_args[i].as_str();
        if tok == "--" {
            return (vals, i + 1);
        }
        if tok == "-extra" || tok.starts_with('-') {
            break;
        }
        vals.push(boot_args[i].clone());
        i += 1;
    }
    (vals, i)
}

fn dot_erlang_exists_for_clean_boot(raw_flags: &[(String, Vec<String>)]) -> bool {
    if Path::new(".erlang").is_file() {
        return true;
    }
    let home_dir = raw_flags
        .iter()
        .rfind(|(flag, vals)| flag == "home" && !vals.is_empty())
        .and_then(|(_, vals)| vals.last())
        .filter(|v| !v.is_empty())
        .map(std::ffi::OsString::from)
        .or_else(|| std::env::var_os("HOME").filter(|v| !v.is_empty()));
    home_dir.is_some_and(|home| Path::new(&home).join(".erlang").is_file())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn select_boot_cache(
    args: &DaemonArgs,
    launch_state: &DaemonLaunchState,
    config: &VmConfig,
    release_layout: Option<&ReleaseLayout>,
    effective_vm_args: Option<&Path>,
    vm_flags: &VmFlags,
    env_tuples: &[EnvTuple],
    bundle: &RuntimeBundle,
    bindir: &Path,
    boot_args: &[String],
    unicode_stdio: bool,
) -> Option<BootCacheSelection> {
    if boot_cache_disabled() || has_static_boot_snapshot() || dev_mode_hooks_active() {
        return None;
    }
    if !launch_state.erlexec_prepared || args.check || args.shell {
        return None;
    }
    if release_layout.is_some() || effective_vm_args.is_some() {
        return None;
    }
    if args.otp_root.is_some()
        || config.toolchain_otp_root.is_some()
        || config.toolchain_elixir_root.is_some()
        || std::env::var_os("DREAMVM_OTP_ROOT").is_some_and(|v| !v.is_empty())
        || std::env::var_os("DREAMVM_ELIXIR_ROOT").is_some_and(|v| !v.is_empty())
        || std::env::var_os("ERL_LIBS").is_some_and(|v| !v.is_empty())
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

    let parsed = parse_boot_args_for_cache(boot_args);
    if parsed.empty_terminal_s {
        return None;
    }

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
            // Validated below by exact `-pa` group parity against `capture_boot_args`.
            "pa" => {}
            _ => return None,
        }
    }

    if !has_no_dot_erlang && dot_erlang_exists_for_clean_boot(&parsed.raw_flags) {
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

    let capture_boot_args =
        super::core_daemon::standard_boot_capture_args(profile, bundle, bindir)?;
    // Require exact `-pa` group parity between the launch and the snapshot
    // capture so cached boots always observe the same `code:get_path/0` and
    // `code:lib_dir/1` as uncached boots.
    let capture_parsed = parse_boot_args_for_cache(&capture_boot_args);
    fn pa_groups(raw_flags: &[(String, Vec<String>)]) -> Vec<&[String]> {
        raw_flags
            .iter()
            .filter(|(flag, _)| flag == "pa")
            .map(|(_, vals)| vals.as_slice())
            .collect()
    }
    if pa_groups(&parsed.raw_flags) != pa_groups(&capture_parsed.raw_flags) {
        return None;
    }

    let cache_dir = std::env::var_os("DREAMVM_BOOT_CACHE_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| private_cache_subdir("boot-cache"))?;
    let key = boot_cache_key(profile, bundle, unicode_stdio, &capture_boot_args)?;
    let snap_path = cache_dir.join(format!("{key}.snap"));
    Some(BootCacheSelection {
        profile,
        cache_dir,
        snap_path,
        parsed,
        capture_boot_args,
    })
}

/// Load a cached snapshot from `cache_dir`, which must pass the same private
/// directory check as a write because the snapshot carries code.
pub(super) fn try_load_cached_snapshot(
    cache_dir: &Path,
    snap_path: &Path,
) -> Option<PrevalidatedBootImage> {
    ensure_private_dir(cache_dir).ok()?;
    let bytes = read_snapshot_bounded(snap_path)?;
    match PrevalidatedBootImage::from_bytes(&bytes) {
        Ok(image) => Some(image),
        Err(err) => {
            tracing::debug!(
                path = %snap_path.display(),
                error = %err,
                "discarding invalid or corrupt boot cache snapshot"
            );
            let _ = fs::remove_file(snap_path);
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
    use super::*;

    #[test]
    fn parse_boot_args_separates_flags_instructions_and_plain_args() {
        let args: Vec<String> = [
            "-root",
            "/otp",
            "-noshell",
            "-boot",
            "no_dot_erlang",
            "-s",
            "dreamvm_boot",
            "start",
            "-run",
            "my_mod",
            "go",
            "arg1",
            "-eval",
            "io:format(\"hi~n\"),",
            "halt(0).",
            "-extra",
            "-e",
            "IO.puts(1)",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();

        let parsed = parse_boot_args_for_cache(&args);
        assert_eq!(
            parsed.raw_flags,
            vec![
                ("root".to_owned(), vec!["/otp".to_owned()]),
                ("noshell".to_owned(), vec![]),
                ("boot".to_owned(), vec!["no_dot_erlang".to_owned()]),
            ]
        );
        assert_eq!(
            parsed.start_instructions,
            vec![
                ErlStartInstruction::S {
                    module: "dreamvm_boot".to_owned(),
                    function: "start".to_owned(),
                    args: vec![],
                },
                ErlStartInstruction::Run {
                    module: "my_mod".to_owned(),
                    function: "go".to_owned(),
                    args: vec!["arg1".to_owned()],
                },
                ErlStartInstruction::Eval("io:format(\"hi~n\"), halt(0).".to_owned()),
            ]
        );
        assert_eq!(
            parsed.plain_args,
            vec!["-e".to_owned(), "IO.puts(1)".to_owned()]
        );
    }

    #[test]
    fn parse_boot_args_keeps_pre_extra_plain_args_lone_dash_and_terminal_s() {
        let args: Vec<String> = [
            "-noshell", "--", "alpha", "-", "beta", "-S", "my_tool", "run", "arg1", "\\--",
            "-extra", "arg2",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();

        let parsed = parse_boot_args_for_cache(&args);
        assert_eq!(
            parsed.raw_flags,
            vec![
                ("noshell".to_owned(), vec![]),
                ("".to_owned(), vec!["beta".to_owned()]),
            ]
        );
        assert_eq!(parsed.plain_args, vec!["alpha".to_owned()]);
        assert!(!parsed.empty_terminal_s);
        assert_eq!(
            parsed.start_instructions,
            vec![ErlStartInstruction::TerminalS {
                module: "my_tool".to_owned(),
                function: "run".to_owned(),
                args: vec![
                    "arg1".to_owned(),
                    "--".to_owned(),
                    "-extra".to_owned(),
                    "arg2".to_owned(),
                ],
            }]
        );

        let bare_s = parse_boot_args_for_cache(&["-noshell".to_owned(), "-S".to_owned()]);
        assert!(bare_s.empty_terminal_s);
        assert!(bare_s.start_instructions.is_empty());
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
            let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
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
        let base_otp_args = vec![
            "-pa".to_owned(),
            embedded_elixir_ebin.clone(),
            "-root".to_owned(),
            dreamvm_core_code::EMBEDDED_OTP_ROOT.to_owned(),
            "-bindir".to_owned(),
            bindir.to_string_lossy().into_owned(),
            "-progname".to_owned(),
            "erl".to_owned(),
            "-noshell".to_owned(),
            "-boot".to_owned(),
            "$ROOT/no_dot_erlang".to_owned(),
            "-s".to_owned(),
            "dreamvm_boot".to_owned(),
            "start".to_owned(),
        ];
        let sel = select_boot_cache(
            &args,
            &launch_state,
            &config,
            None,
            None,
            &vm_flags,
            &env_tuples,
            &bundle,
            bindir,
            &base_otp_args,
            true,
        )
        .expect("matching OTP launch with bundle Elixir -pa is cacheable");
        assert_eq!(sel.profile, BootCacheProfile::Otp);
        assert!(sel.capture_boot_args.contains(&embedded_elixir_ebin));

        let mut extra_pa = base_otp_args;
        extra_pa.insert(2, "-pa".to_owned());
        extra_pa.insert(3, embedded_elixir_ebin);
        assert!(
            select_boot_cache(
                &args,
                &launch_state,
                &config,
                None,
                None,
                &vm_flags,
                &env_tuples,
                &bundle,
                bindir,
                &extra_pa,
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

    #[test]
    fn try_load_cached_snapshot_deletes_corrupt_file() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path().join("u1000");
        let snap = dir.join("bad.snap");
        write_bytes_atomic(&dir, &snap, b"NOT_A_VALID_SNAPSHOT").expect("write bad snap");
        assert!(snap.exists());
        assert!(try_load_cached_snapshot(&dir, &snap).is_none());
        assert!(!snap.exists(), "corrupt snapshot must be evicted");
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
}
