//! OS signal dispositions, OOM and crash dumps, and `sd_notify`.

use std::sync::atomic::{AtomicBool, Ordering};

use super::*;

/// Boot dispositions of the signals OTP's emulator manages
/// (`erts/emulator/sys/unix/sys.c`): `erts_sys_unix_later_init` handles
/// SIGTERM and SIGUSR1 and ignores SIGCHLD, and `init_break_handler` handles
/// SIGQUIT. Kernel's `erl_signal_handler` turns the handled ones into
/// `init:stop/0`, `erlang:halt("Received SIGUSR1")`, and `erlang:halt/0`.
/// SIGINT belongs to the break path; see [`trap_interrupt`].
///
/// `dreamvm daemon` leaves SIGUSR1 at `default` instead, so its operator
/// trap writes a live crashdump; see [`trap_daemon_operator_signals`].
pub(super) fn set_otp_boot_dispositions(
    owner: &dreamvm_os_signal::OsSignalOwner,
    daemon: bool,
) -> Result<(), DaemonError> {
    use dreamvm_os_signal::{Disposition, OsSignal};

    let usr1 = if daemon {
        Disposition::Default
    } else {
        Disposition::Handle
    };
    for (signal, disposition) in [
        (OsSignal::Term, Disposition::Handle),
        (OsSignal::Usr1, usr1),
        (OsSignal::Chld, Disposition::Ignore),
        (OsSignal::Quit, Disposition::Handle),
    ] {
        match owner.set_disposition(signal, disposition) {
            Ok(()) | Err(dreamvm_os_signal::SetError::Unsupported(_)) => {}
            Err(error) => {
                return Err(DaemonError::load(format!(
                    "cannot set the boot disposition of {}: {error}",
                    signal.name()
                )));
            }
        }
    }
    Ok(())
}

/// `dreamvm daemon`'s operator signals, documented in the deployment
/// reference: SIGUSR1 writes a live crashdump without stopping the VM, SIGHUP
/// reopens a stderr log file for rotation, and SIGUSR2 is logged and
/// ignored. Each acts only while the signal's disposition is still
/// `default`, in place of the default action; once the application sets it
/// with `os:set_signal/2`, the BEAM disposition decides. The `erl` launchers
/// install none of these and keep OTP's default actions.
pub(super) fn trap_daemon_operator_signals(
    owner: &dreamvm_os_signal::OsSignalOwner,
    crashdump_path: Option<std::path::PathBuf>,
    erl_crash_dump_seconds: Option<u64>,
    crashdump_format: dreamvm_config::CrashdumpFormat,
) -> Vec<dreamvm_os_signal::SignalTrap> {
    use dreamvm_os_signal::{Disposition, OsSignal};

    let traps = [
        owner.trap(OsSignal::Usr1, move |_, disposition| {
            if disposition == Disposition::Default {
                tracing::info!("SIGUSR1 received -- writing crashdump (no VM stop)");
                write_crashdump_now(
                    "Received SIGUSR1",
                    None,
                    crashdump_path.as_deref(),
                    erl_crash_dump_seconds,
                    crashdump_format,
                );
            }
        }),
        owner.trap(OsSignal::Usr2, |_, disposition| {
            if disposition == Disposition::Default {
                tracing::info!(
                    "SIGUSR2 received (heart protocol signal) -- heart is not supported, ignoring"
                );
            }
        }),
        owner.trap(OsSignal::Hup, |_, disposition| {
            if disposition == Disposition::Default {
                reopen_log_on_sighup();
            }
        }),
    ];
    traps
        .into_iter()
        .filter_map(|trap| {
            trap.map_err(|error| tracing::warn!("daemon signal trap not available: {error}"))
                .ok()
        })
        .collect()
}

fn reopen_log_on_sighup() {
    #[cfg(unix)]
    match reopen_stderr_log_fd() {
        Ok(true) => tracing::info!(
            "SIGHUP received -- stderr fd reopened on new log file (rename-and-create logrotate)"
        ),
        Ok(false) => {
            let _ = {
                use std::io::Write as _;
                std::io::stderr().flush()
            };
            tracing::info!(
                "SIGHUP received -- stderr flushed; fd reopen skipped \
                 (fd 2 is not a named file, or not on Linux)"
            );
        }
        Err(e) => {
            tracing::warn!("SIGHUP received -- stderr fd reopen failed: {e}; continuing on old fd")
        }
    }
}

/// Reopen stderr (fd 2) on the same path it currently points to.
#[cfg(unix)]
pub(super) fn reopen_stderr_log_fd() -> std::io::Result<bool> {
    use rustix::fs::{Mode, OFlags, open};
    use rustix::stdio::dup2_stderr;

    #[cfg(target_os = "linux")]
    let log_path = {
        let link = std::fs::read_link("/proc/self/fd/2")?;
        if !link.is_absolute() {
            return Ok(false);
        }
        let s = link.to_string_lossy();
        if s.starts_with("socket:") || s.starts_with("pipe:") || s.starts_with("anon_inode:") {
            return Ok(false);
        }
        link
    };
    #[cfg(not(target_os = "linux"))]
    {
        return Ok(false);
    }

    {
        use std::io::Write as _;
        let _ = std::io::stderr().flush();
    }

    let new_fd = open(
        log_path.as_os_str(),
        OFlags::WRONLY | OFlags::CREATE | OFlags::APPEND,
        Mode::from_raw_mode(0o644),
    )?;

    dup2_stderr(new_fd).map_err(std::io::Error::from)?;
    Ok(true)
}

/// What a handled SIGTERM does when no `erl_signal_server` receives it.
///
/// OTP drops such a signal (`sys.c::signal_notify_requested`), and the `erl`
/// launchers do too once they serve. DREAM's slower boot widens that window,
/// so during boot SIGTERM cancels the boot instead. A `dreamvm daemon`
/// started without a boot script runs no kernel and so no
/// `erl_signal_server`; once ready it stops in order on SIGTERM.
pub(super) enum UndeliveredSigterm {
    /// Drop the signal, as OTP does.
    Drop,
    /// Exit 0 without the shutdown drain.
    CancelBoot,
    /// Stop the serve loop in order.
    Stop {
        stop_flag: Arc<AtomicBool>,
        dir: std::sync::Weak<dreamvm_core_actor::PidSlotDirectory>,
    },
}

static UNDELIVERED_SIGTERM: std::sync::Mutex<UndeliveredSigterm> =
    std::sync::Mutex::new(UndeliveredSigterm::Drop);

/// Sets what an undelivered SIGTERM does from now on.
pub(super) fn set_undelivered_sigterm(action: UndeliveredSigterm) {
    *UNDELIVERED_SIGTERM
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = action;
}

/// The CLI VM's answer to a handled signal no `erl_signal_server` received.
pub(crate) fn undelivered_os_signal(signal: dreamvm_os_signal::OsSignal) {
    if signal != dreamvm_os_signal::OsSignal::Term {
        return;
    }
    let action = UNDELIVERED_SIGTERM
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match &*action {
        UndeliveredSigterm::Drop => {}
        UndeliveredSigterm::CancelBoot => {
            daemon_enote!("dreamvm daemon: SIGTERM during boot -- exiting");
            dreamvm_resources::process_exit::exit(0);
        }
        UndeliveredSigterm::Stop { stop_flag, dir } => {
            stop_flag.store(true, Ordering::Release);
            if let Some(dir) = dir.upgrade() {
                for shard in &dir.shards {
                    shard.doorbell.notify();
                }
            }
        }
    }
}

/// Traps SIGINT for the serve loop: the first stops the VM in order, and a
/// second during that shutdown exits at once, as a second break request does
/// in OTP (`sys.c::break_requested`).
pub(super) fn trap_interrupt(
    owner: &dreamvm_os_signal::OsSignalOwner,
    stop_flag: &Arc<AtomicBool>,
    dir: &Arc<dreamvm_core_actor::PidSlotDirectory>,
) -> Option<dreamvm_os_signal::SignalTrap> {
    let stop_flag = Arc::clone(stop_flag);
    let dir = Arc::downgrade(dir);
    let trap = owner.trap(dreamvm_os_signal::OsSignal::Int, move |_, _| {
        if stop_flag.swap(true, Ordering::AcqRel) {
            daemon_enote!("dreamvm daemon: second shutdown signal -- forcing exit");
            dreamvm_resources::process_exit::exit(130);
        }
        if let Some(dir) = dir.upgrade() {
            for shard in &dir.shards {
                shard.doorbell.notify();
            }
        }
    });
    match trap {
        Ok(trap) => Some(trap),
        Err(error) => {
            tracing::warn!("SIGINT shutdown trap not available: {error}");
            None
        }
    }
}

/// Process-global crashdump path snapshot for the OOM hook.
pub(super) static OOM_CRASHDUMP_PATH: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Dump-seconds cap for the OOM hook (seconds; 0 = no cap).
pub(super) static OOM_DUMP_SECONDS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Crashdump format for the OOM hook: 0 = Both, 1 = Cbor, 2 = Text.
pub(super) static OOM_DUMP_FORMAT: std::sync::atomic::AtomicU8 =
    std::sync::atomic::AtomicU8::new(0);

/// VM-owned state made available to the process-wide panic hook.
#[derive(Default)]
pub(super) struct PanicCapture {
    pub(super) logging_backend: std::sync::OnceLock<Arc<dreamvm_logging::Backend>>,
}

struct LiveVmCrashHandles {
    dir: std::sync::Weak<dreamvm_core_actor::PidSlotDirectory>,
    code_server: std::sync::Weak<dreamvm_core_code::CodeServer>,
    atoms: std::sync::Weak<dreamvm_core_word::AtomTable>,
}

static LIVE_VM_HANDLES: std::sync::Mutex<Option<LiveVmCrashHandles>> = std::sync::Mutex::new(None);

/// Registers weak handles to the active CLI VM so `SIGUSR1`, `erlang:halt(Slogan)`, and
/// fatal crashdumps populate live processes, schedulers, modules, `FlightRing`, and incidents.
pub(crate) fn register_live_crashdump_vm(
    dir: &Arc<dreamvm_core_actor::PidSlotDirectory>,
    code_server: Option<&Arc<dreamvm_core_code::CodeServer>>,
    atoms: &Arc<dreamvm_core_word::AtomTable>,
) {
    *LIVE_VM_HANDLES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(LiveVmCrashHandles {
        dir: Arc::downgrade(dir),
        code_server: code_server.map_or_else(std::sync::Weak::new, Arc::downgrade),
        atoms: Arc::downgrade(atoms),
    });
}

/// Install the allocator error hook that writes a crashdump before OOM abort.
pub(super) fn install_oom_hook(
    path: Option<&std::path::Path>,
    dump_seconds: Option<u64>,
    format: dreamvm_config::CrashdumpFormat,
) {
    if let Some(p) = path {
        let _ = OOM_CRASHDUMP_PATH.set(p.to_string_lossy().into_owned());
    }
    if let Some(s) = dump_seconds {
        OOM_DUMP_SECONDS.store(s, std::sync::atomic::Ordering::Release);
    }
    let fmt_byte: u8 = match format {
        dreamvm_config::CrashdumpFormat::Both => 0,
        dreamvm_config::CrashdumpFormat::Cbor => 1,
        dreamvm_config::CrashdumpFormat::Text => 2,
    };
    OOM_DUMP_FORMAT.store(fmt_byte, std::sync::atomic::Ordering::Release);

    #[cfg(feature = "oom-hook")]
    {
        std::alloc::set_alloc_error_hook(oom_hook_fn);
    }

    #[cfg(not(feature = "oom-hook"))]
    {
        tracing::trace!(
            "OOM crashdump hook not installed (requires `oom-hook` feature + nightly Rust \
             or stable once rust-lang/rust#51245 lands); OOM will abort without a crashdump"
        );
    }
}

/// The bare-function OOM hook body.
#[cfg(feature = "oom-hook")]
pub(super) fn oom_hook_fn(layout: std::alloc::Layout) {
    use std::io::Write;
    let _ = write!(
        std::io::stderr(),
        "dreamvm daemon: VM aborted: out of memory; \
         layout=size:{} align:{}\n",
        layout.size(),
        layout.align()
    );

    let path: Option<&std::path::Path> = OOM_CRASHDUMP_PATH
        .get()
        .map(|s| std::path::Path::new(s.as_str()));
    let dump_seconds_raw = OOM_DUMP_SECONDS.load(std::sync::atomic::Ordering::Acquire);
    let dump_seconds = if dump_seconds_raw == 0 {
        None
    } else {
        Some(dump_seconds_raw)
    };
    let dump_format = match OOM_DUMP_FORMAT.load(std::sync::atomic::Ordering::Acquire) {
        1 => dreamvm_config::CrashdumpFormat::Cbor,
        2 => dreamvm_config::CrashdumpFormat::Text,
        _ => dreamvm_config::CrashdumpFormat::Both,
    };

    write_crashdump_now(
        "VM aborted: out of memory",
        None,
        path,
        dump_seconds,
        dump_format,
    );

    panic!(
        "VM aborted: out of memory (size={}, align={})",
        layout.size(),
        layout.align()
    );
}

/// The daemon panic hook's P6 / P5 gate.
pub(super) fn daemon_crash_reason(payload: &str) -> Option<String> {
    if dreamvm_resources::in_caught_dispatch() {
        return None;
    }
    let reason =
        match dreamvm_logging::capture_crash_backtrace(!dreamvm_resources::in_caught_dispatch()) {
            Some(backtrace) => format!("Rust panic: {payload}\n{backtrace}"),
            None => format!("Rust panic: {payload}"),
        };
    Some(reason)
}

/// Return OTP's `Calling Thread` label for the thread performing capture.
pub(super) fn crashdump_calling_thread() -> String {
    let current = std::thread::current();
    match current.name() {
        Some("dreamvm-scheduler" | "dreamvm-core-main") => "scheduler:1".to_string(),
        Some(name) => name
            .strip_prefix("dreamvm-scheduler-")
            .or_else(|| name.strip_prefix("dreamvm-core-worker-"))
            .and_then(|suffix| suffix.parse::<u32>().ok())
            .filter(|id| *id > 0)
            .map(|id| format!("scheduler:{id}"))
            .unwrap_or_else(|| name.to_string()),
        None => format!("{:?}", current.id()),
    }
}

/// Builds the crash dump both writers share: slogan, system version, calling thread, recent
/// log lines, and build provenance.
fn build_crashdump(
    slogan: &str,
    logging_backend: Option<&dreamvm_logging::Backend>,
) -> dreamvm_logging::CrashDump {
    let created = {
        use std::time::{SystemTime, UNIX_EPOCH};
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        format!("{secs}")
    };

    let mut dump = {
        let handles = LIVE_VM_HANDLES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .and_then(|h| {
                Some((
                    h.dir.upgrade()?,
                    h.code_server.upgrade(),
                    h.atoms.upgrade()?,
                ))
            });
        if let Some((dir, cs, atoms)) = handles {
            let now_ns = dir
                .real_time_origin()
                .map_or(0, |o| o.elapsed().as_nanos() as u64);
            let opts = dreamvm_core_exec::snapshot_cbor::SnapshotOptions {
                slogan: slogan.to_string(),
                created,
                system_version: format!("DREAM {} [dream-vm] [64-bit]", env!("CARGO_PKG_VERSION")),
                collection_mode: "crash_frozen_atomic".to_string(),
                tier: dreamvm_logging::crashdump::SnapshotTier::Full,
                sections: Vec::new(),
                max_procs: 16_384,
                max_flight_events: 4_096,
                max_bytes: 64 * 1024 * 1024,
                now_ns,
                incident_id: None,
            };
            dreamvm_core_exec::snapshot_cbor::capture_live_crashdump(
                &dir,
                cs.as_deref(),
                &atoms,
                &opts,
            )
        } else {
            dreamvm_logging::CrashDump::new(
                slogan,
                created,
                format!("DREAM {} [dream-vm] [64-bit]", env!("CARGO_PKG_VERSION")),
            )
        }
    };
    dump.triggering_thread = Some(crashdump_calling_thread());

    if let Some(backend) = logging_backend {
        dump.capture_recent_log_from(backend);
    }

    dump.build_info = Some(match dreamvm_resources::build_info() {
        Some(bi) => dreamvm_logging::crashdump::BuildInfoSection {
            generated: true,
            runtime_profile: Some(bi.runtime_profile.clone()),
            otp_archive_sha256: bi.otp_archive_sha256.clone(),
            elixir_archive_sha256: bi.elixir_archive_sha256.clone(),
            rust_target: Some(bi.rust_target.clone()),
            manifest_sha256: Some(bi.manifest_sha256.clone()),
            lockfile_sha256: Some(bi.lockfile_sha256.clone()),
            applications: bi
                .applications
                .iter()
                .map(
                    |application| dreamvm_logging::crashdump::ApplicationBuildEntry {
                        name: application.name.clone(),
                        version: application.version.clone(),
                        sha256: application.sha256.clone(),
                    },
                )
                .collect(),
            application_bundle_sha256: bi.application_bundle_sha256.clone(),
            natives: bi
                .natives
                .iter()
                .map(|nc| dreamvm_logging::crashdump::NativeCrateEntry {
                    name: nc.name.clone(),
                    source: nc.source.clone(),
                    rustler_shim: nc.rustler_shim,
                })
                .collect(),
        },
        None => dreamvm_logging::crashdump::BuildInfoSection {
            generated: false,
            runtime_profile: None,
            otp_archive_sha256: None,
            elixir_archive_sha256: None,
            rust_target: None,
            manifest_sha256: None,
            lockfile_sha256: None,
            applications: Vec::new(),
            application_bundle_sha256: None,
            natives: Vec::new(),
        },
    });
    dump
}

/// Finishes an `erlang:halt(Slogan)` as ERTS `erts_exit(ERTS_DUMP_EXIT, ...)` does: the slogan
/// on stderr, then an OTP text crash dump at `ERL_CRASH_DUMP` (default `erl_crash.dump`).
/// `ERL_CRASH_DUMP_SECONDS=0` or `ERL_CRASH_DUMP_BYTES=0` skips the dump, and a positive
/// `ERL_CRASH_DUMP_BYTES` caps its size (OTP `erl_crash_dump.c`).
pub(crate) fn write_halt_crashdump(slogan: &str) {
    use std::io::Write as _;
    // ERTS writes these lines through `erts_fprintf`, which ends each with CR LF.
    eprint!("{slogan}\r\n");
    let env_number = |name: &str| std::env::var(name).ok().map(|v| v.trim().parse::<i64>());
    if matches!(env_number("ERL_CRASH_DUMP_SECONDS"), Some(Ok(0))) {
        return;
    }
    let limit = match env_number("ERL_CRASH_DUMP_BYTES") {
        Some(Ok(0)) => return,
        Some(Ok(n)) if n > 0 => usize::try_from(n).ok(),
        _ => None,
    };
    let path = std::env::var_os("ERL_CRASH_DUMP")
        .map_or_else(|| "erl_crash.dump".into(), std::path::PathBuf::from);
    eprint!("\r\nCrash dump is being written to: {}...", path.display());
    let Ok(mut file) = std::fs::File::create(&path) else {
        return;
    };
    let text = dreamvm_logging::crashdump_to_text(&build_crashdump(slogan, None));
    let bytes = limit.map_or(text.as_bytes(), |n| &text.as_bytes()[..n.min(text.len())]);
    let _ = file.write_all(bytes);
    eprint!("done\r\n");
}

/// Write a crashdump to the path resolved from `ERL_CRASH_DUMP` / `dream.toml
/// [crashdump] path` / the default `erl_crash.dump`.
pub(crate) fn write_crashdump_now(
    slogan: &str,
    logging_backend: Option<&dreamvm_logging::Backend>,
    crashdump_path: Option<&std::path::Path>,
    erl_crash_dump_seconds: Option<u64>,
    format: dreamvm_config::CrashdumpFormat,
) {
    let _deadline = erl_crash_dump_seconds.and_then(|s| {
        if s == 0 {
            None
        } else {
            Some(std::time::Instant::now() + std::time::Duration::from_secs(s))
        }
    });

    let requested_path: std::path::PathBuf = std::env::var("ERL_CRASH_DUMP")
        .ok()
        .map(std::path::PathBuf::from)
        .or_else(|| crashdump_path.map(|p| p.to_path_buf()))
        .unwrap_or_else(|| std::path::PathBuf::from("erl_crash.dump"));

    let text_path: std::path::PathBuf = requested_path
        .parent()
        .map(|dir| dir.join("erl_crash.dump"))
        .unwrap_or_else(|| std::path::PathBuf::from("erl_crash.dump"));
    let cbor_path = if format.write_text() && format.write_cbor() && requested_path == text_path {
        let mut name = requested_path.as_os_str().to_os_string();
        name.push(".cbor");
        std::path::PathBuf::from(name)
    } else {
        requested_path
    };

    let dump = build_crashdump(slogan, logging_backend);

    if format.write_text() {
        match std::fs::File::create(&text_path) {
            Ok(file) => {
                let mut w = std::io::BufWriter::new(file);
                match dreamvm_logging::emit_text(&dump, &mut w) {
                    Ok(()) => eprintln!(
                        "dreamvm: OTP text crashdump written to {}",
                        text_path.display()
                    ),
                    Err(e) => eprintln!("dreamvm: OTP text crashdump write failed: {e}"),
                }
            }
            Err(e) => eprintln!(
                "dreamvm: cannot create OTP text crashdump {}: {e}",
                text_path.display()
            ),
        }
    }

    if format.write_cbor() {
        let file = match std::fs::File::create(&cbor_path) {
            Ok(f) => f,
            Err(e) => {
                eprintln!(
                    "dreamvm: cannot create CBOR crashdump {}: {e}",
                    cbor_path.display()
                );
                return;
            }
        };
        match dreamvm_logging::write_crashdump(&dump, std::io::BufWriter::new(file)) {
            Ok(()) => eprintln!(
                "dreamvm: CBOR crashdump written to {} ({} processes, {} ETS tables)",
                cbor_path.display(),
                dump.processes.len(),
                dump.ets_tables.len()
            ),
            Err(e) => eprintln!("dreamvm: CBOR crashdump write failed: {e}"),
        }
    }
}

#[cfg(unix)]
pub(super) fn sd_notify_send(socket_path: &str, payload: &[u8], label: &str) {
    use std::os::unix::net::UnixDatagram;

    let sock = match UnixDatagram::unbound() {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!("sd_notify: cannot create Unix datagram socket: {e}");
            return;
        }
    };
    let result = if let Some(name) = socket_path.strip_prefix('@') {
        #[cfg(target_os = "linux")]
        {
            use std::os::linux::net::SocketAddrExt;

            std::os::unix::net::SocketAddr::from_abstract_name(name.as_bytes())
                .and_then(|address| sock.send_to_addr(payload, &address))
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = name;
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "abstract Unix sockets are only available on Linux",
            ))
        }
    } else {
        sock.send_to(payload, socket_path)
    };

    match result {
        Ok(_) => tracing::info!("sd_notify: {label} sent to {socket_path}"),
        Err(e) => tracing::warn!("sd_notify: send to {socket_path} failed: {e}"),
    }
}

/// Emit `READY=1` on `$NOTIFY_SOCKET` (systemd `sd_notify(3)` protocol).
pub(crate) fn sd_notify_ready() {
    #[cfg(unix)]
    {
        let socket_path = match std::env::var("NOTIFY_SOCKET") {
            Ok(p) if !p.is_empty() => p,
            _ => return,
        };
        sd_notify_send(&socket_path, b"READY=1\n", "READY=1");
    }
}

/// Emit `STOPPING=1` on `$NOTIFY_SOCKET` (systemd `sd_notify(3)` protocol).
pub(crate) fn sd_notify_stopping() {
    #[cfg(unix)]
    {
        let socket_path = match std::env::var("NOTIFY_SOCKET") {
            Ok(p) if !p.is_empty() => p,
            _ => return,
        };
        sd_notify_send(&socket_path, b"STOPPING=1\n", "STOPPING=1");
    }
}
