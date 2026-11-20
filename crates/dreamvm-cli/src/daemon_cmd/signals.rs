//! Shutdown signals, OOM and crash dumps, SIGHUP log reopen, and `sd_notify`.

use super::*;

/// Persistent SIGTERM/SIGINT receivers for the orderly-shutdown trigger.
#[cfg(unix)]
pub(super) struct ShutdownSignals {
    term: Option<tokio::signal::unix::Signal>,
    intr: Option<tokio::signal::unix::Signal>,
}

#[cfg(unix)]
impl ShutdownSignals {
    pub(super) fn new() -> Self {
        use tokio::signal::unix::{SignalKind, signal};

        Self {
            term: signal(SignalKind::terminate()).ok(),
            intr: signal(SignalKind::interrupt()).ok(),
        }
    }

    pub(super) async fn recv(&mut self) {
        match (&mut self.term, &mut self.intr) {
            (Some(term), Some(intr)) => tokio::select! {
                _ = term.recv() => {},
                _ = intr.recv() => {},
            },
            (Some(term), None) => {
                term.recv().await;
            }
            (None, Some(intr)) => {
                intr.recv().await;
            }
            (None, None) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }

    /// Receive the next termination signal once graceful shutdown has begun.
    async fn recv_forced(&mut self) -> i32 {
        match (&mut self.term, &mut self.intr) {
            (Some(term), Some(intr)) => tokio::select! {
                _ = term.recv() => 143,
                _ = intr.recv() => 130,
            },
            (Some(term), None) => {
                term.recv().await;
                143
            }
            (None, Some(intr)) => {
                intr.recv().await;
                130
            }
            (None, None) => {
                let _ = tokio::signal::ctrl_c().await;
                130
            }
        }
    }
}

#[cfg(not(unix))]
pub(super) struct ShutdownSignals;

#[cfg(not(unix))]
impl ShutdownSignals {
    pub(super) fn new() -> Self {
        Self
    }

    pub(super) async fn recv(&mut self) {
        let _ = tokio::signal::ctrl_c().await;
    }

    async fn recv_forced(&mut self) -> i32 {
        let _ = tokio::signal::ctrl_c().await;
        1
    }
}

/// After graceful shutdown has started, make a second termination signal an
/// immediate operator override.
pub(super) fn arm_forced_shutdown_signal(
    handle: &tokio::runtime::Handle,
    mut signals: ShutdownSignals,
) {
    handle.spawn(async move {
        let code = signals.recv_forced().await;
        daemon_enote!("dreamvm daemon: second shutdown signal -- forcing exit");
        dreamvm_resources::process_exit::exit(code);
    });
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

    let created = {
        use std::time::{SystemTime, UNIX_EPOCH};
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        format!("{secs}")
    };

    let mut dump = dreamvm_logging::CrashDump::new(
        slogan,
        created,
        format!("DREAM {} [dream-vm] [64-bit]", env!("CARGO_PKG_VERSION")),
    );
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

/// Install OS-level SIGUSR1 / SIGUSR2 / SIGHUP signal handlers for the daemon's lifetime.
#[cfg(unix)]
pub(crate) fn install_signal_handlers(
    handle: &tokio::runtime::Handle,
    crashdump_path: Option<std::path::PathBuf>,
    erl_crash_dump_seconds: Option<u64>,
    crashdump_format: dreamvm_config::CrashdumpFormat,
    logging_backend: Option<Arc<dreamvm_logging::Backend>>,
) {
    use tokio::signal::unix::{SignalKind, signal};

    let path_usr1 = crashdump_path.clone();
    let secs_usr1 = erl_crash_dump_seconds;
    handle.spawn(async move {
        let mut stream = match signal(SignalKind::user_defined1()) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("SIGUSR1 handler not available: {e}");
                return;
            }
        };
        loop {
            stream.recv().await;
            tracing::info!("SIGUSR1 received -- writing crashdump (no VM stop)");
            write_crashdump_now(
                "Received SIGUSR1",
                logging_backend.as_deref(),
                path_usr1.as_deref(),
                secs_usr1,
                crashdump_format,
            );
        }
    });

    handle.spawn(async move {
        let mut stream = match signal(SignalKind::user_defined2()) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("SIGUSR2 handler not available: {e}");
                return;
            }
        };
        loop {
            stream.recv().await;
            tracing::info!(
                "SIGUSR2 received (heart protocol signal) -- \
                 heart is not supported, ignoring"
            );
        }
    });

    handle.spawn(async move {
        let mut stream = match signal(SignalKind::hangup()) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("SIGHUP handler not available: {e}");
                return;
            }
        };
        loop {
            stream.recv().await;
            match reopen_stderr_log_fd() {
                Ok(true) => {
                    tracing::info!(
                        "SIGHUP received -- stderr fd reopened on new log file \
                         (rename-and-create logrotate)"
                    );
                }
                Ok(false) => {
                    let _ = {
                        use std::io::Write as _;
                        std::io::stderr().flush()
                    };
                    tracing::info!(
                        "SIGHUP received -- stderr flushed; \
                         fd reopen skipped (fd 2 is not a named file, \
                         or not on Linux)"
                    );
                }
                Err(e) => {
                    tracing::warn!(
                        "SIGHUP received -- stderr fd reopen failed: {e}; \
                         continuing on old fd"
                    );
                }
            }
        }
    });
}

#[cfg(not(unix))]
pub(crate) fn install_signal_handlers(
    _handle: &tokio::runtime::Handle,
    _crashdump_path: Option<std::path::PathBuf>,
    _erl_crash_dump_seconds: Option<u64>,
    _crashdump_format: dreamvm_config::CrashdumpFormat,
    _logging_backend: Option<Arc<dreamvm_logging::Backend>>,
) {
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
