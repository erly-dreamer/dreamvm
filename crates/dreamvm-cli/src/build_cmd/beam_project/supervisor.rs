//! Producer supervisor mode.
//!
//! The build re-executes its own binary as a supervisor that owns one
//! producer's process group and stops it if the build process disappears.

#[cfg(unix)]
use std::io::Read;
#[cfg(unix)]
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Stdio;
#[cfg(unix)]
use std::sync::atomic::Ordering;

#[cfg(unix)]
pub(super) const PRODUCER_SUPERVISOR_ENV: &str = "DREAMVM_INTERNAL_PRODUCER_SUPERVISOR";
#[cfg(unix)]
pub(super) const PRODUCER_STATUS_PATH_ENV: &str = "DREAMVM_INTERNAL_PRODUCER_STATUS_PATH";
#[cfg(unix)]
pub(super) const PRODUCER_PID_PATH_ENV: &str = "DREAMVM_INTERNAL_PRODUCER_PID_PATH";

/// Enter the private producer-supervisor mode used by `dreamvm build`.
///
/// The supervisor is the same executable rather than a second installed
/// helper, which keeps generated DREAM applications self-contained. Its stdin
/// is a liveness pipe held by the build process. If that process disappears,
/// EOF wakes a watcher which stops the producer's isolated process group.
#[cfg(unix)]
pub(in super::super) fn maybe_run_internal_producer_supervisor() -> Option<std::process::ExitCode> {
    (std::env::var_os(PRODUCER_SUPERVISOR_ENV).as_deref() == Some(std::ffi::OsStr::new("1")))
        .then(run_internal_producer_supervisor)
}

#[cfg(not(unix))]
pub(in super::super) fn maybe_run_internal_producer_supervisor() -> Option<std::process::ExitCode> {
    None
}

#[cfg(unix)]
fn run_internal_producer_supervisor() -> std::process::ExitCode {
    use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    let mut arguments = std::env::args_os().skip(1);
    let Some(program) = arguments.next() else {
        eprintln!("dreamvm build: internal producer supervisor received no program");
        return std::process::ExitCode::from(126);
    };
    let Some(status_path) = std::env::var_os(PRODUCER_STATUS_PATH_ENV).map(PathBuf::from) else {
        eprintln!("dreamvm build: internal producer supervisor received no status path");
        return std::process::ExitCode::from(126);
    };
    let Some(pid_path) = std::env::var_os(PRODUCER_PID_PATH_ENV).map(PathBuf::from) else {
        eprintln!("dreamvm build: internal producer supervisor received no pid path");
        return std::process::ExitCode::from(126);
    };

    let mut command = std::process::Command::new(&program);
    command
        .args(arguments)
        .env_remove(PRODUCER_SUPERVISOR_ENV)
        .env_remove(PRODUCER_STATUS_PATH_ENV)
        .env_remove(PRODUCER_PID_PATH_ENV)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .process_group(0);
    let mut producer = match command.spawn() {
        Ok(producer) => producer,
        Err(error) => {
            eprintln!(
                "dreamvm build: cannot start producer {}: {error}",
                Path::new(&program).display()
            );
            return std::process::ExitCode::from(126);
        }
    };
    let producer_group = rustix::process::Pid::from_child(&producer);

    // Start the liveness watcher before doing any fallible bookkeeping. Once
    // the producer exists, every return path must leave something able to stop
    // its group if the parent build process has gone away.
    let cancelled = Arc::new(AtomicBool::new(false));
    if let Err(error) = start_liveness_watcher(
        std::thread::Builder::new(),
        producer_group,
        Arc::clone(&cancelled),
    ) {
        eprintln!("dreamvm build: internal producer supervisor cannot start its watcher: {error}");
        let _ = rustix::process::kill_process_group(producer_group, rustix::process::Signal::KILL);
        let _ = producer.wait();
        return std::process::ExitCode::from(126);
    }

    if let Err(error) = std::fs::write(&pid_path, producer.id().to_string()) {
        eprintln!(
            "dreamvm build: internal producer supervisor cannot publish {}: {error}",
            pid_path.display()
        );
        let _ = rustix::process::kill_process_group(producer_group, rustix::process::Signal::KILL);
        let _ = producer.wait();
        return std::process::ExitCode::from(126);
    }

    let status = match producer.wait() {
        Ok(status) => status,
        Err(error) => {
            eprintln!(
                "dreamvm build: cannot wait for producer {}: {error}",
                Path::new(&program).display()
            );
            let _ =
                rustix::process::kill_process_group(producer_group, rustix::process::Signal::KILL);
            return std::process::ExitCode::from(126);
        }
    };

    // A producer that leaves helpers behind does not own them past the command
    // boundary. This also closes inherited stdout/stderr writers before the
    // parent joins its capture threads.
    let _ = rustix::process::kill_process_group(producer_group, rustix::process::Signal::KILL);

    if cancelled.load(Ordering::Acquire) {
        if let Some(directory) = status_path.parent() {
            let _ = std::fs::remove_dir_all(directory);
        }
        return std::process::ExitCode::from(1);
    }

    let exit_code = status
        .code()
        .map(|code| code.clamp(0, u8::MAX as i32) as u8)
        .unwrap_or_else(|| {
            status
                .signal()
                .map(|signal| 128_u8.saturating_add(signal as u8))
                .unwrap_or(1)
        });
    if let Err(error) = std::fs::write(&status_path, status.into_raw().to_string()) {
        eprintln!(
            "dreamvm build: internal producer supervisor cannot publish {}: {error}",
            status_path.display()
        );
        return std::process::ExitCode::from(126);
    }
    std::process::ExitCode::from(exit_code)
}

/// Spawn the thread that kills the producer group when stdin (the build's
/// liveness pipe) closes, and mark `cancelled` so the supervisor can tell.
#[cfg(unix)]
fn start_liveness_watcher(
    builder: std::thread::Builder,
    producer_group: rustix::process::Pid,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> std::io::Result<()> {
    builder
        .name("producer-liveness".into())
        .spawn(move || {
            let mut stdin = std::io::stdin();
            let mut byte = [0_u8; 1];
            loop {
                match stdin.read(&mut byte) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
            cancelled.store(true, Ordering::Release);
            let _ =
                rustix::process::kill_process_group(producer_group, rustix::process::Signal::KILL);
        })
        .map(drop)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A watcher that cannot be created is a recoverable error, not a panic
    /// that unwinds past a running producer.
    #[test]
    fn watcher_thread_failure_is_a_recoverable_error() {
        let group = rustix::process::Pid::from_raw(i32::MAX).expect("positive pid");
        let builder = std::thread::Builder::new().stack_size(usize::MAX);
        let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        assert!(start_liveness_watcher(builder, group, cancelled).is_err());
    }
}
