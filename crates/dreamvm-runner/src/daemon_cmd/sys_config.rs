//! `sys.config`, `-configfd` and environment-tuple ingestion.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::io::Write as _;

use erly_release::config::{SysConfigEntry, otp_config_path_os, sys_config_allows_includes};

use super::*;

/// One configured `sys.config` source. `daemon_sys_config_sources` lists the
/// sources in the order OTP merges them.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum SysConfigSource {
    /// The release's own file.
    Release(PathBuf),
    /// A `-config` or `--sys-config` file.
    File(PathBuf),
    /// A `-configfd` operand as written (`3` or `3.config`).
    ConfigFd(String),
}

pub(super) const CONFIG_FD_MAX_BYTES: usize = 128 * 1024 * 1024;

pub(super) const CONFIG_FD_WARNING_INTERVAL: std::time::Duration =
    std::time::Duration::from_secs(20);

pub(super) fn parse_config_descriptor(spelling: &str) -> Result<i32, DaemonError> {
    if spelling.is_empty() {
        return Err(DaemonError::exception(
            "-configfd requires at least one file descriptor",
        ));
    }
    let digit_count = spelling.bytes().take_while(u8::is_ascii_digit).count();
    let (digits, suffix) = spelling.split_at(digit_count);
    if digits.is_empty() {
        return Err(DaemonError::exception(format!(
            "-configfd {spelling}: incorrect file descriptor format; expected FD or FD.config"
        )));
    }
    if !suffix.is_empty() && suffix != ".config" {
        return Err(DaemonError::exception(format!(
            "-configfd {spelling}: cannot parse file descriptor type {suffix}"
        )));
    }
    digits.parse::<i32>().map_err(|_| {
        DaemonError::exception(format!(
            "-configfd {spelling}: file descriptor is outside the platform range"
        ))
    })
}

/// Lists every configured `sys.config` source in precedence order, lowest
/// first:
///
/// 1. The release's own `sys.config`.
/// 2. `-config PATH...` and `-configfd FD...` entries of the launch's flags, in
///    order.
/// 3. `--sys-config` paths, in order.
///
/// The guest gets the same sources in the same order, as `-config` flags before
/// and after the launch's own. OTP's application controller merges both flag
/// types in order, and later sources override earlier ones per application key.
pub(super) fn daemon_sys_config_sources(
    args: &DaemonArgs,
) -> Result<Vec<SysConfigSource>, DaemonError> {
    let file = |path: &OsStr| SysConfigSource::File(otp_config_path_os(path));
    let mut sources = Vec::new();
    sources.extend(
        args.release_sys_config
            .clone()
            .map(SysConfigSource::Release),
    );
    for flag in &args.launch_flags()?.flags.flags {
        // OTP reads a flag without operands as one empty operand: a bare
        // `-config` names the file `.config`, and it refuses a bare `-configfd`.
        let empty = [OsString::new()];
        let operands = if flag.args.is_empty() {
            &empty[..]
        } else {
            &flag.args
        };
        match flag.name.as_str() {
            "-config" => sources.extend(operands.iter().map(|path| file(path))),
            "-configfd" => sources.extend(
                operands
                    .iter()
                    .map(|fd| SysConfigSource::ConfigFd(fd.to_string_lossy().into_owned())),
            ),
            _ => {}
        }
    }
    sources.extend(args.sys_config.iter().map(|path| file(path.as_os_str())));
    Ok(sources)
}

pub(super) struct PreparedSysConfigs {
    pub(super) configs: Vec<SysConfig>,
    /// What each `-configfd` descriptor held.
    pub(super) descriptors: BTreeMap<i32, Arc<[u8]>>,
    /// The release's own file, when Mix may rewrite it at boot.
    pub(super) release_runtime_config: Option<Vec<u8>>,
}

/// Reads an inherited descriptor to its end. Like OTP it then closes it, and
/// it does so when the read fails too.
#[cfg(all(unix, feature = "fs"))]
fn read_config_descriptor(descriptor: i32) -> Result<Vec<u8>, DaemonError> {
    use rustix::io::Errno;

    let failed = |error: std::io::Error| {
        DaemonError::exception(format!(
            "-configfd {descriptor}: could not read from file descriptor: {error}"
        ))
    };
    // A descriptor DREAM opened itself is not the operator's, so it stays open.
    match dreamvm_bif_io::fs::is_inherited_descriptor(descriptor) {
        Ok(true) => {}
        Ok(false) => return Err(failed(Errno::BADF.into())),
        Err(error) => return Err(failed(error.into())),
    }
    let read = dreamvm_bif_io::fs::adopt_descriptor(descriptor)
        .map_err(std::io::Error::from)
        .and_then(|file| read_to_end_with_warnings(descriptor, file));
    let closed = close_inherited_descriptor(descriptor);
    let bytes = read.map_err(failed)?;
    closed.map_err(failed)?;
    Ok(bytes)
}

/// A standard stream becomes `/dev/null` rather than closed, so that no file
/// opened later takes its number and passes for it.
///
/// With no descriptor left to open `/dev/null` on, the stream is closed first
/// and `/dev/null` takes its place.
#[cfg(all(unix, feature = "fs"))]
fn close_inherited_descriptor(descriptor: i32) -> std::io::Result<()> {
    use std::os::fd::{AsRawFd, IntoRawFd};

    if descriptor > 2 {
        return Ok(nix::unistd::close(descriptor)?);
    }
    let open_null = || {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/null")
    };
    let null = match open_null() {
        Ok(null) => null,
        Err(_) => {
            nix::unistd::close(descriptor)?;
            open_null()?
        }
    };
    if null.as_raw_fd() == descriptor {
        // Child processes inherit a standard stream.
        rustix::io::fcntl_setfd(&null, rustix::io::FdFlags::empty())?;
        let _ = null.into_raw_fd();
        return Ok(());
    }
    match descriptor {
        0 => rustix::stdio::dup2_stdin(null)?,
        1 => rustix::stdio::dup2_stdout(null)?,
        _ => rustix::stdio::dup2_stderr(null)?,
    }
    Ok(())
}

/// Reads `file` to its end, warning each time another interval passes without
/// one.
#[cfg(all(unix, feature = "fs"))]
fn read_to_end_with_warnings(descriptor: i32, file: std::fs::File) -> std::io::Result<Vec<u8>> {
    use std::io::Read;

    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name(format!("dreamvm-configfd-{descriptor}"))
        .spawn(move || {
            let mut bytes = Vec::new();
            let read = file
                .take(CONFIG_FD_MAX_BYTES as u64 + 1)
                .read_to_end(&mut bytes);
            let _ = sender.send(read.map(|_| bytes));
        })?;
    let bytes = loop {
        match receiver.recv_timeout(CONFIG_FD_WARNING_INTERVAL) {
            Ok(result) => break result?,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                eprintln!(
                    "warning: slow -configfd descriptor {descriptor}; DREAM will continue \
                     reading until EOF"
                );
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err(std::io::Error::other(
                    "configuration descriptor reader stopped unexpectedly",
                ));
            }
        }
    };
    if bytes.len() > CONFIG_FD_MAX_BYTES {
        return Err(std::io::Error::other(format!(
            "maximum configuration size of {CONFIG_FD_MAX_BYTES} bytes exceeded"
        )));
    }
    Ok(bytes)
}

#[cfg(not(all(unix, feature = "fs")))]
fn read_config_descriptor(descriptor: i32) -> Result<Vec<u8>, DaemonError> {
    Err(DaemonError::usage(format!(
        "-configfd {descriptor} is not supported by this build"
    )))
}

pub(super) fn read_sys_config_include(
    raw: &str,
    base_dir: &Path,
    embedded: Option<&dreamvm_core_code::EmbeddedArchive>,
) -> std::io::Result<Vec<u8>> {
    let relative = otp_config_path_os(raw.as_ref());
    let preferred = base_dir.join(&relative);
    if let Some(archive) = embedded
        && let Some(bytes) = archive.read_file(&preferred)
    {
        return Ok(bytes);
    }
    if preferred.exists() {
        return std::fs::read(preferred);
    }
    std::fs::read(relative)
}

/// Parses one configuration and expands its includes, which are looked up in
/// `include_dir` and then in the working directory. `None` refuses includes.
fn parse_loaded_sys_config(
    bytes: &[u8],
    include_dir: Option<&Path>,
    embedded: Option<&dreamvm_core_code::EmbeddedArchive>,
) -> Result<SysConfig, String> {
    let config = erly_release::config::parse_sys_config(bytes).map_err(|e| e.to_string())?;
    let include_dir = match include_dir {
        Some(dir) => dir,
        None if config.includes().next().is_none() => Path::new(""),
        None => {
            return Err("only a file named sys.config can include other files".to_owned());
        }
    };
    config
        .resolved_with(|path| read_sys_config_include(path, include_dir, embedded))
        .map_err(|e| e.to_string())
}

pub(super) fn configfd_boot_context(
    args: &DaemonArgs,
    bundle: &dreamvm_core_code::RuntimeBundle,
) -> Result<(PathBuf, Option<dreamvm_core_code::EmbeddedArchive>), DaemonError> {
    let directory = |boot: &Path| boot.parent().unwrap_or_else(|| Path::new(".")).to_owned();
    let launch = args.launch_flags()?;
    let operand =
        effective_boot_operand(args, &launch.flags).unwrap_or_else(|| DEFAULT_BOOT_OPERAND.into());
    let unified = super::config::load_unified_for_runtime(
        args.manifest.as_deref(),
        args.config.as_deref(),
        args.profile.as_deref(),
        dreamvm_host_runtime::config::unified::SubcommandKind::Daemon,
    )
    .ok();
    let code_paths: Vec<PathBuf> = unified
        .iter()
        .flat_map(|(dir, res)| {
            let anchor = |path: &PathBuf| res.anchor_path("project.code_paths", path, dir);
            res.effective.code_paths.iter().map(anchor)
        })
        .collect();
    // `init:script_name/0` is the operand itself, whichever directory of the
    // loader's path had the file.
    if read_boot_file(
        &operand,
        &initial_loader_path(&launch.flags, &code_paths, bundle),
    )
    .is_some()
    {
        return Ok((directory(Path::new(&operand)), None));
    }
    let cfg_otp_root = unified.and_then(|(dir, res)| {
        use dreamvm_host_runtime::config::unified::ConfigRung;
        let is_file = res
            .provenance_of("toolchain.otp_root")
            .is_some_and(|r| !matches!(r, ConfigRung::Default | ConfigRung::Env(_)));
        is_file.then(|| {
            res.effective
                .toolchain_otp_root
                .as_deref()
                .map(|p| res.anchor_path("toolchain.otp_root", p, &dir))
        })?
    });
    let otp = resolve_otp_source(args, cfg_otp_root.as_deref(), bundle)?;
    let boot = resolve_named_boot(&operand, &otp).ok_or_else(|| {
        DaemonError::exception(format!(
            "-configfd: cannot resolve boot script {operand:?} for relative include paths"
        ))
    })?;
    let embedded = match otp {
        OtpSource::Embedded(archive) => Some(archive),
        OtpSource::OnDisk(_) => None,
    };
    Ok((directory(&boot), embedded))
}

/// Reads and parses one configuration file.
fn load_file_sys_config(path: &Path) -> Result<(SysConfig, Vec<u8>), DaemonError> {
    let bytes = std::fs::read(path)
        .map_err(|error| DaemonError::usage(format!("cannot read {}: {error}", path.display())))?;
    let include_dir =
        sys_config_allows_includes(path).then(|| path.parent().unwrap_or_else(|| Path::new("")));
    let config = parse_loaded_sys_config(&bytes, include_dir, None)
        .map_err(|error| DaemonError::usage(format!("{}: {error}", path.display())))?;
    Ok((config, bytes))
}

/// Reads and checks every source in order, so that one which fails leaves the
/// descriptors after it unread.
///
/// A descriptor is read once. Each later occurrence parses the same bytes but
/// looks its includes up again, as they are when it is reached.
pub(super) fn load_daemon_sys_configs(
    args: &DaemonArgs,
    bundle: &dreamvm_core_code::RuntimeBundle,
) -> Result<PreparedSysConfigs, DaemonError> {
    let mut boot_context = None;
    let mut descriptors: BTreeMap<i32, Arc<[u8]>> = BTreeMap::new();
    let mut configs = Vec::new();
    let mut release_runtime_config = None;

    for source in daemon_sys_config_sources(args)? {
        let spelling = match source {
            SysConfigSource::Release(path) => {
                let (config, contents) = load_file_sys_config(&path)?;
                configs.push(config);
                const REWRITTEN: &[u8] = b"RUNTIME_CONFIG=true";
                release_runtime_config = contents
                    .windows(REWRITTEN.len())
                    .any(|window| window == REWRITTEN)
                    .then_some(contents);
                continue;
            }
            SysConfigSource::File(path) => {
                configs.push(load_file_sys_config(&path)?.0);
                continue;
            }
            SysConfigSource::ConfigFd(spelling) => spelling,
        };
        let descriptor = parse_config_descriptor(&spelling)?;
        if boot_context.is_none() {
            boot_context = Some(configfd_boot_context(args, bundle)?);
        }
        let (include_dir, embedded) = boot_context.as_ref().expect("resolved above");
        let bytes = match descriptors.entry(descriptor) {
            Entry::Occupied(known) => known.into_mut(),
            Entry::Vacant(unread) => unread.insert(read_config_descriptor(descriptor)?.into()),
        };
        let config = parse_loaded_sys_config(bytes, Some(include_dir), embedded.as_ref());
        configs.push(config.map_err(|error| {
            DaemonError::exception(format!(
                "configuration from file descriptor {spelling}: {error}"
            ))
        })?);
    }
    Ok(PreparedSysConfigs {
        configs,
        descriptors,
        release_runtime_config,
    })
}

/// The `sys.config` sources that are files. `-configfd` operands are checked
/// but their descriptors are left alone.
#[cfg(feature = "cli")]
pub(super) fn load_disk_sys_configs(args: &DaemonArgs) -> Result<Vec<SysConfig>, DaemonError> {
    let mut loaded = Vec::new();
    for source in daemon_sys_config_sources(args)? {
        match source {
            SysConfigSource::Release(path) | SysConfigSource::File(path) => {
                loaded.push(load_file_sys_config(&path)?.0);
            }
            SysConfigSource::ConfigFd(spelling) => {
                parse_config_descriptor(&spelling)?;
            }
        }
    }
    Ok(loaded)
}

/// A Mix release's runtime configuration in a directory of its own, removed
/// when the VM exits.
pub(super) struct StagedRuntimeConfig {
    /// The copy, under the original's file name.
    pub(super) config: PathBuf,
    _directory: tempfile::TempDir,
}

/// Copies the configuration file `source` into a new directory under
/// `staging_root`, so that the guest finds every include the original has.
/// Only the owner can read the copy or enter the directory.
///
/// The copy keeps the file's name, since OTP expands includes only in
/// `sys.config`. An include below the original's directory is linked at the
/// same place beside the copy; one that leads out through `..` is written into
/// the copy as an absolute path.
pub(super) fn stage_runtime_config(
    source: &Path,
    contents: &[u8],
    staging_root: &Path,
) -> Result<StagedRuntimeConfig, DaemonError> {
    let mut parsed = erly_release::config::parse_sys_config(contents)
        .map_err(|error| DaemonError::usage(format!("{}: {error}", source.display())))?;

    let failed = |path: &Path, error: std::io::Error| {
        DaemonError::usage(format!(
            "cannot prepare release runtime configuration in {}: {error}. Set RELEASE_TMP to a \
             writable directory",
            path.display()
        ))
    };
    let staging_root = std::path::absolute(staging_root).map_err(|e| failed(staging_root, e))?;
    std::fs::create_dir_all(&staging_root).map_err(|e| failed(&staging_root, e))?;
    let mut builder = tempfile::Builder::new();
    builder.prefix("dreamvm-");
    #[cfg(unix)]
    builder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700));
    let directory = builder
        .tempdir_in(&staging_root)
        .map_err(|e| failed(&staging_root, e))?;
    let source = std::path::absolute(source).map_err(|e| failed(source, e))?;
    let source_dir = source.parent().unwrap_or_else(|| Path::new("/"));

    let mut rewritten = false;
    let includes = parsed.entries.iter_mut().filter_map(|entry| match entry {
        SysConfigEntry::Include { path } => Some(path),
        SysConfigEntry::App { .. } => None,
    });
    for (index, path) in includes.enumerate() {
        let include = otp_config_path_os(path.as_ref());
        if include.is_absolute() {
            continue;
        }
        let original = source_dir.join(&include);
        let leads_out = include
            .components()
            .any(|part| part == std::path::Component::ParentDir);
        if leads_out {
            let original = if original.exists() {
                &original
            } else {
                &include
            };
            *path = absolute_include(original).map_err(|problem| {
                DaemonError::usage(format!(
                    "{}: cannot use included file {}: {problem}",
                    source.display(),
                    index + 1
                ))
            })?;
            rewritten = true;
        } else if original.exists() {
            let link = directory.path().join(&include);
            link_include(&original, &link).map_err(|e| failed(directory.path(), e))?;
        }
    }

    let config = directory
        .path()
        .join(source.file_name().unwrap_or_else(|| "sys.config".as_ref()));
    let rendered;
    let contents = if rewritten {
        rendered = format!(
            "%% coding: utf-8\n{}\n",
            erly_release::config::render_sys_config(&parsed)
        );
        rendered.as_bytes()
    } else {
        contents
    };
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
        .open(&config)
        .and_then(|mut file| file.write_all(contents))
        .map_err(|e| failed(&config, e))?;
    Ok(StagedRuntimeConfig {
        config,
        _directory: directory,
    })
}

/// `include` as an absolute path without `..`. The file's own name stays, even
/// if it is a link, because OTP requires its `.config` suffix.
fn absolute_include(include: &Path) -> Result<String, String> {
    let parent = include
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .canonicalize()
        .map_err(|error| error.to_string())?;
    parent
        .join(include.file_name().unwrap_or_default())
        .into_os_string()
        .into_string()
        .map_err(|_| "its absolute path is not valid UTF-8".to_owned())
}

/// Makes `original` available at `link`, as a copy where links do not work.
fn link_include(original: &Path, link: &Path) -> std::io::Result<()> {
    if link.exists() {
        // The configuration includes the file twice.
        return Ok(());
    }
    if let Some(parent) = link.parent() {
        std::fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    if std::os::unix::fs::symlink(original, link).is_ok() {
        return Ok(());
    }
    std::fs::copy(original, link).map(drop)
}

/// Collect application-environment tuples from all configured sources.
///
/// Returns `Vec<EnvTuple>` in lowest-to-highest precedence order:
///
/// 1. `.app` env defaults (rung 1, from `--boot-app` files).
/// 2. `configs`, the `sys.config` sources as `daemon_sys_config_sources` orders
///    them.
/// 3. `-Application Key Value` entries of the launch's flags (highest).
///
/// No ETS writes. The sys.config contents themselves reach the VM as
/// `-config` / `-configfd` boot flags, so the application controller applies
/// them in boot order; the launcher consumes these tuples directly (logger
/// fallback, kernel settings such as `dist_listen` and net ticktime, code-path
/// decisions, boot-cache keying). Malformed input is a loud startup error with
/// its file path or descriptor spelling.
pub(super) fn collect_daemon_env_tuples(
    args: &DaemonArgs,
    configs: &[SysConfig],
) -> Result<Vec<EnvTuple>, DaemonError> {
    let mut tuples: Vec<EnvTuple> = Vec::new();

    // Rung 1: `.app` env defaults (lowest precedence for their app/key).
    for app_path in &args.boot_app {
        let bytes = std::fs::read(app_path)
            .map_err(|e| DaemonError::usage(format!("cannot read {}: {e}", app_path.display())))?;
        let app = erly_release::app_resource::from_source_bytes(&bytes)
            .map_err(|e| DaemonError::usage(format!("{}: {e}", app_path.display())))?;
        tuples.extend(collect_env_tuples_from_app(&app));
    }

    for loaded in configs {
        tuples.extend(collect_env_tuples_from_sys_config(loaded));
    }

    tuples.extend(collect_command_env_tuples(&args.launch_flags()?.flags)?);

    Ok(tuples)
}

/// Convert `-Application Key Value` arguments into environment tuples.
///
/// OTP's `application_controller:get_cmd_env/1` parses keys and values as
/// Erlang terms. Later occurrences of an application flag override earlier
/// occurrences, while the first repeated key within one occurrence wins.
/// Reversing each occurrence before appending gives the `ac_tab` seed stream
/// those semantics because its set-table inserts are last-wins.
pub(super) fn collect_command_env_tuples(
    args: &erly_release::config::VmArgs,
) -> Result<Vec<EnvTuple>, DaemonError> {
    let mut tuples = Vec::new();

    for flag in &args.flags {
        let Some(app) = flag.name.strip_prefix('-').filter(|name| !name.is_empty()) else {
            continue;
        };

        // Unknown init flags are application names. Kernel and stdlib are the
        // standard application flags that also belong to the known launcher
        // surface. Other recognized launcher flags retain their own argument
        // grammar and must not be parsed eagerly as environment terms.
        if !matches!(app, "kernel" | "stdlib") && compat_flag_support(&flag.name).is_some() {
            continue;
        }

        let mut occurrence = Vec::new();
        // The arguments can be secrets, and so can a parser's excerpt of them:
        // the error names only the argument's position.
        let term = |index: usize| {
            let source = format!("{}.", flag.text(index)?);
            erly_etf::consult::parse_term(source.as_bytes()).ok()
        };
        for index in (0..flag.args.len() / 2 * 2).step_by(2) {
            let invalid = |role: &str, index: usize| {
                DaemonError::usage(format!(
                    "invalid -{app} application environment {role}: argument {} is not an \
                     Erlang term",
                    index + 1
                ))
            };
            let key = term(index).ok_or_else(|| invalid("key", index))?;
            let value = term(index + 1).ok_or_else(|| invalid("value", index + 1))?;
            occurrence.push((app.to_owned(), key, value));
        }
        occurrence.reverse();
        tuples.extend(occurrence);
    }

    Ok(tuples)
}

#[cfg(test)]
mod command_env_tests {
    use super::*;

    #[test]
    fn a_malformed_application_argument_is_reported_without_its_text() {
        for flags in [
            "-app db_password 'hunter2",
            "-kernel api_token hunter2)",
            "-app \"hunter2 value",
            "-app ok 1 api_token <<hunter2",
        ] {
            let tokens: Vec<OsString> = flags.split(' ').map(OsString::from).collect();
            let (flags, _) = erl_flags_to_vm_args(&tokens);
            let error = collect_command_env_tuples(&flags).unwrap_err();
            let shown = format!("{error} {error:?}");
            assert!(shown.contains("application environment"), "{shown}");
            assert!(!shown.contains("hunter2"), "{shown}");
        }
    }
}

#[cfg(all(test, unix, feature = "fs"))]
mod tests {
    use std::os::fd::AsRawFd;

    use super::*;

    /// Dup `payload` onto a fresh high descriptor that reads to EOF. The
    /// returned guard must outlive the loader call: `read_config_descriptor`
    /// closes the raw number itself, so the guard is leaked afterwards rather
    /// than closed a second time.
    fn reserve_payload_descriptor(payload: &[u8]) -> (i32, rustix::fd::OwnedFd) {
        let (read_end, write_end) = rustix::pipe::pipe().expect("pipe");
        let probed = rustix::io::fcntl_dupfd_cloexec(&read_end, 200).expect("fcntl_dupfd_cloexec");
        // An inherited descriptor is not close-on-exec.
        rustix::io::fcntl_setfd(&probed, rustix::io::FdFlags::empty()).expect("fcntl_setfd");
        let descriptor = probed.as_raw_fd();
        rustix::io::write(&write_end, payload).expect("write descriptor payload");
        drop(write_end);
        drop(read_end);
        (descriptor, probed)
    }

    /// Makes `file` look inherited and reads it as `-configfd` does. Returns
    /// what that gave, and whether it closed the number.
    fn read_inherited(file: impl Into<rustix::fd::OwnedFd>) -> (Result<Vec<u8>, String>, bool) {
        // A high number, so that no other test's file takes it when it closes.
        let high = rustix::io::fcntl_dupfd_cloexec(file.into(), 700).expect("fcntl_dupfd_cloexec");
        rustix::io::fcntl_setfd(&high, rustix::io::FdFlags::empty()).expect("fcntl_setfd");
        let descriptor = std::os::fd::IntoRawFd::into_raw_fd(high);
        let read = read_config_descriptor(descriptor).map_err(|error| error.to_string());
        let state = dreamvm_bif_io::fs::is_inherited_descriptor(descriptor);
        (read, state == Err(rustix::io::Errno::BADF))
    }

    #[test]
    fn a_descriptor_is_closed_whether_or_not_it_could_be_read() {
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().expect("socket pair");
        (&theirs).write_all(b"[].").expect("write");
        drop(theirs);
        assert_eq!(read_inherited(ours), (Ok(b"[].".to_vec()), true));

        let tmp = tempfile::tempdir().expect("tmpdir");
        let write_only = std::fs::File::create(tmp.path().join("f")).expect("create");
        let directory = std::fs::File::open(tmp.path()).expect("open directory");
        let zeros = std::fs::File::open("/dev/zero").expect("open /dev/zero");
        for (file, problem) in [
            (write_only, "Bad file descriptor"),
            (directory, "Is a directory"),
            (zeros, "maximum configuration size"),
        ] {
            let (read, closed) = read_inherited(file);
            let error = read.expect_err(problem);
            assert!(error.contains(problem), "{error}");
            assert!(closed, "{problem}");
        }
    }

    /// Runs itself again, with a pipe as standard input and few descriptors.
    #[test]
    fn standard_input_is_given_up_when_no_descriptor_is_left() {
        const CHILD: &str = "DREAMVM_TEST_CONFIGFD_EMFILE";
        let null = || std::fs::File::open("/dev/null");
        if std::env::var_os(CHILD).is_none() {
            let (_, module) = module_path!().split_once("::").expect("a nested module");
            let name = format!("{module}::standard_input_is_given_up_when_no_descriptor_is_left");
            let output = std::process::Command::new("sh")
                .args(["-c", "ulimit -n 64; exec \"$@\"", "sh"])
                .arg(std::env::current_exe().expect("test executable"))
                .args(["--exact", &name, "--nocapture"])
                .env(CHILD, "1")
                .stdin(std::process::Stdio::piped())
                .output()
                .expect("run the test again");
            let shown = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success(), "{output:?}");
            assert!(shown.contains("1 passed"), "{shown}");
            return;
        }
        let device = null().and_then(|file| rustix::fs::fstat(&file).map_err(Into::into));
        let device = device.expect("stat /dev/null").st_rdev;
        let taken: Vec<_> = std::iter::from_fn(|| null().ok()).collect();
        let error = read_config_descriptor(0).expect_err("no descriptor to read it through");
        let stdin = rustix::fs::fstat(std::io::stdin()).expect("standard input is open");
        let inherited = dreamvm_bif_io::fs::is_inherited_descriptor(0);
        drop(taken);
        assert!(error.to_string().contains("Too many open files"), "{error}");
        assert_eq!(stdin.st_rdev, device, "standard input is /dev/null");
        assert_eq!(inherited, Ok(true));
    }

    #[test]
    fn a_number_that_is_not_an_inherited_descriptor_is_refused() {
        for spelling in ["", "x", "-1", "3x", "3.other", "2147483648"] {
            parse_config_descriptor(spelling).expect_err(spelling);
        }
        read_config_descriptor(i32::MAX).expect_err("never open");
        // One of DREAM's own descriptors stays open.
        let own = tempfile::tempfile().expect("tempfile");
        read_config_descriptor(own.as_raw_fd()).expect_err("not inherited");
        own.metadata().expect("still open");
    }

    /// A repeated `-configfd FD` occurrence resolves its includes again: with
    /// `-configfd 3 -config gate -configfd 3.config`, the gate file read sits
    /// between the two descriptor parses, so include files can change in
    /// between and the second occurrence must see the new content (OTP reads
    /// each `-configfd` occurrence at its position in the flag order).
    #[test]
    fn repeated_configfd_occurrence_resolves_includes_again() {
        let tmp = tempfile::TempDir::new().expect("tmpdir");

        // The direct `.boot` file makes `configfd_boot_context` use this
        // directory for descriptor includes without consulting an OTP root.
        let boot = tmp.path().join("probe.boot");
        std::fs::write(&boot, b"").expect("write boot marker");
        let include = tmp.path().join("inc.config");
        std::fs::write(&include, b"[{kernel, [{logger_level, warning}]}].\n")
            .expect("write include");

        let gate = tmp.path().join("gate.config");
        rustix::fs::mkfifoat(
            rustix::fs::CWD,
            &gate,
            rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
        )
        .expect("mkfifo gate");

        let (descriptor, descriptor_guard) =
            reserve_payload_descriptor(b"[{kernel, [{logger_level, info}]}, \"inc.config\"].\n");

        // Opening the FIFO for writing blocks until the loader opens it for
        // reading, which happens only after the first descriptor occurrence
        // was parsed. Swap the include, then close for EOF.
        let swap_path = include.clone();
        let gate_path = gate.clone();
        let writer = std::thread::spawn(move || {
            let fifo = std::fs::OpenOptions::new()
                .write(true)
                .open(&gate_path)
                .expect("open gate fifo for writing");
            std::fs::write(&swap_path, b"[{kernel, [{logger_level, error}]}].\n")
                .expect("rewrite include");
            std::fs::write(&gate_path, b"[{kernel, [{logger_level, critical}]}].\n")
                .expect("write gate content");
            drop(fifo);
        });

        let mut args = DaemonArgs::default();
        args.boot = Some(boot);
        args.erl_flags = vec![
            "-configfd".into(),
            descriptor.to_string().into(),
            "-config".into(),
            tmp.path().join("gate").into(),
            "-configfd".into(),
            format!("{descriptor}.config").into(),
        ];
        let bundle = dreamvm_core_code::RuntimeBundle::minimal(
            dreamvm_core_code::ApplicationBundle::empty(),
        );
        let prepared = {
            let prepared = load_daemon_sys_configs(&args, &bundle);
            // The loader closed the raw descriptor number; forget the guard
            // before unwrapping so a failure path cannot close a reused one.
            std::mem::forget(descriptor_guard);
            prepared.expect("loads")
        };
        writer.join().expect("writer thread finishes");

        assert_eq!(prepared.configs.len(), 3, "one configuration per source");
        let kernel: erly_symbols::Atom = "kernel".parse().unwrap();
        let key: erly_symbols::Atom = "logger_level".parse().unwrap();
        let merged = prepared.configs[2].merged_env();
        match merged.get(&kernel).and_then(|env| env.get(&key)) {
            Some(erly_etf::Term::Atom(value)) => assert_eq!(
                value.as_str(),
                "error",
                "the second -configfd occurrence must resolve inc.config again, \
                 not reuse the first parse"
            ),
            other => panic!("expected the re-resolved include value, got {other:?}"),
        }
    }
}
