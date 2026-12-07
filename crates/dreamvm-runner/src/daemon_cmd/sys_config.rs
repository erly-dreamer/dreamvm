//! `sys.config`, `-configfd` and environment-tuple ingestion.

use erly_release::config::otp_config_path_os;

use super::*;

/// One configured `sys.config` source: a `-config` file path or an inherited
/// `-configfd` descriptor. `daemon_sys_config_sources` lists the sources in
/// the precedence order documented there.
#[derive(Debug)]
pub(super) enum SysConfigSource {
    /// A `-config PATH` file (a `--sys-config` path, a release-discovered
    /// default, or a `-config` entry from vm.args / inline flags).
    File(PathBuf),
    /// An inherited `-configfd FD` descriptor; `spelling` keeps the CLI form
    /// (`3` or `3.config`) for diagnostics.
    ConfigFd { spelling: String, descriptor: i32 },
}

pub(super) const CONFIG_FD_MAX_BYTES: usize = 128 * 1024 * 1024;

pub(super) const CONFIG_FD_WARNING_INTERVAL: std::time::Duration =
    std::time::Duration::from_secs(20);

pub(super) fn parse_config_descriptor(spelling: &str) -> Result<i32, DaemonError> {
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

pub(super) fn append_vm_config_sources(
    sources: &mut Vec<SysConfigSource>,
    parsed: &erly_release::config::VmArgs,
) -> Result<(), DaemonError> {
    for flag in &parsed.flags {
        match flag.name.as_str() {
            "-config" => {
                for path in &flag.args {
                    sources.push(SysConfigSource::File(otp_config_path_os(path)));
                }
            }
            "-configfd" => {
                if flag.args.is_empty() {
                    return Err(DaemonError::exception(
                        "-configfd requires at least one file descriptor",
                    ));
                }
                for spelling in &flag.args {
                    let spelling = spelling.to_string_lossy();
                    sources.push(SysConfigSource::ConfigFd {
                        descriptor: parse_config_descriptor(&spelling)?,
                        spelling: spelling.into_owned(),
                    });
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Lists every configured `sys.config` source in precedence order (within
/// rung 2), lowest first:
///
/// 0. Release-discovered `sys.config` (lowest; only when no `--sys-config`
///    given and a layout was found).
/// 1. `--sys-config` paths, in the order they appear on the command line.
/// 2. `-config PATH...` and `-configfd FD...` entries of the launch's flags, in
///    order.
///
/// This is OTP `-config` / `-configfd` parity: `erl` accepts multiple files
/// and inherited descriptors, the application controller flattens both flag
/// types from `init:get_arguments/0`, and later sources override earlier ones
/// per application key.
pub(super) fn daemon_sys_config_sources(
    args: &DaemonArgs,
    release_layout: Option<&crate::release_layout::ReleaseLayout>,
) -> Result<Vec<SysConfigSource>, DaemonError> {
    let mut sources = Vec::new();

    if args.sys_config.is_empty()
        && let Some(layout) = release_layout
    {
        sources.push(SysConfigSource::File(layout.sys_config.clone()));
    }
    sources.extend(args.sys_config.iter().cloned().map(SysConfigSource::File));

    append_vm_config_sources(&mut sources, &args.launch_flags()?.flags)?;

    Ok(sources)
}

/// Owns a reprovided `-configfd` pipe read-end descriptor until boot completes
/// (or startup aborts), ensuring the raw descriptor is not leaked on thread
/// spawn failure or kept open for the lifetime of an in-process VM.
#[derive(Debug)]
pub(crate) struct ReprovidedConfigFd {
    #[cfg(unix)]
    _read_end: std::os::fd::OwnedFd,
}

pub(super) struct PreparedSysConfigs {
    pub(super) configs: Vec<SysConfig>,
    pub(super) reprovided_fds: Vec<ReprovidedConfigFd>,
}

#[cfg(unix)]
pub(super) fn read_config_descriptor(
    descriptor: i32,
) -> Result<(Vec<u8>, ReprovidedConfigFd), DaemonError> {
    use std::io::{Read, Seek, SeekFrom};

    // Linux resolves /proc/self/fd/N to the underlying regular file but opens
    // it with a fresh file description at offset zero. OTP reads the inherited
    // descriptor at its current offset, so remember that offset before making
    // the safe duplicate below. Pipes and sockets are not seekable and do not
    // need this adjustment.
    #[cfg(target_os = "linux")]
    let inherited_position = std::fs::read_to_string(format!("/proc/self/fdinfo/{descriptor}"))
        .ok()
        .and_then(|info| {
            info.lines().find_map(|line| {
                line.strip_prefix("pos:")
                    .and_then(|value| value.trim().parse::<u64>().ok())
            })
        });
    #[cfg(not(target_os = "linux"))]
    let inherited_position = None;

    let proc_path = PathBuf::from(format!("/proc/self/fd/{descriptor}"));
    let dev_path = PathBuf::from(format!("/dev/fd/{descriptor}"));
    let duplicate = std::fs::File::open(&proc_path).or_else(|_| std::fs::File::open(&dev_path));
    let mut duplicate = match duplicate {
        Ok(file) => file,
        Err(error) => {
            let _ = nix::unistd::close(descriptor);
            return Err(DaemonError::exception(format!(
                "-configfd {descriptor}: could not read from file descriptor: {error}"
            )));
        }
    };
    if duplicate
        .metadata()
        .is_ok_and(|metadata| metadata.is_file())
        && let Some(position) = inherited_position
        && let Err(error) = duplicate.seek(SeekFrom::Start(position))
    {
        drop(duplicate);
        let _ = nix::unistd::close(descriptor);
        return Err(DaemonError::exception(format!(
            "-configfd {descriptor}: could not preserve inherited file offset: {error}"
        )));
    }

    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    let reader = std::thread::Builder::new()
        .name(format!("dreamvm-configfd-{descriptor}"))
        .spawn(move || {
            let mut duplicate = duplicate;
            let mut bytes = Vec::new();
            let mut chunk = [0_u8; 1024];
            let result = loop {
                if bytes.len() > CONFIG_FD_MAX_BYTES {
                    break Err(format!(
                        "maximum configuration size of {CONFIG_FD_MAX_BYTES} bytes exceeded"
                    ));
                }
                match duplicate.read(&mut chunk) {
                    Ok(0) => break Ok(bytes),
                    Ok(read) => bytes.extend_from_slice(&chunk[..read]),
                    Err(error) => break Err(error.to_string()),
                }
            };
            drop(duplicate);
            let result = match nix::unistd::close(descriptor) {
                Ok(()) => result,
                Err(error) => Err(error.to_string()),
            };
            let _ = sender.send(result);
        })
        .map_err(|error| {
            let _ = nix::unistd::close(descriptor);
            DaemonError::exception(format!(
                "-configfd {descriptor}: could not start descriptor reader: {error}"
            ))
        })?;

    let result = loop {
        match receiver.recv_timeout(CONFIG_FD_WARNING_INTERVAL) {
            Ok(result) => break result,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                eprintln!(
                    "warning: slow -configfd descriptor {descriptor}; DREAM will continue \
                     reading until EOF"
                );
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                break Err("configuration descriptor reader stopped unexpectedly".to_owned());
            }
        }
    };
    let _ = reader.join();
    let bytes = result.map_err(|error| {
        DaemonError::exception(format!(
            "-configfd {descriptor}: could not read from file descriptor: {error}"
        ))
    })?;
    let reprovided = reprovide_config_descriptor(descriptor, &bytes)?;
    Ok((bytes, reprovided))
}

/// Opens `descriptor` again on a pipe that yields `bytes`, so OTP's `application_controller`
/// reads the configuration from it as it does from the inherited descriptor, after the launcher
/// read it for its own settings. A thread feeds the pipe, since a configuration can exceed the
/// pipe buffer. The returned [`ReprovidedConfigFd`] retains ownership of the reopened descriptor
/// until boot completes (or startup aborts), because `prim_file:file_desc_to_ref_nif/1` adopts
/// via `F_DUPFD_CLOEXEC` rather than closing the original descriptor number.
#[cfg(unix)]
fn reprovide_config_descriptor(
    descriptor: i32,
    bytes: &[u8],
) -> Result<ReprovidedConfigFd, DaemonError> {
    reprovide_config_descriptor_with_spawn(descriptor, bytes, |name, f| {
        std::thread::Builder::new().name(name).spawn(f)
    })
}

#[cfg(unix)]
fn reprovide_config_descriptor_with_spawn<F>(
    descriptor: i32,
    bytes: &[u8],
    spawn: F,
) -> Result<ReprovidedConfigFd, DaemonError>
where
    F: FnOnce(String, Box<dyn FnOnce() + Send>) -> std::io::Result<std::thread::JoinHandle<()>>,
{
    use std::io::Write;
    use std::os::fd::AsRawFd;

    let failed = |error: std::io::Error| {
        DaemonError::exception(format!(
            "-configfd {descriptor}: could not reopen file descriptor: {error}"
        ))
    };
    let (read_end, write_end) = rustix::pipe::pipe().map_err(|e| failed(e.into()))?;
    // The pipe takes the lowest free numbers, which can include `descriptor` itself.
    let reopened = if read_end.as_raw_fd() == descriptor {
        read_end
    } else {
        let dup =
            rustix::io::fcntl_dupfd_cloexec(&read_end, descriptor).map_err(|e| failed(e.into()))?;
        drop(read_end);
        dup
    };
    if reopened.as_raw_fd() != descriptor {
        return Err(failed(std::io::Error::other(
            "the descriptor number was reused before it could be reopened",
        )));
    }
    let bytes = bytes.to_vec();
    // Keep `reopened` as an `OwnedFd` across `spawn` so a spawn failure drops
    // and closes `descriptor` instead of leaking it.
    let _feeder = spawn(
        format!("dreamvm-configfd-{descriptor}-feed"),
        Box::new(move || {
            let _ = std::fs::File::from(write_end).write_all(&bytes);
        }),
    )
    .map_err(failed)?;
    Ok(ReprovidedConfigFd {
        _read_end: reopened,
    })
}

#[cfg(not(unix))]
fn read_config_descriptor(descriptor: i32) -> Result<(Vec<u8>, ReprovidedConfigFd), DaemonError> {
    Err(DaemonError::usage(format!(
        "-configfd {descriptor} is not supported on this platform"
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

pub(super) fn parse_loaded_sys_config(
    bytes: &[u8],
    display: String,
    include_dir: &Path,
    embedded: Option<&dreamvm_core_code::EmbeddedArchive>,
    descriptor: Option<i32>,
) -> Result<SysConfig, DaemonError> {
    let descriptor_source = descriptor.is_some();
    let config = erly_release::config::parse_sys_config(bytes).map_err(|error| {
        let message = format!("{display}: {error}");
        if descriptor_source {
            DaemonError::exception(message)
        } else {
            DaemonError::usage(message)
        }
    })?;
    let config = config
        .resolved_with(|path| read_sys_config_include(path, include_dir, embedded))
        .map_err(|error| {
            let message = format!("{display}: {error}");
            if descriptor_source {
                DaemonError::exception(message)
            } else {
                DaemonError::usage(message)
            }
        })?;
    Ok(config)
}

pub(super) fn configfd_boot_context(
    args: &DaemonArgs,
    bundle: &dreamvm_core_code::RuntimeBundle,
) -> Result<(PathBuf, Option<dreamvm_core_code::EmbeddedArchive>), DaemonError> {
    // Find the file init itself reads (`init.erl` `get_boot/2`): it appends
    // `.boot` to the operand and reads that path, then falls back to
    // `<root>/bin/<operand>.boot`; `$ROOT/NAME` names the fallback form.
    let operand =
        effective_boot_operand(args, &args.launch_flags()?.flags).unwrap_or_else(|| "start".into());
    let named = match operand
        .to_str()
        .and_then(|name| name.strip_prefix("$ROOT/"))
    {
        Some(name) => name.as_ref(),
        None => {
            let mut direct = operand.clone();
            direct.push(".boot");
            let direct = PathBuf::from(direct);
            if direct.is_file() {
                return Ok((
                    direct
                        .parent()
                        .unwrap_or_else(|| Path::new("."))
                        .to_path_buf(),
                    None,
                ));
            }
            operand.as_os_str()
        }
    };

    let cfg_otp_root = super::config::load_unified_for_runtime(
        args.manifest.as_deref(),
        args.config.as_deref(),
        args.profile.as_deref(),
        dreamvm_host_runtime::config::unified::SubcommandKind::Daemon,
    )
    .ok()
    .and_then(|(dir, res)| {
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
    let boot = resolve_named_boot(named, &otp).ok_or_else(|| {
        DaemonError::exception(format!(
            "-configfd: cannot resolve boot script {operand:?} for relative include paths"
        ))
    })?;
    let dir = boot
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let embedded = match otp {
        OtpSource::Embedded(archive) => Some(archive),
        OtpSource::OnDisk(_) => None,
    };
    Ok((dir, embedded))
}

/// Reads and parses one `SysConfigSource::File`: its bytes, its own include
/// directory, and a usage-class parse error carrying the path.
fn load_file_sys_config(path: &Path) -> Result<SysConfig, DaemonError> {
    let bytes = std::fs::read(path)
        .map_err(|error| DaemonError::usage(format!("cannot read {}: {error}", path.display())))?;
    let include_dir = path.parent().unwrap_or_else(|| Path::new("."));
    parse_loaded_sys_config(&bytes, path.display().to_string(), include_dir, None, None)
}

pub(super) fn load_daemon_sys_configs(
    args: &DaemonArgs,
    release_layout: Option<&crate::release_layout::ReleaseLayout>,
    bundle: &dreamvm_core_code::RuntimeBundle,
) -> Result<PreparedSysConfigs, DaemonError> {
    let sources = daemon_sys_config_sources(args, release_layout)?;
    let needs_descriptor = sources
        .iter()
        .any(|source| matches!(source, SysConfigSource::ConfigFd { .. }));
    let (descriptor_include_dir, embedded) = if needs_descriptor {
        let (dir, embedded) = configfd_boot_context(args, bundle)?;
        (Some(dir), embedded)
    } else {
        (None, None)
    };
    let mut descriptor_cache = std::collections::HashMap::<i32, Vec<u8>>::new();
    let mut reprovided_fds = Vec::new();
    let mut loaded = Vec::with_capacity(sources.len());

    for source in sources {
        match source {
            SysConfigSource::File(path) => loaded.push(load_file_sys_config(&path)?),
            SysConfigSource::ConfigFd {
                spelling,
                descriptor,
            } => {
                // Only the descriptor read is shared across occurrences of the
                // same descriptor; each occurrence parses (and resolves its
                // includes) again, so a later occurrence sees the include
                // files as they exist when it is reached.
                if let std::collections::hash_map::Entry::Vacant(entry) =
                    descriptor_cache.entry(descriptor)
                {
                    let (bytes, reprovided) = read_config_descriptor(descriptor)?;
                    reprovided_fds.push(reprovided);
                    entry.insert(bytes);
                }
                let bytes = descriptor_cache
                    .get(&descriptor)
                    .expect("descriptor bytes inserted above");
                loaded.push(parse_loaded_sys_config(
                    bytes,
                    format!("configuration from file descriptor {spelling}"),
                    descriptor_include_dir
                        .as_deref()
                        .expect("descriptor sources have a boot directory"),
                    embedded.as_ref(),
                    Some(descriptor),
                )?);
            }
        }
    }
    Ok(PreparedSysConfigs {
        configs: loaded,
        reprovided_fds,
    })
}

/// The `sys.config` sources that are files, skipping `-configfd` descriptors.
#[cfg(feature = "cli")]
pub(super) fn load_disk_sys_configs(
    args: &DaemonArgs,
    release_layout: Option<&crate::release_layout::ReleaseLayout>,
) -> Result<Vec<SysConfig>, DaemonError> {
    daemon_sys_config_sources(args, release_layout)?
        .iter()
        .filter_map(|source| match source {
            SysConfigSource::File(path) => Some(load_file_sys_config(path)),
            SysConfigSource::ConfigFd { .. } => None,
        })
        .collect()
}

pub(super) fn load_unprepared_file_sys_configs(
    args: &DaemonArgs,
    release_layout: Option<&crate::release_layout::ReleaseLayout>,
) -> Result<Vec<SysConfig>, DaemonError> {
    let mut loaded = Vec::new();
    for source in daemon_sys_config_sources(args, release_layout)? {
        let SysConfigSource::File(path) = source else {
            return Err(DaemonError::exception(
                "internal error: -configfd was not prepared before configuration use",
            ));
        };
        loaded.push(load_file_sys_config(&path)?);
    }
    Ok(loaded)
}

/// Collect application-environment tuples from all configured sources.
///
/// Returns `Vec<EnvTuple>` in lowest-to-highest precedence order:
///
/// 1. `.app` env defaults (rung 1, from `--boot-app` files).
/// 2. Release-discovered `sys.config` (lowest sys.config precedence).
/// 3. Explicit `--sys-config` files.
/// 4. `-config` and `-configfd` entries of the launch's flags, in order.
/// 5. `-Application Key Value` entries of the launch's flags (highest).
///
/// No ETS writes. The sys.config contents themselves reach the VM as
/// `-config` / `-configfd` boot flags, so the application controller applies
/// them in boot order; the launcher consumes these tuples directly (logger
/// fallback, kernel settings such as `dist_listen` and net ticktime, code-path
/// decisions, boot-cache keying). Malformed input is a loud startup error with
/// its file path or descriptor spelling.
pub(super) fn collect_daemon_env_tuples(
    args: &DaemonArgs,
    release_layout: Option<&crate::release_layout::ReleaseLayout>,
    loaded_sys_config: Option<&[SysConfig]>,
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

    let fallback;
    let configs = if let Some(configs) = loaded_sys_config {
        configs
    } else {
        fallback = load_unprepared_file_sys_configs(args, release_layout)?;
        &fallback
    };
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

#[cfg(all(test, unix))]
mod tests {
    use std::io::Read;
    use std::os::fd::AsRawFd;
    use std::sync::Mutex;

    use super::*;

    static FD_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn reserve_free_high_fd(min_fd: i32) -> i32 {
        let (read_end, _write_end) = rustix::pipe::pipe().expect("pipe");
        let probed =
            rustix::io::fcntl_dupfd_cloexec(&read_end, min_fd).expect("fcntl_dupfd_cloexec");
        probed.as_raw_fd()
        // Dropping `probed` and `read_end` frees `probed.as_raw_fd()`.
    }

    #[test]
    fn reprovide_config_descriptor_closes_fd_when_spawn_fails() {
        let _guard = FD_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let target_fd = reserve_free_high_fd(180);

        let err = reprovide_config_descriptor_with_spawn(target_fd, b"[].\n", |_, _| {
            Err(std::io::Error::other("simulated thread spawn failure"))
        })
        .expect_err("spawn failure must return Err");
        assert!(
            err.to_string().contains("could not reopen file descriptor"),
            "unexpected error: {err}"
        );
        assert_eq!(
            nix::unistd::close(target_fd),
            Err(nix::errno::Errno::EBADF),
            "target descriptor must not leak open when feeder thread spawn fails"
        );
    }

    #[test]
    fn reprovide_config_descriptor_roundtrips_and_closes_on_drop() {
        let _guard = FD_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let target_fd = reserve_free_high_fd(190);
        let payload = b"[{kernel, [{logger_level, info}]}].\n";

        let reprovided = reprovide_config_descriptor(target_fd, payload)
            .expect("reprovide_config_descriptor succeeds");

        let proc_path = PathBuf::from(format!("/proc/self/fd/{target_fd}"));
        let dev_path = PathBuf::from(format!("/dev/fd/{target_fd}"));
        let mut reader = std::fs::File::open(&proc_path)
            .or_else(|_| std::fs::File::open(&dev_path))
            .expect("open reprovided descriptor");
        let mut observed = Vec::new();
        reader
            .read_to_end(&mut observed)
            .expect("read reprovided payload");
        assert_eq!(observed, payload);
        drop(reader);

        // Dropping the guard closes the raw reprovided descriptor cleanly.
        drop(reprovided);
        assert_eq!(
            nix::unistd::close(target_fd),
            Err(nix::errno::Errno::EBADF),
            "reprovided descriptor must be closed when ReprovidedConfigFd drops"
        );
    }

    /// Dup `payload` onto a fresh high descriptor that reads to EOF. The
    /// returned guard must outlive the loader call: `read_config_descriptor`
    /// closes the raw number itself, so the guard is leaked afterwards rather
    /// than closed a second time.
    fn reserve_payload_descriptor(payload: &[u8]) -> (i32, rustix::fd::OwnedFd) {
        let (read_end, write_end) = rustix::pipe::pipe().expect("pipe");
        let probed = rustix::io::fcntl_dupfd_cloexec(&read_end, 200).expect("fcntl_dupfd_cloexec");
        let descriptor = probed.as_raw_fd();
        rustix::io::write(&write_end, payload).expect("write descriptor payload");
        drop(write_end);
        drop(read_end);
        (descriptor, probed)
    }

    /// A repeated `-configfd FD` occurrence resolves its includes again: with
    /// `-configfd 3 -config gate -configfd 3.config`, the gate file read sits
    /// between the two descriptor parses, so include files can change in
    /// between and the second occurrence must see the new content (OTP reads
    /// each `-configfd` occurrence at its position in the flag order).
    #[test]
    fn repeated_configfd_occurrence_resolves_includes_again() {
        let _guard = FD_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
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
            let prepared = load_daemon_sys_configs(&args, None, &bundle);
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
