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
    owner: &dreamvm_resources::os_signal::OsSignalOwner,
    daemon: bool,
) -> Result<(), DaemonError> {
    use dreamvm_resources::os_signal::{Disposition, OsSignal};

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
            Ok(()) | Err(dreamvm_resources::os_signal::SetError::Unsupported(_)) => {}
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
    owner: &dreamvm_resources::os_signal::OsSignalOwner,
    crashdump_path: Option<std::path::PathBuf>,
    erl_crash_dump_seconds: Option<u64>,
    crashdump_format: dreamvm_host_runtime::config::CrashdumpFormat,
) -> Vec<dreamvm_resources::os_signal::SignalTrap> {
    use dreamvm_resources::os_signal::{Disposition, OsSignal};

    let traps = [
        owner.trap(OsSignal::Usr1, move |_, disposition| {
            if disposition == Disposition::Default {
                tracing::info!("SIGUSR1 received -- writing crashdump (no VM stop)");
                write_crashdump_now(
                    "Received SIGUSR1",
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

/// How a launcher's VM routes a handled SIGTERM, during its boot and after.
///
/// OTP delivers SIGTERM as `{notify, sigterm}` to `erl_signal_server`
/// (`sys.c::signal_notify_requested`) and drops it until kernel's
/// `erl_signal_handler` can act on it: the emulator drops it before
/// `erl_signal_server` registers, and that handlerless `gen_event` drops it
/// until `kernel:start/2` adds the handler after `kernel_sup` starts. DREAM's
/// slower boot widens that window, so until its code server reports the boot
/// started SIGTERM cancels the boot instead.
pub(super) struct BootSigterm {
    /// The booting VM's code server.
    pub(super) code_server: std::sync::Weak<dreamvm_core_code::CodeServer>,
    /// What a SIGTERM after boot does when no `erl_signal_server` receives it.
    pub(super) unreceived: UnreceivedSigterm,
}

/// What a SIGTERM after boot does when no `erl_signal_server` receives it.
#[derive(Clone)]
pub(super) enum UnreceivedSigterm {
    /// Drop the signal, as OTP does.
    Drop,
    /// Stop the serve loop in order. A `dreamvm daemon` booted without kernel
    /// has no `erl_signal_server`.
    Stop {
        stop_flag: Arc<AtomicBool>,
        dir: std::sync::Weak<dreamvm_core_actor::PidSlotDirectory>,
    },
}

static BOOT_SIGTERM: std::sync::Mutex<Option<BootSigterm>> = std::sync::Mutex::new(None);

/// Routes this process's SIGTERM through `boot` from now on.
pub(super) fn set_boot_sigterm(boot: BootSigterm) {
    *BOOT_SIGTERM
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(boot);
}

/// The CLI VM's route for a handled signal; see
/// `VmIsolate::claim_os_signals`. Without a [`BootSigterm`], every signal goes
/// to `erl_signal_server`, as in OTP.
pub(crate) fn route_os_signal(
    signal: dreamvm_resources::os_signal::OsSignal,
    notify: &dyn Fn() -> bool,
) {
    let unreceived = if signal == dreamvm_resources::os_signal::OsSignal::Term {
        let boot = BOOT_SIGTERM
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match boot.as_ref() {
            Some(boot)
                if boot
                    .code_server
                    .upgrade()
                    .is_some_and(|code_server| !code_server.boot_started()) =>
            {
                daemon_enote!("dreamvm daemon: SIGTERM during boot -- exiting");
                dreamvm_resources::process_exit::exit(0);
            }
            Some(boot) => Some(boot.unreceived.clone()),
            None => None,
        }
    } else {
        None
    };
    if !notify()
        && let Some(UnreceivedSigterm::Stop { stop_flag, dir }) = unreceived
    {
        stop_flag.store(true, Ordering::Release);
        if let Some(dir) = dir.upgrade() {
            for shard in &dir.shards {
                shard.doorbell.notify();
            }
        }
    }
}

/// Traps SIGINT for the serve loop: the first stops the VM in order, and a
/// second during that shutdown exits at once, as a second break request does
/// in OTP (`sys.c::break_requested`).
pub(super) fn trap_interrupt(
    owner: &dreamvm_resources::os_signal::OsSignalOwner,
    stop_flag: &Arc<AtomicBool>,
    dir: &Arc<dreamvm_core_actor::PidSlotDirectory>,
) -> Option<dreamvm_resources::os_signal::SignalTrap> {
    let stop_flag = Arc::clone(stop_flag);
    let dir = Arc::downgrade(dir);
    let trap = owner.trap(dreamvm_resources::os_signal::OsSignal::Int, move |_, _| {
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

struct LiveVmCrashHandles {
    dir: std::sync::Weak<dreamvm_core_actor::PidSlotDirectory>,
    code_server: std::sync::Weak<dreamvm_core_code::CodeServer>,
    atoms: std::sync::Weak<dreamvm_core_word::AtomTable>,
    logging: std::sync::Weak<dreamvm_host_runtime::logging::Backend>,
}

static LIVE_VM_HANDLES: std::sync::Mutex<Option<LiveVmCrashHandles>> = std::sync::Mutex::new(None);

/// Registers weak handles to the active CLI VM so `SIGUSR1`, `erlang:halt(Slogan)`, and
/// fatal crashdumps populate live processes, schedulers, modules, `FlightRing`, incidents,
/// and the VM's recent log events.
pub(crate) fn register_live_crashdump_vm(
    dir: &Arc<dreamvm_core_actor::PidSlotDirectory>,
    code_server: Option<&Arc<dreamvm_core_code::CodeServer>>,
    atoms: &Arc<dreamvm_core_word::AtomTable>,
    logging: &Arc<dreamvm_host_runtime::logging::Backend>,
) {
    *LIVE_VM_HANDLES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(LiveVmCrashHandles {
        dir: Arc::downgrade(dir),
        code_server: code_server.map_or_else(std::sync::Weak::new, Arc::downgrade),
        atoms: Arc::downgrade(atoms),
        logging: Arc::downgrade(logging),
    });
}

/// The daemon panic hook's P6 / P5 gate.
pub(super) fn daemon_crash_reason(payload: &str) -> Option<String> {
    if dreamvm_resources::in_caught_dispatch() {
        return None;
    }
    let reason = match dreamvm_host_runtime::logging::capture_crash_backtrace(
        !dreamvm_resources::in_caught_dispatch(),
    ) {
        Some(backtrace) => format!("Rust panic: {payload}\n{backtrace}"),
        None => format!("Rust panic: {payload}"),
    };
    Some(reason)
}

/// Return OTP's `Calling Thread` label for the thread performing capture.
pub(super) fn crashdump_calling_thread() -> String {
    let current = std::thread::current();
    match current.name() {
        Some(name) => calling_thread_label(name),
        None => format!("{:?}", current.id()),
    }
}

/// OTP numbers schedulers from 1; DREAM's scheduler threads are `dream-sched-<index>`
/// from 0, and the daemon's main thread counts as the first.
fn calling_thread_label(name: &str) -> String {
    if name == "dreamvm-core-main" {
        return "scheduler:1".to_string();
    }
    name.strip_prefix("dream-sched-")
        .and_then(|index| index.parse::<u32>().ok())
        .and_then(|index| index.checked_add(1))
        .map_or_else(|| name.to_string(), |id| format!("scheduler:{id}"))
}

/// The CBOR crash dump's byte budget; a larger dump is replaced by a summary that records
/// how far over it was.
const CRASHDUMP_CBOR_MAX_BYTES: usize = 64 * 1024 * 1024;

/// Capture options for a crash dump with `slogan`, created now.
fn crashdump_options(slogan: &str) -> dreamvm_core_exec::snapshot_cbor::SnapshotOptions {
    dreamvm_core_exec::snapshot_cbor::SnapshotOptions {
        slogan: slogan.to_string(),
        created: crashdump_created(&jiff::Zoned::now()),
        tier: dreamvm_host_runtime::logging::crashdump::SnapshotTier::Full,
        max_procs: 16_384,
        max_flight_events: 4_096,
        max_bytes: CRASHDUMP_CBOR_MAX_BYTES,
        ..Default::default()
    }
}

/// The dump's creation time as OTP's `erl_crash_dump.c` writes it: C `ctime()` text in the
/// local time zone, such as `Mon Nov 30 19:35:40 2026`.
fn crashdump_created(now: &jiff::Zoned) -> String {
    now.strftime("%a %b %e %H:%M:%S %Y").to_string()
}

/// Builds the crash dump every writer shares: slogan, creation time, system version, calling
/// thread, and build provenance. While a VM is registered with [`register_live_crashdump_vm`],
/// it also samples that VM's processes, schedulers, modules, `FlightRing`, and incidents as
/// they run, at the tier `opts` names, and the VM's recent log events; without one, the dump
/// carries only the header and build provenance.
fn build_crashdump(
    opts: &dreamvm_core_exec::snapshot_cbor::SnapshotOptions,
) -> dreamvm_host_runtime::logging::CrashDump {
    let logging_backend = LIVE_VM_HANDLES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .and_then(|h| h.logging.upgrade());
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
            let opts = dreamvm_core_exec::snapshot_cbor::SnapshotOptions {
                now_ns: dir
                    .real_time_origin()
                    .map_or(0, |o| o.elapsed().as_nanos() as u64),
                ..opts.clone()
            };
            dreamvm_core_exec::snapshot_cbor::capture_live_crashdump(
                &dir,
                cs.as_deref(),
                &atoms,
                &opts,
            )
        } else {
            dreamvm_host_runtime::logging::CrashDump::new(
                &opts.slogan,
                &opts.created,
                &opts.system_version,
            )
        }
    };

    dump.triggering_thread = Some(crashdump_calling_thread());

    if let Some(backend) = logging_backend {
        dreamvm_host_runtime::logging::crashdump::CrashDumpLogExt::capture_recent_log_from(
            &mut dump, &backend,
        );
    }

    dump.build_info = Some(match dreamvm_resources::build_info() {
        Some(bi) => dreamvm_host_runtime::logging::crashdump::BuildInfoSection {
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
                .map(|application| {
                    dreamvm_host_runtime::logging::crashdump::ApplicationBuildEntry {
                        name: application.name.clone(),
                        version: application.version.clone(),
                        sha256: application.sha256.clone(),
                    }
                })
                .collect(),
            application_bundle_sha256: bi.application_bundle_sha256.clone(),
            natives: bi
                .natives
                .iter()
                .map(
                    |nc| dreamvm_host_runtime::logging::crashdump::NativeCrateEntry {
                        name: nc.name.clone(),
                        source: nc.source.clone(),
                        rustler_shim: nc.rustler_shim,
                    },
                )
                .collect(),
        },
        None => dreamvm_host_runtime::logging::crashdump::BuildInfoSection {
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

/// `ERL_CRASH_DUMP_BYTES` as OTP's `erl_crash_dump.c` reads it; see
/// [`parse_crash_dump_bytes`].
fn crash_dump_byte_limit() -> Option<u64> {
    parse_crash_dump_bytes(&std::env::var_os("ERL_CRASH_DUMP_BYTES")?)
}

/// Parses an `ERL_CRASH_DUMP_BYTES` value as OTP does with `strtoll`: optional C whitespace,
/// an optional sign, then decimal digits to the end of the value. `Some(0)`, also from `-0`,
/// means write no dump; a negative, overflowing, or malformed value sets no limit.
fn parse_crash_dump_bytes(raw: &std::ffi::OsStr) -> Option<u64> {
    let number = raw
        .to_str()?
        .trim_start_matches([' ', '\t', '\n', '\u{b}', '\u{c}', '\r']);
    u64::try_from(number.parse::<i64>().ok()?).ok()
}

/// The line OTP appends to a text crash dump cut at its `ERL_CRASH_DUMP_BYTES` limit;
/// `crashdump_viewer` reports a dump ending in it as truncated by the size limit.
const SIZE_LIMIT_ABORT: &[u8] = b"\n=abort:CRASH DUMP SIZE LIMIT REACHED\n";

/// A text dump sink that keeps at most `left` more bytes and then OTP's size-limit line, as
/// `erl_crash_dump.c`'s `crash_dump_limited_write` does. The write that passes the limit
/// fails after writing that line, which stops the encoder.
struct LimitedDump<W> {
    out: W,
    left: Option<u64>,
    cut: bool,
}

impl<W: std::io::Write> std::io::Write for LimitedDump<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let Some(left) = self.left else {
            return self.out.write(buf);
        };
        match usize::try_from(left) {
            Ok(keep) if keep < buf.len() => {
                self.out.write_all(&buf[..keep])?;
                self.out.write_all(SIZE_LIMIT_ABORT)?;
                self.cut = true;
                Err(std::io::Error::other("ERL_CRASH_DUMP_BYTES limit reached"))
            }
            _ => {
                self.out.write_all(buf)?;
                self.left = Some(left.saturating_sub(buf.len() as u64));
                Ok(buf.len())
            }
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.out.flush()
    }
}

/// Whether a text crash dump fit its byte limit.
#[derive(Debug, PartialEq, Eq)]
enum TextDumpEnd {
    Complete,
    CutAtLimit,
}

/// Writes the OTP text dump to `file` as OTP does under `ERL_CRASH_DUMP_BYTES`: all of it when
/// it fits the limit, otherwise the first `limit` bytes followed by [`SIZE_LIMIT_ABORT`].
/// Formatting stops at the limit; capturing the dump, done before, is bounded by its process
/// and event caps instead.
fn write_text_dump(
    file: std::fs::File,
    dump: &dreamvm_host_runtime::logging::CrashDump,
    limit: Option<u64>,
) -> std::io::Result<TextDumpEnd> {
    use std::io::Write as _;
    let mut sink = LimitedDump {
        out: std::io::BufWriter::new(file),
        left: limit,
        cut: false,
    };
    let end = match dreamvm_host_runtime::logging::write_crashdump_text(dump, &mut sink) {
        Ok(()) => TextDumpEnd::Complete,
        Err(_) if sink.cut => TextDumpEnd::CutAtLimit,
        Err(e) => return Err(e),
    };
    sink.flush()?;
    Ok(end)
}

/// Finishes an `erlang:halt(Slogan)` as ERTS `erts_exit(ERTS_DUMP_EXIT, ...)` does: the slogan
/// on stderr, then an OTP text crash dump at `ERL_CRASH_DUMP` (default `erl_crash.dump`).
/// `ERL_CRASH_DUMP_SECONDS=0` or `ERL_CRASH_DUMP_BYTES=0` skips the dump, and a positive
/// `ERL_CRASH_DUMP_BYTES` cuts it at that size, ending it with OTP's size-limit `=abort:`
/// line and leaving the stderr progress line without `done`, as `erl_crash_dump.c` does.
/// A dump that cannot be written ends the line with `failed:` and the error, where OTP
/// prints `done` regardless.
///
/// Like `erts_fprintf`, the stderr lines ignore their own write errors: a closed stderr
/// reader must not turn the halt into an abort.
pub(crate) fn write_halt_crashdump(slogan: &str) {
    use std::io::Write as _;
    let mut stderr = std::io::stderr();
    // ERTS writes these lines through `erts_fprintf`, which ends each with CR LF.
    let _ = write!(stderr, "{slogan}\r\n");
    if std::env::var("ERL_CRASH_DUMP_SECONDS").is_ok_and(|v| v.trim().parse::<i64>() == Ok(0)) {
        return;
    }
    let limit = crash_dump_byte_limit();
    if limit == Some(0) {
        return;
    }
    let path = std::env::var_os("ERL_CRASH_DUMP")
        .map_or_else(|| "erl_crash.dump".into(), std::path::PathBuf::from);
    let _ = write!(
        stderr,
        "\r\nCrash dump is being written to: {}...",
        path.display()
    );
    // OTP skips a dump it cannot create without a further message.
    let Ok(file) = std::fs::File::create(&path) else {
        return;
    };
    match write_text_dump(file, &build_crashdump(&crashdump_options(slogan)), limit) {
        Ok(TextDumpEnd::Complete) => {
            let _ = write!(stderr, "done\r\n");
        }
        Ok(TextDumpEnd::CutAtLimit) => {}
        Err(e) => {
            let _ = write!(stderr, "failed: {e}\r\n");
        }
    }
}

/// Write a crashdump to the path resolved from `ERL_CRASH_DUMP` / `dreamvm.toml
/// [crashdump] path` / the default `erl_crash.dump`. A zero dump budget
/// (`ERL_CRASH_DUMP_SECONDS=0`, `timeout = 0`, or `ERL_CRASH_DUMP_BYTES=0`) writes nothing,
/// as in OTP. A positive `ERL_CRASH_DUMP_BYTES` cuts the OTP text dump at that size as
/// [`write_halt_crashdump`] does. The CBOR dump has its own budget: a dump over
/// [`CRASHDUMP_CBOR_MAX_BYTES`] is replaced by a summary carrying a `max_bytes` truncation
/// marker.
pub(crate) fn write_crashdump_now(
    slogan: &str,
    crashdump_path: Option<&std::path::Path>,
    erl_crash_dump_seconds: Option<u64>,
    format: dreamvm_host_runtime::config::CrashdumpFormat,
) {
    let byte_limit = crash_dump_byte_limit();
    if erl_crash_dump_seconds == Some(0) || byte_limit == Some(0) {
        return;
    }

    let requested_path: std::path::PathBuf = std::env::var_os("ERL_CRASH_DUMP")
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

    let opts = crashdump_options(slogan);
    let dump = build_crashdump(&opts);

    if format.write_text() {
        match std::fs::File::create(&text_path) {
            Ok(file) => match write_text_dump(file, &dump, byte_limit) {
                Ok(TextDumpEnd::Complete) => eprintln!(
                    "dreamvm: OTP text crashdump written to {}",
                    text_path.display()
                ),
                Ok(TextDumpEnd::CutAtLimit) => eprintln!(
                    "dreamvm: OTP text crashdump written to {}, cut at the \
                     ERL_CRASH_DUMP_BYTES limit of {} bytes",
                    text_path.display(),
                    byte_limit.unwrap_or_default()
                ),
                Err(e) => eprintln!(
                    "dreamvm: OTP text crashdump {} is incomplete: {e}",
                    text_path.display()
                ),
            },
            Err(e) => eprintln!(
                "dreamvm: cannot create OTP text crashdump {}: {e}",
                text_path.display()
            ),
        }
    }

    if format.write_cbor() {
        let encoded =
            dreamvm_core_exec::snapshot_cbor::encode_snapshot_cbor(dump, &opts, build_crashdump);
        match encoded {
            Ok((bytes, written)) => match std::fs::write(&cbor_path, bytes) {
                Ok(()) => eprintln!(
                    "dreamvm: CBOR crashdump written to {} ({} processes, {} ETS tables{})",
                    cbor_path.display(),
                    written.processes.len(),
                    written.ets_tables.len(),
                    if written.truncations.iter().any(|t| t.reason == "max_bytes") {
                        "; reduced to a summary to fit its 64 MiB budget"
                    } else {
                        ""
                    }
                ),
                Err(e) => eprintln!(
                    "dreamvm: CBOR crashdump {} is incomplete: {e}",
                    cbor_path.display()
                ),
            },
            Err(e) => eprintln!(
                "dreamvm: CBOR crashdump {} not written: {e}",
                cbor_path.display()
            ),
        }
    }
}

#[cfg(unix)]
pub(super) fn sd_notify_send(socket_path: &std::ffi::OsStr, payload: &[u8], label: &str) {
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::net::UnixDatagram;

    let sock = match UnixDatagram::unbound() {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!("sd_notify: cannot create Unix datagram socket: {e}");
            return;
        }
    };
    if let Err(e) = sock.set_nonblocking(true) {
        tracing::warn!("sd_notify: cannot set Unix datagram socket nonblocking: {e}");
        return;
    }
    let result = if let Some(name) = socket_path.as_bytes().strip_prefix(b"@") {
        #[cfg(target_os = "linux")]
        {
            use std::os::linux::net::SocketAddrExt;

            std::os::unix::net::SocketAddr::from_abstract_name(name)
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

    let socket_path = socket_path.display();
    match result {
        Ok(_) => tracing::info!("sd_notify: {label} sent to {socket_path}"),
        Err(e) => tracing::warn!("sd_notify: send to {socket_path} failed: {e}"),
    }
}

/// Emit `READY=1` on `$NOTIFY_SOCKET` (systemd `sd_notify(3)` protocol).
pub(crate) fn sd_notify_ready() {
    #[cfg(unix)]
    {
        let socket_path = match std::env::var_os("NOTIFY_SOCKET") {
            Some(p) if !p.is_empty() => p,
            _ => return,
        };
        sd_notify_send(&socket_path, b"READY=1\n", "READY=1");
    }
}

/// Emit `STOPPING=1` on `$NOTIFY_SOCKET` (systemd `sd_notify(3)` protocol).
pub(crate) fn sd_notify_stopping() {
    #[cfg(unix)]
    {
        let socket_path = match std::env::var_os("NOTIFY_SOCKET") {
            Some(p) if !p.is_empty() => p,
            _ => return,
        };
        sd_notify_send(&socket_path, b"STOPPING=1\n", "STOPPING=1");
    }
}

#[cfg(test)]
mod tests {
    use super::{LimitedDump, calling_thread_label, crashdump_created, parse_crash_dump_bytes};
    use std::io::Write as _;

    /// OTP's `crash_dump_limited_write` keeps a dump that fits its limit whole and cuts a
    /// longer one at the limit, then appends its `=abort:` line and stops the writer.
    #[test]
    fn limited_dump_cuts_at_the_byte_limit_with_otps_abort_line() {
        let sections: [&[u8]; 3] = [b"=erl_crash_dump:0.5\n", b"Slogan: x\n", b"=end\n"];
        let whole = sections.concat();
        for limit in [None, Some(whole.len() as u64), Some(u64::MAX)] {
            let mut sink = LimitedDump {
                out: Vec::new(),
                left: limit,
                cut: false,
            };
            for section in sections {
                sink.write_all(section).unwrap();
            }
            assert!(!sink.cut, "{limit:?}");
            assert_eq!(sink.out, whole, "{limit:?}");
        }
        let mut sink = LimitedDump {
            out: Vec::new(),
            left: Some(25),
            cut: false,
        };
        sink.write_all(sections[0]).unwrap();
        assert!(
            sink.write_all(sections[1]).is_err(),
            "the limit stops the writer"
        );
        assert!(sink.cut);
        assert_eq!(
            String::from_utf8(sink.out).unwrap(),
            "=erl_crash_dump:0.5\nSloga\n=abort:CRASH DUMP SIZE LIMIT REACHED\n"
        );
    }

    /// `strtoll` rules: leading C whitespace and a sign are accepted, `-0` is zero, and
    /// anything else (a trailing character, a non-C space, a negative value) sets no limit.
    #[test]
    fn crash_dump_bytes_parse_like_strtoll() {
        let parse = |raw: &str| parse_crash_dump_bytes(std::ffi::OsStr::new(raw));
        assert_eq!(parse("100"), Some(100));
        assert_eq!(parse(" \t\u{b}\u{c}\r\n+100"), Some(100));
        assert_eq!(parse("0"), Some(0));
        assert_eq!(parse("-0"), Some(0));
        assert_eq!(parse("-5"), None);
        assert_eq!(parse("100 "), None);
        assert_eq!(parse("\u{a0}100"), None);
        assert_eq!(parse(""), None);
        assert_eq!(parse("99999999999999999999"), None);
    }

    /// The header's creation time is C `ctime()` text, day of month padded with a space.
    #[test]
    fn created_is_ctime_text() {
        let at = |text: &str| crashdump_created(&text.parse::<jiff::Zoned>().unwrap());
        assert_eq!(at("2025-01-01T00:00:00[UTC]"), "Wed Jan  1 00:00:00 2025");
        assert_eq!(at("2026-11-30T19:35:40[UTC]"), "Mon Nov 30 19:35:40 2026");
    }

    #[test]
    fn scheduler_threads_get_otp_scheduler_labels() {
        assert_eq!(calling_thread_label("dreamvm-core-main"), "scheduler:1");
        assert_eq!(calling_thread_label("dream-sched-0"), "scheduler:1");
        assert_eq!(calling_thread_label("dream-sched-3"), "scheduler:4");
        assert_eq!(
            calling_thread_label("dreamvm-port-reader"),
            "dreamvm-port-reader"
        );
    }
}
