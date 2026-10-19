//! `sys.config`, `-configfd` and environment-tuple ingestion.

use super::*;

/// Seed `.app` env then application configuration into the scheduler's
/// `ac_tab` at boot order (the B2 ingestion consumer). Malformed input is a
/// loud startup error with its file path or descriptor spelling.
///
/// ## Ordered stacking (OTP `-config` / `-configfd` parity)
///
/// OTP's `erl` accepts multiple files and inherited descriptors. The
/// application controller flattens both flag types from `init:get_arguments/0`
/// and merges them in source order. DREAM mirrors this: later sources override
/// earlier ones per application key.
///
/// Source order (within rung 2), lowest to highest precedence (ETS last-wins):
/// 0. Release-discovered `sys.config` (lowest -- only when no `--sys-config`
///    given and a layout was found).
/// 1. `--sys-config` paths, in the order they appear on the command line.
/// 2. `-config PATH...` and `-configfd FD...` entries from `--vm-args` and
///    trailing `erl_flags`, preserving their interleaved source order.
///
/// Collect application-environment tuples from all configured sources.
///
/// Returns `Vec<EnvTuple>` in lowest-to-highest precedence order:
///
/// 1. `.app` env defaults (rung 1, from `--boot-app` files).
/// 2. Release-discovered `sys.config` (source 0, lowest sys.config precedence).
/// 3. Explicit `--sys-config` files (source 1).
/// 4. Ordered `-config` and `-configfd` entries from the effective `vm.args`.
/// 5. Application environment entries from the effective `vm.args`.
/// 6. Application environment entries from inline `erl_flags` (highest).
///
/// No ETS writes. The tuples are handed to `run_start_apps`, which emits one
/// `BootInstruction::Apply(ets:insert(ac_tab, {{env, App, Key}, Val}))` per
/// tuple, placed AFTER the `kernelProcess(application_controller, ...)` boot
/// instruction so the real OTP AC's `init/2` creates `ac_tab` first.
///
/// OTP references:
/// - `application_controller.erl:544` -- `ets:new(ac_tab, ...)` in `init/2`.
/// - `application_controller.erl:927` -- `set_env_l/2` writes env after AC starts.
#[derive(Debug)]
pub(super) enum SysConfigSource {
    File(PathBuf),
    ConfigFd { spelling: String, descriptor: i32 },
}

pub(super) const CONFIG_FD_MAX_BYTES: usize = 128 * 1024 * 1024;

pub(super) const CONFIG_FD_WARNING_INTERVAL: std::time::Duration =
    std::time::Duration::from_secs(20);

pub(super) fn otp_config_path(raw: &str) -> PathBuf {
    if raw.ends_with(".config") {
        PathBuf::from(raw)
    } else {
        PathBuf::from(format!("{raw}.config"))
    }
}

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
    parsed: &erly_config::VmArgs,
) -> Result<(), DaemonError> {
    for flag in &parsed.flags {
        match flag.name.as_str() {
            "-config" => {
                for path in &flag.args {
                    sources.push(SysConfigSource::File(otp_config_path(path)));
                }
            }
            "-configfd" => {
                if flag.args.is_empty() {
                    return Err(DaemonError::exception(
                        "-configfd requires at least one file descriptor",
                    ));
                }
                for spelling in &flag.args {
                    sources.push(SysConfigSource::ConfigFd {
                        spelling: spelling.clone(),
                        descriptor: parse_config_descriptor(spelling)?,
                    });
                }
            }
            _ => {}
        }
    }
    Ok(())
}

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

    let effective_vm_args = args
        .vm_args
        .as_deref()
        .or_else(|| release_layout.map(|layout| layout.vm_args.as_path()));
    if let Some(loaded) = &args.loaded_vm_args {
        append_vm_config_sources(&mut sources, loaded)?;
    } else if let Some(path) = effective_vm_args
        && let Ok(parsed) = read_vm_args(path)
    {
        append_vm_config_sources(&mut sources, &parsed)?;
    }
    if let Some(parsed) = &args.parsed_erl_flags {
        append_vm_config_sources(&mut sources, parsed)?;
    } else if !args.erl_flags.is_empty() {
        append_vm_config_sources(&mut sources, &erl_flags_to_vm_args(&args.erl_flags))?;
    }

    Ok(sources)
}

#[cfg(unix)]
pub(super) fn read_config_descriptor(descriptor: i32) -> Result<Vec<u8>, DaemonError> {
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
    result.map_err(|error| {
        DaemonError::exception(format!(
            "-configfd {descriptor}: could not read from file descriptor: {error}"
        ))
    })
}

#[cfg(not(unix))]
fn read_config_descriptor(descriptor: i32) -> Result<Vec<u8>, DaemonError> {
    Err(DaemonError::usage(format!(
        "-configfd {descriptor} is not supported on this platform"
    )))
}

pub(super) fn read_sys_config_include(
    raw: &str,
    base_dir: &Path,
    embedded: Option<&dreamvm_code_server::EmbeddedArchive>,
) -> std::io::Result<Vec<u8>> {
    let relative = otp_config_path(raw);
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
    embedded: Option<&dreamvm_code_server::EmbeddedArchive>,
    descriptor: Option<i32>,
) -> Result<LoadedSysConfig, DaemonError> {
    let descriptor_source = descriptor.is_some();
    let config = erly_config::parse_sys_config(bytes).map_err(|error| {
        let message = format!("{display}: {error}");
        if descriptor_source {
            DaemonError::exception(message)
        } else {
            DaemonError::usage(message)
        }
    })?;
    let configfd_cache = descriptor.map(|fd| (fd, sys_config_to_etf(&config)));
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
    Ok(LoadedSysConfig {
        display,
        config,
        configfd_cache,
    })
}

pub(super) fn sys_config_to_etf(config: &erly_config::SysConfig) -> erly_etf::Term {
    use erly_config::SysConfigEntry;
    use erly_etf::Term;

    let entries = config
        .entries
        .iter()
        .map(|entry| match entry {
            SysConfigEntry::App { name, env } => {
                let env = env
                    .iter()
                    .map(|(key, value)| Term::Tuple(vec![Term::Atom(key.clone()), value.clone()]))
                    .collect();
                Term::Tuple(vec![
                    Term::Atom(name.clone()),
                    Term::List {
                        elements: env,
                        tail: Box::new(Term::Nil),
                    },
                ])
            }
            SysConfigEntry::Include { path } => Term::List {
                elements: path.chars().map(|ch| Term::Integer(ch as i32)).collect(),
                tail: Box::new(Term::Nil),
            },
        })
        .collect();
    Term::List {
        elements: entries,
        tail: Box::new(Term::Nil),
    }
}

pub(super) fn configfd_boot_context(
    args: &DaemonArgs,
    bundle: &dreamvm_code_server::RuntimeBundle,
) -> Result<(PathBuf, Option<dreamvm_code_server::EmbeddedArchive>), DaemonError> {
    if let Some(path) = args.boot.as_deref()
        && path.is_file()
    {
        return Ok((
            path.parent()
                .unwrap_or_else(|| Path::new("."))
                .to_path_buf(),
            None,
        ));
    }

    let otp = resolve_otp_source(args, bundle)?;
    let raw = args
        .boot
        .as_deref()
        .and_then(Path::to_str)
        .unwrap_or("start");
    let boot = resolve_boot_value(raw, &otp).ok_or_else(|| {
        DaemonError::exception(format!(
            "-configfd: cannot resolve boot script {raw:?} for relative include paths"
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

pub(super) fn load_daemon_sys_configs(
    args: &DaemonArgs,
    release_layout: Option<&crate::release_layout::ReleaseLayout>,
    bundle: &dreamvm_code_server::RuntimeBundle,
) -> Result<Vec<LoadedSysConfig>, DaemonError> {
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
    let mut loaded = Vec::with_capacity(sources.len());

    for source in sources {
        match source {
            SysConfigSource::File(path) => {
                let bytes = std::fs::read(&path).map_err(|error| {
                    DaemonError::usage(format!("cannot read {}: {error}", path.display()))
                })?;
                let include_dir = path.parent().unwrap_or_else(|| Path::new("."));
                loaded.push(parse_loaded_sys_config(
                    &bytes,
                    path.display().to_string(),
                    include_dir,
                    None,
                    None,
                )?);
            }
            SysConfigSource::ConfigFd {
                spelling,
                descriptor,
            } => {
                if let std::collections::hash_map::Entry::Vacant(entry) =
                    descriptor_cache.entry(descriptor)
                {
                    entry.insert(read_config_descriptor(descriptor)?);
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
    Ok(loaded)
}

pub(super) fn load_unprepared_file_sys_configs(
    args: &DaemonArgs,
    release_layout: Option<&crate::release_layout::ReleaseLayout>,
) -> Result<Vec<LoadedSysConfig>, DaemonError> {
    let mut loaded = Vec::new();
    for source in daemon_sys_config_sources(args, release_layout)? {
        let SysConfigSource::File(path) = source else {
            return Err(DaemonError::exception(
                "internal error: -configfd was not prepared before configuration use",
            ));
        };
        let bytes = std::fs::read(&path).map_err(|error| {
            DaemonError::usage(format!("cannot read {}: {error}", path.display()))
        })?;
        let include_dir = path.parent().unwrap_or_else(|| Path::new("."));
        loaded.push(parse_loaded_sys_config(
            &bytes,
            path.display().to_string(),
            include_dir,
            None,
            None,
        )?);
    }
    Ok(loaded)
}

pub(super) fn collect_daemon_env_tuples(
    args: &DaemonArgs,
    release_layout: Option<&crate::release_layout::ReleaseLayout>,
    loaded_sys_config: Option<&[LoadedSysConfig]>,
) -> Result<Vec<EnvTuple>, DaemonError> {
    let mut tuples: Vec<EnvTuple> = Vec::new();

    // Rung 1: `.app` env defaults (lowest precedence for their app/key).
    for app_path in &args.boot_app {
        let bytes = std::fs::read(app_path)
            .map_err(|e| DaemonError::usage(format!("cannot read {}: {e}", app_path.display())))?;
        let app = erly_app_resource::from_source_bytes(&bytes)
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
        tuples.extend(collect_env_tuples_from_sys_config(&loaded.config));
    }

    let effective_vm_args = args
        .vm_args
        .as_deref()
        .or_else(|| release_layout.map(|layout| layout.vm_args.as_path()));
    if let Some(loaded) = &args.loaded_vm_args {
        let display = effective_vm_args
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "vm.args".to_owned());
        tuples.extend(collect_command_env_tuples(loaded, &display)?);
    } else if let Some(path) = effective_vm_args {
        let parsed = read_vm_args(path)?;
        tuples.extend(collect_command_env_tuples(
            &parsed,
            &path.display().to_string(),
        )?);
    }
    if let Some(parsed) = &args.parsed_erl_flags {
        tuples.extend(collect_command_env_tuples(parsed, "inline Erlang flags")?);
    } else if !args.erl_flags.is_empty() {
        tuples.extend(collect_command_env_tuples(
            &erl_flags_to_vm_args(&args.erl_flags),
            "inline Erlang flags",
        )?);
    }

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
    args: &erly_config::VmArgs,
    display: &str,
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
        for pair in flag.args.chunks_exact(2) {
            let key = parse_command_env_term(app, "key", &pair[0], display)?;
            let value = parse_command_env_term(app, "value", &pair[1], display)?;
            occurrence.push((app.to_owned(), key, value));
        }
        occurrence.reverse();
        tuples.extend(occurrence);
    }

    Ok(tuples)
}

pub(super) fn parse_command_env_term(
    app: &str,
    role: &str,
    raw: &str,
    display: &str,
) -> Result<erly_etf::Term, DaemonError> {
    let source = format!("{raw}.");
    erly_erl_term::parse_term(source.as_bytes()).map_err(|error| {
        DaemonError::usage(format!(
            "{display}: invalid -{app} application environment {role} {raw:?}: {error}"
        ))
    })
}
